mod history;
mod performance;
mod projection;
mod reconcile;
pub(crate) mod results;
use crate::everyday::RenameDraft;
use crate::files::{self, FileEntry};
use crate::input::{InputEvent, TextInput};
use crate::operations::{OperationJob, OperationKind, OperationSnapshot};
use crate::session::{SavedSort, SessionState, SessionWriter, WindowState};
use crate::shell::ShellJob;
use crate::transfers::{Manager, Pending};
use crate::viewer::FileViewer;
use crate::workflow::{OperationDraft, TerminalTab};
use gpui::{
    App, AppContext as _, ClickEvent, ClipboardItem, Context, Entity, FocusHandle, KeyBinding,
    Menu, MenuItem, ScrollHandle, ScrollStrategy, Subscription, Timer, UniformListScrollHandle,
    Window, actions,
};
use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

pub(crate) mod automation;
pub(crate) mod catalog;
mod navigation;
use navigation::FileNavigation;

actions!(
    rove,
    [
        UserCommands,
        RecordMacro,
        PlayMacro,
        QuickJump,
        ShowTransfers,
        SidePreview,
        UndoFiles,
        StarFolder,
        OpenPlaces,
        StoreWorkspace,
        OpenSettings,
        Quit,
        Open,
        Parent,
        Back,
        Forward,
        NewTab,
        CloseTab,
        NextPane,
        PreviousTab,
        NextTab,
        FocusPath,
        FocusFilter,
        ToggleHidden,
        Refresh,
        ShowCommands,
        ShowFileMenu,
        FocusShell,
        CancelShell,
        SelectEntry,
        NextCommand,
        PreviousCommand,
        NextCommandPage,
        PreviousCommandPage,
        Escape,
        NextEntry,
        PreviousEntry,
        FirstEntry,
        LastEntry,
        SelectAll,
        Preview,
        EditFile,
        RenameFile,
        RenameMany,
        FindDuplicates,
        OrganizeFiles,
        CompareFolders,
        SyncFolders,
        ConnectSftp,
        DisconnectSftp,
        ServerPermissions,
        PackZip,
        NextArchiveFormat,
        PreviousArchiveFormat,
        OpenArchive,
        FindFiles,
        CopyToClipboard,
        CutToClipboard,
        PasteFromClipboard,
        CopyPath,
        CopyFiles,
        MoveFiles,
        NewDirectory,
        TrashFiles,
        SourcesUp,
        SourcesDown,
        ConflictPrev,
        ConflictNext,
        ExpandTerminal,
        ConfirmOperation,
        CancelOperation,
        OpenTerminal,
        OpenGit,
        OpenCodex,
        OpenCodexTerminal,
        OpenClaude,
        ClaudeTask,
        CloseTerminal,
        NextTerminal,
        RunInTerminal,
        SortName,
        SortExtension,
        SortSize,
        SortModified
    ]
);

#[derive(Clone, PartialEq, Debug, gpui::Action)]
#[action(namespace = rove, no_json)]
pub(crate) struct FunctionKey(pub usize);

#[derive(Clone, PartialEq, Debug, gpui::Action)]
#[action(namespace = rove, no_json)]
pub(crate) struct FileTabSlot(pub usize);

pub(crate) const TAB_KEYS: [&str; 9] = [
    "cmd-1", "cmd-2", "cmd-3", "cmd-4", "cmd-5", "cmd-6", "cmd-7", "cmd-8", "cmd-9",
];

pub(crate) fn file_enter_binding() -> KeyBinding {
    KeyBinding::new(
        "enter",
        Open,
        Some("RoveFiles && !RoveTextInput && !RoveModal"),
    )
}

pub fn init(cx: &mut App) {
    crate::workflow_ui::controls::init(cx);
    let manager = Some(
        "Rove && !RoveTerminal && !RoveViewer && !RoveEditor && !RoveSearch && !RoveBulk && !RoveOrganize && !RoveDuplicates && !RoveCompare && !RoveRemote && !RoveGit && !RoveAI && !RoveModal",
    );
    let files = Some(
        "Rove && !RoveTextInput && !RoveTerminal && !RoveViewer && !RoveEditor && !RoveSearch && !RoveBulk && !RoveOrganize && !RoveDuplicates && !RoveCompare && !RoveRemote && !RoveGit && !RoveAI && !RoveModal",
    );
    // Restrict numbered slots to the file panes. Agents owns ⌘1…⌘4 and
    // the PTY, text fields and modal windows keep their own bindings.
    cx.bind_keys(
        TAB_KEYS
            .iter()
            .enumerate()
            .map(|(i, key)| KeyBinding::new(&crate::keymap::binding(key), FileTabSlot(i), files)),
    );
    cx.bind_keys([
        KeyBinding::new("secondary-shift-u", UserCommands, files),
        KeyBinding::new(crate::keymap::RECORD, RecordMacro, files),
        KeyBinding::new(crate::keymap::PLAY, PlayMacro, files),
        KeyBinding::new("shift-f10", ShowFileMenu, files),
        KeyBinding::new("secondary-g", OpenGit, files),
        KeyBinding::new("secondary-shift-a", OpenCodex, manager),
        KeyBinding::new("secondary-p", QuickJump, files),
        KeyBinding::new("ctrl-q", SidePreview, files),
        KeyBinding::new("f12", ShowTransfers, manager),
        KeyBinding::new("secondary-z", UndoFiles, files),
        KeyBinding::new("secondary-d", StarFolder, files),
        KeyBinding::new("secondary-b", OpenPlaces, files),
        KeyBinding::new("secondary-shift-b", StoreWorkspace, files),
        KeyBinding::new("secondary-,", OpenSettings, files),
        KeyBinding::new("f2", FunctionKey(0), manager),
        KeyBinding::new("secondary-shift-r", RenameMany, files),
        KeyBinding::new("ctrl-m", RenameMany, files),
        KeyBinding::new("secondary-shift-o", OrganizeFiles, files),
        KeyBinding::new("secondary-shift-d", CompareFolders, files),
        KeyBinding::new("secondary-shift-y", SyncFolders, files),
        KeyBinding::new("secondary-shift-s", ConnectSftp, files),
        KeyBinding::new("secondary-i", ServerPermissions, files),
        KeyBinding::new("alt-f5", PackZip, files),
        KeyBinding::new("tab", NextArchiveFormat, Some("RovePack")),
        KeyBinding::new("shift-tab", PreviousArchiveFormat, Some("RovePack")),
        KeyBinding::new("ctrl-pagedown", OpenArchive, files),
        KeyBinding::new("shift-f6", RenameFile, files),
        KeyBinding::new("secondary-shift-f", FindFiles, manager),
        KeyBinding::new("alt-f7", FindFiles, manager),
        KeyBinding::new("secondary-c", CopyToClipboard, files),
        KeyBinding::new("secondary-x", CutToClipboard, files),
        KeyBinding::new("secondary-v", PasteFromClipboard, files),
        KeyBinding::new(crate::keymap::QUIT, Quit, None),
        KeyBinding::new("ctrl-f3", SortName, files),
        KeyBinding::new("ctrl-f4", SortExtension, files),
        KeyBinding::new("ctrl-f6", SortSize, files),
        KeyBinding::new("ctrl-f5", SortModified, files),
        KeyBinding::new("alt-enter", RunInTerminal, manager),
        KeyBinding::new("f5", FunctionKey(3), manager),
        KeyBinding::new("f6", FunctionKey(4), manager),
        KeyBinding::new("f7", FunctionKey(5), manager),
        KeyBinding::new("f8", FunctionKey(6), manager),
        KeyBinding::new("secondary-backspace", TrashFiles, files),
        KeyBinding::new(
            "enter",
            ConfirmOperation,
            Some("RoveModal && !RoveTextInput"),
        ),
        KeyBinding::new("escape", CancelOperation, Some("RoveModal")),
        KeyBinding::new("pageup", SourcesUp, Some("RoveOperation")),
        KeyBinding::new("pagedown", SourcesDown, Some("RoveOperation")),
        KeyBinding::new("left", ConflictPrev, Some("RoveConflict")),
        KeyBinding::new("right", ConflictNext, Some("RoveConflict")),
        KeyBinding::new("shift-tab", ConflictPrev, Some("RoveConflict")),
        KeyBinding::new("tab", ConflictNext, Some("RoveConflict")),
        KeyBinding::new("secondary-alt-enter", ExpandTerminal, Some("RoveTerminal")),
        KeyBinding::new(
            "ctrl-`",
            OpenTerminal,
            Some("Rove && !RoveModal && !RoveViewer && !RoveEditor && !RoveSearch && !RoveBulk && !RoveOrganize && !RoveDuplicates && !RoveCompare && !RoveRemote && !RoveGit"),
        ),
        KeyBinding::new(
            "secondary-shift-t",
            OpenTerminal,
            Some("Rove && !RoveModal && !RoveViewer && !RoveEditor && !RoveSearch && !RoveBulk && !RoveOrganize && !RoveDuplicates && !RoveCompare && !RoveRemote && !RoveGit"),
        ),
        KeyBinding::new(crate::keymap::TERMINAL_CLOSE, CloseTerminal, Some("RoveTerminal")),
        KeyBinding::new("ctrl-tab", NextTerminal, Some("RoveTerminal")),
        KeyBinding::new("f10", FunctionKey(8), manager),
        KeyBinding::new("f3", FunctionKey(1), manager),
        KeyBinding::new("f4", FunctionKey(2), manager),
        KeyBinding::new("f9", FunctionKey(7), manager),
        KeyBinding::new("ctrl-o", FocusShell, manager),
        #[cfg(target_os = "macos")]
        KeyBinding::new("ctrl-c", CancelShell, manager),
        #[cfg(target_os = "linux")]
        KeyBinding::new("ctrl-c", CancelShell, Some("RoveShell")),
        KeyBinding::new("insert", SelectEntry, files),
        KeyBinding::new("secondary-t", NewTab, manager),
        KeyBinding::new("secondary-w", CloseTab, manager),
        KeyBinding::new("secondary-l", FocusPath, manager),
        KeyBinding::new("secondary-shift-g", FocusPath, manager),
        KeyBinding::new("secondary-f", FocusFilter, manager),
        KeyBinding::new("secondary-shift-.", ToggleHidden, manager),
        KeyBinding::new("secondary-r", Refresh, manager),
        KeyBinding::new("secondary-k", ShowCommands, manager),
        KeyBinding::new("secondary-shift-p", ShowCommands, manager),
        KeyBinding::new("down", NextCommand, Some("RoveCommandPalette")),
        KeyBinding::new("up", PreviousCommand, Some("RoveCommandPalette")),
        KeyBinding::new("pageup", PreviousCommandPage, Some("RoveCommandPalette")),
        KeyBinding::new("pagedown", NextCommandPage, Some("RoveCommandPalette")),
        KeyBinding::new("secondary-k", ShowCommands, Some("RoveCommandPalette")),
        KeyBinding::new("secondary-shift-p", ShowCommands, Some("RoveCommandPalette")),
        KeyBinding::new("secondary-[", Back, manager),
        KeyBinding::new("secondary-]", Forward, manager),
        KeyBinding::new("secondary-up", Parent, manager),
        KeyBinding::new("ctrl-tab", NextTab, manager),
        KeyBinding::new("ctrl-shift-tab", PreviousTab, manager),
        KeyBinding::new("tab", NextPane, files),
        KeyBinding::new("shift-tab", NextPane, files),
        file_enter_binding(),
        KeyBinding::new("secondary-down", Open, files),
        KeyBinding::new("backspace", Parent, files),
        KeyBinding::new("escape", Escape, manager),
        KeyBinding::new("down", NextEntry, files),
        KeyBinding::new("up", PreviousEntry, files),
        KeyBinding::new("home", FirstEntry, files),
        KeyBinding::new("end", LastEntry, files),
        KeyBinding::new("pageup", FileNavigation::Page(-1), files),
        KeyBinding::new("pagedown", FileNavigation::Page(1), files),
        KeyBinding::new("shift-up", FileNavigation::Extend(-1), files),
        KeyBinding::new("shift-down", FileNavigation::Extend(1), files),
        KeyBinding::new("secondary-alt-a", FileNavigation::Deselect, files),
        KeyBinding::new("secondary-a", SelectAll, files),
        KeyBinding::new("space", SelectEntry, files),
        KeyBinding::new("secondary-shift-c", CopyPath, manager),
    ]);
    crate::recovery_ui::init(cx);
    automation::init(cx);
    update_menus(cx);
}

