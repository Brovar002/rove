//! Two independent OpenSSH SFTP protocol processes over anonymous pipes.
//! No login, network, SSH daemon or external test data is involved.
use super::*;
use crate::{
    remote::RemoteTab,
    sftp::{CHUNK, tests::Fixture},
};
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    sync::Barrier,
};

static GO: AtomicBool = AtomicBool::new(false);

fn panel(client: &Sftp, path: &Path, authority: &str) -> Tab {
    let (dir, entries) = client.list(path, &GO).unwrap();
    let mut tab = Tab::new(1, path.to_owned());
    RemoteTab::install(&mut tab, client.clone(), authority.into(), Login::Keys, dir);
    tab.replace_entries(entries);
    tab
}

struct Pair {
    input: Sftp,
    output: Sftp,
    source: PathBuf,
    target: PathBuf,
    _fixture: Fixture,
}

impl Pair {
    fn new() -> Self {
        let f = Fixture::new();
        Self {
            input: f.session(),
            output: f.session(),
            source: f.0.join("remote"),
            target: f.0.join("dest"),
            _fixture: f,
        }
    }
    fn plan(&self, names: &[&str]) -> Plan {
        Plan::prepare(
            &panel(&self.input, &self.source, "alice@one"),
            &panel(&self.output, &self.target, "bob@two"),
            names.iter().map(|name| self.source.join(name)).collect(),
        )
        .unwrap()
    }
    fn run(&self, plan: &Plan) -> io::Result<()> {
        plan.run(
            &self.input,
            &self.output,
            &GO,
            &AtomicBool::new(false),
            |_, _, _, _, _| {},
        )
    }
    fn stage(&self) -> Option<PathBuf> {
        fs::read_dir(&self.target)
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| reserved(p))
    }
}

