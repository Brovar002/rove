//! One-way updates. No delete operation exists in this plan.
//! All mutations are relative to directory descriptors opened without following links.
#[cfg(test)]
#[path = "sync_tests.rs"]
mod tests;
use super::engine::{Node, Row, Stamp, Status};
use crate::platform::fs as platform_fs;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{CString, OsStr};
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

type Id = (u64, u64);
type DirectoryIds = BTreeMap<PathBuf, [Option<Id>; 2]>;
const PREFIX: &str = ".rove-sync-backup-";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Kind {
    Directory,
    Copy,
    Replace,
}

#[derive(Clone)]
pub(super) struct Item {
    pub path: PathBuf,
    pub kind: Kind,
    pub source: Stamp,
    pub old: Option<Stamp>,
}

#[derive(Clone)]
pub(super) struct Plan {
    roots: [PathBuf; 2],
    ids: [Id; 2],
    parents: DirectoryIds,
    pub items: Vec<Item>,
    pub skipped: usize,
    pub source: usize,
}

#[derive(Clone, Copy, Default)]
pub(super) struct Progress {
    pub prepared: usize,
    pub applied: usize,
    pub bytes: u64,
    pub publishing: bool,
}

fn stale(path: &Path) -> io::Error {
    io::Error::other(crate::tr::compare::stale_path(&path.display()))
}

impl Plan {
    pub fn initial_marks(&self) -> Vec<bool> {
        self.items
            .iter()
            .map(|item| item.kind != Kind::Replace)
            .collect()
    }

    pub fn new(
        roots: [PathBuf; 2],
        stamps: [Option<Stamp>; 2],
        rows: &[Row],
        source: usize,
    ) -> Result<Self, String> {
        let [Some(a), Some(b)] = stamps else {
            return Err(crate::tr::compare::MISSING_SNAPSHOT.get().into());
        };
        if roots
            .iter()
            .any(|root| root.iter().any(crate::files::protected_entry))
            || a.id == b.id
            || roots[0].starts_with(&roots[1])
            || roots[1].starts_with(&roots[0])
        {
            return Err(crate::tr::compare::INVALID_FOLDER_PAIR.get().into());
        }
        let dest = 1 - source;
        let mut parents = DirectoryIds::new();
        let mut blocked = BTreeSet::new();
        for row in rows {
            if row.status == Status::Error {
                return Err(crate::tr::compare::incomplete_path(&row.relative.display()));
            }
            if row.status == Status::Type {
                blocked.insert(row.relative.as_path());
            }
            if row.nodes.contains(&Some(Node::Folder)) {
                parents.insert(
                    row.relative.clone(),
                    row.stamps.map(|stamp| stamp.map(|s| s.id)),
                );
            }
        }
        let mut skipped = 0;
        let mut items = Vec::new();
        for row in rows {
            if row.status == Status::Equal || row.nodes[source].is_none() {
                continue;
            }
            if row.relative.ancestors().any(|path| blocked.contains(path))
                || row.relative.iter().any(crate::files::protected_entry)
            {
                skipped += 1;
                continue;
            }
            let kind = match (&row.nodes[source], &row.nodes[dest]) {
                (Some(Node::Folder), None) => Kind::Directory,
                (Some(Node::File(_)), None) => Kind::Copy,
                (Some(Node::File(_)), Some(Node::File(_))) => Kind::Replace,
                (Some(Node::Folder), Some(Node::Folder)) => continue,
                _ => {
                    skipped += 1;
                    continue;
                }
            };
            let Some(stamp) = row.stamps[source] else {
                return Err(crate::tr::compare::MISSING_SOURCE_FILE_DATA.get().into());
            };
            items.push(Item {
                path: row.relative.clone(),
                kind,
                source: stamp,
                old: row.stamps[dest],
            });
        }
        items.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(Self {
            roots,
            ids: [a.id, b.id],
            parents,
            items,
            skipped,
            source,
        })
    }

    /// Selecting a child requires its missing parents. Deselecting a folder
    /// leaves no implicitly selected descendants that could recreate it.
    pub fn toggle(&self, index: usize, marks: &mut [bool]) {
        let item = &self.items[index];
        let activate = !marks[index];
        marks[index] = activate;
        if item.kind == Kind::Directory {
            for (child, flag) in self.items.iter().zip(marks.iter_mut()).skip(index + 1) {
                if !child.path.starts_with(&item.path) {
                    break;
                }
                *flag = activate;
            }
        }
        if activate {
            for parent in item.path.ancestors().skip(1) {
                if let Ok(n) = self
                    .items
                    .binary_search_by(|i| i.path.as_path().cmp(parent))
                {
                    marks[n] = true;
                }
            }
        }
    }

