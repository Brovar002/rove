use super::*;
use std::os::unix::fs::symlink;

struct Fixture {
    root: PathBuf,
    source: PathBuf,
    store: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("rove-ai-workspace-test-{}", fresh_id()));
        fs::create_dir(&root).unwrap();
        let root = fs::canonicalize(root).unwrap();
        let source = root.join("source");
        let store = root.join("tasks");
        fs::create_dir(&source).unwrap();
        Self {
            root,
            source,
            store,
        }
    }

    fn options(&self) -> WorkspaceOptions {
        WorkspaceOptions {
            store_root: Some(self.store.clone()),
            ..WorkspaceOptions::default()
        }
    }

    fn prepare(&self) -> Workspace {
        Workspace::prepare_with_options(&self.source, &[], self.options()).unwrap()
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.source.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn snapshots_preserve_selected_structure_and_leave_originals_untouched() {
    let fixture = Fixture::new();
    fixture.write("src/main.rs", "fn main() {}\n");
    fixture.write("unselected.txt", "outside selection");
    fs::set_permissions(
        fixture.source.join("src/main.rs"),
        fs::Permissions::from_mode(0o640),
    )
    .unwrap();
    let workspace = Workspace::prepare_with_options(
        &fixture.source,
        &[fixture.source.join("src/main.rs")],
        fixture.options(),
    )
    .unwrap();
    assert_eq!(
        fs::read_to_string(workspace.baseline_root.join("src/main.rs")).unwrap(),
        "fn main() {}\n"
    );
    assert_eq!(
        fs::metadata(workspace.working_root.join("src/main.rs"))
            .unwrap()
            .mode()
            & 0o777,
        0o640
    );
    assert!(!workspace.working_root.join("unselected.txt").exists());
    fs::write(
        workspace.working_root.join("src/main.rs"),
        "changed only in working",
    )
    .unwrap();
    assert_eq!(
        fs::read_to_string(fixture.source.join("src/main.rs")).unwrap(),
        "fn main() {}\n"
    );
    assert_eq!(
        fs::read_to_string(fixture.source.join("unselected.txt")).unwrap(),
        "outside selection"
    );
}

#[test]
fn private_roots_and_their_aliases_are_rejected_before_task_creation() {
    let fixture = Fixture::new();
    for (index, parent) in [
        ".ssh",
        ".rove-sftp-edit-42",
        ".rove-rename-42",
        ".rove-operation-1-2-3",
        ".rove-zip-123",
        ".rove-archive-abc",
    ]
    .into_iter()
    .enumerate()
    {
        let root = fixture.source.join(parent).join("nested");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("ordinary.txt"), "fixture").unwrap();
        let alias = fixture.root.join(format!("alias-{index}"));
        symlink(&root, &alias).unwrap();
        for path in [&root, &alias] {
            let err = Workspace::prepare_with_options(path, &[], fixture.options()).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
            assert!(!fixture.store.exists());
        }
    }
    let safe = fixture.root.join("safe");
    fs::create_dir(&safe).unwrap();
    fs::write(safe.join("ordinary.txt"), "allowed").unwrap();
    let alias = fixture.root.join("public");
    symlink(&safe, &alias).unwrap();
    let snapshot = Workspace::prepare_with_options(&alias, &[], fixture.options()).unwrap();
    assert_eq!(
        fs::read(snapshot.working_root.join("ordinary.txt")).unwrap(),
        b"allowed"
    );
}

