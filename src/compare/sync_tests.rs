use super::super::engine;
use super::*;
use std::fs;
use std::os::unix::fs::symlink;

struct Fixture([PathBuf; 2]);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "rove-sync-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let roots = [root.join("a"), root.join("b")];
        for root in &roots {
            fs::create_dir_all(root).unwrap();
        }
        Self(roots)
    }
    fn plan(&self, source: usize) -> Plan {
        self.plan_with_hidden(source, false)
    }
    fn plan_with_hidden(&self, source: usize, hidden: bool) -> Plan {
        let mut rows = Vec::new();
        let mut stamps = [None, None];
        engine::run(self.0.clone(), hidden, &AtomicBool::new(false), |batch| {
            assert_eq!(batch.error, None);
            stamps = batch.progress.roots;
            rows.extend(batch.rows);
            true
        });
        Plan::new(self.0.clone(), stamps, &rows, source).unwrap()
    }
    fn run(&self, direction: usize) -> Result<Report, String> {
        let plan = self.plan(direction);
        apply(
            &plan,
            &vec![true; plan.items.len()],
            &AtomicBool::new(false),
            |_| {},
        )
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(self.0[0].parent().unwrap());
    }
}

#[test]
fn sync_excludes_local_recovery_data_even_with_hidden_files_enabled() {
    let fixture = Fixture::new();
    let a = &fixture.0[0];
    fs::create_dir_all(a.join(".rove-operation-1-2-3/previous")).unwrap();
    fs::write(a.join(".rove-operation-1-2-3/previous/draft"), b"keep").unwrap();
    fs::write(a.join(".visible"), b"normal").unwrap();
    let plan = fixture.plan_with_hidden(0, true);
    assert_eq!(plan.items.len(), 1);
    assert_eq!(plan.items[0].path, Path::new(".visible"));
}

#[test]
fn nested_files_empty_folders_and_restoreable_previous_versions() {
    let fixture = Fixture::new();
    let [a, b] = &fixture.0;
    fs::create_dir_all(a.join("new/empty")).unwrap();
    fs::write(a.join("new/report.txt"), "Отчёт").unwrap();
    fs::write(a.join("same-size"), "after!").unwrap();
    fs::write(b.join("same-size"), "before").unwrap();
    fs::write(b.join("keep"), "keep").unwrap();
    let report = fixture.run(0).unwrap();
    assert_eq!(report.count, 4);
    assert_eq!(
        fs::read_to_string(b.join("new/report.txt")).unwrap(),
        "Отчёт"
    );
    assert!(b.join("new/empty").is_dir());
    assert_eq!(fs::read_to_string(b.join("same-size")).unwrap(), "after!");
    assert_eq!(
        fs::read_to_string(report.backup.unwrap().join("same-size")).unwrap(),
        "before"
    );
    assert_eq!(fs::read_to_string(b.join("keep")).unwrap(), "keep");
    assert!(fixture.plan(0).items.is_empty());
    assert_eq!(fixture.run(1).unwrap().count, 1);
    assert!(a.join("keep").is_file());
}

#[test]
fn selection_and_type_conflicts_never_add_implicit_files() {
    let fixture = Fixture::new();
    let [a, b] = &fixture.0;
    fs::create_dir_all(a.join("new/empty")).unwrap();
    fs::write(a.join("new/add"), "x").unwrap();
    fs::create_dir(a.join("blocked")).unwrap();
    fs::write(a.join("blocked/nested"), "x").unwrap();
    fs::write(b.join("blocked"), "keep").unwrap();
    symlink("blocked", a.join("link")).unwrap();
    let plan = fixture.plan(0);
    assert_eq!(plan.items.len(), 3);
    let mut marks = vec![false; 3];
    plan.toggle(1, &mut marks);
    assert_eq!(marks, [true, true, false]);
    apply(&plan, &marks, &AtomicBool::new(false), |_| {}).unwrap();
    assert!(b.join("new/add").exists());
    assert!(!b.join("new/empty").exists());
    assert!(!b.join("link").exists());
    assert_eq!(fs::read_to_string(b.join("blocked")).unwrap(), "keep");
    plan.toggle(0, &mut marks);
    assert_eq!(marks, [false; 3]);
}

#[test]
fn stale_same_size_source_target_and_ancestor_symlink_are_rejected() {
    for changed in 0..2 {
        let fixture = Fixture::new();
        let [a, b] = &fixture.0;
        fs::write(a.join("x"), "red").unwrap();
        fs::write(b.join("x"), "old").unwrap();
        let plan = fixture.plan(0);
        fs::write(fixture.0[changed].join("x"), "new").unwrap();
        assert!(apply(&plan, &[true], &AtomicBool::new(false), |_| {}).is_err());
        assert_eq!(
            fs::read_to_string(b.join("x")).unwrap(),
            if changed == 0 { "old" } else { "new" }
        );
    }
    let fixture = Fixture::new();
    let [a, b] = &fixture.0;
    fs::create_dir(a.join("nested")).unwrap();
    fs::create_dir(b.join("nested")).unwrap();
    fs::write(a.join("nested/new"), "new").unwrap();
    let plan = fixture.plan(0);
    let outside = b.parent().unwrap().join("outside");
    fs::rename(b.join("nested"), &outside).unwrap();
    symlink(&outside, b.join("nested")).unwrap();
    assert!(apply(&plan, &[true], &AtomicBool::new(false), |_| {}).is_err());
    assert!(!outside.join("new").exists());
}

