//! Resolve each name against one directory descriptor. This avoids
//! traversing the absolute path for every metadata read on deep trees.
use crate::files::{FileEntry, FileKind, classify, populate_metadata};
use crate::platform::fs;
use std::ffi::{CStr, OsStr};
use std::fs::File;
use std::io;
use std::num::NonZeroU16;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

fn modified(secs: i64, nanos: i64) -> Option<SystemTime> {
    let delta = Duration::from_secs(secs.unsigned_abs());
    let seconds = if secs < 0 {
        SystemTime::UNIX_EPOCH.checked_sub(delta)
    } else {
        SystemTime::UNIX_EPOCH.checked_add(delta)
    }?;
    seconds.checked_add(Duration::from_nanos(u64::try_from(nanos).ok()?))
}

fn fill(dir: &File, entries: &mut [FileEntry], cancel: &AtomicBool) {
    let mut buffer = Vec::with_capacity(256);
    for entry in entries {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        let Some(name) = entry.path.file_name() else {
            continue;
        };
        buffer.clear();
        buffer.extend_from_slice(name.as_bytes());
        buffer.push(0);
        let Ok(name) = CStr::from_bytes_with_nul(&buffer) else {
            continue;
        };
        let Ok(st) = fs::stat_at(dir, name) else {
            entry.kind = classify(&entry.path, entry.is_dir);
            continue;
        };
        let kind = st.st_mode & libc::S_IFMT;
        if kind == libc::S_IFLNK {
            // The link owns its identity and mode. The target determines how
            // it is displayed, including the fallback for a broken link.
            populate_metadata(entry);
            continue;
        }
        entry.identity = Some((st.st_dev, st.st_ino));
        entry.mode = NonZeroU16::new(st.st_mode as u16);
        entry.is_dir = kind == libc::S_IFDIR;
        entry.kind = classify(&entry.path, entry.is_dir);
        entry.size = st.st_size as u64;
        entry.modified = modified(st.st_mtime, st.st_mtime_nsec);
    }
}

pub(crate) fn read(
    path: &Path,
    show_hidden: bool,
    extra: Option<&OsStr>,
    cancel: &AtomicBool,
) -> io::Result<Vec<FileEntry>> {
    use std::os::unix::fs::OpenOptionsExt;
    let dir = File::options()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_DIRECTORY)
        .open(path)?;
    let mut entries = Vec::new();
    fs::for_each_entry(&dir, |name, is_dir| {
        if cancel.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if !show_hidden && name.as_bytes().starts_with(b".") && Some(name) != extra {
            return Ok(());
        }
        let mut full = PathBuf::with_capacity(path.as_os_str().len() + 1 + name.len());
        full.push(path);
        full.push(name);
        entries.push(FileEntry {
            identity: None,
            mode: None,
            kind: FileKind::Other,
            path: full,
            name: name.to_string_lossy().into_owned(),
            is_dir,
            is_symlink: false,
            size: 0,
            modified: None,
        });
        Ok(())
    })?;
    if entries.len() >= 8192 {
        let step = entries.len().div_ceil(4);
        std::thread::scope(|scope| {
            for chunk in entries.chunks_mut(step) {
                scope.spawn(|| fill(&dir, chunk, cancel));
            }
        });
    } else {
        fill(&dir, &mut entries, cancel);
    }
    Ok(entries)
}

#[test]
fn timestamps_before_epoch_keep_fractional_seconds() {
    assert_eq!(
        modified(-1, 500_000_000),
        SystemTime::UNIX_EPOCH.checked_sub(Duration::from_millis(500))
    );
}
