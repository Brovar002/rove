//! Only file-panel function keys are customizable. Keep their stable, serialized
//! action names independent of both the UI language and the GPUI bindings.
use crate::app::{Command, Rove, commands};
use crate::tr;
use gpui::{Context, Window};
use serde::{Deserialize, Deserializer, Serialize};
use std::mem::discriminant;

pub(crate) const KEY_NAMES: [&str; 9] = ["F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10"];

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(transparent)]
pub(crate) struct Shortcuts([Shortcut; KEY_NAMES.len()]);

impl Default for Shortcuts {
    fn default() -> Self {
        use Shortcut::*;
        Self([
            Rename,
            Preview,
            Edit,
            Copy,
            Move,
            CreateDirectory,
            Trash,
            Commands,
            Quit,
        ])
    }
}

impl<'de> Deserialize<'de> for Shortcuts {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // A missing or retired action must not shift the remaining keys or
        // discard the user's saved tabs. Only allow known action names.
        let mut keys = Self::default();
        if let serde_json::Value::Array(values) = serde_json::Value::deserialize(deserializer)? {
            for (slot, value) in keys.0.iter_mut().zip(values) {
                if value.is_string()
                    && let Ok(action) = serde_json::from_value(value)
                {
                    *slot = action;
                }
            }
        }
        Ok(keys)
    }
}

impl Shortcuts {
    pub fn get(&self, index: usize) -> Shortcut {
        self.0[index]
    }

    pub fn set(&mut self, index: usize, action: Shortcut) {
        if let Some(slot) = self.0.get_mut(index) {
            *slot = action;
        }
    }

