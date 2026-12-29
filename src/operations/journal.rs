//! Per-job inverse operations. Only the current session retains the journal.
//! Copies go to Trash on undo. Moves and restorations use exclusive renames.
use super::*;
use sha2::{Digest, Sha256};

pub(super) const MAX_SNAPSHOT: usize = 250_000;
pub(crate) const MAX_ACTIONS: usize = 16_384;

fn changed(path: &Path) -> io::Error {
    io::Error::other(crate::tr::operations::item_changed(&path.display()))
}

fn parent(path: &Path) -> io::Result<&Path> {
    path.parent().ok_or_else(|| changed(path))
}

fn parent_id(path: &Path) -> io::Result<(u64, u64)> {
    let dir = parent(path)?;
    let st = fingerprint(dir)?;
    if !st.is_directory() {
        return Err(changed(dir));
    }
    Ok((st.device, st.inode))
}

// Hash metadata in a stable order, without reading user files or following links.
// This is necessary for copies: editing a deeply nested file does not touch the
// root directory timestamp. Keep only the digest after copying a large tree.
fn children(root: &Path, cancel: &AtomicBool, owned: Option<&Manifest>) -> io::Result<[u8; 32]> {
    let mut digest = Sha256::new();
    let mut stack = vec![root.to_owned()];
    let mut count = 0;
    while let Some(dir) = stack.pop() {
        let mut entries = Vec::new();
        for entry in fs::read_dir(&dir)? {
            if cancel.load(Ordering::Acquire) {
                return Err(io::Error::from(io::ErrorKind::Interrupted));
            }
            count += 1;
            if count > MAX_SNAPSHOT {
                return Err(changed(root));
            }
            entries.push(entry?.file_name());
        }
        entries.sort_unstable();
        for name in entries {
            if cancel.load(Ordering::Acquire) {
                return Err(io::Error::from(io::ErrorKind::Interrupted));
            }
            let path = dir.join(name);
            let bytes = path.strip_prefix(root).unwrap().as_os_str().as_bytes();
            let st = fingerprint(&path)?;
            if owned.is_some_and(|files| files.get(&path) != Some(&st)) {
                return Err(changed(&path));
            }
            digest.update(bytes.len().to_le_bytes());
            digest.update(bytes);
            digest.update(st.device.to_le_bytes());
            digest.update(st.inode.to_le_bytes());
            digest.update(st.size.to_le_bytes());
            digest.update(st.mode.to_le_bytes());
            digest.update(st.modified.0.to_le_bytes());
            digest.update(st.modified.1.to_le_bytes());
            digest.update(st.changed.0.to_le_bytes());
            digest.update(st.changed.1.to_le_bytes());
            if st.is_directory() {
                stack.push(path);
            }
        }
    }
    if owned.is_some_and(|files| files.len() != count + 1) {
        return Err(changed(root));
    }
    Ok(digest.finalize().into())
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Stamp {
    root: Fingerprint,
    tree: Option<[u8; 32]>,
}

impl Stamp {
    pub(crate) fn for_queue(path: &Path, deep: bool, cancel: &AtomicBool) -> io::Result<Self> {
        Self::before_publish(path, !deep, cancel)
    }

    pub(crate) fn identity(&self) -> volume::Id {
        (self.root.device, self.root.inode)
    }

    pub(crate) fn directory(&self) -> bool {
        self.root.is_directory()
    }

    pub(crate) fn valid_source(&self, deep: bool) -> bool {
        (self.root.is_file()
            || self.directory()
            || self.root.mode & mode_bits(libc::S_IFMT) == mode_bits(libc::S_IFLNK))
            && self.tree.is_some() == (deep && self.directory())
    }

    pub(crate) fn matches_move(&self, path: &Path) -> bool {
        self.check(path, &AtomicBool::new(false)).is_ok()
    }

    pub(crate) fn matches_copy(
        &self,
        source: &Path,
        other: &Self,
        target: &Path,
    ) -> io::Result<bool> {
        resume::same_contents(source, &self.root, target, &other.root, None)
    }

    // Validation is mandatory even if retaining a later undo action fails.
    pub(super) fn before_publish(
        path: &Path,
        direct_move: bool,
        cancel: &AtomicBool,
    ) -> io::Result<Self> {
        Self::before_publish_checked(path, direct_move, cancel, None)
    }
    pub(super) fn before_publish_checked(
        path: &Path,
        direct_move: bool,
        cancel: &AtomicBool,
        owned: Option<&Manifest>,
    ) -> io::Result<Self> {
        let root = fingerprint(path)?;
        if owned.is_some_and(|files| files.get(path) != Some(&root)) {
            return Err(changed(path));
        }
        let tree = (root.is_directory() && !direct_move)
            .then(|| children(path, cancel, owned))
            .transpose()?;
        Ok(Self { root, tree })
    }
    pub(super) fn check(&self, path: &Path, cancel: &AtomicBool) -> io::Result<()> {
        if !self.root.same_after_rename(&fingerprint(path)?) {
            return Err(changed(path));
        }
        if let Some(expected) = self.tree
            && children(path, cancel, None)? != expected
        {
            return Err(changed(path));
        }
        Ok(())
    }
}

struct Recycled {
    path: PathBuf,
    expected: Fingerprint,
}
impl Recycled {
    fn check(&self) -> io::Result<()> {
        if !self.expected.same_after_rename(&fingerprint(&self.path)?) {
            return Err(changed(&self.path));
        }
        Ok(())
    }
    fn restore(&self, to: &Path) -> io::Result<()> {
        self.check()?;
        rename_exclusive(&self.path, to)
    }
}

struct Origin {
    path: PathBuf,
    id: (u64, u64),
}

impl Origin {
    fn new(path: &Path) -> io::Result<Self> {
        Ok(Self {
            path: path.to_owned(),
            id: parent_id(path)?,
        })
    }
    fn check(&self) -> io::Result<()> {
        if parent_id(&self.path)? != self.id {
            return Err(changed(parent(&self.path)?));
        }
        Ok(())
    }
    fn available(&self) -> io::Result<()> {
        self.check()?;
        if optional_fingerprint(&self.path)?.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                crate::tr::operations::name_in_use(&self.path.display()),
            ));
        }
        Ok(())
    }
}

