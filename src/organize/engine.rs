//! Plan and move files below one directory. Keep every mutation relative to
//! an open directory and verify both source and destination on each pass.
use super::rules::Rule;
use crate::files::protected_entry as protected;
use crate::{
    files::FileEntry,
    platform::fs::{self, Rename},
    tr::{bulk, organize as tr},
};
use std::collections::{BTreeMap, HashMap};
use std::ffi::CStr;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

type Moves = Vec<(PathBuf, PathBuf)>;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
struct Id {
    dev: u64,
    ino: u64,
    born: (i64, i64),
}

impl Id {
    fn at(dir: &File, name: &CStr, stat: &libc::stat) -> io::Result<Self> {
        Ok(Self {
            dev: fs::device_number(stat.st_dev),
            ino: stat.st_ino,
            born: fs::birth_time(dir, name, stat)?,
        })
    }
    fn of(dir: &File) -> io::Result<Self> {
        Self::at(dir, c".", &fs::stat_at(dir, c".")?)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Stamp {
    id: Id,
    size: i64,
    modified: (i64, i64),
    changed: (i64, i64),
    mode: u32,
}

impl Stamp {
    fn after_rename(self, actual: Self) -> bool {
        Self {
            changed: actual.changed,
            ..self
        } == actual
    }
}

fn stale() -> io::Error {
    io::Error::other(bulk::ITEM_CHANGED.get())
}
fn check(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Acquire) {
        return Err(io::Error::other(crate::tr::common::CANCELLED.get()));
    }
    Ok(())
}

fn file_stamp(dir: &File, name: &CStr) -> io::Result<Stamp> {
    let s = fs::stat_at(dir, name)?;
    if s.st_mode & libc::S_IFMT != libc::S_IFREG {
        return Err(stale());
    }
    Ok(Stamp {
        id: Id::at(dir, name, &s)?,
        size: s.st_size,
        modified: (s.st_mtime, s.st_mtime_nsec),
        changed: (s.st_ctime, s.st_ctime_nsec),
        mode: fs::mode_bits(s.st_mode),
    })
}

fn open_root(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
}

fn parts(target: &Path) -> io::Result<(&Path, &Path)> {
    Ok((
        target.parent().ok_or_else(stale)?,
        Path::new(target.file_name().ok_or_else(stale)?),
    ))
}

#[derive(Clone)]
struct Layout {
    root: PathBuf,
    id: Id,
    // None means the folder was absent during the preview.
    folders: BTreeMap<PathBuf, Option<Id>>,
    created: Vec<PathBuf>,
}

impl Layout {
    fn root(&self) -> io::Result<File> {
        let handle = open_root(&self.root)?;
        if Id::of(&handle)? != self.id {
            return Err(io::Error::other(bulk::STALE_FOLDER.get()));
        }
        Ok(handle)
    }

