//! Build a bounded snapshot before creating any staging area. Reuse the tree
//! during transfer so an accurate total does not require listing folders twice.
use super::{
    DIR, DownloadMode, MAX_DEPTH, MAX_ENTRIES, Wire, changed, check, component, invalid,
    local_names, local_source, local_stat, remote_entry, special, too_many,
};
use crate::sftp::{MAX_PREVIEW_BYTES, wire::Attr};
use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

// Only recognize names Rove actually generates. An ordinary file with the same
// name, an explicitly selected root and unrelated dot directories still copy.
fn private_folder(name: &OsStr) -> bool {
    let Some(name) = name.to_str().and_then(|s| s.strip_prefix(".rove-")) else {
        return false;
    };
    let hex = |s: &str| !s.is_empty() && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if let Some(suffix) = name.strip_prefix("sftp-") {
        let nonce = suffix
            .strip_prefix("trash-")
            .or_else(|| suffix.strip_prefix("edit-"))
            .unwrap_or(suffix);
        return nonce.len() == 32 && hex(nonce);
    }
    // Local recovery folders carry a Unix nanosecond timestamp and a serial.
    if let Some(rest) = name.strip_prefix("operation-") {
        let mut parts = rest.split('-');
        return matches!((parts.next(), parts.next(), parts.next(), parts.next()),
            (Some(pid), Some(stamp), Some(serial), None) if stamp.len() == 19 && digits(pid) && digits(stamp) && digits(serial));
    }
    let Some(rest) = name
        .strip_prefix("sync-backup-")
        .or_else(|| name.strip_prefix("rename-"))
        .or_else(|| name.strip_prefix("ai-recovery-"))
    else {
        return false;
    };
    let Some((stamp, rest)) = rest.split_once('-') else {
        return false;
    };
    stamp.len() == 16
        && hex(stamp)
        && if name.starts_with("ai-recovery-") {
            rest.split_once('-')
                .is_some_and(|(pid, serial)| hex(pid) && hex(serial))
        } else {
            hex(rest)
        }
}

pub(super) struct Node<T> {
    pub stamp: T,
    pub children: Vec<(OsString, Node<T>)>,
}

#[derive(PartialEq, Eq, Clone, Copy)]
pub(super) struct LocalStamp {
    dev: u64,
    ino: u64,
    size: u64,
    mtime: (i64, i64),
    ctime: (i64, i64),
    directory: bool,
}

impl LocalStamp {
    pub fn from_stat(stat: &libc::stat) -> Self {
        Self {
            dev: crate::platform::fs::device_number(stat.st_dev),
            ino: stat.st_ino,
            size: stat.st_size as u64,
            mtime: (stat.st_mtime, stat.st_mtime_nsec),
            ctime: (stat.st_ctime, stat.st_ctime_nsec),
            directory: stat.st_mode & libc::S_IFMT == libc::S_IFDIR,
        }
    }

    pub fn matches(self, meta: &std::fs::Metadata) -> bool {
        self.dev == meta.dev()
            && self.ino == meta.ino()
            && self.size == meta.len()
            && self.mtime == (meta.mtime(), meta.mtime_nsec())
            && self.ctime == (meta.ctime(), meta.ctime_nsec())
            && self.directory == meta.is_dir()
    }
}

#[derive(Default)]
pub(super) struct Plan {
    pub total: u64,
    pub skipped: usize,
    entries: usize,
    names: usize,
}

impl Plan {
    fn add(&mut self, size: u64) -> io::Result<()> {
        self.total = self
            .total
            .checked_add(size)
            .ok_or_else(|| invalid(crate::tr::sftp::TRANSFER_SIZE_LIMIT.get()))?;
        Ok(())
    }

    // Reserve all children before descending. A recursive stack also holds the
    // unprocessed siblings in each directory, not just the current member.
    fn reserve(&mut self, count: usize, bytes: usize) -> io::Result<()> {
        self.entries += count;
        self.names += bytes;
        if self.entries > MAX_ENTRIES || self.names > 32 * 1024 * 1024 {
            return Err(too_many());
        }
        Ok(())
    }

