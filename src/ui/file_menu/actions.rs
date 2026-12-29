//! Channel-specific capabilities and the shortcuts that are actually active.
use super::*;

struct Rows {
    items: Vec<Row>,
    context: CommandContext,
}

impl Rows {
    fn add(
        &mut self,
        group: u8,
        choice: impl Into<Choice>,
        icon: Icon,
        label: &'static str,
        hint: &'static str,
    ) {
        let choice = choice.into();
        if let Choice::Run(cmd) = choice
            && self.context.check(cmd).is_err()
        {
            return;
        }
        self.items.push(Row {
            group,
            choice,
            icon,
            label,
            hint,
        });
    }
}

impl Options {
    pub(super) fn rows(self) -> Vec<Row> {
        use Command::*;
        use Location::*;
        let mut rows = Rows {
            items: Vec::new(),
            context: self.context,
        };
        let CommandContext { here, there, .. } = self.context;
        let local = here == Local;
        let local_item = matches!(here, Local | Results);
        if matches!(self.scope, Scope::Directory | Scope::Parent) {
            if self.scope == Scope::Parent
                && let Some(label) = self.parent
            {
                rows.add(0, Parent, Icon::Parent, label, hotkey!(primary, "↑"));
            }
            if self.context.source_ready && (here != Archive || self.context.source_zip) {
                rows.add(
                    1,
                    CreateDirectory,
                    Icon::FolderPlus,
                    panels::NEW_FOLDER.get(),
                    "F7",
                );
                if local {
                    rows.add(
                        1,
                        Paste,
                        Icon::Copy,
                        words::PASTE.get(),
                        hotkey!(primary, "V"),
                    );
                }
            }
            if local {
                rows.add(
                    2,
                    Choice::FolderPath,
                    Icon::Link,
                    words::COPY_FOLDER.get(),
                    "",
                );
                if self.context.source_ready {
                    rows.add(
                        2,
                        Choice::RevealFolder,
                        Icon::Folder,
                        panels::SHOW_IN_FINDER.get(),
                        "",
                    );
                }
            }
            if here != Archive && self.context.source_ready {
                rows.add(
                    2,
                    Terminal,
                    Icon::Terminal,
                    self.context.label(Terminal, common::TERMINAL).get(),
                    "Ctrl `",
                );
            }
            if self.can_mark {
                rows.add(
                    3,
                    Choice::ClearMarks,
                    Icon::Check,
                    words::CLEAR_MARKS.get(),
                    hotkey!(alt, "A"),
                );
            }
            rows.add(
                3,
                ToggleHidden,
                if self.hidden { Icon::EyeOff } else { Icon::Eye },
                if self.hidden {
                    words::HIDE_HIDDEN.get()
                } else {
                    words::SHOW_HIDDEN.get()
                },
                hotkey!(shift, "."),
            );
            rows.add(
                3,
                Refresh,
                Icon::Refresh,
                common::REFRESH.get(),
                hotkey!(primary, "R"),
            );
            if here == Remote {
                rows.add(
                    4,
                    Disconnect,
                    Icon::Server,
                    panels::DISCONNECT_SFTP.get(),
                    "",
                );
            }
            return rows.items;
        }

        let single = self.scope == Scope::Item;
        if single {
            if local_item
                || (here == Archive && self.archive)
                || self.directory && !(here == Remote && self.symlink)
            {
                rows.add(
                    0,
                    Open,
                    if self.directory {
                        Icon::Folder
                    } else {
                        Icon::Arrow
                    },
                    if here == Results && !self.directory {
                        crate::tr::results_panel::OPEN_FOLDER.get()
                    } else if self.archive {
                        panels::BROWSE_ARCHIVE.get()
                    } else {
                        panels::OPEN.get()
                    },
                    "↵",
                );
            }
            if self.directory && local {
                rows.add(0, Choice::OpenTab, Icon::Plus, words::OPEN_TAB.get(), "");
                if there == Local {
                    rows.add(
                        0,
                        Choice::OpenOther,
                        Icon::Compare,
                        words::OPEN_OTHER.get(),
                        "",
                    );
                }
            }
            if !self.directory
                && (here != Remote || !self.symlink && self.size <= crate::sftp::MAX_PREVIEW_BYTES)
            {
                rows.add(
                    0,
                    Preview,
                    Icon::Book,
                    crate::tr::shortcuts::VIEW.get(),
                    "F3",
                );
            }
            if (here != Archive || self.context.source_zip)
                && !self.directory
                && !self.symlink
                && !self.archive
                && self.size <= crate::editor::MAX_BYTES as u64
            {
                rows.add(0, Edit, Icon::Edit, panels::EDIT.get(), "F4");
            }
            if !self.directory && !self.symlink && !self.archive {
                rows.add(
                    0,
                    CompareFiles,
                    Icon::Compare,
                    crate::tr::file_diff::TITLE.get(),
                    hotkey!(option, "D"),
                );
            }
            if (local_item || here == Archive) && (!self.symlink || self.peek) {
                rows.add(
                    0,
                    SideView,
                    Icon::Eye,
                    if self.peek {
                        words::HIDE_PREVIEW.get()
                    } else {
                        panels::QUICK_VIEW.get()
                    },
                    "Ctrl Q",
                );
            }
        }

        if self.context.target_ready {
            if let Some(label) = self.context.copy_label() {
                rows.add(1, Copy, Icon::Copy, label.get(), "F5");
            }
            rows.add(1, Move, Icon::Move, panels::MOVE_TO_PANE.get(), "F6");
        }
        if local_item || (single && (here == Remote || self.context.source_zip)) {
            rows.add(
                1,
                if single { Rename } else { BulkRename },
                Icon::Edit,
                if single {
                    panels::RENAME_MENU.get()
                } else {
                    panels::BATCH_RENAME.get()
                },
                if single {
                    hotkey!("⇧", "Shift+", "F6")
                } else {
                    hotkey!(shift, "R")
                },
            );
        }
        if local && !single {
            rows.add(
                1,
                Organize,
                Icon::Folder,
                crate::tr::organize::TITLE.get(),
                hotkey!(shift, "O"),
            );
        }
        if single && here == Remote && !self.symlink {
            rows.add(
                1,
                Permissions,
                Icon::Settings,
                crate::tr::remote_permissions::MENU.get(),
                hotkey!(primary, "I"),
            );
        }
        if local && !self.symlink {
            rows.add(
                1,
                Pack,
                Icon::Package,
                crate::tr::archive_actions::MENU.get(),
                hotkey!(option, "F5"),
            );
        }
        if local_item {
            rows.add(
                2,
                CopySelection,
                Icon::Copy,
                common::COPY.get(),
                hotkey!(primary, "C"),
            );
            rows.add(
                2,
                CutSelection,
                Icon::Move,
                words::CUT.get(),
                hotkey!(primary, "X"),
            );
        }
        if single {
            rows.add(
                2,
                CopyPath,
                Icon::Link,
                if here == Remote {
                    words::COPY_ADDRESS.get()
                } else {
                    panels::COPY_PATH.get()
                },
                hotkey!(shift, "C"),
            );
            if local_item {
                rows.add(2, Reveal, Icon::Folder, panels::SHOW_IN_FINDER.get(), "");
            }
        }
        if self.can_mark {
            rows.add(
                3,
                Choice::ClearMarks,
                Icon::Check,
                words::CLEAR_MARKS.get(),
                hotkey!(alt, "A"),
            );
        }
        if local_item || here == Remote || self.context.source_zip {
            let label = if self.context.source_zip {
                crate::tr::zip_actions::REMOVE.get()
            } else if local_item {
                panels::TRASH_MENU.get()
            } else {
                crate::tr::remote_trash::TRASH.get()
            };
            rows.add(4, Trash, Icon::Trash, label, hotkey!(primary, "⌫"));
        }
        rows.items
    }
}

