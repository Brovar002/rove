use super::*;
use crate::{everyday::QueuedOperation, sftp::tests::Fixture};
use std::fs;
use std::time::{Duration, Instant};

fn receive<T>(events: &Receiver<T>) -> T {
    let start = Instant::now();
    loop {
        if let Ok(value) = events.try_recv() {
            return value;
        }
        assert!(
            start.elapsed() < Duration::from_secs(8),
            "transfer log stalled"
        );
        std::thread::sleep(Duration::from_millis(3));
    }
}

fn open(f: &Fixture) -> (Manager, Receiver<Event>) {
    let (saved, events) = Queue::open(f.0.join("queue")).unwrap();
    let mut m = Manager {
        saved,
        ..Default::default()
    };
    m.event(receive(&events));
    (m, events)
}

fn close(mut m: Manager) {
    let (done, wait) = async_channel::bounded(1);
    assert!(m.saved.send(Command::Stop(None, done)));
    receive(&wait);
}

fn work(f: &Fixture, name: &str) -> Work {
    use std::os::unix::fs::MetadataExt;
    let source = f.0.join("local").join(name);
    if !source.exists() {
        fs::write(&source, name).unwrap();
    }
    let meta = source.symlink_metadata().unwrap();
    let destination = f.0.join("dest");
    Work::Local(QueuedOperation {
        cut: None,
        options: Options::new("*.rs; *.toml", "target; *.tmp", false, true).unwrap(),
        expected: Some(volume::Expected::Listed(
            volume::identity(&destination).unwrap(),
        )),
        request: OperationRequest {
            sources: vec![source.clone()],
            source_ids: Some(Arc::new(HashMap::from([(
                source,
                (meta.dev(), meta.ino()),
            )]))),
            kind: OperationKind::Copy,
            archive: None,
            destination,
        },
    })
}

#[test]
fn active_and_queued_records_restore_in_order_without_running_on_load() {
    let f = Fixture::new();
    let (mut m, events) = open(&f);
    let [a, b, c, d] =
        ["a.rs", "b.rs", "c.rs", "d.rs"].map(|name| m.admit(None, work(&f, name)).summary.id);
    assert!(!m.saved.ready(a));
    assert!(m.event(receive(&events)));
    assert!(m.saved.ready(a));
    m.saved.swap(b, c);
    m.saved.remove(d);
    close(m);
    let (mut m, _) = open(&f);
    assert!(m.active.is_none() && m.recent.is_empty());
    assert_eq!(m.saved.rows.len(), 3);
    for (i, name) in ["a.rs", "c.rs", "b.rs"].into_iter().enumerate() {
        let row = &m.saved.rows[i];
        assert_eq!(row.started(), i == 0);
        let Review::Local(request, guard, options) = row.review().unwrap() else {
            panic!()
        };
        assert_eq!(guard.key, row.key);
        assert!(request.sources[0].ends_with(name));
        assert_eq!(options.patterns(), ("*.rs; *.toml", "target; *.tmp"));
        assert!(options.resume);
        assert_eq!(options.skip_identical, i == 0);
    }
    assert_eq!(fs::read_dir(f.0.join("dest")).unwrap().count(), 0);
    m.saved.remove(m.saved.rows[0].summary.id);
    m.saved.reorder(0, 1);
    close(m);
    let (m, _) = open(&f);
    assert_eq!(m.saved.rows.len(), 2);
    assert!(m.saved.rows[0].summary.source.ends_with("b.rs"));
    assert!(m.saved.rows[1].summary.source.ends_with("c.rs"));
    assert!(f.0.join("local/a.rs").exists());
    close(m);
}

#[test]
fn a_new_window_cannot_steal_active_or_waiting_jobs() {
    let f = Fixture::new();
    let (mut first, events) = open(&f);
    let a = first.admit(None, work(&f, "a.rs")).summary.id;
    first.admit(None, work(&f, "b.rs"));
    assert!(!first.saved.ready(a));
    assert!(first.event(receive(&events)));
    let (other, _) = open(&f);
    assert!(other.saved.rows.is_empty());
    close(other);
    let mut snapshot = OperationSnapshot::start_error();
    snapshot.cancelled = true;
    first.saved.finish(a, &snapshot, true);
    close(first);
    let (last, _) = open(&f);
    assert_eq!(last.saved.rows.len(), 2);
    assert!(last.saved.rows[0].started());
    close(last);
}

#[test]
fn completed_jobs_and_explicit_cancellations_do_not_reappear() {
    let f = Fixture::new();
    let (mut m, _) = open(&f);
    for (name, cancelled) in [("done.rs", false), ("cancelled.rs", true)] {
        let id = m.admit(None, work(&f, name)).summary.id;
        let mut state = OperationSnapshot::start_error();
        state.cancelled = cancelled;
        m.saved.finish(id, &state, false);
    }
    close(m);
    let (m, _) = open(&f);
    assert!(m.saved.rows.is_empty());
    close(m);
}