    fn inspect(&mut self, root: &File, target: &Path) -> io::Result<()> {
        let (parent, leaf) = parts(target)?;
        let mut folder = Some(root.try_clone()?);
        let mut path = PathBuf::new();
        for part in parent {
            path.push(part);
            let name = fs::c_path(Path::new(part))?;
            folder = match folder {
                Some(dir) if fs::lookup_at(&dir, &name)?.is_some() => Some(fs::open_at(
                    &dir,
                    &name,
                    libc::O_DIRECTORY | libc::O_RDONLY,
                    0,
                )?),
                _ => None,
            };
            let id = folder.as_ref().map(Id::of).transpose()?;
            if id.is_some_and(|id| id.dev != self.id.dev) {
                return Err(stale());
            }
            // Never replace an earlier row's expected parent if this row races
            // a directory substitution during the same preview.
            if *self.folders.entry(path.clone()).or_insert(id) != id {
                return Err(stale());
            }
        }
        if let Some(handle) = folder
            && fs::lookup_at(&handle, &fs::c_path(leaf)?)?.is_some()
        {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                bulk::NAME_TAKEN.get(),
            ));
        }
        Ok(())
    }

    fn resolve(&mut self, root: &File, parent: &Path, create: bool) -> io::Result<File> {
        let mut dir = root.try_clone()?;
        let mut path = PathBuf::new();
        for part in parent {
            path.push(part);
            let name = fs::c_path(Path::new(part))?;
            let expected = self.folders.get_mut(&path).ok_or_else(stale)?;
            if expected.is_none() {
                if !create {
                    return Err(stale());
                }
                fs::mkdir_at(&dir, &name, 0o755)?;
            }
            dir = fs::open_at(&dir, &name, libc::O_RDONLY | libc::O_DIRECTORY, 0)?;
            let id = Id::of(&dir)?;
            if id.dev != self.id.dev || expected.is_some_and(|e| e != id) {
                return Err(stale());
            }
            if expected.is_none() {
                *expected = Some(id);
                self.created.push(path.clone());
            }
        }
        Ok(dir)
    }

    fn cleanup(&mut self, root: &File) {
        // Leave directories that were replaced or received a file after our move.
        while let Some(path) = self.created.pop() {
            let Ok((parent, leaf)) = parts(&path) else {
                continue;
            };
            let Ok(dir) = self.resolve(root, parent, false) else {
                continue;
            };
            let Ok(name) = fs::c_path(leaf) else {
                continue;
            };
            if let Ok(stat) = fs::stat_at(&dir, &name)
                && stat.st_mode & libc::S_IFMT == libc::S_IFDIR
                && let Ok(id) = Id::at(&dir, &name, &stat)
                && self.folders.get(&path) == Some(&Some(id))
            {
                let _ = fs::unlink_at(&dir, &name, true);
            }
        }
    }
}

#[derive(Clone)]
struct Item {
    source: PathBuf,
    target: PathBuf,
    stamp: Stamp,
    ordinal: usize,
}

pub(super) struct Row {
    pub source: String,
    pub path: PathBuf,
    pub target: PathBuf,
    pub problem: Option<&'static str>,
    pub fallback: bool,
    pub unknown_format: bool,
    item: Option<Item>,
}

pub(super) struct Plan {
    rule: Rule,
    layout: Layout,
    pub rows: Vec<Row>,
    pub conflicts: usize,
    pub filtered: usize,
}

fn key(path: &Path, sensitive: bool) -> String {
    let value = path.to_string_lossy();
    if sensitive {
        fs::normalized_name(&value)
    } else {
        fs::archive_key(&value)
    }
}

// Different leaves can still collide when two rule expansions spell the
// same *directory* differently. Flag every affected row before mkdir.
pub(super) fn folder_aliases<'a>(
    folders: impl Iterator<Item = &'a PathBuf>,
    sensitive: bool,
) -> HashMap<String, bool> {
    let mut aliases = HashMap::new();
    for path in folders {
        aliases
            .entry(key(path, sensitive))
            .and_modify(|collision| *collision = true)
            .or_insert(false);
    }
    aliases
}

// Refresh the exact original selection in panel order. A new file at
// the same path must stay a conflict rather than silently becoming marked.
pub(super) fn refresh_selected(
    entries: &[FileEntry],
    root: &Path,
) -> Result<Vec<FileEntry>, String> {
    let current = crate::files::read_directory(root, true).map_err(|e| bulk::folder_error(&e))?;
    let mut by_path: HashMap<_, _> = current.into_iter().map(|e| (e.path.clone(), e)).collect();
    Ok(entries
        .iter()
        .map(|selected| {
            by_path
                .remove(&selected.path)
                .filter(|e| {
                    selected.identity.is_some()
                        && e.identity == selected.identity
                        && !e.is_dir
                        && !e.is_symlink
                })
                .unwrap_or_else(|| selected.clone())
        })
        .collect())
}

