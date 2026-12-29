//! A queue entry refers to one destination directory, even when its mount
//! point disappears and the same pathname becomes available again.
use super::*;
use crate::tr::operations as text;
use std::sync::mpsc;

pub(crate) type Id = (u64, u64);

pub(crate) fn identity(path: &Path) -> io::Result<Id> {
    let dir = fs::metadata(path)?;
    if !dir.is_dir() {
        return Err(invalid(text::FOLDER_REQUIRED.get()));
    }
    Ok((dir.dev(), dir.ino()))
}

pub(crate) fn folder(kind: OperationKind, destination: &Path) -> Option<&Path> {
    match kind {
        OperationKind::Trash => None,
        OperationKind::PackArchive(_) | OperationKind::CreateDirectory => destination.parent(),
        _ => Some(destination),
    }
}

// Use the identity from a successful panel listing when available. For a typed
// path waiting behind another job, start the lookup at enqueue time off the UI.
pub(crate) enum Expected {
    Listed(Id),
    // A recovered job must still match the selection shown after restart.
    Restored(Id, Arc<crate::transfers::local::Local>),
    Pending(mpsc::Receiver<io::Result<Id>>),
}

impl Expected {
    fn resolve(self, shared: &Shared) -> io::Result<Id> {
        match self {
            Self::Listed(id) | Self::Restored(id, _) => Ok(id),
            Self::Pending(receiver) => loop {
                shared.check_cancelled()?;
                match receiver.recv_timeout(std::time::Duration::from_millis(100)) {
                    Ok(id) => return id,
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(mpsc::RecvTimeoutError::Disconnected) => return Err(stale()),
                }
            },
        }
    }
}

fn stale() -> io::Error {
    io::Error::other(text::DESTINATION_REPLACED.get())
}

pub(super) struct Destination {
    pub(super) path: PathBuf,
    id: Id,
}

impl Destination {
    pub(super) fn open(
        path: &Path,
        expected: Option<Expected>,
        shared: &Shared,
    ) -> io::Result<Self> {
        let expected = expected.map(|e| e.resolve(shared)).transpose()?;
        let path = fs::canonicalize(path)?;
        let id = identity(&path)?;
        if expected.is_some_and(|known| id != known) {
            return Err(stale());
        }
        Ok(Self { path, id })
    }

    pub(super) fn device(&self) -> u64 {
        self.id.0
    }

    pub(super) fn pin(&self) -> io::Result<fs::File> {
        recovery::pinned_directory(&self.path, self.id)
    }

    pub(super) fn check(&self) -> io::Result<()> {
        let now = fingerprint(&self.path)?;
        if !now.is_directory() || self.id != (now.device, now.inode) {
            return Err(stale());
        }
        Ok(())
    }

    pub(super) fn check_stage(&self, stage: &Stage) -> io::Result<()> {
        self.check()?;
        if !fingerprint(&stage.path)?.same_object(&stage.identity) {
            return Err(stale());
        }
        Ok(())
    }

    pub(super) fn verify_copy(
        &self,
        target: &Path,
        stamp: &journal::Stamp,
        cancel: &AtomicBool,
    ) -> io::Result<()> {
        self.check()?;
        // Directory mtimes don't reflect edits inside a descendant. Compare
        // the staged tree digest, then recheck the mount after that traversal.
        stamp.check(target, cancel)?;
        self.check()
    }
}

