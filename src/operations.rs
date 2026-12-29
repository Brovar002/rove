mod advanced;
mod background;
#[cfg(test)]
mod crash_tests;
pub(crate) mod journal;
pub(crate) mod recovery;
mod resume;
pub(crate) mod volume;
use crate::archive::Format;
use crate::platform::{
    copy,
    fs::{mode_bits, rename_exclusive},
    trash,
};
use crate::tr::archive_actions;
use crate::transfer_options::Options;
use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::fs::{self, DirBuilder, Metadata};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OperationKind {
    Copy,
    PackArchive(Format),
    /// A paste may create a sibling copy when the destination is the source folder.
    PasteCopy,
    Move,
    Trash,
    CreateDirectory,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OperationPhase {
    Preparing,
    Running,
    WaitingForConflict,
    Finished,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConflictChoice {
    Replace,
    KeepBoth,
    Skip,
    Cancel,
}

/// Cached lstat identities at selection time, before any dialogs or queue delay.
/// Keyed by native path so clipboard reordering cannot swap two authorizations.
pub(crate) type SourceIds = Arc<HashMap<PathBuf, (u64, u64)>>;

#[derive(Clone, Debug)]
pub struct OperationRequest {
    pub source_ids: Option<SourceIds>,
    pub kind: OperationKind,
    /// Only extraction accepts relative sources and resolves them against an index.
    pub archive: Option<crate::archive::Archive>,
    pub sources: Vec<PathBuf>,
    /// A containing directory for copy/move, the complete new path for mkdir.
    pub destination: PathBuf,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Conflict {
    pub id: u64,
    pub source: PathBuf,
    pub target: PathBuf,
    pub source_is_dir: bool,
    pub target_is_dir: bool,
    pub source_bytes: Option<u64>,
    pub target_bytes: Option<u64>,
    pub source_modified: Option<i64>,
    pub target_modified: i64,
    pub same_item: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Pause {
    #[default]
    Running,
    Requested,
    Paused,
    Publishing,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OperationSnapshot {
    pub pause: Pause,
    pub detail: Option<String>,
    pub phase: OperationPhase,
    status: crate::i18n::Message,
    pub can_undo: bool,
    pub current_path: Option<PathBuf>,
    pub completed_bytes: u64,
    pub total_bytes: u64,
    /// Counts top-level items or individual merge entries, including skips.
    pub completed_items: usize,
    pub published_items: usize,
    pub skipped_items: usize,
    /// Only committed moves consume cut intent. Skips and errors are processed too.
    pub moved_items: usize,
    pub total_items: usize,
    pub conflict: Option<Conflict>,
    pub errors: Vec<String>,
    pub finished: bool,
    pub cancelled: bool,
}

impl OperationSnapshot {
    pub(crate) fn status(&self) -> &'static str {
        self.status.get()
    }

    pub(crate) fn start_error() -> Self {
        Self {
            status: crate::tr::operations::FINISHED_WITH_ERRORS,
            can_undo: false,
            ..Self::undo_error(0)
        }
    }

    pub(crate) fn undo_error(count: usize) -> Self {
        Self {
            pause: Pause::Running,
            detail: None,
            phase: OperationPhase::Finished,
            status: crate::tr::operations::UNDO_STOPPED,
            can_undo: true,
            current_path: None,
            completed_bytes: 0,
            total_bytes: 0,
            completed_items: count,
            published_items: 0,
            skipped_items: 0,
            moved_items: 0,
            total_items: count,
            conflict: None,
            errors: Vec::new(),
            finished: true,
            cancelled: false,
        }
    }
}

struct State {
    journal: journal::Batch,
    snapshot: OperationSnapshot,
    // Display archive members using their virtual location, never the temporary copy.
    archive_paths: Option<(PathBuf, PathBuf)>,
    choice: Option<ConflictChoice>,
    error_count: usize,
    next_conflict: u64,
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    pause: AtomicBool,
    did_pause: AtomicBool,
    cancelled: AtomicBool,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn checkpoint(&self) {
        if !self.pause.load(Ordering::Acquire) {
            return;
        }
        let mut state = self.lock();
        while self.pause.load(Ordering::Acquire) && !self.cancelled.load(Ordering::Acquire) {
            self.did_pause.store(true, Ordering::Release);
            state.snapshot.pause = Pause::Paused;
            state = self.wake.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }

    // Never block between displacing an existing target and publishing its
    // replacement. Pause only at explicit boundaries before validation.
    fn check_cancelled(&self) -> io::Result<()> {
        if self.cancelled.load(Ordering::Acquire) {
            Err(io::Error::new(
                io::ErrorKind::Interrupted,
                crate::tr::common::OPERATION_CANCELLED.get(),
            ))
        } else {
            Ok(())
        }
    }

    fn ask(&self, mut conflict: Conflict) -> io::Result<ConflictChoice> {
        self.check_cancelled()?;
        let mut state = self.lock();
        state.next_conflict += 1;
        conflict.id = state.next_conflict;
        state.snapshot.phase = OperationPhase::WaitingForConflict;
        state.snapshot.status = crate::tr::operations::FILE_ALREADY_EXISTS;
        state.snapshot.conflict = Some(conflict);
        state.choice = None;
        while state.choice.is_none() && !self.cancelled.load(Ordering::Acquire) {
            state = self
                .wake
                .wait(state)
                .unwrap_or_else(|error| error.into_inner());
        }
        let choice = state.choice.take().unwrap_or(ConflictChoice::Cancel);
        state.snapshot.conflict = None;
        state.snapshot.phase = OperationPhase::Running;
        state.snapshot.status = crate::tr::operations::IN_PROGRESS;
        drop(state);
        if choice == ConflictChoice::Cancel {
            self.cancelled.store(true, Ordering::Release);
        }
        self.check_cancelled()?;
        Ok(choice)
    }

    fn error(&self, message: impl Into<String>) {
        let mut state = self.lock();
        state.error_count += 1;
        if state.error_count <= 100 {
            state.snapshot.errors.push(message.into());
        } else {
            let summary = crate::tr::operations::additional_errors(&(state.error_count - 100));
            if state.snapshot.errors.len() == 100 {
                state.snapshot.errors.push(summary);
            } else {
                state.snapshot.errors[100] = summary;
            }
        }
    }
}

// The first path is the verified object to move. The second is the logical
// original path used by desktop Trash managers for restoration.
type TrashHandler = Arc<dyn Fn(&Path, &Path) -> io::Result<Option<PathBuf>> + Send + Sync>;

/// One archive produces a single undo action, independent of its input count.
pub(crate) fn check_action_count(kind: OperationKind, count: usize) -> io::Result<()> {
    if !matches!(
        kind,
        OperationKind::PackArchive(_) | OperationKind::CreateDirectory
    ) && count > journal::MAX_ACTIONS
    {
        return Err(invalid(crate::tr::file_fixes::TOO_MANY.get()));
    }
    Ok(())
}

pub struct OperationJob {
    shared: Arc<Shared>,
}

impl OperationJob {
    pub fn start(
        request: OperationRequest,
        expected: Option<volume::Expected>,
    ) -> io::Result<Self> {
        Self::start_with_options(request, expected, Options::default())
    }

    pub(crate) fn start_with_options(
        request: OperationRequest,
        expected: Option<volume::Expected>,
        options: Options,
    ) -> io::Result<Self> {
        Self::start_guarded(request, expected, options, Arc::new(trash::recycle))
    }
    /// Duplicate cleanup must compare the retained file again immediately
    /// before recycling a marked copy. Keep the normal Trash and undo journal.
    pub(crate) fn start_checked_trash(
        request: OperationRequest,
        check: impl Fn(&Path) -> io::Result<()> + Send + Sync + 'static,
        before_move: impl Fn(&Path) -> io::Result<()> + Send + Sync + 'static,
    ) -> io::Result<Self> {
        if request.kind != OperationKind::Trash {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        Self::start_guarded(
            request,
            None,
            Options::default(),
            Arc::new(move |path, _| {
                check(path)?;
                trash::recycle_guarded(path, path, || before_move(path))
            }),
        )
    }

    pub(crate) fn take_undo(&self) -> journal::Batch {
        std::mem::take(&mut self.shared.lock().journal)
    }

    #[cfg(test)]
    fn start_with_trash(request: OperationRequest, trash: TrashHandler) -> io::Result<Self> {
        Self::start_guarded(request, None, Options::default(), trash)
    }

    fn start_guarded(
        request: OperationRequest,
        expected: Option<volume::Expected>,
        options: Options,
        trash: TrashHandler,
    ) -> io::Result<Self> {
        if request.kind != OperationKind::CreateDirectory && request.sources.is_empty() {
            return Err(invalid(crate::tr::operations::NO_FILES_SELECTED.get()));
        }
        check_action_count(request.kind, request.sources.len())?;
        let total_items = if request.kind == OperationKind::CreateDirectory {
            1
        } else {
            request.sources.len()
        };
        Self::spawn(total_items, move |worker| {
            execute(request, expected, worker, &trash, &options)
        })
    }

    fn spawn(
        total_items: usize,
        work: impl FnOnce(&Shared) -> io::Result<()> + Send + 'static,
    ) -> io::Result<Self> {
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                journal: journal::Batch::default(),
                archive_paths: None,
                snapshot: OperationSnapshot {
                    pause: Pause::Running,
                    detail: None,
                    phase: OperationPhase::Preparing,
                    status: crate::tr::common::PREPARING,
                    can_undo: false,
                    current_path: None,
                    completed_bytes: 0,
                    total_bytes: 0,
                    completed_items: 0,
                    published_items: 0,
                    skipped_items: 0,
                    moved_items: 0,
                    total_items,
                    conflict: None,
                    errors: Vec::new(),
                    finished: false,
                    cancelled: false,
                },
                choice: None,
                error_count: 0,
                next_conflict: 0,
            }),
            wake: Condvar::new(),
            pause: AtomicBool::new(false),
            did_pause: AtomicBool::new(false),
            cancelled: AtomicBool::new(false),
        });
        let worker = shared.clone();
        std::thread::Builder::new()
            .name("rove-file-operation".into())
            .spawn(move || {
                let result =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(&worker)));
                match result {
                    Ok(Err(error))
                        if error.kind() != io::ErrorKind::Interrupted
                            || !worker.cancelled.load(Ordering::Acquire) =>
                    {
                        worker.error(volume::describe(&error))
                    }
                    Err(_) => worker.error(crate::tr::operations::INTERNAL_ERROR.get()),
                    _ => {}
                }
                let mut state = worker.lock();
                state.snapshot.cancelled = worker.cancelled.load(Ordering::Acquire);
                state.snapshot.finished = true;
                state.snapshot.pause = Pause::Running;
                state.snapshot.conflict = None;
                state.snapshot.phase = OperationPhase::Finished;
                state.journal.finish();
                if state.journal.unavailable() {
                    state
                        .snapshot
                        .errors
                        .push(crate::tr::file_fixes::UNDO_MISSING.get().to_owned());
                }
                state.snapshot.can_undo = state.journal.len() > 0;
                state.snapshot.status = if !state.snapshot.errors.is_empty() {
                    crate::tr::operations::FINISHED_WITH_ERRORS
                } else if state.snapshot.cancelled {
                    crate::tr::common::CANCELLED
                } else if state.snapshot.skipped_items > 0 {
                    crate::tr::operations::SKIPPED
                } else {
                    crate::tr::common::DONE
                };
            })?;
        Ok(Self { shared })
    }

    pub fn snapshot(&self) -> OperationSnapshot {
        let state = self.shared.lock();
        let mut snapshot = state.snapshot.clone();
        if let Some((temporary, archive)) = &state.archive_paths {
            let map = |path: &mut PathBuf| {
                if let Ok(relative) = path.strip_prefix(temporary) {
                    *path = archive.join(relative);
                }
            };
            if let Some(path) = snapshot.current_path.as_mut() {
                map(path);
            }
            if let Some(conflict) = &mut snapshot.conflict {
                map(&mut conflict.source);
                // The temporary extracted file's timestamp need not be the member's.
                conflict.source_modified = None;
            }
        }
        snapshot
    }

    #[cfg(test)]
    pub fn resolve(&self, choice: ConflictChoice) {
        let id = self
            .shared
            .lock()
            .snapshot
            .conflict
            .as_ref()
            .map(|conflict| conflict.id);
        if let Some(id) = id {
            self.resolve_conflict(id, choice);
        }
    }

    pub fn resolve_conflict(&self, id: u64, choice: ConflictChoice) {
        let mut state = self.shared.lock();
        if state
            .snapshot
            .conflict
            .as_ref()
            .is_some_and(|conflict| conflict.id == id)
            && state.choice.is_none()
        {
            state.choice = Some(choice);
            self.shared.wake.notify_all();
        }
    }

    pub(crate) fn toggle_pause(&self) {
        let mut state = self.shared.lock();
        if state.snapshot.finished
            || state.snapshot.conflict.is_some()
            || state.snapshot.pause == Pause::Publishing
            || self.shared.cancelled.load(Ordering::Acquire)
        {
            return;
        }
        let pause = !self.shared.pause.load(Ordering::Acquire);
        self.shared.pause.store(pause, Ordering::Release);
        state.snapshot.pause = if pause {
            Pause::Requested
        } else {
            Pause::Running
        };
        self.shared.wake.notify_all();
    }

    pub fn cancel(&self) {
        // Share the predicate mutex with Condvar::wait to avoid a lost cancellation wakeup.
        let mut state = self.shared.lock();
        self.shared.cancelled.store(true, Ordering::Release);
        if state.snapshot.finished {
            return;
        }
        state.snapshot.cancelled = true;
        self.shared.pause.store(false, Ordering::Release);
        state.snapshot.pause = Pause::Running;
        self.shared.wake.notify_all();
    }
}

