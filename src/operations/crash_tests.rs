//! Exercise the real worker in a child that exits without running Drop.
//! No test changes this process's environment or uses the system Trash.
use super::recovery::{self, Item, Status};
use super::{ConflictChoice, OperationJob, OperationKind, OperationRequest};
use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const NAME: &str = "доклад 東京 7.txt";
const ORIGINAL: &[u8] = b"previous destination";
const INCOMING: &[u8] = b"new source";
const CHILD_KIND: &str = "ROVE_TEST_TRANSFER_CHILD";

struct Case(PathBuf);

impl Drop for Case {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Case {
    fn crash(kind: OperationKind, checkpoint: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "rove-crash-{}-{stamp}-{sequence}",
            std::process::id()
        ));
        fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
        let case = Self(root);
        for dir in ["home", "state", "tmp"] {
            fs::create_dir(case.0.join(dir)).unwrap();
        }
        let result = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "operations::crash_tests::transfer_child",
                "--ignored",
                "--nocapture",
            ])
            .env_clear()
            .current_dir(&case.0)
            .env("HOME", case.0.join("home"))
            .env("TMPDIR", case.0.join("tmp"))
            .env("ROVE_STATE_DIR", case.0.join("state"))
            .env("ROVE_TEST_CRASH_POINT", checkpoint)
            .env(
                CHILD_KIND,
                match kind {
                    OperationKind::Move => "move",
                    OperationKind::Copy => "copy",
                    _ => unreachable!(),
                },
            )
            .output()
            .unwrap();
        assert_eq!(
            result.status.code(),
            Some(73),
            "{kind:?} did not exit at {checkpoint}: {result:?}"
        );
        case
    }

    fn source(&self) -> PathBuf {
        self.0.join("source").join(NAME)
    }

    fn target(&self) -> PathBuf {
        self.0.join("destination").join(NAME)
    }

    fn items(&self) -> Vec<Item> {
        recovery::discover_in(&self.0.join("state/recovery")).unwrap()
    }

    fn item(&self, state: Status) -> Item {
        self.items()
            .into_iter()
            .find(|i| i.state == state && i.target == self.target())
            .unwrap_or_else(|| panic!("Missing {state:?} record for {:?}", self.target()))
    }

    fn assert_restored_once(&self, item: &Item, restored: &Path) {
        assert_eq!(fs::read(restored).unwrap(), ORIGINAL);
        assert!(!item.held.try_exists().unwrap());
        // A copy interrupted between renames may still have an incoming
        // payload. It must not be offered as a second original.
        assert!(!self.items().iter().any(|i| {
            i.target == item.target && matches!(i.state, Status::Recoverable | Status::Occupied)
        }));
        let names = || {
            let mut entries: Vec<_> = fs::read_dir(self.0.join("destination"))
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect();
            entries.sort();
            entries
        };
        let before = names();
        if let Ok(again) = recovery::restore(item) {
            assert_eq!(again, restored);
        }
        assert_eq!(names(), before);
        assert_eq!(fs::read(restored).unwrap(), ORIGINAL);
    }
}