pub(crate) fn update_menus(cx: &mut App) {
    cx.set_menus(vec![
        Menu {
            name: "Rove".into(),
            items: vec![
                MenuItem::action(crate::tr::panels::SETTINGS.get(), OpenSettings),
                MenuItem::separator(),
                MenuItem::action(crate::tr::common::QUIT_ROVE.get(), Quit),
            ],
        },
        Menu {
            name: crate::tr::panels::FILE.get().into(),
            items: vec![
                MenuItem::action(crate::tr::panels::UNDO_FILE_OPERATION.get(), UndoFiles),
                MenuItem::separator(),
                MenuItem::action(crate::tr::panels::OPEN.get(), Open),
                MenuItem::action(crate::tr::file_menu::ACTIONS.get(), ShowFileMenu),
                MenuItem::action(crate::tr::panels::EDIT.get(), EditFile),
                MenuItem::action(crate::tr::panels::RENAME_MENU.get(), RenameFile),
                MenuItem::action(crate::tr::panels::BATCH_RENAME.get(), RenameMany),
                MenuItem::action(crate::tr::organize::TITLE.get(), OrganizeFiles),
                MenuItem::action(crate::tr::panels::SEARCH_MENU.get(), FindFiles),
                MenuItem::action(crate::tr::duplicates::TITLE.get(), FindDuplicates),
                MenuItem::action(crate::tr::panels::COMPARE_FOLDERS.get(), CompareFolders),
                MenuItem::action(crate::tr::panels::SYNC_FOLDERS_MENU.get(), SyncFolders),
                MenuItem::separator(),
                MenuItem::action(crate::tr::panels::BROWSE_ARCHIVE.get(), OpenArchive),
                MenuItem::action(crate::tr::archive_actions::MENU.get(), PackZip),
                MenuItem::separator(),
                MenuItem::action(crate::tr::panels::COPY.get(), CopyFiles),
                MenuItem::action(crate::tr::panels::MOVE_MENU.get(), MoveFiles),
                MenuItem::action(crate::tr::panels::NEW_FOLDER.get(), NewDirectory),
                MenuItem::action(crate::tr::panels::TRASH_MENU.get(), TrashFiles),
                MenuItem::action(crate::tr::panels::VIEW_FILE.get(), Preview),
                MenuItem::separator(),
                MenuItem::action(crate::tr::panels::NEW_TAB.get(), NewTab),
                MenuItem::action(crate::tr::common::CLOSE_TAB.get(), CloseTab),
                MenuItem::action(crate::tr::panels::COPY_PATH.get(), CopyPath),
            ],
        },
        Menu {
            name: crate::tr::panels::GO.get().into(),
            items: vec![
                MenuItem::action(crate::tr::common::QUICK_OPEN.get(), QuickJump),
                MenuItem::action(crate::tr::panels::TOGGLE_BOOKMARK.get(), StarFolder),
                MenuItem::action(
                    crate::tr::panels::FAVORITES_AND_WORKSPACES.get(),
                    OpenPlaces,
                ),
                MenuItem::action(crate::tr::common::SAVE_WORKSPACE.get(), StoreWorkspace),
                MenuItem::separator(),
                MenuItem::action(crate::tr::common::BACK.get(), Back),
                MenuItem::action(crate::tr::panels::FORWARD.get(), Forward),
                MenuItem::action(crate::tr::panels::PARENT_FOLDER.get(), Parent),
                MenuItem::action(crate::tr::panels::GO_TO_FOLDER_MENU.get(), FocusPath),
                MenuItem::separator(),
                MenuItem::action(crate::tr::panels::CONNECT_SFTP_MENU.get(), ConnectSftp),
                MenuItem::action(crate::tr::panels::DISCONNECT_SFTP.get(), DisconnectSftp),
            ],
        },
        Menu {
            name: crate::tr::panels::VIEW.get().into(),
            items: vec![
                MenuItem::action(crate::tr::panels::QUICK_VIEW.get(), SidePreview),
                MenuItem::action(crate::tr::panels::FILTER_FILES.get(), FocusFilter),
                MenuItem::action(crate::tr::panels::HIDDEN_FILES.get(), ToggleHidden),
                MenuItem::action(crate::tr::common::REFRESH.get(), Refresh),
                MenuItem::separator(),
                MenuItem::action(crate::tr::panels::SORT_BY_NAME.get(), SortName),
                MenuItem::action(crate::tr::panels::SORT_BY_EXTENSION.get(), SortExtension),
                MenuItem::action(crate::tr::panels::SORT_BY_SIZE.get(), SortSize),
                MenuItem::action(crate::tr::panels::SORT_BY_DATE.get(), SortModified),
                MenuItem::separator(),
                MenuItem::action(crate::tr::common::COMMANDS.get(), ShowCommands),
                MenuItem::action(crate::tr::transfers::TITLE.get(), ShowTransfers),
                MenuItem::action(crate::tr::automation::TITLE.get(), UserCommands),
                MenuItem::action(crate::tr::automation::RECORD_MENU.get(), RecordMacro),
                MenuItem::action(crate::tr::automation::PLAY_MENU.get(), PlayMacro),
                MenuItem::action(crate::tr::panels::COMMAND_LINE.get(), FocusShell),
                MenuItem::action(crate::tr::common::TERMINAL.get(), OpenTerminal),
                MenuItem::action(crate::tr::panels::GIT_CHANGES.get(), OpenGit),
                MenuItem::action(crate::tr::panels::AGENTS.get(), OpenCodex),
                MenuItem::action(crate::tr::panels::NEW_CLAUDE_TASK_MENU.get(), ClaudeTask),
                MenuItem::action(crate::tr::panels::CODEX_TERMINAL.get(), OpenCodexTerminal),
                MenuItem::action(crate::tr::panels::CLAUDE_TERMINAL.get(), OpenClaude),
            ],
        },
    ]);
}

#[cfg(test)]
mod benchmarks;

#[cfg(test)]
mod tests {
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
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Sort {
    Name,
    Extension,
    Size,
    Modified,
}

pub(crate) struct Tab {
    pub id: u64,
    pub remote: Option<crate::remote::RemoteTab>,
    pub dirty: bool,
    pub archive: Option<crate::panel_tools::ArchiveView>,
    pub results: Option<results::Results>,
    pub path: PathBuf,
    history: Vec<history::Visit>,
    pub history_position: usize,
    pub entries: Arc<Vec<FileEntry>>,
    read_cancel: projection::Cancellation,
    projection: projection::Cancellation,
    pending_anchor: Option<usize>,
    last_query: String,
    pub counts: crate::metrics::Counts,
    pub directory_id: Option<crate::operations::volume::Id>,
    pub slow_read: bool,
    pub git: crate::git::GitState,
    ordered: bool,
    // Preserve the full sorted order across edits to the filter. A refresh
    // invalidates it even when the replacement has the same length.
    sort_key: Option<(Sort, bool, u64)>,
    unfiltered: Arc<Vec<usize>>,
    pub visible: Vec<usize>,
    pub cursor: Option<usize>,
    pub selection: HashSet<PathBuf>,
    range: Option<navigation::MarkRange>,
    pub filter: String,
    pub sort: Sort,
    pub descending: bool,
    pub loading: bool,
    pub error: Option<String>,
    pub revision: u64,
    pub scroll: UniformListScrollHandle,
}

impl Tab {
    pub fn new(id: u64, path: PathBuf) -> Self {
        Self {
            id,
            remote: None,
            dirty: false,
            archive: None,
            results: None,
            history: vec![history::Visit::new(path.clone())],
            path,
            history_position: 0,
            entries: Default::default(),
            read_cancel: Default::default(),
            projection: Default::default(),
            pending_anchor: None,
            last_query: String::new(),
            counts: Default::default(),
            directory_id: None,
            slow_read: false,
            ordered: false,
            sort_key: None,
            unfiltered: Default::default(),
            git: Default::default(),
            visible: Vec::new(),
            cursor: None,
            selection: HashSet::new(),
            range: None,
            filter: String::new(),
            sort: Sort::Name,
            descending: false,
            loading: false,
            error: None,
            revision: 0,
            scroll: UniformListScrollHandle::new(),
        }
    }
    pub(crate) fn clear_listing(&mut self) {
        self.range = None;
        self.directory_id = None;
        self.git.clear();
        self.ordered = false;
        self.sort_key = None;
        self.read_cancel.cancel();
        self.projection.cancel();
        self.pending_anchor = None;
        self.last_query.clear();
        self.entries = Default::default();
        self.unfiltered = Default::default();
        self.visible = Vec::new();
        self.counts = Default::default();
        self.selection = HashSet::new();
        self.cursor = None;
    }