impl Drop for OperationJob {
    fn drop(&mut self) {
        self.cancel();
    }
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
struct Fingerprint {
    device: u64,
    inode: u64,
    size: u64,
    mode: u32,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl Fingerprint {
    fn from_metadata(metadata: &Metadata) -> Self {
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            size: metadata.len(),
            mode: metadata.mode(),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        }
    }

    fn same_object(&self, other: &Self) -> bool {
        self.device == other.device && self.inode == other.inode
    }

    fn same_after_rename(&self, other: &Self) -> bool {
        self.same_object(other)
            && self.size == other.size
            && self.mode == other.mode
            && self.modified == other.modified
    }

    fn is_directory(&self) -> bool {
        self.mode & mode_bits(libc::S_IFMT) == mode_bits(libc::S_IFDIR)
    }

    fn is_file(&self) -> bool {
        self.mode & mode_bits(libc::S_IFMT) == mode_bits(libc::S_IFREG)
    }
}

type Manifest = BTreeMap<PathBuf, Fingerprint>;

fn manifest_path(root: &Path, relative: &Path) -> PathBuf {
    if relative.as_os_str().is_empty() {
        root.to_path_buf()
    } else {
        root.join(relative)
    }
}

struct Source {
    path: PathBuf,
    manifest: Manifest,
    bytes: u64,
    full_manifest: bool,
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

/// Resolves ancestors but keeps the final symlink itself as the operation's subject.
fn normalize_entry(path: &Path) -> io::Result<PathBuf> {
    if path.as_os_str().is_empty() || path.as_os_str().as_bytes().contains(&0) {
        return Err(invalid(crate::tr::operations::INVALID_ITEM_NAME.get()));
    }
    let absolute = std::path::absolute(path)?;
    let name = absolute
        .file_name()
        .ok_or_else(|| invalid(crate::tr::operations::RESERVED_NAME.get()))?;
    let parent = absolute
        .parent()
        .ok_or_else(|| invalid(crate::tr::operations::PARENT_MISSING.get()))?;
    Ok(fs::canonicalize(parent)?.join(name))
}

fn fingerprint(path: &Path) -> io::Result<Fingerprint> {
    fs::symlink_metadata(path).map(|metadata| Fingerprint::from_metadata(&metadata))
}

fn optional_fingerprint(path: &Path) -> io::Result<Option<Fingerprint>> {
    match fingerprint(path) {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn scan(path: &Path, shared: &Shared) -> io::Result<Manifest> {
    // The transfer stamp counts descendants; the manifest also includes
    // the selected root. Fail during preflight, before publishing any item.
    scan_limited(
        path,
        shared,
        journal::MAX_SNAPSHOT + 1,
        crate::tr::file_fixes::TOO_MANY.get(),
    )
}

fn scan_limited(path: &Path, shared: &Shared, limit: usize, message: &str) -> io::Result<Manifest> {
    let mut result = BTreeMap::new();
    let mut pending = vec![PathBuf::new()];
    while let Some(relative) = pending.pop() {
        shared.check_cancelled()?;
        if result.len() >= limit {
            return Err(invalid(message));
        }
        let current = manifest_path(path, &relative);
        let metadata = fs::symlink_metadata(&current)?;
        let file_type = metadata.file_type();
        if !(file_type.is_file() || file_type.is_dir() || file_type.is_symlink()) {
            return Err(invalid(crate::tr::operations::unsupported_file_type(
                &current.display(),
            )));
        }
        result.insert(relative.clone(), Fingerprint::from_metadata(&metadata));
        if file_type.is_dir() {
            for entry in fs::read_dir(&current)? {
                shared.check_cancelled()?;
                if result.len() + pending.len() >= limit {
                    return Err(invalid(message));
                }
                let entry = entry?;
                pending.push(relative.join(entry.file_name()));
            }
        }
    }
    Ok(result)
}

#[cfg(test)]
fn prepare_sources(
    paths: Vec<PathBuf>,
    source_ids: Option<&SourceIds>,
    destination: Option<&Path>,
    shared: &Shared,
    kind: OperationKind,
) -> io::Result<Vec<Source>> {
    prepare_with_options(paths, source_ids, destination, shared, kind, None)
}

fn prepare_with_options(
    paths: Vec<PathBuf>,
    source_ids: Option<&SourceIds>,
    destination: Option<&Path>,
    shared: &Shared,
    kind: OperationKind,
    options: Option<&Options>,
) -> io::Result<Vec<Source>> {
    check_action_count(kind, paths.len())?;
    let mut normalized = Vec::with_capacity(paths.len());
    let destination_device = destination
        .map(fs::metadata)
        .transpose()?
        .map(|metadata| metadata.dev());
    for path in paths {
        shared.checkpoint();
        shared.check_cancelled()?;
        let expected =
            if source_ids.is_some() || matches!(kind, OperationKind::Move | OperationKind::Trash) {
                Some(
                    source_ids
                        .and_then(|ids| ids.get(&path))
                        .ok_or_else(|| invalid(crate::tr::operations::STALE_SELECTION.get()))?,
                )
            } else {
                None
            };
        normalized.push((normalize_entry(&path)?, expected));
    }
    // Path ordering compares whole components, so an ancestor immediately
    // precedes its first descendant. Keep the actual job in selection order.
    if normalized.len() > 1 {
        let mut ordered: Vec<_> = normalized.iter().map(|(p, _)| p.as_path()).collect();
        ordered.sort_unstable();
        if ordered.windows(2).any(|pair| pair[1].starts_with(pair[0])) {
            return Err(invalid(crate::tr::operations::OVERLAPPING_SOURCES.get()));
        }
    }
    let mut sources = Vec::with_capacity(normalized.len());
    for (path, expected) in normalized {
        shared.checkpoint();
        shared.check_cancelled()?;
        shared.lock().snapshot.current_path = Some(path.clone());
        let root = fingerprint(&path)?;
        if expected.is_some_and(|id| *id != (root.device, root.inode)) {
            return Err(io::Error::other(crate::tr::operations::item_changed(
                &path.display(),
            )));
        }
        // An unfiltered same-device move to an unused name is already atomic.
        // Do not turn it into a per-file merge just because Resume is on.
        let rename_tree = kind == OperationKind::Move
            && root.is_directory()
            && options.is_some_and(|o| !o.filtered())
            && destination_device == Some(root.device)
            && destination.is_some_and(|dir| {
                matches!(
                    optional_fingerprint(&dir.join(path.file_name().unwrap())),
                    Ok(None)
                )
            });
        let full_manifest = (options.is_some() && !rename_tree)
            || matches!(kind, OperationKind::Copy | OperationKind::PasteCopy)
            || (kind == OperationKind::Move
                && destination_device.is_some_and(|device| device != root.device));
        let manifest = if full_manifest {
            let scanned = if let Some(options) = options {
                let tree = advanced::scan(&path, &root, shared, options)?;
                if tree.is_empty() {
                    continue;
                }
                tree
            } else {
                scan(&path, shared)?
            };
            // Cross-volume moves scan a second time. Never adopt a replacement
            // that appeared between the first identity check and that scan.
            if !root.same_object(&scanned[Path::new("")]) {
                return Err(io::Error::other(crate::tr::operations::item_changed(
                    &path.display(),
                )));
            }
            scanned
        } else {
            BTreeMap::from([(PathBuf::new(), root)])
        };
        let root = &manifest[Path::new("")];
        if let Some(destination) = destination {
            let target = destination.join(path.file_name().unwrap());
            let existing_target = optional_fingerprint(&target)?;
            let duplicate = kind == OperationKind::PasteCopy && target == path;
            let replaces_ancestor = existing_target
                .as_ref()
                .is_some_and(Fingerprint::is_directory)
                && path.starts_with(fs::canonicalize(&target)?);
            if (root.is_directory() && destination.starts_with(&path))
                || (!duplicate
                    && (target == path
                        || existing_target.is_some_and(|target| root.same_object(&target))
                        || replaces_ancestor))
            {
                return Err(invalid(crate::tr::operations::recursive_destination(
                    &path.display(),
                )));
            }
        }
        let bytes = manifest
            .values()
            .filter(|entry| entry.is_file())
            .fold(0_u64, |total, entry| total.saturating_add(entry.size));
        let mut state = shared.lock();
        state.snapshot.total_bytes = state.snapshot.total_bytes.saturating_add(bytes);
        drop(state);
        sources.push(Source {
            path,
            manifest,
            bytes,
            full_manifest,
        });
    }
    Ok(sources)
}

fn execute(
    mut request: OperationRequest,
    expected: Option<volume::Expected>,
    shared: &Shared,
    trash: &TrashHandler,
    options: &Options,
) -> io::Result<()> {
    shared.check_cancelled()?;
    let restored = if let Some(volume::Expected::Restored(id, guard)) = &expected {
        guard.validate(&request, *id, options)?;
        Some(guard.clone())
    } else {
        None
    };
    let folder = volume::folder(request.kind, &request.destination)
        .map(|path| volume::Destination::open(path, expected, shared))
        .transpose()?;
    // Keep the private extraction alive through conflict resolution and publication.
    let _extraction = if let Some(archive) = request.archive.take() {
        if request.kind != OperationKind::Copy {
            return Err(invalid(crate::tr::operations::ARCHIVE_IS_READ_ONLY.get()));
        }
        let destination = &folder.as_ref().unwrap().path;
        let source_archive = fs::canonicalize(archive.outer_path())?;
        for path in &request.sources {
            let target = destination.join(
                path.file_name()
                    .ok_or_else(|| invalid(crate::tr::operations::NO_ARCHIVE_SELECTION.get()))?,
            );
            if source_archive.starts_with(&target)
                || fs::canonicalize(&target).is_ok_and(|target| source_archive.starts_with(target))
            {
                return Err(invalid(crate::tr::operations::ARCHIVE_OVERWRITE_RISK.get()));
            }
        }
        {
            let mut state = shared.lock();
            state.snapshot.status = crate::tr::operations::EXTRACTING;
            state.snapshot.current_path = Some(archive.address().to_owned());
        }
        let extracted = archive.materialize_with_progress(
            &request.sources,
            &shared.cancelled,
            |done, total| {
                shared.checkpoint();
                let mut state = shared.lock();
                state.snapshot.completed_bytes = done;
                state.snapshot.total_bytes = total;
            },
        )?;
        let mut display_root = archive.address().as_os_str().to_os_string();
        display_root.push("!");
        let display_root =
            PathBuf::from(display_root).join(request.sources[0].parent().unwrap_or(Path::new("")));
        request.sources = extracted.paths.clone();
        let mut state = shared.lock();
        state.archive_paths = Some((
            extracted.paths[0].parent().unwrap().to_owned(),
            display_root,
        ));
        state.snapshot.completed_bytes = 0;
        state.snapshot.total_bytes = 0;
        state.snapshot.status = crate::tr::operations::COPYING;
        Some(extracted)
    } else {
        None
    };
    if request.sources.iter().any(|path| !path.is_absolute()) {
        return Err(invalid(crate::tr::operations::INVALID_SOURCE_PATH.get()));
    }
    if let OperationKind::PackArchive(format) = request.kind {
        return pack_archive(
            &request,
            format,
            folder
                .as_ref()
                .ok_or_else(|| invalid(crate::tr::operations::FOLDER_NOT_FOUND.get()))?,
            shared,
        );
    }
    if request.kind == OperationKind::CreateDirectory {
        let destination = normalize_entry(&request.destination)?;
        let mut state = shared.lock();
        state.snapshot.current_path = Some(destination.clone());
        state.snapshot.phase = OperationPhase::Running;
        state.snapshot.status = crate::tr::operations::CREATING_FOLDER;
        drop(state);
        shared.check_cancelled()?;
        let folder = folder
            .as_ref()
            .ok_or_else(|| invalid(crate::tr::operations::FOLDER_NOT_FOUND.get()))?;
        if destination.parent() != Some(&folder.path) {
            return Err(io::Error::other(
                crate::tr::operations::DESTINATION_REPLACED.get(),
            ));
        }
        folder.check()?;
        fs::create_dir(&destination)?;
        // Creation has already committed. A failed stamp must be visible
        // as an unavailable action rather than silently skipping history.
        let stamp = journal::Stamp::before_publish(&destination, false, &shared.cancelled).ok();
        shared.remember_publication(&destination, stamp, None, None, None);
        shared.lock().snapshot.completed_items = 1;
        return Ok(());
    }
    let destination = folder.as_ref().map(|dir| dir.path.as_path());
    let advanced = matches!(request.kind, OperationKind::Copy | OperationKind::Move)
        && (options.filtered() || options.skip_identical || options.resume);
    let sources = prepare_with_options(
        request.sources,
        request.source_ids.as_ref(),
        destination,
        shared,
        request.kind,
        advanced.then_some(options),
    )?;
    // The confirmation may have waited in the queue. Check all captured
    // sources and targets again before this worker writes its first byte.
    if let Some(guard) = restored {
        guard.recheck(&shared.cancelled)?;
    }
    {
        let mut state = shared.lock();
        state.snapshot.phase = OperationPhase::Running;
        state.snapshot.status = crate::tr::operations::IN_PROGRESS;
    }
    if advanced {
        return advanced::run(
            sources,
            folder.as_ref().unwrap(),
            request.kind,
            shared,
            trash,
            options,
        );
    }
    // A rename changes ctime on every hard link to the inode. Refresh only
    // from a just-committed name, keeping all other fingerprint checks.
    let mut moved_links = HashMap::<(u64, u64), Fingerprint>::new();
    for mut source in sources {
        shared.checkpoint();
        shared.check_cancelled()?;
        shared.lock().snapshot.current_path = Some(source.path.clone());
        let (byte_start, skipped_before) = {
            let state = shared.lock();
            (state.snapshot.completed_bytes, state.snapshot.skipped_items)
        };
        let root = source.manifest.get_mut(Path::new("")).unwrap();
        let id = (root.device, root.inode);
        if let Some(after) = moved_links.get(&id)
            && root.same_after_rename(after)
        {
            root.changed = after.changed;
        }
        let result = if request.kind == OperationKind::Trash {
            ensure_source_unchanged(&source, shared)
                .and_then(|_| trash(&source.path, &source.path))
                .inspect(|path| shared.remember_trash(&source, path.clone()))
        } else {
            transfer(
                &source,
                folder.as_ref().unwrap(),
                request.kind,
                shared,
                trash,
                None,
            )
        };
        if let Ok(Some(path)) = &result
            && let Ok(now) = fingerprint(path)
            && now.is_file()
            && source.manifest[Path::new("")].same_after_rename(&now)
        {
            moved_links.insert(id, now);
        }
        let success = result.is_ok();
        if let Err(error) = result {
            if error.kind() == io::ErrorKind::Interrupted {
                return Err(error);
            }
            if volume::storage_error(&error).is_some() {
                return Err(error);
            }
            if folder.as_ref().is_some_and(|dir| dir.check().is_err()) {
                return Err(io::Error::other(
                    crate::tr::operations::CHECK_DESTINATION.get(),
                ));
            }
            shared.error(format!("{} — {error}", source.path.display()));
        }
        let mut state = shared.lock();
        if success && state.snapshot.skipped_items == skipped_before {
            state.snapshot.published_items += 1;
        }
        state.snapshot.completed_items += 1;
        state.snapshot.completed_bytes = byte_start.saturating_add(source.bytes);
    }
    Ok(())
}

/// Write to an owned staging directory, validate against the same reader the
/// panels use, then publish with an exclusive rename. No shell is involved.
fn pack_archive(
    request: &OperationRequest,
    format: Format,
    folder: &volume::Destination,
    shared: &Shared,
) -> io::Result<()> {
    use std::io::Write;
    let destination = normalize_entry(&request.destination)?;
    if Format::from_path(&destination) != Some(format) {
        return Err(invalid(crate::tr::workflow::INVALID_ARCHIVE_NAME.get()));
    }
    let base = destination
        .parent()
        .ok_or_else(|| invalid(crate::tr::operations::FOLDER_NOT_FOUND.get()))?;
    if optional_fingerprint(&destination)?.is_some() {
        return Err(invalid(archive_actions::NAME_TAKEN.get()));
    }
    if base != folder.path {
        return Err(io::Error::other(
            crate::tr::operations::DESTINATION_REPLACED.get(),
        ));
    }
    folder.check()?;
    let mut stage = Stage::new(base)?;
    stage.track(&destination, recovery::Kind::Archive)?;
    let payload = stage.path.join(format.staged_name());
    let list = stage.path.join("paths");
    let names = fs::File::create_new(&list)?;
    stage.archive_list = Some(Fingerprint::from_metadata(&names.metadata()?));
    let mut names = std::io::BufWriter::new(names);
    let mut entries = 0;
    let mut bytes = 0u64;
    let mut snapshots = Vec::new();
    for path in &request.sources {
        shared.check_cancelled()?;
        let original = path;
        let path = normalize_entry(path)?;
        if let Some(ids) = &request.source_ids {
            let stamp = fingerprint(&path)?;
            if ids.get(original) != Some(&(stamp.device, stamp.inode)) {
                return Err(invalid(crate::tr::operations::STALE_SELECTION.get()));
            }
        }
        if path.parent() != Some(base) || path == destination {
            return Err(invalid(archive_actions::MIXED_PARENTS.get()));
        }
        let manifest = scan_limited(
            &path,
            shared,
            50_000 - entries,
            archive_actions::ITEM_LIMIT.get(),
        )?;
        for (relative, stamp) in &manifest {
            shared.check_cancelled()?;
            if !stamp.is_directory() && !stamp.is_file() {
                return Err(invalid(archive_actions::CONTAINS_LINKS.get()));
            }
            entries += 1;
            if stamp.is_file() {
                bytes = bytes.saturating_add(stamp.size);
            }
            if entries > 50_000 || bytes > 2 * 1024 * 1024 * 1024 || stamp.size > 512 * 1024 * 1024
            {
                return Err(invalid(archive_actions::LIMITS.get()));
            }
            let name = manifest_path(&path, relative);
            if stamp.is_directory()
                && name
                    .file_name()
                    .is_some_and(crate::archive::private_directory)
            {
                return Err(invalid(crate::tr::zip_actions::PRIVATE_FOLDER.get()));
            }
            let name = name
                .strip_prefix(base)
                .map_err(|_| invalid(archive_actions::INVALID_PATH.get()))?;
            // NUL separators also support whitespace and names beginning with '-'.
            names.write_all(b"./")?;
            names.write_all(name.as_os_str().as_bytes())?;
            names.write_all(&[0])?;
        }
        snapshots.push((path, manifest));
    }
    names.flush()?;
    drop(names);
    {
        let mut state = shared.lock();
        state.snapshot.phase = OperationPhase::Running;
        state.snapshot.status = archive_actions::CREATING;
        state.snapshot.current_path = Some(destination.clone());
    }
    shared.check_cancelled()?;
    folder.check_stage(&stage)?;
    // Give the packer a descriptor, so it cannot truncate a replacement
    // at the staging pathname. Track our own output even on cancellation.
    let output = fs::File::create_new(&payload)?;
    stage.pending = Some(payload.clone());
    stage.owned.insert(
        payload.clone(),
        Fingerprint::from_metadata(&output.metadata()?),
    );
    // With "-f -" bsdtar pads the output to a full tape block, placing
    // zeros beyond the ZIP end marker. Opening the regular descriptor by
    // name preserves exact lengths without reopening a mutable stage path.
    let mut child =
        crate::platform::archive::pack_command(format, base, Path::new("/dev/fd/1"), &list)
            .stdout(output.try_clone()?)
            .spawn()?;
    loop {
        if let Err(error) = shared.check_cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            stage.owned.insert(
                payload.clone(),
                Fingerprint::from_metadata(&output.metadata()?),
            );
            return Err(error);
        }
        if let Some(status) = child.try_wait()? {
            stage.owned.insert(
                payload.clone(),
                Fingerprint::from_metadata(&output.metadata()?),
            );
            if !status.success() {
                return Err(io::Error::other(archive_actions::CREATION_FAILED.get()));
            }
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(30));
    }
    stage.check_owned(&payload)?;
    shared.lock().snapshot.status = archive_actions::VERIFYING;
    let archive = crate::archive::Archive::open(&payload, &shared.cancelled)?;
    for (path, manifest) in snapshots {
        if scan_limited(
            &path,
            shared,
            manifest.len(),
            archive_actions::ITEM_LIMIT.get(),
        )? != manifest
        {
            return Err(io::Error::other(archive_actions::SOURCES_CHANGED.get()));
        }
        // A successful tar exit alone cannot establish that all selected
        // paths and sizes survived the container's filename conventions.
        for (relative, stamp) in &manifest {
            shared.check_cancelled()?;
            let entry = manifest_path(&path, relative);
            let name = entry
                .strip_prefix(base)
                .map_err(|_| invalid(archive_actions::INVALID_PATH.get()))?;
            if !archive.matches_member(name, stamp.is_file().then_some(stamp.size)) {
                return Err(invalid(archive_actions::INVALID_OUTPUT.get()));
            }
        }
        shared.lock().snapshot.completed_items += 1;
    }
    shared.check_cancelled()?;
    let stamp = journal::Stamp::before_publish(&payload, false, &shared.cancelled)?;
    folder.check_stage(&stage)?;
    stage.check_owned(&payload)?;
    rename_exclusive(&payload, &destination)?;
    stage.pending = None;
    shared.remember_publication(&destination, Some(stamp), None, None, None);
    Ok(())
}

fn ensure_source_unchanged(source: &Source, shared: &Shared) -> io::Result<()> {
    shared.check_cancelled()?;
    let current = if source.full_manifest {
        scan(&source.path, shared)?
    } else {
        BTreeMap::from([(PathBuf::new(), fingerprint(&source.path)?)])
    };
    if current != source.manifest {
        return Err(io::Error::other(
            crate::tr::operations::SOURCES_CHANGED.get(),
        ));
    }
    Ok(())
}

struct Target {
    path: PathBuf,
    replace: Option<Fingerprint>,
}

fn choose_target(
    folder: &volume::Destination,
    source: &Source,
    mut path: PathBuf,
    shared: &Shared,
) -> io::Result<Option<Target>> {
    loop {
        shared.check_cancelled()?;
        folder.check()?;
        let Some(existing) = optional_fingerprint(&path)? else {
            return Ok(Some(Target {
                path,
                replace: None,
            }));
        };
        let incoming = &source.manifest[Path::new("")];
        match shared.ask(Conflict {
            id: 0,
            source: source.path.clone(),
            target: path.clone(),
            source_is_dir: incoming.is_directory(),
            target_is_dir: existing.is_directory(),
            source_bytes: incoming.is_file().then_some(incoming.size),
            target_bytes: existing.is_file().then_some(existing.size),
            source_modified: Some(incoming.modified.0),
            target_modified: existing.modified.0,
            same_item: existing.same_object(incoming),
        })? {
            ConflictChoice::Replace => {
                if existing.same_object(&source.manifest[Path::new("")]) {
                    return Err(invalid(crate::tr::operations::SAME_FILE.get()));
                }
                if optional_fingerprint(&path)?.as_ref() == Some(&existing) {
                    return Ok(Some(Target {
                        path,
                        replace: Some(existing),
                    }));
                }
            }
            ConflictChoice::KeepBoth => path = available_name(&path)?,
            ConflictChoice::Skip => {
                shared.lock().snapshot.skipped_items += 1;
                return Ok(None);
            }
            ConflictChoice::Cancel => unreachable!("Cancellation is handled by Shared::ask"),
        }
    }
}

fn available_name(path: &Path) -> io::Result<PathBuf> {
    let parent = path
        .parent()
        .ok_or_else(|| invalid(crate::tr::operations::DESTINATION_MISSING.get()))?;
    let is_directory = fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir());
    let stem = if is_directory {
        path.file_name()
    } else {
        path.file_stem()
    }
    .ok_or_else(|| invalid(crate::tr::operations::INVALID_FILENAME.get()))?;
    for number in 2..u32::MAX {
        let mut name = OsString::from(stem);
        name.push(format!(" ({number})"));
        if !is_directory && let Some(extension) = path.extension() {
            name.push(".");
            name.push(extension);
        }
        let candidate = parent.join(name);
        if optional_fingerprint(&candidate)?.is_none() {
            return Ok(candidate);
        }
    }
    Err(io::Error::other(
        crate::tr::operations::NO_AVAILABLE_NAME.get(),
    ))
}

static NEXT_STAGE: AtomicU64 = AtomicU64::new(0);

struct Stage {
    pending: Option<PathBuf>,
    owned: Manifest,
    #[cfg(test)]
    fixture: bool,
    archive_list: Option<Fingerprint>,
    ticket: Option<recovery::Ticket>,
    path: PathBuf,
    identity: Fingerprint,
    preserve: bool,
}

impl Stage {
    fn new(parent: &Path) -> io::Result<Self> {
        loop {
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let serial = NEXT_STAGE.fetch_add(1, Ordering::Relaxed);
            let path = parent.join(format!(
                ".rove-operation-{}-{stamp}-{serial}",
                std::process::id()
            ));
            match DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => {
                    return Ok(Self {
                        pending: None,
                        owned: Manifest::new(),
                        #[cfg(test)]
                        fixture: false,
                        archive_list: None,
                        ticket: None,
                        identity: fingerprint(&path)?,
                        path,
                        preserve: false,
                    });
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
    }

    #[cfg(test)]
    fn fixture() -> Self {
        let mut stage = Stage::new(&std::env::temp_dir()).unwrap();
        stage.fixture = true;
        stage
    }

    fn intact(&self) -> bool {
        fingerprint(&self.path).is_ok_and(|current| current.same_object(&self.identity))
    }

    fn check_owned(&self, path: &Path) -> io::Result<()> {
        let now = fingerprint(path)?;
        if self.owned.get(path) != Some(&now) {
            return Err(io::Error::other(crate::tr::operations::item_changed(
                &path.display(),
            )));
        }
        Ok(())
    }

    fn payload(&self) -> PathBuf {
        self.path.join("incoming")
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        if !self.preserve && self.intact() {
            #[cfg(test)]
            if self.fixture {
                let _ = fs::remove_dir_all(&self.path);
                return;
            }
            // Only our unpublished payload may need recursive removal.
            // Anything added beside it by another process must survive.
            if let Ok(dir) =
                recovery::pinned_directory(&self.path, (self.identity.device, self.identity.inode))
            {
                if let Some(payload) = self.pending.take() {
                    remove_owned_tree(&dir, &payload, &self.owned);
                }
                remove_owned_tree(&dir, &self.path.join("previous"), &self.owned);
            }
            if let Some(list) = &self.archive_list {
                let paths = self.path.join("paths");
                if fingerprint(&paths).is_ok_and(|fp| fp.same_object(list)) {
                    let _ = fs::remove_file(paths);
                }
            }
            if self.intact() {
                let _ = fs::remove_dir(&self.path);
            }
        }
        if let Some(ticket) = &self.ticket {
            ticket.retire_if_finished(&self.path);
        }
    }
}

/// Refuse unknown or exchanged entries, including children. The surviving
/// staging directory keeps its recovery receipt for a user to review.
fn remove_owned_tree(parent: &fs::File, path: &Path, owned: &Manifest) {
    use crate::platform::fs as at;
    let Some(expected) = owned.get(path) else {
        return;
    };
    let Some(leaf) = path.file_name() else { return };
    let Ok(name) = at::c_path(Path::new(leaf)) else {
        return;
    };
    let intact = || {
        at::stat_at(parent, &name).is_ok_and(|st| {
            expected.device == at::device_number(st.st_dev) && expected.inode == st.st_ino
        })
    };
    let Ok(now) = fingerprint(path) else { return };
    // A directory's timestamps may reflect the addition of our own children.
    // For leaves, preserve edits to the same inode as well as replacements.
    if !intact() || !now.same_object(expected) || (!expected.is_directory() && now != *expected) {
        return;
    }
    copy::prepare_for_removal(path);
    if expected.is_directory() {
        let Ok(dir) = at::open_at(parent, &name, libc::O_RDONLY | libc::O_DIRECTORY, 0) else {
            return;
        };
        if !dir
            .metadata()
            .is_ok_and(|meta| expected.same_object(&Fingerprint::from_metadata(&meta)))
        {
            return;
        }
        let _ = dir.set_permissions(fs::Permissions::from_mode(0o700));
        let _ = at::for_each_name(&dir, |child| {
            remove_owned_tree(&dir, &path.join(child), owned);
            Ok(())
        });
    }
    if intact() {
        let _ = at::unlink_at(parent, &name, expected.is_directory());
    }
}

fn transfer(
    source: &Source,
    folder: &volume::Destination,
    kind: OperationKind,
    shared: &Shared,
    trash: &TrashHandler,
    mut advanced: Option<&mut advanced::Settings>,
) -> io::Result<Option<PathBuf>> {
    folder.check()?;
    let destination = folder.path.as_path();
    let initial_target = destination.join(source.path.file_name().unwrap());
    let initial_target = if kind == OperationKind::PasteCopy && initial_target == source.path {
        available_name(&initial_target)?
    } else {
        initial_target
    };
    if let Some(settings) = &advanced {
        advanced::check_parents(source, folder)?;
        if settings.skip_identical && resume::identical(source, &initial_target, shared)? {
            shared.lock().snapshot.skipped_items += 1;
            return Ok(None);
        }
        advanced::check_collision(&initial_target, source)?;
    }
    let Some(mut target) = choose_target(folder, source, initial_target, shared)? else {
        return Ok(None);
    };
    folder.check()?;
    let source_identity = &source.manifest[Path::new("")];
    let direct_move = kind == OperationKind::Move && source_identity.device == folder.device();
    if !direct_move && !source.full_manifest {
        return Err(io::Error::other(
            crate::tr::operations::TARGET_VOLUME_CHANGED.get(),
        ));
    }
    let resume = advanced
        .as_mut()
        .and_then(|settings| settings.resume.as_mut())
        .filter(|_| !direct_move && source_identity.is_file());
    let mut stage = if let Some(index) = resume {
        resume::copy(index, source, &target, kind, shared, folder)?
    } else {
        Stage::new(destination)?
    };
    let payload = if direct_move {
        source.path.clone()
    } else if let Some(payload) = stage.pending.as_ref() {
        payload.clone()
    } else {
        stage.track(&target.path, recovery::Kind::Copy)?;
        let payload = stage.payload();
        stage.pending = Some(payload.clone());
        copy_tree(source, &payload, shared, &mut stage.owned)?;
        #[cfg(test)]
        volume::after_copy()?;
        ensure_source_unchanged(source, shared)?;
        payload
    };

    // After this checkpoint the stage and source are revalidated. Publication
    // and any rollback run to completion without a user-controlled pause.
    shared.checkpoint();
    shared.check_cancelled()?;
    let stamp = journal::Stamp::before_publish_checked(
        &payload,
        direct_move,
        &shared.cancelled,
        (!direct_move).then_some(&stage.owned),
    )?;
    loop {
        shared.check_cancelled()?;
        folder.check_stage(&stage)?;
        if advanced.is_some() {
            advanced::check_parents(source, folder)?;
            advanced::check_collision(&target.path, source)?;
        }
        if optional_fingerprint(&target.path)? != target.replace {
            let Some(revised) = choose_target(folder, source, target.path, shared)? else {
                return Ok(None);
            };
            target = revised;
            continue;
        }
        if direct_move && !fingerprint(&source.path)?.same_object(source_identity) {
            return Err(io::Error::other(
                crate::tr::operations::SOURCE_REPLACED.get(),
            ));
        }
        let backup = if let Some(expected) = &target.replace {
            let previous = stage.path.join("previous");
            fs::create_dir(&previous)?;
            stage
                .owned
                .insert(previous.clone(), fingerprint(&previous)?);
            let backup = previous.join(target.path.file_name().unwrap());
            folder.check_stage(&stage)?;
            stage.protect_previous(&target.path, expected)?;
            folder.check_stage(&stage)?;
            shared.check_cancelled()?;
            if optional_fingerprint(&target.path)?.as_ref() != Some(expected) {
                return Err(io::Error::other(
                    crate::tr::operations::REPLACEMENT_CONFLICT.get(),
                ));
            }
            // Never run recursive cleanup while a displaced original may be inside.
            stage.preserve = true;
            if let Err(error) = rename_exclusive(&target.path, &backup) {
                if matches!(optional_fingerprint(&backup), Ok(None)) {
                    stage.preserve = false;
                }
                return Err(error);
            }
            #[cfg(test)]
            recovery::test_crash_point("backed_up");
            let backup_identity = match fingerprint(&backup) {
                Ok(identity) => identity,
                Err(error) => {
                    shared.error(crate::tr::operations::previous_saved(&backup.display()));
                    return Err(error);
                }
            };
            if !backup_identity.same_after_rename(expected) {
                folder.check_stage(&stage)?;
                restore_backup(&backup, &target.path, &mut stage, shared);
                return Err(io::Error::other(
                    crate::tr::operations::REPLACEMENT_CONFLICT.get(),
                ));
            }
            Some(backup)
        } else {
            None
        };

        if let Err(error) = folder.check_stage(&stage).and_then(|_| {
            shared.check_cancelled()?;
            if advanced.is_some() {
                advanced::check_parents(source, folder)?;
            }
            // Writing the recovery record may have taken time. Recheck
            // the source at the final rename, while rollback is possible.
            if (direct_move || advanced.is_some()) && fingerprint(&source.path)? != *source_identity
            {
                return Err(io::Error::other(
                    crate::tr::operations::SOURCE_REPLACED.get(),
                ));
            }
            if !direct_move {
                stage.check_owned(&payload)?;
            }
            rename_exclusive(&payload, &target.path)
        }) {
            if let Some(backup) = &backup {
                if folder.check_stage(&stage).is_err() {
                    shared.error(crate::tr::operations::previous_saved(&backup.display()));
                    return Err(error);
                }
                restore_backup(backup, &target.path, &mut stage, shared);
                return Err(error);
            }
            if error.kind() == io::ErrorKind::AlreadyExists {
                let Some(revised) = choose_target(folder, source, target.path, shared)? else {
                    return Ok(None);
                };
                target = revised;
                continue;
            }
            return Err(error);
        }

        stage.pending = None;
        #[cfg(test)]
        recovery::test_crash_point("published");
        // Publication is the commit boundary. Complete cleanup even if cancellation arrives now.
        let mut cleanup_failure = None;
        let previous = if let (Some(backup), Some(expected)) = (backup, target.replace) {
            // A disk can be detached after publication. Keep the backup when
            // either the installed file or the previous target cannot be verified.
            let recycle = || {
                folder.verify_copy(&target.path, &stamp, &AtomicBool::new(false))?;
                folder.check_stage(&stage)?;
                if !fingerprint(&backup)?.same_after_rename(&expected) {
                    return Err(io::Error::other(
                        crate::tr::operations::REPLACEMENT_CONFLICT.get(),
                    ));
                }
                trash(&backup, &target.path)
            };
            let path = match recycle() {
                Ok(recycled) => {
                    stage.preserve = false;
                    recycled
                }
                Err(error) => {
                    shared.error(
                        crate::tr::operations::PreviousTrashFailed {
                            error: &error,
                            path: &backup.display(),
                        }
                        .render(),
                    );
                    cleanup_failure = Some(error);
                    None
                }
            };
            Some((path, expected))
        } else {
            None
        };
        let recycled = if kind == OperationKind::Move && !direct_move && cleanup_failure.is_none() {
            match finish_copied_move(source, &target.path, shared, trash, folder, &stamp) {
                Ok(recycled) => Some(recycled),
                Err(error) => {
                    if error.kind() != io::ErrorKind::Interrupted {
                        shared.error(
                            crate::tr::operations::OriginalKept {
                                error: &error,
                                path: &target.path.display(),
                            }
                            .render(),
                        );
                    }
                    cleanup_failure = Some(error);
                    None
                }
            }
        } else {
            None
        };
        let moved = direct_move || recycled.is_some();
        if moved {
            shared.lock().snapshot.moved_items += 1;
        }
        let moved_to = if direct_move {
            Some(target.path.clone())
        } else {
            recycled.clone().flatten()
        };
        shared.remember_publication(
            &target.path,
            Some(stamp),
            moved.then_some(source),
            recycled,
            previous,
        );
        if let Some(error) = cleanup_failure
            && (volume::storage_error(&error).is_some()
                || error.kind() == io::ErrorKind::Interrupted
                || folder.check().is_err())
        {
            return Err(error);
        }
        return Ok(moved_to);
    }
}

/// The optional path is returned by macOS only when Trash reports a location.
/// A failure always leaves the published copy available for inspection.
fn finish_copied_move(
    source: &Source,
    target: &Path,
    shared: &Shared,
    trash: &TrashHandler,
    folder: &volume::Destination,
    stamp: &journal::Stamp,
) -> io::Result<Option<PathBuf>> {
    shared.check_cancelled()?;
    folder.check()?;
    volume::compare_payload(source, target, shared)?;
    if scan(&source.path, shared)? != source.manifest {
        return Err(io::Error::other(
            crate::tr::operations::COPY_SOURCE_CHANGED.get(),
        ));
    }
    folder.verify_copy(target, stamp, &shared.cancelled)?;
    shared.check_cancelled()?;
    if fingerprint(&source.path)? != source.manifest[Path::new("")] {
        return Err(io::Error::other(
            crate::tr::operations::SOURCE_REPLACED.get(),
        ));
    }
    trash(&source.path, &source.path)
}

fn restore_backup(backup: &Path, destination: &Path, stage: &mut Stage, shared: &Shared) {
    match rename_exclusive(backup, destination) {
        Ok(()) => stage.preserve = false,
        Err(error) => shared.error(
            crate::tr::operations::PreviousSavedError {
                error: &error,
                path: &backup.display(),
            }
            .render(),
        ),
    }
}

/// Exclusive publication keeps an existing destination intact even if it appeared after
/// the dialog opened. Preserve the final component of links, including broken ones.
pub(crate) fn rename_in_place(
    source: &Path,
    name: &str,
    expected: (u64, u64),
) -> io::Result<PathBuf> {
    if name.trim().is_empty() || matches!(name, "." | "..") || name.contains(['/', '\0']) {
        return Err(invalid(crate::tr::operations::INVALID_RENAME.get()));
    }
    let parent = source
        .parent()
        .ok_or_else(|| invalid(crate::tr::operations::ROOT_RENAME_BLOCKED.get()))?;
    let destination = parent.join(name);
    let original = fingerprint(source)?;
    if (original.device, original.inode) != expected {
        return Err(io::Error::other(
            crate::tr::operations::STALE_SELECTION.get(),
        ));
    }
    if source == destination {
        return Ok(destination);
    }
    match rename_exclusive(source, &destination) {
        Ok(()) => return Ok(destination),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    // On case-insensitive volumes a case-only rename can hit EEXIST. Don't
    // mistake two distinct hard links to the same inode for a spelling change.
    if !original.same_object(&fingerprint(&destination)?)
        || fs::read_dir(parent)?.any(|entry| entry.is_ok_and(|entry| entry.file_name() == name))
    {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            crate::tr::operations::RENAME_CONFLICT.get(),
        ));
    }
    let mut stage = Stage::new(parent)?;
    let temporary = stage.payload();
    stage.track(source, recovery::Kind::Rename(original.clone()))?;
    if fingerprint(source)? != original {
        return Err(io::Error::other(
            crate::tr::operations::STALE_SELECTION.get(),
        ));
    }
    stage.preserve = true;
    if let Err(error) = rename_exclusive(source, &temporary) {
        if matches!(optional_fingerprint(&temporary), Ok(None)) {
            stage.preserve = false;
        }
        return Err(error);
    }
    let verified = || {
        stage.intact() && fingerprint(&temporary).is_ok_and(|fp| fp.same_after_rename(&original))
    };
    if !verified() {
        return Err(io::Error::other(crate::tr::operations::recovery_path(
            &temporary.display(),
        )));
    }
    if let Err(error) = rename_exclusive(&temporary, &destination) {
        if !verified() || rename_exclusive(&temporary, source).is_err() {
            return Err(io::Error::other(
                crate::tr::operations::rename_rollback_failed(&temporary.display()),
            ));
        }
        stage.preserve = false;
        return Err(error);
    }
    stage.preserve = false;
    Ok(destination)
}

fn copy_tree(
    source: &Source,
    destination: &Path,
    shared: &Shared,
    owned: &mut Manifest,
) -> io::Result<()> {
    for (relative, expected) in &source.manifest {
        shared.checkpoint();
        shared.check_cancelled()?;
        let from = manifest_path(&source.path, relative);
        let to = manifest_path(destination, relative);
        if fingerprint(&from)? != *expected {
            return Err(io::Error::other(
                crate::tr::operations::COPY_SOURCE_CHANGED.get(),
            ));
        }
        shared.lock().snapshot.current_path = Some(from.clone());
        if expected.is_directory() {
            DirBuilder::new().mode(0o700).create(&to)?;
            owned.insert(to.clone(), fingerprint(&to)?);
        } else {
            copy_entry(&from, &to, copy::Mode::NewEntry, shared, owned)?;
            #[cfg(test)]
            recovery::test_crash_point("copy_started");
        }
    }
    for (relative, entry) in source.manifest.iter().rev() {
        if entry.is_directory() {
            shared.check_cancelled()?;
            copy_entry(
                &manifest_path(&source.path, relative),
                &manifest_path(destination, relative),
                copy::Mode::DirectoryMetadata,
                shared,
                owned,
            )?;
        }
    }
    Ok(())
}

// Only the operation knows the byte offset of this entry in the batch.
// Prefer a cancellation over the platform error returned when a copy stops.
fn copy_entry(
    from: &Path,
    to: &Path,
    mode: copy::Mode,
    shared: &Shared,
    owned: &mut Manifest,
) -> io::Result<()> {
    shared.check_cancelled()?;
    let before = shared.lock().snapshot.completed_bytes;
    let creating = matches!(mode, copy::Mode::NewEntry);
    if !creating
        && !owned
            .get(to)
            .is_some_and(|id| fingerprint(to).is_ok_and(|now| id.same_object(&now)))
    {
        return Err(io::Error::other(crate::tr::operations::item_changed(
            &to.display(),
        )));
    }
    let mut initial = None;
    let result = copy::run(from, to, mode, &shared.cancelled, |copied| {
        // The first progress event follows exclusive creation. Remember
        // this identity before a pause allows the path to be exchanged.
        if creating && initial.is_none() {
            initial = fingerprint(to).ok();
        }
        shared.lock().snapshot.completed_bytes = before.saturating_add(copied);
        shared.checkpoint();
    });
    // Small files and symlinks may not produce a progress event. An
    // unsuccessful call with no creation evidence never confers ownership.
    if result.is_ok() || initial.is_some() {
        let actual = match fingerprint(to) {
            Ok(actual) => actual,
            Err(error) => {
                shared.check_cancelled()?;
                result?;
                return Err(error);
            }
        };
        let known = if creating {
            initial.as_ref()
        } else {
            owned.get(to)
        };
        if known.is_some_and(|first| !first.same_object(&actual)) || (!creating && known.is_none())
        {
            return Err(io::Error::other(crate::tr::operations::item_changed(
                &to.display(),
            )));
        }
        owned.insert(to.to_owned(), actual);
    }
    shared.check_cancelled()?;
    result
}

#[cfg(test)]
mod tests {
    mod advanced_tests {
        include!("operations/advanced_tests.rs");
    }
    mod undo_tests {
        include!("operations/undo_tests.rs");
    }
    use super::*;
    use std::os::unix::fs::symlink;
    use std::time::{Duration, Instant};

