use super::*;
use std::sync::atomic::{AtomicU64, Ordering};
struct Repo(PathBuf);
impl Repo {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "rove-git-mode-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        let repo = Self(path.canonicalize().unwrap());
        repo.run(&[
            "init",
            "--quiet",
            "--template=",
            "--initial-branch=main",
            ".",
        ]);
        repo.run(&["config", "--local", "user.name", "Rove fixture"]);
        repo.run(&["config", "--local", "user.email", "fixture@example.invalid"]);
        repo
    }
    fn run(&self, args: &[&str]) {
        assert!(
            super::super::base_command(&self.0)
                .args(args)
                .status()
                .unwrap()
                .success(),
            "{args:?}"
        );
    }
    fn snap(&self) -> Snapshot {
        snapshot(&self.0).unwrap()
    }
    fn toggle(&self, staged: bool, n: Option<usize>) {
        let s = self.snap();
        let c = s.changes.iter().find(|c| c.staged == staged).unwrap();
        let d = diff(&s, c).unwrap();
        mutate(&s, Action::Toggle(c.clone(), d, n)).unwrap();
    }
    fn initial(&self, text: &str) {
        fs::write(self.0.join("file name.txt"), text).unwrap();
        self.run(&["add", "--", "file name.txt"]);
        self.run(&["commit", "--quiet", "--no-gpg-sign", "-m", "Initial"]);
    }
}
impl Drop for Repo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn untracked_and_unborn_support_stage_unstage_history_and_commit() {
    let repo = Repo::new();
    let name = "-*.txt";
    let p = repo.0.join(name);
    fs::write(&p, "Привет\n").unwrap();
    assert_eq!(repo.snap().changes[0].code, '?');
    repo.toggle(false, None);
    assert!(repo.snap().changes[0].staged);
    repo.toggle(true, None);
    assert_eq!(fs::read_to_string(&p).unwrap(), "Привет\n");
    repo.toggle(false, None);
    mutate(&repo.snap(), Action::Commit("Add greeting".into())).unwrap();
    let snap = repo.snap();
    assert!(snap.changes.is_empty());
    let commits = history(&snap, &p).unwrap();
    assert_eq!(commits[0].title, "Add greeting");
    assert!(show(&snap, &commits[0]).unwrap().contains("+Привет"));
}

#[test]
fn stage_unstage_hunks_unchanged_worktree_and_reject_stale_patch() {
    let repo = Repo::new();
    let before = (0..60).map(|i| format!("Line {i}\n")).collect::<String>();
    repo.initial(&before);
    let path = repo.0.join("file name.txt");
    let after = before
        .replace("Line 5\n", "New\nFirst\n")
        .replace("Line 41\n", "Second\n");
    fs::write(&path, &after).unwrap();
    let snap = repo.snap();
    let c = &snap.changes[0];
    let d = diff(&snap, c).unwrap();
    assert_eq!(d.hunks.len(), 2);
    mutate(&snap, Action::Toggle(c.clone(), d.clone(), Some(1))).unwrap();
    assert!(mutate(&snap, Action::Toggle(c.clone(), d, Some(0))).is_err());
    let both = repo.snap();
    assert_eq!(both.changes.len(), 2);
    let staged = diff(&both, both.changes.iter().find(|r| r.staged).unwrap()).unwrap();
    assert!(staged.text.contains("+Second"));
    assert!(!staged.text.contains("+First"));
    repo.toggle(true, Some(0));
    let s = repo.snap();
    let c = &s.changes[0];
    let d = diff(&s, c).unwrap();
    assert_eq!(d.hunks.len(), 2);
    assert_eq!(fs::read_to_string(&path).unwrap(), after);
    fs::write(path, "concurrent").unwrap();
    assert!(mutate(&s, Action::Toggle(c.clone(), d, Some(0))).is_err());
}

#[test]
fn switch_stash_save_and_restore_keeps_stash_and_untracked() {
    let repo = Repo::new();
    repo.initial("original");
    repo.run(&["branch", "feature"]);
    fs::write(repo.0.join("file name.txt"), "unstaged").unwrap();
    fs::write(repo.0.join("untracked"), "extra").unwrap();
    let backups = [
        repo.0.join(".rove-ai-recovery-42/journal.json"),
        repo.0.join("nested/.rove-sync-backup-42/file.txt"),
        repo.0.join(".rove-operation-1-2-3/previous/report"),
        repo.0.join("nested/.rove-sftp-edit-42/original"),
        repo.0.join(".rove-sftp-trash-42/file"),
        repo.0.join(".rove-rename-42/item"),
        repo.0.join(".rove-zip-123/version.zip"),
        repo.0.join("nested/.rove-archive-abc/content"),
    ];
    for backup in &backups {
        fs::create_dir_all(backup.parent().unwrap()).unwrap();
        fs::write(backup, "backup").unwrap();
    }
    assert_eq!(repo.snap().changes.len(), 2);
    assert!(mutate(&repo.snap(), Action::Switch("feature".into())).is_err());
    mutate(&repo.snap(), Action::SaveStash("Test save".into())).unwrap();
    let stashed = repo.snap();
    for backup in &backups {
        assert_eq!(fs::read_to_string(backup).unwrap(), "backup");
    }
    assert!(stashed.changes.is_empty(), "{stashed:?}");
    assert_eq!(stashed.stashes.len(), 1);
    assert!(
        stash_diff(&stashed, &stashed.stashes[0])
            .unwrap()
            .contains("extra")
    );
    mutate(&stashed, Action::Switch("feature".into())).unwrap();
    let on_branch = repo.snap();
    assert_eq!(on_branch.branch, "feature");
    mutate(&on_branch, Action::ApplyStash(stashed.stashes[0].clone())).unwrap();
    assert_eq!(
        fs::read_to_string(repo.0.join("untracked")).unwrap(),
        "extra"
    );
    assert_eq!(repo.snap().stashes.len(), 1);
}

