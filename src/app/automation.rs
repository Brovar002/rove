//! Panel macros record a closed set of semantic operations. There is no
//! serialized keystroke, generic Command, or shell dispatch in the player.
mod template;
mod view;

use super::{FileNavigation, Rove, Sort, Tab};
use crate::{
    input::{InputEvent, TextInput},
    tr::automation as text,
};
use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, KeyBinding, ScrollHandle, ScrollStrategy,
    Subscription, Window, actions,
};
use serde::{Deserialize, Serialize};
const MAX_STEPS: usize = 128;

#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Step {
    Up,
    Down,
    First,
    Last,
    PageUp,
    PageDown,
    ExtendUp,
    ExtendDown,
    Toggle,
    SelectAll,
    Deselect,
    OtherPane,
    Sort(Sort, bool),
}

impl From<FileNavigation> for Step {
    fn from(value: FileNavigation) -> Self {
        match value {
            FileNavigation::Page(d) => {
                if d < 0 {
                    Self::PageUp
                } else {
                    Self::PageDown
                }
            }
            FileNavigation::Extend(d) => {
                if d < 0 {
                    Self::ExtendUp
                } else {
                    Self::ExtendDown
                }
            }
            FileNavigation::Deselect => Self::Deselect,
        }
    }
}

impl Step {
    // Returns whether to switch the active pane. Only in-memory tab data is
    // accessible here, so even a manually edited session cannot open a file.
    fn apply(self, tab: &mut Tab, row_height: f32) -> bool {
        match self {
            Self::OtherPane => return true,
            Self::First => tab.step(isize::MIN, false),
            Self::Last => tab.step(isize::MAX, false),
            Self::Up | Self::Down | Self::ExtendUp | Self::ExtendDown => tab.step(
                if matches!(self, Self::Up | Self::ExtendUp) {
                    -1
                } else {
                    1
                },
                matches!(self, Self::ExtendUp | Self::ExtendDown),
            ),
            Self::PageUp | Self::PageDown => {
                let (height, offset) = {
                    let handle = &tab.scroll.0.borrow().base_handle;
                    (
                        f32::from(handle.bounds().size.height),
                        -f32::from(handle.offset().y),
                    )
                };
                tab.page(
                    if self == Self::PageUp { -1 } else { 1 },
                    height,
                    offset,
                    row_height,
                );
            }
            Self::Toggle => {
                if let Some(i) = tab.cursor {
                    tab.toggle_row(i);
                }
                tab.step(1, false);
            }
            Self::SelectAll | Self::Deselect => tab.set_all_marks(self == Self::SelectAll),
            Self::Sort(sort, descending) => {
                tab.descending = descending;
                tab.sort = sort;
                tab.rebuild();
                if let Some(cursor) = tab.cursor {
                    tab.scroll.scroll_to_item(cursor, ScrollStrategy::Center);
                }
            }
        }
        false
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct SavedCommand {
    name: String,
    template: String,
}

#[derive(Clone, Default, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Book {
    #[serde(deserialize_with = "read_steps")]
    steps: Vec<Step>,
    commands: Vec<SavedCommand>,
}

// Reject a malformed sequence in full instead of partially replaying it or
// invalidating unrelated session state.
fn read_steps<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<Step>, D::Error> {
    let value = serde_json::Value::deserialize(d)?;
    Ok(serde_json::from_value::<Vec<Step>>(value)
        .ok()
        .filter(|v| v.len() <= MAX_STEPS)
        .unwrap_or_default())
}

impl Book {
    pub(crate) fn validate(&mut self) {
        let mut names = std::collections::HashSet::new();
        self.commands.retain(|c| {
            template::validate(c).is_ok() && names.insert(c.name.trim().to_lowercase())
        });
        self.commands.truncate(template::MAX_COMMANDS);
    }
    fn save(&mut self, index: Option<usize>, cmd: SavedCommand) -> Result<usize, &'static str> {
        template::validate(&cmd)?;
        if self.commands.iter().enumerate().any(|(i, c)| {
            Some(i) != index && c.name.trim().to_lowercase() == cmd.name.to_lowercase()
        }) {
            return Err(text::DUPLICATE_NAME.get());
        }
        if let Some(i) = index {
            self.commands[i] = cmd;
            Ok(i)
        } else if self.commands.len() >= template::MAX_COMMANDS {
            Err(text::COMMAND_LIMIT.get())
        } else {
            self.commands.push(cmd);
            Ok(self.commands.len() - 1)
        }
    }
}