#[test]
fn streams_and_verifies_nested_files_and_counts_only_published_roots() {
    let pair = Pair::new();
    let folder = pair.source.join("Файлы");
    fs::create_dir_all(folder.join("empty")).unwrap();
    let data: Vec<_> = (0..CHUNK * 2 + 37).map(|i| (i % 251) as u8).collect();
    let file = folder.join("λ");
    fs::write(&file, &data).unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(pair.source.join("zero"), []).unwrap();
    let plan = pair.plan(&["Файлы", "zero"]);
    let mut last = (0, 0, 0, 0);
    let mut verified = 0;
    let mut chunks = 0;
    let size = data.len() as u64;
    plan.run(
        &pair.input,
        &pair.output,
        &GO,
        &AtomicBool::new(false),
        |items, done, total, skipped, checking| {
            assert!(done <= total);
            if checking {
                verified = verified.max(done);
            } else {
                if done != last.1 {
                    chunks += 1;
                }
                last = (items, done, total, skipped);
            }
            if items == 0 {
                assert!(!pair.target.join("Файлы").exists());
            }
        },
    )
    .unwrap();
    assert_eq!(last, (2, size, size, 0));
    assert!(chunks >= 3);
    assert_eq!(verified, 2 * size);
    assert!(pair.target.join("Файлы/empty").is_dir());
    let copy = pair.target.join("Файлы/λ");
    assert_eq!(fs::read(&copy).unwrap(), data);
    assert_eq!(fs::read(&file).unwrap(), data);
    assert_eq!(
        fs::metadata(copy).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert!(fs::read(pair.target.join("zero")).unwrap().is_empty());
    assert!(pair.stage().is_none());
}

#[test]
fn masks_filter_the_tree_before_collision_checks_and_progress() {
    let pair = Pair::new();
    fs::create_dir_all(pair.source.join("dir/tmp")).unwrap();
    for file in ["dir/tmp/a.rs", "dir/keep.RS", "dir/skip.md", "log.txt"] {
        fs::write(pair.source.join(file), b"abc").unwrap();
    }
    fs::write(pair.target.join("log.txt"), b"keep").unwrap();
    let mut plan = pair.plan(&["dir", "log.txt"]);
    plan.options = Options::new("*.rs", "tmp", false, false).unwrap();
    let mut last = None;
    plan.run(
        &pair.input,
        &pair.output,
        &GO,
        &AtomicBool::new(false),
        |n, b, total, s, checking| {
            if !checking {
                last = Some((n, b, total, s));
            }
        },
    )
    .unwrap();
    assert_eq!(last, Some((1, 3, 3, 3)));
    assert_eq!(fs::read(pair.target.join("dir/keep.RS")).unwrap(), b"abc");
    assert_eq!(fs::read_dir(pair.target.join("dir")).unwrap().count(), 1);
    assert_eq!(fs::read(pair.target.join("log.txt")).unwrap(), b"keep");
}

#[test]
fn conflicts_abort_the_whole_preflight_and_skip_requires_equal_bytes() {
    let pair = Pair::new();
    for name in ["a", "b"] {
        fs::write(pair.source.join(name), b"copy").unwrap();
    }
    let dest = pair.target.join("b");
    fs::write(&dest, b"keep").unwrap();
    let mut plan = pair.plan(&["a", "b"]);
    plan.options.skip_identical = true;
    assert_eq!(
        pair.run(&plan).unwrap_err().kind(),
        io::ErrorKind::AlreadyExists
    );
    assert!(!pair.target.join("a").exists());
    assert_eq!(fs::read(&dest).unwrap(), b"keep");
    fs::write(dest, b"copy").unwrap();
    let mut last = None;
    plan.run(
        &pair.input,
        &pair.output,
        &GO,
        &AtomicBool::new(false),
        |count, done, total, skipped, checking| {
            if !checking {
                last = Some((count, done, total, skipped));
            }
        },
    )
    .unwrap();
    assert_eq!(last, Some((1, 4, 4, 1)));
    assert_eq!(fs::read(pair.target.join("a")).unwrap(), b"copy");
    assert!(pair.stage().is_none());
}

#[test]
fn stale_rows_links_and_nested_destinations_are_rejected() {
    let pair = Pair::new();
    let dir = pair.source.join("folder");
    let file = pair.source.join("file");
    fs::create_dir(&dir).unwrap();
    fs::write(&file, b"data").unwrap();
    symlink(&file, dir.join("nested")).unwrap();
    symlink(&file, pair.source.join("link")).unwrap();
    let source = panel(&pair.input, &pair.source, "alice@one");
    let child = panel(&pair.output, &dir, "alice@one");
    let dest = panel(&pair.output, &pair.target, "bob@two");
    assert!(Plan::prepare(&source, &child, vec![dir]).is_err());
    assert!(Plan::prepare(&source, &dest, vec![pair.source.join("link")]).is_err());
    assert!(Plan::prepare(&source, &dest, vec![file.clone(), file.clone()]).is_err());
    assert!(Plan::prepare(&source, &dest, vec![pair.source.join("unknown")]).is_err());
    assert!(pair.run(&pair.plan(&["folder"])).is_err());
    let mut plan = pair.plan(&["file"]);
    plan.options.skip_identical = true;
    symlink(&file, pair.target.join("file")).unwrap();
    assert_eq!(
        pair.run(&plan).unwrap_err().kind(),
        io::ErrorKind::AlreadyExists
    );
    assert!(pair.target.join("file").is_symlink());
    fs::remove_file(pair.target.join("file")).unwrap();
    fs::write(file, b"replacement").unwrap();
    assert!(pair.run(&plan).is_err());
    assert_eq!(fs::read_dir(&pair.target).unwrap().count(), 0);
}

#[test]
fn cancelling_a_partial_file_preserves_published_items_and_both_sources() {
    let pair = Pair::new();
    fs::write(pair.source.join("a"), b"first").unwrap();
    let data = vec![42; CHUNK * 2];
    fs::write(pair.source.join("b"), &data).unwrap();
    let cancel = AtomicBool::new(false);
    let error = pair
        .plan(&["a", "b"])
        .run(
            &pair.input,
            &pair.output,
            &cancel,
            &AtomicBool::new(false),
            |items, done, _, _, checking| {
                if items == 1 && done > 5 && !checking {
                    cancel.store(true, Ordering::Release);
                }
            },
        )
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Interrupted);
    assert_eq!(fs::read(pair.target.join("a")).unwrap(), b"first");
    assert!(!pair.target.join("b").exists());
    assert_eq!(fs::read(pair.source.join("a")).unwrap(), b"first");
    assert_eq!(fs::read(pair.source.join("b")).unwrap(), data);
    assert!(pair.stage().is_none());
    assert!(pair.input.is_connected() && pair.output.is_connected());
}

fn replace_preserving_stamp(path: &Path) {
    let mtime = fs::metadata(path).unwrap().modified().unwrap();
    fs::write(path, b"edit").unwrap();
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(mtime)
        .unwrap();
}

