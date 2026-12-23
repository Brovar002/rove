use super::{Case, Preview, SERIAL, Settings, apply, preview, transact};
use crate::files::{self, FileEntry};
use std::fs;
use std::os::unix::fs::symlink;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

struct Fixture(PathBuf);
impl Fixture {
    fn new(names: &[&str]) -> Self {
        let path = std::env::temp_dir().join(format!(
            "rove-bulk-{}-{}",
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        for name in names {
            fs::write(path.join(name), name).unwrap();
        }
        Self(path)
    }
    fn entries(&self, names: &[&str]) -> Vec<FileEntry> {
        let entries = files::read_directory(&self.0, true).unwrap();
        names
            .iter()
            .map(|name| {
                entries
                    .iter()
                    .find(|entry| &entry.name == name)
                    .unwrap()
                    .clone()
            })
            .collect()
    }
    fn plan(&self, names: &[&str], pattern: &str) -> Preview {
        preview(
            &self.entries(names),
            &Settings {
                pattern: pattern.into(),
                ..Settings::default()
            },
            &AtomicBool::new(false),
        )
        .unwrap()
    }
    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.0.join(name)).unwrap()
    }
    fn count(&self) -> usize {
        fs::read_dir(&self.0).unwrap().count()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn template_respects_panel_order_unicode_extensions_and_dotfiles() {
    let root = Fixture::new(&["Фото.tar.GZ", ".env", "Z"]);
    fs::create_dir(root.0.join("dir.rs")).unwrap();
    let entries = root.entries(&["Z", "Фото.tar.GZ", "dir.rs", ".env"]);
    let settings = Settings {
        pattern: "{{{n}}} {name}{ext}".into(),
        find: "о".into(),
        regex: false,
        replacement: "a".into(),
        case: Case::Upper,
        start: "8".into(),
        digits: "2".into(),
    };
    let plan = preview(&entries, &settings, &AtomicBool::new(false)).unwrap();
    let result: Vec<_> = plan.rows.iter().map(|r| r.new.as_str()).collect();
    assert_eq!(
        result,
        ["{08} Z", "{09} ФAТA.TAR.GZ", "{10} DIR.RS", "{11} .ENV"]
    );
    assert_eq!(plan.changes, 4);
    assert_eq!(root.count(), 4);
}

#[test]
fn swaps_and_cycles_move_originals_without_overwriting() {
    let names = ["002.txt", "003.txt", "001.txt"];
    let root = Fixture::new(&names);
    let plan = root.plan(&names, "{n:03}{ext}");
    assert_eq!(plan.conflicts, 0);
    let moved = apply(&plan).unwrap();
    assert_eq!(moved.len(), 3);
    assert_eq!(root.read("001.txt"), "002.txt");
    assert_eq!(root.read("002.txt"), "003.txt");
    assert_eq!(root.read("003.txt"), "001.txt");
    assert_eq!(root.count(), 3);
}

#[test]
fn case_only_changes_and_broken_symlink_leaves_are_preserved() {
    let root = Fixture::new(&["Mixed.TXT"]);
    symlink("missing", root.0.join("broken")).unwrap();
    let settings = Settings {
        case: Case::Upper,
        ..Settings::default()
    };
    let plan = preview(
        &root.entries(&["Mixed.TXT", "broken"]),
        &settings,
        &AtomicBool::new(false),
    )
    .unwrap();
    apply(&plan).unwrap();
    assert_eq!(root.read("MIXED.TXT"), "Mixed.TXT");
    assert_eq!(
        fs::read_link(root.0.join("BROKEN")).unwrap(),
        PathBuf::from("missing")
    );
    assert_eq!(root.count(), 2);
}

#[test]
fn conflicts_traversal_and_pending_replacements_are_blocked() {
    let root = Fixture::new(&["a", "b", "taken"]);
    for (pattern, conflicts) in [("../bad", 2), ("taken", 2), ("same", 2), ("..", 2)] {
        let plan = root.plan(&["a", "b"], pattern);
        assert_eq!(plan.conflicts, conflicts);
        assert!(apply(&plan).is_err());
    }
    assert_eq!(root.plan(&["a"], "taken").conflicts, 1);
    let plan = root.plan(&["a", "b"], "new-{name}");
    fs::rename(root.0.join("b"), root.0.join("reserved")).unwrap();
    fs::write(root.0.join("b"), "concurrent").unwrap();
    assert!(apply(&plan).is_err());
    assert_eq!(root.read("a"), "a");
    assert_eq!(root.read("b"), "concurrent");
    assert_eq!(root.count(), 4);
}

#[test]
fn publishing_race_rolls_back_both_passes_and_preserves_intruder() {
    let root = Fixture::new(&["a", "b"]);
    let plan = root.plan(&["a", "b"], "new-{name}");
    let result = transact(&plan, |index| {
        if index == 1 {
            fs::write(root.0.join("new-b"), "external").unwrap();
        }
    });
    assert!(result.is_err());
    assert_eq!(root.read("a"), "a");
    assert_eq!(root.read("b"), "b");
    assert_eq!(root.read("new-b"), "external");
    assert_eq!(root.count(), 3);
}
#[test]
fn failed_rollback_never_clobbers_a_concurrent_original() {
    let root = Fixture::new(&["a", "b"]);
    let plan = root.plan(&["a", "b"], "new-{name}");
    let result = transact(&plan, |index| {
        if index == 1 {
            fs::write(root.0.join("a"), "new-a").unwrap();
            fs::write(root.0.join("new-b"), "new-b").unwrap();
        }
    });
    let error = result.unwrap_err();
    assert!(error.contains(".rove-rename-"));
    assert_eq!(root.read("a"), "new-a");
    assert_eq!(root.read("b"), "b");
    assert_eq!(root.read("new-b"), "new-b");
    let recovery = fs::read_dir(&root.0)
        .unwrap()
        .flatten()
        .find(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with(".rove-rename-")
        })
        .unwrap();
    assert_eq!(fs::read_to_string(recovery.path().join("0")).unwrap(), "a");
}

#[test]
fn regex_is_opt_in_and_expands_named_and_numeric_groups_in_the_stem() {
    let root = Fixture::new(&["Фото-047.JPEG"]);
    let entries = root.entries(&["Фото-047.JPEG"]);
    let mut settings = Settings {
        find: r"^(\p{L}+)-(?P<num>\d+)$".into(),
        replacement: "№${num}_$1-$$".into(),
        ..Settings::default()
    };
    let run = |s: &Settings| preview(&entries, s, &AtomicBool::new(false));
    assert_eq!(run(&settings).unwrap().changes, 0);
    settings.regex = true;
    let plan = run(&settings).unwrap();
    assert_eq!(plan.rows[0].new, "№047_Фото-$.JPEG");
    settings.replacement = "$7".into();
    assert!(run(&settings).is_err());
    settings.replacement = "${missing}".into();
    assert!(run(&settings).is_err());
    settings.replacement = "../$1".into();
    assert_eq!(run(&settings).unwrap().conflicts, 1);
    settings.find = "(invalid".into();
    assert!(run(&settings).is_err());
    assert_eq!(root.read("Фото-047.JPEG"), "Фото-047.JPEG");
}

#[test]
fn metadata_reads_are_lazy_cached_and_invalidated_on_in_place_change() {
    let root = Fixture::new(&["photo.png"]);
    let path = root.0.join("photo.png");
    image::RgbImage::new(8, 6).save(&path).unwrap();
    let entries = root.entries(&["photo.png"]);
    let cache = super::Cache::default();
    let run = |pattern: &str| {
        super::preview_cached(
            &entries,
            &Settings {
                pattern: pattern.into(),
                ..Settings::default()
            },
            &AtomicBool::new(false),
            &cache,
        )
        .unwrap()
    };
    let plain = run("{name}-{n}{ext}");
    assert_eq!(plain.rows[0].new, "photo-001.png");
    let size_only = run("{size}{ext}");
    assert_eq!(
        size_only.rows[0].new,
        format!("{}.png", path.metadata().unwrap().len())
    );
    assert!(cache.0.lock().unwrap().is_empty());
    let info = run("{date}_{time}_{width}x{height}_{size}{ext}");
    let size = path.metadata().unwrap().len();
    assert!(info.rows[0].new.ends_with(&format!("_8x6_{size}.png")));
    assert_eq!(cache.0.lock().unwrap().len(), 1);
    let date = run("{year}-{month}-{day}_{modified}{ext}");
    assert_eq!(&date.rows[0].new[..10], &date.rows[0].new[11..21]);
    assert_eq!(run("{camera}{ext}").conflicts, 1);
    fs::write(&path, "1234").unwrap();
    assert!(apply(&info).is_err());
    assert_eq!(run("{size}{ext}").rows[0].new, "4.png");
    assert_eq!(run("{width}{ext}").conflicts, 1);
    assert_eq!(root.read("photo.png"), "1234");
}

#[test]
fn metadata_cache_keeps_hard_link_names_distinct() {
    let root = Fixture::new(&[]);
    let path = root.0.join("photo.png");
    image::RgbImage::new(4, 3).save(&path).unwrap();
    fs::hard_link(&path, root.0.join("other.txt")).unwrap();
    let plan = root.plan(&["other.txt", "photo.png"], "{width}{ext}");
    assert_eq!(plan.conflicts, 1);
    assert_eq!(plan.rows[1].new, "4.png");
}

#[test]
fn metadata_tokens_will_not_follow_a_symlink() {
    let root = Fixture::new(&["original"]);
    symlink("original", root.0.join("link")).unwrap();
    let plan = root.plan(&["link"], "copy-{size}");
    assert_eq!(plan.conflicts, 1);
    assert!(apply(&plan).is_err());
    assert_eq!(root.count(), 2);
}

#[test]
fn named_templates_round_trip_all_settings_and_reject_invalid_values() {
    let mut preset = super::Preset {
        name: "Каталог".into(),
        settings: Settings {
            pattern: "{date}_{name}_{n}{ext}".into(),
            find: "([0-9]+)".into(),
            replacement: "v$1".into(),
            start: "4".into(),
            digits: "2".into(),
            case: Case::Upper,
            regex: true,
        },
    };
    let json = serde_json::to_string(&preset).unwrap();
    assert_eq!(
        serde_json::from_str::<super::Preset>(&json).unwrap(),
        preset
    );
    assert!(preset.valid());
    for name in ["", " ", "name\nextra", &"ю".repeat(49)] {
        preset.name = name.into();
        assert!(!preset.valid());
    }
    preset.name = "Dates".into();
    preset.settings.pattern = "{unknown}".into();
    assert!(!preset.valid());
    preset.settings.pattern = "{name}".into();
    preset.settings.find = "[".into();
    assert!(!preset.valid());
}

#[test]
fn undo_reverses_cycles_and_respects_cancellation() {
    let names = ["002.txt", "003.txt", "001.txt"];
    let root = Fixture::new(&names);
    let plan = root.plan(&names, "{n}{ext}");
    apply(&plan).unwrap();
    let mut undo = super::Undo::from_preview(&plan);
    assert_eq!(undo.len(), 3);
    assert!(undo.apply(&AtomicBool::new(true)).is_err());
    assert_eq!(root.read("001.txt"), "002.txt");
    let restored = undo.apply(&AtomicBool::new(false)).unwrap();
    assert_eq!(restored.len(), 3);
    assert_eq!(undo.len(), 0);
    for name in names {
        assert_eq!(root.read(name), name);
    }
    assert_eq!(root.count(), 3);
}

#[test]
fn undo_refuses_a_replacement_edit_or_conflicting_original() {
    for case in ["replaced", "edited", "occupied"] {
        let root = Fixture::new(&["a", "b"]);
        let plan = root.plan(&["a", "b"], "new-{name}");
        apply(&plan).unwrap();
        let mut undo = super::Undo::from_preview(&plan);
        let b = root.0.join("new-b");
        match case {
            "replaced" => {
                fs::rename(&b, root.0.join("aside")).unwrap();
                fs::write(&b, "z").unwrap();
            }
            "edited" => fs::write(&b, "newer contents").unwrap(),
            _ => fs::write(root.0.join("b"), "concurrent").unwrap(),
        }
        let cancel = AtomicBool::new(false);
        assert!(undo.apply(&cancel).is_err());
        assert_eq!(undo.len(), 2);
        assert_eq!(root.read("new-a"), "a");
        assert!(!root.0.join("a").exists());
        if case == "occupied" {
            assert_eq!(root.read("b"), "concurrent");
            assert_eq!(root.read("new-b"), "b");
            fs::remove_file(root.0.join("b")).unwrap();
            undo.apply(&cancel).unwrap();
            assert_eq!(root.read("a"), "a");
            assert_eq!(root.read("b"), "b");
        }
    }
}

#[test]
fn oversized_rename_never_starts_an_action_that_cannot_be_undone() {
    let root = Fixture::new(&["a"]);
    let entry = root.entries(&["a"]).remove(0);
    let cancel = AtomicBool::new(false);
    let oversized = super::MAX_ACTIONS + 1;
    let message = crate::tr::organize::LIMIT.get();
    let result = preview(&vec![entry; oversized], &Settings::default(), &cancel);
    assert_eq!(result.err().as_deref(), Some(message));
    let mut plan = root.plan(&["a"], "b");
    plan.changes = oversized;
    assert_eq!(apply(&plan).err().as_deref(), Some(message));
    assert_eq!(root.read("a"), "a");
    assert_eq!(root.count(), 1);
}

#[test]
fn preview_distinguishes_capture_fallback_from_an_explicit_file_date() {
    let source = Fixture::new(&["empty.jpg"]);
    let inferred = source.plan(&["empty.jpg"], "{year}-{month}-{day}{ext}");
    let explicit = source.plan(&["empty.jpg"], "{modified}{ext}");
    assert_eq!(inferred.rows[0].new, explicit.rows[0].new);
    assert!(inferred.rows[0].fallback);
    assert!(!explicit.rows[0].fallback);
}

#[test]
fn unwinding_during_publication_rolls_back_both_passes() {
    let names = ["first.txt", "second.txt"];
    let f = Fixture::new(&names);
    for step in 0..names.len() {
        let p = f.plan(&names, "new-{name}{ext}");
        let hit = std::panic::catch_unwind(|| {
            transact(&p, |index| {
                if step == index {
                    panic!("injected interruption");
                }
            })
        });
        assert!(hit.is_err());
        assert_eq!(f.count(), 2);
        for name in names {
            assert_eq!(f.read(name), name);
        }
    }
}

const CYCLE: [&str; 3] = ["002.txt", "003.txt", "001.txt"];

#[test]
#[ignore = "child process for abrupt exit during batch rename"]
fn batch_child() {
    let Some(kind) = std::env::var_os("ROVE_TEST_TRANSFER_CHILD") else {
        return;
    };
    if kind == "recover" {
        use crate::operations::recovery::{discover, restore};
        restore(&discover().unwrap().remove(0)).unwrap();
        panic!("recovery did not exit at checkpoint");
    }
    let f = std::mem::ManuallyDrop::new(Fixture(std::env::current_dir().unwrap().join("files")));
    let plan = f.plan(&CYCLE, "{n:03}{ext}");
    if kind == "undo" {
        super::Undo(plan).apply(&AtomicBool::new(false)).unwrap();
    } else {
        apply(&plan).unwrap();
    }
    panic!("worker did not exit at checkpoint");
}

fn interrupted_cycle(step: &str, kind: &str) -> Fixture {
    let root = Fixture::new(&[]);
    let files = root.0.join("files");
    fs::create_dir(&files).unwrap();
    for name in CYCLE {
        fs::write(files.join(name), name).unwrap();
    }
    crash(&root, step, kind);
    root
}

fn crash(root: &Fixture, step: &str, kind: &str) {
    let result = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "bulk::engine::tests::batch_child",
            "--ignored",
            "--nocapture",
        ])
        .env_clear()
        .current_dir(&root.0)
        .env("HOME", &root.0)
        .env("TMPDIR", &root.0)
        .env("ROVE_STATE_DIR", root.0.join("state"))
        .env("ROVE_TEST_TRANSFER_CHILD", kind)
        .env("ROVE_TEST_CRASH_POINT", step)
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(73), "{step} {kind}: {result:?}");
}

