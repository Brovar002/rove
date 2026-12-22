//! Each top-level item is assembled privately on the destination volume.
//! Publishing is a single no-overwrite rename. A cancelled batch preserves
//! already published items and discards only its unfinished staging area.
mod plan;
use super::wire::Attr;
use super::{
    CHUNK, CLEANUP, MAX_DEPTH, MAX_ENTRIES, Sftp, Wire, check, invalid, remote_entry, remote_path,
};
use crate::platform::fs::{self as platform_fs, open_at};
use plan::{LocalStamp, Node, Plan};
use std::collections::HashSet;
use std::ffi::{CString, OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, UNIX_EPOCH};

const DIR: i32 = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;

fn changed() -> io::Error {
    io::Error::other(crate::tr::sftp::SOURCE_CHANGED.get())
}
fn special() -> io::Error {
    invalid(crate::tr::sftp::UNSUPPORTED_ITEM_TYPE.get())
}
fn too_many() -> io::Error {
    invalid(crate::tr::sftp::TREE_LIMIT.get())
}

pub(super) fn temporary_name(prefix: &str) -> String {
    let nonce = platform_fs::temporary_nonce();
    format!(".rove-sftp-{prefix}{nonce:032x}")
}

fn component(name: &OsStr) -> io::Result<CString> {
    if name.is_empty() || name == "." || name == ".." || name.as_bytes().contains(&b'/') {
        return Err(invalid(crate::tr::sftp::INVALID_FILE_NAME.get()));
    }
    CString::new(name.as_bytes()).map_err(|_| invalid(crate::tr::common::NULL_IN_FILENAME.get()))
}

fn stat_at(parent: &File, name: &CString) -> io::Result<libc::stat> {
    let before = platform_fs::stat_at(parent, name)?;
    if !matches!(before.st_mode & libc::S_IFMT, libc::S_IFDIR | libc::S_IFREG) {
        return Err(special());
    }
    Ok(before)
}

fn local_stat(parent: &File, name: &CString) -> io::Result<LocalStamp> {
    Ok(LocalStamp::from_stat(&stat_at(parent, name)?))
}

fn local_source(parent: &File, name: &CString, expected: LocalStamp) -> io::Result<File> {
    if local_stat(parent, name)? != expected {
        return Err(changed());
    }
    let file = open_at(parent, name, libc::O_RDONLY, 0)?;
    let metadata = file.metadata()?;
    if !expected.matches(&metadata) {
        return Err(changed());
    }
    Ok(file)
}

fn local_names(directory: &File, cancel: &AtomicBool) -> io::Result<Vec<OsString>> {
    check(cancel)?;
    let mut names = Vec::new();
    platform_fs::for_each_name(directory, |name| {
        check(cancel)?;
        if names.len() >= MAX_ENTRIES {
            return Err(too_many());
        }
        names.push(name.to_owned());
        Ok(())
    })?;
    Ok(names)
}

fn create_directory(parent: &File, name: &CString) -> io::Result<File> {
    platform_fs::mkdir_at(parent, name, 0o700)?;
    open_at(parent, name, DIR, 0)
}

// Keep only the identities of items we actually created. The transfer plan
// bounds this tree, and cleanup never enumerates or follows unknown entries.
struct LocalEntry {
    name: CString,
    identity: (u64, u64),
    directory: bool,
    children: Vec<LocalEntry>,
}

impl LocalEntry {
    fn new(name: CString, file: &File) -> io::Result<Self> {
        let metadata = file.metadata()?;
        Ok(Self {
            name,
            identity: (metadata.dev(), metadata.ino()),
            directory: metadata.is_dir(),
            children: Vec::new(),
        })
    }

    fn present(&self, parent: &File) -> bool {
        stat_at(parent, &self.name).is_ok_and(|st| {
            (platform_fs::device_number(st.st_dev), st.st_ino) == self.identity
                && (st.st_mode & libc::S_IFMT == libc::S_IFDIR) == self.directory
        })
    }

    fn discard(&self, parent: &File) {
        if !self.children.is_empty() {
            let Ok(dir) = open_at(parent, &self.name, DIR, 0) else {
                return;
            };
            if !dir
                .metadata()
                .is_ok_and(|m| (m.dev(), m.ino()) == self.identity)
            {
                return;
            }
            for child in &self.children {
                child.discard(&dir);
            }
        }
        if self.present(parent) {
            let _ = platform_fs::unlink_at(parent, &self.name, self.directory);
        }
    }
}