#[test]
fn conflict_resolves_with_backup_and_refuses_unedited_markers() {
    let repo = Repo::new();
    repo.initial("base\n");
    repo.run(&["switch", "-q", "-c", "feature"]);
    repo.initial("feature\n");
    repo.run(&["switch", "-q", "main"]);
    repo.initial("main\n");
    assert!(
        !super::super::base_command(&repo.0)
            .args(["merge", "--quiet", "--no-gpg-sign", "feature"])
            .status()
            .unwrap()
            .success()
    );
    let snap = repo.snap();
    let c = &snap.changes[0];
    assert!(c.conflict);
    let data = conflict(&snap, c).unwrap();
    assert_eq!(data.ours, "main\n");
    assert_eq!(data.theirs, "feature\n");
    assert!(
        mutate(
            &snap,
            Action::Resolve(c.clone(), data.clone(), Side::Manual)
        )
        .is_err()
    );
    mutate(
        &snap,
        Action::Resolve(c.clone(), data.clone(), Side::Theirs),
    )
    .unwrap();
    let backup = fs::read_dir(repo.0.join(".git/rove-recovery"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert_eq!(fs::read_to_string(backup).unwrap(), data.worktree);
    assert_eq!(
        fs::read_to_string(repo.0.join("file name.txt")).unwrap(),
        "feature\n"
    );
    mutate(&repo.snap(), Action::Commit("Resolved".into())).unwrap();
    assert!(repo.snap().changes.is_empty());
}

#[test]
fn refuses_external_drivers_and_outside_paths() {
    let repo = Repo::new();
    assert!(
        history(&snapshot(&repo.0).unwrap(), Path::new("x"))
            .unwrap()
            .is_empty()
    );
    repo.initial("test");
    assert!(history(&repo.snap(), Path::new("../somewhere")).is_err());
    repo.run(&["config", "--local", "filter.custom.clean", "false"]);
    assert!(snapshot(&repo.0).is_err());
}

#[test]
fn history_follows_an_earlier_name_and_renders_the_old_patch() {
    let repo = Repo::new();
    repo.initial("test\n");
    repo.run(&["mv", "file name.txt", "a[b].txt"]);
    repo.run(&["commit", "--quiet", "--no-gpg-sign", "-m", "renamed"]);
    let snapshot = repo.snap();
    let commits = history(&snapshot, Path::new("a[b].txt")).unwrap();
    assert_eq!(commits.len(), 2);
    assert!(
        show(&snapshot, &commits[0])
            .unwrap()
            .contains("rename from file name.txt")
    );
    assert!(show(&snapshot, &commits[1]).unwrap().contains("+test"));
}

#[test]
fn stale_or_dirty_snapshot_cannot_mutate_another_branch() {
    let repo = Repo::new();
    repo.initial("one");
    repo.run(&["branch", "alternative"]);
    let snap = repo.snap();
    fs::write(repo.0.join("file name.txt"), "important").unwrap();
    assert!(mutate(&snap, Action::Switch("alternative".into())).is_err());
    assert_eq!(repo.snap().branch, "main");
    assert_eq!(
        fs::read_to_string(repo.0.join("file name.txt")).unwrap(),
        "important"
    );
}

#[test]
fn stress_git_mixed_changes_keep_literal_paths_and_reject_stale_writes() {
    // All Git commands use Repo's isolated config, local identity and empty template.
    let repo = Repo::new();
    const BATCH: usize = 256;
    let path = |i: usize| format!("batch-{:02}/file [{i:04}]*.txt", i / BATCH);
    for n in 0..16 {
        fs::create_dir(repo.0.join(format!("batch-{n:02}"))).unwrap();
    }
    for i in 0..4 * BATCH {
        fs::write(repo.0.join(path(i)), "baseline\n").unwrap();
    }
    repo.run(&["add", "--", "."]);
    repo.run(&["commit", "--quiet", "--no-gpg-sign", "-m", "Seed"]);
    for i in 0..BATCH {
        fs::write(repo.0.join(path(i)), "in index\n").unwrap();
    }
    repo.run(&["add", "--", "batch-00"]);
    for i in 0..16 * BATCH {
        let file = repo.0.join(path(i));
        if i / BATCH == 3 {
            fs::remove_file(file).unwrap();
        } else {
            fs::write(file, "in worktree\n").unwrap();
        }
    }

    let before = repo.snap();
    assert_eq!(before.changes.len(), 17 * BATCH);
    let count = |code, staged| {
        before
            .changes
            .iter()
            .filter(|c| c.code == code && c.staged == staged)
            .count()
    };
    assert_eq!(count('M', true), BATCH);
    assert_eq!(count('M', false), 3 * BATCH);
    assert_eq!(count('D', false), BATCH);
    assert_eq!(count('?', false), 12 * BATCH);
    let index = repo.0.join(".git/index");
    let index_before = fs::read(&index).unwrap();
    let target = PathBuf::from(path(BATCH - 1));
    let entry = before
        .changes
        .iter()
        .find(|c| c.path == target && !c.staged)
        .unwrap();
    let preview = diff(&before, entry).unwrap();
    assert!(preview.text.contains("-in index\n+in worktree"));
    assert_eq!(before, repo.snap());
    fs::write(repo.0.join(&target), "later edit\n").unwrap();
    assert!(mutate(&before, Action::Toggle(entry.clone(), preview, None)).is_err());
    assert_eq!(fs::read(index).unwrap(), index_before);
    assert_eq!(fs::read(repo.0.join(target)).unwrap(), b"later edit\n");
}

#[test]
fn stress_git_change_limit_includes_conflicts_and_both_sides_of_the_index() {
    use std::io::Write;
    let mut status = Vec::new();
    for i in 0..25_000 {
        write!(status, "MM file {i}\0").unwrap();
    }
    assert_eq!(relative_records(&status).unwrap().len(), 50_000);
    // A conflict must pass through the same limit as a staged or unstaged row.
    status.extend_from_slice(b"UU conflicted\0");
    assert_eq!(
        relative_records(&status).err().as_deref(),
        Some(tr::git::CHANGE_LIMIT.get())
    );
}

#[test]
fn audit_git_file_to_folder() {
    let repo = Repo::new();
    repo.initial("original");
    let path = repo.0.join("file name.txt");
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    fs::write(path.join("child"), "unreviewed").unwrap();
    let before = repo.snap();
    let deleted = before
        .changes
        .iter()
        .find(|c| c.code == 'D' && !c.staged)
        .unwrap();
    let preview = diff(&before, deleted).unwrap();
    assert!(preview.text.contains("-original"));
    assert!(!preview.text.contains("unreviewed"));
    mutate(&before, Action::Toggle(deleted.clone(), preview, None)).unwrap();
    let after = repo.snap();
    let staged: Vec<_> = after.changes.iter().filter(|c| c.staged).collect();
    assert_eq!(staged.len(), 1);
    assert_eq!(staged[0].path, deleted.path);
    assert_eq!(staged[0].code, 'D');
    repo.toggle(true, None);
    assert_eq!(repo.snap().changes, before.changes);
    assert_eq!(fs::read(path.join("child")).unwrap(), b"unreviewed");

    // A restore for the old path would also unstage the new child.
    repo.run(&["add", "--", "file name.txt"]);
    let both = repo.snap();
    let parent = both
        .changes
        .iter()
        .find(|c| c.code == 'D' && c.staged)
        .unwrap();
    assert!(
        mutate(
            &both,
            Action::Toggle(parent.clone(), diff(&both, parent).unwrap(), None)
        )
        .is_err()
    );
    assert_eq!(repo.snap(), both);
}

#[test]
fn audit_staged_gitlink() {
    let repo = Repo::new();
    repo.initial("a");
    let oid = repo.snap().head.unwrap();
    repo.run(&["config", "--local", "diff.ignoreSubmodules", "all"]);
    repo.run(&[
        "update-index",
        "--add",
        "--cacheinfo",
        &format!("160000,{oid},dep"),
    ]);
    let link_only = repo.snap();
    assert!(
        link_only
            .changes
            .iter()
            .any(|c| c.staged && c.path == Path::new("dep"))
    );
    fs::write(repo.0.join("file name.txt"), "second").unwrap();
    repo.run(&["add", "--", "file name.txt"]);
    let both = repo.snap();
    assert_eq!(both.changes.iter().filter(|c| c.staged).count(), 2);
    let link = both
        .changes
        .iter()
        .find(|c| c.staged && c.path == Path::new("dep"))
        .unwrap();
    let preview = diff(&both, link).unwrap();
    assert!(preview.text.contains("160000"));
    assert!(preview.text.contains(&format!("Subproject commit {oid}")));
    assert!(preview.hunks.is_empty());
    mutate(&both, Action::Toggle(link.clone(), preview, None)).unwrap();
    let remaining = repo.snap().changes;
    assert_eq!(remaining.len(), 1);
    assert!(remaining[0].staged && remaining[0].path == Path::new("file name.txt"));
}
