//! Archive panels index paths and metadata without retaining file bodies.
//! Libarchive only decodes data. Files are created by Rove under a fresh private root.
mod format;
#[cfg(test)]
mod read_tests;
mod reader;
pub(crate) mod rewrite;
mod seven;
mod staging;
#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) fn benchmark_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    tests::zip(entries)
}
pub(crate) mod transaction;
pub(crate) mod transfer;

use crate::files::{self, FileEntry};
pub(crate) use format::Format;
use reader::Reader;
pub(crate) use staging::Extraction;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{File, Metadata, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::SystemTime;

const MAX_ENTRIES: usize = 50_000;
const MAX_DEPTH: usize = 64;
const MAX_PATH: usize = 768;
const MAX_PATH_BYTES: usize = 16 * 1024 * 1024;
const MAX_FILE: u64 = 512 * 1024 * 1024;
const MAX_TOTAL: u64 = 2 * 1024 * 1024 * 1024;
const BLOCK: usize = 64 * 1024;

pub(crate) fn supports(path: &Path) -> bool {
    Format::from_path(path).is_some() || extension(path, "7z") || extension(path, "rar")
}

/// Only match private ZIP backups and extraction stages created by Rove.
pub(crate) fn private_directory(name: &std::ffi::OsStr) -> bool {
    let Some(name) = name.to_str() else {
        return false;
    };
    name.strip_prefix(".rove-zip-")
        .is_some_and(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        || name
            .strip_prefix(".rove-archive-")
            .is_some_and(|s| s.len() == 8 && s.bytes().all(|b| b.is_ascii_alphanumeric()))
}

fn extension(path: &Path, ext: &str) -> bool {
    path.extension()
        .is_some_and(|s| s.eq_ignore_ascii_case(ext))
}

/// A passphrase belongs to the open archive, never the session or F12.
pub(crate) struct Password(Vec<u8>);
impl Password {
    pub(crate) fn new(mut bytes: Vec<u8>) -> io::Result<Self> {
        if bytes.is_empty() || bytes.len() > 1024 || bytes.iter().any(|b| matches!(*b, 0 | 10 | 13))
        {
            bytes.fill(0);
            return Err(password_required(true));
        }
        bytes.push(0);
        Ok(Self(bytes))
    }
    fn bytes(&self) -> &[u8] {
        &self.0[..self.0.len() - 1]
    }
}
impl std::fmt::Debug for Password {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Password(<redacted>)")
    }
}
impl Drop for Password {
    fn drop(&mut self) {
        for value in self.0.iter_mut() {
            // SAFETY: this is a unique borrow of a byte in the live buffer.
            unsafe { std::ptr::write_volatile(value, 0) };
        }
    }
}
#[derive(Debug)]
struct Locked(bool);
impl std::fmt::Display for Locked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.0 {
            crate::tr::zip_actions::WRONG_KEY.get()
        } else {
            crate::tr::zip_actions::LOCKED.get()
        })
    }
}
impl std::error::Error for Locked {}
fn password_required(wrong: bool) -> io::Error {
    io::Error::other(Locked(wrong))
}
pub(crate) fn needs_password(e: &io::Error) -> bool {
    e.get_ref().is_some_and(|error| error.is::<Locked>())
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn check(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Relaxed) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            crate::tr::common::OPERATION_CANCELLED.get(),
        ));
    }
    Ok(())
}

