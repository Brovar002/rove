//! Inert F12 selections. Rebuilding the dialog never replays a conflict choice
//! or trusts the path of a file found after a restart.
use super::Native;
use crate::operations::{
    OperationKind, OperationRequest,
    journal::{MAX_ACTIONS, Stamp},
    volume,
};
use crate::tr::{operations as text, queue_local as message};
use crate::transfer_options::Options;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Copy,
    Move,
    PasteCopy,
}

impl Kind {
    fn operation(self) -> OperationKind {
        match self {
            Self::Copy => OperationKind::Copy,
            Self::Move => OperationKind::Move,
            Self::PasteCopy => OperationKind::PasteCopy,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    path: Native,
    parent: volume::Id,
    source: Stamp,
    target: Option<Stamp>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Local {
    kind: Kind,
    destination: Native,
    id: volume::Id,
    entries: Vec<Entry>,
    merge: bool,
}

fn stale() -> io::Error {
    io::Error::other(text::STALE_SELECTION.get())
}

fn destination_changed() -> io::Error {
    io::Error::other(text::CHECK_DESTINATION.get())
}

fn changed(path: &Path) -> io::Error {
    io::Error::other(text::item_changed(&path.display()))
}

fn valid(path: &Path) -> bool {
    path.is_absolute()
        && !path.as_os_str().as_bytes().contains(&0)
        && !path
            .as_os_str()
            .as_bytes()
            .split(|b| *b == b'/')
            .any(|p| p == b".." || p == b".")
}

fn parts(source: &Path) -> io::Result<(&Path, &std::ffi::OsStr)> {
    if !valid(source) || source.as_os_str().as_bytes().ends_with(b"/") {
        return Err(stale());
    }
    Ok((
        source.parent().ok_or_else(stale)?,
        source.file_name().ok_or_else(stale)?,
    ))
}

fn target_stamp(path: &Path) -> io::Result<Option<Stamp>> {
    match Stamp::for_queue(path, false, &AtomicBool::new(false)) {
        Ok(stamp) => Ok(Some(stamp)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

impl Local {
    /// Runs on the queue worker. Clipboard copies may have no prior file IDs,
    /// while a move must already have been authorized against listed IDs.
    pub(super) fn capture(
        request: &OperationRequest,
        expected: Option<volume::Id>,
    ) -> io::Result<Self> {
        let kind = match request.kind {
            OperationKind::Copy => Kind::Copy,
            OperationKind::Move if request.source_ids.is_some() => Kind::Move,
            OperationKind::PasteCopy => Kind::PasteCopy,
            _ => return Err(stale()),
        };
        if request.archive.is_some()
            || request.sources.is_empty()
            || request.sources.len() > MAX_ACTIONS
            || !valid(&request.destination)
        {
            return Err(stale());
        }
        let id = volume::identity(&request.destination)?;
        if expected.is_some_and(|known| known != id) {
            return Err(destination_changed());
        }
        let mut entries = Vec::with_capacity(request.sources.len());
        let cancel = AtomicBool::new(false);
        for path in &request.sources {
            let (parent, name) = parts(path)?;
            let parent = volume::identity(parent)?;
            // A move consumes the original. Include descendants in its stamp:
            // a deep edit need not change its selected directory's mtime.
            let source = Stamp::for_queue(path, kind == Kind::Move, &cancel)?;
            if request
                .source_ids
                .as_ref()
                .is_some_and(|ids| ids.get(path) != Some(&source.identity()))
            {
                return Err(changed(path));
            }
            let target = target_stamp(&request.destination.join(name))?;
            entries.push(Entry {
                path: Native(path.clone()),
                parent,
                source,
                target,
            });
        }
        let record = Self {
            kind,
            destination: Native(request.destination.clone()),
            id,
            entries,
            merge: false,
        };
        record.validate_shape()?;
        Ok(record)
    }

    fn validate_shape(&self) -> io::Result<()> {
        if self.entries.is_empty()
            || self.entries.len() > MAX_ACTIONS
            || !valid(&self.destination.0)
        {
            return Err(stale());
        }
        let mut paths = Vec::with_capacity(self.entries.len());
        for entry in &self.entries {
            let path = &entry.path.0;
            parts(path)?;
            if !entry.source.valid_source(self.kind == Kind::Move)
                || entry
                    .target
                    .as_ref()
                    .is_some_and(|s| !s.valid_source(false))
                || (entry.source.directory() && self.destination.0.starts_with(path))
                || (self.kind != Kind::PasteCopy && self.id == entry.parent)
            {
                return Err(stale());
            }
            paths.push(path);
        }
        paths.sort_unstable();
        if paths.windows(2).any(|p| p[1].starts_with(p[0])) {
            return Err(io::Error::other(text::OVERLAPPING_SOURCES.get()));
        }
        Ok(())
    }

    /// Safe for display during startup, including while a disk is offline.
    pub(super) fn request(&self) -> io::Result<(OperationRequest, volume::Id)> {
        self.validate_shape()?;
        let sources = self.entries.iter().map(|e| e.path.0.clone()).collect();
        let ids = self
            .entries
            .iter()
            .map(|e| (e.path.0.clone(), e.source.identity()))
            .collect::<HashMap<_, _>>();
        Ok((
            OperationRequest {
                sources,
                source_ids: Some(ids.into()),
                kind: self.kind.operation(),
                archive: None,
                destination: self.destination.0.clone(),
            },
            self.id,
        ))
    }

    pub(super) fn contains(&self, source: &Path, target: &Path) -> bool {
        self.entries.iter().any(|entry| {
            let root = &entry.path.0;
            source.starts_with(root)
                && root
                    .parent()
                    .and_then(|base| source.strip_prefix(base).ok())
                    .is_some_and(|rel| {
                        target
                            .strip_prefix(&self.destination.0)
                            .is_ok_and(|part| part == rel)
                    })
        })
    }

    fn check_destination(&self) -> io::Result<()> {
        if volume::identity(&self.destination.0)? != self.id {
            return Err(destination_changed());
        }
        Ok(())
    }

    fn target(&self, entry: &Entry) -> io::Result<PathBuf> {
        let (parent, name) = parts(&entry.path.0)?;
        if volume::identity(parent)? != entry.parent {
            return Err(changed(parent));
        }
        Ok(self.destination.0.join(name))
    }

    /// Return only unfinished roots and the stamps that the user is about to
    /// approve. A changed destination is never a reason to remove a source.
    pub(super) fn review(&self, started: bool) -> io::Result<(OperationRequest, volume::Id, Self)> {
        self.validate_shape()?;
        self.check_destination()?;
        let mut reviewed = Self {
            kind: self.kind,
            destination: self.destination.clone(),
            id: self.id,
            entries: Vec::with_capacity(self.entries.len()),
            merge: self.merge,
        };
        let cancel = AtomicBool::new(false);
        for entry in &self.entries {
            let path = &entry.path.0;
            let target = self.target(entry)?;
            if started && self.kind == Kind::PasteCopy && self.id == entry.parent {
                // Same-folder paste chooses a fresh sibling at publication.
                // Its generated name cannot be inferred safely on restart.
                return Err(io::Error::other(message::CHECK_COPIES.get()));
            }
            let current = target_stamp(&target)?;
            match Stamp::for_queue(path, self.kind == Kind::Move, &cancel) {
                Ok(source) if source == entry.source => {}
                Err(error)
                    if started
                        && self.kind == Kind::Move
                        && error.kind() == io::ErrorKind::NotFound
                        && entry.source.matches_move(&target) =>
                {
                    continue;
                }
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                _ => return Err(changed(path)),
            }
            if current != entry.target {
                let Some(now) = current.as_ref().filter(|_| started) else {
                    return Err(changed(&target));
                };
                if entry.source.matches_copy(path, now, &target)? {
                    // Also covers a cross-volume move interrupted just after
                    // publication. Conservatively keep the source in place.
                    continue;
                }
                if self.kind == Kind::PasteCopy
                    || !entry.source.directory()
                    || !now.directory()
                    || entry
                        .target
                        .as_ref()
                        .is_some_and(|old| old.identity() != now.identity())
                {
                    return Err(changed(&target));
                }
                // A partially merged tree must never fall back to replacing
                // the entire directory, even if the user hides the options.
                reviewed.merge = true;
            }
            reviewed.entries.push(Entry {
                target: current,
                ..entry.clone()
            });
        }
        if reviewed.entries.is_empty() {
            return Err(io::Error::other(message::NOTHING_LEFT.get()));
        }
        let (request, id) = reviewed.request()?;
        Ok((request, id, reviewed))
    }

    pub(crate) fn check_options(&self, options: &Options) -> io::Result<()> {
        if self.merge && !options.skip_identical {
            return Err(io::Error::other(message::REQUIRE_MERGE.get()));
        }
        Ok(())
    }

    pub(crate) fn validate(
        &self,
        request: &OperationRequest,
        id: volume::Id,
        options: &Options,
    ) -> io::Result<()> {
        self.check_options(options)?;
        let (saved, expected) = self.request()?;
        if expected != id
            || request.archive.is_some()
            || request.kind != saved.kind
            || request.sources != saved.sources
            || request.source_ids != saved.source_ids
            || request.destination != saved.destination
        {
            return Err(stale());
        }
        Ok(())
    }

    pub(crate) fn recheck(&self, cancel: &AtomicBool) -> io::Result<()> {
        self.check_destination()?;
        for entry in &self.entries {
            if cancel.load(Ordering::Acquire) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let path = &entry.path.0;
            let target = self.target(entry)?;
            if Stamp::for_queue(path, self.kind == Kind::Move, cancel)? != entry.source {
                return Err(changed(path));
            }
            if target_stamp(&target)? != entry.target {
                return Err(changed(&target));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        operations::{OperationJob, OperationSnapshot},
        sftp::tests::Fixture,
    };
    use std::{
        ffi::OsStr,
        fs,
        os::unix::fs::symlink,
        sync::Arc,
        time::{Duration, Instant},
    };

    fn request(f: &Fixture, kind: OperationKind, names: &[&str]) -> OperationRequest {
        let sources = names
            .iter()
            .map(|name| f.0.join("local").join(name))
            .collect::<Vec<_>>();
        let source_ids = (kind != OperationKind::PasteCopy).then(|| {
            let ids = sources
                .iter()
                .map(|path| {
                    (
                        path.clone(),
                        target_stamp(path).unwrap().unwrap().identity(),
                    )
                })
                .collect::<HashMap<_, _>>();
            Arc::new(ids)
        });
        OperationRequest {
            sources,
            source_ids,
            kind,
            archive: None,
            destination: f.0.join("dest"),
        }
    }

    fn saved(f: &Fixture, kind: OperationKind, names: &[&str]) -> Local {
        let request = request(f, kind, names);
        let id = volume::identity(&request.destination).unwrap();
        let data = serde_json::to_vec(&Local::capture(&request, Some(id)).unwrap()).unwrap();
        serde_json::from_slice(&data).unwrap()
    }

    fn run(
        (request, id, guard): (OperationRequest, volume::Id, Local),
        options: Options,
    ) -> OperationSnapshot {
        let expected = volume::Expected::Restored(id, Arc::new(guard));
        let job = OperationJob::start_with_options(request, Some(expected), options).unwrap();
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            let state = job.snapshot();
            if state.finished {
                return state;
            }
            assert!(
                state.conflict.is_none() && Instant::now() < deadline,
                "{state:?}"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn native_paths_are_displayable_without_the_original_volume() {
        let f = Fixture::new();
        let path = f.0.join("local").join(OsStr::from_bytes(b"file-\xff"));
        let mut selection = request(&f, OperationKind::PasteCopy, &[]);
        // APFS requires a valid Unicode file name. On macOS simulate the raw
        // name from an offline volume only in its saved record.
        #[cfg(target_os = "macos")]
        let on_disk = f.0.join("local/файл");
        #[cfg(target_os = "linux")]
        let on_disk = path.clone();
        fs::write(&on_disk, b"contents").unwrap();
        selection.sources.push(on_disk);
        let mut local = Local::capture(&selection, None).unwrap();
        local.entries[0].path = Native(path.clone());
        let json = serde_json::to_vec(&local).unwrap();
        fs::rename(f.0.join("local"), f.0.join("offline")).unwrap();
        fs::rename(f.0.join("dest"), f.0.join("unmounted")).unwrap();
        let record: Local = serde_json::from_slice(&json).unwrap();
        let (display, _) = record.request().unwrap();
        assert_eq!(display.kind, OperationKind::PasteCopy);
        assert!(display.source_ids.unwrap().contains_key(&path));
        assert_eq!(display.sources, [path]);
        assert!(record.review(false).is_err());
    }

    #[test]
    fn capture_requires_listed_move_ids_and_the_expected_destination() {
        let f = Fixture::new();
        let path = f.0.join("local/data");
        fs::write(&path, b"contents").unwrap();
        let mut selected = request(&f, OperationKind::Move, &["data"]);
        assert!(Local::capture(&selected, Some((0, 0))).is_err());
        let ids = selected.source_ids.take();
        assert!(Local::capture(&selected, None).is_err());
        selected.source_ids = ids;
        fs::rename(&path, f.0.join("kept")).unwrap();
        fs::write(&path, b"contents").unwrap();
        assert!(Local::capture(&selected, None).is_err());
        selected.kind = OperationKind::Trash;
        assert!(Local::capture(&selected, None).is_err());
    }

    #[test]
    fn malformed_records_cannot_supply_traversal_or_overlapping_sources() {
        let f = Fixture::new();
        fs::write(f.0.join("local/file"), b"contents").unwrap();
        let original = saved(&f, OperationKind::Copy, &["file"]);
        let mut record = original.clone();
        record.entries.push(record.entries[0].clone());
        assert!(record.request().is_err());
        for path in [
            "/",
            "relative",
            "/tmp/../other",
            "/tmp/./other",
            "/tmp/other/",
            "/a\0b",
        ] {
            let mut record = original.clone();
            record.entries[0].path = Native(path.into());
            assert!(record.request().is_err(), "{path:?}");
        }
        let mut unsupported = serde_json::to_value(original).unwrap();
        unsupported["kind"] = serde_json::json!("trash");
        assert!(serde_json::from_value::<Local>(unsupported).is_err());
    }

    #[test]
    fn completed_copies_are_omitted_only_after_a_full_comparison() {
        let f = Fixture::new();
        fs::write(f.0.join("local/a"), b"first").unwrap();
        fs::write(f.0.join("local/b"), b"second").unwrap();
        let record = saved(&f, OperationKind::Copy, &["a", "b"]);
        let first = f.0.join("dest/a");
        fs::write(&first, b"other").unwrap();
        assert!(record.review(true).is_err());
        fs::write(&first, b"first").unwrap();
        assert!(record.review(false).is_err());
        let task = record.review(true).unwrap();
        assert_eq!(task.0.sources, [f.0.join("local/b")]);
        let before = target_stamp(&first).unwrap();
        let state = run(task, Options::default());
        assert!(state.errors.is_empty(), "{state:?}");
        assert_eq!(before, target_stamp(&first).unwrap());
        assert_eq!(fs::read(f.0.join("dest/b")).unwrap(), b"second");
        assert!(record.review(true).is_err());
        assert_eq!(fs::read_dir(f.0.join("dest")).unwrap().count(), 2);
    }

    #[test]
    fn a_completed_move_must_match_the_original_inode_before_skipping() {
        let f = Fixture::new();
        fs::write(f.0.join("local/a"), b"first").unwrap();
        fs::write(f.0.join("local/b"), b"second").unwrap();
        let record = saved(&f, OperationKind::Move, &["a", "b"]);
        fs::rename(f.0.join("local/a"), f.0.join("held")).unwrap();
        fs::write(f.0.join("dest/a"), b"first").unwrap();
        assert!(record.review(true).is_err());
        fs::rename(f.0.join("held"), f.0.join("dest/a")).unwrap();
        assert!(record.review(false).is_err());
        let task = record.review(true).unwrap();
        assert_eq!(task.0.sources, [f.0.join("local/b")]);
        let state = run(task, Options::default());
        assert!(state.errors.is_empty(), "{state:?}");
        assert!(!f.0.join("local/b").exists());
        assert_eq!(fs::read(f.0.join("dest/b")).unwrap(), b"second");
        assert_eq!(fs::read(f.0.join("dest/a")).unwrap(), b"first");
    }

    #[test]
    fn interrupted_move_never_recycles_the_source_of_an_installed_copy() {
        let f = Fixture::new();
        let original = f.0.join("local/a");
        fs::write(&original, b"copy before recycling").unwrap();
        fs::write(f.0.join("local/b"), b"still waiting").unwrap();
        let record = saved(&f, OperationKind::Move, &["a", "b"]);
        // Cross-volume publication creates a new inode before recycling the
        // source. Reproduce the intermediate state on one volume.
        let target = f.0.join("dest/a");
        fs::copy(&original, &target).unwrap();
        let task = record.review(true).unwrap();
        assert_eq!(task.0.sources, [f.0.join("local/b")]);
        let state = run(task, Options::default());
        assert!(state.errors.is_empty(), "{state:?}");
        assert_eq!(fs::read(original).unwrap(), b"copy before recycling");
        assert_eq!(fs::read(target).unwrap(), b"copy before recycling");
        assert_eq!(fs::read(f.0.join("dest/b")).unwrap(), b"still waiting");
    }

    #[test]
    fn worker_rechecks_deep_source_changes_after_move_confirmation() {
        let f = Fixture::new();
        fs::create_dir_all(f.0.join("local/folder/deep")).unwrap();
        let path = f.0.join("local/folder/deep/item");
        fs::write(&path, b"before").unwrap();
        let record = saved(&f, OperationKind::Move, &["folder"]);
        let task = record.review(false).unwrap();
        fs::write(&path, b"after").unwrap();
        assert!(record.review(false).is_err());
        let state = run(task, Options::default());
        assert!(!state.errors.is_empty());
        assert_eq!(fs::read(&path).unwrap(), b"after");
        assert!(!f.0.join("dest/folder").exists());
    }

    #[test]
    fn redirected_parent_and_edited_requests_are_rejected_after_review() {
        let f = Fixture::new();
        fs::write(f.0.join("local/a"), b"source").unwrap();
        let record = saved(&f, OperationKind::Copy, &["a"]);
        let mut edited = record.review(false).unwrap();
        edited.0.destination = f.0.join("remote");
        assert!(!run(edited, Options::default()).errors.is_empty());
        let task = record.review(false).unwrap();
        fs::rename(f.0.join("dest"), f.0.join("held")).unwrap();
        symlink(f.0.join("remote"), f.0.join("dest")).unwrap();
        assert!(record.review(false).is_err());
        assert!(!run(task, Options::default()).errors.is_empty());
        assert!(!f.0.join("remote/a").exists());
    }

    #[test]
    fn an_existing_target_is_not_a_permission_to_overwrite() {
        let f = Fixture::new();
        fs::write(f.0.join("local/a"), b"source").unwrap();
        let record = saved(&f, OperationKind::Move, &["a"]);
        let task = record.review(false).unwrap();
        fs::write(f.0.join("dest/a"), b"other").unwrap();
        assert!(!run(task, Options::default()).errors.is_empty());
        assert_eq!(fs::read(f.0.join("local/a")).unwrap(), b"source");
        assert_eq!(fs::read(f.0.join("dest/a")).unwrap(), b"other");
    }

    #[test]
    fn a_partially_published_tree_continues_as_a_merge_and_keeps_added_files() {
        let f = Fixture::new();
        fs::create_dir(f.0.join("local/tree")).unwrap();
        fs::write(f.0.join("local/tree/a"), b"already copied").unwrap();
        fs::write(f.0.join("local/tree/b"), b"missing").unwrap();
        let record = saved(&f, OperationKind::Copy, &["tree"]);
        fs::create_dir(f.0.join("dest/tree")).unwrap();
        fs::write(f.0.join("dest/tree/a"), b"already copied").unwrap();
        fs::write(f.0.join("dest/tree/c"), b"user addition").unwrap();
        let before = target_stamp(&f.0.join("dest/tree/a")).unwrap();
        assert!(
            !run(record.review(true).unwrap(), Options::default())
                .errors
                .is_empty()
        );
        let options = Options::new("", "", true, true).unwrap();
        let state = run(record.review(true).unwrap(), options);
        assert!(state.errors.is_empty(), "{state:?}");
        assert_eq!(state.skipped_items, 1);
        assert_eq!(target_stamp(&f.0.join("dest/tree/a")).unwrap(), before);
        assert_eq!(fs::read(f.0.join("dest/tree/b")).unwrap(), b"missing");
        assert_eq!(fs::read(f.0.join("dest/tree/c")).unwrap(), b"user addition");
    }

    #[test]
    fn same_folder_paste_never_creates_a_second_duplicate_after_crash() {
        let f = Fixture::new();
        fs::write(f.0.join("local/a"), b"source").unwrap();
        let mut selection = request(&f, OperationKind::PasteCopy, &["a"]);
        selection.destination = f.0.join("local");
        let saved = Local::capture(&selection, None).unwrap();
        assert!(saved.review(false).is_ok());
        assert!(saved.review(true).is_err());
        assert_eq!(fs::read_dir(f.0.join("local")).unwrap().count(), 1);
    }
}
