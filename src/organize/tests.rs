use super::Preset;
use super::engine::{self, Plan};
use super::rules::{Layout, Rule};
use crate::files;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

static GO: AtomicBool = AtomicBool::new(false);

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "rove-organize-{:x}",
            crate::platform::fs::temporary_nonce()
        ));
        fs::create_dir(&path).unwrap();
        Self(path.canonicalize().unwrap())
    }
    fn put(&self, name: &str) {
        fs::write(self.0.join(name), name.as_bytes()).unwrap();
    }
    fn plan(&self, rule: &str, mask: &str) -> Plan {
        let entries = files::read_directory(&self.0, true).unwrap();
        engine::preview(&entries, &self.0, rule, mask, &GO).unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn preset_rules_are_safe_and_preserve_the_filename() {
    let f = Fixture::new();
    for file in [
        "photo.JPEG",
        "readme.txt",
        "song.flac",
        "image.heic",
        "noExtension",
    ] {
        f.put(file);
    }
    for preset in Layout::CHOICES {
        let [pattern, mask] = preset.values();
        let plan = f.plan(&pattern, &mask);
        assert_eq!(plan.conflicts, 0);
        match preset {
            Layout::Photos => {
                assert_eq!(plan.rows.len(), 2);
                assert!(
                    plan.rows
                        .iter()
                        .all(|r| r.fallback && r.target.components().count() == 3)
                );
            }
            Layout::Downloads => assert_eq!(plan.rows.len(), 5),
            Layout::Documents => assert!(plan.rows[0].target.ends_with("TXT/readme.txt")),
            Layout::Music => assert!(plan.rows[0].target.ends_with("FLAC/song.flac")),
        }
    }
}

#[test]
fn malicious_components_cannot_escape_or_hide_in_recovery_directories() {
    for unsafe_rule in [
        "",
        "{name}",
        "/{name}",
        "../{name}",
        "a/../{name}",
        "./{name}",
        "x//{name}",
        "x/",
        "a/.git/{name}",
        ".rove-operation-x/{name}",
        "a/{bad}",
        "a/{n:0}",
        "a/{n:13}",
        "a/{date",
    ] {
        assert!(Rule::parse(unsafe_rule, "*").is_err(), "{unsafe_rule}");
    }
    let f = Fixture::new();
    f.put("...jpg");
    let plan = f.plan("{name}/new{ext}", "*.jpg");
    assert_eq!(plan.conflicts, 1);
    assert!(engine::apply(&plan, &[true], &GO).is_err());
}

#[test]
fn applies_only_marked_rows_and_undo_preserves_other_files() {
    let f = Fixture::new();
    for file in ["A.PDF", "B.pdf", "keep.zip"] {
        f.put(file);
    }
    let plan = f.plan("library/{type}/{name}-{n:03}{ext}", "*.pdf");
    assert_eq!(plan.rows.len(), 2);
    assert_eq!(plan.filtered, 1);
    assert!(!f.0.join("library").exists());
    let (changes, mut undo) = engine::apply(&plan, &[true, false], &GO).unwrap();
    assert_eq!(changes.len(), 1);
    assert_eq!(undo.len(), 1);
    assert_eq!(
        fs::read(f.0.join("library/PDF/A-001.PDF")).unwrap(),
        b"A.PDF"
    );
    assert!(f.0.join("B.pdf").is_file() && f.0.join("keep.zip").is_file());
    f.put("library/received.txt");
    let moved = undo.apply(&GO).unwrap();
    assert_eq!(moved[0].1, changes[0].0);
    assert_eq!(undo.len(), 0);
    assert!(!f.0.join("library/PDF").exists());
    assert!(f.0.join("library/received.txt").is_file());
}

#[test]
fn occupied_names_and_collisions_are_shown_before_any_changes() {
    let f = Fixture::new();
    f.put("a.txt");
    f.put("b.txt");
    let conflict = f.plan("docs/same.txt", "*.txt");
    assert_eq!(conflict.conflicts, 2);
    assert!(engine::apply(&conflict, &[true, false], &GO).is_err());
    fs::create_dir(f.0.join("docs")).unwrap();
    f.put("docs/a.txt");
    let plan = f.plan("docs/{name}{ext}", "*.txt");
    assert_eq!(plan.conflicts, 1);
    assert!(engine::apply(&plan, &[true, true], &GO).is_err());
    assert_eq!(fs::read(f.0.join("docs/a.txt")).unwrap(), b"docs/a.txt");
}

#[test]
fn concurrent_destination_creation_rolls_back_earlier_moves() {
    let f = Fixture::new();
    f.put("a.txt");
    f.put("b.txt");
    fs::create_dir(f.0.join("docs")).unwrap();
    let plan = f.plan("docs/{name}{ext}", "*.txt");
    f.put("docs/b.txt");
    assert!(engine::apply(&plan, &[true, true], &GO).is_err());
    assert_eq!(fs::read(f.0.join("a.txt")).unwrap(), b"a.txt");
    assert_eq!(fs::read(f.0.join("b.txt")).unwrap(), b"b.txt");
    assert_eq!(fs::read(f.0.join("docs/b.txt")).unwrap(), b"docs/b.txt");
    assert!(!f.0.join("docs/a.txt").exists());
}

#[test]
fn parent_substitution_and_symlinks_never_redirect_the_move() {
    let f = Fixture::new();
    let away = Fixture::new();
    f.put("local");
    fs::create_dir(f.0.join("docs")).unwrap();
    let plan = f.plan("docs/year/{name}", "local");
    fs::rename(f.0.join("docs"), f.0.join("renamed")).unwrap();
    symlink(&away.0, f.0.join("docs")).unwrap();
    assert!(engine::apply(&plan, &[true], &GO).is_err());
    assert_eq!(f.plan("docs/year/{name}", "local").conflicts, 1);
    assert!(!away.0.join("year").exists());
    assert!(f.0.join("local").is_file());
}

#[test]
fn stale_and_cancelled_plans_cannot_move_files() {
    let f = Fixture::new();
    f.put("local");
    let plan = f.plan("more/{name}", "local");
    assert!(engine::apply(&plan, &[true], &AtomicBool::new(true)).is_err());
    fs::write(f.0.join("local"), "changed").unwrap();
    assert!(engine::apply(&plan, &[true], &GO).is_err());
    assert!(!f.0.join("more").exists());
    assert!(f.0.join("local").is_file());
}

#[test]
fn undo_never_replaces_new_files_or_discards_an_edited_target() {
    let f = Fixture::new();
    f.put("one");
    f.put("two");
    let plan = f.plan("more/{name}", "*");
    let (_, mut undo) = engine::apply(&plan, &[true, true], &GO).unwrap();
    f.put("two");
    assert!(undo.apply(&GO).is_err());
    fs::remove_file(f.0.join("two")).unwrap();
    fs::write(f.0.join("more/two"), "edited").unwrap();
    assert!(undo.apply(&GO).is_err());
    assert!(!f.0.join("one").exists());
    assert_eq!(fs::read(f.0.join("more/two")).unwrap(), b"edited");
    assert_eq!(fs::read(f.0.join("more/one")).unwrap(), b"one");
}

#[test]
fn named_rule_roundtrip_and_validation() {
    let mut preset = Preset {
        name: "Receipts".into(),
        pattern: "receipts/{year}/{name}{ext}".into(),
        mask: "*.pdf, *.jpg".into(),
    };
    assert!(preset.valid());
    let data = serde_json::to_string(&preset).unwrap();
    assert_eq!(serde_json::from_str::<Preset>(&data).unwrap(), preset);
    preset.pattern = "../{name}{ext}".into();
    assert!(!preset.valid());
}

#[test]
fn parent_replacement_never_redirects_undo_even_for_a_hard_link() {
    let f = Fixture::new();
    f.put("a");
    let plan = f.plan("group/nested/{name}", "a");
    let (_, mut undo) = engine::apply(&plan, &[true], &GO).unwrap();
    fs::rename(f.0.join("group"), f.0.join("replaced")).unwrap();
    fs::create_dir_all(f.0.join("group/nested")).unwrap();
    fs::hard_link(f.0.join("replaced/nested/a"), f.0.join("group/nested/a")).unwrap();
    assert!(undo.apply(&GO).is_err());
    assert!(!f.0.join("a").exists());
    assert!(f.0.join("group/nested/a").is_file());
    assert!(f.0.join("replaced/nested/a").is_file());
}

#[test]
fn replaced_root_does_not_inherit_the_original_review() {
    let f = Fixture::new();
    let base = f.0.join("base");
    fs::create_dir(&base).unwrap();
    fs::write(base.join("item"), "data").unwrap();
    let files = files::read_directory(&base, true).unwrap();
    let plan = engine::preview(&files, &base, "group/{name}", "*", &GO).unwrap();
    let old = f.0.join("old");
    fs::rename(&base, &old).unwrap();
    fs::create_dir(&base).unwrap();
    fs::hard_link(old.join("item"), base.join("item")).unwrap();
    assert!(engine::apply(&plan, &[true], &GO).is_err());
    assert!(base.join("item").is_file());
    assert!(!base.join("group").exists());
}

#[test]
fn case_and_unicode_folder_aliases_are_detected_before_mkdir() {
    // Exercise both policies even when CI runs on a case-sensitive filesystem.
    let paths = ["Trip", "trip", "Café", "Cafe\u{301}", "Home"].map(PathBuf::from);
    let mut values = engine::folder_aliases(paths.iter(), false)
        .into_values()
        .collect::<Vec<_>>();
    values.sort();
    assert_eq!(values, [false, true, true]);
    let f = Fixture::new();
    f.put("Trip.jpg");
    f.put("trip.png");
    let plan = f.plan("{name}/photo{ext}", "*");
    if crate::platform::fs::case_sensitive(&fs::File::open(&f.0).unwrap()) {
        assert_eq!(plan.conflicts, 0);
    } else {
        assert_eq!(plan.conflicts, 2);
        assert!(engine::apply(&plan, &[true, false], &GO).is_err());
    }
    assert!(!f.0.join("Trip").exists());
}

#[test]
fn generated_components_and_private_inputs_are_blocked_even_when_renamed() {
    for blocked in [
        ".git",
        ".Trash",
        ".Trashes",
        ".tRash-501",
        ".rove-staging",
        ".ROVE-recovery",
    ] {
        let f = Fixture::new();
        // These include ordinary files such as Git worktree pointers.
        f.put(blocked);
        let source = f.plan("group/safe", "*");
        assert_eq!(source.conflicts, 1);
        assert!(engine::apply(&source, &[true], &GO).is_err());
        assert!(f.0.join(blocked).is_file());

        assert!(Rule::parse(&format!("group/{blocked}/item"), "*").is_err());
        assert!(Rule::parse(&format!("group/{blocked}"), "*").is_err());
        let target = Fixture::new();
        let original = format!("{}.txt", blocked.trim_start_matches('.'));
        target.put(&original);
        for pattern in ["group/.{name}/item", "group/.{name}"] {
            let plan = target.plan(pattern, "*");
            assert_eq!(plan.conflicts, 1);
            assert!(engine::apply(&plan, &[true], &GO).is_err());
        }
        assert!(!target.0.join("group").exists());
    }
}

#[test]
fn private_ancestors_are_forbidden_even_through_a_directory_alias() {
    let f = Fixture::new();
    for protected in [
        ".git",
        ".rove-operation-a",
        ".Trashes",
        ".Trash-1000",
        ".Trash",
    ] {
        let dir = f.0.join(protected).join("nested");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("file"), "test").unwrap();
        let alias = f.0.join("alias");
        symlink(f.0.join(protected), &alias).unwrap();
        for path in [&dir, &alias.join("nested")] {
            let entries = files::read_directory(path, true).unwrap();
            assert!(engine::preview(&entries, path, "group/{name}", "*", &GO).is_err());
        }
        fs::remove_file(alias).unwrap();
    }
}