enum Action {
    // Merged children have their own journal entries. Only remove the exact
    // directory created by this command, and only once it is empty.
    CreatedDirectory {
        current: Origin,
        id: volume::Id,
    },
    Restore {
        item: Recycled,
        origin: Origin,
    },
    Published {
        current: Origin,
        stamp: Stamp,
        disposition: Disposition,
        previous: Option<Recycled>,
    },
}
enum Disposition {
    Copy,
    Move(Origin),
    CrossVolume(Origin, Box<Recycled>),
    Rename(Origin),
}

#[derive(Default)]
pub(crate) struct Batch {
    actions: Vec<Action>,
    unavailable: bool,
}
impl Batch {
    pub(crate) fn len(&self) -> usize {
        self.actions.len()
    }
    pub(crate) fn unavailable(&self) -> bool {
        self.unavailable
    }
    fn push(&mut self, entry: Option<Action>) {
        if self.unavailable {
            return;
        }
        if let Some(action) = entry
            && self.actions.len() < MAX_ACTIONS
        {
            self.actions.push(action);
        } else {
            // Never undo only part of an untracked operation, or unexpectedly
            // skip an untracked operation and undo an earlier user command.
            self.actions.clear();
            self.unavailable = true;
        }
    }
    // A replacement may have recycled a destination published earlier in
    // this same batch. The preflight cannot verify both generations at once.
    // Avoid offering an impossible undo, and block undo of an older command.
    pub(super) fn finish(&mut self) {
        let duplicate = {
            let mut seen = std::collections::HashSet::with_capacity(self.actions.len());
            let mut published = std::collections::HashSet::new();
            self.actions.iter().any(|action| {
                if !seen.insert(action.subject()) {
                    return true;
                }
                // Differently cased names may alias the same destination on
                // macOS. Match the recycled item's identity as well as paths.
                if let Action::Published {
                    stamp, previous, ..
                } = action
                {
                    if previous.as_ref().is_some_and(|old| {
                        published.contains(&(old.expected.device, old.expected.inode))
                    }) {
                        return true;
                    }
                    published.insert((stamp.root.device, stamp.root.inode));
                }
                false
            })
        };
        if duplicate {
            self.push(None);
        }
    }