    fn root(&self, side: usize) -> io::Result<Dir> {
        let path = &self.roots[side];
        if !path.is_absolute() {
            return Err(stale(path));
        }
        let mut current = Dir(File::open("/")?);
        for component in path.components() {
            match component {
                Component::RootDir => {}
                Component::Normal(name) => current = current.child(name)?,
                _ => return Err(stale(path)),
            }
            if current.id()? == self.ids[1 - side] {
                return Err(io::Error::other(crate::tr::compare::NESTED_FOLDERS.get()));
            }
        }
        if current.id()? != self.ids[side] {
            return Err(stale(path));
        }
        Ok(current)
    }

    fn parent(
        &self,
        root: &Dir,
        side: usize,
        path: &Path,
        created: &BTreeMap<PathBuf, Id>,
    ) -> io::Result<Dir> {
        let mut dir = root.duplicate()?;
        let mut relative = PathBuf::new();
        for component in path.parent().ok_or_else(|| stale(path))?.components() {
            let Component::Normal(name) = component else {
                return Err(stale(path));
            };
            relative.push(name);
            let expected = self
                .parents
                .get(&relative)
                .and_then(|pair| pair[side])
                .or_else(|| created.get(&relative).copied())
                .ok_or_else(|| stale(&relative))?;
            dir = dir.child(name).map_err(|_| stale(&relative))?;
            if dir.id()? != expected {
                return Err(stale(&relative));
            }
        }
        Ok(dir)
    }
}

fn name(path: &Path) -> io::Result<&OsStr> {
    path.file_name().ok_or_else(|| stale(path))
}
fn cstr(name: &OsStr) -> io::Result<CString> {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes == b"." || bytes == b".." || bytes.contains(&b'/') {
        return Err(io::Error::other(crate::tr::compare::INVALID_PATH.get()));
    }
    CString::new(bytes).map_err(io::Error::other)
}
struct Dir(File);
impl Dir {
    fn duplicate(&self) -> io::Result<Self> {
        Ok(Self(self.0.try_clone()?))
    }
    fn id(&self) -> io::Result<Id> {
        Ok(Stamp::of(&self.0.metadata()?).id)
    }
    fn open(&self, key: &OsStr, flags: i32) -> io::Result<File> {
        platform_fs::open_at(&self.0, &cstr(key)?, flags, 0o600)
    }
    fn child(&self, key: &OsStr) -> io::Result<Self> {
        Ok(Self(self.open(key, libc::O_RDONLY | libc::O_DIRECTORY)?))
    }
    fn mkdir(&self, key: &OsStr) -> io::Result<()> {
        platform_fs::mkdir_at(&self.0, &cstr(key)?, 0o700)
    }
    fn unlink(&self, key: &OsStr, directory: bool) -> io::Result<()> {
        platform_fs::unlink_at(&self.0, &cstr(key)?, directory)
    }
    fn exists(&self, key: &OsStr) -> io::Result<bool> {
        Ok(platform_fs::lookup_at(&self.0, &cstr(key)?)?.is_some())
    }
    fn regular(&self, key: &OsStr) -> io::Result<(File, Stamp)> {
        let file = self.open(key, libc::O_RDONLY)?;
        let meta = file.metadata()?;
        if !meta.is_file() {
            return Err(stale(Path::new(key)));
        }
        Ok((file, Stamp::of(&meta)))
    }
    fn publish(&self, key: &OsStr, target: &Dir, replace: bool) -> io::Result<()> {
        let key = cstr(key)?;
        use platform_fs::{Rename, rename_at};
        // A swap retains the previous inode at the backup path.
        let mode = if replace {
            Rename::Exchange
        } else {
            Rename::Exclusive
        };
        rename_at(&self.0, &key, &target.0, &key, mode)
    }
}

fn same_after_rename(mut expected: Stamp, actual: Stamp) -> bool {
    expected.changed = actual.changed;
    expected == actual
}

struct Transaction {
    dir: Dir,
    name: PathBuf,
    dirs: BTreeMap<PathBuf, Id>,
    staged: BTreeMap<PathBuf, Stamp>,
    created: BTreeMap<PathBuf, Id>,
    installed: Vec<(usize, Stamp)>,
}