#[test]
fn verification_checks_both_ends_even_with_identical_size_and_mtime() {
    for source_changed in [true, false] {
        let pair = Pair::new();
        let file = pair.source.join("file");
        fs::write(&file, b"data").unwrap();
        let mut edited = false;
        let result = pair.plan(&["file"]).run(
            &pair.input,
            &pair.output,
            &GO,
            &AtomicBool::new(false),
            |_, _, _, _, checking| {
                if checking && !edited {
                    let path = if source_changed {
                        file.clone()
                    } else {
                        pair.stage().unwrap().join("item")
                    };
                    replace_preserving_stamp(&path);
                    edited = true;
                }
            },
        );
        assert!(edited && result.is_err());
        assert!(!pair.target.join("file").exists());
        if source_changed {
            assert!(pair.stage().is_none());
        } else {
            assert_eq!(
                fs::read(pair.stage().unwrap().join("item")).unwrap(),
                b"edit"
            );
        }
    }
}

#[test]
fn pause_at_the_end_of_verification_requires_a_fresh_read() {
    let pair = Pair::new();
    let file = pair.source.join("file");
    fs::write(&file, b"data").unwrap();
    let paused = AtomicBool::new(false);
    let mut edited = false;
    let result = pair.plan(&["file"]).run(
        &pair.input,
        &pair.output,
        &GO,
        &paused,
        |_, done, total, _, checking| {
            if checking && done == total && !edited {
                replace_preserving_stamp(&file);
                paused.store(true, Ordering::Release);
                edited = true;
            }
        },
    );
    assert!(edited && result.is_err());
    assert!(pair.stage().is_none());
    assert!(!pair.target.join("file").exists());
}

#[test]
fn a_new_destination_during_verification_is_never_overwritten() {
    let pair = Pair::new();
    fs::write(pair.source.join("file"), b"copy").unwrap();
    let dest = pair.target.join("file");
    let result = pair.plan(&["file"]).run(
        &pair.input,
        &pair.output,
        &GO,
        &AtomicBool::new(false),
        |_, _, _, _, checking| {
            if checking && !dest.exists() {
                fs::write(&dest, b"keep").unwrap();
            }
        },
    );
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(fs::read(dest).unwrap(), b"keep");
    assert!(pair.stage().is_none());
}

#[test]
fn cloned_handles_are_refused_and_opposite_copies_acquire_locks_in_one_order() {
    let pair = Pair::new();
    fs::write(pair.source.join("a"), b"left").unwrap();
    fs::write(pair.target.join("b"), b"right").unwrap();
    let forward = pair.plan(&["a"]);
    let reverse = Plan::prepare(
        &panel(&pair.output, &pair.target, "bob@two"),
        &panel(&pair.input, &pair.source, "alice@one"),
        vec![pair.target.join("b")],
    )
    .unwrap();
    assert!(
        forward
            .run(
                &pair.input,
                &pair.input.clone(),
                &GO,
                &AtomicBool::new(false),
                |_, _, _, _, _| {}
            )
            .is_err()
    );
    let gate = Barrier::new(2);
    std::thread::scope(|scope| {
        for (plan, source, target) in [
            (&forward, &pair.input, &pair.output),
            (&reverse, &pair.output, &pair.input),
        ] {
            let gate = &gate;
            scope.spawn(move || {
                gate.wait();
                plan.run(
                    source,
                    target,
                    &GO,
                    &AtomicBool::new(false),
                    |_, _, _, _, _| {},
                )
                .unwrap();
            });
        }
    });
    assert_eq!(fs::read(pair.target.join("a")).unwrap(), b"left");
    assert_eq!(fs::read(pair.source.join("b")).unwrap(), b"right");
}

