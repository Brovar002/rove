//! Build a private replacement ZIP without modifying the original. The caller
//! owns publication, conflict handling and undo. Indexing and full readback
//! use the same libarchive reader and limits as the archive pane.
mod sources;
mod zip;

use super::{
    Archive, BLOCK, Builder, MAX_ENTRIES, MAX_PATH, MAX_TOTAL, Member, Reader, Stamp, check,
    check_expansion, invalid, safe_path, source_file,
};
use crate::tr::{archive as text, zip_engine as words};
use sources::Sources;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{self, Cursor, Seek};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::SystemTime;
use zip::{Catalog, Info, Writer};

#[derive(Clone, Debug)]
pub(crate) enum Change {
    Add {
        directory: PathBuf,
        sources: Vec<PathBuf>,
    },
    Remove(Vec<PathBuf>),
    Mkdir(PathBuf),
    Edit {
        path: PathBuf,
        bytes: Vec<u8>,
    },
    Move {
        paths: Vec<PathBuf>,
        directory: PathBuf,
    },
    Rename {
        from: PathBuf,
        to: PathBuf,
    },
}

fn unsupported() -> io::Error {
    invalid(words::UNSUPPORTED.get())
}
fn target_error() -> io::Error {
    invalid(words::TARGET.get())
}
fn verify_error() -> io::Error {
    invalid(words::VERIFY.get())
}
fn duplicate(path: &Path) -> io::Error {
    invalid(text::duplicate_path(&path.display()))
}

// macOS libarchive returns decomposed UTF-8 even when a ZIP contains a
// precomposed name. Compare those equivalents without changing case, the
// spelling used to open a local source, or the bytes of a retained record.
fn reader_key(path: &Path) -> PathBuf {
    crate::platform::fs::normalized_name(path.to_str().expect("validated UTF-8 ZIP name")).into()
}

impl Archive {
    /// UTF-8 headers rewritten by Rove can acquire a different Unicode
    /// spelling in libarchive. Prefer the actual indexed path when available.
    pub(crate) fn resolve_member(&self, path: &Path) -> Option<&Path> {
        self.index
            .members
            .get_key_value(path)
            .or_else(|| {
                let name = path.to_str()?;
                if name.is_ascii() {
                    return None;
                }
                self.index.members.get_key_value(&reader_key(path))
            })
            .map(|(key, _)| key.as_path())
    }
}

fn checked_path(path: &Path) -> io::Result<()> {
    let raw = path
        .to_str()
        .ok_or_else(|| invalid(text::ENTRY_NAME_ENCODING.get()))?;
    if safe_path(raw, false)?.as_os_str() != path.as_os_str() {
        return Err(target_error());
    }
    Ok(())
}

fn folder(archive: &Archive, directory: &Path) -> io::Result<()> {
    if !directory.as_os_str().is_empty() {
        checked_path(directory)?;
        if !archive.matches_member(directory, None) {
            return Err(target_error());
        }
    }
    Ok(())
}

fn destination(archive: &Archive, path: &Path) -> io::Result<()> {
    checked_path(path)?;
    folder(archive, path.parent().ok_or_else(target_error)?)?;
    if archive.index.members.contains_key(path) {
        return Err(duplicate(path));
    }
    Ok(())
}