fn changed() -> io::Error {
    invalid(crate::tr::archive::ARCHIVE_CHANGED.get())
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Stamp {
    dev: u64,
    inode: u64,
    len: u64,
    modified: (i64, i64),
    changed: (i64, i64),
    replaceable: bool,
}

impl From<Metadata> for Stamp {
    fn from(m: Metadata) -> Self {
        Self {
            dev: m.dev(),
            inode: m.ino(),
            len: m.len(),
            modified: (m.mtime(), m.mtime_nsec()),
            changed: (m.ctime(), m.ctime_nsec()),
            replaceable: m.is_file() && m.nlink() == 1 && m.mode() & 0o7200 == 0o200,
        }
    }
}

fn source_file(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() == 0 {
        return Err(invalid(crate::tr::archive::INVALID_INPUT_FILE.get()));
    }
    if meta.len() > MAX_TOTAL {
        return Err(invalid(crate::tr::archive::ARCHIVE_SIZE_LIMIT.get()));
    }
    Ok(file)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Member {
    directory: bool,
    size: u64,
    modified: Option<SystemTime>,
    executable: bool,
    explicit: bool,
}

#[derive(Debug, Default)]
struct Index {
    members: HashMap<PathBuf, Member>,
    children: HashMap<PathBuf, Vec<PathBuf>>,
}

#[derive(Default)]
struct Builder {
    index: Index,
    folded: HashSet<String>,
    path_bytes: usize,
    unpacked: u64,
}

// Keep spelling in the panel. Reserve the case- and normalization-insensitive
// name as well, so two archive paths cannot alias on a default macOS volume.
fn folded(path: &Path) -> String {
    let text = path
        .to_str()
        .expect("only validated UTF-8 members are indexed");
    crate::platform::fs::archive_key(text)
}

fn safe_path(raw: &str, directory: bool) -> io::Result<PathBuf> {
    if raw.is_empty()
        || raw.len() > MAX_PATH
        || raw.starts_with('/')
        || raw.contains(['\\', ':'])
        || raw.chars().any(char::is_control)
    {
        return Err(invalid(crate::tr::archive::INVALID_ENTRY_NAME.get()));
    }
    let mut name = raw;
    while let Some(rest) = name.strip_prefix("./") {
        name = rest;
    }
    if directory && (name.is_empty() || name == ".") {
        return Ok(PathBuf::new());
    }
    if directory {
        name = name.strip_suffix('/').unwrap_or(name);
    }
    for (depth, part) in name.split('/').enumerate() {
        if matches!(part, "" | "." | "..") || depth >= MAX_DEPTH || part.len() > 255 {
            return Err(invalid(crate::tr::archive::unsafe_path(&raw)));
        }
    }
    Ok(name.into())
}

impl Builder {
    fn insert(&mut self, path: PathBuf, member: Member) -> io::Result<()> {
        self.unpacked = self
            .unpacked
            .checked_add(member.size)
            .filter(|n| *n <= MAX_TOTAL)
            .ok_or_else(|| invalid(crate::tr::archive::EXTRACTED_SIZE_LIMIT.get()))?;
        if member.size > MAX_FILE {
            return Err(invalid(crate::tr::archive::ENTRY_SIZE_LIMIT.get()));
        }
        for parent in path
            .ancestors()
            .skip(1)
            .take_while(|p| !p.as_os_str().is_empty())
        {
            if let Some(record) = self.index.members.get(parent) {
                if !record.directory {
                    return Err(invalid(crate::tr::archive::file_as_parent(
                        &parent.display(),
                    )));
                }
                // Every indexed directory already has all its ancestors.
                break;
            }
            self.insert_one(
                parent.to_owned(),
                Member {
                    directory: true,
                    ..Default::default()
                },
            )?;
        }
        if let Some(old) = self.index.members.get_mut(&path) {
            if !old.explicit && member.directory {
                *old = member;
                return Ok(());
            }
            return Err(invalid(crate::tr::archive::duplicate_path(&path.display())));
        }
        self.insert_one(path, member)
    }

    fn insert_one(&mut self, path: PathBuf, member: Member) -> io::Result<()> {
        self.path_bytes += path.as_os_str().len();
        if self.path_bytes > MAX_PATH_BYTES || self.index.members.len() >= MAX_ENTRIES {
            return Err(invalid(crate::tr::archive::INDEX_LIMIT.get()));
        }
        if !self.folded.insert(folded(&path)) {
            return Err(invalid(crate::tr::archive::name_collision(&path.display())));
        }
        self.index
            .children
            .entry(path.parent().unwrap().to_owned())
            .or_default()
            .push(path.clone());
        self.index.members.insert(path, member);
        Ok(())
    }

    fn finish(mut self) -> Index {
        for list in self.index.children.values_mut() {
            list.sort_by_cached_key(|path| {
                (
                    !self.index.members[path].directory,
                    path.file_name().unwrap().to_string_lossy().to_lowercase(),
                )
            });
        }
        self.index
    }
}

// Keep the physical file private. The stable address is also used to
// identify an extraction for Undo after closing and reopening a nested ZIP.
#[derive(Debug)]
pub(crate) struct Nested {
    _guard: Arc<Extraction>,
    outer: PathBuf,
    address: PathBuf,
}

#[derive(Clone, Debug)]
pub(crate) struct Archive {
    path: PathBuf,
    stamp: Stamp,
    index: Arc<Index>,
    password: Option<Arc<Password>>,
    nested: Option<Arc<Nested>>,
}

impl Archive {
    pub(crate) fn open(path: &Path, cancel: &AtomicBool) -> io::Result<Self> {
        Self::read(path, None, None, cancel)
    }
    pub(crate) fn writable(&self) -> bool {
        self.stamp.replaceable
            && self.password.is_none()
            && self.nested.is_none()
            && extension(&self.path, "zip")
    }
    pub(crate) fn read(
        path: &Path,
        password: Option<Arc<Password>>,
        nested: Option<Arc<Nested>>,
        cancel: &AtomicBool,
    ) -> io::Result<Self> {
        check(cancel)?;
        if !supports(path) {
            return Err(invalid(crate::tr::archive::UNSUPPORTED_FORMAT.get()));
        }
        let file = source_file(path)?;
        let stamp = Stamp::from(file.metadata()?);
        let index = if let Some(key) = password
            .as_deref()
            .filter(|_| extension(path, "7z") || extension(path, "rar"))
        {
            seven::index(&file, path, key, cancel)?
        } else {
            let mut builder = Builder::default();
            let mut reader = match password.as_deref() {
                Some(key) => Reader::with_password(&file, path, cancel, Some(key))?,
                None => Reader::new(&file, path, cancel)?,
            };
            let mut buffer = vec![0; BLOCK];
            while let Some((name, record)) = reader.next(cancel)? {
                let size = record.size;
                if !name.as_os_str().is_empty() {
                    builder.insert(name, record)?;
                    check_expansion(builder.unpacked, stamp.len)?;
                }
                if reader.encrypted {
                    let mut done = 0;
                    loop {
                        check(cancel)?;
                        let count = reader
                            .read(&mut buffer)
                            .map_err(|_| password_required(true))?;
                        if count == 0 {
                            break;
                        }
                        done += count as u64;
                        if done > size {
                            return Err(invalid(crate::tr::archive::HEADER_SIZE_MISMATCH.get()));
                        }
                    }
                    if done != size {
                        return Err(password_required(true));
                    }
                } else {
                    reader.skip(cancel, &mut buffer)?;
                }
            }
            builder.finish()
        };
        let archive = Self {
            path: path.to_owned(),
            stamp,
            index: Arc::new(index),
            password,
            nested,
        };
        archive.verify(&file)?;
        check(cancel)?;
        Ok(archive)
    }

    pub(crate) fn has_directory(&self, path: &Path) -> bool {
        path.as_os_str().is_empty()
            || self
                .index
                .members
                .get(path)
                .is_some_and(|entry| entry.directory)
    }
    pub(crate) fn nested(
        &self,
        member: &Path,
        key: Option<Arc<Password>>,
        cancel: &AtomicBool,
    ) -> io::Result<Self> {
        let extracted = Arc::new(self.materialize(&[member.to_owned()], cancel)?);
        let path = extracted.paths.first().ok_or_else(changed)?.clone();
        let mut address = self.address().as_os_str().to_owned();
        address.push("!");
        let nested = Nested {
            _guard: extracted,
            outer: self.outer_path().to_owned(),
            address: PathBuf::from(address).join(member),
        };
        Self::read(&path, key, Some(Arc::new(nested)), cancel)
    }

    pub(crate) fn address(&self) -> &Path {
        self.nested.as_ref().map_or(&self.path, |n| &n.address)
    }
    pub(crate) fn outer_path(&self) -> &Path {
        self.nested.as_ref().map_or(&self.path, |n| &n.outer)
    }
    pub(crate) fn refreshed(
        &self,
        key: Option<Arc<Password>>,
        cancel: &AtomicBool,
    ) -> io::Result<Self> {
        Self::read(
            &self.path,
            key.or_else(|| self.password.clone()),
            self.nested.clone(),
            cancel,
        )
    }
    pub(crate) fn matches_member(&self, path: &Path, file_size: Option<u64>) -> bool {
        self.index
            .members
            .get(path)
            .is_some_and(|entry| (!entry.directory).then_some(entry.size) == file_size)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn entries(&self, subdir: &Path, show_hidden: bool) -> Vec<FileEntry> {
        self.entries_limited(subdir, show_hidden, usize::MAX)
    }

    pub(crate) fn entries_limited(
        &self,
        subdir: &Path,
        show_hidden: bool,
        limit: usize,
    ) -> Vec<FileEntry> {
        self.index
            .children
            .get(subdir)
            .into_iter()
            .flatten()
            .filter_map(|path| {
                let member = &self.index.members[path];
                let name = path.file_name()?.to_str()?;
                if !show_hidden && name.starts_with('.') {
                    return None;
                }
                Some(FileEntry {
                    path: path.clone(),
                    identity: None,
                    mode: None,
                    name: name.to_owned(),
                    is_dir: member.directory,
                    is_symlink: false,
                    size: member.size,
                    modified: member.modified,
                    kind: files::classify(path, member.directory),
                })
            })
            .take(limit)
            .collect()
    }

    pub(crate) fn check_current(&self) -> io::Result<()> {
        self.verify(&source_file(&self.path)?)
    }

    fn verify(&self, file: &File) -> io::Result<()> {
        if Stamp::from(file.metadata()?) != self.stamp
            || Stamp::from(std::fs::symlink_metadata(&self.path).map_err(|_| changed())?)
                != self.stamp
        {
            return Err(changed());
        }
        Ok(())
    }

    pub(crate) fn materialize(
        &self,
        selected: &[PathBuf],
        cancel: &AtomicBool,
    ) -> io::Result<Extraction> {
        self.materialize_with_progress(selected, cancel, |_, _| {})
    }

    pub(crate) fn materialize_with_progress(
        &self,
        selected: &[PathBuf],
        cancel: &AtomicBool,
        progress: impl FnMut(u64, u64),
    ) -> io::Result<Extraction> {
        self.unpack(selected, None, cancel, progress)
    }
    pub(super) fn materialize_in(
        &self,
        selected: &[PathBuf],
        destination: &Path,
        cancel: &AtomicBool,
    ) -> io::Result<Extraction> {
        self.unpack(selected, Some(destination), cancel, |_, _| {})
    }
    fn unpack(
        &self,
        selected: &[PathBuf],
        parent: Option<&Path>,
        cancel: &AtomicBool,
        mut progress: impl FnMut(u64, u64),
    ) -> io::Result<Extraction> {
        check(cancel)?;
        let file = source_file(&self.path).map_err(|_| changed())?;
        self.verify(&file)?;
        let mut output = match parent {
            Some(dir) => Extraction::new_in(dir)?,
            None => Extraction::new()?,
        };
        let mut wanted = BTreeMap::new();
        let mut roots = HashSet::new();
        let mut total = 0;
        if selected.is_empty() {
            return Err(invalid(crate::tr::archive::SELECTION_REQUIRED.get()));
        }
        for source in selected {
            check(cancel)?;
            let (source, _) = self
                .index
                .members
                .get_key_value(source)
                .ok_or_else(|| invalid(crate::tr::archive::MISSING_PATH.get()))?;
            let target = PathBuf::from(source.file_name().unwrap());
            if !roots.insert(folded(&target)) {
                return Err(invalid(crate::tr::archive::DUPLICATE_SELECTION_NAMES.get()));
            }
            output.paths.push(output.root().join(&target));
            let mut queue = vec![(source, target)];
            while let Some((source, target)) = queue.pop() {
                check(cancel)?;
                if wanted.insert(source.as_path(), target.clone()).is_some() {
                    return Err(invalid(crate::tr::archive::OVERLAPPING_SELECTION.get()));
                }
                total += self.index.members[source].size;
                if let Some(children) = self.index.children.get(source) {
                    for child in children {
                        queue.push((child, target.join(child.file_name().unwrap())));
                    }
                }
            }
        }
        progress(0, total);
        // BTreeMap path order creates parents first, even for ZIPs with no
        // explicit directory records or a directory listed after its children.
        for (source, target) in &wanted {
            check(cancel)?;
            if self.index.members[*source].directory {
                output.mkdir(target)?;
            }
        }
        wanted.retain(|source, _| !self.index.members[*source].directory);
        if let Some(key) = self
            .password
            .as_deref()
            .filter(|_| extension(&self.path, "7z") || extension(&self.path, "rar"))
        {
            let mut done = 0;
            for (name, target) in wanted {
                check(cancel)?;
                let record = &self.index.members[name];
                let mut out = output.create_file(&target, record.executable)?;
                seven::extract(
                    &file,
                    &self.path,
                    key,
                    (name, record.size),
                    &mut out,
                    cancel,
                    &mut |n| {
                        done += n;
                        progress(done, total);
                    },
                )?;
                if out.metadata()?.len() != record.size {
                    return Err(changed());
                }
                if let Some(modified) = record.modified {
                    let _ = out.set_modified(modified);
                }
            }
        } else if !wanted.is_empty() {
            let mut reader =
                Reader::with_password(&file, &self.path, cancel, self.password.as_deref())?;
            let mut buffer = vec![0; BLOCK];
            let mut done = 0;
            while !wanted.is_empty() {
                let Some((name, record)) = reader.next(cancel)? else {
                    return Err(changed());
                };
                if name.as_os_str().is_empty() {
                    reader.skip(cancel, &mut buffer)?;
                    continue;
                }
                if self.index.members.get(&name) != Some(&record) {
                    return Err(changed());
                }
                if let Some(target) = wanted.remove(name.as_path()) {
                    let mut out = output.create_file(&target, record.executable)?;
                    let mut written = 0u64;
                    loop {
                        check(cancel)?;
                        let read = reader.read(&mut buffer)?;
                        if read == 0 {
                            break;
                        }
                        written += read as u64;
                        if written > record.size {
                            return Err(invalid(crate::tr::archive::HEADER_SIZE_MISMATCH.get()));
                        }
                        out.write_all(&buffer[..read])?;
                        done += read as u64;
                        progress(done, total);
                    }
                    if written != record.size {
                        return Err(invalid(crate::tr::archive::TRUNCATED_ENTRY.get()));
                    }
                    if let Some(modified) = record.modified {
                        let _ = out.set_modified(modified);
                    }
                } else {
                    reader.skip(cancel, &mut buffer)?;
                }
            }
        }
        self.verify(&file)?;
        check(cancel)?;
        Ok(output)
    }
}

fn check_expansion(unpacked: u64, compressed: u64) -> io::Result<()> {
    if unpacked > 16 * 1024 * 1024 && unpacked > compressed.saturating_mul(512) {
        return Err(invalid(crate::tr::archive::COMPRESSION_RATIO_LIMIT.get()));
    }
    Ok(())
}
