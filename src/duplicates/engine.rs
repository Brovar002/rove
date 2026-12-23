//! Exact duplicates only. A matching length and hash qualify a pair for a
//! byte comparison. Neither fact is sufficient to move an item to Trash.
use crate::files::protected_entry as protected;
use crate::operations::{OperationJob, OperationKind, OperationRequest, journal::Batch};
use crate::platform::fs;
use crate::tr::duplicates as tr;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::ffi::CString;
use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use std::time::{Duration, Instant};

const MAX_ENTRIES: usize = 250_000;
const MAX_DEPTH: usize = 96;
const MAX_PATH_BYTES: usize = 64 * 1024 * 1024;
const BLOCK: usize = 128 * 1024;
type Id = (u64, u64);
type Hash = [u8; 32];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Stamp {
    id: Id,
    size: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

// Do not descend into opaque application and document packages, including
// packages that are incomplete or not yet registered with Launch Services.
#[cfg(target_os = "macos")]
fn package(path: &Path) -> bool {
    use objc2_foundation::{NSURL, NSURLIsPackageKey};
    if path.extension().is_some_and(|ext| {
        [
            "app",
            "photoslibrary",
            "photolibrary",
            "bundle",
            "framework",
            "plugin",
            "pages",
            "numbers",
            "key",
            "rtfd",
            "xcodeproj",
            "xcworkspace",
            "pkg",
            "sparsebundle",
            "appex",
        ]
        .iter()
        .any(|suffix| ext.as_bytes().eq_ignore_ascii_case(suffix.as_bytes()))
    }) {
        return true;
    }
    objc2::rc::autoreleasepool(|_| {
        let Some(url) = NSURL::from_directory_path(path) else {
            return true;
        };
        let mut value = None;
        // SAFETY: NSURLIsPackageKey returns an NSNumber and the resource
        // value is retained until after the boolValue message.
        unsafe {
            if url
                .getResourceValue_forKey_error(&mut value, NSURLIsPackageKey)
                .is_err()
            {
                return true;
            }
            value.is_none_or(|number| objc2::msg_send![&*number, boolValue])
        }
    })
}
#[cfg(not(target_os = "macos"))]
fn package(_: &Path) -> bool {
    false
}

#[derive(Debug)]
struct UncheckedFork;
impl std::fmt::Display for UncheckedFork {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(crate::tr::review::FORK_SKIPPED.get())
    }
}
impl std::error::Error for UncheckedFork {}

#[cfg(target_os = "macos")]
fn check_resource_fork(file: &File) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    // SAFETY: a zero-size query needs no buffer. Inspect the same open
    // file we compare, including during the last check before Trash.
    let len = unsafe {
        libc::fgetxattr(
            file.as_raw_fd(),
            c"com.apple.ResourceFork".as_ptr(),
            std::ptr::null_mut(),
            0,
            0,
            0,
        )
    };
    if len == 0 || (len < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::ENOATTR)) {
        Ok(())
    } else {
        Err(io::Error::other(UncheckedFork))
    }
}