    struct Fixture {
        root: Stage,
    }

    impl Fixture {
        fn new() -> Self {
            Self {
                root: Stage::fixture(),
            }
        }

        fn path(&self, name: &str) -> PathBuf {
            self.root.path.join(name)
        }

        fn directory(&self, name: &str) -> PathBuf {
            let path = self.path(name);
            fs::create_dir_all(&path).unwrap();
            path
        }

        fn trash(&self) -> TrashHandler {
            let trash = self.directory("trash");
            Arc::new(move |path, _| {
                let mut target = trash.join(path.file_name().unwrap());
                if optional_fingerprint(&target)?.is_some() {
                    target = available_name(&target)?;
                }
                rename_exclusive(path, &target)?;
                Ok(Some(target))
            })
        }

        fn start(
            &self,
            kind: OperationKind,
            sources: Vec<PathBuf>,
            destination: PathBuf,
        ) -> OperationJob {
            OperationJob::start_with_trash(
                OperationRequest {
                    source_ids: matches!(kind, OperationKind::Move | OperationKind::Trash)
                        .then(|| recorded_ids(&sources)),
                    kind,
                    archive: None,
                    sources,
                    destination,
                },
                self.trash(),
            )
            .unwrap()
        }
    }

    fn recorded_ids(paths: &[PathBuf]) -> SourceIds {
        Arc::new(
            paths
                .iter()
                .map(|path| {
                    let item = fingerprint(path).unwrap();
                    (path.clone(), (item.device, item.inode))
                })
                .collect(),
        )
    }