// The parent invokes just this test. A blanket --include-ignored run has no
// child marker and therefore never starts an extra transfer.
#[test]
#[ignore = "spawned only by the recovery tests"]
fn transfer_child() {
    let Ok(kind) = std::env::var(CHILD_KIND) else {
        return;
    };
    let kind = match kind.as_str() {
        "move" => OperationKind::Move,
        "copy" => OperationKind::Copy,
        _ => panic!("unexpected child operation"),
    };
    let root = std::env::current_dir().unwrap();
    assert!(
        root.file_name()
            .unwrap()
            .as_encoded_bytes()
            .starts_with(b"rove-crash-")
    );
    assert_eq!(
        PathBuf::from(std::env::var_os("ROVE_STATE_DIR").unwrap()),
        root.join("state")
    );
    let partial = std::env::var("ROVE_TEST_CRASH_POINT").unwrap() == "copy_started";
    let destination = root.join("destination");
    fs::create_dir(&destination).unwrap();
    fs::create_dir(root.join("source")).unwrap();
    let source = root.join("source").join(NAME);
    if partial {
        fs::create_dir(&source).unwrap();
        fs::write(source.join("a"), INCOMING).unwrap();
        fs::write(source.join("b"), b"last").unwrap();
    } else {
        fs::write(&source, INCOMING).unwrap();
        fs::write(destination.join(NAME), ORIGINAL).unwrap();
    }
    let source_ids = (kind == OperationKind::Move).then(|| {
        let stat = fs::symlink_metadata(&source).unwrap();
        Arc::new(HashMap::from([(source.clone(), (stat.dev(), stat.ino()))]))
    });
    let job = OperationJob::start_with_trash(
        OperationRequest {
            source_ids,
            kind,
            archive: None,
            sources: vec![source],
            destination,
        },
        Arc::new(|_, _| panic!("worker passed the crash point and reached Trash")),
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let snapshot = job.snapshot();
        assert!(
            !snapshot.finished && Instant::now() < deadline,
            "{snapshot:?}"
        );
        if let Some(conflict) = snapshot.conflict {
            assert!(!partial);
            job.resolve_conflict(conflict.id, ConflictChoice::Replace);
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn crash_between_renames_restores_only_the_previous_destination() {
    for kind in [OperationKind::Copy, OperationKind::Move] {
        let case = Case::crash(kind, "backed_up");
        let item = case.item(Status::Recoverable);
        assert_eq!(fs::read(&item.held).unwrap(), ORIGINAL);
        assert!(!case.target().try_exists().unwrap());
        assert_eq!(fs::read(case.source()).unwrap(), INCOMING);
        let restored = recovery::restore(&item).unwrap();
        assert_eq!(restored, case.target());
        case.assert_restored_once(&item, &restored);
        assert_eq!(fs::read(case.source()).unwrap(), INCOMING);
    }
}

#[test]
fn crash_after_publication_keeps_the_new_file_and_uses_a_free_sibling() {
    for kind in [OperationKind::Copy, OperationKind::Move] {
        let case = Case::crash(kind, "published");
        let existing = case.target().with_file_name("доклад 東京 7 (2).txt");
        fs::write(&existing, b"unrelated").unwrap();
        let item = case.item(Status::Occupied);
        assert_eq!(fs::read(&item.held).unwrap(), ORIGINAL);
        assert_eq!(fs::read(case.target()).unwrap(), INCOMING);
        let restored = recovery::restore(&item).unwrap();
        assert_eq!(
            restored,
            case.target().with_file_name("доклад 東京 7 (3).txt")
        );
        case.assert_restored_once(&item, &restored);
        assert_eq!(fs::read(case.target()).unwrap(), INCOMING);
        assert_eq!(fs::read(existing).unwrap(), b"unrelated");
        if kind == OperationKind::Move {
            assert!(!case.source().try_exists().unwrap());
        } else {
            assert_eq!(fs::read(case.source()).unwrap(), INCOMING);
        }
    }
}

#[test]
fn recovery_never_overwrites_a_destination_recreated_after_discovery() {
    let case = Case::crash(OperationKind::Move, "backed_up");
    let stale = case.item(Status::Recoverable);
    fs::write(case.target(), b"someone else's edit").unwrap();
    let occupied = case.item(Status::Occupied);
    // A stale request may fail safely or pick a free sibling itself.
    let restored = recovery::restore(&stale)
        .or_else(|_| recovery::restore(&occupied))
        .unwrap();
    assert_eq!(
        restored,
        case.target().with_file_name("доклад 東京 7 (2).txt")
    );
    case.assert_restored_once(&occupied, &restored);
    assert_eq!(fs::read(case.target()).unwrap(), b"someone else's edit");
    assert_eq!(fs::read(case.source()).unwrap(), INCOMING);
}

#[test]
fn changed_backup_cannot_be_restored_even_with_a_stale_record() {
    let case = Case::crash(OperationKind::Move, "backed_up");
    let stale = case.item(Status::Recoverable);
    let saved = case.0.join("saved-original");
    fs::rename(&stale.held, &saved).unwrap();
    fs::write(&stale.held, b"unrelated replacement").unwrap();
    assert!(recovery::restore(&stale).is_err());
    let changed = case.item(Status::Changed);
    assert!(recovery::restore(&changed).is_err());
    assert_eq!(fs::read(saved).unwrap(), ORIGINAL);
    assert_eq!(fs::read(&stale.held).unwrap(), b"unrelated replacement");
    assert!(!case.target().try_exists().unwrap());
    assert_eq!(fs::read(case.source()).unwrap(), INCOMING);
}

#[test]
fn temporarily_missing_destination_keeps_the_recovery_record() {
    let case = Case::crash(OperationKind::Move, "backed_up");
    let destination = case.0.join("destination");
    let offline = case.0.join("offline");
    fs::rename(&destination, &offline).unwrap();
    let item = case.item(Status::Offline);
    assert!(recovery::restore(&item).is_err());
    assert!(!destination.try_exists().unwrap());
    fs::rename(offline, destination).unwrap();
    let available = case.item(Status::Recoverable);
    assert_eq!(fs::read(available.held).unwrap(), ORIGINAL);
    assert_eq!(fs::read(case.source()).unwrap(), INCOMING);
}

#[test]
fn interrupted_copy_never_publishes_or_restarts_a_partial_tree() {
    let case = Case::crash(OperationKind::Copy, "copy_started");
    let item = case.item(Status::Partial);
    assert!(recovery::restore(&item).is_err());
    assert_eq!(case.item(Status::Partial).held, item.held);
    assert_eq!(fs::read(item.held.join("a")).unwrap(), INCOMING);
    assert!(!item.held.join("b").try_exists().unwrap());
    assert!(!case.target().try_exists().unwrap());
    assert_eq!(fs::read(case.source().join("a")).unwrap(), INCOMING);
    assert_eq!(fs::read(case.source().join("b")).unwrap(), b"last");
}

#[test]
fn discovery_preserves_the_record_if_a_backup_was_renamed_inside_the_stage() {
    let case = Case::crash(OperationKind::Move, "backed_up");
    let stale = case.item(Status::Recoverable);
    let renamed = stale.held.with_file_name("renamed");
    fs::rename(&stale.held, &renamed).unwrap();
    assert!(recovery::restore(&stale).is_err());
    let changed = case.item(Status::Changed);
    assert!(recovery::restore(&changed).is_err());
    assert_eq!(fs::read(&renamed).unwrap(), ORIGINAL);
    fs::rename(&renamed, &stale.held).unwrap();
    let item = case.item(Status::Recoverable);
    assert_eq!(recovery::restore(&item).unwrap(), case.target());
}