    pub(crate) fn renamed(source: &Path, target: &Path, id: (u64, u64)) -> Self {
        let mut batch = Self::default();
        if source != target {
            let action = (|| {
                let root = fingerprint(target).ok()?;
                if (root.device, root.inode) != id {
                    return None;
                }
                Some(Action::Published {
                    current: Origin::new(target).ok()?,
                    stamp: Stamp { root, tree: None },
                    disposition: Disposition::Rename(Origin::new(source).ok()?),
                    previous: None,
                })
            })();
            batch.push(action);
        }
        batch
    }
    pub(crate) fn apply(&mut self, cancel: &AtomicBool) -> Report {
        let trash: TrashHandler = Arc::new(trash::recycle);
        self.apply_with(cancel, &trash)
    }
    pub(super) fn apply_with(&mut self, cancel: &AtomicBool, trash: &TrashHandler) -> Report {
        let mut report = Report::default();
        let mut run = || -> io::Result<()> {
            for action in &self.actions {
                if cancel.load(Ordering::Acquire) {
                    return Err(io::ErrorKind::Interrupted.into());
                }
                action.check(cancel)?;
            }
            while let Some(action) = self.actions.last() {
                if cancel.load(Ordering::Acquire) {
                    return Err(io::ErrorKind::Interrupted.into());
                }
                if let Some(pair) = action.undo(trash, cancel)? {
                    report.moved.push(pair);
                }
                #[cfg(target_os = "linux")]
                action.cleanup_trash_info();
                report.count += 1;
                self.actions.pop();
            }
            Ok(())
        };
        report.error = run().err();
        report
    }
}

#[derive(Default)]
pub(crate) struct Report {
    pub count: usize,
    pub moved: Vec<(PathBuf, PathBuf)>,
    pub error: Option<io::Error>,
}

impl Action {
    // The inverse operation can still roll back after an individual restore.
    // Retire FreeDesktop Trash metadata only after the whole action commits.
    #[cfg(target_os = "linux")]
    fn cleanup_trash_info(&self) {
        let forget = |entry: &Recycled| {
            trash::forget(&entry.path, (entry.expected.device, entry.expected.inode));
        };
        match self {
            Self::CreatedDirectory { .. } => {}
            Self::Restore { item, .. } => forget(item),
            Self::Published {
                disposition,
                previous,
                ..
            } => {
                if let Disposition::CrossVolume(_, item) = disposition {
                    forget(item);
                }
                if let Some(item) = previous {
                    forget(item);
                }
            }
        }
    }

    fn subject(&self) -> &Path {
        match self {
            Self::Restore { origin, .. } => &origin.path,
            Self::CreatedDirectory { current, .. } | Self::Published { current, .. } => {
                &current.path
            }
        }
    }
    fn check(&self, cancel: &AtomicBool) -> io::Result<()> {
        match self {
            Self::CreatedDirectory { current, id } => {
                current.check()?;
                recovery::pinned_directory(&current.path, *id).map(drop)
            }
            Self::Restore { item, origin } => {
                origin.available()?;
                item.check()
            }
            Self::Published {
                current,
                stamp,
                disposition,
                previous,
            } => {
                current.check()?;
                stamp.check(&current.path, cancel)?;
                if let Some(old) = previous {
                    old.check()?;
                }
                match disposition {
                    Disposition::Copy => Ok(()),
                    Disposition::Move(origin) => origin.available(),
                    Disposition::CrossVolume(origin, item) => {
                        origin.available()?;
                        item.check()
                    }
                    Disposition::Rename(origin) => {
                        origin.check()?;
                        // rename_in_place handles case-only moves safely.
                        if let Some(found) = optional_fingerprint(&origin.path)?
                            && !stamp.root.same_object(&found)
                        {
                            return Err(changed(&origin.path));
                        }
                        Ok(())
                    }
                }
            }
        }
    }

