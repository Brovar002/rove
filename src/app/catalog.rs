//! Availability shared by the palette, file-menu rows, function bar and
//! command dispatcher. Item-specific checks still belong to each operation.
use super::{Command, Rove, Tab};
use crate::{i18n::Message, tr};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Location {
    Local,
    Archive,
    Remote,
    Results,
}

impl Location {
    fn of(tab: &Tab) -> Self {
        if tab.results.is_some() {
            Self::Results
        } else if tab.remote.is_some() {
            Self::Remote
        } else if tab.archive.is_some() {
            Self::Archive
        } else {
            Self::Local
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct CommandContext {
    pub here: Location,
    pub there: Location,
    pub source_ready: bool,
    pub target_ready: bool,
    pub writing: bool,
    pub overlay: bool,
    pub multiple: bool,
    pub source_zip: bool,
    pub target_zip: bool,
}

// A private stage makes the destination listing dirty until the active
// transfer finishes. Queuing another F5/F6 needs the pinned folder identity,
// never one of its stale rows. Sources still require a current listing.
fn listing_ready(tab: &Tab, queued_target: bool) -> bool {
    !tab.loading
        && !tab.projecting()
        && tab.error.is_none()
        && (!tab.dirty || (queued_target && tab.is_folder() && tab.directory_id.is_some()))
        && !tab
            .remote
            .as_ref()
            .is_some_and(|r| r.listing || r.issue.is_some())
}

impl Rove {
    pub(crate) fn command_context(&self) -> CommandContext {
        let tab = self.panes[self.active].tab();
        let other = self.panes[1 - self.active].tab();
        CommandContext {
            here: Location::of(tab),
            there: Location::of(other),
            source_ready: listing_ready(tab, false),
            target_ready: listing_ready(other, self.operation_job.is_some()),
            writing: self.operation_job.is_some()
                || !self.operation_queue.is_empty()
                || self.ai.writing(),
            overlay: self.overlay_open(),
            multiple: tab.selection.len() > 1,
            source_zip: tab.archive.as_ref().is_some_and(|v| v.writable()),
            target_zip: other.archive.as_ref().is_some_and(|v| v.writable()),
        }
    }
}

impl CommandContext {
    #[cfg(test)]
    pub(crate) fn panes(here: Location, there: Location) -> Self {
        Self {
            here,
            there,
            source_ready: true,
            target_ready: true,
            writing: false,
            overlay: false,
            multiple: false,
            source_zip: false,
            target_zip: false,
        }
    }

    pub(crate) fn copy_label(self) -> Option<Message> {
        use Location::*;
        match (self.here, self.there) {
            (Local | Results, Local) => Some(tr::panels::COPY_TO_PANE),
            (Local, Remote) => Some(tr::shortcuts::UPLOAD),
            (Remote, Remote) => Some(tr::transfer_controls::RELAY),
            (Remote, Local) => Some(tr::shortcuts::DOWNLOAD),
            (Archive, Local) => Some(tr::common::EXTRACT),
            (Local | Archive, Archive) if self.target_zip => Some(tr::zip_actions::ADD),
            _ => None,
        }
    }

    pub(crate) fn label(self, cmd: Command, fallback: Message) -> Message {
        match cmd {
            Command::Open if self.here == Location::Results => tr::results_panel::OPEN_FOLDER,
            Command::Parent | Command::Back if self.here == Location::Results => {
                tr::results_panel::CLOSE
            }
            Command::Search if self.here == Location::Results => tr::results_panel::REFINE,
            Command::Refresh if self.here == Location::Results => tr::results_panel::REFRESH,
            Command::Copy => self.copy_label().unwrap_or(fallback),
            Command::Terminal if self.here == Location::Remote => tr::ssh::COMMAND,
            Command::Trash if self.here == Location::Remote => tr::remote_trash::TRASH,
            Command::Trash if self.source_zip => tr::zip_actions::REMOVE,
            Command::CopyPath if self.here == Location::Remote => tr::file_menu::COPY_ADDRESS,
            _ => fallback,
        }
    }

    pub(crate) fn check(self, command: Command) -> Result<(), &'static str> {
        use Command::*;
        use Location::*;
        if self.overlay {
            return Err(tr::common::FILE_OPERATION_BUSY.get());
        }
        if command == CompareFiles {
            if self.here == Archive
                || self.there == Archive
                || !self.source_ready
                || !self.target_ready
            {
                return Err(tr::file_diff::SELECT.get());
            }
            return if self.writing {
                Err(tr::common::FILE_OPERATION_BUSY.get())
            } else {
                Ok(())
            };
        }
        if self.here == Archive || self.there == Archive {
            let change = match command {
                Copy if self.there == Archive
                    && self.target_zip
                    && matches!(self.here, Local | Archive) =>
                {
                    true
                }
                Move if (self.here == Local && self.target_zip)
                    || (self.source_zip && (self.there == Local || self.target_zip)) =>
                {
                    true
                }
                Undo if self.here == Archive => true,
                Edit | Rename | CreateDirectory | Trash if self.source_zip => true,
                _ => false,
            };
            if change {
                if self.writing {
                    return Err(tr::common::FILE_OPERATION_BUSY.get());
                }
                return if self.source_ready
                    && (self.target_ready || !matches!(command, Copy | Move))
                {
                    Ok(())
                } else {
                    Err(tr::file_menu::STALE.get())
                };
            }
        }
        if self.there == Results && matches!(command, Copy | Move | Compare | Sync) {
            return Err(tr::results_panel::DESTINATION.get());
        }
        if self.here == Results {
            // A query is a collection of local sources, never a writable directory.
            match command {
                Refresh | Search | FocusFilter | FocusPath | CloseTab | NewTab | Back | Parent
                | SwapPanes | Transfers | Recovery | Settings | Language | Places => return Ok(()),
                Copy | Move if self.there != Local => {
                    return Err(tr::results_panel::DESTINATION.get());
                }
                Undo if self.writing => return Err(tr::common::FILE_OPERATION_BUSY.get()),
                BulkRename | Rename if self.writing => {
                    return Err(tr::common::FILE_OPERATION_BUSY.get());
                }
                Copy | Move | Rename | BulkRename | Edit | Trash | Preview | Open | SideView
                | Reveal | CopyPath | CopySelection | CutSelection | Undo => {
                    if !self.source_ready || (!self.target_ready && matches!(command, Copy | Move))
                    {
                        return Err(tr::file_menu::STALE.get());
                    }
                    return Ok(());
                }
                _ => return Err(tr::results_panel::UNAVAILABLE.get()),
            }
        }
        let local = self.here == Local;
        let command = if command == Rename && self.multiple && local {
            BulkRename
        } else {
            command
        };
        let supported = match command {
            // These remain usable when the current listing is being refreshed.
            FocusPath | FocusFilter | Refresh | Terminal | Transfers | Recovery | Places
            | Settings | Language | Connect | Parent | Back | Forward | NewTab | CloseTab
            | SwapPanes | ToggleHidden => return Ok(()),
            Disconnect => {
                return if self.here == Remote {
                    Ok(())
                } else {
                    Err(tr::remote::NOT_CONNECTED.get())
                };
            }
            Permissions => self.here == Remote,
            CompareFiles => unreachable!(),
            SideView | BrowseArchive => local || self.here == Archive,
            Open | Preview | CopyPath => true,
            Reveal => self.here != Remote,
            Star | Rename | CreateDirectory | Trash | Edit | Undo => self.here != Archive,
            Compare | Sync => {
                if self.here == Archive
                    || self.there == Archive
                    || (self.here == Remote && self.there == Remote)
                {
                    return Err(if self.here == Remote || self.there == Remote {
                        tr::sync_panel::COMPARE_REQUIRED.get()
                    } else {
                        tr::panels::COMPARE_FOLDERS_REQUIRED.get()
                    });
                }
                true
            }
            Copy | Move => {
                if self.there == Archive {
                    return Err(tr::panels::LOCAL_DESTINATION_HINT.get());
                }
                if self.copy_label().is_none() {
                    return Err(tr::remote::LOCAL_PANEL_REQUIRED.get());
                }
                if command == Move && !(local && self.there == Local) {
                    return Err(if self.here == Archive {
                        tr::panels::EXTRACT_HINT.get()
                    } else {
                        tr::remote::TRANSFER_REQUIRES_COPY.get()
                    });
                }
                true
            }
            BulkRename | Organize | Duplicates | Jump | Search | SaveWorkspace | Pack
            | CopySelection | CutSelection | Paste | Git | Codex | CodexTerminal | Claude
            | ClaudeTask | UserCommands | RecordMacro | PlayMacro => local,
        };
        if !supported {
            return Err(match self.here {
                Archive => tr::panels::EXTRACT_HINT.get(),
                Remote => tr::remote::SUPPORTED_ACTIONS.get(),
                Local => tr::remote::NOT_CONNECTED.get(),
                Results => tr::results_panel::UNAVAILABLE.get(),
            });
        }
        // Background transfers can accept more jobs. Exclusive tools and
        // local undo, however, need the previous write to have finished.
        if self.writing
            && (matches!(
                command,
                Git | BulkRename | Duplicates | Organize | Sync | Compare
            ) || command == Undo && local)
        {
            return Err(tr::common::FILE_OPERATION_BUSY.get());
        }
        if !self.source_ready
            || (!self.target_ready && matches!(command, Copy | Move | Compare | Sync))
        {
            return Err(tr::file_menu::STALE.get());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::command_list;
    use super::*;
    use crate::shortcuts::{Shortcut, Shortcuts};
    use Location::*;

    #[test]
    fn command_surfaces_agree_for_each_pane_and_overlay() {
        let keys = Shortcuts::default();
        for here in [Local, Archive, Remote, Results] {
            for there in [Local, Archive, Remote, Results] {
                let ready = CommandContext::panes(here, there);
                for context in [
                    ready,
                    CommandContext {
                        writing: true,
                        ..ready
                    },
                    CommandContext {
                        overlay: true,
                        ..ready
                    },
                    CommandContext {
                        source_ready: false,
                        ..ready
                    },
                    CommandContext {
                        target_ready: false,
                        ..ready
                    },
                ] {
                    let palette: Vec<_> = command_list("", &keys, Some(context))
                        .map(|(command, _, _)| command)
                        .collect();
                    if context.overlay {
                        assert!(palette.is_empty());
                    }
                    for shortcut in Shortcut::ALL.iter().copied() {
                        if let Some(action) = shortcut.command() {
                            assert_eq!(
                                palette.contains(&action),
                                shortcut.context_label(context).is_some(),
                                "{action:?} in {context:?}"
                            );
                        }
                    }
                }
                let allowed = |cmd| ready.check(cmd).is_ok();
                assert_eq!(
                    allowed(Command::Move),
                    matches!(here, Local | Results) && there == Local
                );
                assert_eq!(
                    allowed(Command::Copy),
                    there == Local || matches!(here, Local | Remote) && there == Remote
                );
                assert_eq!(
                    allowed(Command::Compare),
                    matches!(here, Local | Remote)
                        && matches!(there, Local | Remote)
                        && (here == Local || there == Local)
                );
                assert_eq!(allowed(Command::Permissions), here == Remote);
                assert_eq!(allowed(Command::Trash), here != Archive);
                assert_eq!(allowed(Command::Git), here == Local);
            }
        }
    }

    #[test]
    fn zip_commands_and_labels_follow_the_write_target() {
        let read = CommandContext::panes(Archive, Local);
        let write = CommandContext {
            source_zip: true,
            ..read
        };
        let destination = CommandContext {
            target_zip: true,
            ..CommandContext::panes(Local, Archive)
        };
        for cmd in [
            Command::Edit,
            Command::Rename,
            Command::Move,
            Command::Trash,
            Command::CreateDirectory,
        ] {
            assert!(read.check(cmd).is_err());
            assert!(write.check(cmd).is_ok());
            assert!(
                CommandContext {
                    writing: true,
                    ..write
                }
                .check(cmd)
                .is_err()
            );
        }
        assert_eq!(
            Shortcut::Trash.context_label(write),
            Some(tr::zip_actions::DELETE.get())
        );
        assert_eq!(
            Shortcut::Copy.context_label(destination),
            Some(tr::zip_actions::ADD.get())
        );
        for cmd in [Command::SideView, Command::Copy, Command::Undo] {
            assert!(read.check(cmd).is_ok());
        }
        for cmd in [Command::Copy, Command::Move] {
            assert!(destination.check(cmd).is_ok());
            assert!(
                CommandContext {
                    target_ready: false,
                    ..destination
                }
                .check(cmd)
                .is_err()
            );
        }
    }

    #[test]
    fn file_comparison_needs_two_current_sources() {
        for here in [Local, Remote, Results, Archive] {
            for there in [Local, Remote, Results, Archive] {
                let ready = CommandContext::panes(here, there);
                assert_eq!(
                    ready.check(Command::CompareFiles).is_ok(),
                    ![here, there].contains(&Archive)
                );
                for unavailable in [
                    CommandContext {
                        source_ready: false,
                        ..ready
                    },
                    CommandContext {
                        target_ready: false,
                        ..ready
                    },
                    CommandContext {
                        writing: true,
                        ..ready
                    },
                    CommandContext {
                        overlay: true,
                        ..ready
                    },
                ] {
                    assert!(unavailable.check(Command::CompareFiles).is_err());
                }
            }
        }
    }

    #[test]
    fn search_tab_allows_file_commands_but_cannot_receive_writes() {
        let results = CommandContext::panes(Results, Local);
        for command in [
            Command::Search,
            Command::Edit,
            Command::Preview,
            Command::Trash,
            Command::Move,
            Command::Copy,
            Command::Rename,
            Command::SideView,
            Command::Refresh,
        ] {
            assert!(results.check(command).is_ok(), "{command:?}");
        }
        for command in [
            Command::Paste,
            Command::CreateDirectory,
            Command::Sync,
            Command::Pack,
            Command::Organize,
            Command::Git,
            Command::Codex,
        ] {
            assert!(results.check(command).is_err(), "{command:?}");
        }
        assert!(
            CommandContext {
                multiple: true,
                ..results
            }
            .check(Command::Rename)
            .is_ok()
        );
        assert!(
            CommandContext {
                source_ready: false,
                ..results
            }
            .check(Command::Trash)
            .is_err()
        );
        assert!(
            CommandContext::panes(Results, Results)
                .check(Command::Copy)
                .is_err()
        );
    }

    #[test]
    fn only_a_pinned_destination_can_accept_queued_writes_while_dirty() {
        let mut tab = Tab::new(1, "/test".into());
        tab.loading = false;
        tab.dirty = true;
        tab.directory_id = None;
        assert!(!listing_ready(&tab, true));
        tab.directory_id = Some((1, 2));
        assert!(listing_ready(&tab, true));
        assert!(!listing_ready(&tab, false));
        tab.loading = true;
        assert!(!listing_ready(&tab, true));
        tab.loading = false;
        tab.error = Some("missing".into());
        assert!(!listing_ready(&tab, true));
    }

    #[test]
    fn queued_transfers_keep_navigation_and_ssh_hints_available() {
        let mut keys = Shortcuts::default();
        keys.set(0, Shortcut::Terminal);
        for here in [Local, Archive, Remote] {
            let context = CommandContext {
                writing: true,
                ..CommandContext::panes(here, Local)
            };
            let hits = |query| command_list(query, &keys, Some(context)).collect::<Vec<_>>();
            assert_eq!(hits(hotkey!(primary, "L"))[0].0, Command::FocusPath);
            assert_eq!(hits("F2")[0].0, Command::Terminal);
            if here == Remote {
                assert_eq!(hits("F2")[0].1, tr::ssh::COMMAND.get());
            }
            assert_eq!(hits("F5")[0].0, Command::Copy);
            assert!(context.check(Command::Compare).is_err());
            assert!(context.check(Command::Git).is_err());
        }
    }
}