#[derive(Default)]
pub(crate) struct Automation {
    pub(crate) dialog: Option<Dialog>,
    pub(crate) recording: Option<Vec<Step>>,
    pub(crate) playing: Option<usize>,
}
impl Automation {
    pub(crate) fn active(&self) -> bool {
        self.recording.is_some() || self.playing.is_some()
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    List,
    Edit(Option<usize>),
    Delete,
    Clear,
    Replace,
}

pub(crate) struct Dialog {
    pub(crate) focus: FocusHandle,
    index: usize,
    scroll: ScrollHandle,
    mode: Mode,
    fields: [Entity<TextInput>; 2],
    _subscriptions: Vec<Subscription>,
    error: Option<&'static str>,
}

actions!(
    rove_automation,
    [
        Cancel, Accept, Prev, Next, New, Edit, Remove, Field, Save, Record, Play
    ]
);

pub(super) fn init(cx: &mut App) {
    let list = Some("RoveSaved && !RoveTextInput");
    let any = Some("RoveSaved");
    cx.bind_keys([
        KeyBinding::new("escape", Cancel, list),
        KeyBinding::new("secondary-w", Cancel, any),
        KeyBinding::new("enter", Accept, list),
        KeyBinding::new("up", Prev, list),
        KeyBinding::new("down", Next, list),
        KeyBinding::new(crate::keymap::RECORD, Record, list),
        KeyBinding::new(crate::keymap::PLAY, Play, list),
        KeyBinding::new("secondary-n", New, list),
        KeyBinding::new("secondary-e", Edit, list),
        KeyBinding::new(crate::keymap::REMOVE, Remove, list),
        KeyBinding::new("tab", Field, any),
        KeyBinding::new("shift-tab", Field, any),
        KeyBinding::new("secondary-s", Save, Some("RoveSaved && RoveTextInput")),
    ]);
}

fn ready(tab: &Tab) -> bool {
    tab.archive.is_none()
        && tab.remote.is_none()
        && !tab.loading
        && !tab.projecting()
        && tab.error.is_none()
}

impl Rove {
    pub(crate) fn panel_step(&mut self, step: Step, w: &mut Window, cx: &mut Context<Self>) {
        self.automation.playing = None;
        let tab = self.panes[self.active].tab_mut();
        if tab.projecting() && !matches!(step, Step::OtherPane | Step::Sort(..)) {
            // Keep rapid keyboard commands deterministic against the new rows.
            tab.rebuild();
        }
        if let Some(steps) = &mut self.automation.recording {
            if steps.len() < MAX_STEPS {
                steps.push(step);
            } else {
                self.automation.recording = None;
                self.status = Some(text::RECORDING_LIMIT.get().into());
            }
        }
        // Recorded steps stay synchronous during playback. Interactive
        // sorting can project a snapshot without blocking the next frame.
        if self.automation.recording.is_none()
            && let Step::Sort(sort, descending) = step
        {
            let tab = self.panes[self.active].tab_mut();
            tab.sort = sort;
            tab.descending = descending;
            if self.project_large_tab(self.active, false, cx) {
                self.focus.focus(w);
                return;
            }
        }
        self.apply_step(step, w, cx);
    }

    fn apply_step(&mut self, step: Step, w: &mut Window, cx: &mut Context<Self>) {
        if step.apply(
            self.panes[self.active].tab_mut(),
            self.places.density.height(),
        ) {
            self.activate(1 - self.active, w, cx);
        } else {
            self.focus.focus(w);
            cx.notify();
        }
    }

    pub(crate) fn cancel_macro(&mut self, cx: &mut Context<Self>) {
        self.automation.playing = None;
        self.automation.recording = None;
        self.status = Some(text::CANCELLED.get().into());
        cx.notify();
    }

    pub(crate) fn toggle_macro(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(steps) = self.automation.recording.take() {
            self.status = Some(if steps.is_empty() {
                text::EMPTY_RECORDING.get().into()
            } else {
                let msg = text::recorded(&steps.len());
                self.places.automation.steps = steps;
                msg
            });
        } else if self.automation.playing.is_some() {
            self.cancel_macro(cx);
        } else {
            self.status = None;
            self.automation.recording = Some(Vec::new());
            self.focus.focus(w);
        }
        cx.notify();
    }

    pub(crate) fn play_macro(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.automation.active() {
            return;
        }
        if self.places.automation.steps.is_empty() {
            self.status = Some(text::NO_RECORDING.get().into());
            cx.notify();
            return;
        }
        self.status = None;
        self.focus.focus(w);
        self.automation.playing = Some(0);
        self.play_next(w, cx);
    }

