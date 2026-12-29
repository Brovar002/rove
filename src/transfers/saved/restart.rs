//! Exercise the real queue and transfer worker through a hard process exit.
//! The child uses only the fixture's state, staging and destination folders.
use super::{
    Command, Event, Manager, OperationKind, OperationRequest, Options, Queue, Review, Work, volume,
};
use crate::{
    everyday::QueuedOperation,
    operations::{OperationJob, recovery},
    sftp::tests::Fixture,
};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::{Duration, Instant};

const FILE: &str = "файл 1.bin";
const LATER: &str = "later.bin";

fn child(root: &Path, phase: &str) {
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "transfers::saved::restart::queue_child",
            "--ignored",
            "--nocapture",
        ])
        .env_clear()
        .current_dir(root)
        .env("HOME", root.join("home"))
        .env("TMPDIR", root.join("tmp"))
        .env("ROVE_STATE_DIR", root.join("state"))
        .env("ROVE_TEST_TRANSFER_CHILD", "queue")
        .env("ROVE_TEST_CRASH_POINT", phase)
        .output()
        .unwrap();
    let code = if phase == "resumable_block" { 73 } else { 0 };
    assert_eq!(output.status.code(), Some(code), "{phase}: {output:?}");
}

#[test]
fn restart_continues_the_registered_prefix_and_leaves_waiting_work_dormant() {
    let fixture = Fixture::new();
    let root = &fixture.0;
    for dir in ["home", "state", "tmp"] {
        fs::create_dir(root.join(dir)).unwrap();
    }
    fs::write(root.join("local").join(FILE), vec![13; 800_000]).unwrap();
    fs::write(root.join("local").join(LATER), b"waiting").unwrap();
    child(root, "resumable_block");
    let records = root.join("state/recovery");
    let partial = recovery::discover_in(&records).unwrap();
    assert_eq!(partial.len(), 1);
    assert_eq!(partial[0].state, recovery::Status::Partial);
    let held = fs::metadata(&partial[0].held).unwrap();
    assert!((1..800_000).contains(&held.len()));
    let final_path = root.join("dest").join(FILE);
    assert!(!final_path.exists());

    child(root, "resume");
    assert_eq!(fs::metadata(&final_path).unwrap().ino(), held.ino());
    assert_eq!(
        fs::read(&final_path).unwrap(),
        fs::read(root.join("local").join(FILE)).unwrap()
    );
    assert!(recovery::discover_in(&records).unwrap().is_empty());

    child(root, "check_waiting");
    assert!(!root.join("dest").join(LATER).exists());
    assert_eq!(fs::read_dir(root.join("dest")).unwrap().count(), 1);
}

fn receive<T>(events: &async_channel::Receiver<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match events.try_recv() {
            Ok(event) => return event,
            Err(async_channel::TryRecvError::Empty) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(2))
            }
            Err(error) => panic!("missing queue event: {error}"),
        }
    }
}

fn copy(root: &Path, name: &str) -> Work {
    let source = root.join("local").join(name);
    let destination = root.join("dest");
    let meta = source.symlink_metadata().unwrap();
    let ids = std::collections::HashMap::from([(source.clone(), (meta.dev(), meta.ino()))]);
    Work::Local(QueuedOperation {
        cut: None,
        options: Options::new("*.bin; *.dat", "*.tmp", false, true).unwrap(),
        expected: Some(volume::Expected::Listed(
            volume::identity(&destination).unwrap(),
        )),
        request: OperationRequest {
            sources: vec![source],
            source_ids: Some(ids.into()),
            destination,
            kind: OperationKind::Copy,
            archive: None,
        },
    })
}

#[test]
#[ignore = "spawned only by the queue restart test"]
fn queue_child() {
    if std::env::var("ROVE_TEST_TRANSFER_CHILD").as_deref() != Ok("queue") {
        return;
    }
    let phase = std::env::var("ROVE_TEST_CRASH_POINT").unwrap();
    let root = std::env::current_dir().unwrap();
    assert_eq!(
        crate::platform::paths::state_directory(),
        root.join("state")
    );
    let (queue, events) = Queue::open(root.join("state/transfers")).unwrap();
    let mut manager = Manager {
        saved: queue,
        ..Default::default()
    };
    let loaded = receive(&events);
    assert!(matches!(loaded, Event::Loaded(_)));
    manager.event(loaded);
    let rows = &manager.saved.rows;
    let pending = match phase.as_str() {
        "resumable_block" => {
            assert!(rows.is_empty());
            let first = manager.admit(None, copy(&root, FILE));
            let _waiting = manager.admit(None, copy(&root, LATER));
            first
        }
        "resume" => {
            assert_eq!(rows.len(), 2);
            assert!(rows[0].started());
            assert!(!rows[1].started());
            assert!(rows[1].summary.source.ends_with(LATER));
            assert!(manager.active.is_none());
            assert!(!root.join("dest").join(FILE).exists());
            let Review::Local(request, guard, options) = rows[0].review().unwrap() else {
                panic!("expected a local copy")
            };
            assert_eq!(request.sources, [root.join("local").join(FILE)]);
            assert_eq!(options.patterns(), ("*.bin; *.dat", "*.tmp"));
            assert!(options.resume && options.skip_identical);
            manager.admit(
                Some(guard.key),
                Work::Local(QueuedOperation {
                    cut: None,
                    expected: Some(guard.expected()),
                    request,
                    options,
                }),
            )
        }
        "check_waiting" => {
            assert_eq!(rows.len(), 1);
            assert!(!rows[0].started());
            assert!(rows[0].summary.source.ends_with(LATER));
            assert!(manager.active.is_none());
            return;
        }
        _ => panic!("invalid queue test phase"),
    };
    let id = pending.summary.id;
    assert!(!manager.saved.ready(id));
    assert!(manager.event(receive(&events)));
    assert!(manager.saved.ready(id));
    let Work::Local(job) = manager.begin(pending) else {
        unreachable!()
    };
    let worker = OperationJob::start_with_options(job.request, job.expected, job.options).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let snapshot = worker.snapshot();
        if snapshot.finished {
            assert_eq!(phase, "resume");
            assert!(snapshot.errors.is_empty(), "{snapshot:?}");
            assert_eq!(snapshot.published_items, 1);
            manager.saved.finish(id, &snapshot, false);
            manager.finish(&snapshot);
            break;
        }
        assert!(
            Instant::now() < deadline && snapshot.conflict.is_none(),
            "{snapshot:?}"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    let (done, wait) = async_channel::bounded(1);
    assert!(manager.saved.send(Command::Stop(None, done)));
    receive(&wait);
}
