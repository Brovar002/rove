//! Work exclusively on a background executor. The compact text and image
//! views retain decoded data, never an open archive or a temporary filename.
use super::pdf;
use crate::{
    archive::{self, Archive},
    files::{self, FileEntry},
    platform::fs as at,
    tr::{self, quick_view as text},
    viewer::CompactPage,
};
use std::fs::{File, Metadata, OpenOptions};
use std::io;
use std::ops::Range;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};

const MAX_ROWS: usize = 128;
const MAX_MEMBER: u64 = 32 * 1024 * 1024;
const MAX_ARCHIVE: u64 = 128 * 1024 * 1024;

// Limit concurrent full-frame decodes during fast navigation. A stale
// request that waited for a decoder checks its token again before reading.
static DECODER: Mutex<()> = Mutex::new(());

pub(super) enum Preview {
    Page(CompactPage, bool),
    Listing(Listing),
}
pub(super) struct Listing {
    pub rows: Vec<FileEntry>,
    pub more: bool,
    pub packed: bool,
}

fn indexed(index: &Archive, subdir: &Path, hidden: bool) -> Preview {
    let mut rows = index.entries(subdir, hidden);
    let more = rows.len() > MAX_ROWS;
    rows.truncate(MAX_ROWS);
    Preview::Listing(Listing {
        rows,
        more,
        packed: true,
    })
}

pub(super) fn check(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Acquire) {
        Err(io::ErrorKind::Interrupted.into())
    } else {
        Ok(())
    }
}

fn directory(file: &File, hidden: bool, cancel: &AtomicBool) -> io::Result<Preview> {
    let mut rows = Vec::new();
    let mut more = false;
    let result = at::for_each_name(file, |name| {
        check(cancel)?;
        if !hidden && name.as_encoded_bytes().starts_with(b".") {
            return Ok(());
        }
        if rows.len() == MAX_ROWS {
            more = true;
            return Err(io::ErrorKind::Interrupted.into());
        }
        let path = Path::new(name);
        let Some(stat) = at::lookup_at(file, &at::c_path(path)?)? else {
            return Ok(());
        };
        let ty = stat.st_mode & libc::S_IFMT;
        let is_dir = ty == libc::S_IFDIR;
        rows.push(FileEntry {
            name: name.to_string_lossy().into_owned(),
            path: path.to_path_buf(),
            identity: None,
            mode: None,
            modified: None,
            is_dir,
            is_symlink: ty == libc::S_IFLNK,
            kind: files::classify(path, is_dir),
            size: stat.st_size.max(0) as u64,
        });
        Ok(())
    });
    if !more {
        result?;
    }
    rows.sort_by_cached_key(|e| (!e.is_dir, e.name.to_lowercase()));
    Ok(Preview::Listing(Listing {
        rows,
        more,
        packed: false,
    }))
}

fn changed() -> io::Error {
    io::Error::other(text::CHANGED.get())
}
fn large() -> io::Error {
    io::Error::other(text::LARGE.get())
}

fn unchanged(a: &Metadata, b: &Metadata) -> bool {
    a.dev() == b.dev()
        && a.ino() == b.ino()
        && a.len() == b.len()
        && a.mtime() == b.mtime()
        && a.mtime_nsec() == b.mtime_nsec()
        && a.ctime() == b.ctime()
        && a.ctime_nsec() == b.ctime_nsec()
}

pub(super) fn read(
    entry: &FileEntry,
    archive: Option<&Archive>,
    hidden: bool,
    hit: Option<Range<u64>>,
    cancel: &AtomicBool,
) -> io::Result<Preview> {
    check(cancel)?;
    if entry.is_symlink {
        return Err(io::Error::other(tr::preview::SYMBOLIC_LINK.get()));
    }
    let temporary;
    let path = if let Some(index) = archive {
        if entry.is_dir {
            return Ok(indexed(index, &entry.path, hidden));
        }
        if entry.size > MAX_MEMBER {
            return Err(large());
        }
        if !index.matches_member(&entry.path, Some(entry.size)) {
            return Err(changed());
        }
        temporary = index.materialize(std::slice::from_ref(&entry.path), cancel)?;
        temporary.paths.first().ok_or_else(changed)?.as_path()
    } else {
        if !entry.path.is_absolute() {
            return Err(changed());
        }
        entry.path.as_path()
    };
    check(cancel)?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(
            libc::O_NONBLOCK | libc::O_NOFOLLOW | if entry.is_dir { libc::O_DIRECTORY } else { 0 },
        )
        .open(path)?;
    let meta = file.metadata()?;
    if entry
        .identity
        .is_some_and(|id| id != (meta.dev(), meta.ino()))
        || entry.is_dir != meta.is_dir()
        || (!entry.is_dir && (!meta.is_file() || meta.len() != entry.size))
        || (archive.is_none()
            && entry
                .modified
                .is_some_and(|m| meta.modified().ok() != Some(m)))
    {
        return Err(changed());
    }
    let preview = if entry.is_dir {
        directory(&file, hidden, cancel)?
    } else if archive::supports(path) {
        if meta.len() > MAX_ARCHIVE {
            return Err(large());
        }
        let index = Archive::open(path, cancel)?;
        indexed(&index, Path::new(""), hidden)
    } else if path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"))
    {
        Preview::Page(pdf::first_page(file, cancel)?, true)
    } else {
        let _guard = (entry.kind == files::FileKind::Image)
            .then(|| DECODER.lock().unwrap_or_else(|e| e.into_inner()));
        check(cancel)?;
        Preview::Page(CompactPage::read(path, file, &meta, hit)?, false)
    };
    check(cancel)?;
    if !unchanged(&meta, &std::fs::symlink_metadata(path)?) {
        return Err(changed());
    }
    Ok(preview)
}
