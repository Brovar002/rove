use super::{Sort, Tab, remove_tab};
use crate::files::{FileEntry, FileKind};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

pub(super) fn entry(name: &str, is_dir: bool, size: u64) -> FileEntry {
    FileEntry {
        path: Path::new("/test").join(name),
        name: name.into(),
        identity: None,
        mode: None,
        is_dir,
        is_symlink: false,
        size,
        modified: None,
        kind: if is_dir {
            FileKind::Directory
        } else {
            FileKind::Other
        },
    }
}

#[test]
fn closing_a_tab_keeps_a_valid_selection_before_focus_changes() {
    for (mut active, closed, expected_id) in [(2, 2, 1), (2, 0, 2), (1, 1, 2), (1, 2, 1)] {
        let mut tabs: Vec<_> = (0..3).map(|id| Tab::new(id, "/test".into())).collect();
        assert!(remove_tab(&mut tabs, &mut active, closed));
        assert_eq!(tabs.len(), 2);
        assert_eq!(tabs[active].id, expected_id);
    }
}

#[test]
fn closing_an_invalid_or_only_tab_leaves_the_pane_unchanged() {
    let mut tabs = vec![Tab::new(1, "/one".into()), Tab::new(2, "/two".into())];
    let mut active = 1;
    assert!(!remove_tab(&mut tabs, &mut active, 2));
    assert_eq!(tabs[active].id, 2);
    assert!(remove_tab(&mut tabs, &mut active, 1));
    assert!(!remove_tab(&mut tabs, &mut active, 0));
    assert_eq!(tabs[active].id, 1);
}

#[test]
fn palette_finds_both_translations_and_displays_only_the_selected_language() {
    let message = crate::tr::navigation::INTERFACE_LANGUAGE;
    for alias in message.variants() {
        let selected: Vec<_> = super::commands(&alias.to_uppercase(), &Default::default())
            .filter(|(action, _, _)| matches!(action, super::Command::Language))
            .map(|(_, label, _)| label)
            .collect();
        assert_eq!(selected, [message.get()]);
    }
}

#[test]
fn local_file_tools_are_discoverable_in_both_languages_without_new_function_keys() {
    use super::{
        Command,
        catalog::{CommandContext, Location::*},
        command_list,
    };
    let local = Some(CommandContext::panes(Local, Local));
    let remote = Some(CommandContext::panes(Remote, Local));
    let keys = crate::shortcuts::Shortcuts::default();
    for (command, label) in [
        (Command::Organize, crate::tr::organize::TITLE),
        (Command::Duplicates, crate::tr::duplicates::TITLE),
        (Command::BulkRename, crate::tr::common::BATCH_RENAME),
    ] {
        for name in label.variants() {
            assert!(command_list(name, &keys, local).any(|(c, _, _)| c == command));
            assert!(!command_list(name, &keys, remote).any(|(c, _, _)| c == command));
        }
    }
    assert!(command_list("F2", &keys, local).any(|(c, _, _)| c == Command::Rename));
}

#[test]
fn palette_uses_current_function_keys_and_queries_in_any_word_order() {
    use super::{Command, commands};
    use crate::shortcuts::{Shortcut, Shortcuts};
    let mut keys = Shortcuts::default();
    let hits = |query, keys: &Shortcuts| {
        commands(query, keys)
            .map(|(cmd, _, _)| cmd)
            .collect::<Vec<_>>()
    };
    assert_eq!(hits("f5", &keys), [Command::Copy]);
    assert_eq!(hits("cmd+shift+f", &keys), [Command::Search]);
    #[cfg(target_os = "linux")]
    {
        assert_eq!(hits("ctrl+shift+f", &keys), [Command::Search]);
        assert_eq!(hits("ctrl+shift+r", &keys), [Command::BulkRename]);
        assert_eq!(hits("ctrl+alt+r", &keys), [Command::RecordMacro]);
    }
    assert!(hits("  pane   copy ", &keys).contains(&Command::Copy));
    keys.set(3, Shortcut::Git);
    assert_eq!(hits("F5", &keys), [Command::Git]);
    assert!(hits("copy", &keys).contains(&Command::Copy));
    assert!(hits("zzzz-nonsense", &keys).is_empty());
}

