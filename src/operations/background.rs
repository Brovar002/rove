//! Network jobs use the same cancellation, pause gate and snapshots as F5.
use super::{OperationJob, OperationPhase, Pause, Shared};
use crate::sftp::{Sftp, sync};
use crate::tr;
use crate::transfers::RemoteCopy;
use std::io;
use std::sync::Arc;
use std::sync::atomic::Ordering;

impl OperationJob {
    pub(crate) fn transfer(client: Sftp, copy: Arc<RemoteCopy>) -> io::Result<Self> {
        Self::spawn(copy.sources.len(), move |shared| {
            shared.checkpoint();
            shared.check_cancelled()?;
            let label = if copy.upload {
                tr::remote::UPLOAD_TITLE
            } else {
                tr::remote::DOWNLOAD_TITLE
            };
            {
                let mut state = shared.lock();
                state.snapshot.status = tr::remote::MEASURING;
                state.snapshot.current_path = copy.sources.first().cloned();
            }
            let mut attempted = false;
            if client.can_reconnect() && !client.is_connected() {
                shared.lock().snapshot.status = tr::transfer_controls::RECONNECTING;
                client.reconnect(&copy.remote, &shared.cancelled)?;
                attempted = true;
            }
            loop {
                let result = client.transfer_with_verification(
                    &copy,
                    &shared.cancelled,
                    &shared.did_pause,
                    |done, total, skipped, completed| {
                        {
                            let mut state = shared.lock();
                            let s = &mut state.snapshot;
                            s.status = label;
                            s.phase = OperationPhase::Running;
                            s.completed_bytes = done;
                            s.total_bytes = total;
                            s.skipped_items = skipped;
                            s.completed_items = completed;
                            s.published_items = completed;
                            if let Some(path) = copy.sources.get(completed)
                                && s.current_path.as_ref() != Some(path)
                            {
                                s.current_path = Some(path.clone());
                            }
                        }
                        if completed < copy.sources.len() {
                            shared.checkpoint();
                        }
                    },
                    |done, total| {
                        {
                            let mut state = shared.lock();
                            let s = &mut state.snapshot;
                            s.status = tr::transport_fixes::VERIFYING;
                            s.completed_bytes = done;
                            s.total_bytes = total;
                        }
                        shared.checkpoint();
                    },
                );
                if result.is_ok() || !copy.has_partial() {
                    return result;
                }
                // An unconfirmed rename must be inspected by the user. Never
                // replay a batch, even if a later entry has a valid checkpoint.
                let unconfirmed = result.as_ref().is_err_and(|e| {
                    e.get_ref()
                        .is_some_and(|e| e.is::<crate::sftp::Unconfirmed>())
                });
                if attempted
                    || unconfirmed
                    || copy.sources.len() != 1
                    || shared.cancelled.load(Ordering::Acquire)
                    || !client.can_reconnect()
                    || client.is_connected()
                    || shared.lock().snapshot.published_items != 0
                {
                    shared.lock().snapshot.detail =
                        Some(tr::transfer_controls::PARTIAL.get().into());
                    return result;
                }
                attempted = true;
                shared.lock().snapshot.status = tr::transfer_controls::RECONNECTING;
                if let Err(e) = client.reconnect(&copy.remote, &shared.cancelled) {
                    shared.lock().snapshot.detail =
                        Some(tr::transfer_controls::PARTIAL.get().into());
                    return Err(e);
                }
                shared.checkpoint();
                shared.check_cancelled()?;
            }
        })
    }

    pub(crate) fn relay(
        from: Sftp,
        to: Sftp,
        plan: Arc<crate::sftp::relay::Plan>,
    ) -> io::Result<Self> {
        Self::spawn(plan.sources.len(), move |shared| {
            shared.checkpoint();
            shared.check_cancelled()?;
            for (client, folder) in [(&from, &plan.source), (&to, &plan.target)] {
                if !client.is_connected() {
                    shared.lock().snapshot.status = tr::transfer_controls::RECONNECTING;
                    client.reconnect(folder, &shared.cancelled)?;
                }
            }
            shared.lock().snapshot.status = tr::remote::MEASURING;
            plan.run(
                &from,
                &to,
                &shared.cancelled,
                &shared.did_pause,
                |published, done, total, skipped, verifying| {
                    {
                        let mut state = shared.lock();
                        let s = &mut state.snapshot;
                        s.status = if verifying {
                            tr::transport_fixes::VERIFYING
                        } else {
                            tr::transfer_controls::RELAY
                        };
                        s.phase = OperationPhase::Running;
                        s.completed_bytes = done;
                        s.total_bytes = total;
                        s.completed_items = published;
                        s.published_items = published;
                        s.skipped_items = skipped;
                        s.current_path = Some(plan.source.clone());
                    }
                    if published < plan.sources.len() {
                        shared.checkpoint();
                    }
                },
            )
        })
    }