#[test]
fn a_failed_revalidation_preserves_one_record_and_no_other_job_is_consumed() {
    let f = Fixture::new();
    let (mut m, _) = open(&f);
    m.admit(None, work(&f, "again.rs"));
    m.admit(None, work(&f, "other.rs"));
    close(m);
    let (mut m, events) = open(&f);
    let key = m.saved.rows[0].key;
    let id = m.admit(Some(key), work(&f, "again.rs")).summary.id;
    assert!(!m.saved.ready(id));
    m.event(receive(&events));
    let mut state = OperationSnapshot::start_error();
    state.errors.push("unmounted".into());
    m.saved.finish(id, &state, false);
    m.event(receive(&events));
    assert_eq!(m.saved.rows.len(), 2);
    close(m);
    let (m, _) = open(&f);
    assert_eq!(m.saved.rows.len(), 2);
    assert_eq!(
        m.saved
            .rows
            .iter()
            .filter(|r| r.key == key && r.started())
            .count(),
        1
    );
    close(m);
}

#[test]
fn invalid_or_newer_records_are_preserved_while_valid_jobs_remain_available() {
    let f = Fixture::new();
    let root = f.0.join("queue");
    let (mut m, _) = open(&f);
    let id = m.admit(None, work(&f, "valid.rs")).summary.id;
    let key = m.saved.live[&id];
    close(m);
    let mut raw: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join(format!("{key:032x}.json"))).unwrap()).unwrap();
    raw["version"] = serde_json::json!(42);
    let mut store = Store::open(&root).unwrap();
    store.put(10, &serde_json::to_vec(&raw).unwrap()).unwrap();
    raw["version"] = serde_json::json!(VERSION);
    raw["settings"]["include"] = serde_json::json!("../bad");
    store.put(11, &serde_json::to_vec(&raw).unwrap()).unwrap();
    drop(store);
    let (mut m, events) = open(&f);
    assert_eq!(m.saved.rows.len(), 1);
    m.event(receive(&events));
    assert!(m.saved.warning);
    assert_eq!(fs::read_dir(&root).unwrap().count(), 3);
    close(m);
}

#[test]
fn persistence_error_releases_the_start_gate_without_claiming_recovery() {
    let f = Fixture::new();
    fs::write(f.0.join("queue"), b"occupied").unwrap();
    let (mut m, events) = open(&f);
    assert!(m.saved.warning);
    let id = m.admit(None, work(&f, "valid.rs")).summary.id;
    assert!(!m.saved.ready(id));
    assert!(m.event(receive(&events)));
    assert!(m.saved.ready(id));
    close(m);
    assert_eq!(fs::read(f.0.join("queue")).unwrap(), b"occupied");
}

#[test]
fn destructive_actions_and_clipboard_cut_are_not_serialized() {
    let f = Fixture::new();
    for kind in [
        OperationKind::Trash,
        OperationKind::CreateDirectory,
        OperationKind::Move,
    ] {
        let Work::Local(mut op) = work(&f, "intact.rs") else {
            unreachable!()
        };
        op.request.kind = kind;
        if kind == OperationKind::Move {
            op.cut = Some(4);
        }
        assert!(Seed::new(&Work::Local(op)).unwrap().is_none());
    }
}

#[test]
fn remove_during_save_cannot_start_the_removed_job_or_block_the_next_one() {
    let f = Fixture::new();
    let (mut m, events) = open(&f);
    let first = m.admit(None, work(&f, "drop.rs")).summary.id;
    let next = m.admit(None, work(&f, "keep.rs")).summary.id;
    assert!(!m.saved.ready(first));
    m.saved.remove(first);
    assert!(!m.saved.ready(next));
    assert!(m.event(receive(&events)));
    assert!(!m.saved.ready(next));
    assert!(m.event(receive(&events)));
    assert!(m.saved.ready(next));
    close(m);
    let (m, _) = open(&f);
    assert_eq!(m.saved.rows.len(), 1);
    assert!(m.saved.rows[0].summary.source.ends_with("keep.rs"));
    close(m);
}

#[test]
fn restoring_without_a_checkpoint_does_not_opt_in_to_saving_partial_files() {
    let f = Fixture::new();
    let (mut m, events) = open(&f);
    let mut op = work(&f, "data.rs");
    let Work::Local(job) = &mut op else {
        unreachable!()
    };
    job.options = Options::default();
    let id = m.admit(None, op).summary.id;
    assert!(!m.saved.ready(id));
    m.event(receive(&events));
    let mut snapshot = OperationSnapshot::start_error();
    snapshot.cancelled = true;
    m.saved.finish(id, &snapshot, true);
    close(m);
    let (m, _) = open(&f);
    let Review::Local(_, _, opts) = m.saved.rows[0].review().unwrap() else {
        panic!()
    };
    assert!(opts.skip_identical);
    assert!(!opts.resume && !opts.filtered());
    close(m);
}