#[test]
fn sorting_keeps_directories_first_and_preserves_cursor_identity() {
    let mut tab = Tab::new(1, "/test".into());
    tab.replace_entries(vec![
        entry("zebra", true, 0),
        entry("Alpha", false, 50),
        entry("beta", false, 10),
    ]);
    tab.cursor = Some(2);
    tab.descending = true;
    tab.rebuild();
    let names: Vec<_> = tab
        .visible
        .iter()
        .map(|&index| tab.entries[index].name.as_str())
        .collect();
    assert_eq!(names, ["zebra", "beta", "Alpha"]);
    assert_eq!(tab.current_entry().unwrap().name, "beta");
    tab.sort = Sort::Size;
    tab.rebuild();
    assert_eq!(tab.entries[tab.visible[0]].name, "zebra");
    assert_eq!(tab.current_entry().unwrap().name, "beta");
}

#[test]
fn losing_access_clears_actions_and_retry_restores_the_filtered_view() {
    let mut tab = Tab::new(1, "/test".into());
    tab.filter = "log".into();
    tab.sort = Sort::Size;
    for kind in [
        std::io::ErrorKind::PermissionDenied,
        std::io::ErrorKind::NotFound,
    ] {
        tab.install_entries(vec![entry("log", false, 1), entry("other", false, 2)], true);
        tab.mark_row(0);
        assert!(tab.current_entry().is_some());
        tab.fail_local_read(kind.into());
        assert!(tab.error.is_some() && tab.current_entry().is_none());
        assert!(tab.selection.is_empty() && tab.entries.is_empty() && tab.visible.is_empty());
        assert_eq!(tab.counts, Default::default());
        assert!(tab.unfiltered.is_empty());
        assert_eq!(tab.path, Path::new("/test"));
        tab.error = None;
        tab.install_entries(
            vec![entry("log2", false, 7), entry("other", false, 2)],
            true,
        );
        assert_eq!(tab.visible.len(), 1);
        assert_eq!(tab.current_entry().unwrap().name, "log2");
    }
}

#[test]
fn refresh_preserves_latest_cursor_and_discards_missing_selections() {
    let mut tab = Tab::new(1, "/test".into());
    tab.replace_entries(vec![
        entry("a", false, 0),
        entry("b", false, 0),
        entry("c", false, 0),
    ]);
    tab.cursor = Some(2);
    tab.selection.insert("/test/a".into());
    tab.selection.insert("/test/c".into());
    tab.replace_entries(vec![entry("c", false, 5)]);
    assert_eq!(tab.current_entry().unwrap().name, "c");
    assert_eq!(tab.cursor, Some(0));
    assert_eq!(tab.selection, HashSet::from([PathBuf::from("/test/c")]));
    tab.replace_entries(Vec::new());
    assert!(tab.current_entry().is_none());
    assert!(tab.selection.is_empty());
}

#[test]
fn refresh_follows_renames_only_for_unambiguous_identities() {
    let identified = |name| FileEntry {
        identity: Some((1, 23)),
        ..entry(name, false, 4)
    };
    let mut tab = Tab::new(1, "/test".into());
    tab.replace_entries(vec![identified("old")]);
    tab.cursor = Some(0);
    tab.selection.insert("/test/old".into());
    tab.replace_entries(vec![entry("first", false, 1), identified("renamed")]);
    assert_eq!(tab.current_entry().unwrap().name, "renamed");
    assert_eq!(
        tab.selection,
        HashSet::from([PathBuf::from("/test/renamed")])
    );
    tab.replace_entries(vec![identified("renamed"), identified("link")]);
    tab.replace_entries(vec![identified("other")]);
    assert!(tab.selection.is_empty());
    tab.selection.insert("/test/other".into());
    tab.replace_entries(vec![identified("a"), identified("b")]);
    assert!(tab.selection.is_empty());
}