    fn play_next(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(i) = self.automation.playing else {
            return;
        };
        let step = self.places.automation.steps[i];
        if self.overlay_open()
            || self.commands_open
            || !self.focus.is_focused(w)
            || !w.is_window_active()
            || !ready(self.panes[self.active].tab())
            || step == Step::OtherPane && !ready(self.panes[1 - self.active].tab())
        {
            self.cancel_macro(cx);
            return;
        }
        self.apply_step(step, w, cx);
        if i + 1 == self.places.automation.steps.len() {
            self.automation.playing = None;
            self.status = Some(text::PLAYED.get().into());
        } else {
            self.automation.playing = Some(i + 1);
            // Yield between steps so page geometry can settle, and Esc can stop a long run.
            cx.on_next_frame(w, |this, w, cx| this.play_next(w, cx));
        }
    }

    pub(crate) fn open_user_commands(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.overlay_open() {
            return;
        }
        let focus = cx.focus_handle();
        focus.focus(w);
        let fields = [text::NAME_PLACEHOLDER.get(), "ls -lh {selected}"]
            .map(|s| cx.new(|cx| TextInput::new(s, cx)));
        let mut subscriptions = Vec::new();
        for (i, field) in fields.iter().enumerate() {
            subscriptions.push(cx.subscribe_in(
                field,
                w,
                move |this, _, event, w, cx| match event {
                    InputEvent::Changed(_) => {
                        if let Some(d) = &mut this.automation.dialog {
                            d.error = None;
                            cx.notify();
                        }
                    }
                    InputEvent::Cancelled => this.back_user_commands(w, cx),
                    InputEvent::Submitted(_) if i == 0 => this.switch_user_field(w, cx),
                    InputEvent::Submitted(_) => this.save_user_command(w, cx),
                },
            ));
        }
        self.automation.dialog = Some(Dialog {
            focus,
            index: 0,
            scroll: Default::default(),
            mode: Mode::List,
            fields,
            _subscriptions: subscriptions,
            error: None,
        });
        cx.notify();
    }

    pub(crate) fn back_user_commands(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(d) = &mut self.automation.dialog {
            if d.mode == Mode::List {
                self.automation.dialog = None;
                self.focus.focus(w);
            } else {
                d.mode = Mode::List;
                d.error = None;
                d.focus.focus(w);
            }
            cx.notify();
        }
    }
    fn dialog_macro(&mut self, play: bool, w: &mut Window, cx: &mut Context<Self>) {
        if self
            .automation
            .dialog
            .as_ref()
            .is_some_and(|d| d.mode == Mode::List)
        {
            self.back_user_commands(w, cx);
            if play {
                self.play_macro(w, cx);
            } else {
                self.toggle_macro(w, cx);
            }
        }
    }