#[test]
fn known_secret_paths_caches_git_and_task_tmp_are_excluded_without_opening_them() {
    let fixture = Fixture::new();
    fixture.write("normal.txt", "kept");
    fixture.write(".env", "synthetic fixture only");
    fixture.write(".aws/credentials", "synthetic fixture only");
    fixture.write(".git/config", "synthetic git configuration");
    fixture.write("target/result", "build output");
    fixture.write(".rove-tmp/process", "temporary output");
    fixture.write(".rove-ai-recovery-42/journal.json", "old task");
    fixture.write(".rove-sync-backup-42/file.txt", "old file");
    fixture.write(".rove-operation-1-2-3/previous/report", "retained original");
    fixture.write(".rove-sftp-edit-42/original", "earlier version");
    fixture.write(".rove-sftp-trash-42/file", "deleted file");
    fixture.write(".rove-rename-42/item", "before rename");
    fixture.write(".rove-zip-123/version.zip", "undo");
    fixture.write(".rove-archive-abc/content", "private");
    let workspace = fixture.prepare();
    for path in [
        ".env",
        ".aws",
        ".git",
        "target",
        ".rove-tmp",
        ".rove-ai-recovery-42",
        ".rove-sync-backup-42",
        ".rove-operation-1-2-3",
        ".rove-zip-123",
        ".rove-archive-abc",
        ".rove-sftp-edit-42",
        ".rove-sftp-trash-42",
        ".rove-rename-42",
    ] {
        assert!(!workspace.working_root.join(path).exists());
    }
    assert_eq!(workspace.exclusions.total, 13);
    assert!(
        workspace
            .exclusions
            .entries
            .iter()
            .any(|entry| entry.path == Path::new(".env"))
    );
    assert_eq!(
        fs::read_to_string(workspace.working_root.join("normal.txt")).unwrap(),
        "kept"
    );
}

#[test]
fn symlinks_are_snapshotted_without_dereferencing_and_diff_types_are_complete() {
    let fixture = Fixture::new();
    fixture.write("modified.txt", "old\n");
    fixture.write("deleted.txt", "delete me");
    fs::create_dir(fixture.source.join("empty")).unwrap();
    symlink("missing", fixture.source.join("link")).unwrap();
    let outside = fixture.root.join("outside.txt");
    fs::write(&outside, "outside fixture data").unwrap();
    symlink(&outside, fixture.source.join("external-link")).unwrap();
    let workspace = fixture.prepare();
    assert_eq!(
        fs::read_link(workspace.working_root.join("external-link")).unwrap(),
        outside
    );
    fs::write(workspace.working_root.join("modified.txt"), "new\n").unwrap();
    fs::remove_file(workspace.working_root.join("deleted.txt")).unwrap();
    fs::remove_dir(workspace.working_root.join("empty")).unwrap();
    fs::remove_file(workspace.working_root.join("link")).unwrap();
    symlink("new-missing", workspace.working_root.join("link")).unwrap();
    fs::create_dir(workspace.working_root.join("added")).unwrap();
    fs::write(workspace.working_root.join("added/file.txt"), "added").unwrap();
    let review = workspace.review().unwrap();
    let changes: BTreeMap<_, _> = review
        .changes
        .iter()
        .map(|change| (change.path.clone(), change.kind))
        .collect();
    assert_eq!(changes[Path::new("modified.txt")], ChangeKind::Modified);
    assert_eq!(changes[Path::new("deleted.txt")], ChangeKind::Deleted);
    assert_eq!(changes[Path::new("empty")], ChangeKind::Deleted);
    assert_eq!(changes[Path::new("link")], ChangeKind::Modified);
    assert_eq!(changes[Path::new("added/file.txt")], ChangeKind::Added);
    assert_eq!(changes[Path::new("added")], ChangeKind::Added);
    let preview = workspace
        .preview(
            review
                .changes
                .iter()
                .find(|change| change.path == Path::new("modified.txt"))
                .unwrap(),
        )
        .unwrap();
    assert!(preview.contains("-old"));
    assert!(preview.contains("+new"));
    assert_eq!(
        fs::read_to_string(&outside).unwrap(),
        "outside fixture data"
    );
}