struct LocalStage<'a> {
    parent: &'a File,
    root: LocalEntry,
    dir: File,
}
impl<'a> LocalStage<'a> {
    fn new(parent: &'a File) -> io::Result<Self> {
        let name = component(OsStr::new(&temporary_name("")))?;
        let dir = create_directory(parent, &name)?;
        let root = LocalEntry::new(name, &dir)?;
        Ok(Self { parent, root, dir })
    }
    fn publish(&mut self, target: &OsStr) -> io::Result<()> {
        let name = component(target)?;
        if !self.root.present(self.parent)
            || !self
                .root
                .children
                .first()
                .is_some_and(|item| item.present(&self.dir))
        {
            return Err(io::Error::other(
                crate::tr::operations::DESTINATION_REPLACED.get(),
            ));
        }
        platform_fs::rename_at(
            &self.dir,
            c"item",
            self.parent,
            &name,
            platform_fs::Rename::Exclusive,
        )?;
        self.root.children.clear();
        Ok(())
    }
}

impl Drop for LocalStage<'_> {
    fn drop(&mut self) {
        self.root.discard(self.parent);
    }
}

#[derive(Default)]
struct Pending {
    // Only objects created successfully by this transfer are cleanup candidates.
    paths: Vec<(PathBuf, bool)>,
}

impl Pending {
    fn discard(&self, wire: &mut Wire, root: &Path) -> bool {
        wire.cleanup(|wire| {
            for (path, directory) in self.paths.iter().rev() {
                if !wire.alive() {
                    return false;
                }
                let Some(parent) = path.parent() else {
                    return false;
                };
                if !parent.starts_with(root)
                    || !wire.realpath(parent, &CLEANUP).is_ok_and(|p| p == parent)
                {
                    continue;
                }
                let _ = wire.discard(path, *directory);
            }
            wire.discard(root, true).is_ok()
        })
    }
}

struct Transfer<'a> {
    wire: &'a mut Wire,
    cancel: &'a AtomicBool,
    progress: &'a mut dyn FnMut(u64, u64, usize),
    bytes: u64,
    plan: Plan,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DownloadMode {
    Copy,
    Preview,
}