    fn edit_user_command(&mut self, new: bool, w: &mut Window, cx: &mut Context<Self>) {
        let Some(d) = &mut self.automation.dialog else {
            return;
        };
        if d.mode != Mode::List {
            return;
        }
        let saved = (!new).then_some(d.index);
        let (name, template) = if let Some(i) = saved {
            let Some(cmd) = self.places.automation.commands.get(i) else {
                return;
            };
            (cmd.name.as_str(), cmd.template.as_str())
        } else {
            ("", "")
        };
        d.fields[0].update(cx, |f, cx| f.set_text(name, cx));
        d.fields[1].update(cx, |f, cx| f.set_text(template, cx));
        d.error = None;
        d.mode = Mode::Edit(saved);
        d.fields[0].read(cx).focus_handle.focus(w);
        cx.notify();
    }
    fn switch_user_field(&self, w: &mut Window, cx: &Context<Self>) {
        if let Some(d) = &self.automation.dialog
            && matches!(d.mode, Mode::Edit(_))
        {
            let index = usize::from(d.fields[0].read(cx).focus_handle.is_focused(w));
            d.fields[index].read(cx).focus_handle.focus(w);
        }
    }
    fn save_user_command(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(d) = &mut self.automation.dialog else {
            return;
        };
        let Mode::Edit(i) = d.mode else { return };
        let cmd = SavedCommand {
            name: d.fields[0].read(cx).text().trim().to_owned(),
            template: d.fields[1].read(cx).text().trim().to_owned(),
        };
        match self.places.automation.save(i, cmd) {
            Ok(index) => {
                d.index = index;
                d.scroll.scroll_to_item(index);
                self.back_user_commands(w, cx);
            }
            Err(msg) => {
                d.error = Some(msg);
                cx.notify();
            }
        }
    }
    fn choose_command(&mut self, delta: isize, cx: &mut Context<Self>) {
        if let Some(d) = &mut self.automation.dialog
            && d.mode == Mode::List
        {
            d.index = d
                .index
                .saturating_add_signed(delta)
                .min(self.places.automation.commands.len().saturating_sub(1));
            d.scroll.scroll_to_item(d.index);
            d.error = None;
            cx.notify();
        }
    }
    fn confirm_user_action(&mut self, mode: Mode, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(d) = &mut self.automation.dialog
            && d.mode == Mode::List
            && (mode != Mode::Delete || !self.places.automation.commands.is_empty())
        {
            d.error = None;
            d.mode = mode;
            d.focus.focus(w);
            cx.notify();
        }
    }
    fn accept_user_command(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.has_conflict() {
            return;
        }
        let Some(d) = &mut self.automation.dialog else {
            return;
        };
        match d.mode {
            Mode::Edit(_) => self.save_user_command(w, cx),
            Mode::Clear => {
                self.places.automation.steps.clear();
                self.back_user_commands(w, cx);
            }
            Mode::Delete => {
                self.places.automation.commands.remove(d.index);
                d.index = d
                    .index
                    .min(self.places.automation.commands.len().saturating_sub(1));
                self.back_user_commands(w, cx);
            }
            Mode::List | Mode::Replace => {
                let Some(cmd) = self.places.automation.commands.get(d.index) else {
                    self.edit_user_command(true, w, cx);
                    return;
                };
                if d.mode == Mode::List && !self.shell_input.read(cx).text().is_empty() {
                    self.confirm_user_action(Mode::Replace, w, cx);
                    return;
                }
                let tab = self.panes[self.active].tab();
                let peer = self.panes[1 - self.active].tab();
                let result = if !ready(tab) {
                    Err(text::LOCAL_REQUIRED.get())
                } else {
                    template::expand(
                        &cmd.template,
                        &tab.path,
                        tab.current_entry().map(|e| e.path.as_path()),
                        &tab.selection,
                        ready(peer).then_some(peer.path.as_path()),
                    )
                };
                match result {
                    Ok(line) => {
                        self.automation.dialog = None;
                        self.shell_input
                            .update(cx, |input, cx| input.set_text(line, cx));
                        self.focus_shell(w, cx);
                        self.status = Some(text::REVIEW.get().into());
                    }
                    Err(message) => {
                        d.error = Some(message);
                        d.mode = Mode::List;
                        cx.notify();
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::entry;

    #[test]
    fn only_typed_panel_steps_round_trip_and_play() {
        use Step::*;
        let sequence = vec![
            First,
            Down,
            Toggle,
            ExtendDown,
            OtherPane,
            Sort(super::Sort::Size, true),
            SelectAll,
            OtherPane,
            Last,
        ];
        let saved = Book {
            steps: sequence.clone(),
            commands: vec![SavedCommand {
                name: "List".into(),
                template: "ls -l {selected}".into(),
            }],
        };
        let restored: Book = serde_json::from_slice(&serde_json::to_vec(&saved).unwrap()).unwrap();
        assert_eq!(saved, restored);
        let mut tabs = [Tab::new(1, "/test".into()), Tab::new(2, "/test".into())];
        for tab in &mut tabs {
            tab.replace_entries(vec![
                entry("a", false, 1),
                entry("b", false, 2),
                entry("c", false, 3),
            ]);
        }
        let mut active = 0;
        for step in restored.steps {
            if step.apply(&mut tabs[active], 25.) {
                active = 1 - active;
            }
        }
        assert_eq!(active, 0);
        assert_eq!(tabs[0].cursor, Some(2));
        assert_eq!(tabs[0].selection.len(), 3);
        assert_eq!(tabs[1].visible, [2, 1, 0]);
        assert_eq!(tabs[1].selection.len(), 3);
        Deselect.apply(&mut tabs[1], 25.);
        assert!(tabs[1].selection.is_empty());
    }
    #[test]
    fn invalid_or_oversized_macro_never_replays_even_a_prefix() {
        for value in ["trash", "open", "shell", "copy", "connect", "agents"] {
            let book: Book =
                serde_json::from_value(serde_json::json!({"steps":["down",value]})).unwrap();
            assert!(book.steps.is_empty());
        }
        let book: Book =
            serde_json::from_value(serde_json::json!({"steps":vec!["down";129]})).unwrap();
        assert!(book.steps.is_empty());
        assert_eq!(serde_json::from_str::<Book>("{}").unwrap(), Book::default());
    }
    #[test]
    fn saved_commands_validate_names_and_update_in_place() {
        let mut book = Book::default();
        let make = |name: &str| SavedCommand {
            name: name.to_string(),
            template: "ls {cwd}".into(),
        };
        assert!(book.save(None, make("")).is_err());
        assert_eq!(book.save(None, make("List")).unwrap(), 0);
        assert!(book.save(None, make("list")).is_err());
        assert_eq!(book.save(Some(0), make("First")).unwrap(), 0);
        assert_eq!(book.commands.len(), 1);
    }
}