#[test]
fn selected_apply_advances_baseline_and_continuation_diffs_against_applied_content() {
    let fixture = Fixture::new();
    fixture.write("a.txt", "a original\n");
    fixture.write("b.txt", "b original\n");
    let workspace = fixture.prepare();
    fs::write(workspace.working_root.join("a.txt"), "a changed\n").unwrap();
    fs::write(workspace.working_root.join("b.txt"), "b pending\n").unwrap();
    let review = workspace.review().unwrap();
    let result = workspace.apply(&review, &[PathBuf::from("a.txt")]).unwrap();
    assert_eq!(
        fs::read_to_string(fixture.source.join("a.txt")).unwrap(),
        "a changed\n"
    );
    assert_eq!(
        fs::read_to_string(fixture.source.join("b.txt")).unwrap(),
        "b original\n"
    );
    assert_eq!(
        fs::read_to_string(result.backup_dir.join("00000")).unwrap(),
        "a original\n"
    );
    assert!(result.journal_path.is_file());
    let remaining = workspace.review().unwrap();
    assert_eq!(remaining.changes.len(), 1);
    assert_eq!(remaining.changes[0].path, Path::new("b.txt"));
    let loaded = Workspace::load(&workspace.task_dir).unwrap();
    assert!(!workspace.baseline_root.exists());
    assert!(loaded.baseline_root.exists());
    assert_eq!(loaded.review().unwrap().changes.len(), 1);
    fs::write(workspace.working_root.join("a.txt"), "a next version\n").unwrap();
    let next = workspace.review().unwrap();
    workspace.apply(&next, &[PathBuf::from("a.txt")]).unwrap();
    assert_eq!(
        fs::read_to_string(fixture.source.join("a.txt")).unwrap(),
        "a next version\n"
    );
    assert_eq!(
        fs::read_dir(&workspace.task_dir)
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().starts_with("baseline"))
            .count(),
        1
    );
}

#[test]
fn original_or_reviewed_working_changes_block_apply() {
    let fixture = Fixture::new();
    fixture.write("file", "original");
    let workspace = fixture.prepare();
    fs::write(workspace.working_root.join("file"), "reviewed").unwrap();
    let review = workspace.review().unwrap();
    fs::write(fixture.source.join("file"), "external edit").unwrap();
    assert!(workspace.apply(&review, &[PathBuf::from("file")]).is_err());
    assert_eq!(
        fs::read_to_string(fixture.source.join("file")).unwrap(),
        "external edit"
    );
    fs::write(fixture.source.join("file"), "original").unwrap();
    fs::write(workspace.working_root.join("file"), "changed after review").unwrap();
    assert!(workspace.apply(&review, &[PathBuf::from("file")]).is_err());
    assert_eq!(
        fs::read_to_string(fixture.source.join("file")).unwrap(),
        "original"
    );
}

#[test]
fn applying_additions_deletions_and_link_changes_preserves_unselected_files() {
    let fixture = Fixture::new();
    fixture.write("delete.txt", "recover me");
    fixture.write("untouched", "keep");
    symlink("old-target", fixture.source.join("link")).unwrap();
    let workspace = fixture.prepare();
    fs::remove_file(workspace.working_root.join("delete.txt")).unwrap();
    fs::remove_file(workspace.working_root.join("link")).unwrap();
    symlink("new-target", workspace.working_root.join("link")).unwrap();
    fs::create_dir(workspace.working_root.join("new")).unwrap();
    fs::write(workspace.working_root.join("new/file"), "new content").unwrap();
    let review = workspace.review().unwrap();
    let selected: Vec<_> = review
        .changes
        .iter()
        .map(|change| change.path.clone())
        .collect();
    workspace.apply(&review, &selected).unwrap();
    assert!(!fixture.source.join("delete.txt").exists());
    assert_eq!(
        fs::read_link(fixture.source.join("link")).unwrap(),
        Path::new("new-target")
    );
    assert_eq!(
        fs::read_to_string(fixture.source.join("new/file")).unwrap(),
        "new content"
    );
    assert_eq!(
        fs::read_to_string(fixture.source.join("untouched")).unwrap(),
        "keep"
    );
    assert!(workspace.review().unwrap().changes.is_empty());
}