#[test]
fn same_size_edit_with_restored_mtime_blocks_the_whole_reviewed_plan() {
    let f = Fixture::new();
    f.put("first.txt");
    let file = f.0.join("report.txt");
    fs::write(&file, b"old").unwrap();
    let mtime = file.metadata().unwrap().modified().unwrap();
    let plan = f.plan("sorted/{name}{ext}", "*.txt");
    std::thread::sleep(std::time::Duration::from_millis(10));
    fs::write(&file, b"new").unwrap();
    fs::File::open(&file).unwrap().set_modified(mtime).unwrap();
    assert!(engine::apply(&plan, &[true, true], &GO).is_err());
    assert_eq!(fs::read(&file).unwrap(), b"new");
    assert!(f.0.join("first.txt").is_file());
    assert!(!f.0.join("sorted").exists());
}

#[test]
fn refresh_reloads_selected_files_without_adopting_replacements_or_new_files() {
    let f = Fixture::new();
    f.put("first.txt");
    f.put("second.txt");
    let selected = files::read_directory(&f.0, true).unwrap();
    fs::write(f.0.join("first.txt"), "changed contents").unwrap();
    fs::rename(f.0.join("second.txt"), f.0.join("saved")).unwrap();
    f.put("second.txt");
    f.put("third.txt");
    let updated = engine::refresh_selected(&selected, &f.0).unwrap();
    let plan = engine::preview(&updated, &f.0, "sorted/{size}-{name}{ext}", "*.txt", &GO).unwrap();
    assert_eq!(plan.rows.len(), 2);
    assert_eq!(plan.conflicts, 1);
    let marks: Vec<_> = plan.rows.iter().map(|r| r.problem.is_none()).collect();
    let (_, mut undo) = engine::apply(&plan, &marks, &GO).unwrap();
    assert_eq!(
        fs::read(f.0.join("sorted/16-first.txt")).unwrap(),
        b"changed contents"
    );
    assert!(f.0.join("second.txt").exists());
    assert!(f.0.join("third.txt").exists());
    assert_eq!(undo.apply(&GO).unwrap().len(), 1);
}

#[test]
fn organizing_and_undoing_hardlinks_tracks_only_our_renames() {
    let f = Fixture::new();
    f.put("one");
    fs::hard_link(f.0.join("one"), f.0.join("two")).unwrap();
    let plan = f.plan("docs/{name}", "*");
    let (_, mut undo) = engine::apply(&plan, &[true, true], &GO).unwrap();
    assert_eq!(undo.apply(&GO).unwrap().len(), 2);
    assert_eq!(fs::read(f.0.join("one")).unwrap(), b"one");
    assert_eq!(fs::read(f.0.join("two")).unwrap(), b"one");
}

#[test]
fn every_photo_suffix_uses_the_same_header_probe() {
    let f = Fixture::new();
    let [pattern, mask] = Layout::Photos.values();
    for suffix in crate::metadata::PHOTO_SUFFIXES {
        f.put(&format!("unknown.{suffix}"));
    }
    let plan = f.plan(&pattern, &mask);
    assert_eq!(plan.rows.len(), crate::metadata::PHOTO_SUFFIXES.len());
    assert!(plan.rows.iter().all(|r| r.fallback && r.unknown_format));
}