    fn wait_for(
        job: &OperationJob,
        predicate: impl Fn(&OperationSnapshot) -> bool,
    ) -> OperationSnapshot {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let snapshot = job.snapshot();
            if predicate(&snapshot) {
                return snapshot;
            }
            assert!(
                Instant::now() < deadline,
                "Operation timed out: {snapshot:?}"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn finished(job: &OperationJob) -> OperationSnapshot {
        wait_for(job, |snapshot| snapshot.finished)
    }

    fn assert_clean(destination: &Path) {
        assert!(fs::read_dir(destination).unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".rove-operation-")
        }));
    }

    #[test]
    fn copy_preserves_nested_data_symlinks_modes_times_and_xattrs() {
        let fixture = Fixture::new();
        let source = fixture.directory("source/nested");
        let file = source.join("sample.txt");
        fs::write(&file, b"native metadata").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).unwrap();
        let modified = UNIX_EPOCH + Duration::from_secs(1_500_000_000);
        fs::File::open(&file)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        copy::tests::set_attribute(&file);
        symlink("nested", fixture.path("source/folder-link")).unwrap();
        symlink("missing", fixture.path("source/broken-link")).unwrap();
        let destination = fixture.directory("destination");
        let job = fixture.start(
            OperationKind::Copy,
            vec![fixture.path("source")],
            destination.clone(),
        );
        let result = finished(&job);
        assert!(result.errors.is_empty(), "{result:?}");
        let copied = destination.join("source/nested/sample.txt");
        assert_eq!(fs::read(&copied).unwrap(), b"native metadata");
        assert_eq!(fs::metadata(&copied).unwrap().mode() & 0o777, 0o640);
        assert_eq!(fs::metadata(&copied).unwrap().modified().unwrap(), modified);
        assert_eq!(
            fs::read_link(destination.join("source/folder-link")).unwrap(),
            Path::new("nested")
        );
        assert_eq!(
            fs::read_link(destination.join("source/broken-link")).unwrap(),
            Path::new("missing")
        );
        copy::tests::assert_attribute(&copied);
        assert_eq!(result.completed_bytes, 15);
        assert_clean(&destination);
    }