#[test]
fn ancestor_symlink_changes_and_traversal_are_rejected() {
    let fixture = Fixture::new();
    fixture.write("sub/file", "original");
    let outside = fixture.root.join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("file"), "outside unchanged").unwrap();
    let workspace = fixture.prepare();
    fs::write(workspace.working_root.join("sub/file"), "reviewed").unwrap();
    let review = workspace.review().unwrap();
    fs::rename(fixture.source.join("sub"), fixture.source.join("retained")).unwrap();
    symlink(&outside, fixture.source.join("sub")).unwrap();
    assert!(
        workspace
            .apply(&review, &[PathBuf::from("sub/file")])
            .is_err()
    );
    assert_eq!(
        fs::read_to_string(outside.join("file")).unwrap(),
        "outside unchanged"
    );
    let mut unsafe_review = review.clone();
    unsafe_review.changes[0].path = "../outside/file".into();
    assert!(
        workspace
            .apply(&unsafe_review, &[PathBuf::from("../outside/file")])
            .is_err()
    );
    assert!(
        Workspace::prepare_with_options(
            &fixture.source,
            &[PathBuf::from("../outside")],
            fixture.options()
        )
        .is_err()
    );
}

#[test]
fn resource_limits_fail_explicitly_and_preview_stays_bounded() {
    let fixture = Fixture::new();
    fixture.write("file", "too large");
    let mut options = fixture.options();
    options.max_file_bytes = 4;
    assert!(Workspace::prepare_with_options(&fixture.source, &[], options).is_err());
    let mut options = fixture.options();
    options.max_preview_bytes = 1024;
    let workspace = Workspace::prepare_with_options(&fixture.source, &[], options).unwrap();
    fs::write(
        workspace.working_root.join("file"),
        "new line\n".repeat(4096),
    )
    .unwrap();
    let review = workspace.review().unwrap();
    assert!(review.changes[0].preview.is_empty());
    assert!(review.changes[0].preview_truncated);
    let preview = workspace.preview(&review.changes[0]).unwrap();
    assert!(preview.len() < 1200);
    assert!(preview.contains("Preview truncated"));
}

#[test]
fn reviewed_file_directory_type_changes_apply_in_dependency_order() {
    let fixture = Fixture::new();
    fixture.write("entry/child", "old child");
    let workspace = fixture.prepare();
    fs::remove_dir_all(workspace.working_root.join("entry")).unwrap();
    fs::write(workspace.working_root.join("entry"), "now a file").unwrap();
    let review = workspace.review().unwrap();
    let paths: Vec<_> = review
        .changes
        .iter()
        .map(|change| change.path.clone())
        .collect();
    workspace.apply(&review, &paths).unwrap();
    assert_eq!(
        fs::read_to_string(fixture.source.join("entry")).unwrap(),
        "now a file"
    );
    fs::remove_file(workspace.working_root.join("entry")).unwrap();
    fs::create_dir(workspace.working_root.join("entry")).unwrap();
    fs::write(workspace.working_root.join("entry/new-child"), "new child").unwrap();
    let review = workspace.review().unwrap();
    let paths: Vec<_> = review
        .changes
        .iter()
        .map(|change| change.path.clone())
        .collect();
    workspace.apply(&review, &paths).unwrap();
    assert_eq!(
        fs::read_to_string(fixture.source.join("entry/new-child")).unwrap(),
        "new child"
    );
    assert!(workspace.review().unwrap().changes.is_empty());
}

#[test]
fn symlink_permissions_are_preserved_without_touching_the_target() {
    let fixture = Fixture::new();
    fixture.write("target-file", "unchanged");
    let root = Dir::open_absolute(&fixture.source).unwrap();
    // Linux symlinks always report 0777, regardless of the target mode.
    let link_mode = if cfg!(target_os = "linux") {
        0o777
    } else {
        0o700
    };
    platform_fs::symlink_at(&root.0, c"link", c"target-file", link_mode as libc::mode_t).unwrap();
    assert_eq!(
        fs::symlink_metadata(fixture.source.join("link"))
            .unwrap()
            .mode()
            & 0o777,
        link_mode,
    );
    let workspace = fixture.prepare();
    assert_eq!(
        fs::symlink_metadata(workspace.working_root.join("link"))
            .unwrap()
            .mode()
            & 0o777,
        link_mode
    );
    assert_eq!(
        fs::read_to_string(fixture.source.join("target-file")).unwrap(),
        "unchanged"
    );
}