impl Transaction {
    fn new(root: &Dir) -> io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let tag = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let name = PathBuf::from(format!(
            "{PREFIX}{tag:x}-{:x}",
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        root.mkdir(name.as_os_str())?;
        let dir = root.child(name.as_os_str())?;
        Ok(Self {
            dir,
            name,
            dirs: BTreeMap::new(),
            staged: BTreeMap::new(),
            created: BTreeMap::new(),
            installed: Vec::new(),
        })
    }

    fn backup_parent(&mut self, path: &Path, make: bool) -> io::Result<Dir> {
        let mut current = self.dir.duplicate()?;
        let mut relative = PathBuf::new();
        for part in path.parent().ok_or_else(|| stale(path))?.components() {
            let Component::Normal(key) = part else {
                return Err(stale(path));
            };
            relative.push(key);
            if make && !self.dirs.contains_key(&relative) {
                current.mkdir(key)?;
                self.dirs
                    .insert(relative.clone(), current.child(key)?.id()?);
            }
            current = current.child(key)?;
            if self.dirs.get(&relative) != Some(&current.id()?) {
                return Err(stale(&relative));
            }
        }
        Ok(current)
    }

    fn cleanup(&mut self, root: &Dir) {
        for (path, stamp) in std::mem::take(&mut self.staged) {
            if let Ok(parent) = self.backup_parent(&path, false)
                && let Ok(key) = name(&path)
                && let Ok((_, now)) = parent.regular(key)
                && same_after_rename(stamp, now)
            {
                let _ = parent.unlink(key, false);
            }
        }
        let dirs: Vec<_> = self.dirs.keys().rev().cloned().collect();
        for path in dirs {
            if let Ok(parent) = self.backup_parent(&path, false)
                && let Ok(key) = name(&path)
                && let Ok(dir) = parent.child(key)
                && dir.id().ok() == self.dirs.get(&path).copied()
            {
                let _ = parent.unlink(key, true);
            }
        }
        if let Ok(dir) = root.child(self.name.as_os_str())
            && dir.id().ok() == self.dir.id().ok()
        {
            let _ = root.unlink(self.name.as_os_str(), true);
        }
    }

    fn rollback(&mut self, plan: &Plan, root: &Dir) -> bool {
        let mut complete = true;
        while let Some((index, installed)) = self.installed.pop() {
            let item = &plan.items[index];
            let mut revert = || -> io::Result<()> {
                let key = name(&item.path)?;
                let dest = plan.parent(root, 1 - plan.source, &item.path, &self.created)?;
                if item.kind == Kind::Directory {
                    if dest.child(key)?.id()? != installed.id {
                        return Err(stale(&item.path));
                    }
                    return dest.unlink(key, true);
                }
                let (_, now) = dest.regular(key)?;
                if now != installed {
                    return Err(stale(&item.path));
                }
                let stage = self.backup_parent(&item.path, false)?;
                if let Some(old) = item.old
                    && !same_after_rename(old, stage.regular(key)?.1)
                {
                    return Err(stale(&item.path));
                }
                dest.publish(key, &stage, item.old.is_some())?;
                self.staged.insert(item.path.clone(), now);
                Ok(())
            };
            if revert().is_err() {
                complete = false;
            }
        }
        complete
    }
}

fn active(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Acquire) {
        Err(io::Error::new(
            io::ErrorKind::Interrupted,
            crate::tr::compare::SYNC_CANCELLED.get(),
        ))
    } else {
        Ok(())
    }
}

pub(super) struct Report {
    pub count: usize,
    pub backup: Option<PathBuf>,
}