#[test]
fn manager_reserves_both_sessions_and_retries_only_before_publication() {
    use crate::{
        operations::OperationSnapshot,
        transfers::{Manager, Retry, Work},
    };
    let pair = Pair::new();
    fs::write(pair.source.join("file"), b"data").unwrap();
    let plan = Arc::new(pair.plan(&["file"]));
    let mut manager = Manager::default();
    for published in [0, 1] {
        let pending = manager.add(Work::Relay(
            pair.input.clone(),
            pair.output.clone(),
            plan.clone(),
        ));
        manager.begin(pending);
        assert!(manager.session_busy(&pair.input));
        assert!(manager.session_busy(&pair.output));
        assert!(manager.write_conflict(&plan.from, &pair.source.join("child")));
        assert!(manager.write_conflict(&plan.to, &pair.target));
        assert!(manager.write_conflict(&plan.to, pair.target.parent().unwrap()));
        assert!(!manager.write_conflict(&plan.from, &pair.target));
        assert!(!manager.write_conflict(&plan.to, &pair.source));
        let mut snapshot = OperationSnapshot::start_error();
        snapshot.errors.push("fixture".to_owned());
        snapshot.published_items = published;
        manager.finish(&snapshot);
        assert!(!manager.session_busy(&pair.input));
        assert!(!manager.session_busy(&pair.output));
        assert!(!manager.write_conflict(&plan.from, &pair.source));
        assert!(!manager.write_conflict(&plan.to, &pair.target));
        // Retry keeps only the immutable request, not the live transports.
        assert_eq!(Arc::strong_count(&pair.input.0), 1);
        assert_eq!(Arc::strong_count(&pair.output.0), 1);
        let retry = manager.recent.front().unwrap().retry.as_ref();
        if published == 0 {
            assert!(matches!(retry,Some(Retry::Relay(saved)) if Arc::ptr_eq(saved,&plan)));
        } else {
            assert!(retry.is_none());
        }
    }
}

#[test]
fn background_relay_can_cancel_or_resume_from_a_real_pause() {
    use crate::operations::{OperationJob, OperationSnapshot, Pause};
    use std::time::{Duration, Instant};
    let pair = Pair::new();
    let data = vec![42; CHUNK + 37];
    fs::write(pair.source.join("file"), &data).unwrap();
    let plan = Arc::new(pair.plan(&["file"]));
    for cancel in [true, false] {
        // Hold one session until the pause request is visible to the worker.
        // This is deterministic even for an in-memory local server.
        let guard = pair.output.lock(&GO).unwrap();
        let job =
            OperationJob::relay(pair.input.clone(), pair.output.clone(), plan.clone()).unwrap();
        job.toggle_pause();
        drop(guard);
        let wait = |ready: fn(&OperationSnapshot) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(12);
            loop {
                let snapshot = job.snapshot();
                if ready(&snapshot) {
                    break snapshot;
                }
                assert!(
                    !snapshot.finished && Instant::now() < deadline,
                    "unexpected worker state: {snapshot:?}"
                );
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        let paused = wait(|s| s.pause == Pause::Paused);
        assert_eq!(paused.published_items, 0);
        assert!(!pair.target.join("file").exists());
        if cancel {
            job.cancel();
        } else {
            job.toggle_pause();
        }
        let result = wait(|s| s.finished);
        assert!(result.errors.is_empty(), "{result:?}");
        assert_eq!(result.cancelled, cancel);
        assert_eq!(result.published_items, usize::from(!cancel));
        assert_eq!(result.moved_items, 0);
        assert_eq!(fs::read(pair.source.join("file")).unwrap(), data);
        assert!(pair.stage().is_none());
        if cancel {
            assert!(!pair.target.join("file").exists());
        } else {
            assert_eq!(fs::read(pair.target.join("file")).unwrap(), data);
            assert_eq!(result.completed_bytes, data.len() as u64);
            assert_eq!(result.total_bytes, result.completed_bytes);
        }
    }
}

#[test]
fn losing_either_channel_never_publishes_or_erases_an_unconfirmed_write() {
    for lost_input in [true, false] {
        let pair = Pair::new();
        let data = vec![42; CHUNK * 2 + 37];
        fs::write(pair.source.join("file"), &data).unwrap();
        let plan = pair.plan(&["file"]);
        let lost = if lost_input {
            &pair.input
        } else {
            &pair.output
        };
        lost.lock(&GO).unwrap().disconnect_after_data = true;
        let error = pair.run(&plan).unwrap_err();
        assert!(!lost.is_connected());
        assert_eq!(fs::read(pair.source.join("file")).unwrap(), data);
        assert!(!pair.target.join("file").exists());
        if lost_input {
            // The destination is still reachable and its receipt can be checked.
            assert!(pair.stage().is_none());
        } else {
            // Never guess that an unreachable server accepted or discarded the write.
            let stage = pair.stage().unwrap();
            assert!(error.to_string().contains(&stage.display().to_string()));
            let partial = fs::read(stage.join("item")).unwrap();
            assert!(
                !partial.is_empty() && partial.len() < data.len() && data.starts_with(&partial)
            );
        }
    }
}
