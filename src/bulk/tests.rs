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