fn distant_edits() -> (String, String) {
    let source = (0..40)
        .map(|i| format!("строка {i:02}"))
        .collect::<Vec<_>>()
        .join("\r\n");
    let source = format!("\u{feff}{source}");
    let working = source
        .replace("строка 01", "новый текст\r\nещё строка")
        .replace("строка 18\r\n", "")
        .replace("строка 39", "last line\n");
    (source, working)
}

#[test]
fn hunk_selection_preserves_line_endings_advances_the_snapshot_and_keeps_remaining_edits() {
    let f = Fixture::new();
    let (old, new) = distant_edits();
    let path = PathBuf::from("src/пример.txt");
    f.write(path.to_str().unwrap(), &old);
    f.write("all", "base");
    fs::set_permissions(f.source.join(&path), fs::Permissions::from_mode(0o640)).unwrap();
    let timestamp = UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    File::open(f.source.join(&path))
        .unwrap()
        .set_modified(timestamp)
        .unwrap();
    let w = f.prepare();
    fs::write(w.working_root.join(&path), &new).unwrap();
    fs::write(w.working_root.join("all"), "everything").unwrap();
    let review = w.review().unwrap();
    let change = review.changes.iter().find(|c| c.path == path).unwrap();
    let hunks = w.hunks(change).unwrap();
    assert_eq!(hunks.len(), 3);
    assert!(hunks[0].diff.starts_with(&hunks[0].title));
    assert!(hunks[0].diff.contains("+новый текст"));
    assert!(hunks[1].diff.contains("-строка 18"));
    assert!(hunks[2].diff.contains("+last line"));
    let first = old.replace("строка 18\r\n", "");
    let report = w
        .apply_parts(
            &review,
            &[path.clone(), "all".into()],
            &BTreeMap::from([(path.clone(), vec![1])]),
        )
        .unwrap();
    assert_eq!(fs::read_to_string(f.source.join(&path)).unwrap(), first);
    assert!(
        fs::metadata(f.source.join(&path))
            .unwrap()
            .modified()
            .unwrap()
            > timestamp
    );
    assert_eq!(
        fs::metadata(f.source.join(&path)).unwrap().mode() & 0o777,
        0o640
    );
    assert_eq!(
        fs::read_to_string(f.source.join("all")).unwrap(),
        "everything"
    );
    assert_eq!(fs::read_to_string(w.working_root.join(&path)).unwrap(), new);
    assert_eq!(
        fs::read_to_string(report.backup_dir.join("00001")).unwrap(),
        old
    );
    let journal: serde_json::Value =
        serde_json::from_slice(&fs::read(report.journal_path).unwrap()).unwrap();
    assert_eq!(
        journal["changes"][1]["after"]["hash"],
        format!("{:x}", Sha256::digest(first.as_bytes()))
    );
    let loaded = Workspace::load(&w.task_dir).unwrap();
    assert_eq!(
        fs::read_to_string(loaded.baseline_root.join(&path)).unwrap(),
        first
    );
    let next = loaded.review().unwrap();
    assert_eq!(next.changes.len(), 1);
    let remaining = loaded.hunks(&next.changes[0]).unwrap();
    assert_eq!(remaining.len(), 2);
    assert!(
        !loaded
            .preview(&next.changes[0])
            .unwrap()
            .contains("-строка 18")
    );
    // Original indices cannot be used with an old review after a partial commit.
    assert!(
        w.apply_parts(
            &review,
            std::slice::from_ref(&path),
            &BTreeMap::from([(path.clone(), vec![0])])
        )
        .is_err()
    );
    loaded
        .apply_parts(
            &next,
            std::slice::from_ref(&path),
            &BTreeMap::from([(path.clone(), vec![1, 0])]),
        )
        .unwrap();
    assert_eq!(fs::read_to_string(f.source.join(&path)).unwrap(), new);
    assert!(w.review().unwrap().changes.is_empty());
}