impl Row {
    pub(super) fn matches(&self, key: &Keystroke, keys: &Shortcuts) -> bool {
        let q = &key.modifiers;
        if !q.control && !q.platform && !q.alt && !q.shift {
            return key.key.starts_with('f') && self.key(keys).eq_ignore_ascii_case(&key.key);
        }
        // Keep Ctrl+Q and the terminal toggle independent of the primary modifier.
        let control =
            q.control && (!cfg!(target_os = "linux") || matches!(key.key.as_str(), "q" | "`"));
        let primary = crate::keymap::primary(q) && !control;
        let action = match (primary, q.alt, control, q.shift, key.key.as_str()) {
            (true, false, false, false, "c") => Choice::Run(Command::CopySelection),
            (true, false, false, false, "x") => Choice::Run(Command::CutSelection),
            (true, false, false, false, "v") => Choice::Run(Command::Paste),
            (true, false, false, true, "c") => Choice::Run(Command::CopyPath),
            (true, false, false, false, "backspace") => Choice::Run(Command::Trash),
            (true, false, false, false, "up") => Choice::Run(Command::Parent),
            (true, false, false, false, "r") => Choice::Run(Command::Refresh),
            (true, false, false, false, "i") => Choice::Run(Command::Permissions),
            (true, false, false, true, "r") => Choice::Run(Command::BulkRename),
            (true, false, false, true, "o") => Choice::Run(Command::Organize),
            (true, false, false, true, ".") => Choice::Run(Command::ToggleHidden),
            (true, true, false, false, "a") => Choice::ClearMarks,
            (false, false, true, false, "q") => Choice::Run(Command::SideView),
            (false, false, true, false, "`") => Choice::Run(Command::Terminal),
            (false, true, false, false, "d") => Choice::Run(Command::CompareFiles),
            (false, true, false, false, "f5") => Choice::Run(Command::Pack),
            (false, false, false, true, "f6") => Choice::Run(Command::Rename),
            _ => return false,
        };
        action == self.choice
    }

    pub(super) fn key(&self, keys: &Shortcuts) -> &'static str {
        match self.choice {
            Choice::Run(Command::BulkRename) => keys.hint(Command::Rename, self.hint),
            Choice::Run(action) => keys.hint(action, self.hint),
            _ => self.hint,
        }
    }
}