pub(super) fn preview(
    entries: &[FileEntry],
    root: &Path,
    pattern: &str,
    mask: &str,
    cancel: &AtomicBool,
) -> Result<Plan, String> {
    let rule = Rule::parse(pattern, mask)?;
    if !root.is_absolute() || root.iter().any(|part| protected(part) || part == "..") {
        return Err(tr::UNSAFE_FOLDER.get().into());
    }
    let canonical = root.canonicalize().map_err(|e| bulk::folder_error(&e))?;
    if canonical.iter().any(protected) {
        return Err(tr::UNSAFE_FOLDER.get().into());
    }
    let dir = open_root(root).map_err(|e| bulk::folder_error(&e))?;
    let sensitive = fs::case_sensitive(&dir);
    let mut layout = Layout {
        root: root.to_owned(),
        id: Id::of(&dir).map_err(|e| e.to_string())?,
        folders: BTreeMap::new(),
        created: Vec::new(),
    };
    let mut rows: Vec<Row> = Vec::new();
    let mut targets = HashMap::<String, usize>::new();
    let mut sources = HashMap::<String, usize>::new();
    let mut total_paths = 0;
    for entry in entries {
        check(cancel).map_err(|e| e.to_string())?;
        if entry.is_dir || entry.is_symlink || !rule.matches(&entry.name) {
            continue;
        }
        if rows.len() == crate::operations::journal::MAX_ACTIONS {
            return Err(tr::LIMIT.get().into());
        }
        if entry.path.parent() != Some(root) {
            return Err(bulk::MIXED_PARENT_FOLDERS.get().into());
        }
        let mut row = Row {
            source: crate::workflow_ui::clean(Path::new(&entry.name)),
            path: entry.path.clone(),
            target: PathBuf::new(),
            problem: None,
            fallback: false,
            unknown_format: false,
            item: None,
        };
        let build = (|| {
            let original = entry.path.file_name().ok_or(bulk::INVALID_NAME.get())?;
            if protected(original) {
                return Err(tr::UNSAFE_FOLDER.get());
            }
            let name = fs::c_path(Path::new(original)).map_err(|_| bulk::INVALID_NAME.get())?;
            let stamp = file_stamp(&dir, &name).map_err(|_| bulk::ITEM_CHANGED.get())?;
            if Some((stamp.id.dev, stamp.id.ino)) != entry.identity
                || stamp.size as u64 != entry.size
            {
                return Err(bulk::ITEM_CHANGED.get());
            }
            let ordinal = rows.len() + 1;
            let (target, fallback, unknown_format) =
                rule.render(&entry.path, entry.kind, ordinal)?;
            row.unknown_format = unknown_format;
            row.target = target;
            row.fallback = fallback;
            layout.inspect(&dir, &row.target).map_err(|err| {
                if err.kind() == io::ErrorKind::AlreadyExists {
                    bulk::NAME_TAKEN.get()
                } else {
                    tr::UNSAFE_FOLDER.get()
                }
            })?;
            if file_stamp(&dir, &name).ok() != Some(stamp) {
                return Err(bulk::ITEM_CHANGED.get());
            }
            Ok(Item {
                source: original.into(),
                target: row.target.clone(),
                ordinal,
                stamp,
            })
        })();
        total_paths += row.target.as_os_str().len();
        if total_paths > 32 * 1024 * 1024 {
            return Err(tr::LIMIT.get().into());
        }
        match build {
            Ok(item) => {
                if let Some(i) = targets.insert(key(&item.target, sensitive), rows.len()) {
                    rows[i].problem = Some(bulk::DUPLICATE_NAMES.get());
                    row.problem = Some(bulk::DUPLICATE_NAMES.get());
                }
                if let Some(i) = sources.insert(key(&item.source, sensitive), rows.len()) {
                    rows[i].problem = Some(bulk::DUPLICATE_SELECTION.get());
                    row.problem = Some(bulk::DUPLICATE_SELECTION.get());
                }
                row.item = Some(item);
            }
            Err(problem) => row.problem = Some(problem),
        }
        rows.push(row);
    }
    // A filename in one rule expansion must not be a directory for another.
    let aliases = folder_aliases(layout.folders.keys(), sensitive);
    for i in 0..rows.len() {
        check(cancel).map_err(|e| e.to_string())?;
        for parent in rows[i].target.clone().ancestors().skip(1) {
            let key = key(parent, sensitive);
            if aliases.get(&key) == Some(&true) {
                rows[i].problem = Some(bulk::DUPLICATE_NAMES.get());
            }
            if let Some(&j) = targets.get(&key) {
                rows[i].problem = Some(bulk::DUPLICATE_NAMES.get());
                rows[j].problem = Some(bulk::DUPLICATE_NAMES.get());
            }
        }
    }
    rows.sort_by(|a, b| {
        a.target
            .parent()
            .cmp(&b.target.parent())
            .then_with(|| a.target.cmp(&b.target))
            .then_with(|| a.source.cmp(&b.source))
    });
    let conflicts = rows.iter().filter(|r| r.problem.is_some()).count();
    Ok(Plan {
        rule,
        layout,
        filtered: entries.len() - rows.len(),
        rows,
        conflicts,
    })
}