    fn fail_local_read(&mut self, error: std::io::Error) {
        // A hidden row must not remain actionable via F6/F8 while the
        // error view is visible. Keep the path and filter for Retry.
        self.clear_listing();
        self.error = Some(match error.kind() {
            std::io::ErrorKind::PermissionDenied => {
                crate::tr::panels::FOLDER_ACCESS_HINT.get().into()
            }
            std::io::ErrorKind::NotFound => crate::tr::panels::FOLDER_GONE.get().into(),
            _ => error.to_string(),
        });
    }

    pub fn title(&self) -> String {
        if let Some(results) = &self.results {
            return results.label();
        }
        if let Some(remote) = &self.remote {
            return remote.authority.clone();
        }
        if let Some(view) = &self.archive {
            return view.name();
        }
        self.path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| crate::platform::paths::ROOT_LABEL.into())
    }
    pub fn current_entry(&self) -> Option<&FileEntry> {
        self.cursor
            .and_then(|cursor| self.visible.get(cursor))
            .and_then(|&index| self.entries.get(index))
    }
    // The local read order is independent of the current column sort.
    // Only look up metadata for the handful of rows visible in a dialog.
    pub fn listed_entry(&self, path: &Path) -> Option<&FileEntry> {
        if let Some(entry) = self.current_entry().filter(|e| e.path == path) {
            return Some(entry);
        }
        if self.results.is_some() {
            return self.entries.iter().find(|e| e.path == path);
        }
        if !self.ordered || path.parent() != Some(&self.path) {
            return None;
        }
        Self::find_ordered(&self.entries, path).map(|i| &self.entries[i])
    }

    fn find_ordered(entries: &[FileEntry], path: &Path) -> Option<usize> {
        let filename = path.file_name()?;
        let label = filename.to_string_lossy();
        let name = files::folded(&label);
        [true, false].into_iter().find_map(|dir| {
            let index = entries
                .binary_search_by(|e| {
                    dir.cmp(&e.is_dir)
                        .then_with(|| files::folded(&e.name).cmp(&name))
                        .then_with(|| e.path.file_name().cmp(&Some(filename)))
                })
                .ok()?;
            (entries[index].path == path).then_some(index)
        })
    }

    pub(crate) fn sparse_selection(&self) -> bool {
        self.ordered && self.selection.len() <= self.entries.len() / 128
    }

    fn sort_indices(
        entries: &[FileEntry],
        ordered: bool,
        sort: Sort,
        descending: bool,
        order: &mut [usize],
    ) {
        // A stable sort by size or time already breaks ties by name when
        // the local listing starts in name order.
        if ordered {
            match sort {
                Sort::Size => {
                    return order.sort_by_cached_key(|&i| {
                        let entry = &entries[i];
                        (
                            !entry.is_dir,
                            if descending { !entry.size } else { entry.size },
                        )
                    });
                }
                Sort::Modified => {
                    return order.sort_by(|&a, &b| {
                        let time = entries[a].modified.cmp(&entries[b].modified);
                        entries[b]
                            .is_dir
                            .cmp(&entries[a].is_dir)
                            .then(if descending { time.reverse() } else { time })
                    });
                }
                Sort::Name if !descending => return,
                _ => {}
            }
        }
        let names: Vec<_> = entries.iter().map(|e| files::folded(&e.name)).collect();
        let extensions: Vec<_> = if sort == Sort::Extension {
            names
                .iter()
                .map(|name| Path::new(&**name).extension().unwrap_or_default())
                .collect()
        } else {
            Vec::new()
        };
        order.sort_by(|&i, &j| {
            let a = &entries[i];
            let b = &entries[j];
            let value = match sort {
                Sort::Name => names[i].cmp(&names[j]),
                Sort::Extension if a.is_dir && b.is_dir => names[i].cmp(&names[j]),
                Sort::Extension => extensions[i].cmp(extensions[j]),
                Sort::Size => a.size.cmp(&b.size),
                Sort::Modified => a.modified.cmp(&b.modified),
            };
            b.is_dir
                .cmp(&a.is_dir)
                .then(if descending { value.reverse() } else { value })
                .then_with(|| names[i].cmp(&names[j]))
                .then_with(|| a.path.cmp(&b.path))
        });
    }

    fn rebuild(&mut self) {
        self.projection.cancel();
        let pending = self.pending_anchor.take();
        self.range = None;
        let parent_selected = pending.is_none()
            && self.cursor.is_none()
            && (self.archive.is_some() || self.remote.is_some() || self.path.parent().is_some())
            && self.filter.is_empty();
        let current = self
            .cursor
            .and_then(|i| self.visible.get(i))
            .copied()
            .or(pending);
        let query = self.filter.to_lowercase();
        let n = self.entries.len();
        let key = (self.sort, self.descending, self.revision);
        let matches = |e: &FileEntry| files::folded(&e.name).contains(&query);
        if self.sort_key == Some(key)
            && !self.last_query.is_empty()
            && query.starts_with(&self.last_query)
            && self.visible.len() < n / 4
        {
            // Extending a selective query cannot introduce new matches.
            self.visible.retain(|&i| matches(&self.entries[i]));
        } else if self.ordered && self.sort == Sort::Name && !self.descending {
            self.unfiltered = Default::default();
            self.visible.clear();
            if query.is_empty() {
                self.visible.extend(0..n);
            } else {
                self.visible.extend(
                    self.entries
                        .iter()
                        .enumerate()
                        .filter(|(_, e)| matches(e))
                        .map(|(i, _)| i),
                );
            }
        } else {
            let mut order = Arc::unwrap_or_clone(std::mem::take(&mut self.unfiltered));
            if self.sort_key != Some(key) || order.len() != n {
                if self.sort_key == Some(key) && self.visible.len() == n {
                    order = std::mem::take(&mut self.visible);
                } else {
                    order.clear();
                    order.extend(0..n);
                    Self::sort_indices(
                        &self.entries,
                        self.ordered,
                        self.sort,
                        self.descending,
                        &mut order,
                    );
                }
            }
            if query.is_empty() {
                self.visible = order;
            } else {
                // Check names sequentially. Walking metadata in size order
                // would turn every keystroke into a random-access scan.
                let hits: Vec<_> = self.entries.iter().map(matches).collect();
                self.visible.clear();
                self.visible
                    .extend(order.iter().copied().filter(|&i| hits[i]));
                self.unfiltered = Arc::new(order);
            }
        }
        self.sort_key = Some(key);
        self.last_query = query;
        self.cursor = current
            .and_then(|i| self.visible.iter().position(|&index| index == i))
            .or_else(|| (!parent_selected && !self.visible.is_empty()).then_some(0));
        self.recount_visible();
    }

    pub(crate) fn replace_entries(&mut self, entries: Vec<FileEntry>) {
        self.install_entries(entries, false);
    }

    fn install_entries(&mut self, entries: Vec<FileEntry>, ordered: bool) {
        if *self.entries == entries && self.ordered == ordered {
            return;
        }
        self.install_new(Arc::new(entries), ordered, None);
    }

    fn install_new(
        &mut self,
        entries: Arc<Vec<FileEntry>>,
        ordered: bool,
        prepared: Option<projection::Prepared>,
    ) {
        self.projection.cancel();
        // Capture at completion so a pending refresh preserves the user's latest cursor.
        let current = self
            .current_entry()
            .or_else(|| self.pending_anchor.and_then(|i| self.entries.get(i)))
            .map(|entry| entry.path.clone());
        self.pending_anchor = None;
        let current = self
            .reconcile(current.as_deref(), &entries, ordered)
            .or(current);
        self.sort_key = None;
        self.ordered = ordered;
        self.entries = entries;
        self.visible.clear();
        self.cursor = None;
        if let Some(index) = prepared.filter(|rows| rows.fits(self)) {
            index.install(self, None);
        } else {
            self.rebuild();
        }
        self.recount_selected();
        if let Some(path) = current {
            let path = &path;
            let destination = if ordered {
                Self::find_ordered(&self.entries, path)
                    .and_then(|i| self.visible.iter().position(|&index| index == i))
            } else {
                self.visible
                    .iter()
                    .position(|&index| &self.entries[index].path == path)
            };
            self.cursor = destination.or(self.cursor);
        }
    }
}

// Activation reads the current tab before switching focus. Keep its index valid
// as part of the removal, even when the last tab in the strip was active.
fn remove_tab(tabs: &mut Vec<Tab>, active: &mut usize, index: usize) -> bool {
    if tabs.len() <= 1 || index >= tabs.len() {
        return false;
    }
    tabs.remove(index);
    if index < *active || *active == tabs.len() {
        *active -= 1;
    }
    true
}