#[test]
fn filtering_handles_case_empty_results_and_restored_rows() {
    let mut tab = Tab::new(1, "/test".into());
    tab.replace_entries(vec![
        entry("Readme.MD", false, 0),
        entry("Cargo.toml", false, 0),
    ]);
    tab.filter = "README".into();
    tab.rebuild();
    assert_eq!(tab.visible.len(), 1);
    assert_eq!(tab.current_entry().unwrap().name, "Readme.MD");
    tab.filter = "nothing".into();
    tab.rebuild();
    assert!(tab.current_entry().is_none());
    tab.filter.clear();
    tab.rebuild();
    assert_eq!(tab.visible.len(), 2);
}

#[test]
fn preview_info_uses_real_paths_despite_column_sorting() {
    let mut tab = Tab::new(1, "/test".into());
    tab.install_entries(
        vec![
            entry("dir", true, 0),
            entry("a", false, 9),
            entry("B", false, 32),
            entry("b", false, 47),
        ],
        true,
    );
    tab.sort = Sort::Size;
    tab.rebuild();
    assert_eq!(tab.listed_entry(Path::new("/test/b")).unwrap().size, 47);
    assert!(tab.listed_entry(Path::new("/test/dir")).unwrap().is_dir);
    assert!(tab.listed_entry(Path::new("/other/b")).is_none());
}

#[test]
fn extension_sort_preserves_marks_and_directories() {
    let mut tab = Tab::new(1, "/test".into());
    tab.replace_entries(vec![
        entry("file.RS", false, 30),
        entry("zzz", true, 0),
        entry(".config", false, 1),
        entry("notes.md", false, 8),
        entry("app.rs", false, 14),
    ]);
    tab.sort = Sort::Extension;
    tab.rebuild();
    assert_eq!(
        tab.visible
            .iter()
            .map(|&i| tab.entries[i].name.as_str())
            .collect::<Vec<_>>(),
        ["zzz", ".config", "notes.md", "app.rs", "file.RS"]
    );
    tab.cursor = Some(4);
    tab.mark_row(4);
    tab.descending = true;
    tab.rebuild();
    assert_eq!(tab.current_entry().unwrap().name, "file.RS");
    assert_eq!(tab.counts.selected_bytes, 30);
    assert!(tab.entries[tab.visible[0]].is_dir);
}

#[test]
fn cached_order_survives_filter_edits_and_rebuilds_on_refresh() {
    let mut tab = Tab::new(1, "/test".into());
    let mut rows: Vec<_> = (0..256)
        .map(|i| entry(&format!("item{i:03}"), false, i))
        .collect();
    rows.push(entry("ПРИМЕР.rs", false, 1));
    tab.install_entries(rows, true);
    tab.sort = Sort::Size;
    tab.descending = true;
    tab.rebuild();
    tab.mark_row(0);
    tab.filter = "пример".into();
    tab.rebuild();
    assert_eq!(tab.visible, [256]);
    assert_eq!(tab.counts.selected_bytes, 255);
    tab.filter = "ITEM".into();
    tab.rebuild();
    assert_eq!(tab.visible[0], 255);
    let mut changed = tab.entries.as_ref().clone();
    changed[0].size = 512;
    tab.install_entries(changed, true);
    assert_eq!(tab.visible[0], 0);
    tab.filter.clear();
    tab.rebuild();
    assert_eq!(tab.visible.len(), 257);
    assert_eq!(&tab.visible[254..], &[2, 1, 256]);
    tab.descending = false;
    tab.rebuild();
    assert_eq!(&tab.visible[..3], &[1, 256, 2]);
    assert_eq!(tab.counts.selected_bytes, 255);
    let mut changed = tab.entries.as_ref().clone();
    changed.pop();
    tab.install_entries(changed, true);
    assert_eq!(tab.visible.len(), 256);
    assert_eq!(tab.visible[0], 1);
}

#[test]
fn parent_cursor_survives_refresh_and_sorting() {
    let mut tab = Tab::new(1, "/test".into());
    tab.replace_entries(vec![entry("a", false, 1)]);
    assert_eq!(tab.cursor, None);
    tab.sort = Sort::Size;
    tab.rebuild();
    assert_eq!(tab.cursor, None);
    tab.replace_entries(vec![entry("a", false, 2), entry("b", false, 3)]);
    assert_eq!(tab.cursor, None);
}