pub(crate) struct Undo {
    layout: Layout,
    items: Vec<Item>,
}

impl Undo {
    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn apply(&mut self, cancel: &AtomicBool) -> Result<Moves, String> {
        let paths = self.run(None, cancel)?;
        self.items.clear();
        Ok(paths)
    }

    fn run(&mut self, rule: Option<&Rule>, cancel: &AtomicBool) -> Result<Moves, String> {
        let reverse = rule.is_none();
        let mut renamed = HashMap::new();
        let root = self.layout.root().map_err(|e| e.to_string())?;
        let mut completed = 0;
        let result = (|| -> io::Result<()> {
            for item in &self.items {
                check(cancel)?;
                let original = fs::c_path(&item.source)?;
                if reverse {
                    if fs::lookup_at(&root, &original)?.is_some() {
                        return Err(io::Error::other(bulk::NAME_TAKEN.get()));
                    }
                    let (parent, name) = parts(&item.target)?;
                    let directory = self.layout.resolve(&root, parent, false)?;
                    if file_stamp(&directory, &fs::c_path(name)?)? != item.stamp {
                        return Err(stale());
                    }
                } else {
                    if file_stamp(&root, &original)? != item.stamp {
                        return Err(stale());
                    }
                    // Metadata-derived destinations can change independently
                    // of a coarse filesystem timestamp. Rebuild all marked
                    // paths before the first mkdir or move.
                    if let Some(rule) = rule.filter(|r| r.uses_metadata()) {
                        let path = self.layout.root.join(&item.source);
                        let kind = crate::files::classify(&path, false);
                        let (target, _, _) = rule
                            .render(&path, kind, item.ordinal)
                            .map_err(|_| stale())?;
                        if target != item.target || file_stamp(&root, &original)? != item.stamp {
                            return Err(stale());
                        }
                    }
                }
            }
            for item in &self.items {
                check(cancel)?;
                self.layout.root()?;
                move_file(
                    &mut self.layout,
                    &root,
                    item,
                    reverse,
                    !reverse,
                    &mut renamed,
                )?;
                completed += 1;
            }
            self.layout.root()?;
            Ok(())
        })();
        if let Err(error) = result {
            let mut failed = None;
            for item in self.items[..completed].iter().rev() {
                if move_file(&mut self.layout, &root, item, !reverse, false, &mut renamed).is_err()
                {
                    failed = Some(item);
                }
            }
            if !reverse {
                self.layout.cleanup(&root);
            }
            if let Some(item) = failed {
                let location =
                    self.layout
                        .root
                        .join(if reverse { &item.source } else { &item.target });
                return Err(tr::restore_failed(&location.display()));
            }
            self.refresh_stamps(&renamed);
            return Err(error.to_string());
        }
        self.refresh_stamps(&renamed);
        if reverse {
            self.layout.cleanup(&root);
        }
        Ok(self
            .items
            .iter()
            .map(|item| {
                let mut pair = (
                    self.layout.root.join(&item.source),
                    self.layout.root.join(&item.target),
                );
                if reverse {
                    std::mem::swap(&mut pair.0, &mut pair.1);
                }
                pair
            })
            .collect())
    }