#[test]
fn interrupted_cycles_and_undo_restore_every_slot_after_restart() {
    use crate::operations::recovery::{Status, discover_in, restore};
    for kind in ["rename", "undo"] {
        for step in [
            "staged-0",
            "staged-1",
            "staged-2",
            "published-0",
            "published-1",
            "published-2",
        ] {
            let root = interrupted_cycle(step, kind);
            let store = root.0.join("state/recovery");
            let mut items = discover_in(&store).unwrap();
            let files = root.0.join("files");
            if step == "published-2" {
                assert!(items.is_empty());
                for (i, name) in CYCLE.iter().enumerate() {
                    assert_eq!(
                        fs::read_to_string(files.join(format!("{:03}.txt", i + 1))).unwrap(),
                        *name
                    );
                }
                continue;
            }
            assert_eq!(items.len(), 1);
            let item = items.remove(0);
            assert!(item.is_batch());
            assert_eq!(item.state, Status::Recoverable);
            restore(&item).unwrap();
            assert!(restore(&item).is_err());
            assert!(discover_in(&store).unwrap().is_empty());
            for name in CYCLE {
                assert_eq!(fs::read_to_string(files.join(name)).unwrap(), name);
            }
            assert_eq!(fs::read_dir(files).unwrap().count(), CYCLE.len());
        }
    }
}