pub(crate) struct Pane {
    pub tab_scroll: ScrollHandle,
    pub tabs: Vec<Tab>,
    pub active_tab: usize,
    pub path_input: Entity<TextInput>,
    pub filter_input: Entity<TextInput>,
    pub editing_path: bool,
    pub filter_visible: bool,
}
impl Pane {
    pub fn tab(&self) -> &Tab {
        &self.tabs[self.active_tab]
    }
    pub fn tab_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.active_tab]
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Command {
    UserCommands,
    RecordMacro,
    PlayMacro,
    Recovery,
    Transfers,
    Jump,
    SideView,
    Undo,
    Star,
    Places,
    SaveWorkspace,
    Language,
    Settings,
    Open,
    Parent,
    Back,
    Forward,
    NewTab,
    CloseTab,
    FocusPath,
    FocusFilter,
    ToggleHidden,
    Refresh,
    SwapPanes,
    Reveal,
    CopyPath,
    Preview,
    Edit,
    Rename,
    BulkRename,
    Organize,
    Duplicates,
    Compare,
    Sync,
    Connect,
    Disconnect,
    Permissions,
    Pack,
    BrowseArchive,
    Search,
    CopySelection,
    CutSelection,
    Paste,
    Copy,
    Move,
    CreateDirectory,
    Trash,
    Terminal,
    Git,
    Codex,
    CodexTerminal,
    Claude,
    ClaudeTask,
}
pub(crate) const COMMAND_HEIGHT: f32 = 32.;

// Accept labels such as "⌘⇧F" and the plain-text spelling "cmd+shift+f".
fn key_search(text: &str) -> String {
    let primary = if cfg!(target_os = "linux") {
        "⌃"
    } else {
        "⌘"
    };
    text.to_lowercase()
        .replace(['+', ' '], "")
        .replace("command", primary)
        .replace("cmd", primary)
        .replace("option", "⌥")
        .replace("alt", "⌥")
        .replace("control", "⌃")
        .replace("ctrl", "⌃")
        .replace("shift", "⇧")
}

pub(crate) fn commands(
    query: &str,
    keys: &crate::shortcuts::Shortcuts,
) -> impl Iterator<Item = (Command, &'static str, &'static str)> + use<> {
    command_list(query, keys, None)
}

fn command_list(
    query: &str,
    keys: &crate::shortcuts::Shortcuts,
    context: Option<catalog::CommandContext>,
) -> impl Iterator<Item = (Command, &'static str, &'static str)> + use<> {
    let query = query.trim().to_lowercase();
    let shortcut = key_search(&query);
    let keys = keys.clone();
    [
        (
            Command::Jump,
            crate::tr::common::QUICK_OPEN,
            hotkey!(primary, "P"),
        ),
        (Command::SideView, crate::tr::panels::QUICK_VIEW, "Ctrl Q"),
        (
            Command::Undo,
            crate::tr::panels::UNDO_FILE_OPERATION,
            hotkey!(primary, "Z"),
        ),
        (Command::Transfers, crate::tr::transfers::TITLE, "F12"),
        (Command::Recovery, crate::tr::recovery_ui::COMMAND, ""),
        (
            Command::UserCommands,
            crate::tr::automation::TITLE,
            hotkey!(shift, "U"),
        ),
        (
            Command::RecordMacro,
            crate::tr::automation::RECORD_MENU,
            hotkey!(macro_key, "R"),
        ),
        (
            Command::PlayMacro,
            crate::tr::automation::PLAY_MENU,
            hotkey!(macro_key, "P"),
        ),
        (
            Command::Star,
            crate::tr::panels::TOGGLE_BOOKMARK,
            hotkey!(primary, "D"),
        ),
        (
            Command::Places,
            crate::tr::panels::FAVORITES_AND_WORKSPACES,
            hotkey!(primary, "B"),
        ),
        (
            Command::SaveWorkspace,
            crate::tr::common::SAVE_WORKSPACE,
            hotkey!(shift, "B"),
        ),
        (
            Command::Language,
            crate::tr::navigation::INTERFACE_LANGUAGE,
            "",
        ),
        (
            Command::Settings,
            crate::tr::panels::SETTINGS_COMMAND,
            hotkey!(primary, ","),
        ),
        (Command::Rename, crate::tr::panels::RENAME, "F2"),
        (
            Command::BulkRename,
            crate::tr::common::BATCH_RENAME,
            hotkey!(shift, "R"),
        ),
        (
            Command::Organize,
            crate::tr::organize::TITLE,
            hotkey!(shift, "O"),
        ),
        (Command::Duplicates, crate::tr::duplicates::TITLE, ""),
        (
            Command::Compare,
            crate::tr::panels::COMPARE_FOLDERS,
            hotkey!(shift, "D"),
        ),
        (
            Command::Sync,
            crate::tr::panels::SYNC_FOLDERS,
            hotkey!(shift, "Y"),
        ),
        (
            Command::Connect,
            crate::tr::panels::CONNECT_SFTP,
            hotkey!(shift, "S"),
        ),
        (Command::Disconnect, crate::tr::panels::DISCONNECT_SFTP, ""),
        (
            Command::Permissions,
            crate::tr::remote_permissions::COMMAND,
            hotkey!(primary, "I"),
        ),
        (
            Command::Pack,
            crate::tr::archive_actions::SELECTION,
            hotkey!(option, "F5"),
        ),
        (
            Command::BrowseArchive,
            crate::tr::panels::BROWSE_ARCHIVE,
            "Ctrl PgDn",
        ),
        (Command::Edit, crate::tr::panels::EDIT_FILE, "F4"),
        (
            Command::Search,
            crate::tr::panels::SEARCH_COMMAND,
            hotkey!(shift, "F"),
        ),
        (
            Command::CopySelection,
            crate::tr::panels::COPY_TO_CLIPBOARD,
            hotkey!(primary, "C"),
        ),
        (
            Command::CutSelection,
            crate::tr::panels::CUT_FILES,
            hotkey!(primary, "X"),
        ),
        (
            Command::Paste,
            crate::tr::panels::PASTE_HERE,
            hotkey!(primary, "V"),
        ),
        (Command::Copy, crate::tr::panels::COPY_TO_PANE, "F5"),
        (Command::Move, crate::tr::panels::MOVE_TO_PANE, "F6"),
        (
            Command::CreateDirectory,
            crate::tr::common::NEW_FOLDER,
            "F7",
        ),
        (Command::Trash, crate::tr::panels::MOVE_TO_TRASH, "F8"),
        (
            Command::Terminal,
            crate::tr::panels::OPEN_TERMINAL,
            "Ctrl `",
        ),
        (
            Command::Git,
            crate::tr::panels::GIT_COMMAND,
            hotkey!(primary, "G"),
        ),
        (
            Command::Codex,
            crate::tr::panels::AGENTS_COMMAND,
            hotkey!(shift, "A"),
        ),
        (
            Command::CodexTerminal,
            crate::tr::panels::CODEX_TERMINAL,
            "",
        ),
        (Command::ClaudeTask, crate::tr::panels::NEW_CLAUDE_TASK, ""),
        (Command::Claude, crate::tr::panels::CLAUDE_TERMINAL, ""),
        (
            Command::FocusPath,
            crate::tr::panels::GO_TO_FOLDER,
            hotkey!(primary, "L"),
        ),
        (
            Command::FocusFilter,
            crate::tr::panels::FILTER_COMMAND,
            hotkey!(primary, "F"),
        ),
        (
            Command::NewTab,
            crate::tr::panels::OPEN_NEW_TAB,
            hotkey!(primary, "T"),
        ),
        (
            Command::CloseTab,
            crate::tr::common::CLOSE_TAB,
            hotkey!(primary, "W"),
        ),
        (
            Command::ToggleHidden,
            crate::tr::panels::TOGGLE_HIDDEN_FILES,
            hotkey!(shift, "."),
        ),
        (
            Command::Parent,
            crate::tr::panels::PARENT_FOLDER,
            hotkey!(primary, "↑"),
        ),
        (
            Command::Refresh,
            crate::tr::panels::REFRESH_FILE_LIST,
            hotkey!(primary, "R"),
        ),
        (Command::SwapPanes, crate::tr::panels::SWAP_PANES, ""),
        (Command::Reveal, crate::tr::panels::SHOW_IN_FINDER, ""),
        (
            Command::CopyPath,
            crate::tr::panels::COPY_PATH,
            hotkey!(shift, "C"),
        ),
        (Command::Preview, crate::tr::panels::VIEW_FILE, "F3"),
    ]
    .into_iter()
    // A user who switched languages can still find the command using
    // either spelling. Only the active language is displayed.
    .filter_map(move |(command, message, fallback)| {
        let caption = if let Some(context) = context {
            context.check(command).ok()?;
            context.label(command, message)
        } else {
            message
        };
        let hint = keys.hint(command, fallback);
        let matches = query.is_empty()
            || (!hint.is_empty() && key_search(hint) == shortcut)
            || [caption, message]
                .into_iter()
                .flat_map(crate::i18n::Message::variants)
                .any(|label| {
                    let label = label.to_lowercase();
                    query.split_whitespace().all(|word| label.contains(word))
                });
        matches.then_some((command, caption.get(), hint))
    })
}

pub(crate) struct Rove {
    probe: Option<performance::Probe>,
    pub(crate) row_labels: crate::ui::RowLabels,