#[test]
fn cancellation_cleans_partial_copies_and_rolls_back_a_published_replacement() {
    for publish in [false, true] {
        let fixture = Fixture::new();
        let [a, b] = &fixture.0;
        fs::write(a.join("a"), vec![5; 500_000]).unwrap();
        fs::write(b.join("a"), "before").unwrap();
        fs::write(a.join("b"), "later").unwrap();
        let plan = fixture.plan(0);
        let cancelled = AtomicBool::new(false);
        let result = apply(&plan, &[true, true], &cancelled, |progress| {
            if (publish && progress.applied == 1) || (!publish && progress.bytes > 0) {
                cancelled.store(true, Ordering::Release);
            }
        });
        assert!(result.is_err());
        assert_eq!(fs::read_to_string(b.join("a")).unwrap(), "before");
        assert_eq!(fs::read_dir(b).unwrap().count(), 1);
    }
}

#[test]
fn concurrent_destination_creation_rolls_back_without_overwriting() {
    let fixture = Fixture::new();
    let [a, b] = &fixture.0;
    fs::write(a.join("a"), "after").unwrap();
    fs::write(b.join("a"), "before").unwrap();
    fs::write(a.join("b"), "planned").unwrap();
    let plan = fixture.plan(0);
    let result = apply(&plan, &[true, true], &AtomicBool::new(false), |progress| {
        if progress.applied == 1 {
            fs::write(b.join("b"), "concurrent").unwrap();
        }
    });
    assert!(result.is_err());
    assert_eq!(fs::read_to_string(b.join("a")).unwrap(), "before");
    assert_eq!(fs::read_to_string(b.join("b")).unwrap(), "concurrent");
}

#[test]
fn rollback_preserves_a_concurrent_edit_and_keeps_the_old_backup() {
    let fixture = Fixture::new();
    let [a, b] = &fixture.0;
    fs::write(a.join("a"), "next").unwrap();
    fs::write(b.join("a"), "before").unwrap();
    fs::write(a.join("b"), "later").unwrap();
    let plan = fixture.plan(0);
    let cancel = AtomicBool::new(false);
    let result = apply(&plan, &[true, true], &cancel, |progress| {
        if progress.applied == 1 {
            fs::write(b.join("a"), "concurrent").unwrap();
            cancel.store(true, Ordering::Release);
        }
    });
    assert!(matches!(result,Err(error) if error.contains("Rollback incomplete")));
    assert_eq!(fs::read_to_string(b.join("a")).unwrap(), "concurrent");
    let backup = fs::read_dir(b)
        .unwrap()
        .filter_map(Result::ok)
        .find(|entry| {
            entry
                .file_name()
                .as_encoded_bytes()
                .starts_with(PREFIX.as_bytes())
        })
        .unwrap();
    assert_eq!(
        fs::read_to_string(backup.path().join("a")).unwrap(),
        "before"
    );
    assert!(!b.join("b").exists());
}

#[test]
fn same_or_nested_roots_and_partial_scans_cannot_form_a_plan() {
    let fixture = Fixture::new();
    let [a, b] = &fixture.0;
    let sa = Stamp::of(&fs::metadata(a).unwrap());
    let sb = Stamp::of(&fs::metadata(b).unwrap());
    assert!(Plan::new([a.clone(), a.clone()], [Some(sa), Some(sa)], &[], 0).is_err());
    assert!(Plan::new([a.clone(), a.join("nested")], [Some(sa), Some(sb)], &[], 0).is_err());
    assert!(Plan::new([a.clone(), b.clone()], [None, Some(sb)], &[], 0).is_err());
    for direction in [0, 1] {
        assert!(
            Plan::new(
                [a.join(".git/objects"), b.clone()],
                [Some(sa), Some(sb)],
                &[],
                direction
            )
            .is_err()
        );
        assert!(
            Plan::new(
                [a.clone(), b.join(".rove-ai-test")],
                [Some(sa), Some(sb)],
                &[],
                direction
            )
            .is_err()
        );
    }
}

#[test]
fn sync_excludes_metadata_and_recovery_even_with_hidden_files() {
    let f = Fixture::new();
    for (i, root) in f.0.iter().enumerate() {
        fs::create_dir(root.join(".git")).unwrap();
        fs::write(root.join(".git/HEAD"), i.to_string()).unwrap();
    }
    for dir in [
        ".rove-ai-recovery-1",
        "nested/.GIT",
        ".hg",
        ".svn",
        ".Trash-123",
    ] {
        fs::create_dir_all(f.0[0].join(dir)).unwrap();
        fs::write(f.0[0].join(dir).join("draft"), "keep").unwrap();
    }
    fs::create_dir(f.0[1].join("nested")).unwrap();
    fs::write(f.0[0].join(".visible"), "ok").unwrap();
    let p = f.plan_with_hidden(0, true);
    assert_eq!(
        p.items.iter().map(|i| i.path.clone()).collect::<Vec<_>>(),
        [PathBuf::from(".visible")]
    );
    apply(&p, &[true], &AtomicBool::new(false), |_| {}).unwrap();
    assert_eq!(fs::read_to_string(f.0[1].join(".git/HEAD")).unwrap(), "1");
    assert!(!f.0[1].join(".rove-ai-recovery-1").exists());
    assert_eq!(fs::read_to_string(f.0[1].join(".visible")).unwrap(), "ok");
}

#[test]
fn replacements_always_start_unmarked_in_either_direction() {
    let f = Fixture::new();
    for (i, root) in f.0.iter().enumerate() {
        fs::write(root.join("changed"), i.to_string()).unwrap();
        fs::write(root.join(format!("only-{i}")), "new").unwrap();
    }
    for source in [0, 1] {
        let plan = f.plan(source);
        assert_eq!(plan.items.len(), 2);
        assert_eq!(plan.initial_marks(), [false, true]);
    }
}