    #[test]
    fn replacement_and_undo_both_report_the_user_visible_trash_origin() {
        for kind in [OperationKind::Copy, OperationKind::Move] {
            let f = Fixture::new();
            let source = f.path("source.txt");
            let destination = f.directory("output");
            let target = destination.join("source.txt");
            fs::write(&source, "next").unwrap();
            fs::write(&target, "original").unwrap();
            let trash = f.trash();
            let expected = target.canonicalize().unwrap();
            let calls = Arc::new(AtomicU64::new(0));
            let observed = calls.clone();
            let handler: TrashHandler = Arc::new(move |held, origin| {
                assert_ne!(held, origin);
                assert_eq!(origin, expected.as_path());
                assert!(held.exists());
                observed.fetch_add(1, Ordering::Relaxed);
                trash(held, origin)
            });
            let job = OperationJob::start_with_trash(
                OperationRequest {
                    source_ids: Some(recorded_ids(std::slice::from_ref(&source))),
                    kind,
                    archive: None,
                    sources: vec![source.clone()],
                    destination: destination.clone(),
                },
                handler.clone(),
            )
            .unwrap();
            wait_for(&job, |s| s.conflict.is_some());
            job.resolve(ConflictChoice::Replace);
            assert!(finished(&job).errors.is_empty());
            assert_eq!(fs::read(&target).unwrap(), b"next");
            assert_eq!(calls.load(Ordering::Relaxed), 1);
            let report = job
                .take_undo()
                .apply_with(&AtomicBool::new(false), &handler);
            assert_eq!(report.count, 1, "{:?}", report.error);
            assert_eq!(
                calls.load(Ordering::Relaxed),
                if kind == OperationKind::Copy { 2 } else { 1 }
            );
            assert_eq!(fs::read(&target).unwrap(), b"original");
            assert_eq!(fs::read(&source).unwrap(), b"next");
            assert_clean(&destination);
        }
    }