impl Transfer<'_> {
    fn begin(&self, remote: &Path, depth: usize) -> io::Result<()> {
        check(self.cancel)?;
        remote_entry(remote)?;
        if depth > MAX_DEPTH {
            return Err(too_many());
        }
        Ok(())
    }

    fn advance(&mut self, n: usize) -> io::Result<()> {
        self.bytes = self
            .bytes
            .checked_add(n as u64)
            .ok_or_else(|| invalid(crate::tr::sftp::TRANSFER_SIZE_LIMIT.get()))?;
        if self.bytes > self.plan.total {
            return Err(changed());
        }
        (self.progress)(self.bytes, self.plan.total, self.plan.skipped);
        check(self.cancel)
    }

    fn download_one(
        &mut self,
        remote: &Path,
        parent: &File,
        name: &OsStr,
        created: &mut LocalEntry,
        depth: usize,
        node: &Node<Attr>,
    ) -> io::Result<()> {
        self.begin(remote, depth)?;
        let name = component(name)?;
        let before = self.wire.stat(remote, self.cancel)?;
        // READDIR may omit ownership and mtime. Match the available fields,
        // then use the fresh LSTAT for the handle and post-copy checks.
        let planned = node.stamp;
        if planned.mode != before.mode
            || (planned.size.is_some() && planned.size != before.size)
            || (planned.owner.is_some() && planned.owner != before.owner)
            || (planned.mtime.is_some() && planned.mtime != before.mtime)
        {
            return Err(changed());
        }
        if !before.is_file() && !before.is_dir() {
            return Err(special());
        }
        if self.wire.realpath(remote, self.cancel)? != remote {
            return Err(special());
        }
        if before.is_dir() {
            let dir = create_directory(parent, &name)?;
            created.children.push(LocalEntry::new(name, &dir)?);
            let directory = created.children.last_mut().unwrap();
            for (child, data) in &node.children {
                self.download_one(&remote.join(child), &dir, child, directory, depth + 1, data)?;
            }
        } else {
            let size = before
                .size
                .ok_or_else(|| invalid(crate::tr::sftp::MISSING_FILE_SIZE.get()))?;
            let mode = if before.mode.unwrap_or(0) & 0o100 != 0 {
                0o700
            } else {
                0o600
            };
            let mut out = open_at(
                parent,
                &name,
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
                mode,
            )?;
            created.children.push(LocalEntry::new(name, &out)?);
            let handle = self.wire.open(remote, false, false, self.cancel)?;
            let result = (|| {
                if self.wire.fstat(&handle, self.cancel)? != before {
                    return Err(changed());
                }
                let mut offset = 0u64;
                while offset < size {
                    let chunk = self.wire.read(&handle, offset, self.cancel)?;
                    if chunk.is_empty() {
                        break;
                    }
                    if chunk.len() as u64 > size - offset {
                        return Err(changed());
                    }
                    out.write_all(&chunk)?;
                    offset += chunk.len() as u64;
                    self.advance(chunk.len())?;
                }
                if offset != size || self.wire.fstat(&handle, self.cancel)? != before {
                    return Err(changed());
                }
                if let Some(mtime) = before.mtime {
                    let _ = out.set_modified(UNIX_EPOCH + Duration::from_secs(mtime as u64));
                }
                out.sync_all()
            })();
            let closed = self.wire.close(&handle);
            result?;
            closed?;
        }
        if self.wire.stat(remote, self.cancel)? != before {
            return Err(changed());
        }
        Ok(())
    }

    fn upload_one(
        &mut self,
        parent: &File,
        name: &OsStr,
        remote: &Path,
        pending: &mut Pending,
        depth: usize,
        node: &Node<LocalStamp>,
    ) -> io::Result<()> {
        self.begin(remote, depth)?;
        let name = component(name)?;
        let mut input = local_source(parent, &name, node.stamp)?;
        let original = input.metadata()?;
        if original.is_dir() {
            self.wire.mkdir(remote, self.cancel)?;
            pending.paths.push((remote.to_owned(), true));
            if self.wire.realpath(remote, self.cancel)? != remote {
                return Err(special());
            }
            for (child, data) in &node.children {
                self.upload_one(&input, child, &remote.join(child), pending, depth + 1, data)?;
            }
        } else if original.is_file() {
            let handle = self
                .wire
                .open(remote, true, original.mode() & 0o100 != 0, self.cancel)?;
            pending.paths.push((remote.to_owned(), false));
            let result = (|| {
                let mut buffer = vec![0; CHUNK];
                let mut offset = 0u64;
                loop {
                    check(self.cancel)?;
                    let n = input.read(&mut buffer)?;
                    if n == 0 {
                        break;
                    }
                    if n as u64 > original.len() - offset {
                        return Err(changed());
                    }
                    self.wire
                        .write(&handle, offset, &buffer[..n], self.cancel)?;
                    offset += n as u64;
                    self.advance(n)?;
                }
                if offset != original.len() {
                    return Err(changed());
                }
                Ok(())
            })();
            let closed = self.wire.close(&handle);
            result?;
            closed?;
            let uploaded = self.wire.stat(remote, self.cancel)?;
            if !uploaded.is_file() || uploaded.size != Some(original.len()) {
                return Err(invalid(crate::tr::sftp::UPLOAD_SIZE_MISMATCH.get()));
            }
        } else {
            return Err(special());
        }
        if local_stat(parent, &name)? != node.stamp {
            return Err(changed());
        }
        Ok(())
    }
}

fn validate_sources(sources: &[PathBuf]) -> io::Result<()> {
    if sources.is_empty() {
        return Err(invalid(crate::tr::sftp::SELECTION_REQUIRED.get()));
    }
    if sources.len() > MAX_ENTRIES {
        return Err(too_many());
    }
    let mut names = HashSet::new();
    for path in sources {
        remote_entry(path)?;
        if !names.insert(path.file_name().unwrap()) {
            return Err(invalid(crate::tr::sftp::DUPLICATE_NAMES.get()));
        }
    }
    Ok(())
}

impl Sftp {
    #[cfg(test)]
    pub(crate) fn download(
        &self,
        sources: &[PathBuf],
        target: &Path,
        cancel: &AtomicBool,
        mut progress: impl FnMut(u64),
    ) -> io::Result<()> {
        self.download_with_progress(sources, target, cancel, |bytes, _, _| {
            if bytes > 0 {
                progress(bytes)
            }
        })
    }

    pub(crate) fn download_with_progress(
        &self,
        sources: &[PathBuf],
        target: &Path,
        cancel: &AtomicBool,
        progress: impl FnMut(u64, u64, usize),
    ) -> io::Result<()> {
        self.download_selected(sources, target, cancel, progress, DownloadMode::Copy)
    }