    pub fn hint(&self, command: Command, fallback: &'static str) -> &'static str {
        for (index, action) in self.0.iter().enumerate() {
            if action.matches(command) {
                return KEY_NAMES[index];
            }
        }
        // Keep independent shortcuts like ⌘P and ⌥F5, but never display an
        // unbound default F key as a shortcut for its previous command.
        if KEY_NAMES.contains(&fallback) {
            ""
        } else {
            fallback
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Shortcut {
    Rename,
    Preview,
    Edit,
    Copy,
    Move,
    CreateDirectory,
    Trash,
    Commands,
    Quit,
    Jump,
    Search,
    Compare,
    SideView,
    Git,
    Agents,
    Terminal,
    FocusFilter,
    Refresh,
    Places,
    SwapPanes,
    ToggleHidden,
    CopyPath,
}

impl Shortcut {
    pub const ALL: &'static [Self] = &[
        Self::Rename,
        Self::Preview,
        Self::Edit,
        Self::Copy,
        Self::Move,
        Self::CreateDirectory,
        Self::Trash,
        Self::Commands,
        Self::Quit,
        Self::Jump,
        Self::Search,
        Self::Compare,
        Self::SideView,
        Self::Git,
        Self::Agents,
        Self::Terminal,
        Self::FocusFilter,
        Self::Refresh,
        Self::Places,
        Self::SwapPanes,
        Self::ToggleHidden,
        Self::CopyPath,
    ];

    pub fn command(self) -> Option<Command> {
        Some(match self {
            Self::Rename => Command::Rename,
            Self::Preview => Command::Preview,
            Self::Edit => Command::Edit,
            Self::Copy => Command::Copy,
            Self::Move => Command::Move,
            Self::CreateDirectory => Command::CreateDirectory,
            Self::Trash => Command::Trash,
            Self::Commands | Self::Quit => return None,
            Self::Jump => Command::Jump,
            Self::Search => Command::Search,
            Self::Compare => Command::Compare,
            Self::SideView => Command::SideView,
            Self::Git => Command::Git,
            Self::Agents => Command::Codex,
            Self::Terminal => Command::Terminal,
            Self::FocusFilter => Command::FocusFilter,
            Self::Refresh => Command::Refresh,
            Self::Places => Command::Places,
            Self::SwapPanes => Command::SwapPanes,
            Self::ToggleHidden => Command::ToggleHidden,
            Self::CopyPath => Command::CopyPath,
        })
    }

    fn matches(self, command: Command) -> bool {
        self.command()
            .is_some_and(|c| discriminant(&c) == discriminant(&command))
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Rename => tr::shortcuts::RENAME.get(),
            Self::Preview => tr::shortcuts::VIEW.get(),
            Self::Edit => tr::shortcuts::EDIT.get(),
            Self::Copy => tr::shortcuts::COPY.get(),
            Self::Move => tr::shortcuts::MOVE_LABEL.get(),
            Self::CreateDirectory => tr::common::FOLDER.get(),
            Self::Trash => tr::shortcuts::TRASH.get(),
            Self::Commands => tr::common::COMMANDS.get(),
            Self::Quit => tr::shortcuts::QUIT.get(),
            Self::Jump => tr::shortcuts::JUMP.get(),
            Self::Search => tr::shortcuts::SEARCH.get(),
            Self::Compare => tr::shortcuts::COMPARE.get(),
            Self::SideView => tr::shortcuts::PEEK.get(),
            Self::Git => "Git",
            Self::Agents => tr::common::AGENTS.get(),
            Self::Terminal => tr::common::TERMINAL.get(),
            Self::FocusFilter => tr::shortcuts::FILTER.get(),
            Self::Refresh => tr::common::REFRESH.get(),
            Self::Places => tr::shortcuts::PLACES.get(),
            Self::SwapPanes => tr::shortcuts::SWAP.get(),
            Self::ToggleHidden => tr::shortcuts::HIDDEN.get(),
            Self::CopyPath => tr::common::PATH.get(),
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Commands => tr::shortcuts::COMMAND_PALETTE.get(),
            Self::Quit => tr::common::QUIT_ROVE.get(),
            _ => commands("", &Shortcuts::default())
                .find(|&(c, _, _)| self.matches(c))
                .map_or_else(|| self.label(), |(_, label, _)| label),
        }
    }

    /// Keep transfer and selection hints attached to their actions, even
    /// after a key has been reassigned.
    pub fn panel_label(self, this: &Rove) -> Option<&'static str> {
        let tab = this.panes[this.active].tab();
        let other = this.panes[1 - this.active].tab();
        let archive = tab.archive.is_some();
        let remote = tab.remote.is_some();
        let sending = other.remote.is_some();
        let local = !archive && !remote;
        match self {
            Self::Rename | Self::CreateDirectory if archive => None,
            Self::Terminal if remote => Some(tr::ssh::LABEL.get()),
            Self::Edit | Self::Trash if archive => None,
            Self::Jump | Self::Search | Self::SideView | Self::Git | Self::Agents if !local => None,
            Self::Move if !local || sending || other.archive.is_some() => None,
            Self::Compare if archive || other.archive.is_some() || (remote && sending) => None,
            Self::Rename if !remote && tab.selection.len() > 1 => {
                Some(tr::shortcuts::BATCH_RENAME.get())
            }
            Self::Copy if archive => Some(tr::common::EXTRACT.get()),
            Self::Copy if remote => Some(tr::shortcuts::DOWNLOAD.get()),
            Self::Copy if sending => Some(tr::shortcuts::UPLOAD.get()),
            _ => Some(self.label()),
        }
    }

    pub fn invoke(self, this: &mut Rove, window: &mut Window, cx: &mut Context<Rove>) {
        match self {
            Self::Commands => this.show_commands(window, cx),
            Self::Quit => this.request_quit(window, cx),
            _ => {
                if let Some(command) = self.command() {
                    this.execute(command, window, cx);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn original_bindings_agree_with_the_command_palette() {
        let keys = Shortcuts::default();
        for (command, _, hint) in commands("", &keys) {
            assert_eq!(keys.hint(command, hint), hint);
        }
        assert_eq!(keys.get(7), Shortcut::Commands);
        assert_eq!(keys.get(8), Shortcut::Quit);
    }

    #[test]
    fn remapping_replaces_stale_hints_and_preserves_independent_bindings() {
        let mut keys = Shortcuts::default();
        keys.set(3, Shortcut::Git);
        assert_eq!(keys.hint(Command::Git, "⌘G"), "F5");
        assert_eq!(keys.hint(Command::Copy, "F5"), "");
        assert_eq!(keys.hint(Command::Pack, "⌥F5"), "⌥F5");
        keys.set(8, Shortcut::Copy);
        assert_eq!(keys.hint(Command::Copy, "F5"), "F10");
        keys.set(3, Shortcut::Search);
        assert_eq!(keys.hint(Command::Git, "⌘G"), "⌘G");
        let text = serde_json::to_string(&keys).unwrap();
        assert_eq!(serde_json::from_str::<Shortcuts>(&text).unwrap(), keys);
    }

    #[test]
    fn invalid_or_retired_actions_leave_only_their_own_key_at_default() {
        let keys: Shortcuts =
            serde_json::from_str(r#"["git","retired_action",null,{},42,{"quit":null},"agents"]"#)
                .unwrap();
        let mut expected = Shortcuts::default();
        expected.set(0, Shortcut::Git);
        expected.set(6, Shortcut::Agents);
        assert_eq!(keys, expected);
        for bad in ["null", "false", "{}", "[]"] {
            assert_eq!(
                serde_json::from_str::<Shortcuts>(bad).unwrap(),
                Shortcuts::default()
            );
        }
    }

    #[test]
    fn choices_have_unique_stable_names_and_compact_labels() {
        for (i, &choice) in Shortcut::ALL.iter().enumerate() {
            assert!(!Shortcut::ALL[..i].contains(&choice));
            assert!((1..=8).contains(&choice.label().chars().count()));
            assert!(!choice.description().is_empty());
            let text = serde_json::to_string(&choice).unwrap();
            assert_eq!(serde_json::from_str::<Shortcut>(&text).unwrap(), choice);
        }
    }
}
