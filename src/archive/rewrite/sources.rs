//! Relative filesystem traversal for F5/F6. Pin each directory while visiting
//! it. On a second pass reopen descendants by component and verify identities.
use super::{Archive, BLOCK, Builder, Member, Stamp, check, checked_path, invalid, target_error};
use crate::platform::fs::{c_path, device_number, for_each_name, open_at, stat_at};
use crate::tr::{archive as text, zip_engine as words};
use std::collections::{BTreeMap, HashSet};
use std::ffi::OsStr;
use std::fs::{File, Metadata, OpenOptions};
use std::io;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, atomic::AtomicBool};
use std::time::SystemTime;

fn stale() -> io::Error {
    invalid(words::STALE_SOURCE.get())
}
fn unsafe_source() -> io::Error {
    invalid(words::UNSAFE_SOURCE.get())
}
fn mismatch() -> io::Error {
    invalid(words::MISMATCH.get())
}

#[cfg(target_os = "macos")]
fn data_fork_only(file: &File) -> bool {
    use std::os::fd::AsRawFd;
    // SAFETY: this reads the size only. The descriptor remains open and
    // the extended attribute name is a NUL-terminated constant.
    let length = unsafe {
        libc::fgetxattr(
            file.as_raw_fd(),
            c"com.apple.ResourceFork".as_ptr(),
            std::ptr::null_mut(),
            0,
            0,
            0,
        )
    };
    length == 0 || (length < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::ENOATTR))
}
#[cfg(target_os = "linux")]
fn data_fork_only(_: &File) -> bool {
    true
}

fn parent(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_DIRECTORY)
        .open(path)
}

struct Anchor {
    path: PathBuf,
    id: (u64, u64),
}

pub(super) struct Node {
    base: Arc<Anchor>,
    stamp: Stamp,
    pub directory: bool,
    pub permissions: u32,
    pub modified: SystemTime,
}

impl Node {
    pub fn size(&self) -> u64 {
        if self.directory { 0 } else { self.stamp.len }
    }
    pub fn matches(&self, file: &File) -> io::Result<()> {
        if Stamp::from(file.metadata()?) != self.stamp {
            return Err(stale());
        }
        Ok(())
    }
}

pub(super) struct Sources {
    pub entries: BTreeMap<PathBuf, Node>,
    roots: HashSet<PathBuf>,
    prefix: PathBuf,
}

fn open_child(dir: &File, name: &OsStr) -> io::Result<(File, Metadata)> {
    let name = c_path(Path::new(name))?;
    let st = stat_at(dir, &name)?;
    let flags = match st.st_mode & libc::S_IFMT {
        libc::S_IFREG => libc::O_RDONLY,
        libc::S_IFDIR => libc::O_RDONLY | libc::O_DIRECTORY,
        _ => return Err(unsafe_source()),
    };
    let file = open_at(dir, &name, flags, 0)?;
    let meta = file.metadata()?;
    if (meta.dev(), meta.ino()) != (device_number(st.st_dev), st.st_ino)
        || !(meta.is_dir() || meta.is_file())
    {
        return Err(stale());
    }
    Ok((file, meta))
}

impl Sources {
    pub fn collect(
        archive: &Archive,
        directory: &Path,
        paths: &[PathBuf],
        cancel: &AtomicBool,
        builder: &mut Builder,
    ) -> io::Result<Self> {
        if paths.is_empty() {
            return Err(invalid(text::SELECTION_REQUIRED.get()));
        }
        // A parent and its selected child would be copied twice and F6
        // could otherwise attempt to recycle an already moved descendant.
        if paths.len() > super::MAX_ENTRIES {
            return Err(invalid(text::ENTRY_COUNT_LIMIT.get()));
        }
        let mut sorted: Vec<_> = paths.iter().map(PathBuf::as_path).collect();
        sorted.sort_unstable();
        if sorted.windows(2).any(|pair| pair[1].starts_with(pair[0])) {
            return Err(invalid(text::OVERLAPPING_SELECTION.get()));
        }
        let mut sources = Self {
            entries: BTreeMap::new(),
            roots: HashSet::new(),
            prefix: directory.to_owned(),
        };
        for path in paths {
            check(cancel)?;
            if path
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
                || path.components().collect::<PathBuf>().as_os_str() != path.as_os_str()
            {
                return Err(unsafe_source());
            }
            let name = path.file_name().ok_or_else(unsafe_source)?;
            let folder = path
                .parent()
                .filter(|p| p.is_absolute())
                .ok_or_else(unsafe_source)?;
            let anchor = parent(folder)?;
            let meta = anchor.metadata()?;
            let base = Arc::new(Anchor {
                path: folder.to_owned(),
                id: (meta.dev(), meta.ino()),
            });
            let target = directory.join(name);
            if !sources.roots.insert(target.clone()) {
                return Err(invalid(text::DUPLICATE_SELECTION_NAMES.get()));
            }
            if archive.path().starts_with(path) {
                return Err(unsafe_source());
            }
            let mut visit = Visit {
                archive,
                builder,
                cancel,
                sources: &mut sources,
                base,
            };
            visit.descend(&anchor, name, target)?;
        }
        Ok(sources)
    }