pub(super) fn apply(
    plan: &Plan,
    marks: &[bool],
    cancel: &AtomicBool,
    mut update: impl FnMut(Progress),
) -> Result<Report, String> {
    let source = plan.source;
    let dest = 1 - source;
    let selected: Vec<_> = plan
        .items
        .iter()
        .enumerate()
        .filter(|(i, _)| marks.get(*i) == Some(&true))
        .collect();
    if selected.is_empty() {
        return Err(crate::tr::compare::NO_ACTIONS_SELECTED.get().into());
    }
    let src = plan.root(source).map_err(|e| e.to_string())?;
    let dst = plan.root(dest).map_err(|e| e.to_string())?;
    let check_selected = || -> io::Result<()> {
        active(cancel)?;
        let mut pending = BTreeSet::new();
        for (_, item) in &selected {
            active(cancel)?;
            let key = name(&item.path)?;
            let file_parent = plan.parent(&src, source, &item.path, &BTreeMap::new())?;
            if item.kind == Kind::Directory {
                if Stamp::of(&file_parent.child(key)?.0.metadata()?) != item.source {
                    return Err(stale(&item.path));
                }
            } else if file_parent.regular(key)?.1 != item.source {
                return Err(stale(&item.path));
            }
            let parent = item.path.parent().unwrap_or(Path::new(""));
            if !pending.contains(parent) {
                let dest_parent = plan.parent(&dst, dest, &item.path, &BTreeMap::new())?;
                if let Some(old) = item.old {
                    if dest_parent.regular(key)?.1 != old {
                        return Err(stale(&item.path));
                    }
                } else if dest_parent.exists(key)? {
                    return Err(stale(&item.path));
                }
            }
            if item.kind == Kind::Directory {
                pending.insert(item.path.as_path());
            }
        }
        Ok(())
    };
    check_selected().map_err(|e| e.to_string())?;
    let mut tx = Transaction::new(&dst).map_err(|e| e.to_string())?;
    let recovery = plan.roots[dest].join(&tx.name);
    let mut progress = Progress::default();
    let mut perform = || -> io::Result<()> {
        let mut buffer = vec![0u8; 128 * 1024];
        for (_, item) in &selected {
            active(cancel)?;
            if item.kind != Kind::Directory {
                let key = name(&item.path)?;
                let parent = plan.parent(&src, source, &item.path, &tx.created)?;
                let (mut original, before) = parent.regular(key)?;
                if before != item.source {
                    return Err(stale(&item.path));
                }
                let stage = tx.backup_parent(&item.path, true)?;
                let mut file = stage.open(key, libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY)?;
                let staged_result = (|| -> io::Result<()> {
                    let mut remaining = before.size;
                    while remaining > 0 {
                        active(cancel)?;
                        let chunk = remaining.min(buffer.len() as u64) as usize;
                        original.read_exact(&mut buffer[..chunk])?;
                        file.write_all(&buffer[..chunk])?;
                        remaining -= chunk as u64;
                        progress.bytes = progress.bytes.saturating_add(chunk as u64);
                        update(progress);
                    }
                    platform_fs::copy_file(&original, &file, platform_fs::CopyMode::Metadata)?;
                    file.sync_all()?;
                    Ok(())
                })();
                let staged = Stamp::of(&file.metadata()?);
                tx.staged.insert(item.path.clone(), staged);
                staged_result?;
                if Stamp::of(&original.metadata()?) != before || staged.size != before.size {
                    return Err(stale(&item.path));
                }
            }
            progress.prepared += 1;
            update(progress);
        }
        progress.publishing = true;
        update(progress);
        for &(index, item) in &selected {
            active(cancel)?;
            plan.root(source)?;
            plan.root(dest)?;
            let key = name(&item.path)?;
            let src_parent = plan.parent(&src, source, &item.path, &BTreeMap::new())?;
            let parent = plan.parent(&dst, dest, &item.path, &tx.created)?;
            let installed = if item.kind == Kind::Directory {
                if Stamp::of(&src_parent.child(key)?.0.metadata()?) != item.source {
                    return Err(stale(&item.path));
                }
                parent.mkdir(key)?;
                let stamp = Stamp::of(&parent.child(key)?.0.metadata()?);
                tx.created.insert(item.path.clone(), stamp.id);
                stamp
            } else {
                if src_parent.regular(key)?.1 != item.source {
                    return Err(stale(&item.path));
                }
                if let Some(old) = item.old
                    && parent.regular(key)?.1 != old
                {
                    return Err(stale(&item.path));
                }
                let stage = tx.backup_parent(&item.path, false)?;
                let (staged, expected) = stage.regular(key)?;
                if tx.staged.get(&item.path) != Some(&expected) {
                    return Err(stale(&item.path));
                }
                stage.publish(key, &parent, item.old.is_some())?;
                // After a swap this path holds the user's previous file. Remove it
                // from the cleanup list before any further check can fail.
                tx.staged.remove(&item.path);
                let actual = Stamp::of(&staged.metadata()?);
                tx.installed.push((index, actual));
                if !same_after_rename(expected, actual) {
                    return Err(stale(&item.path));
                }
                if let Some(old) = item.old
                    && !same_after_rename(old, stage.regular(key)?.1)
                {
                    return Err(stale(&item.path));
                }
                progress.applied += 1;
                update(progress);
                continue;
            };
            tx.installed.push((index, installed));
            progress.applied += 1;
            update(progress);
        }
        active(cancel)
    };
    let result = perform();
    let rollback = result.is_ok() || tx.rollback(plan, &dst);
    tx.cleanup(&dst);
    let backup = dst
        .exists(tx.name.as_os_str())
        .unwrap_or(true)
        .then_some(recovery);
    match result {
        Ok(()) => Ok(Report {
            count: selected.len(),
            backup,
        }),
        Err(error) => {
            let suffix = if rollback {
                crate::tr::compare::CHANGES_ROLLED_BACK.get()
            } else {
                crate::tr::compare::ROLLBACK_INCOMPLETE.get()
            };
            let left = backup
                .map(|p| format!(" · {}", p.display()))
                .unwrap_or_default();
            Err(format!("{error} · {suffix}{left}"))
        }
    }
}