#[test]
fn fragments_reject_invalid_or_stale_selections_without_mutating_the_source() {
    let f = Fixture::new();
    let (old, new) = distant_edits();
    let path = PathBuf::from("file");
    f.write("file", &old);
    f.write("deleted", "data");
    let w = f.prepare();
    fs::write(w.working_root.join(&path), &new).unwrap();
    fs::remove_file(w.working_root.join("deleted")).unwrap();
    let review = w.review().unwrap();
    let apply = |partial| w.apply_parts(&review, std::slice::from_ref(&path), &partial);
    for ids in [vec![], vec![3], vec![0, 0], vec![usize::MAX]] {
        assert!(apply(BTreeMap::from([(path.clone(), ids)])).is_err());
    }
    assert!(apply(BTreeMap::from([(PathBuf::from("unknown"), vec![0])])).is_err());
    let deleted = PathBuf::from("deleted");
    assert!(
        w.apply_parts(
            &review,
            std::slice::from_ref(&deleted),
            &BTreeMap::from([(deleted.clone(), vec![0])])
        )
        .is_err()
    );
    let parts = || BTreeMap::from([(path.clone(), vec![1])]);
    let change = review.changes.iter().find(|c| c.path == path).unwrap();
    fs::write(
        w.working_root.join(&path),
        new.replace("last line", "late edit"),
    )
    .unwrap();
    assert!(w.hunks(change).is_err());
    assert!(apply(parts()).is_err());
    assert_eq!(fs::read_to_string(f.source.join(&path)).unwrap(), old);
    fs::write(w.working_root.join(&path), &new).unwrap();
    fs::write(f.source.join(&path), "external").unwrap();
    assert!(apply(parts()).is_err());
    assert_eq!(
        fs::read_to_string(f.source.join(&path)).unwrap(),
        "external"
    );
    fs::write(f.source.join(&path), &old).unwrap();
    fs::write(w.baseline_root.join(&path), old.replace('0', "9")).unwrap();
    assert!(apply(parts()).is_err());
    assert_eq!(fs::read_to_string(f.source.join(&path)).unwrap(), old);
    assert_eq!(
        fs::read_to_string(f.source.join("deleted")).unwrap(),
        "data"
    );
}

