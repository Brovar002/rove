//! Each top-level item is assembled privately on the destination volume.
//! Publishing is a single no-overwrite rename. A cancelled batch preserves
//! already published items. Resumable files retain a locked recovery receipt
//! until the verified rename succeeds.
pub(super) mod plan;
mod resume;
#[cfg(test)]
mod tests;
use super::wire::Attr;
use super::{
    CHUNK, CLEANUP, MAX_DEPTH, MAX_ENTRIES, Sftp, Wire, check, invalid, remote_entry, remote_path,
};
use crate::platform::fs::{self as platform_fs, open_at};
use crate::transfers::RemoteCopy;
use plan::{LocalStamp, Node, Plan};
use resume::Checkpoint;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::ffi::{CString, OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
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

// Keep a bounded manifest of the entries we created, including the bytes
// actually written even when the download was interrupted. Inode identity
// alone cannot distinguish an in-place edit to a file in our staging area.
struct LocalEntry {
    name: CString,
    identity: (u64, u64),
    directory: bool,
    content: Option<(u64, [u8; 32])>,
    checked: Option<LocalStamp>,
    children: Vec<LocalEntry>,
}

impl LocalEntry {
    fn new(name: CString, file: &File) -> io::Result<Self> {
        let metadata = file.metadata()?;
        Ok(Self {
            name,
            identity: (metadata.dev(), metadata.ino()),
            directory: metadata.is_dir(),
            content: None,
            checked: None,
            children: Vec::new(),
        })
    }

    fn present(&self, parent: &File) -> bool {
        stat_at(parent, &self.name).is_ok_and(|st| {
            (platform_fs::device_number(st.st_dev), st.st_ino) == self.identity
                && (st.st_mode & libc::S_IFMT == libc::S_IFDIR) == self.directory
        })
    }

    fn verify_content(
        &self,
        parent: &File,
        cancel: &AtomicBool,
        checked: &mut dyn FnMut(u64),
    ) -> io::Result<LocalStamp> {
        let (size, digest) = self.content.ok_or_else(changed)?;
        let stamp = local_stat(parent, &self.name)?;
        let mut file = local_source(parent, &self.name, stamp)?;
        let meta = file.metadata()?;
        if !meta.is_file()
            || meta.nlink() != 1
            || (meta.dev(), meta.ino()) != self.identity
            || meta.len() != size
        {
            return Err(changed());
        }
        let mut hash = Sha256::new();
        let mut remaining = size;
        let mut buf = vec![0; CHUNK];
        while remaining != 0 {
            check(cancel)?;
            let n = remaining.min(CHUNK as u64) as usize;
            file.read_exact(&mut buf[..n])?;
            hash.update(&buf[..n]);
            remaining -= n as u64;
            checked(n as u64);
        }
        if <[u8; 32]>::from(hash.finalize()) != digest || local_stat(parent, &self.name)? != stamp {
            return Err(changed());
        }
        Ok(stamp)
    }

    fn verify(
        &mut self,
        parent: &File,
        cancel: &AtomicBool,
        deep: bool,
        checked: &mut dyn FnMut(u64),
    ) -> io::Result<()> {
        check(cancel)?;
        if !self.present(parent) {
            return Err(changed());
        }
        let stamp = local_stat(parent, &self.name)?;
        if !deep && self.checked != Some(stamp) {
            return Err(changed());
        }
        if self.directory {
            let dir = local_source(parent, &self.name, stamp)?;
            // Verify every expected name below and also reject extra members.
            if local_names(&dir, cancel)?.len() != self.children.len() {
                return Err(changed());
            }
            for child in &mut self.children {
                child.verify(&dir, cancel, deep, checked)?;
            }
        } else if deep && self.verify_content(parent, cancel, checked)? != stamp {
            return Err(changed());
        }
        if local_stat(parent, &self.name)? != stamp {
            return Err(changed());
        }
        self.checked = Some(stamp);
        Ok(())
    }

    fn discard(&self, parent: &File) {
        if !self.present(parent)
            || (!self.directory && self.verify_content(parent, &CLEANUP, &mut |_| {}).is_err())
        {
            return;
        }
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
    retain: bool,
    parent: &'a File,
    root: LocalEntry,
    dir: File,
}
impl<'a> LocalStage<'a> {
    fn new(parent: &'a File) -> io::Result<Self> {
        let name = component(OsStr::new(&temporary_name("")))?;
        let dir = create_directory(parent, &name)?;
        let root = LocalEntry::new(name, &dir)?;
        Ok(Self {
            parent,
            root,
            dir,
            retain: false,
        })
    }
    fn publish(
        &mut self,
        target: &OsStr,
        cancel: &AtomicBool,
        guard: Option<&RemoteCopy>,
        checked: &mut dyn FnMut(u64),
    ) -> io::Result<()> {
        let name = component(target)?;
        let item = self.root.children.first_mut().ok_or_else(changed)?;
        item.verify(&self.dir, cancel, true, checked)?;
        // A sibling may have changed while we hashed the rest of the tree.
        if item.directory {
            item.verify(&self.dir, cancel, false, checked)?;
        }
        if let Some(copy) = guard {
            copy.check_local()?;
        }
        check(cancel)?;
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
        if !self.retain {
            self.root.discard(self.parent);
        }
    }
}

// SFTP v3 has no portable inode number. Keep the metadata from the open
// upload handle and a digest of exactly the bytes acknowledged by the server.
// A cancelled write may have stopped halfway through a file.
pub(super) struct Receipt {
    pub(super) metadata: Attr,
    pub(super) digest: Option<[u8; 32]>,
}

impl Receipt {
    pub(super) fn verify(
        &self,
        wire: &mut Wire,
        path: &Path,
        cancel: &AtomicBool,
        deep: bool,
    ) -> io::Result<()> {
        let current = wire.stat(path, cancel)?;
        if let Some(expected) = self.digest {
            if current != self.metadata {
                return Err(changed());
            }
            if deep {
                self.verify_bytes(wire, path, cancel, expected, &mut |_| {})?;
            }
        } else if !current.is_dir()
            || current.mode != self.metadata.mode
            || current.owner != self.metadata.owner
            || wire.realpath(path, cancel)? != path
        {
            // Directory size and times change as we create or remove children.
            return Err(changed());
        }
        Ok(())
    }

    pub(super) fn verify_bytes(
        &self,
        wire: &mut Wire,
        path: &Path,
        cancel: &AtomicBool,
        expected: [u8; 32],
        checked: &mut dyn FnMut(u64),
    ) -> io::Result<()> {
        if Self::digest_of(wire, path, self.metadata, cancel, checked)? != expected {
            return Err(changed());
        }
        Ok(())
    }

    pub(super) fn digest_of(
        wire: &mut Wire,
        path: &Path,
        expected: Attr,
        cancel: &AtomicBool,
        checked: &mut dyn FnMut(u64),
    ) -> io::Result<[u8; 32]> {
        let mut hash = Sha256::new();
        Self::stream(wire, path, expected, cancel, |bytes| {
            hash.update(bytes);
            checked(bytes.len() as u64);
            Ok(())
        })?;
        Ok(hash.finalize().into())
    }

    pub(super) fn stream(
        wire: &mut Wire,
        path: &Path,
        expected: Attr,
        cancel: &AtomicBool,
        mut visit: impl FnMut(&[u8]) -> io::Result<()>,
    ) -> io::Result<()> {
        let size = expected.size.ok_or_else(changed)?;
        if !expected.is_file()
            || wire.realpath(path, cancel)? != path
            || wire.stat(path, cancel)? != expected
        {
            return Err(changed());
        }
        let handle = wire.open(path, false, false, cancel)?;
        let result = (|| {
            if wire.fstat(&handle, cancel)? != expected {
                return Err(changed());
            }
            let mut offset = 0;

            while offset < size {
                let bytes = wire.read(&handle, offset, cancel)?;
                if bytes.is_empty() || bytes.len() as u64 > size - offset {
                    return Err(changed());
                }

                offset += bytes.len() as u64;
                visit(&bytes)?;
            }

            if wire.fstat(&handle, cancel)? != expected {
                return Err(changed());
            }
            Ok(())
        })();
        let closed = wire.close(&handle);
        result?;
        closed?;
        if wire.stat(path, cancel)? != expected {
            return Err(changed());
        }
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct Pending {
    pub(super) entries: BTreeMap<PathBuf, Receipt>,
}

impl Pending {
    pub(super) fn directory(
        &mut self,
        wire: &mut Wire,
        path: &Path,
        cancel: &AtomicBool,
    ) -> io::Result<()> {
        let metadata = wire.stat(path, cancel)?;
        if !metadata.is_dir() || wire.realpath(path, cancel)? != path {
            return Err(special());
        }
        self.entries.insert(
            path.to_owned(),
            Receipt {
                metadata,
                digest: None,
            },
        );
        Ok(())
    }

    pub(super) fn verify(
        &self,
        wire: &mut Wire,
        cancel: &AtomicBool,
        deep: bool,
    ) -> io::Result<()> {
        // Parents sort before their descendants. Never publish extra items
        // placed in a staging folder or descend through a substituted link.
        for (path, receipt) in &self.entries {
            receipt.verify(wire, path, cancel, deep)?;
            if receipt.digest.is_none() {
                for (name, _) in wire.list(path, cancel)? {
                    if !self.entries.contains_key(&path.join(name)) {
                        return Err(changed());
                    }
                }
            }
        }
        Ok(())
    }

    pub(super) fn discard(&self, wire: &mut Wire, root: &Path) -> bool {
        if !self.entries.contains_key(root) {
            return false;
        }
        // Keep cleanup within the existing wire deadline. When verification
        // cannot finish, preserve the stage and report it for manual recovery.
        wire.cleanup(|wire| {
            self.verify(wire, &CLEANUP, false)?;
            for (path, receipt) in self.entries.iter().rev() {
                let parent = path.parent().ok_or_else(changed)?;
                if wire.realpath(parent, &CLEANUP)? != parent {
                    return Err(changed());
                }
                receipt.verify(wire, path, &CLEANUP, true)?;
                wire.discard(path, receipt.digest.is_none())?;
            }
            Ok(())
        })
        .is_ok()
    }
}

struct Verification<'a> {
    report: &'a mut dyn FnMut(u64, u64),
    done: u64,
    total: u64,
}

impl Verification<'_> {
    fn advance(&mut self, count: u64) {
        self.done += count;
        (self.report)(self.done, self.total);
    }
}

struct Transfer<'a> {
    wire: &'a mut Wire,
    cancel: &'a AtomicBool,
    progress: &'a mut dyn FnMut(u64, u64, usize, usize),
    checked: Verification<'a>,
    published: usize,
    paused: Option<&'a AtomicBool>,
    checkpoint: Option<Checkpoint>,
    bytes: u64,
    plan: Plan,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum DownloadMode {
    Copy,
    Preview,
}

impl Transfer<'_> {
    fn published(&mut self) {
        self.published += 1;
        (self.progress)(
            self.bytes,
            self.plan.total,
            self.plan.skipped,
            self.published,
        );
    }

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
        (self.progress)(
            self.bytes,
            self.plan.total,
            self.plan.skipped,
            self.published,
        );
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
            let mut out = match &mut self.checkpoint {
                Some(checkpoint) => checkpoint.local_output(parent, created, &name, mode)?,
                None => open_at(
                    parent,
                    &name,
                    libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
                    mode,
                )?,
            };
            created.children.push(LocalEntry::new(name, &out)?);
            let item = created.children.last_mut().unwrap();
            let mut offset = 0u64;
            let mut hash = Sha256::new();
            item.content = Some((0, Sha256::digest([]).into()));
            let handle = self.wire.open(remote, false, false, self.cancel)?;
            let result = (|| {
                if self.wire.fstat(&handle, self.cancel)? != before {
                    return Err(changed());
                }
                if self.checkpoint.is_some() {
                    offset = resume::download_prefix(
                        self.wire,
                        &handle,
                        &mut out,
                        size,
                        &mut hash,
                        self.cancel,
                        self.checked.report,
                    )?;
                    if offset > 0 {
                        self.advance(offset as usize)?;
                    }
                }
                while offset < size {
                    let chunk = self.wire.read(&handle, offset, self.cancel)?;
                    if chunk.is_empty() {
                        break;
                    }
                    if chunk.len() as u64 > size - offset {
                        return Err(changed());
                    }
                    if self.checkpoint.is_some() {
                        let meta = out.metadata()?;
                        if !item.present(parent) || meta.nlink() != 1 || meta.len() != offset {
                            return Err(changed());
                        }
                    }
                    out.write_all(&chunk)?;
                    hash.update(&chunk);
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
            let digest: [u8; 32] = hash.finalize().into();
            item.content = Some((offset, digest));
            let closed = self.wire.close(&handle);
            result?;
            closed?;
            // SFTP v3 metadata can be identical across multiple revisions.
            // Reopen the current path and compare a second full read with
            // exactly what we wrote. This detects mixed reads, not snapshots.
            self.checked.advance(0);
            Receipt {
                metadata: before,
                digest: Some(digest),
            }
            .verify_bytes(self.wire, remote, self.cancel, digest, &mut |count| {
                self.checked.advance(count)
            })?;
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
        if self.paused.is_some_and(|flag| flag.load(Ordering::Acquire)) {
            let folder = remote.parent().ok_or_else(changed)?;
            pending.entries.get(folder).ok_or_else(changed)?.verify(
                self.wire,
                folder,
                self.cancel,
                false,
            )?;
        }
        let name = component(name)?;
        let mut input = local_source(parent, &name, node.stamp)?;
        let original = input.metadata()?;
        if original.is_dir() {
            self.wire.mkdir(remote, self.cancel)?;
            pending.directory(self.wire, remote, self.cancel)?;
            for (child, data) in &node.children {
                self.upload_one(&input, child, &remote.join(child), pending, depth + 1, data)?;
            }
        } else if original.is_file() {
            let handle = self
                .wire
                .open(remote, true, original.mode() & 0o100 != 0, self.cancel)?;
            let mut offset = 0u64;
            let mut hash = Sha256::new();
            let result = (|| {
                if let Some(checkpoint) = &mut self.checkpoint {
                    offset = checkpoint.upload_prefix(
                        self.wire,
                        remote,
                        &handle,
                        (&mut input, &mut hash),
                        self.cancel,
                        self.checked.report,
                    )?;
                    if offset > 0 {
                        self.advance(offset as usize)?;
                    }
                }
                let mut buffer = vec![0; CHUNK];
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
                    hash.update(&buffer[..n]);
                    offset += n as u64;
                    self.advance(n)?;
                }
                if offset != original.len() {
                    return Err(changed());
                }
                Ok(())
            })();
            // The path could have been replaced while the callback was paused.
            // Observe the writer even after cancellation, before closing it.
            let metadata = self.wire.cleanup(|wire| wire.fstat(&handle, &CLEANUP));
            let closed = self.wire.close(&handle);
            let metadata = metadata?;
            if !metadata.is_file() || metadata.size != Some(offset) {
                return Err(invalid(crate::tr::sftp::UPLOAD_SIZE_MISMATCH.get()));
            }
            pending.entries.insert(
                remote.to_owned(),
                Receipt {
                    metadata,
                    digest: Some(hash.finalize().into()),
                },
            );
            result?;
            closed?;
        } else {
            return Err(special());
        }
        if local_stat(parent, &name)? != node.stamp {
            return Err(changed());
        }
        Ok(())
    }
}

// Equal sizes and timestamps are not enough, particularly on SFTP v3
// where mtime only has second precision. Compare both open files and check
// that the original directory entries still identify the objects we read.
fn identical(
    wire: &mut Wire,
    (remote, expected): (&Path, Attr),
    (parent, name, stamp): (&File, &CString, LocalStamp),
    cancel: &AtomicBool,
    verify: &mut dyn FnMut(u64, u64),
) -> io::Result<bool> {
    if stamp.directory || !expected.is_file() || expected.size != Some(stamp.size) {
        return Ok(false);
    }
    let mut local = local_source(parent, name, stamp)?;
    let mut buffer = vec![0; CHUNK];
    let mut same = true;
    let mut checked = 0;
    Receipt::stream(wire, remote, expected, cancel, |bytes| {
        local.read_exact(&mut buffer[..bytes.len()])?;
        same &= &buffer[..bytes.len()] == bytes;
        checked += bytes.len() as u64;
        verify(checked, stamp.size);
        Ok(())
    })?;
    if local_stat(parent, name)? != stamp || !stamp.matches(&local.metadata()?) {
        return Err(changed());
    }
    Ok(same)
}

pub(super) fn validate_sources(sources: &[PathBuf]) -> io::Result<()> {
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

    #[cfg(test)]
    pub(crate) fn download_with_progress(
        &self,
        sources: &[PathBuf],
        target: &Path,
        cancel: &AtomicBool,
        mut progress: impl FnMut(u64, u64, usize),
    ) -> io::Result<()> {
        self.download_selected(
            sources,
            target,
            cancel,
            (|n, t, s, _| progress(n, t, s), |_, _| {}),
            DownloadMode::Copy,
            None,
        )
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
            (
                |bytes, _, _, _| {
                    if bytes > 0 {
                        progress(bytes)
                    }
                },
                |_, _| {},
            ),
            DownloadMode::Preview,
            None,
        )
    }

    fn download_selected(
        &self,
        sources: &[PathBuf],
        target: &Path,
        cancel: &AtomicBool,
        (mut progress, mut verify): (impl FnMut(u64, u64, usize, usize), impl FnMut(u64, u64)),
        mode: DownloadMode,
        guard: Option<&RemoteCopy>,
    ) -> io::Result<()> {
        check(cancel)?;
        validate_sources(sources)?;
        let target = fs::canonicalize(target)?;
        let parent = OpenOptions::new()
            .read(true)
            .custom_flags(DIR)
            .open(&target)?;
        if let Some(copy) = guard {
            let meta = parent.metadata()?;
            if (meta.dev(), meta.ino()) != copy.local_id {
                return Err(changed());
            }
        }
        let mut wire = self.lock(cancel)?;
        let mut plan = guard.map_or_else(Plan::default, |copy| Plan::with_options(&copy.options));
        if let Some(copy) = guard
            && wire.realpath(&copy.remote, cancel)? != copy.remote
        {
            return Err(changed());
        }
        let mut trees = plan.download(&mut wire, sources, mode, cancel)?;
        if let Some(copy) = guard {
            for (tree, expected) in trees.iter().zip(&copy.stamps) {
                let stamp = tree.stamp;
                if stamp.is_dir() != expected.directory
                    || expected.mode.is_some_and(|m| stamp.mode != Some(m))
                    || (!expected.directory && stamp.size != Some(expected.size))
                    || expected.modified.is_some_and(|time| {
                        stamp
                            .mtime
                            .map(|n| UNIX_EPOCH + Duration::from_secs(n as u64))
                            != Some(time)
                    })
                {
                    return Err(changed());
                }
            }
        }
        for (source, node) in sources.iter().zip(&mut trees) {
            check(cancel)?;
            if !node.selected {
                continue;
            }
            let name = component(source.file_name().unwrap())?;
            match platform_fs::stat_at(&parent, &name) {
                Ok(stat) => {
                    let stamp = LocalStamp::from_stat(&stat);
                    if guard.is_some_and(|copy| copy.options.skip_identical)
                        && stat.st_mode & libc::S_IFMT == libc::S_IFREG
                        && identical(
                            &mut wire,
                            (source, node.stamp),
                            (&parent, &name, stamp),
                            cancel,
                            &mut verify,
                        )?
                    {
                        plan.skip_file(node, stamp.size);
                        continue;
                    }
                    let destination = target.join(source.file_name().unwrap());
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        crate::tr::sftp::local_conflict(&destination.display()),
                    ));
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        let verify_total = plan
            .total
            .checked_mul(2)
            .ok_or_else(|| invalid(crate::tr::sftp::TRANSFER_SIZE_LIMIT.get()))?;
        progress(0, plan.total, plan.skipped, 0);
        let mut transfer = Transfer {
            wire: &mut wire,
            cancel,
            progress: &mut progress,
            checked: Verification {
                done: 0,
                total: verify_total,
                report: &mut verify,
            },
            published: 0,
            paused: None,
            bytes: 0,
            checkpoint: None,
            plan,
        };
        for (source, node) in sources.iter().zip(&trees) {
            check(cancel)?;
            if !node.selected {
                continue;
            }
            transfer.checkpoint = Checkpoint::open(guard, source, node.stamp.is_file())?;
            let mut stage = match &mut transfer.checkpoint {
                Some(checkpoint) => checkpoint.local_stage(&parent)?,
                None => LocalStage::new(&parent)?,
            };
            let result = transfer.download_one(
                source,
                &stage.dir,
                OsStr::new("item"),
                &mut stage.root,
                1,
                node,
            );
            stage.retain |= transfer.checkpoint.as_ref().is_some_and(|c| c.active);
            result?;
            stage.publish(source.file_name().unwrap(), cancel, guard, &mut |n| {
                transfer.checked.advance(n)
            })?;
            stage.retain = false;
            if let Some(checkpoint) = transfer.checkpoint.take() {
                checkpoint.finish();
            }
            if guard.is_some() {
                transfer.published();
            }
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

    #[cfg(test)]
    pub(crate) fn upload_with_progress(
        &self,
        sources: &[PathBuf],
        target: &Path,
        cancel: &AtomicBool,
        mut progress: impl FnMut(u64, u64, usize),
    ) -> io::Result<()> {
        self.upload_selected(
            sources,
            target,
            cancel,
            &AtomicBool::new(false),
            (|n, t, s, _| progress(n, t, s), |_, _| {}),
            None,
        )
    }

    #[cfg(test)]
    pub(crate) fn queued_transfer(
        &self,
        copy: &RemoteCopy,
        cancel: &AtomicBool,
        paused: &AtomicBool,
        progress: impl FnMut(u64, u64, usize, usize),
    ) -> io::Result<()> {
        self.transfer_with_verification(copy, cancel, paused, progress, |_, _| {})
    }

    pub(crate) fn transfer_with_verification(
        &self,
        copy: &RemoteCopy,
        cancel: &AtomicBool,
        paused: &AtomicBool,
        progress: impl FnMut(u64, u64, usize, usize),
        verify: impl FnMut(u64, u64),
    ) -> io::Result<()> {
        check(cancel)?;
        copy.check_local()?;
        let root = if copy.upload {
            &copy.local
        } else {
            &copy.remote
        };
        if copy.stamps.len() != copy.sources.len()
            || copy.sources.iter().any(|path| path.parent() != Some(root))
        {
            return Err(changed());
        }
        if copy.upload {
            self.upload_selected(
                &copy.sources,
                &copy.remote,
                cancel,
                paused,
                (progress, verify),
                Some(copy),
            )
        } else {
            self.download_selected(
                &copy.sources,
                &copy.local,
                cancel,
                (progress, verify),
                DownloadMode::Copy,
                Some(copy),
            )
        }
    }

    fn upload_selected(
        &self,
        sources: &[PathBuf],
        target: &Path,
        cancel: &AtomicBool,
        paused: &AtomicBool,
        (mut progress, mut verify): (impl FnMut(u64, u64, usize, usize), impl FnMut(u64, u64)),
        guard: Option<&RemoteCopy>,
    ) -> io::Result<()> {
        check(cancel)?;
        remote_path(target)?;
        validate_sources(sources)?;
        let mut wire = self.lock(cancel)?;
        let target = wire.realpath(target, cancel)?;
        if let Some(copy) = guard
            && copy.remote != target
        {
            return Err(changed());
        }
        if !wire.stat(&target, cancel)?.is_dir() {
            return Err(invalid(crate::tr::sftp::DESTINATION_REQUIRED.get()));
        }
        let mut plan = guard.map_or_else(Plan::default, |copy| Plan::with_options(&copy.options));
        let mut trees = plan.upload(sources, cancel)?;
        if let Some(copy) = guard {
            for ((path, expected), tree) in sources.iter().zip(&copy.stamps).zip(&trees) {
                check(cancel)?;
                let meta = fs::symlink_metadata(path)?;
                if !tree.stamp.matches(&meta)
                    || Some((meta.dev(), meta.ino())) != expected.id
                    || meta.is_dir() != expected.directory
                    || (!expected.directory && meta.len() != expected.size)
                    || expected
                        .modified
                        .is_some_and(|time| meta.modified().ok() != Some(time))
                {
                    return Err(changed());
                }
            }
        }
        for (source, node) in sources.iter().zip(&mut trees) {
            check(cancel)?;
            if !node.selected {
                continue;
            }
            let name = source.file_name().unwrap();
            let destination = target.join(name);
            remote_entry(&destination)?;
            match wire.stat(&destination, cancel) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
                Ok(stamp) => {
                    if guard.is_some_and(|copy| copy.options.skip_identical) && stamp.is_file() {
                        let parent = OpenOptions::new()
                            .read(true)
                            .custom_flags(DIR)
                            .open(source.parent().unwrap())?;
                        if identical(
                            &mut wire,
                            (&destination, stamp),
                            (&parent, &component(name)?, node.stamp),
                            cancel,
                            &mut verify,
                        )? {
                            let size = node.stamp.size;
                            plan.skip_file(node, size);
                            continue;
                        }
                    }
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        crate::tr::sftp::remote_conflict(&destination.display()),
                    ));
                }
            }
        }
        progress(0, plan.total, plan.skipped, 0);
        let mut transfer = Transfer {
            wire: &mut wire,
            cancel,
            progress: &mut progress,
            checked: Verification {
                done: 0,
                total: plan.total,
                report: &mut verify,
            },
            published: 0,
            paused: Some(paused),
            bytes: 0,
            checkpoint: None,
            plan,
        };
        for (source, node) in sources.iter().zip(&trees) {
            check(cancel)?;
            if !node.selected {
                continue;
            }
            if paused.swap(false, Ordering::AcqRel)
                && transfer.wire.realpath(&target, cancel)? != target
            {
                return Err(changed());
            }
            let parent = OpenOptions::new()
                .read(true)
                .custom_flags(DIR)
                .open(source.parent().unwrap())?;
            let name = source.file_name().unwrap();
            transfer.checkpoint = Checkpoint::open(guard, source, !node.stamp.directory)?;
            let stage = target.join(temporary_name(""));
            remote_entry(&stage)?;
            transfer.wire.mkdir(&stage, cancel)?;
            let mut pending = Pending::default();
            let result = (|| {
                pending.directory(transfer.wire, &stage, cancel)?;
                let item = stage.join("item");
                transfer.upload_one(&parent, name, &item, &mut pending, 1, node)?;
                if let Some(copy) = guard {
                    copy.check_local()?;
                }
                if transfer.checkpoint.is_some() {
                    // A pause during verification may invalidate an earlier
                    // block without changing the SFTP v3 metadata.
                    let file = &pending.entries[&item];
                    loop {
                        paused.store(false, Ordering::Release);
                        transfer.checked.total = node.stamp.size;
                        transfer.checked.done = 0;
                        transfer.checked.advance(0);
                        pending.verify(transfer.wire, cancel, false)?;
                        file.verify_bytes(
                            transfer.wire,
                            &item,
                            cancel,
                            file.digest.ok_or_else(changed)?,
                            &mut |n| transfer.checked.advance(n),
                        )?;
                        if !paused.load(Ordering::Acquire) {
                            break;
                        }
                    }
                    if local_stat(&parent, &component(name)?)? != node.stamp {
                        return Err(changed());
                    }
                    if let Some(copy) = guard {
                        copy.check_local()?;
                    }
                } else {
                    pending.verify(transfer.wire, cancel, paused.load(Ordering::Acquire))?;
                }
                transfer
                    .wire
                    .rename_checked(&item, &target.join(name), cancel, |wire| {
                        pending.entries[&stage].verify(wire, &stage, cancel, false)?;
                        pending.entries[&item].verify(wire, &item, cancel, false)
                    })
            })();
            if let Err(error) = result {
                if transfer.checkpoint.as_ref().is_some_and(|c| c.active) {
                    return Err(error);
                }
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
            if let Some(checkpoint) = transfer.checkpoint.take() {
                checkpoint.finish();
            }
            let cleaned = transfer.wire.cleanup(|wire| {
                pending.entries[&stage].verify(wire, &stage, &CLEANUP, false)?;
                wire.discard(&stage, true)
            });
            // A progress callback may pause. Clean up first, then account for
            // the successful rename even if removing the empty stage failed.
            if guard.is_some() {
                transfer.published();
            }
            if cleaned.is_err() {
                return Err(io::Error::other(crate::tr::sftp::cleanup_failed(
                    &stage.display(),
                )));
            }
        }
        Ok(())
    }
}

impl RemoteCopy {
    fn check_local(&self) -> io::Result<()> {
        if crate::operations::volume::identity(&self.local)? != self.local_id {
            return Err(io::Error::other(
                crate::tr::operations::DESTINATION_REPLACED.get(),
            ));
        }
        Ok(())
    }
}