// Resolve the requested roots once. Children of a moved folder follow the
// root; unselected siblings retain both their name and original record.
fn transformations(
    archive: &Archive,
    change: &Change,
    cancel: &AtomicBool,
) -> io::Result<BTreeMap<PathBuf, Option<PathBuf>>> {
    let mut roots = BTreeMap::new();
    let paths = match change {
        Change::Add { directory, sources } => {
            folder(archive, directory)?;
            for path in sources {
                check(cancel)?;
                let leaf = path.file_name().ok_or_else(target_error)?;
                destination(archive, &directory.join(leaf))?;
            }
            return Ok(roots);
        }
        Change::Mkdir(path) => {
            destination(archive, path)?;
            return Ok(roots);
        }
        Change::Edit { path, .. } => {
            checked_path(path)?;
            if archive
                .index
                .members
                .get(path)
                .is_none_or(|item| item.directory)
            {
                return Err(invalid(text::MISSING_PATH.get()));
            }
            return Ok(roots);
        }
        Change::Rename { from, .. } => std::slice::from_ref(from),
        Change::Remove(paths) | Change::Move { paths, .. } => paths,
    };
    if paths.is_empty() {
        return Err(invalid(text::SELECTION_REQUIRED.get()));
    }
    let mut used = HashSet::new();
    for path in paths {
        check(cancel)?;
        checked_path(path)?;
        if !archive.index.members.contains_key(path) {
            return Err(invalid(text::MISSING_PATH.get()));
        }
        let to = match change {
            Change::Move { directory, .. } => {
                Some(directory.join(path.file_name().ok_or_else(target_error)?))
            }
            Change::Rename { to, .. } => Some(to.clone()),
            _ => None,
        };
        if let Some(new) = &to {
            if new.starts_with(path) {
                return Err(target_error());
            }
            destination(archive, new)?;
            if !used.insert(super::folded(new)) {
                return Err(duplicate(new));
            }
        }
        if roots.insert(path.clone(), to).is_some() {
            return Err(invalid(text::OVERLAPPING_SELECTION.get()));
        }
    }
    for (path, target) in &roots {
        if path.ancestors().skip(1).any(|p| roots.contains_key(p)) {
            return Err(invalid(text::OVERLAPPING_SELECTION.get()));
        }
        if target
            .as_ref()
            .is_some_and(|t| t.ancestors().any(|p| roots.contains_key(p)))
        {
            return Err(target_error());
        }
    }
    Ok(roots)
}

struct Plan {
    // Paths here always refer to explicit entries, including directories.
    names: HashMap<PathBuf, PathBuf>,
    directories: Vec<PathBuf>,
    local: Option<Sources>,
}

impl Plan {
    fn new(archive: &Archive, change: &Change, cancel: &AtomicBool) -> io::Result<Self> {
        let roots = transformations(archive, change, cancel)?;
        let mut builder = Builder::default();
        let mut names = HashMap::new();
        let mut directories = Vec::new();
        let mut implied = Vec::new();
        for (old, member) in &archive.index.members {
            check(cancel)?;
            let path = match old
                .ancestors()
                .find_map(|p| roots.get(p).map(|dest| (p, dest)))
            {
                Some((_, None)) => continue,
                Some((parent, Some(dest))) => {
                    if old == parent {
                        dest.clone()
                    } else {
                        dest.join(old.strip_prefix(parent).map_err(|_| target_error())?)
                    }
                }
                None => old.clone(),
            };
            checked_path(&path)?;
            if !member.explicit {
                implied.push(path);
                continue;
            }
            let mut item = member.clone();
            if let Change::Edit { path, bytes } = change
                && old == path
            {
                item.size = bytes.len() as u64;
            }
            builder.insert(path.clone(), item)?;
            names.insert(old.clone(), path);
        }
        // Removing the last file from an implied directory should leave the
        // directory accessible. Materialize only newly empty directories.
        implied.sort_unstable_by_key(|p| std::cmp::Reverse(p.as_os_str().len()));
        for path in implied {
            if !builder.index.members.contains_key(&path) {
                builder.insert(
                    path.clone(),
                    Member {
                        directory: true,
                        explicit: true,
                        ..Default::default()
                    },
                )?;
                directories.push(path);
            }
        }
        let local = match change {
            Change::Add { directory, sources } => Some(Sources::collect(
                archive,
                directory,
                sources,
                cancel,
                &mut builder,
            )?),
            Change::Mkdir(path) => {
                builder.insert(
                    path.clone(),
                    Member {
                        directory: true,
                        explicit: true,
                        ..Default::default()
                    },
                )?;
                directories.push(path.clone());
                None
            }
            _ => None,
        };
        Ok(Self {
            names,
            directories,
            local,
        })
    }