    #[test]
    fn replace_keeps_old_target_in_recoverable_trash() {
        let fixture = Fixture::new();
        let destination = fixture.directory("destination");
        fs::write(fixture.path("item"), b"new").unwrap();
        fs::write(destination.join("item"), b"old").unwrap();
        let job = fixture.start(
            OperationKind::Copy,
            vec![fixture.path("item")],
            destination.clone(),
        );
        wait_for(&job, |snapshot| snapshot.conflict.is_some());
        job.resolve(ConflictChoice::Replace);
        let result = finished(&job);
        assert!(result.errors.is_empty(), "{result:?}");
        assert_eq!(fs::read(destination.join("item")).unwrap(), b"new");
        assert_eq!(fs::read(fixture.path("trash/item")).unwrap(), b"old");
        assert_eq!(fs::read(fixture.path("item")).unwrap(), b"new");
        assert_clean(&destination);
    }

    #[test]
    fn changed_target_requires_a_new_conflict_decision() {
        let fixture = Fixture::new();
        let destination = fixture.directory("destination");
        fs::write(fixture.path("item.txt"), b"source").unwrap();
        fs::write(destination.join("item.txt"), b"old").unwrap();
        let job = fixture.start(
            OperationKind::Copy,
            vec![fixture.path("item.txt")],
            destination.clone(),
        );
        let first = wait_for(&job, |snapshot| snapshot.conflict.is_some());
        let before = first.conflict.unwrap();
        assert_eq!(before.source_bytes, Some(6));
        assert_eq!(before.target_bytes, Some(3));
        assert!(!before.same_item);
        let first_id = before.id;
        fs::rename(
            destination.join("item.txt"),
            destination.join("retained.txt"),
        )
        .unwrap();
        fs::write(destination.join("item.txt"), b"concurrent write").unwrap();
        job.resolve(ConflictChoice::Replace);
        let changed = wait_for(&job, |snapshot| {
            snapshot
                .conflict
                .as_ref()
                .is_some_and(|conflict| conflict.id != first_id)
        });
        assert!(!changed.finished);
        assert_eq!(changed.conflict.as_ref().unwrap().target_bytes, Some(16));
        assert_eq!(
            fs::read(destination.join("item.txt")).unwrap(),
            b"concurrent write"
        );
        job.resolve_conflict(first_id, ConflictChoice::Replace);
        assert_eq!(
            job.snapshot().conflict.unwrap().id,
            changed.conflict.as_ref().unwrap().id
        );
        job.resolve_conflict(changed.conflict.unwrap().id, ConflictChoice::KeepBoth);
        let result = finished(&job);
        assert!(result.errors.is_empty(), "{result:?}");
        assert_eq!(
            fs::read(destination.join("item (2).txt")).unwrap(),
            b"source"
        );
        assert_eq!(
            fs::read(destination.join("item.txt")).unwrap(),
            b"concurrent write"
        );
        assert_clean(&destination);
    }

    #[test]
    fn cancelling_a_conflict_keeps_both_objects_and_cleans_staging() {
        let fixture = Fixture::new();
        let destination = fixture.directory("destination");
        fs::write(fixture.path("item"), b"source").unwrap();
        fs::write(destination.join("item"), b"target").unwrap();
        let job = fixture.start(
            OperationKind::Move,
            vec![fixture.path("item")],
            destination.clone(),
        );
        wait_for(&job, |snapshot| snapshot.conflict.is_some());
        job.cancel();
        let result = finished(&job);
        assert!(result.cancelled);
        assert_eq!(fs::read(fixture.path("item")).unwrap(), b"source");
        assert_eq!(fs::read(destination.join("item")).unwrap(), b"target");
        assert_clean(&destination);
    }

    #[test]
    fn extracting_over_the_open_archive_is_rejected_before_publication() {
        let fixture = Fixture::new();
        let folder = fixture.directory("Documents");
        let inner = folder.join("archive.zip");
        fs::write(&inner, b"test contents").unwrap();
        let outer = folder.join("bundle.zip");
        assert!(
            finished(&fixture.start(
                OperationKind::PackArchive(Format::Zip),
                vec![inner.clone()],
                outer.clone()
            ))
            .errors
            .is_empty()
        );
        let target = fixture.directory("Target");
        let archive_path = target.join("archive.zip");
        fs::rename(&outer, &archive_path).unwrap();
        let original = fs::read(&archive_path).unwrap();
        let archive =
            crate::archive::Archive::open(&archive_path, &AtomicBool::new(false)).unwrap();
        let job = OperationJob::start_with_trash(
            OperationRequest {
                source_ids: None,
                kind: OperationKind::Copy,
                archive: Some(archive),
                sources: vec!["archive.zip".into()],
                destination: target,
            },
            fixture.trash(),
        )
        .unwrap();
        let result = finished(&job);
        assert!(
            result
                .errors
                .iter()
                .any(|e| e.contains("would overwrite the archive"))
        );
        assert_eq!(fs::read(archive_path).unwrap(), original);
    }

    #[test]
    fn archive_formats_round_trip_and_support_undo_without_overwriting() {
        let f = Fixture::new();
        let data = f.directory("docs/東京");
        let text = data.join("тест 01.txt");
        fs::write(&text, b"example").unwrap();
        fs::create_dir(data.join("empty")).unwrap();
        let source = f.path("docs/-notes.md");
        fs::write(&source, b"note").unwrap();
        for format in Format::ALL {
            let path = f.path(&format!("docs/bundle{}", format.suffix()));
            let job = f.start(
                OperationKind::PackArchive(format),
                vec![data.clone(), source.clone()],
                path.clone(),
            );
            let result = finished(&job);
            assert!(result.errors.is_empty(), "{format:?}: {result:?}");
            let bytes = fs::read(&path).unwrap();
            assert!(
                match format {
                    Format::Zip =>
                        bytes.starts_with(b"PK")
                            && bytes.len() >= 22
                            && bytes[bytes.len() - 22..].starts_with(b"PK\x05\x06"),
                    Format::Tar => bytes.get(257..262) == Some(b"ustar"),
                    Format::TarGz => bytes.starts_with(&[0x1f, 0x8b]),
                    Format::TarBz2 => bytes.starts_with(b"BZh"),
                    Format::TarXz => bytes.starts_with(b"\xfd7zXZ\x00"),
                },
                "{format:?}"
            );
            let cancel = AtomicBool::new(false);
            let archive = crate::archive::Archive::open(&path, &cancel).unwrap();
            let extracted = archive.materialize(&["東京".into()], &cancel).unwrap();
            assert_eq!(
                fs::read(extracted.paths[0].join("тест 01.txt")).unwrap(),
                b"example"
            );
            assert!(extracted.paths[0].join("empty").is_dir());
            let conflict = f.start(
                OperationKind::PackArchive(format),
                vec![source.clone()],
                path.clone(),
            );
            assert!(!finished(&conflict).errors.is_empty());
            assert_eq!(fs::read(&path).unwrap(), bytes);
            let undo = job.take_undo().apply_with(&cancel, &f.trash());
            assert_eq!(undo.count, 1, "{format:?}: {:?}", undo.error);
            assert!(!path.exists());
            assert_eq!(fs::read(&source).unwrap(), b"note");
            assert_clean(&f.path("docs"));
        }
    }

    #[test]
    fn archive_creation_rejects_mismatched_names_and_links_and_cleans_stage() {
        let f = Fixture::new();
        let dir = f.directory("input");
        let source = dir.join("item");
        fs::write(&source, "original").unwrap();
        let link = dir.join("link");
        symlink(&source, &link).unwrap();
        for (name, selected) in [("wrong.tar.gz", source.clone()), ("links.tar", link)] {
            let output = dir.join(name);
            let job = f.start(
                OperationKind::PackArchive(Format::Tar),
                vec![selected],
                output.clone(),
            );
            assert!(!finished(&job).errors.is_empty());
            assert!(!output.exists());
            assert_clean(&dir);
        }
        assert_eq!(fs::read(source).unwrap(), b"original");
    }