    fn refresh_stamps(&mut self, renamed: &HashMap<Id, Stamp>) {
        for item in &mut self.items {
            if let Some(stamp) = renamed.get(&item.stamp.id) {
                item.stamp = *stamp;
            }
        }
    }
}

fn move_file(
    layout: &mut Layout,
    root: &File,
    item: &Item,
    reverse: bool,
    create: bool,
    renamed: &mut HashMap<Id, Stamp>,
) -> io::Result<()> {
    let (parent, leaf) = parts(&item.target)?;
    let dir = layout.resolve(root, parent, create)?;
    let old = fs::c_path(&item.source)?;
    let new = fs::c_path(leaf)?;
    let (from, source, to, target) = if reverse {
        (&dir, &new, root, &old)
    } else {
        (root, &old, &dir, &new)
    };
    // A previous step may have renamed a hard link to this same inode.
    let expected = *renamed.get(&item.stamp.id).unwrap_or(&item.stamp);
    if file_stamp(from, source)? != expected {
        return Err(stale());
    }
    fs::rename_at(from, source, to, target, Rename::Exclusive)?;
    // A held descriptor still works if a parent has been detached. Reopen
    // the reviewed path before considering the move visible and successful.
    let actual = file_stamp(to, target).ok();
    if !actual.is_some_and(|now| expected.after_rename(now))
        || layout.resolve(root, parent, false).is_err()
    {
        // Never move a concurrently substituted object back into the source.
        if actual.is_none_or(|now| now.id != item.stamp.id)
            || fs::rename_at(to, target, from, source, Rename::Exclusive).is_err()
        {
            let at = if reverse { &item.source } else { &item.target };
            return Err(io::Error::other(tr::restore_failed(
                &layout.root.join(at).display(),
            )));
        }
        if let Ok(now) = file_stamp(from, source)
            && expected.after_rename(now)
        {
            renamed.insert(expected.id, now);
        }
        return Err(stale());
    }
    renamed.insert(expected.id, actual.ok_or_else(stale)?);
    Ok(())
}

pub(super) fn apply(
    plan: &Plan,
    marks: &[bool],
    cancel: &AtomicBool,
) -> Result<(Moves, Undo), String> {
    let mut items = Vec::new();
    let mut folders = BTreeMap::new();
    if marks.len() != plan.rows.len() {
        return Err(tr::REVIEW_REQUIRED.get().into());
    }
    for (row, &marked) in plan.rows.iter().zip(marks) {
        check(cancel).map_err(|e| e.to_string())?;
        if !marked {
            continue;
        }
        let item = row
            .item
            .as_ref()
            .filter(|_| row.problem.is_none())
            .ok_or(tr::REVIEW_REQUIRED.get())?;
        for parent in item
            .target
            .ancestors()
            .skip(1)
            .filter(|p| !p.as_os_str().is_empty())
        {
            folders.insert(parent.to_owned(), plan.layout.folders[parent]);
        }
        items.push(item.clone());
    }
    if items.is_empty() {
        return Err(tr::REVIEW_REQUIRED.get().into());
    }
    if items.len() > crate::operations::journal::MAX_ACTIONS {
        return Err(tr::LIMIT.get().into());
    }
    let mut undo = Undo {
        layout: Layout {
            root: plan.layout.root.clone(),
            id: plan.layout.id,
            folders,
            created: Vec::new(),
        },
        items,
    };
    let moved = undo.run(Some(&plan.rule), cancel)?;
    Ok((moved, undo))
}