impl Stamp {
    fn matches(self, file: &File) -> io::Result<()> {
        #[cfg(target_os = "macos")]
        check_resource_fork(file)?;
        let m = file.metadata()?;
        if m.is_file()
            && m.nlink() == 1
            && (m.dev(), m.ino()) == self.id
            && m.len() == self.size
            && (m.mtime(), m.mtime_nsec()) == self.modified
            && (m.ctime(), m.ctime_nsec()) == self.changed
        {
            Ok(())
        } else {
            Err(stale())
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct Item {
    pub path: PathBuf,
    parent: Id,
    stamp: Stamp,
}

fn stale() -> io::Error {
    io::Error::other(tr::LOST.get())
}

fn check(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Acquire) {
        return Err(io::ErrorKind::Interrupted.into());
    }
    Ok(())
}

impl Item {
    pub fn stamp_size(&self) -> u64 {
        self.stamp.size
    }
    fn open(&self) -> io::Result<File> {
        let dir = self.path.parent().ok_or_else(stale)?;
        // A replaced parent could otherwise redirect a previously approved path.
        if dir.canonicalize()? != dir {
            return Err(stale());
        }
        let parent = open_folder(dir)?;
        if id_of(&parent)? != self.parent {
            return Err(stale());
        }
        let name = CString::new(self.path.file_name().ok_or_else(stale)?.as_bytes())?;
        let file = fs::open_at(&parent, &name, libc::O_RDONLY, 0)?;
        self.stamp.matches(&file)?;
        Ok(file)
    }

    fn digest(
        &self,
        buf: &mut [u8],
        cancel: &AtomicBool,
        mut advance: impl FnMut(u64),
    ) -> io::Result<Hash> {
        let mut file = self.open()?;
        let mut h = Sha256::new();
        let mut remaining = self.stamp.size;
        while remaining != 0 {
            check(cancel)?;
            let n = remaining.min(buf.len() as u64) as usize;
            file.read_exact(&mut buf[..n])?;
            h.update(&buf[..n]);
            advance(n as u64);
            remaining -= n as u64;
        }
        self.stamp.matches(&file)?;
        Ok(h.finalize().into())
    }
}

fn open_folder(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
}

fn id_of(file: &File) -> io::Result<Id> {
    let m = file.metadata()?;
    Ok((m.dev(), m.ino()))
}

fn equal(
    keeper: &Item,
    copy: &Item,
    buffers: &mut [u8],
    cancel: &AtomicBool,
    mut advance: impl FnMut(u64),
) -> io::Result<bool> {
    check(cancel)?;
    if keeper.stamp.id == copy.stamp.id || keeper.stamp.size != copy.stamp.size {
        return Ok(false);
    }
    let mut a = keeper.open()?;
    let mut b = copy.open()?;
    let (left, right) = buffers.split_at_mut(BLOCK);
    let mut remaining = keeper.stamp.size;
    while remaining != 0 {
        check(cancel)?;
        let n = remaining.min(BLOCK as u64) as usize;
        a.read_exact(&mut left[..n])?;
        b.read_exact(&mut right[..n])?;
        advance(n as u64);
        if left[..n] != right[..n] {
            return Ok(false);
        }
        remaining -= n as u64;
    }
    keeper.stamp.matches(&a)?;
    copy.stamp.matches(&b)?;
    check(cancel)?;
    Ok(true)
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Phase {
    #[default]
    Folders,
    Hashing,
    Comparing,
    Verifying,
    Trashing,
}

#[derive(Clone, Copy, Default)]
pub(super) struct Progress {
    pub phase: Phase,
    pub bytes: u64,
    pub total_bytes: u64,
    pub done: usize,
    pub total: usize,
    pub files: usize,
    pub skipped: usize,
    pub resource_forks: usize,
    pub limited: bool,
}

#[derive(Debug)]
pub(super) struct Group {
    pub items: Vec<Item>,
    pub size: u64,
}
impl Group {
    pub fn extra(&self) -> u64 {
        self.size.saturating_mul((self.items.len() - 1) as u64)
    }
}

struct Scanner<'a> {
    cancel: &'a AtomicBool,
    hidden: bool,
    progress: Progress,
    report: &'a mut dyn FnMut(Progress),
    last: Instant,
    remaining: usize,
    path_bytes: usize,
    seen: HashSet<Id>,
    items: Vec<Item>,
}

impl Scanner<'_> {
    fn advance(&mut self, n: u64) {
        self.progress.bytes = self.progress.bytes.saturating_add(n);
        if self.last.elapsed() >= Duration::from_millis(100) {
            (self.report)(self.progress);
            self.last = Instant::now();
        }
    }

    fn tick(&mut self) -> io::Result<()> {
        check(self.cancel)?;
        self.advance(0);
        Ok(())
    }

    fn walk(&mut self, path: &Path, dir: &File, parent: Id, depth: usize) -> io::Result<()> {
        fs::for_each_name(dir, |name| {
            self.tick()?;
            if !self.progress.limited && self.remaining == 0 {
                self.progress.limited = true;
            }
            if self.progress.limited {
                return Err(io::ErrorKind::Interrupted.into());
            }
            self.remaining -= 1;
            if protected(name) || (!self.hidden && name.as_bytes().starts_with(b".")) {
                return Ok(());
            }
            let name_c = CString::new(name.as_bytes())?;
            let Ok(stat) = fs::stat_at(dir, &name_c) else {
                self.progress.skipped += 1;
                return Ok(());
            };
            let id = (fs::device_number(stat.st_dev), stat.st_ino);
            let mode = stat.st_mode & libc::S_IFMT;
            if id.0 != parent.0
                || (mode != libc::S_IFDIR && mode != libc::S_IFREG)
                || (mode == libc::S_IFREG && stat.st_nlink != 1)
                || !self.seen.insert(id)
            {
                self.progress.skipped += 1;
                return Ok(());
            }
            let child_path = path.join(name);
            if mode == libc::S_IFDIR {
                if depth >= MAX_DEPTH || package(&child_path) {
                    self.progress.skipped += 1;
                } else {
                    let descend = fs::open_at(dir, &name_c, libc::O_RDONLY | libc::O_DIRECTORY, 0)
                        .and_then(|child| {
                            if id_of(&child)? != id {
                                return Err(stale());
                            }
                            self.walk(&child_path, &child, id, depth + 1)
                        });
                    if let Err(error) = descend {
                        if self.progress.limited || self.cancel.load(Ordering::Acquire) {
                            return Err(error);
                        }
                        self.progress.skipped += 1;
                    }
                }
            } else {
                self.path_bytes += child_path.as_os_str().len();
                if self.path_bytes > MAX_PATH_BYTES {
                    self.progress.limited = true;
                    return Err(io::ErrorKind::Interrupted.into());
                }
                self.progress.files += 1;
                self.items.push(Item {
                    path: child_path,
                    parent,
                    stamp: Stamp {
                        id,
                        size: stat.st_size as u64,
                        modified: (stat.st_mtime, stat.st_mtime_nsec),
                        changed: (stat.st_ctime, stat.st_ctime_nsec),
                    },
                });
            }
            Ok(())
        })
    }

    fn groups(&mut self) -> io::Result<Vec<Group>> {
        let mut items = std::mem::take(&mut self.items);
        let mut counts = HashMap::<u64, usize>::new();
        for item in &items {
            *counts.entry(item.stamp.size).or_default() += 1;
        }
        items.retain(|item| counts[&item.stamp.size] > 1);
        drop(counts);
        let mut buffers = vec![0; BLOCK * 2];
        self.progress.phase = Phase::Hashing;
        self.progress.total = items.len();
        self.progress.total_bytes = items
            .iter()
            .map(|item| item.stamp.size)
            .fold(0, u64::saturating_add);
        (self.report)(self.progress);
        let cancel = self.cancel;
        let mut by_hash = HashMap::<(u64, Hash), Vec<Item>>::new();
        for item in items {
            self.tick()?;
            match item.digest(&mut buffers, cancel, |n| self.advance(n)) {
                Ok(hash) => by_hash
                    .entry((item.stamp.size, hash))
                    .or_default()
                    .push(item),
                Err(error) => {
                    if error
                        .get_ref()
                        .is_some_and(|inner| inner.is::<UncheckedFork>())
                    {
                        self.progress.resource_forks += 1;
                    }
                    self.progress.skipped += 1;
                }
            }
            self.progress.done += 1;
        }
        check(self.cancel)?;
        self.progress.phase = Phase::Comparing;
        self.progress.done = 0;
        self.progress.total = by_hash.values().map(|list| list.len() - 1).sum();
        self.progress.bytes = 0;
        self.progress.total_bytes = by_hash
            .iter()
            .map(|((size, _), items)| size.saturating_mul((items.len() - 1) as u64))
            .fold(0, u64::saturating_add);
        (self.report)(self.progress);
        let mut groups = Vec::new();
        for ((size, _), mut copies) in by_hash {
            if copies.len() < 2 {
                continue;
            }
            // A stable, shallow path is the initial keeper. Never infer age or originality.
            copies.sort_unstable_by(|a, b| {
                a.path
                    .components()
                    .count()
                    .cmp(&b.path.components().count())
                    .then_with(|| a.path.cmp(&b.path))
            });
            let mut candidates = copies.into_iter();
            let first = candidates.next().unwrap();
            let mut verified = vec![first];
            for item in candidates {
                self.tick()?;
                if matches!(
                    equal(&verified[0], &item, &mut buffers, cancel, |n| self
                        .advance(n)),
                    Ok(true)
                ) {
                    verified.push(item);
                } else {
                    self.progress.skipped += 1;
                }
                self.progress.done += 1;
            }
            if verified.len() > 1 {
                groups.push(Group {
                    items: verified,
                    size,
                });
            }
        }
        check(self.cancel)?;
        groups.sort_unstable_by(|a, b| {
            b.extra()
                .cmp(&a.extra())
                .then_with(|| a.items[0].path.cmp(&b.items[0].path))
        });
        Ok(groups)
    }
}

pub(super) fn scan(
    root: &Path,
    hidden: bool,
    cancel: &AtomicBool,
    mut report: impl FnMut(Progress),
) -> io::Result<(Vec<Group>, Progress)> {
    check(cancel)?;
    let dir = open_folder(root)?;
    let parent = id_of(&dir)?;
    let root = root.canonicalize()?;
    if root.ancestors().any(package) {
        return Err(io::Error::other(crate::tr::review::PACKAGE_ROOT.get()));
    }
    if root.iter().any(protected) {
        return Err(io::Error::other(tr::RESERVED.get()));
    }
    let mut scan = Scanner {
        cancel,
        hidden,
        progress: Progress::default(),
        report: &mut report,
        last: Instant::now(),
        remaining: MAX_ENTRIES,
        path_bytes: 0,
        seen: HashSet::from([parent]),
        items: Vec::new(),
    };
    if let Err(error) = scan.walk(&root, &dir, parent, 0) {
        check(cancel)?;
        if !scan.progress.limited {
            return Err(error);
        }
    }
    scan.seen.clear();
    let groups = scan.groups()?;
    Ok((groups, scan.progress))
}

// Keep only marked items and their explicit protected siblings in the job.
#[derive(Clone)]
pub(super) struct Pair {
    pub keeper: Item,
    pub copy: Item,
}

impl Pair {
    fn verify(
        &self,
        buffers: &mut [u8],
        cancel: &AtomicBool,
        advance: impl FnMut(u64),
    ) -> io::Result<()> {
        if !equal(&self.keeper, &self.copy, buffers, cancel, advance)? {
            return Err(stale());
        }
        self.recheck(cancel)
    }
    // A parent may change during comparison or while writing a Trash receipt.
    fn recheck(&self, cancel: &AtomicBool) -> io::Result<()> {
        check(cancel)?;
        self.keeper.open()?;
        self.copy.open()?;
        check(cancel)
    }
}

fn preflight(
    pairs: &[Pair],
    cancel: &AtomicBool,
    report: &mut impl FnMut(Progress),
) -> io::Result<Vec<u8>> {
    if pairs.is_empty() || pairs.len() > crate::operations::journal::MAX_ACTIONS {
        return Err(stale());
    }
    let mut ids = HashSet::new();
    for pair in pairs {
        if !ids.insert(pair.copy.stamp.id) {
            return Err(stale());
        }
    }
    let mut buffers = vec![0; BLOCK * 2];
    let mut progress = Progress {
        phase: Phase::Verifying,
        total: pairs.len(),
        total_bytes: pairs
            .iter()
            .map(|pair| pair.copy.stamp.size)
            .fold(0, u64::saturating_add),
        ..Default::default()
    };
    report(progress);
    let mut last = Instant::now();
    for (index, pair) in pairs.iter().enumerate() {
        if ids.contains(&pair.keeper.stamp.id) {
            return Err(stale());
        }
        progress.done = index;
        pair.verify(&mut buffers, cancel, |n| {
            progress.bytes = progress.bytes.saturating_add(n);
            if last.elapsed() >= Duration::from_millis(100) {
                report(progress);
                last = Instant::now();
            }
        })?;
    }
    Ok(buffers)
}

pub(super) fn recycle(
    pairs: Vec<Pair>,
    cancel: Arc<AtomicBool>,
    mut report: impl FnMut(Progress),
) -> io::Result<(crate::operations::OperationSnapshot, Batch)> {
    let buffers = Mutex::new(preflight(&pairs, &cancel, &mut report)?);
    let total_bytes = pairs
        .iter()
        .map(|pair| pair.copy.stamp.size)
        .fold(0, u64::saturating_add);
    let request = OperationRequest {
        kind: OperationKind::Trash,
        sources: pairs.iter().map(|pair| pair.copy.path.clone()).collect(),
        source_ids: Some(Arc::new(
            pairs
                .iter()
                .map(|pair| (pair.copy.path.clone(), pair.copy.stamp.id))
                .collect(),
        )),
        destination: PathBuf::new(),
        archive: None,
    };
    let by_path = pairs
        .into_iter()
        .map(|p| (p.copy.path.clone(), p))
        .collect::<HashMap<_, _>>();
    let by_path = Arc::new(by_path);
    let bytes = Arc::new(AtomicU64::new(0));
    let job = OperationJob::start_checked_trash(
        request,
        {
            let token = cancel.clone();
            let by_path = by_path.clone();
            let bytes = bytes.clone();
            move |path| {
                let pair = by_path.get(path).ok_or_else(stale)?;
                let mut buffer = buffers.lock().map_err(|_| stale())?;
                pair.verify(&mut buffer, &token, |n| {
                    bytes.fetch_add(n, Ordering::Relaxed);
                })
            }
        },
        {
            let token = cancel.clone();
            move |path| by_path.get(path).ok_or_else(stale)?.recheck(&token)
        },
    )?;
    loop {
        if cancel.load(Ordering::Acquire) {
            job.cancel();
        }
        let snapshot = job.snapshot();
        if snapshot.finished {
            return Ok((snapshot, job.take_undo()));
        }
        report(Progress {
            phase: Phase::Trashing,
            bytes: bytes.load(Ordering::Relaxed),
            total_bytes,
            done: snapshot.completed_items,
            total: snapshot.total_items,
            ..Default::default()
        });
        std::thread::sleep(Duration::from_millis(55));
    }
}

#[cfg(test)]
mod tests;