#[test]
fn unsupported_hunks_fall_back_to_whole_file_without_accepting_bad_indices() {
    let f = Fixture::new();
    let (old, new) = distant_edits();
    for file in [
        "binary", "mode", "oversize", "one", "deleted", "link", "invalid",
    ] {
        f.write(file, &old);
    }
    let mut options = f.options();
    options.max_preview_bytes = 1024;
    let w = Workspace::prepare_with_options(&f.source, &[], options).unwrap();
    for file in ["binary", "mode", "one", "added", "oversize", "invalid"] {
        fs::write(w.working_root.join(file), &new).unwrap();
    }
    fs::write(w.working_root.join("binary"), format!("{new}\0")).unwrap();
    fs::set_permissions(
        w.working_root.join("mode"),
        fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    fs::write(w.working_root.join("one"), old.replace("строка 10", "test")).unwrap();
    fs::remove_file(w.working_root.join("deleted")).unwrap();
    fs::remove_file(w.working_root.join("link")).unwrap();
    symlink("mode", w.working_root.join("link")).unwrap();
    fs::write(w.working_root.join("oversize"), new.repeat(4)).unwrap();
    fs::write(
        w.working_root.join("invalid"),
        [new.as_bytes(), b"\xff"].concat(),
    )
    .unwrap();
    let review = w.review().unwrap();
    assert_eq!(review.changes.len(), 8);
    for c in &review.changes {
        assert!(w.hunks(c).unwrap().is_empty(), "{}", c.path.display());
        assert!(
            w.apply_parts(
                &review,
                std::slice::from_ref(&c.path),
                &BTreeMap::from([(c.path.clone(), vec![0])])
            )
            .is_err()
        );
    }
    w.apply(&review, &["one".into()]).unwrap();
    assert_eq!(
        fs::read_to_string(f.source.join("one")).unwrap(),
        old.replace("строка 10", "test")
    );
}

#[test]
fn late_failure_rolls_back_partial_files_and_keeps_the_old_baseline() {
    let f = Fixture::new();
    let (old, new) = distant_edits();
    f.write("a.txt", &old);
    fs::create_dir(f.source.join("z")).unwrap();
    let w = f.prepare();
    fs::write(w.working_root.join("a.txt"), &new).unwrap();
    fs::remove_dir(w.working_root.join("z")).unwrap();
    let review = w.review().unwrap();
    // An unreviewed child appears in the directory after the scan. The transaction
    // must restore a.txt after moving the original to its backup location.
    f.write("z/external", "keep");
    let partial = BTreeMap::from([("a.txt".into(), vec![0, 2])]);
    assert!(
        w.apply_parts(&review, &["a.txt".into(), "z".into()], &partial)
            .is_err()
    );
    assert_eq!(fs::read_to_string(f.source.join("a.txt")).unwrap(), old);
    assert_eq!(
        fs::read_to_string(f.source.join("z/external")).unwrap(),
        "keep"
    );
    assert_eq!(
        fs::read_to_string(w.working_root.join("a.txt")).unwrap(),
        new
    );
    let reloaded = Workspace::load(&w.task_dir).unwrap();
    assert_eq!(reloaded.baseline_root, w.baseline_root);
    assert_eq!(reloaded.review().unwrap().changes.len(), 2);
    let events = fs::read_dir(&f.source)
        .unwrap()
        .flatten()
        .find(|d| {
            d.file_name()
                .to_string_lossy()
                .starts_with(".rove-ai-recovery-")
        })
        .unwrap()
        .path()
        .join("events.jsonl");
    let events = fs::read_to_string(events).unwrap();
    assert!(events.contains("BackedUp") && events.contains("RolledBack"));
}

#[test]
fn hunk_combination_cannot_exceed_the_file_or_workspace_limit() {
    // Both versions fit. Keeping the old prefix and adding a suffix would
    // exceed the limit, because the compensating deletion was not selected.
    let middle = (0..20).map(|i| format!("line {i}\n")).collect::<String>();
    let original = format!("start\n{middle}");
    let changed = format!("{middle}final\n");
    let bytes = original.len() as u64;
    assert_eq!(bytes, changed.len() as u64);
    for total in [bytes, bytes + 64] {
        let f = Fixture::new();
        f.write("item", &original);
        f.write("elsewhere", "0123456789");
        let mut options = f.options();
        options.max_total_bytes = total + 10;
        options.max_file_bytes = if total == bytes { total + 10 } else { bytes };
        let w = Workspace::prepare_with_options(&f.source, &[], options).unwrap();
        fs::write(w.working_root.join("item"), &changed).unwrap();
        let review = w.review().unwrap();
        assert_eq!(w.hunks(&review.changes[0]).unwrap().len(), 2);
        let selected = [PathBuf::from("item")];
        assert!(
            w.apply_parts(
                &review,
                &selected,
                &BTreeMap::from([("item".into(), vec![1])])
            )
            .is_err()
        );
        assert_eq!(fs::read_to_string(f.source.join("item")).unwrap(), original);
        assert!(w.baseline_root.is_dir());
        w.apply(&review, &selected).unwrap();
        assert_eq!(fs::read_to_string(f.source.join("item")).unwrap(), changed);
    }
}

#[test]
fn audit_private_file_exclusions() {
    let f = Fixture::new();
    let private = [
        "AuthKey_DUMMY.p8",
        ".git-credentials",
        ".env",
        "config.pem",
        "nested/signing.P8",
        "nested/.GIT-CREDENTIALS",
        "nested/request.certSigningRequest",
        "nested/certificate.cer",
    ];
    f.write("source.txt", "safe");
    for path in private {
        f.write(path, "dummy marker only");
        assert!(Workspace::prepare_with_options(&f.source, &[path.into()], f.options()).is_err());
    }
    let mut selected: Vec<_> = private.iter().map(|name| f.source.join(name)).collect();
    selected.push(f.source.join("source.txt"));
    for w in [
        f.prepare(),
        Workspace::prepare_with_options(&f.source, &selected, f.options()).unwrap(),
    ] {
        for root in [&w.working_root, &w.baseline_root] {
            assert_eq!(fs::read(root.join("source.txt")).unwrap(), b"safe");
            for path in private {
                assert!(!root.join(path).exists());
            }
        }
        assert_eq!(w.exclusions.total, private.len());
    }
}

#[test]
fn audit_private_root() {
    let f = Fixture::new();
    for vcs in [".git", ".hg", ".svn", ".GIT"] {
        let root = f.source.join(vcs);
        fs::create_dir_all(root.join("nested")).unwrap();
        fs::write(root.join("config"), "dummy").unwrap();
        let alias = f.root.join(format!("alias-{}", fresh_id()));
        symlink(&root, &alias).unwrap();
        for path in [&root, &root.join("nested"), &alias] {
            assert!(Workspace::prepare_with_options(path, &[], f.options()).is_err());
            assert!(!f.store.exists());
        }
    }
}

#[test]
fn audit_selection_growth() {
    let cancel = AtomicBool::new(false);
    let root = Path::new("/dummy");
    let mut paths = (0..8_000)
        .map(|i| PathBuf::from(format!("p-{i:05}")))
        .collect::<Vec<_>>();
    let expected = paths.clone();
    paths.extend(expected.iter().map(|path| path.join("nested/file")));
    paths.extend([expected[0].clone(), expected[0].join("nested")]);
    paths.reverse();
    assert_eq!(
        normalize_selection(root, &paths, 20_000, &cancel).unwrap(),
        expected
    );
    assert!(normalize_selection(root, &paths, 8_000, &cancel).is_err());
    cancel.store(true, Ordering::Release);
    assert_eq!(
        normalize_selection(root, &paths, 20_000, &cancel)
            .unwrap_err()
            .kind(),
        io::ErrorKind::Interrupted
    );
}

#[test]
fn cancelled_or_over_limit_selection_does_not_create_a_copy() {
    let f = Fixture::new();
    let mut options = f.options();
    options.max_entries = 1;
    let cancel = AtomicBool::new(false);
    let paths = [f.source.join("missing/a"), f.source.join("missing/b")];
    let err = Workspace::prepare(&f.source, &paths, options.clone(), &cancel).unwrap_err();
    assert_eq!(err.to_string(), crate::tr::workspace::TASK_ITEM_LIMIT.get());
    cancel.store(true, Ordering::Release);
    assert_eq!(
        Workspace::prepare(&f.source, &[], options, &cancel)
            .unwrap_err()
            .kind(),
        io::ErrorKind::Interrupted
    );
    assert!(!f.store.exists());
}

#[test]
fn retry_allows_only_an_empty_real_client_scratch_directory() {
    let fixture = Fixture::new();
    fixture.write("item", "fixture only");
    let ws = fixture.prepare();
    let scratch = ws.working_root.join(".rove-tmp");
    let cancel = AtomicBool::new(false);
    symlink(&fixture.source, &scratch).unwrap();
    assert!(ws.verify_initial_copy(&cancel).is_err());
    fs::remove_file(&scratch).unwrap();
    fs::create_dir(&scratch).unwrap();
    ws.verify_initial_copy(&cancel).unwrap();
    fs::write(scratch.join("unexpected"), "fixture only").unwrap();
    assert!(ws.verify_initial_copy(&cancel).is_err());
}
