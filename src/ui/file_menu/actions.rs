//! Channel-specific capabilities and the shortcuts that are actually active.
use super::*;

#[derive(Default)]
struct Rows(Vec<Row>);

impl Rows {
    fn add(
        &mut self,
        group: u8,
        choice: impl Into<Choice>,
        icon: Icon,
        label: &'static str,
        hint: &'static str,
    ) {
        self.0.push(Row {
            group,
            choice: choice.into(),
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
        let mut rows = Rows::default();
        let local = self.here == Local;
        if matches!(self.scope, Scope::Directory | Scope::Parent) {
            if self.scope == Scope::Parent
                && let Some(label) = self.parent
            {
                rows.add(0, Parent, Icon::Parent, label, hotkey!(primary, "↑"));
            }
            if self.available && self.here != Archive {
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
                if self.available {
                    rows.add(
                        2,
                        Choice::RevealFolder,
                        Icon::Folder,
                        panels::SHOW_IN_FINDER.get(),
                        "",
                    );
                    rows.add(
                        2,
                        Terminal,
                        Icon::Terminal,
                        common::TERMINAL.get(),
                        "Ctrl \u{60}",
                    );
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
            if self.here == Remote {
                rows.add(
                    4,
                    Disconnect,
                    Icon::Server,
                    panels::DISCONNECT_SFTP.get(),
                    "",
                );
            }
            return rows.0;
        }

        let single = self.scope == Scope::Item;
        if single {
            if local || self.directory && !(self.here == Remote && self.symlink) {
                rows.add(
                    0,
                    Open,
                    if self.directory {
                        Icon::Folder
                    } else {
                        Icon::Arrow
                    },
                    if self.archive {
                        panels::BROWSE_ARCHIVE.get()
                    } else {
                        panels::OPEN.get()
                    },
                    "↵",
                );
            }
            if self.directory && local {
                rows.add(0, Choice::OpenTab, Icon::Plus, words::OPEN_TAB.get(), "");
                if self.there == Local {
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
                && (self.here != Remote
                    || !self.symlink && self.size <= crate::sftp::MAX_PREVIEW_BYTES)
            {
                rows.add(
                    0,
                    Preview,
                    Icon::Book,
                    crate::tr::shortcuts::VIEW.get(),
                    "F3",
                );
            }
            if self.here != Archive
                && !self.directory
                && !self.symlink
                && !self.archive
                && self.size <= crate::editor::MAX_BYTES as u64
            {
                rows.add(0, Edit, Icon::Edit, panels::EDIT.get(), "F4");
            }
            if local && (!self.symlink || self.peek) {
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

        if self.writable_target {
            let transfer = match (self.here, self.there) {
                (Local, Local) => Some(panels::COPY_TO_PANE.get()),
                (Local, Remote) => Some(crate::tr::shortcuts::UPLOAD.get()),
                (Remote, Local) => Some(crate::tr::shortcuts::DOWNLOAD.get()),
                (Archive, Local) => Some(common::EXTRACT.get()),
                _ => None,
            };
            if let Some(label) = transfer {
                rows.add(1, Copy, Icon::Copy, label, "F5");
            }
            if local && self.there == Local {
                rows.add(1, Move, Icon::Move, panels::MOVE_TO_PANE.get(), "F6");
            }
        }
        if local || (single && self.here == Remote) {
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
        if single && self.here == Remote && !self.symlink {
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
        if local {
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
                if self.here == Remote {
                    words::COPY_ADDRESS.get()
                } else {
                    panels::COPY_PATH.get()
                },
                hotkey!(shift, "C"),
            );
            if local {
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
        if local || self.here == Remote {
            let label = if local {
                panels::TRASH_MENU.get()
            } else {
                crate::tr::remote_trash::TRASH.get()
            };
            rows.add(4, Trash, Icon::Trash, label, hotkey!(primary, "⌫"));
        }
        rows.0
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