    pub automation: automation::Automation,
    pub file_menu: Option<crate::ui::file_menu::FileMenu>,
    pub recovery: crate::recovery_ui::Recovery,
    pub places: crate::session::Places,
    pub launcher: Option<crate::jump::Launcher>,
    pub peek: crate::peek::Peek,
    pub undo: crate::undo::History,
    pub panes: [Pane; 2],
    pub active: usize,
    pub home: PathBuf,
    pub show_hidden: bool,
    pub focus: FocusHandle,
    pub preferences: Option<crate::preferences::Preferences>,
    pub tab_layout_width: Option<gpui::Pixels>,
    pub commands_open: bool,
    palette_return: Option<FocusHandle>,
    pub command_input: Entity<TextInput>,
    pub command_query: String,
    pub command_index: usize,
    pub command_scroll: ScrollHandle,
    pub status: Option<String>,
    pub shell_input: Entity<TextInput>,
    pub shell_output: String,
    pub shell_running: bool,
    pub shell_visible: bool,
    pub shell_label: String,
    pub operation_input: Entity<TextInput>,
    pub transfer_controls: Option<crate::workflow_ui::controls::Controls>,
    pub operation_draft: Option<OperationDraft>,
    pub operation_error: Option<String>,
    pub operation_snapshot: Option<OperationSnapshot>,
    pub operation_queue: VecDeque<Pending>,
    pub transfers: Manager,
    pub file_clipboard: crate::file_clipboard::FileClipboard,
    pub cut_in_progress: Option<isize>,
    pub rename: Option<RenameDraft>,
    pub rename_input: Entity<TextInput>,
    pub git_screen: Option<Entity<crate::git::screen::GitScreen>>,
    pub git_subscription: Option<Subscription>,
    pub search: Option<Entity<crate::search::FileSearch>>,
    pub search_subscription: Option<Subscription>,
    pub editor: Option<Entity<crate::editor::FileEditor>>,
    pub editor_subscription: Option<Subscription>,
    pub tools: crate::panel_tools::PanelTools,
    pub remote: crate::remote::RemoteState,
    pub live: crate::live::LivePanels,
    pub operation_errors: Vec<String>,
    pub operation_job: Option<Arc<OperationJob>>,
    pub dialog_focus: FocusHandle,
    pub conflict_choice: crate::operations::ConflictChoice,
    pub viewer: Option<Entity<FileViewer>>,
    pub viewer_subscription: Option<Subscription>,
    pub terminals: Vec<TerminalTab>,
    pub active_terminal: usize,
    pub terminal_visible: bool,
    // A transfer dialog may briefly interrupt a docked terminal.
    pub terminal_return: Option<gpui::EntityId>,
    pub terminal_height: f32,
    pub terminal_expanded: bool,
    pub terminal_scroll: ScrollHandle,
    pub terminal_resize: Option<(gpui::Pixels, f32)>,
    pub window_state: WindowState,
    pub last_session: Option<SessionState>,
    pub session_writer: Arc<SessionWriter>,
    pub quit_check_pending: bool,
    pub quitting: bool,
    pub ai: crate::ai_tasks::AiTasks,
    pub ai_panel: Entity<crate::ai_panel::AiPanel>,
    pub ai_visible: bool,
    pub ai_expanded: bool,
    shell_job: Option<Arc<ShellJob>>,
    pub next_tab_id: u64,
    _subscriptions: Vec<Subscription>,
}