    pub(crate) fn download_preview(
        &self,
        source: &Path,
        target: &Path,
        cancel: &AtomicBool,
        mut progress: impl FnMut(u64),
    ) -> io::Result<()> {
        self.download_selected(
            &[source.to_owned()],
            target,
            cancel,
            |bytes, _, _| {
                if bytes > 0 {
                    progress(bytes)
                }
            },
            DownloadMode::Preview,
        )
    }

    fn download_selected(
        &self,
        sources: &[PathBuf],
        target: &Path,
        cancel: &AtomicBool,
        mut progress: impl FnMut(u64, u64, usize),
        mode: DownloadMode,
    ) -> io::Result<()> {
        check(cancel)?;
        validate_sources(sources)?;
        let target = fs::canonicalize(target)?;
        let parent = OpenOptions::new()
            .read(true)
            .custom_flags(DIR)
            .open(&target)?;
        for source in sources {
            check(cancel)?;
            let destination = target.join(source.file_name().unwrap());
            match fs::symlink_metadata(&destination) {
                Ok(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        crate::tr::sftp::local_conflict(&destination.display()),
                    ));
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        let mut wire = self.lock(cancel)?;
        let mut plan = Plan::default();
        let trees = plan.download(&mut wire, sources, mode, cancel)?;
        progress(0, plan.total, plan.skipped);
        let mut transfer = Transfer {
            wire: &mut wire,
            cancel,
            progress: &mut progress,
            bytes: 0,
            plan,
        };
        for (source, node) in sources.iter().zip(&trees) {
            check(cancel)?;
            let mut stage = LocalStage::new(&parent)?;
            transfer.download_one(
                source,
                &stage.dir,
                OsStr::new("item"),
                &mut stage.root,
                1,
                node,
            )?;
            check(cancel)?;
            stage.publish(source.file_name().unwrap())?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn upload(
        &self,
        sources: &[PathBuf],
        target: &Path,
        cancel: &AtomicBool,
        mut progress: impl FnMut(u64),
    ) -> io::Result<()> {
        self.upload_with_progress(sources, target, cancel, |bytes, _, _| {
            if bytes > 0 {
                progress(bytes)
            }
        })
    }

    pub(crate) fn upload_with_progress(
        &self,
        sources: &[PathBuf],
        target: &Path,
        cancel: &AtomicBool,
        mut progress: impl FnMut(u64, u64, usize),
    ) -> io::Result<()> {
        check(cancel)?;
        remote_path(target)?;
        validate_sources(sources)?;
        let mut wire = self.lock(cancel)?;
        let target = wire.realpath(target, cancel)?;
        if !wire.stat(&target, cancel)?.is_dir() {
            return Err(invalid(crate::tr::sftp::DESTINATION_REQUIRED.get()));
        }
        for source in sources {
            let destination = target.join(source.file_name().unwrap());
            remote_entry(&destination)?;
            wire.check_absent(&destination, cancel)?;
        }
        let mut plan = Plan::default();
        let trees = plan.upload(sources, cancel)?;
        progress(0, plan.total, plan.skipped);
        let mut transfer = Transfer {
            wire: &mut wire,
            cancel,
            progress: &mut progress,
            bytes: 0,
            plan,
        };
        for (source, node) in sources.iter().zip(&trees) {
            check(cancel)?;
            let parent = OpenOptions::new()
                .read(true)
                .custom_flags(DIR)
                .open(source.parent().unwrap())?;
            let name = source.file_name().unwrap();
            let stage = target.join(temporary_name(""));
            remote_entry(&stage)?;
            transfer.wire.mkdir(&stage, cancel)?;
            let mut pending = Pending::default();
            let result = (|| {
                if transfer.wire.realpath(&stage, cancel)? != stage {
                    return Err(special());
                }
                let item = stage.join("item");
                transfer.upload_one(&parent, name, &item, &mut pending, 1, node)?;
                transfer.wire.rename(&item, &target.join(name), cancel)
            })();
            if let Err(error) = result {
                if !pending.discard(transfer.wire, &stage) {
                    return Err(io::Error::other(
                        crate::tr::sftp::CheckStagingFolder {
                            error: &error,
                            path: &stage.display(),
                        }
                        .render(),
                    ));
                }
                return Err(error);
            }
            if transfer
                .wire
                .cleanup(|wire| wire.discard(&stage, true))
                .is_err()
            {
                return Err(io::Error::other(crate::tr::sftp::cleanup_failed(
                    &stage.display(),
                )));
            }
        }
        Ok(())
    }
}