#[test]
fn recovery_rechecks_the_whole_cycle_before_touching_published_names() {
    use crate::operations::recovery::{Status, discover_in, restore};
    for intruder in ["002.txt", "001.txt"] {
        let root = interrupted_cycle("published-0", "rename");
        let store = root.0.join("state/recovery");
        let item = discover_in(&store).unwrap().remove(0);
        let path = root.0.join("files").join(intruder);
        fs::write(&path, "user edit").unwrap();
        assert!(restore(&item).is_err());
        assert_eq!(fs::read_to_string(path).unwrap(), "user edit");
        assert_eq!(discover_in(&store).unwrap()[0].state, Status::Changed);
        assert!(root.0.join("files/001.txt").exists());
        assert_eq!(fs::read_dir(&item.held).unwrap().count(), 2);
    }
}

#[test]
fn interrupted_recovery_can_be_restarted_at_each_rename_boundary() {
    use crate::operations::recovery::{Status, discover_in, restore};
    for step in [
        "detached-1",
        "detached-0",
        "restoring",
        "restored-2",
        "restored-1",
        "restored-0",
    ] {
        let root = interrupted_cycle("published-1", "rename");
        crash(&root, step, "recover");
        let store = root.0.join("state/recovery");
        let mut items = discover_in(&store).unwrap();
        if step == "restored-0" {
            assert!(items.is_empty());
        } else {
            assert_eq!(items.len(), 1);
            let item = items.remove(0);
            assert_eq!(item.state, Status::Recoverable);
            restore(&item).unwrap();
        }
        assert!(discover_in(&store).unwrap().is_empty());
        for name in CYCLE {
            assert_eq!(
                fs::read_to_string(root.0.join("files").join(name)).unwrap(),
                name
            );
        }
    }
}

#[test]
fn a_replaced_slot_or_unexpected_file_prevents_automatic_recovery() {
    use crate::operations::recovery::{Status, discover_in, restore};
    for replace in [false, true] {
        let root = interrupted_cycle("published-0", "rename");
        let store = root.0.join("state/recovery");
        let item = discover_in(&store).unwrap().remove(0);
        let slot = item.held.join("1");
        let saved = root.0.join("saved");
        let foreign = if replace {
            fs::rename(&slot, &saved).unwrap();
            slot.clone()
        } else {
            item.held.join("other")
        };
        fs::write(&foreign, "unrelated").unwrap();
        assert!(restore(&item).is_err());
        assert_eq!(discover_in(&store).unwrap()[0].state, Status::Changed);
        assert_eq!(fs::read_to_string(&foreign).unwrap(), "unrelated");
        assert_eq!(
            fs::read_to_string(if replace { saved } else { slot }).unwrap(),
            "003.txt"
        );
        assert_eq!(
            fs::read_to_string(root.0.join("files/001.txt")).unwrap(),
            "002.txt"
        );
    }
}