    pub fn upload(
        &mut self,
        sources: &[PathBuf],
        cancel: &AtomicBool,
    ) -> io::Result<Vec<Node<LocalStamp>>> {
        self.reserve(sources.len(), 0)?;
        sources
            .iter()
            .map(|source| {
                check(cancel)?;
                let parent = OpenOptions::new()
                    .read(true)
                    .custom_flags(DIR)
                    .open(source.parent().unwrap())?;
                let name = source.file_name().unwrap();
                let stamp = local_stat(&parent, &component(name)?)?;
                self.local_node(&parent, name, stamp, 1, cancel)
            })
            .collect()
    }

    fn local_node(
        &mut self,
        parent: &File,
        name: &OsStr,
        stamp: LocalStamp,
        depth: usize,
        cancel: &AtomicBool,
    ) -> io::Result<Node<LocalStamp>> {
        if depth > MAX_DEPTH {
            return Err(too_many());
        }
        let mut children = Vec::new();
        if stamp.directory {
            let dir = local_source(parent, &component(name)?, stamp)?;
            let names = local_names(&dir, cancel)?;
            self.reserve(names.len(), names.iter().map(|s| s.len()).sum())?;
            for name in names {
                check(cancel)?;
                let child = local_stat(&dir, &component(&name)?)?;
                if child.directory && private_folder(&name) {
                    self.skipped += 1;
                    continue;
                }
                let node = self.local_node(&dir, &name, child, depth + 1, cancel)?;
                children.push((name, node));
            }
        } else {
            self.add(stamp.size)?;
        }
        Ok(Node { stamp, children })
    }

    pub fn download(
        &mut self,
        wire: &mut Wire,
        sources: &[PathBuf],
        mode: DownloadMode,
        cancel: &AtomicBool,
    ) -> io::Result<Vec<Node<Attr>>> {
        self.reserve(sources.len(), 0)?;
        sources
            .iter()
            .map(|source| {
                let stamp = wire.stat(source, cancel)?;
                if mode == DownloadMode::Preview
                    && (!stamp.is_file() || stamp.size.is_none_or(|size| size > MAX_PREVIEW_BYTES))
                {
                    return Err(invalid(crate::tr::sftp::PREVIEW_REQUIREMENTS.get()));
                }
                self.remote_node(wire, source, stamp, 1, cancel)
            })
            .collect()
    }

    fn remote_node(
        &mut self,
        wire: &mut Wire,
        path: &Path,
        mut stamp: Attr,
        depth: usize,
        cancel: &AtomicBool,
    ) -> io::Result<Node<Attr>> {
        remote_entry(path)?;
        if depth > MAX_DEPTH {
            return Err(too_many());
        }
        let mut children = Vec::new();
        if stamp.is_dir() {
            if wire.realpath(path, cancel)? != path {
                return Err(special());
            }
            let entries = wire.list(path, cancel)?;
            self.reserve(entries.len(), entries.iter().map(|(s, _)| s.len()).sum())?;
            for (name, attr) in entries {
                check(cancel)?;
                if attr.is_dir() && private_folder(&name) {
                    self.skipped += 1;
                    continue;
                }
                let node = self.remote_node(wire, &path.join(&name), attr, depth + 1, cancel)?;
                children.push((name, node));
            }
        } else if stamp.is_file() {
            // Some servers omit the size in READDIR replies. Ask for LSTAT
            // only in that case, and always revalidate on the way to OPEN.
            if stamp.size.is_none() {
                stamp = wire.stat(path, cancel)?;
                if !stamp.is_file() {
                    return Err(changed());
                }
            }
            self.add(
                stamp
                    .size
                    .ok_or_else(|| invalid(crate::tr::sftp::MISSING_FILE_SIZE.get()))?,
            )?;
        } else {
            return Err(special());
        }
        Ok(Node { stamp, children })
    }
}