// Only a move across volumes needs a second data pass. Never use a
// successful copy call or matching lengths as proof that the bytes match.
pub(super) fn compare_payload(source: &Source, target: &Path, shared: &Shared) -> io::Result<()> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let mismatch = || io::Error::other(text::COPY_UNVERIFIED.get());
    let open = |path: &Path| {
        fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
    };
    let mut left = vec![0; 128 * 1024];
    let mut right = vec![0; left.len()];
    for (relative, expected) in &source.manifest {
        shared.check_cancelled()?;
        let from = manifest_path(&source.path, relative);
        let to = manifest_path(target, relative);
        if fingerprint(&from)? != *expected {
            return Err(io::Error::other(text::COPY_SOURCE_CHANGED.get()));
        }
        if expected.is_directory() {
            if !fingerprint(&to)?.is_directory() {
                return Err(mismatch());
            }
        } else if expected.is_file() {
            let mut original = open(&from)?;
            let mut copy = open(&to)?;
            let copy_meta = copy.metadata()?;
            if !copy_meta.is_file()
                || copy_meta.len() != expected.size
                || Fingerprint::from_metadata(&original.metadata()?) != *expected
            {
                return Err(mismatch());
            }
            let mut remaining = expected.size;
            while remaining != 0 {
                shared.check_cancelled()?;
                let n = remaining.min(left.len() as u64) as usize;
                original.read_exact(&mut left[..n])?;
                copy.read_exact(&mut right[..n])?;
                if left[..n] != right[..n] {
                    return Err(mismatch());
                }
                remaining -= n as u64;
            }
        } else if fs::read_link(&from)? != fs::read_link(&to)? {
            return Err(mismatch());
        }
    }
    Ok(())
}

// Logical sizes are unreliable admission criteria for sparse files, clones
// and per-user quotas. Let the filesystem report allocation failures.
pub(super) fn storage_error(error: &io::Error) -> Option<&'static str> {
    match error.raw_os_error()? {
        libc::ENOSPC => Some(text::DISK_FULL.get()),
        libc::EDQUOT => Some(text::DISK_QUOTA.get()),
        libc::ENODEV | libc::ENXIO | libc::ENOTCONN | libc::ESTALE | libc::EIO => {
            Some(text::VOLUME_UNAVAILABLE.get())
        }
        _ => None,
    }
}

pub(super) fn describe(error: &io::Error) -> String {
    storage_error(error).map_or_else(|| error.to_string(), |hint| format!("{hint} ({error})"))
}