impl Rove {
    pub fn new(
        state: SessionState,
        session_writer: SessionWriter,
        home: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut next_tab_id = 0;
        let panes = std::array::from_fn(|index| Pane {
            tab_scroll: ScrollHandle::new(),
            tabs: state.panes[index]
                .tabs
                .iter()
                .map(|saved| {
                    let mut tab = Tab::new(next_tab_id, saved.path.clone());
                    next_tab_id += 1;
                    tab.sort = match saved.sort {
                        SavedSort::Name => Sort::Name,
                        SavedSort::Extension => Sort::Extension,
                        SavedSort::Size => Sort::Size,
                        SavedSort::Modified => Sort::Modified,
                    };
                    tab.descending = saved.descending;
                    tab
                })
                .collect(),
            active_tab: state.panes[index].active_tab,
            path_input: cx.new(|cx| TextInput::new(crate::tr::common::FOLDER_PATH.get(), cx)),
            filter_input: cx.new(|cx| TextInput::new(crate::tr::common::FILTER_BY_NAME.get(), cx)),
            editing_path: false,
            filter_visible: false,
        });
        let command_input =
            cx.new(|cx| TextInput::new(crate::tr::common::COMMAND_SEARCH_PLACEHOLDER.get(), cx));
        let shell_input =
            cx.new(|cx| TextInput::new(crate::tr::common::COMMAND_PLACEHOLDER.get(), cx));
        let operation_input =
            cx.new(|cx| TextInput::new(crate::tr::common::FOLDER_PATH_OR_NAME.get(), cx));
        let rename_input = cx.new(|cx| TextInput::new(crate::tr::common::NEW_NAME.get(), cx));
        let ai_panel = cx.new(crate::ai_panel::AiPanel::new);
        let focus = cx.focus_handle();
        focus.focus(window);
        let view = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            view.update(cx, |this, cx| this.request_quit(window, cx))
                .is_err()
        });
        let mut subscriptions = Vec::new();
        subscriptions.push(cx.on_blur(&focus, window, |this, _, _| {
            this.panes[this.active].tab_mut().range = None;
        }));
        subscriptions.push(cx.observe_window_activation(window, |this, window, cx| {
            if !window.is_window_active() {
                this.dismiss_file_menu(window, cx);
            }
            if window.is_window_active() && this.live.disabled {
                for pane in 0..2 {
                    let tab = this.panes[pane].tab();
                    if tab.is_folder() && !tab.loading {
                        this.reload(pane, cx);
                    }
                }
            }
            if this.file_clipboard.refresh() {
                this.status = None;
                cx.notify();
            }
        }));
        subscriptions.push(
            cx.subscribe_in(
                &rename_input,
                window,
                |this, _, event, window, cx| match event {
                    InputEvent::Changed(_) => {
                        if let Some(draft) = &mut this.rename {
                            draft.error = None;
                        }
                        cx.notify();
                    }
                    InputEvent::Submitted(name) => this.rename_selected(name.clone(), window, cx),
                    InputEvent::Cancelled => this.dismiss_rename(window, cx),
                },
            ),
        );
        subscriptions.push(cx.on_blur(
            &rename_input.read(cx).focus_handle.clone(),
            window,
            |this, _, cx| {
                if this.rename.as_ref().is_some_and(|draft| !draft.saving) {
                    this.rename = None;
                    cx.notify();
                }
            },
        ));
        subscriptions.push(
            cx.subscribe_in(&ai_panel, window, |this, _, event, window, cx| {
                this.ai_event(event, window, cx);
            }),
        );
        subscriptions.push(cx.on_app_quit(|this, _| {
            this.quitting = true;
            this.operation_queue.clear();
            this.stop_remote();
            this.live.stop();
            for client in this.ai.stop_for_quit() {
                client.stop();
            }
            this.ai.flush();
            if let Some(job) = &this.operation_job {
                job.cancel();
            }
            if let Some(job) = &this.shell_job {
                job.cancel();
            }
            if let Err(error) = this.session_writer.flush() {
                eprintln!("Rove session: {error}");
            }
            let job = this.operation_job.clone();
            let id = this.transfers.active_id();
            let shutdown = this.transfers.saved.shutdown(id);
            async move {
                if let Some(job) = &job {
                    while !job.snapshot().finished {
                        Timer::after(Duration::from_millis(20)).await;
                    }
                }
                shutdown.flush(job.map(|job| job.snapshot())).await;
            }
        }));
        subscriptions.push(cx.observe_window_bounds(window, |this, window, cx| {
            this.remember_session(window);
            cx.notify();
        }));
        subscriptions.push(cx.subscribe_in(
            &operation_input,
            window,
            |this, _, event, window, cx| match event {
                InputEvent::Submitted(_) => this.confirm_operation(window, cx),
                InputEvent::Cancelled => this.dismiss_operation(window, cx),
                InputEvent::Changed(name) => {
                    if let Some(draft) = &mut this.operation_draft
                        && let OperationKind::PackArchive(selected) = &mut draft.kind
                        && let Some(format) = crate::archive::Format::from_path(Path::new(name))
                    {
                        *selected = format;
                    }
                    this.operation_error = None;
                    cx.notify();
                }
            },
        ));
        subscriptions.push(
            cx.subscribe_in(
                &shell_input,
                window,
                |this, _, event, window, cx| match event {
                    InputEvent::Submitted(_) => this.run_shell(window, cx),
                    InputEvent::Cancelled => this.escape(window, cx),
                    _ => {}
                },
            ),
        );
        for (index, pane) in panes.iter().enumerate() {
            for input in [&pane.filter_input, &pane.path_input] {
                let focus = input.read(cx).focus_handle.clone();
                subscriptions.push(cx.on_focus(&focus, window, move |this, _, cx| {
                    this.active = index;
                    cx.notify();
                }));
                subscriptions.push(cx.on_blur(&focus, window, |_, _, cx| cx.notify()));
            }
            subscriptions.push(cx.subscribe_in(
                &pane.filter_input,
                window,
                move |this, _, event, window, cx| {
                    match event {
                        InputEvent::Changed(value) => {
                            this.active = index;
                            this.panes[index].filter_visible = true;
                            let tab = this.panes[index].tab_mut();
                            tab.filter = value.clone();
                            tab.clear_selection();
                            tab.scroll.scroll_to_item(0, ScrollStrategy::Top);
                            if !this.project_large_tab(index, true, cx) {
                                this.panes[index].tab_mut().rebuild();
                            }
                        }
                        InputEvent::Submitted(_) => this.focus.focus(window),
                        InputEvent::Cancelled => this.escape(window, cx),
                    }
                    cx.notify();
                },
            ));
            subscriptions.push(cx.subscribe_in(
                &pane.path_input,
                window,
                move |this, _, event, window, cx| match event {
                    InputEvent::Submitted(value) => {
                        // An untouched path may be an escaped label for a non-UTF-8
                        // directory. Keep the existing tab and its native path.
                        if value == &this.address_label(index) {
                            this.panes[index].editing_path = false;
                            this.focus.focus(window);
                            cx.notify();
                            return;
                        }
                        if this.submit_remote_path(index, value, window, cx) {
                            return;
                        }
                        let path = this.resolve_path(value, index);
                        this.navigate(index, path, true, cx);
                        this.focus.focus(window);
                    }
                    InputEvent::Cancelled => this.escape(window, cx),
                    _ => {}
                },
            ));
        }
        subscriptions.push(cx.subscribe_in(
            &command_input,
            window,
            |this, _, event, window, cx| {
                match event {
                    InputEvent::Changed(value) => {
                        this.command_query = value.clone();
                        this.command_index = 0;
                        this.command_scroll.scroll_to_item(0);
                    }
                    InputEvent::Submitted(_) => {
                        if let Some((command, _, _)) =
                            this.palette_commands().nth(this.command_index)
                        {
                            this.execute(command, window, cx);
                        }
                    }
                    InputEvent::Cancelled => this.escape(window, cx),
                }
                cx.notify();
            },
        ));
        let mut this = Self {
            probe: performance::Probe::from_env(),
            row_labels: Default::default(),

            automation: Default::default(),
            file_menu: None,
            recovery: Default::default(),
            places: state.places.clone(),
            launcher: None,
            peek: Default::default(),
            undo: Default::default(),
            panes,
            active: state.active_pane,
            home,
            show_hidden: state.show_hidden,
            focus,
            preferences: None,
            tab_layout_width: None,
            commands_open: false,
            palette_return: None,
            command_input,
            command_query: String::new(),
            command_index: 0,
            command_scroll: ScrollHandle::new(),
            status: None,
            operation_input,
            transfer_controls: None,
            operation_draft: None,
            operation_error: None,
            operation_snapshot: None,
            operation_queue: VecDeque::new(),
            transfers: Manager::default(),
            file_clipboard: Default::default(),
            cut_in_progress: None,
            rename_input,
            rename: None,
            git_screen: None,
            git_subscription: None,
            search: None,
            search_subscription: None,
            editor: None,
            editor_subscription: None,
            tools: Default::default(),
            remote: crate::remote::RemoteState::new(window, cx),
            live: crate::live::LivePanels::new(cx),
            operation_errors: Vec::new(),
            operation_job: None,
            dialog_focus: cx.focus_handle(),
            viewer: None,
            viewer_subscription: None,
            terminals: Vec::new(),
            active_terminal: 0,
            terminal_visible: false,
            terminal_return: None,
            terminal_expanded: false,
            terminal_scroll: ScrollHandle::new(),
            terminal_resize: None,
            conflict_choice: crate::operations::ConflictChoice::KeepBoth,
            terminal_height: state.terminal_height.unwrap_or(260.0),
            window_state: state.window.clone(),
            last_session: Some(state),
            session_writer: Arc::new(session_writer),
            quit_check_pending: false,
            quitting: false,
            ai: crate::ai_tasks::AiTasks::default(),
            ai_panel,
            ai_visible: false,
            ai_expanded: true,
            shell_input,
            shell_output: String::new(),
            shell_running: false,
            shell_visible: false,
            shell_label: String::new(),
            shell_job: None,
            next_tab_id,
            _subscriptions: subscriptions,
        };
        this.reload(0, cx);
        this.reload(1, cx);
        this.load_ai_history(cx);
        this.load_saved_transfers(cx);
        this.scan_recovery(cx);
        this
    }

    pub fn activate(&mut self, pane: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.terminal_return = None;
        self.panes[self.active].tab_mut().range = None;
        self.active = pane;
        self.focus.focus(window);
        self.status = None;
        cx.notify();
    }

    pub fn navigate(&mut self, pane: usize, path: PathBuf, record: bool, cx: &mut Context<Self>) {
        self.navigate_at(pane, path, record, None, cx);
    }

    pub fn navigate_at(
        &mut self,
        pane: usize,
        path: PathBuf,
        record: bool,
        reveal: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        if self.keep_connection(pane, self.panes[pane].active_tab, cx) {
            return;
        }
        self.active = pane;
        self.panes[pane].editing_path = false;
        self.panes[pane].filter_visible = false;
        let tab = self.panes[pane].tab_mut();
        let remembered = if record {
            tab.record_visit(&path)
        } else {
            tab.saved_cursor()
        };
        tab.archive = None;
        tab.results = None;
        tab.remote = None;
        tab.dirty = false;
        tab.path = path;
        tab.clear_listing();
        tab.filter.clear();
        tab.scroll.scroll_to_item(0, ScrollStrategy::Top);
        self.panes[pane]
            .filter_input
            .update(cx, |input, cx| input.set_text("", cx));
        self.status = None;
        self.load_listing(pane, reveal, remembered, cx);
    }

    pub fn reload(&mut self, pane: usize, cx: &mut Context<Self>) {
        self.reload_at(pane, None, cx);
    }

    pub fn reload_at(&mut self, pane: usize, reveal: Option<PathBuf>, cx: &mut Context<Self>) {
        self.load_listing(pane, reveal, None, cx);
    }

    fn load_listing(
        &mut self,
        pane: usize,
        reveal: Option<PathBuf>,
        remembered: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        if self.panes[pane].tab().results.is_some() {
            self.refresh_results(pane, reveal, cx);
            return;
        }
        if self.panes[pane].tab().remote.is_some() {
            self.refresh_remote(pane, cx);
            return;
        }
        if self.panes[pane].tab().archive.is_some() {
            self.refresh_archive_rows(pane, reveal, cx);
            return;
        }
        let show_hidden = self.show_hidden;
        let tab = self.panes[pane].tab_mut();
        tab.revision += 1;
        tab.dirty = false;
        tab.loading = true;
        tab.slow_read = false;
        tab.error = None;
        let revision = tab.revision;
        let id = tab.id;
        let path = tab.path.clone();
        // Show a hint once, and only while this read is still current.
        if tab.entries.is_empty()
            && crate::platform::paths::may_prompt_for_access(&path, &self.home)
        {
            cx.spawn(async move |entity, cx| {
                Timer::after(Duration::from_secs(2)).await;
                let _ = entity.update(cx, |this, cx| {
                    if let Some(t) = this.panes.iter_mut().flat_map(|p| &mut p.tabs).find(|t| {
                        t.id == id
                            && t.revision == revision
                            && t.loading
                            && t.archive.is_none()
                            && t.remote.is_none()
                    }) {
                        t.slow_read = true;
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        let retained = self.recovery.visible_name(id, &path);
        let interrupted_projection = tab.projecting();
        tab.projection.cancel();
        let cancel = tab.read_cancel.renew();
        let view_cancel = cancel.clone();
        let view = projection::View::of(tab);
        let previous = tab.entries.clone();
        let pending = interrupted_projection
            || !tab.ordered
            || tab.sort_key.is_none()
            || tab
                .sort_key
                .is_some_and(|(s, d, _)| s != tab.sort || d != tab.descending);
        let task = cx.background_executor().spawn(async move {
            let path = std::fs::canonicalize(&path)?;
            let id = crate::operations::volume::identity(&path)?;
            let entries = files::read_directory_interruptible(
                &path,
                show_hidden,
                retained.as_deref(),
                &cancel,
            )?;
            let changed = *previous != entries;
            let entries = if changed { Arc::new(entries) } else { previous };
            let prepared = if (changed || pending) && entries.len() >= projection::LARGE {
                view.build(&entries, Arc::default(), None, &cancel)
            } else {
                None
            };
            if crate::operations::volume::identity(&path)? != id {
                return Err(std::io::Error::other(
                    crate::tr::operations::DESTINATION_REPLACED.get(),
                ));
            }
            Ok::<_, std::io::Error>((path, entries, id, prepared))
        });
        cx.spawn(async move |entity, cx| {
            let mut result = task.await;
            // A filter or sort can change while a filesystem read is in flight.
            // Recompute on the worker, never synchronously sort a stale million-row result.
            while let Ok((_, entries, _, Some(rows))) = &result {
                let Ok(Some(latest)) = entity.update(cx, |this, _| {
                    this.panes
                        .iter()
                        .flat_map(|p| &p.tabs)
                        .find(|t| t.id == id && t.revision == revision)
                        .and_then(|tab| (!rows.fits(tab)).then(|| projection::View::of(tab)))
                }) else {
                    break;
                };
                let source = entries.clone();
                let flag = view_cancel.clone();
                let refreshed = cx
                    .background_executor()
                    .spawn(async move { latest.build(&source, Arc::default(), None, &flag) })
                    .await;
                if refreshed.is_none() {
                    return;
                }
                if let Ok((_, _, _, rows)) = &mut result {
                    *rows = refreshed;
                }
            }
            let _ = entity.update(cx, |this, cx| {
                let tab = this
                    .panes
                    .iter_mut()
                    .flat_map(|pane| &mut pane.tabs)
                    .find(|tab| tab.id == id);
                let Some(tab) = tab.filter(|tab| tab.revision == revision) else {
                    return;
                };
                tab.loading = false;
                tab.slow_read = false;
                match result {
                    Ok((path, entries, directory_id, prepared)) => {
                        tab.directory_id = Some(directory_id);
                        tab.path = path.clone();
                        tab.history[tab.history_position].path = path;
                        if pending || !Arc::ptr_eq(&entries, &tab.entries) || prepared.is_some() {
                            // Drop large path/name allocations on a worker, not during a frame.
                            let retired = (tab.entries.len() >= projection::LARGE)
                                .then(|| tab.entries.clone());
                            tab.install_new(entries, true, prepared);
                            if let Some(old) = retired {
                                cx.background_executor()
                                    .spawn(async move { drop(old) })
                                    .detach();
                            }
                        }
                        if interrupted_projection && let Some(row) = tab.cursor {
                            tab.scroll.scroll_to_item(row, ScrollStrategy::Center);
                        }
                        if let Some(target) = reveal.as_ref().or(remembered.as_ref()) {
                            if let Some(row) = tab.row_for_path(target) {
                                tab.cursor = Some(row);
                                tab.scroll.scroll_to_item(row, ScrollStrategy::Center);
                            } else if reveal.is_some() {
                                this.status =
                                    Some(crate::tr::panels::FILE_UNAVAILABLE.get().into());
                            }
                        }
                    }
                    Err(error) => tab.fail_local_read(error),
                }
                if let Some(side) = this
                    .panes
                    .iter()
                    .position(|pane| pane.tab().id == id && pane.tab().error.is_none())
                {
                    this.refresh_git(side, cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn address_label(&self, index: usize) -> String {
        let tab = self.panes[index].tab();
        match &tab.remote {
            Some(remote) => crate::workflow_ui::clean(&remote.directory),
            None => crate::workflow::destination_label(&tab.path, &self.home),
        }
    }

    pub(crate) fn resolve_path(&self, value: &str, pane: usize) -> PathBuf {
        if matches!(value, "~" | "$HOME" | "${HOME}") {
            return self.home.clone();
        }
        if let Some(value) = value.strip_prefix("~/") {
            return self.home.join(value);
        }
        if let Some(value) = value
            .strip_prefix("$HOME/")
            .or_else(|| value.strip_prefix("${HOME}/"))
        {
            return self.home.join(value);
        }
        let path = PathBuf::from(value);
        if path.is_absolute() {
            path
        } else {
            self.panes[pane].tab().path.join(path)
        }
    }

    pub fn select_entry(
        &mut self,
        pane: usize,
        row: usize,
        event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.activate(pane, window, cx);
        let tab = self.panes[pane].tab_mut();
        if row >= tab.visible.len() {
            return;
        }
        let modifiers = event.modifiers();
        if modifiers.shift {
            let anchor = tab.cursor.unwrap_or(row);
            for i in anchor.min(row)..=anchor.max(row) {
                tab.mark_row(i);
            }
        } else if crate::keymap::primary(&modifiers) {
            if tab.selection.is_empty()
                && let Some(anchor) = tab.cursor
            {
                tab.mark_row(anchor);
            }
            tab.toggle_row(row);
        } else {
            tab.clear_selection();
        }
        tab.cursor = Some(row);
        if event.click_count() == 2 {
            self.execute(Command::Open, window, cx);
        }
    }

    pub fn move_cursor(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        use automation::Step;
        self.panel_step(
            match delta {
                isize::MIN => Step::First,
                isize::MAX => Step::Last,
                -1 => Step::Up,
                _ => Step::Down,
            },
            window,
            cx,
        );
    }

    pub(crate) fn new_file_tab(
        &mut self,
        pane: usize,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.panes[pane].tabs.push(Tab::new(self.next_tab_id, path));
        self.next_tab_id += 1;
        self.switch_tab(pane, self.panes[pane].tabs.len() - 1, window, cx);
    }

    pub fn switch_tab(
        &mut self,
        pane: usize,
        tab: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if tab >= self.panes[pane].tabs.len() {
            return;
        }
        self.activate(pane, window, cx);
        self.panes[pane].active_tab = tab;
        self.panes[pane].tab_scroll.scroll_to_item(tab);
        self.panes[pane].editing_path = false;
        let value = self.panes[pane].tab().filter.clone();
        self.panes[pane].filter_visible = !value.is_empty();
        self.panes[pane]
            .filter_input
            .update(cx, |input, cx| input.set_text(value, cx));
        // Switching tabs must not rescan a recursive content search.
        if self.panes[pane].tab().results.is_none() || self.panes[pane].tab().dirty {
            self.reload(pane, cx);
        } else {
            cx.notify();
        }
    }

    pub fn cycle_tab(&mut self, direction: isize, window: &mut Window, cx: &mut Context<Self>) {
        let pane = &self.panes[self.active];
        let next =
            (pane.active_tab as isize + direction).rem_euclid(pane.tabs.len() as isize) as usize;
        self.switch_tab(self.active, next, window, cx);
    }

    pub fn close_tab(
        &mut self,
        pane: usize,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.keep_connection(pane, index, cx) {
            return;
        }
        if self.panes[pane].tabs.len() == 1
            && index == 0
            && self.panes[pane].tab().results.is_some()
        {
            self.close_results(pane, window, cx);
            return;
        }
        let state = &mut self.panes[pane];
        if !remove_tab(&mut state.tabs, &mut state.active_tab, index) {
            return;
        }
        let next = state.active_tab;
        self.switch_tab(pane, next, window, cx);
    }

    pub fn set_sort(
        &mut self,
        pane: usize,
        sort: Sort,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.overlay_open() {
            return;
        }
        self.activate(pane, window, cx);
        let tab = self.panes[pane].tab_mut();
        let descending = if tab.sort == sort {
            !tab.descending
        } else {
            matches!(sort, Sort::Size | Sort::Modified)
        };
        self.panel_step(automation::Step::Sort(sort, descending), window, cx);
    }

    pub fn escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.panes[self.active].tab_mut().range = None;
        if cx.stop_active_drag(window) {
            return;
        }
        if self.commands_open {
            self.dismiss_palette(window, cx);
            return;
        }
        if self.automation.active() && self.focus.is_focused(window) && !self.overlay_open() {
            self.cancel_macro(cx);
            return;
        }
        if self.launcher.is_some() {
            self.close_jump(window, cx);
            return;
        }
        if self.peek.on
            && !self.commands_open
            && !self.overlay_open()
            && self.focus.is_focused(window)
        {
            self.peek = Default::default();
            cx.notify();
            return;
        }
        if self.tools.busy() {
            self.tools.cancel();
            return;
        }
        if self.operation_draft.is_some() {
            self.dismiss_operation(window, cx);
            return;
        }
        if self.rename.is_some() {
            self.dismiss_rename(window, cx);
            return;
        }
        if !self.commands_open
            && !self.overlay_open()
            && self.focus.is_focused(window)
            && self.panes[self.active].tab_mut().stop_results()
        {
            self.status = Some(crate::tr::common::STOPPED.get().into());
            cx.notify();
            return;
        }
        if !self.commands_open && self.focus.is_focused(window) && self.file_clipboard.cancel_cut()
        {
            self.status = Some(crate::tr::panels::CUT_CANCELLED.get().into());
        }
        if self.viewer.is_some() {
            self.viewer = None;
            self.viewer_subscription = None;
        }
        self.commands_open = false;
        for pane in &mut self.panes {
            pane.editing_path = false;
            if pane.tab().filter.is_empty() {
                pane.filter_visible = false;
            }
        }
        self.focus.focus(window);
        cx.notify();
    }

    fn dismiss_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.commands_open = false;
        self.palette_return
            .take()
            .unwrap_or_else(|| self.focus.clone())
            .focus(window);
        cx.notify();
    }

    pub(crate) fn palette_commands(
        &self,
    ) -> impl Iterator<Item = (Command, &'static str, &'static str)> + use<> {
        command_list(
            &self.command_query,
            &self.places.shortcuts,
            Some(self.command_context()),
        )
    }

    pub fn show_commands(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.overlay_open() {
            return;
        }
        if self.commands_open {
            self.dismiss_palette(window, cx);
            return;
        }
        self.palette_return = window.focused(cx);
        self.commands_open = true;
        self.command_query.clear();
        self.command_index = 0;
        self.command_scroll.scroll_to_item(0);
        self.command_input
            .update(cx, |input, cx| input.set_text("", cx));
        self.command_input.read(cx).focus_handle.focus(window);
        cx.notify();
    }

    pub fn page_commands(&mut self, delta: isize, cx: &mut Context<Self>) {
        let rows =
            (f32::from(self.command_scroll.bounds().size.height) / COMMAND_HEIGHT).floor() as isize;
        self.move_command(delta * rows.max(1), cx);
    }

    pub fn move_command(&mut self, delta: isize, cx: &mut Context<Self>) {
        let count = self.palette_commands().count();
        if count == 0 {
            return;
        }
        self.command_index =
            (self.command_index as isize + delta).clamp(0, count as isize - 1) as usize;
        self.command_scroll.scroll_to_item(self.command_index);
        cx.notify();
    }

    pub fn execute(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) {
        if self.automation.dialog.is_some() {
            if matches!(command, Command::CloseTab) {
                self.back_user_commands(window, cx);
            }
            return;
        }
        if self.file_menu.is_some() {
            if matches!(command, Command::CloseTab) {
                self.dismiss_file_menu(window, cx);
            }
            return;
        }
        if self.recovery.is_open() {
            if matches!(command, Command::CloseTab) {
                self.close_recovery(window, cx);
            }
            return;
        }
        if self.transfers.open() {
            if matches!(command, Command::CloseTab | Command::Transfers) && !self.has_conflict() {
                self.close_transfers(window, cx);
            }
            return;
        }
        if self.overlay_open() {
            if matches!(command, Command::CloseTab)
                && self.operation_draft.is_none()
                && !self.has_conflict()
            {
                self.close_foreground(window, cx);
            }
            return;
        }
        if self.commands_open {
            self.commands_open = false;
            self.palette_return = None;
            self.panes[self.active].editing_path = false;
            self.focus.focus(window);
        }
        let pane = self.active;
        if self.ai_visible
            && (self.ai_expanded
                || self
                    .ai_panel
                    .read(cx)
                    .focus_handle
                    .contains_focused(window, cx))
        {
            match command {
                Command::CloseTab => {
                    self.ai_visible = false;
                    self.focus.focus(window);
                    cx.notify();
                    return;
                }
                Command::Codex
                | Command::CodexTerminal
                | Command::Claude
                | Command::ClaudeTask
                | Command::Terminal
                | Command::Settings
                | Command::Recovery
                | Command::Transfers
                | Command::Language => {}
                _ => return,
            }
        }
        if let Err(message) = self.command_context().check(command) {
            self.status = Some(message.into());
            cx.notify();
            return;
        }
        if !matches!(command, Command::RecordMacro | Command::PlayMacro) && self.automation.active()
        {
            self.cancel_macro(cx);
        }
        if matches!(command, Command::Recovery) {
            self.open_recovery(true, window, cx);
            return;
        }
        if matches!(command, Command::Settings) {
            self.open_preferences(window, cx);
            return;
        }
        if matches!(command, Command::Places | Command::Language) {
            self.open_jump(command, window, cx);
            return;
        }
        if matches!(command, Command::Transfers) {
            self.open_transfers(window, cx);
            return;
        }
        if self.handle_result_command(command, window, cx)
            || self.handle_remote_command(command, window, cx)
            || self.handle_archive_command(command, window, cx)
        {
            cx.notify();
            return;
        }
        match command {
            Command::UserCommands => self.open_user_commands(window, cx),
            Command::RecordMacro => self.toggle_macro(window, cx),
            Command::PlayMacro => self.play_macro(window, cx),
            Command::Recovery => self.open_recovery(true, window, cx),
            Command::Transfers => self.open_transfers(window, cx),
            Command::Settings => self.open_preferences(window, cx),
            Command::Jump | Command::SaveWorkspace | Command::Places | Command::Language => {
                self.open_jump(command, window, cx)
            }
            Command::Star => self.star_folder(pane, cx),
            Command::Undo => self.undo_file_operation(window, cx),
            Command::SideView => self.toggle_peek(cx),
            Command::Rename if self.panes[pane].tab().selection.len() > 1 => {
                self.open_bulk(window, cx)
            }
            Command::BulkRename => self.open_bulk(window, cx),
            Command::Duplicates => self.open_duplicates(self.show_hidden, window, cx),
            Command::Organize => self.open_organizer(window, cx),
            Command::Compare | Command::Sync => {
                self.open_compare(matches!(command, Command::Sync), window, cx)
            }
            Command::Connect => self.show_connect("", window, cx),
            Command::Disconnect => self.disconnect_remote(window, cx),
            Command::Permissions => {
                self.status = Some(crate::tr::remote::NOT_CONNECTED.get().into())
            }
            Command::Pack => self.begin_operation(
                OperationKind::PackArchive(crate::archive::Format::Zip),
                window,
                cx,
            ),
            Command::BrowseArchive => self.open_archive(window, cx),
            Command::Rename => self.begin_rename(window, cx),
            Command::Edit => self.edit_current(window, cx),
            Command::Search => self.open_search(window, cx),
            Command::CopySelection => self.copy_selection(false, window, cx),
            Command::CutSelection => self.copy_selection(true, window, cx),
            Command::Paste => self.paste_selection(cx),
            Command::Open => {
                if let Some(entry) = self.panes[pane].tab().current_entry().cloned() {
                    if !entry.is_dir && !entry.is_symlink && crate::archive::supports(&entry.path) {
                        self.open_archive(window, cx);
                    } else if entry.is_dir && !crate::platform::paths::is_application(&entry.path) {
                        self.navigate(pane, entry.path, true, cx);
                    } else {
                        self.open_file(&entry.path, cx);
                    }
                } else {
                    self.execute(Command::Parent, window, cx);
                }
            }
            Command::Parent => {
                if let Some(path) = self.panes[pane].tab().path.parent().map(Path::to_path_buf) {
                    self.navigate(pane, path, true, cx);
                }
            }
            Command::Back | Command::Forward => {
                let tab = self.panes[pane].tab_mut();
                let delta = if matches!(command, Command::Back) {
                    -1
                } else {
                    1
                };
                if let Some(path) = tab.visit_relative(delta) {
                    self.navigate(pane, path, false, cx);
                }
            }
            Command::NewTab => {
                if self.terminal_has_focus(window, cx) {
                    self.open_terminal(crate::terminal::TerminalLaunch::Shell, window, cx);
                    return;
                }
                let path = self.panes[pane].tab().path.clone();
                self.new_file_tab(pane, path, window, cx);
            }
            Command::CloseTab => {
                if self.terminal_has_focus(window, cx) {
                    self.close_terminal(self.active_terminal, window, cx);
                } else {
                    self.close_tab(pane, self.panes[pane].active_tab, window, cx);
                }
            }
            Command::FocusPath => {
                self.panes[pane].editing_path = true;
                let path = self.address_label(pane);
                self.panes[pane].path_input.update(cx, |input, cx| {
                    input.set_text(path, cx);
                    input.select_contents(cx);
                });
                self.panes[pane]
                    .path_input
                    .read(cx)
                    .focus_handle
                    .focus(window);
            }
            Command::FocusFilter => {
                self.panes[pane].filter_visible = true;
                self.panes[pane]
                    .filter_input
                    .update(cx, TextInput::select_contents);
                self.panes[pane]
                    .filter_input
                    .read(cx)
                    .focus_handle
                    .focus(window);
            }
            Command::ToggleHidden => {
                self.peek.invalidate();
                self.show_hidden = !self.show_hidden;
                self.reload(0, cx);
                self.reload(1, cx);
            }
            Command::Refresh => {
                self.peek.invalidate();
                self.reload(pane, cx)
            }
            Command::SwapPanes => {
                // Input subscriptions belong to each side, so only swap the tab state.
                let [left, right] = &mut self.panes;
                std::mem::swap(&mut left.tabs, &mut right.tabs);
                std::mem::swap(&mut left.active_tab, &mut right.active_tab);
                self.active = 1 - self.active;
                for pane in &mut self.panes {
                    pane.editing_path = false;
                    let filter = pane.tab().filter.clone();
                    pane.filter_visible = !filter.is_empty();
                    pane.filter_input
                        .update(cx, |input, cx| input.set_text(filter, cx));
                }
            }
            Command::Reveal => {
                let tab = self.panes[pane].tab();
                cx.reveal_path(
                    tab.current_entry()
                        .map(|entry| entry.path.as_path())
                        .unwrap_or(&tab.path),
                );
            }
            Command::CopyPath => {
                let tab = self.panes[pane].tab();
                let path = tab
                    .current_entry()
                    .map(|entry| entry.path.as_path())
                    .unwrap_or(&tab.path);
                cx.write_to_clipboard(ClipboardItem::new_string(
                    path.to_string_lossy().into_owned(),
                ));
                self.status = Some(crate::tr::panels::PATH_COPIED.get().into());
            }
            Command::Preview => {
                self.open_viewer(window, cx);
            }
            Command::Copy => {
                self.begin_operation(crate::operations::OperationKind::Copy, window, cx)
            }
            Command::Move => {
                self.begin_operation(crate::operations::OperationKind::Move, window, cx)
            }
            Command::CreateDirectory => self.begin_operation(
                crate::operations::OperationKind::CreateDirectory,
                window,
                cx,
            ),
            Command::Trash => {
                self.begin_operation(crate::operations::OperationKind::Trash, window, cx)
            }
            Command::Terminal => self.toggle_terminal(window, cx),
            Command::Git => self.open_git(window, cx),
            Command::Codex => self.open_ai(window, cx),
            Command::ClaudeTask => self.open_claude_task(window, cx),
            Command::CodexTerminal => {
                self.open_terminal(crate::terminal::TerminalLaunch::Codex, window, cx)
            }
            Command::Claude => {
                self.open_terminal(crate::terminal::TerminalLaunch::Claude, window, cx)
            }
        }
        cx.notify();
    }

    pub fn toggle_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.panel_step(automation::Step::Toggle, window, cx);
    }

    pub fn focus_shell(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.overlay_open() || !self.panes[self.active].tab().is_folder() {
            return;
        }
        self.commands_open = false;
        self.terminal_visible = false;
        self.terminal_expanded = false;
        self.ai_visible = false;
        self.shell_input.read(cx).focus_handle.focus(window);
        cx.notify();
    }

    pub fn run_shell(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if !self.panes[self.active].tab().is_folder() {
            return;
        }
        if self.shell_running {
            self.status = Some(crate::tr::panels::COMMAND_RUNNING_HINT.get().into());
            cx.notify();
            return;
        }
        let command = self.shell_input.read(cx).text().trim().to_owned();
        if command.is_empty() {
            return;
        }
        if let Some(words) = shlex::split(&command)
            && words.first().is_some_and(|word| word == "cd")
            && words.len() <= 2
        {
            let path = self.resolve_path(words.get(1).map_or("~", String::as_str), self.active);
            self.shell_input
                .update(cx, |input, cx| input.set_text("", cx));
            self.shell_visible = false;
            self.navigate(self.active, path, true, cx);
            return;
        }
        let directory = self.panes[self.active].tab().path.clone();
        self.shell_visible = true;
        self.terminal_visible = false;
        self.shell_label = command.clone();
        self.shell_output.clear();
        match ShellJob::spawn(&command, &directory) {
            Ok(job) => {
                let job = Arc::new(job);
                self.shell_job = Some(job.clone());
                self.shell_running = true;
                self.shell_input
                    .update(cx, |input, cx| input.set_text("", cx));
                cx.spawn(async move |entity, cx| {
                    loop {
                        Timer::after(Duration::from_millis(80)).await;
                        let snapshot = job.snapshot();
                        let finished = snapshot.finished;
                        if entity
                            .update(cx, |this, cx| {
                                let output_changed = this.shell_output != snapshot.output;
                                this.shell_output = snapshot.output;
                                this.shell_running = !finished;
                                if finished {
                                    let outcome = snapshot.exit_code.map_or_else(
                                        || crate::tr::common::STOPPED.get().into(),
                                        |code| crate::tr::panels::exit_code(&code),
                                    );
                                    this.status = Some(outcome);
                                    this.reload(0, cx);
                                    this.reload(1, cx);
                                }
                                if finished || (output_changed && this.shell_visible) {
                                    cx.notify();
                                }
                            })
                            .is_err()
                        {
                            break;
                        }
                        if finished {
                            break;
                        }
                    }
                })
                .detach();
            }
            Err(error) => self.shell_output = crate::tr::panels::command_failed(&error),
        }
        cx.notify();
    }

    pub fn cancel_shell(&mut self, cx: &mut Context<Self>) {
        if let Some(job) = &self.shell_job {
            job.cancel();
        }
        cx.notify();
    }

    pub fn hide_shell(&mut self, cx: &mut Context<Self>) {
        self.shell_visible = false;
        cx.notify();
    }

    fn open_file(&mut self, path: &Path, cx: &mut Context<Self>) {
        match crate::platform::open_file(path) {
            Ok(mut child) => {
                cx.background_executor()
                    .spawn(async move {
                        let _ = child.wait();
                    })
                    .detach();
            }
            Err(error) => self.status = Some(crate::tr::panels::open_file_failed(&error)),
        }
    }
}

impl Drop for Rove {
    fn drop(&mut self) {
        if let Some(job) = &self.operation_job {
            job.cancel();
        }
        if let Err(error) = self.session_writer.flush() {
            eprintln!("Rove session: {error}");
        }
        if let Some(job) = &self.shell_job {
            job.cancel();
        }
    }
}