    fn emit(
        &self,
        archive: &Archive,
        source: &File,
        change: &Change,
        writer: &mut Writer<'_>,
        catalog: Catalog,
        cancel: &AtomicBool,
    ) -> io::Result<Manifest> {
        let mut expected = Manifest::new();
        let now = SystemTime::now();
        for row in catalog.records {
            check(cancel)?;
            if row.path.as_os_str().is_empty() {
                writer.retain(source, row, Path::new(""), true)?;
                continue;
            }
            let Some(name) = self.names.get(&row.path) else {
                continue;
            };
            let member = &archive.index.members[&row.path];
            let (size, crc) = if let Change::Edit { path, bytes } = change
                && path == &row.path
            {
                let info = Info {
                    path: name,
                    directory: false,
                    permissions: row.permissions(),
                    modified: now,
                    comment: row.comment(),
                };
                let size = bytes.len() as u64;
                let crc = writer.generate(info, &mut Cursor::new(bytes.as_slice()), size)?;
                (size, crc)
            } else {
                let crc = row.crc();
                writer.retain(source, row, name, member.directory)?;
                (member.size, crc)
            };
            if expected
                .insert(reader_key(name), (member.directory, size, crc))
                .is_some()
            {
                return Err(verify_error());
            }
        }
        if expected.len() != self.names.len() {
            return Err(verify_error());
        }
        for path in &self.directories {
            let info = Info {
                path,
                directory: true,
                permissions: 0o755,
                modified: now,
                comment: &[],
            };
            writer.generate(info, &mut Cursor::new(&[][..]), 0)?;
            expected.insert(reader_key(path), (true, 0, 0));
        }
        if let Some(local) = &self.local {
            for (path, node) in &local.entries {
                check(cancel)?;
                let mut file = local.open(path)?;
                let info = Info {
                    path,
                    directory: node.directory,
                    permissions: node.permissions,
                    modified: node.modified,
                    comment: &[],
                };
                let crc = writer.generate(info, &mut file, node.size())?;
                node.matches(&file)?;
                expected.insert(reader_key(path), (node.directory, node.size(), crc));
            }
        }
        Ok(expected)
    }
}

type Manifest = HashMap<PathBuf, (bool, u64, u32)>;

fn readback(file: &mut File, mut expected: Manifest, cancel: &AtomicBool) -> io::Result<()> {
    file.rewind()?;
    // The stage can have a private random name. Select the ZIP reader
    // explicitly, without using that name as a format hint.
    let mut reader = Reader::new(file, Path::new("prepared.zip"), cancel)?;
    let mut block = vec![0; BLOCK];
    while let Some((path, member)) = reader.next(cancel)? {
        if path.as_os_str().is_empty() {
            reader.skip(cancel, &mut block)?;
            continue;
        }
        let (directory, size, crc) = expected
            .remove(&reader_key(&path))
            .ok_or_else(verify_error)?;
        if member.directory != directory || member.size != size {
            return Err(verify_error());
        }
        let mut hash = crc32fast::Hasher::new();
        let mut remaining = size;
        loop {
            check(cancel)?;
            let n = reader.read(&mut block)?;
            if n == 0 {
                break;
            }
            remaining = remaining.checked_sub(n as u64).ok_or_else(verify_error)?;
            hash.update(&block[..n]);
        }
        if remaining != 0 || hash.finalize() != crc {
            return Err(verify_error());
        }
    }
    if expected.is_empty() {
        Ok(())
    } else {
        Err(verify_error())
    }
}

pub(crate) fn build(
    archive: &Archive,
    change: &Change,
    output: &Path,
    cancel: &AtomicBool,
) -> io::Result<()> {
    check(cancel)?;
    if !archive.writable() {
        return Err(unsupported());
    }
    let source = source_file(&archive.path)?;
    archive.verify(&source)?;
    let catalog = Catalog::read(&source, archive, cancel)?;
    let plan = Plan::new(archive, change, cancel)?;
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(output)?;
    let meta = file.metadata()?;
    let result = (|| {
        let mut writer = Writer::new(&mut file, cancel);
        let comment = catalog.comment.clone();
        let expected = plan.emit(archive, &source, change, &mut writer, catalog, cancel)?;
        writer.finish(&comment)?;
        let written = Stamp::from(file.metadata()?);
        readback(&mut file, expected, cancel)?;
        if let Some(local) = &plan.local {
            local.recheck(cancel)?;
        }
        archive.verify(&source)?;
        if Stamp::from(file.metadata()?) != written
            || Stamp::from(std::fs::symlink_metadata(output)?) != written
        {
            return Err(verify_error());
        }
        check(cancel)
    })();
    if result.is_err()
        && let Ok(current) = std::fs::symlink_metadata(output)
        && current.is_file()
        && (current.dev(), current.ino()) == (meta.dev(), meta.ino())
    {
        let _ = std::fs::remove_file(output);
    }
    result
}

/// Recompare both complete trees before F6 can retire any local originals.
/// Callers still guard the final move by file identity.
pub(crate) fn verify_added(
    archive: &Archive,
    directory: &Path,
    sources: &[PathBuf],
    cancel: &AtomicBool,
) -> io::Result<()> {
    check(cancel)?;
    folder(archive, directory)?;
    let items = Sources::collect(archive, directory, sources, cancel, &mut Builder::default())?;
    items.compare(archive, cancel)
}

#[cfg(test)]
mod tests;