    pub fn open(&self, target: &Path) -> io::Result<File> {
        let node = self.entries.get(target).ok_or_else(stale)?;
        let mut dir = parent(&node.base.path)?;
        let meta = dir.metadata()?;
        if (meta.dev(), meta.ino()) != node.base.id {
            return Err(stale());
        }
        let mut rel = self.prefix.clone();
        for part in target
            .strip_prefix(&self.prefix)
            .map_err(|_| target_error())?
            .iter()
        {
            rel.push(part);
            let record = self.entries.get(&rel).ok_or_else(stale)?;
            let (child, meta) = open_child(&dir, part)?;
            if Stamp::from(meta) != record.stamp {
                return Err(stale());
            }
            dir = child;
        }
        Ok(dir)
    }

    pub fn recheck(&self, cancel: &AtomicBool) -> io::Result<()> {
        for target in self.entries.keys() {
            check(cancel)?;
            self.open(target)?;
        }
        Ok(())
    }

    pub fn compare(&self, archive: &Archive, cancel: &AtomicBool) -> io::Result<()> {
        use super::{Reader, reader_key, source_file};
        use std::io::Read;
        // Keep the original local spelling for opening files. Directory
        // membership and readback use the same normalized keys as the writer.
        let mut pending: std::collections::HashMap<_, _> = self
            .entries
            .iter()
            .map(|(path, node)| (reader_key(path), (path, node)))
            .collect();
        let roots: HashSet<_> = self.roots.iter().map(|p| reader_key(p)).collect();
        if pending.len() != self.entries.len() || roots.len() != self.roots.len() {
            return Err(mismatch());
        }
        // Every selected descendant must be accounted for. An implicit ZIP
        // directory is indexed but has no corresponding header to read.
        for (path, member) in &archive.index.members {
            check(cancel)?;
            let key = reader_key(path);
            if !key.ancestors().any(|a| roots.contains(a)) {
                continue;
            }
            let (_, local) = pending.get(&key).ok_or_else(mismatch)?;
            if member.directory != local.directory {
                return Err(mismatch());
            }
            if !member.explicit {
                pending.remove(&key);
            }
        }
        let source = source_file(&archive.path)?;
        archive.verify(&source)?;
        let mut reader = Reader::new(&source, Path::new("source.zip"), cancel)?;
        let mut actual = vec![0; BLOCK];
        let mut expected = vec![0; BLOCK];
        while let Some((path, member)) = reader.next(cancel)? {
            let Some((path, node)) = pending.remove(&reader_key(&path)) else {
                reader.skip(cancel, &mut actual)?;
                continue;
            };
            if node.directory != member.directory || node.size() != member.size {
                return Err(mismatch());
            }
            if !member.directory {
                let mut file = self.open(path)?;
                if !data_fork_only(&file) {
                    return Err(invalid(crate::tr::zip_transfer::RESOURCE_FORK.get()));
                }
                let mut remaining = member.size;
                loop {
                    check(cancel)?;
                    let n = reader.read(&mut actual)?;
                    if n == 0 {
                        break;
                    }
                    remaining = remaining.checked_sub(n as u64).ok_or_else(mismatch)?;
                    file.read_exact(&mut expected[..n])?;
                    if actual[..n] != expected[..n] {
                        return Err(mismatch());
                    }
                }
                if remaining != 0 || file.read(&mut expected[..1])? != 0 {
                    return Err(mismatch());
                }
                node.matches(&file)?;
            }
        }
        if !pending.is_empty() {
            return Err(mismatch());
        }
        self.recheck(cancel)?;
        archive.verify(&source)
    }
}

struct Visit<'a> {
    archive: &'a Archive,
    builder: &'a mut Builder,
    cancel: &'a AtomicBool,
    sources: &'a mut Sources,
    base: Arc<Anchor>,
}
impl Visit<'_> {
    fn descend(&mut self, parent: &File, name: &OsStr, target: PathBuf) -> io::Result<()> {
        check(self.cancel)?;
        checked_path(&target)?;
        let (file, meta) = open_child(parent, name)?;
        if (meta.dev(), meta.ino()) == (self.archive.stamp.dev, self.archive.stamp.inode) {
            return Err(unsafe_source());
        }
        let directory = meta.is_dir();
        if directory && crate::archive::private_directory(name) {
            return Err(invalid(crate::tr::zip_actions::PRIVATE_FOLDER.get()));
        }
        let node = Node {
            base: self.base.clone(),
            directory,
            permissions: meta.mode() & 0o777,
            modified: meta.modified()?,
            stamp: Stamp::from(meta),
        };
        self.builder.insert(
            target.clone(),
            Member {
                directory,
                size: node.size(),
                executable: node.permissions & 0o100 != 0,
                explicit: true,
                ..Default::default()
            },
        )?;
        if self.sources.entries.insert(target.clone(), node).is_some() {
            return Err(stale());
        }
        if directory {
            for_each_name(&file, |name| self.descend(&file, name, target.join(name)))?;
            self.sources.entries[&target].matches(&file)?;
        }
        Ok(())
    }
}