    pub(crate) fn synchronize(plan: Arc<sync::Plan>, selected: Vec<bool>) -> io::Result<Self> {
        let count = selected.iter().filter(|item| **item).count();
        if count == 0 || selected.len() != plan.items.len() {
            return Err(io::Error::other(tr::common::SELECTION_REQUIRED.get()));
        }
        Self::spawn(count, move |shared| {
            shared.checkpoint();
            shared.check_cancelled()?;
            {
                let mut state = shared.lock();
                let s = &mut state.snapshot;
                s.status = tr::transfers::SYNC;
                s.current_path = Some(
                    if plan.upload {
                        &plan.remote
                    } else {
                        &plan.local
                    }
                    .clone(),
                );
            }
            let result = plan.apply(&selected, &shared.cancelled, |p| shared.sync_progress(p))?;
            let mut state = shared.lock();
            let s = &mut state.snapshot;
            s.completed_items = result.applied;
            s.published_items = result.applied;
            s.total_items = result.applied;
            s.completed_bytes = result.bytes;
            s.total_bytes = result.bytes;
            if let Some(path) = result.backup {
                s.detail = Some(tr::transfers::backup(&path.display()));
            }
            Ok(())
        })
    }
}

impl Shared {
    fn sync_progress(&self, progress: sync::Progress) {
        {
            let mut state = self.lock();
            let s = &mut state.snapshot;
            s.phase = OperationPhase::Running;
            s.completed_bytes = progress.bytes;
            s.total_bytes = progress.total;
            s.completed_items = progress.applied;
            if progress.phase == sync::Phase::Publish {
                self.pause.store(false, Ordering::Release);
                s.pause = Pause::Publishing;
                s.status = tr::remote::PUBLISHING;
                return;
            }
            if s.pause == Pause::Publishing {
                s.pause = Pause::Running;
            }
            if progress.phase == sync::Phase::Verify {
                s.status = tr::transport_fixes::VERIFYING;
                s.completed_bytes = progress.verified;
                s.total_bytes = progress.verify_total;
            } else {
                s.status = tr::transfers::SYNC;
            }
        }
        self.checkpoint();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::operations::{OperationKind, OperationRequest, OperationSnapshot};
    use crate::sftp::tests::Fixture;
    use crate::transfers::{RemoteCopy, Source};
    use std::fs;
    use std::os::unix::fs::MetadataExt;
    use std::sync::atomic::AtomicBool;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    fn wait(
        job: &OperationJob,
        predicate: impl Fn(&OperationSnapshot) -> bool,
    ) -> OperationSnapshot {
        let start = Instant::now();
        loop {
            let state = job.snapshot();
            if predicate(&state) {
                return state;
            }
            assert!(
                start.elapsed() < Duration::from_secs(8),
                "worker stalled: {state:?}"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn paused_worker_can_resume_or_cancel_without_losing_a_wakeup() {
        for cancel in [false, true] {
            let (send, recv) = mpsc::channel();
            let job = OperationJob::spawn(1, move |worker| {
                recv.recv_timeout(Duration::from_secs(4)).unwrap();
                worker.checkpoint();
                worker.check_cancelled()?;
                worker.lock().snapshot.completed_items = 1;
                Ok(())
            })
            .unwrap();
            job.toggle_pause();
            assert_eq!(job.snapshot().pause, Pause::Requested);
            send.send(()).unwrap();
            wait(&job, |s| s.pause == Pause::Paused);
            assert!(job.shared.did_pause.load(Ordering::Acquire));
            if cancel {
                job.cancel();
            } else {
                job.toggle_pause();
            }
            let state = wait(&job, |s| s.finished);
            assert_eq!(state.cancelled, cancel);
            assert_eq!(state.completed_items, usize::from(!cancel));
            assert!(state.errors.is_empty());
        }
    }

    #[test]
    fn publication_is_never_suspended_between_renames() {
        let (send, recv) = mpsc::channel();
        let job = OperationJob::spawn(1, move |worker| {
            worker.sync_progress(sync::Progress {
                phase: sync::Phase::Publish,
                ..Default::default()
            });
            recv.recv_timeout(Duration::from_secs(4)).unwrap();
            worker.checkpoint();
            worker.check_cancelled()
        })
        .unwrap();
        wait(&job, |s| s.pause == Pause::Publishing);
        job.toggle_pause();
        assert_eq!(job.snapshot().pause, Pause::Publishing);
        send.send(()).unwrap();
        assert!(wait(&job, |s| s.finished).errors.is_empty());
    }

    #[test]
    fn a_retried_copy_cannot_publish_a_replaced_source() {
        let fixture = Fixture::new();
        let source = fixture.0.join("local/notes");
        let target = fixture.0.join("dest");
        fs::write(&source, b"old").unwrap();
        let meta = source.symlink_metadata().unwrap();
        let ids = Arc::new(std::collections::HashMap::from([(
            source.clone(),
            (meta.dev(), meta.ino()),
        )]));
        fs::rename(&source, fixture.0.join("original")).unwrap();
        fs::write(&source, b"new").unwrap();
        let job = OperationJob::start(
            OperationRequest {
                source_ids: Some(ids),
                kind: OperationKind::Copy,
                archive: None,
                sources: vec![source],
                destination: target.clone(),
            },
            None,
        )
        .unwrap();
        assert!(!wait(&job, |s| s.finished).errors.is_empty());
        assert!(!target.join("notes").exists());
    }

    #[test]
    fn a_waiting_download_is_bound_to_the_selected_directory_and_listing() {
        for change_folder in [true, false] {
            let f = Fixture::new();
            let local = f.0.join("local");
            let remote = f.0.join("remote");
            let source = remote.join("report.txt");
            fs::write(&source, b"selected").unwrap();
            let client = f.session();
            let entry = client
                .list(&remote, &AtomicBool::new(false))
                .unwrap()
                .1
                .remove(0);
            let request = RemoteCopy {
                options: Default::default(),
                login: Default::default(),
                authority: "test.invalid".into(),
                upload: false,
                local_id: crate::operations::volume::identity(&local).unwrap(),
                local: local.clone(),
                remote,
                sources: vec![source.clone()],
                stamps: vec![Source {
                    id: None,
                    size: entry.size,
                    modified: entry.modified,
                    mode: entry.mode.map(|m| u32::from(m.get())),
                    directory: false,
                }],
            };
            if change_folder {
                fs::rename(&local, f.0.join("old")).unwrap();
                fs::create_dir(&local).unwrap();
            } else {
                fs::write(&source, b"different file").unwrap();
            }
            let job = OperationJob::transfer(client, Arc::new(request)).unwrap();
            let result = wait(&job, |s| s.finished);
            assert!(!result.errors.is_empty());
            assert_eq!(result.published_items, 0);
            assert!(!local.join("report.txt").exists());
        }
    }

    #[test]
    fn background_sync_preserves_backup_location_and_counts() {
        let f = Fixture::new();
        let local = f.0.join("local");
        let remote = f.0.join("remote");
        fs::write(local.join("config"), b"new").unwrap();
        fs::write(remote.join("config"), b"old").unwrap();
        let snapshot = sync::Snapshot::scan(
            f.session(),
            local,
            remote.clone(),
            false,
            &AtomicBool::new(false),
            |_| {},
        )
        .unwrap();
        let job = OperationJob::synchronize(Arc::new(snapshot.plan(true)), vec![true]).unwrap();
        let result = wait(&job, |s| s.finished);
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        assert_eq!((result.published_items, result.completed_bytes), (1, 3));
        assert!(result.detail.unwrap().contains(".rove-sync-backup-"));
        assert_eq!(fs::read(remote.join("config")).unwrap(), b"new");
    }
}