#[cfg(test)]
thread_local! {
    static COPY_FAILURE: std::cell::Cell<Option<(usize, i32)>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(super) fn after_copy() -> io::Result<()> {
    COPY_FAILURE.with(|fail| match fail.take() {
        Some((0, errno)) => Err(io::Error::from_raw_os_error(errno)),
        Some((left, errno)) => {
            fail.set(Some((left - 1, errno)));
            Ok(())
        }
        None => Ok(()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn state() -> Shared {
        Shared {
            state: Mutex::new(State {
                journal: journal::Batch::default(),
                archive_paths: None,
                snapshot: OperationSnapshot::undo_error(0),
                choice: None,
                error_count: 0,
                next_conflict: 0,
            }),
            wake: Condvar::new(),
            pause: AtomicBool::new(false),
            did_pause: AtomicBool::new(false),
            cancelled: AtomicBool::new(false),
        }
    }

    #[test]
    fn stress_prepare_many_sibling_files_preserves_input_order() {
        let fixture = Stage::fixture();
        let root = fixture.path.canonicalize().unwrap();
        let dest = root.join("destination");
        fs::create_dir(&dest).unwrap();
        let paths: Vec<_> = (0..4096)
            .map(|i| {
                let path = root.join(format!("report-{:04}", i * 103 % 4096));
                fs::write(&path, i.to_string()).unwrap();
                path
            })
            .collect();
        let shared = state();
        let input = paths.clone();
        let start = Instant::now();
        let prepared =
            prepare_sources(input, None, Some(&dest), &shared, OperationKind::Copy).unwrap();
        eprintln!("Prepared {} files in {:?}", paths.len(), start.elapsed());
        assert!(prepared.iter().map(|s| &s.path).eq(paths.iter()));
        assert!(fs::read_dir(dest).unwrap().next().is_none());
    }

    fn no_trash() -> TrashHandler {
        Arc::new(|_, _| panic!("the original must remain in place"))
    }

    fn request(root: &Path) -> OperationRequest {
        let destination = root.join("destination");
        fs::create_dir(&destination).unwrap();
        let sources = ["first", "second", "third"].map(|name| {
            let path = root.join(name);
            fs::write(&path, name).unwrap();
            path
        });
        OperationRequest {
            source_ids: None,
            kind: OperationKind::Copy,
            archive: None,
            sources: Vec::from(sources),
            destination,
        }
    }

    fn wait(job: &OperationJob, done: impl Fn(&OperationSnapshot) -> bool) -> OperationSnapshot {
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            let snapshot = job.snapshot();
            if done(&snapshot) {
                return snapshot;
            }
            assert!(Instant::now() < deadline, "{snapshot:?}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn allocation_and_device_errors_stop_the_batch_at_the_owned_partial_copy() {
        for (errno, message) in [
            (libc::ENOSPC, text::DISK_FULL),
            (libc::EDQUOT, text::DISK_QUOTA),
            (libc::ENXIO, text::VOLUME_UNAVAILABLE),
            (libc::EIO, text::VOLUME_UNAVAILABLE),
        ] {
            let root = Stage::fixture();
            let request = request(&root.path);
            let dest = request.destination.clone();
            let shared = state();
            COPY_FAILURE.with(|fail| fail.set(Some((1, errno))));
            let result =
                execute(request, None, &shared, &no_trash(), &Options::default()).unwrap_err();
            assert_eq!(storage_error(&result), Some(message.get()));
            assert!(describe(&result).contains(message.get()));
            assert_eq!(fs::read(dest.join("first")).unwrap(), b"first");
            assert_eq!(fs::read_dir(&dest).unwrap().count(), 1);
            for name in ["first", "second", "third"] {
                assert_eq!(fs::read(root.path.join(name)).unwrap(), name.as_bytes());
            }
            assert_eq!(shared.lock().journal.len(), 1);
        }
    }

    #[test]
    fn both_listed_and_typed_queued_destinations_detect_replacement() {
        let root = Stage::fixture();
        let request = request(&root.path);
        let id = identity(&request.destination).unwrap();
        let (sender, receiver) = mpsc::channel();
        sender.send(Ok(id)).unwrap();
        fs::rename(&request.destination, root.path.join("detached")).unwrap();
        fs::create_dir(&request.destination).unwrap();
        for expected in [Expected::Listed(id), Expected::Pending(receiver)] {
            assert!(
                execute(
                    request.clone(),
                    Some(expected),
                    &state(),
                    &no_trash(),
                    &Options::default()
                )
                .is_err()
            );
            assert_eq!(fs::read_dir(&request.destination).unwrap().count(), 0);
        }
    }

    #[test]
    fn replacing_a_folder_while_asking_does_not_authorize_its_successor() {
        let root = Stage::fixture();
        let request = request(&root.path);
        let dest = request.destination.clone();
        let detached = root.path.join("detached");
        fs::write(dest.join("first"), "old").unwrap();
        let job = OperationJob::start_with_trash(request, no_trash()).unwrap();
        wait(&job, |s| s.conflict.is_some());
        fs::rename(&dest, &detached).unwrap();
        fs::create_dir(&dest).unwrap();
        fs::write(dest.join("first"), "unrelated").unwrap();
        job.resolve(ConflictChoice::Replace);
        let result = wait(&job, |s| s.finished);
        assert!(
            result
                .errors
                .iter()
                .any(|e| e == text::CHECK_DESTINATION.get())
        );
        assert_eq!(fs::read(dest.join("first")).unwrap(), b"unrelated");
        assert_eq!(fs::read(detached.join("first")).unwrap(), b"old");
        assert_eq!(fs::read_dir(&dest).unwrap().count(), 1);
    }

    #[test]
    fn changing_mount_between_items_cannot_redirect_the_remaining_copies() {
        let root = Stage::fixture();
        let request = request(&root.path);
        let dest = request.destination.clone();
        let detached = root.path.join("detached");
        fs::write(dest.join("first"), "old").unwrap();
        let swap = dest.clone();
        let saved = detached.clone();
        let recycled = root.path.join("recycled");
        let trash: TrashHandler = Arc::new(move |backup, _| {
            fs::rename(backup, &recycled)?;
            fs::rename(&swap, &saved)?;
            fs::create_dir(&swap)?;
            Ok(Some(recycled.clone()))
        });
        let job = OperationJob::start_with_trash(request, trash).unwrap();
        wait(&job, |s| s.conflict.is_some());
        job.resolve(ConflictChoice::Replace);
        let result = wait(&job, |s| s.finished);
        assert!(!result.errors.is_empty());
        assert_eq!(fs::read(detached.join("first")).unwrap(), b"first");
        assert_eq!(fs::read_dir(&dest).unwrap().count(), 0);
        assert_eq!(fs::read(root.path.join("second")).unwrap(), b"second");
    }

    #[test]
    fn published_transfer_does_not_remove_unrelated_files_added_inside_the_stage() {
        let root = Stage::fixture();
        let mut request = request(&root.path);
        request.sources.truncate(1);
        let dest = request.destination.clone();
        let recycled = root.path.join("old");
        fs::write(dest.join("first"), "old").unwrap();
        let trash: TrashHandler = Arc::new(move |backup, _| {
            fs::rename(backup, &recycled)?;
            fs::write(backup.parent().unwrap().join("unrelated"), b"keep")?;
            Ok(Some(recycled.clone()))
        });
        let job = OperationJob::start_with_trash(request, trash).unwrap();
        wait(&job, |s| s.conflict.is_some());
        job.resolve(ConflictChoice::Replace);
        let result = wait(&job, |s| s.finished);
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        let dir = fs::read_dir(&dest)
            .unwrap()
            .flatten()
            .find(|e| e.path().is_dir())
            .unwrap();
        assert_eq!(
            fs::read(dir.path().join("previous/unrelated")).unwrap(),
            b"keep"
        );
        assert_eq!(fs::read(dest.join("first")).unwrap(), b"first");
    }

    #[test]
    fn cross_volume_finalization_preserves_source_on_loss_or_change_of_copy() {
        let root = Stage::fixture();
        let source_path = root.path.join("tree");
        let dest = root.path.join("destination");
        fs::create_dir(&dest).unwrap();
        fs::create_dir(&source_path).unwrap();
        fs::write(source_path.join("file"), b"original").unwrap();
        let shared = state();
        let source = prepare_sources(
            vec![source_path.clone()],
            None,
            Some(&dest),
            &shared,
            OperationKind::Copy,
        )
        .unwrap()
        .remove(0);
        let folder = Destination::open(&dest, None, &shared).unwrap();
        let target = dest.join("tree");
        copy_tree(&source, &target, &shared, &mut Manifest::new()).unwrap();
        let stamp = journal::Stamp::before_publish(&target, false, &shared.cancelled).unwrap();
        let verify = |proof| {
            assert!(
                finish_copied_move(&source, &target, &shared, &no_trash(), &folder, proof).is_err()
            );
            assert_eq!(fs::read(source_path.join("file")).unwrap(), b"original");
        };
        fs::rename(&target, dest.join("temporarily-missing")).unwrap();
        verify(&stamp);
        fs::rename(dest.join("temporarily-missing"), &target).unwrap();
        // Even a freshly captured stamp for the wrong bytes is not proof.
        fs::write(target.join("file"), b"modified").unwrap();
        let same_size = journal::Stamp::before_publish(&target, false, &shared.cancelled).unwrap();
        verify(&same_size);
        fs::write(target.join("file"), b"new contents").unwrap();
        verify(&stamp);
        fs::rename(&dest, root.path.join("unmounted")).unwrap();
        verify(&stamp);
        fs::create_dir(&dest).unwrap();
        fs::rename(root.path.join("unmounted/tree"), &target).unwrap();
        verify(&stamp);
    }
}