    fn undo(
        &self,
        trash: &TrashHandler,
        cancel: &AtomicBool,
    ) -> io::Result<Option<(PathBuf, PathBuf)>> {
        match self {
            Self::CreatedDirectory { current, .. } => {
                self.check(cancel)?;
                match fs::remove_dir(&current.path) {
                    Ok(()) => {}
                    // A concurrently created child must survive Undo.
                    Err(e) if e.kind() == io::ErrorKind::DirectoryNotEmpty => {}
                    Err(e) => return Err(e),
                }
                Ok(None)
            }
            Self::Restore { item, origin } => {
                origin.available()?;
                item.restore(&origin.path)?;
                Ok(None)
            }
            Self::Published {
                current,
                stamp,
                disposition,
                previous,
            } => {
                let path = &current.path;
                current.check()?;
                if !stamp.root.same_after_rename(&fingerprint(path)?) {
                    return Err(changed(path));
                }
                match disposition {
                    Disposition::Move(origin) => {
                        origin.available()?;
                        rename_exclusive(path, &origin.path)?;
                        if let Some(old) = previous
                            && let Err(error) = old.restore(path)
                        {
                            rollback(&origin.path, path)?;
                            return Err(error);
                        }
                        Ok(Some((path.clone(), origin.path.clone())))
                    }
                    Disposition::Rename(origin) => {
                        origin.check()?;
                        if let Some(name) = origin.path.file_name().and_then(|n| n.to_str()) {
                            rename_in_place(path, name, (stamp.root.device, stamp.root.inode))?;
                        } else {
                            rename_exclusive(path, &origin.path)?;
                        }
                        Ok(Some((path.clone(), origin.path.clone())))
                    }
                    Disposition::Copy | Disposition::CrossVolume(..) => {
                        // Recheck the staged object before trashing it. Roll back
                        // via exclusive renames if a file changed under our feet.
                        let mut stage = Stage::new(parent(path)?)?;
                        let held = stage
                            .path
                            .join(path.file_name().ok_or_else(|| changed(path))?);
                        stage.track(path, recovery::Kind::Undo(stamp.root.clone()))?;
                        current.check()?;
                        if !stamp.root.same_after_rename(&fingerprint(path)?) {
                            return Err(changed(path));
                        }
                        stage.preserve = true;
                        if let Err(e) = rename_exclusive(path, &held) {
                            let _ = fs::remove_dir(&stage.path);
                            return Err(e);
                        }
                        let mut restored_origin = false;
                        let mut restored_previous = false;
                        let result = (|| -> io::Result<()> {
                            stamp.check(&held, cancel)?;
                            if let Disposition::CrossVolume(origin, source) = disposition {
                                origin.available()?;
                                source.restore(&origin.path)?;
                                restored_origin = true;
                            }
                            if let Some(old) = previous {
                                old.restore(path)?;
                                restored_previous = true;
                            }
                            current.check()?;
                            if !stage.intact() {
                                return Err(changed(&held));
                            }
                            stamp.check(&held, cancel)?;
                            trash(&held, path)?;
                            Ok(())
                        })();
                        if let Err(error) = result {
                            // Trash may have succeeded before reporting an error.
                            // Never put restored versions back at risk if the item
                            // we would roll back has vanished or been replaced.
                            if current.check().is_err()
                                || !stage.intact()
                                || stamp.check(&held, &AtomicBool::new(false)).is_err()
                            {
                                return Err(changed(&held));
                            }
                            if restored_previous && let Some(old) = previous {
                                rollback_verified(path, old, &held)?;
                            }
                            if restored_origin
                                && let Disposition::CrossVolume(origin, source) = disposition
                            {
                                rollback_verified(&origin.path, source, &held)?;
                            }
                            rollback(&held, path)?;
                            let _ = fs::remove_dir(&stage.path);
                            return Err(error);
                        }
                        let _ = fs::remove_dir(&stage.path);
                        Ok(None)
                    }
                }
            }
        }
    }
}

fn rollback_verified(from: &Path, old: &Recycled, held: &Path) -> io::Result<()> {
    if !fingerprint(from).is_ok_and(|s| s.same_after_rename(&old.expected))
        || rename_exclusive(from, &old.path).is_err()
    {
        return Err(preserved(held));
    }
    Ok(())
}
fn rollback(from: &Path, to: &Path) -> io::Result<()> {
    rename_exclusive(from, to).map_err(|_| preserved(from))
}
fn preserved(path: &Path) -> io::Error {
    io::Error::other(crate::tr::operations::recovery_path(&path.display()))
}

impl Shared {
    pub(super) fn remember_directory(&self, path: &Path, id: volume::Id) {
        let action = Origin::new(path)
            .ok()
            .map(|current| Action::CreatedDirectory { current, id });
        self.lock().journal.push(action);
    }
    pub(super) fn remember_trash(&self, source: &Source, path: Option<PathBuf>) {
        let action = (|| {
            Some(Action::Restore {
                origin: Origin::new(&source.path).ok()?,
                item: Recycled {
                    path: path?,
                    expected: source.manifest[Path::new("")].clone(),
                },
            })
        })();
        self.lock().journal.push(action);
    }
    pub(super) fn remember_publication(
        &self,
        path: &Path,
        stamp: Option<Stamp>,
        moved: Option<&Source>,
        cross_volume: Option<Option<PathBuf>>,
        previous: Option<(Option<PathBuf>, Fingerprint)>,
    ) {
        let action = (|| {
            let disposition = if let Some(source) = moved {
                let origin = Origin::new(&source.path).ok()?;
                if let Some(recycled) = cross_volume {
                    Disposition::CrossVolume(
                        origin,
                        Box::new(Recycled {
                            path: recycled?,
                            expected: source.manifest[Path::new("")].clone(),
                        }),
                    )
                } else {
                    Disposition::Move(origin)
                }
            } else {
                Disposition::Copy
            };
            Some(Action::Published {
                current: Origin::new(path).ok()?,
                stamp: stamp?,
                disposition,
                previous: if let Some((path, expected)) = previous {
                    Some(Recycled {
                        path: path?,
                        expected,
                    })
                } else {
                    None
                },
            })
        })();
        self.lock().journal.push(action);
    }
}