    #[test]
    fn zip_creation_and_selective_extraction_round_trip_through_queue() {
        let fixture = Fixture::new();
        let root = fixture.directory("Documents");
        let folder = fixture.directory("Documents/Планы");
        fs::write(folder.join("июнь.txt"), "Встреча в пятницу").unwrap();
        fs::write(folder.join("other.txt"), "Телефон").unwrap();
        let source = root.join("-demo.md");
        fs::write(&source, b"note").unwrap();
        let zip = root.join("Проект.zip");
        let job = fixture.start(
            OperationKind::PackArchive(Format::Zip),
            vec![folder.clone(), source.clone()],
            zip.clone(),
        );
        let result = finished(&job);
        assert!(result.errors.is_empty(), "{result:?}");
        let archive = crate::archive::Archive::open(&zip, &AtomicBool::new(false)).unwrap();
        assert_eq!(archive.entries(Path::new(""), true).len(), 2);
        let dest = fixture.directory("Unpacked");
        let copy = OperationJob::start_with_trash(
            OperationRequest {
                source_ids: None,
                kind: OperationKind::Copy,
                archive: Some(archive),
                sources: vec!["Планы/июнь.txt".into()],
                destination: dest.clone(),
            },
            fixture.trash(),
        )
        .unwrap();
        let result = finished(&copy);
        assert!(result.errors.is_empty(), "{result:?}");
        assert_eq!(
            fs::read_to_string(dest.join("июнь.txt")).unwrap(),
            "Встреча в пятницу"
        );
        assert!(!dest.join("other.txt").exists());
        assert!(
            result
                .current_path
                .unwrap()
                .ends_with("Проект.zip!/Планы/июнь.txt")
        );
        let bytes = fs::read(&zip).unwrap();
        let conflict = fixture.start(
            OperationKind::PackArchive(Format::Zip),
            vec![source],
            zip.clone(),
        );
        assert!(!finished(&conflict).errors.is_empty());
        assert_eq!(fs::read(&zip).unwrap(), bytes);
        assert_clean(&root);
    }

    #[test]
    fn same_volume_move_is_an_inode_preserving_rename() {
        let fixture = Fixture::new();
        let destination = fixture.directory("destination");
        fs::write(fixture.path("item"), b"source").unwrap();
        let original = fingerprint(&fixture.path("item")).unwrap();
        let job = fixture.start(
            OperationKind::Move,
            vec![fixture.path("item")],
            destination.clone(),
        );
        let result = finished(&job);
        assert!(result.errors.is_empty(), "{result:?}");
        assert!(!fixture.path("item").exists());
        assert!(
            fingerprint(&destination.join("item"))
                .unwrap()
                .same_object(&original)
        );
        assert_clean(&destination);
    }

    #[test]
    fn rename_keeps_siblings_and_handles_case_changes_and_broken_links() {
        let fixture = Fixture::new();
        let source = fixture.path("данные.txt");
        fs::write(&source, b"original").unwrap();
        let id = |path: &Path| {
            let meta = fs::symlink_metadata(path).unwrap();
            (meta.dev(), meta.ino())
        };
        let expected = id(&source);
        fs::write(fixture.path("taken"), b"other").unwrap();
        for invalid in [
            "",
            "  ",
            ".",
            "..",
            "taken",
            "../escape",
            "a/b",
            "/absolute",
        ] {
            assert!(rename_in_place(&source, invalid, expected).is_err());
        }
        assert_eq!(fs::read(fixture.path("taken")).unwrap(), b"other");
        let path = rename_in_place(&source, "ДАННЫЕ.txt", expected).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"original");
        assert!(
            fs::read_dir(&fixture.root.path)
                .unwrap()
                .any(|e| e.unwrap().file_name() == "ДАННЫЕ.txt")
        );
        symlink("missing-file", fixture.path("link")).unwrap();
        let link =
            rename_in_place(&fixture.path("link"), "renamed", id(&fixture.path("link"))).unwrap();
        assert!(rename_in_place(&link, "changed", expected).is_err());
        assert_eq!(fs::read_link(link).unwrap(), Path::new("missing-file"));
        assert_clean(&fixture.root.path);
    }

    #[test]
    fn partial_copy_reports_the_skipped_item_separately() {
        let fixture = Fixture::new();
        let into = fixture.directory("into");
        fs::write(fixture.path("a"), b"first").unwrap();
        fs::write(fixture.path("b"), b"second").unwrap();
        fs::write(into.join("a"), b"existing").unwrap();
        let job = fixture.start(
            OperationKind::Copy,
            vec![fixture.path("a"), fixture.path("b")],
            into.clone(),
        );
        let c = wait_for(&job, |s| s.conflict.is_some()).conflict.unwrap();
        job.resolve_conflict(c.id, ConflictChoice::Skip);
        let s = finished(&job);
        assert_eq!(
            (s.completed_items, s.skipped_items, s.total_items),
            (2, 1, 2)
        );
        assert!(s.errors.is_empty());
        assert_eq!(fs::read(into.join("a")).unwrap(), b"existing");
        assert_eq!(fs::read(into.join("b")).unwrap(), b"second");
    }

    #[test]
    fn a_skipped_cut_never_counts_as_moved() {
        let fixture = Fixture::new();
        let from = fixture.path("item");
        let destination = fixture.directory("into");
        fs::write(&from, "original").unwrap();
        fs::write(destination.join("item"), "untouched").unwrap();
        let job = fixture.start(OperationKind::Move, vec![from.clone()], destination.clone());
        let request = wait_for(&job, |s| s.conflict.is_some()).conflict.unwrap();
        job.resolve_conflict(request.id, ConflictChoice::Skip);
        let s = finished(&job);
        assert_eq!(s.moved_items, 0);
        assert_eq!(s.skipped_items, 1);
        assert_eq!(s.status(), crate::tr::operations::SKIPPED.get());
        assert_eq!(fs::read(from).unwrap(), b"original");
        assert_eq!(fs::read(destination.join("item")).unwrap(), b"untouched");
    }

    #[test]
    fn pasting_into_same_folder_allocates_sibling_names_for_files_and_directories() {
        let fixture = Fixture::new();
        let source = fixture.directory("copy");
        let folder = fixture.directory("copy/folder.d");
        fs::write(folder.join("data"), b"inside").unwrap();
        fs::write(source.join("a.txt"), b"original").unwrap();
        fs::write(source.join("a (2).txt"), b"unrelated").unwrap();
        let job = fixture.start(
            OperationKind::PasteCopy,
            vec![source.join("a.txt"), folder],
            source.clone(),
        );
        let result = finished(&job);
        assert!(result.errors.is_empty(), "{result:?}");
        assert_eq!(fs::read(source.join("a (3).txt")).unwrap(), b"original");
        assert_eq!(fs::read(source.join("a (2).txt")).unwrap(), b"unrelated");
        assert_eq!(
            fs::read(source.join("folder.d (2)/data")).unwrap(),
            b"inside"
        );
        assert_clean(&source);
    }

    #[test]
    fn overlapping_roots_are_refused_in_any_order_before_copying() {
        let f = Fixture::new();
        let dest = f.directory("destination");
        let root = f.directory("item");
        let sibling = f.directory("item-1");
        let child = root.join("data");
        fs::write(&child, b"test").unwrap();
        let alias = f.path("alias");
        symlink(&root, &alias).unwrap();
        for paths in [
            vec![child.clone(), sibling.clone(), root.clone()],
            vec![root.clone(), sibling.clone(), child.clone()],
            vec![child.clone(), alias.join("data")],
            vec![root.clone(), root.clone()],
        ] {
            let snapshot = finished(&f.start(OperationKind::Copy, paths, dest.clone()));
            assert_eq!(snapshot.errors.len(), 1);
            assert_eq!(snapshot.completed_items, 0);
            assert!(fs::read_dir(&dest).unwrap().next().is_none());
        }
        let job = f.start(OperationKind::Copy, vec![root, sibling], dest.clone());
        assert!(finished(&job).errors.is_empty());
        assert_eq!(fs::read(dest.join("item/data")).unwrap(), b"test");
        assert!(dest.join("item-1").is_dir());
    }

    #[test]
    fn invalid_self_copy_and_symlinked_nested_destination_are_rejected() {
        let fixture = Fixture::new();
        let source = fixture.directory("source/nested");
        symlink(&source, fixture.path("alias")).unwrap();
        let nested = fixture.start(
            OperationKind::Copy,
            vec![fixture.path("source")],
            fixture.path("alias"),
        );
        assert!(!finished(&nested).errors.is_empty());
        assert!(!source.join("source").exists());
        let self_copy = fixture.start(
            OperationKind::Copy,
            vec![fixture.path("source")],
            fixture.root.path.clone(),
        );
        assert!(!finished(&self_copy).errors.is_empty());
    }

    #[test]
    fn mkdir_is_exclusive_and_trash_uses_the_recoverable_handler() {
        let fixture = Fixture::new();
        let destination = fixture.path("new directory");
        let create = fixture.start(OperationKind::CreateDirectory, vec![], destination.clone());
        assert!(finished(&create).errors.is_empty());
        let duplicate = fixture.start(OperationKind::CreateDirectory, vec![], destination.clone());
        assert!(!finished(&duplicate).errors.is_empty());
        fs::write(destination.join("item"), b"recoverable").unwrap();
        let remove = fixture.start(
            OperationKind::Trash,
            vec![destination.clone()],
            PathBuf::new(),
        );
        assert!(finished(&remove).errors.is_empty());
        assert!(!destination.exists());
        assert_eq!(
            fs::read(fixture.path("trash/new directory/item")).unwrap(),
            b"recoverable"
        );
    }

    #[test]
    fn rollback_refuses_to_overwrite_a_concurrently_created_destination() {
        let fixture = Fixture::new();
        let destination = fixture.directory("destination");
        let mut stage = Stage::new(&destination).unwrap();
        let backup = stage.path.join("original");
        fs::write(&backup, b"previous target").unwrap();
        fs::write(destination.join("item"), b"concurrent target").unwrap();
        stage.preserve = true;
        let job = fixture.start(
            OperationKind::CreateDirectory,
            vec![],
            fixture.path("ready"),
        );
        finished(&job);
        restore_backup(&backup, &destination.join("item"), &mut stage, &job.shared);
        assert!(stage.preserve);
        assert_eq!(fs::read(&backup).unwrap(), b"previous target");
        assert_eq!(
            fs::read(destination.join("item")).unwrap(),
            b"concurrent target"
        );
        assert!(!job.snapshot().errors.is_empty());
    }

    #[test]
    fn cancellation_cleans_only_owned_partial_files() {
        let fixture = Fixture::new();
        let destination = fixture.directory("destination");
        let mut stage = Stage::new(&destination).unwrap();
        stage.pending = Some(stage.payload());
        fs::write(stage.payload(), b"incomplete copy").unwrap();
        stage
            .owned
            .insert(stage.payload(), fingerprint(&stage.payload()).unwrap());
        fs::write(destination.join("user-file"), b"keep").unwrap();
        let stage_path = stage.path.clone();
        let job = fixture.start(
            OperationKind::CreateDirectory,
            vec![],
            fixture.path("ready"),
        );
        finished(&job);
        job.cancel();
        let error = copy_entry(
            &destination.join("user-file"),
            &stage.payload(),
            copy::Mode::NewEntry,
            &job.shared,
            &mut stage.owned,
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
        assert_eq!(fs::read(stage.payload()).unwrap(), b"incomplete copy");
        drop(stage);
        assert!(!stage_path.exists());
        assert_eq!(fs::read(destination.join("user-file")).unwrap(), b"keep");
    }

    #[test]
    fn copied_move_keeps_concurrent_edits_and_recycles_an_unchanged_source() {
        let fixture = Fixture::new();
        let destination = fixture.directory("destination");
        let source_path = fixture.path("item");
        fs::write(&source_path, b"original").unwrap();
        let job = fixture.start(
            OperationKind::CreateDirectory,
            vec![],
            fixture.path("ready"),
        );
        finished(&job);
        let source = prepare_sources(
            vec![source_path.clone()],
            None,
            Some(&destination),
            &job.shared,
            OperationKind::Copy,
        )
        .unwrap()
        .remove(0);
        let target = destination.join("item");
        copy_tree(&source, &target, &job.shared, &mut Manifest::new()).unwrap();
        fs::write(&source_path, b"edited after copying").unwrap();
        let folder = volume::Destination::open(&destination, None, &job.shared).unwrap();
        let stamp = journal::Stamp::before_publish(&target, false, &job.shared.cancelled).unwrap();
        finish_copied_move(
            &source,
            &target,
            &job.shared,
            &fixture.trash(),
            &folder,
            &stamp,
        )
        .unwrap_err();
        assert_eq!(fs::read(&source_path).unwrap(), b"edited after copying");
        assert_eq!(fs::read(&target).unwrap(), b"original");
        assert!(!fixture.path("trash/item").exists());

        let updated = prepare_sources(
            vec![source_path.clone()],
            None,
            Some(&destination),
            &job.shared,
            OperationKind::Copy,
        )
        .unwrap()
        .remove(0);
        fs::copy(&source_path, &target).unwrap();
        let stamp = journal::Stamp::before_publish(&target, false, &job.shared.cancelled).unwrap();
        finish_copied_move(
            &updated,
            &target,
            &job.shared,
            &fixture.trash(),
            &folder,
            &stamp,
        )
        .unwrap();
        assert!(!source_path.exists());
        assert_eq!(
            fs::read(fixture.path("trash/item")).unwrap(),
            b"edited after copying"
        );
    }

    #[test]
    fn failed_trash_of_a_replaced_target_keeps_a_recovery_path() {
        let fixture = Fixture::new();
        let destination = fixture.directory("destination");
        fs::write(fixture.path("item"), b"new").unwrap();
        fs::write(destination.join("item"), b"old").unwrap();
        let job = OperationJob::start_with_trash(
            OperationRequest {
                source_ids: None,
                kind: OperationKind::Copy,
                archive: None,
                sources: vec![fixture.path("item")],
                destination: destination.clone(),
            },
            Arc::new(|_, _| Err(io::Error::other("Test trash failure"))),
        )
        .unwrap();
        wait_for(&job, |snapshot| snapshot.conflict.is_some());
        job.resolve(ConflictChoice::Replace);
        let result = finished(&job);
        assert_eq!(fs::read(destination.join("item")).unwrap(), b"new");
        let recovery = fs::read_dir(&destination)
            .unwrap()
            .flatten()
            .find(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".rove-operation-")
            })
            .unwrap();
        let previous = recovery.path().join("previous/item");
        assert_eq!(fs::read(&previous).unwrap(), b"old");
        assert!(
            result
                .errors
                .iter()
                .any(|message| message.contains(&previous.display().to_string()))
        );
    }

    #[test]
    fn stale_move_or_trash_rejects_the_whole_selection_before_mutation() {
        for kind in [OperationKind::Move, OperationKind::Trash] {
            let f = Fixture::new();
            let dest = f.directory("destination");
            let first = f.path("a");
            let other = f.path("b");
            fs::write(&first, b"unchanged").unwrap();
            fs::write(&other, b"original").unwrap();
            let sources = vec![first.clone(), other.clone()];
            let source_ids = recorded_ids(&sources);

            // Earlier job moved the original aside while this one waited.
            fs::rename(&other, f.path("former")).unwrap();
            fs::write(&other, b"replacement").unwrap();
            let job = OperationJob::start_with_trash(
                OperationRequest {
                    source_ids: Some(source_ids),
                    kind,
                    archive: None,
                    sources,
                    destination: dest.clone(),
                },
                f.trash(),
            )
            .unwrap();
            let result = finished(&job);
            assert_eq!(result.completed_items, 0);
            assert_eq!(result.errors.len(), 1);
            assert!(!result.can_undo);
            assert_eq!(fs::read(&first).unwrap(), b"unchanged");
            assert_eq!(fs::read(&other).unwrap(), b"replacement");
            assert_eq!(fs::read(f.path("former")).unwrap(), b"original");
            assert_eq!(fs::read_dir(&dest).unwrap().count(), 0);
            assert_eq!(fs::read_dir(f.path("trash")).unwrap().count(), 0);
        }
    }

    #[test]
    fn cut_checks_the_cached_link_identity_even_if_the_target_is_unchanged() {
        let f = Fixture::new();
        let dest = f.directory("destination");
        let dir = f.directory("source");
        let path = dir.join("link");
        let target = f.path("target");
        fs::write(&target, b"payload").unwrap();
        symlink(&target, &path).unwrap();
        let mut tab = crate::app::Tab::new(0, dir.clone());
        tab.entries = crate::files::read_directory(&dir, false).unwrap().into();
        tab.visible.push(0);
        tab.cursor = Some(0);
        let sources = vec![path.clone()];
        let ids = crate::workflow::selected_ids(&tab, &sources).unwrap();
        fs::rename(&path, dir.join("original")).unwrap();
        symlink(&target, &path).unwrap();
        let job = OperationJob::start_with_trash(
            OperationRequest {
                source_ids: Some(ids),
                kind: OperationKind::Move,
                archive: None,
                sources,
                destination: dest.clone(),
            },
            f.trash(),
        )
        .unwrap();
        assert_eq!(finished(&job).errors.len(), 1);
        assert_eq!(fs::read_link(path).unwrap(), target);
        assert!(!dest.join("link").exists());
    }

    #[test]
    fn missing_selection_identity_never_authorizes_a_move_or_trash() {
        for kind in [OperationKind::Move, OperationKind::Trash] {
            let f = Fixture::new();
            let path = f.path("item");
            fs::write(&path, b"payload").unwrap();
            let job = OperationJob::start_with_trash(
                OperationRequest {
                    source_ids: None,
                    kind,
                    archive: None,
                    sources: vec![path.clone()],
                    destination: f.directory("dest"),
                },
                f.trash(),
            )
            .unwrap();
            assert_eq!(finished(&job).errors.len(), 1);
            assert_eq!(fs::read(path).unwrap(), b"payload");
        }
    }

    #[test]
    fn duplicate_source_names_are_resolved_without_overwriting() {
        let fixture = Fixture::new();
        let first = fixture.directory("first").join("item");
        let second = fixture.directory("second").join("item");
        fs::write(&first, b"first").unwrap();
        fs::write(&second, b"second").unwrap();
        let destination = fixture.directory("destination");
        let job = fixture.start(
            OperationKind::Copy,
            vec![first, second],
            destination.clone(),
        );
        wait_for(&job, |snapshot| snapshot.conflict.is_some());
        job.resolve(ConflictChoice::KeepBoth);
        let result = finished(&job);
        assert!(result.errors.is_empty());
        assert!(result.can_undo);
        assert_eq!(fs::read(destination.join("item")).unwrap(), b"first");
        assert_eq!(fs::read(destination.join("item (2)")).unwrap(), b"second");
    }

    #[test]
    fn rename_and_trash_do_not_require_reading_directory_contents() {
        let fixture = Fixture::new();
        let destination = fixture.directory("destination");
        let source = fixture.directory("unreadable");
        fs::write(source.join("file"), b"kept").unwrap();
        fs::set_permissions(&source, fs::Permissions::from_mode(0o300)).unwrap();
        let moved = fixture.start(OperationKind::Move, vec![source], destination.clone());
        let result = finished(&moved);
        assert!(result.errors.is_empty(), "{result:?}");
        let moved_path = destination.join("unreadable");
        let trashed = fixture.start(OperationKind::Trash, vec![moved_path], PathBuf::new());
        assert!(finished(&trashed).errors.is_empty());
        let recovered = fixture.path("trash/unreadable");
        fs::set_permissions(&recovered, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(fs::read(recovered.join("file")).unwrap(), b"kept");
    }

    #[test]
    fn interruption_without_a_cancel_request_is_not_success() {
        for cancel in [false, true] {
            let job = OperationJob::spawn(1, move |worker| {
                worker.cancelled.store(cancel, Ordering::Release);
                Err(io::Error::from(io::ErrorKind::Interrupted))
            })
            .unwrap();
            let s = finished(&job);
            assert_eq!(s.published_items, 0);
            assert_eq!(s.cancelled, cancel);
            assert_eq!(s.errors.is_empty(), cancel, "{}", s.status());
        }
    }

    #[test]
    fn moving_and_trashing_hardlinks_retains_both_names_and_undo() {
        for kind in [OperationKind::Move, OperationKind::Trash] {
            let f = Fixture::new();
            let a = f.path("old1");
            let b = f.path("old2");
            fs::write(&a, "new").unwrap();
            fs::hard_link(&a, &b).unwrap();
            let first = fingerprint(&a).unwrap();
            std::thread::sleep(Duration::from_millis(10));
            let dst = f.directory(if kind == OperationKind::Move {
                "dest"
            } else {
                "trash"
            });
            let job = f.start(kind, vec![a.clone(), b.clone()], dst.clone());
            let s = finished(&job);
            assert!(s.errors.is_empty(), "{:?}", s.errors);
            if kind == OperationKind::Move {
                assert_eq!(s.moved_items, 2);
            }
            assert_eq!(s.published_items, 2);
            assert!(!a.exists() && !b.exists());
            for name in ["old1", "old2"] {
                assert!(first.same_after_rename(&fingerprint(&dst.join(name)).unwrap()));
            }
            let report = job
                .take_undo()
                .apply_with(&AtomicBool::new(false), &f.trash());
            assert_eq!(report.count, 2, "{:?}", report.error);
            for name in [a, b] {
                assert!(first.same_after_rename(&fingerprint(&name).unwrap()));
            }
        }
    }

    #[test]
    fn oversized_jobs_are_refused_before_any_file_changes() {
        let f = Fixture::new();
        let source = f.path("original");
        fs::write(&source, "saved").unwrap();
        let dest = f.directory("dest");
        for kind in [
            OperationKind::Copy,
            OperationKind::PasteCopy,
            OperationKind::Move,
            OperationKind::Trash,
        ] {
            for n in [journal::MAX_ACTIONS - 1, journal::MAX_ACTIONS] {
                assert!(check_action_count(kind, n).is_ok());
            }
            let result = OperationJob::start_with_trash(
                OperationRequest {
                    source_ids: None,
                    kind,
                    archive: None,
                    sources: vec![source.clone(); journal::MAX_ACTIONS + 1],
                    destination: dest.clone(),
                },
                f.trash(),
            );
            assert_eq!(
                result.err().unwrap().to_string(),
                crate::tr::file_fixes::TOO_MANY.get()
            );
            assert_eq!(fs::read(&source).unwrap(), b"saved");
            assert_eq!(fs::read_dir(&dest).unwrap().count(), 0);
        }
    }

    #[test]
    fn manifest_budget_counts_the_root_and_pending_children() {
        let f = Fixture::new();
        let folder = f.directory("docs");
        let job = f.start(OperationKind::CreateDirectory, vec![], f.path("ready"));
        finished(&job);
        let message = crate::tr::file_fixes::TOO_MANY.get();
        let scan = || scan_limited(&folder, &job.shared, 3, message);
        fs::write(folder.join("first"), "a").unwrap();
        assert_eq!(scan().unwrap().len(), 2);
        fs::write(folder.join("second"), "b").unwrap();
        assert_eq!(scan().unwrap().len(), 3);
        fs::write(folder.join("third"), "c").unwrap();
        assert_eq!(scan().unwrap_err().to_string(), message);
    }

    #[test]
    fn cleanup_preserves_replaced_payloads_and_unrecognized_children() {
        for nested in [true, false] {
            let f = Fixture::new();
            let mut stage = Stage::new(&f.root.path).unwrap();
            let payload = stage.payload();
            stage.pending = Some(payload.clone());
            let item = if nested {
                fs::create_dir(&payload).unwrap();
                stage
                    .owned
                    .insert(payload.clone(), fingerprint(&payload).unwrap());
                fs::write(payload.join("foreign"), "keep").unwrap();
                let partial = payload.join("partial");
                fs::write(&partial, "ours").unwrap();
                stage
                    .owned
                    .insert(partial.clone(), fingerprint(&partial).unwrap());
                payload.join("item")
            } else {
                payload.clone()
            };
            fs::write(&item, "staged").unwrap();
            stage
                .owned
                .insert(item.clone(), fingerprint(&item).unwrap());
            fs::rename(&item, f.path("saved")).unwrap();
            fs::write(&item, "unrelated").unwrap();
            assert!(stage.check_owned(&item).is_err());
            drop(stage);
            assert_eq!(fs::read(&item).unwrap(), b"unrelated");
            assert_eq!(fs::read(f.path("saved")).unwrap(), b"staged");
            if nested {
                assert_eq!(fs::read(payload.join("foreign")).unwrap(), b"keep");
                assert!(!payload.join("partial").exists());
            }
        }
    }
}
