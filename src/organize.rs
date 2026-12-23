//! Keyboard-first organization for the marked files of one local pane.
mod engine;
mod rules;
#[cfg(test)]
mod tests;
mod view;

use crate::{
    files::FileEntry,
    input::{InputEvent, TextInput},
    tr::organize as tr,
};
pub(crate) use engine::Undo;
use gpui::{prelude::*, *};
use rules::{Layout, Rule};
use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

pub(crate) const MAX_PRESETS: usize = 32;

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Preset {
    pub name: String,
    pub pattern: String,
    pub mask: String,
}

impl Preset {
    pub fn valid(&self) -> bool {
        !self.name.trim().is_empty()
            && self.name.chars().count() <= 60
            && !self.name.chars().any(char::is_control)
            && !self.mask.chars().any(char::is_control)
            && Rule::parse(&self.pattern, &self.mask).is_ok()
    }
}

pub(crate) enum OrganizeEvent {
    Close,
    Presets(Vec<Preset>),
    Applied(Vec<(PathBuf, PathBuf)>, RefCell<Option<Undo>>),
}

#[derive(Clone, Copy, PartialEq)]
enum Intent {
    Close,
    Review,
    Enter,
    Next(i8),
    Step(isize),
    Page(isize),
    Choose(Layout),
    Toggle,
    ToggleAll,
    Save,
    Rules,
    Remove,
    Refresh,
}
#[derive(Clone, PartialEq, gpui::Action)]
#[action(namespace=rove_organize,no_json)]
struct OrganizeKey(Intent);

pub(crate) fn init(cx: &mut App) {
    use Intent::*;
    for (key, action) in [
        ("escape", Close),
        ("secondary-w", Close),
        ("secondary-enter", Review),
        ("enter", Enter),
        ("tab", Next(1)),
        ("shift-tab", Next(-1)),
        ("up", Step(-1)),
        ("down", Step(1)),
        ("pageup", Page(-1)),
        ("pagedown", Page(1)),
        ("home", Step(isize::MIN)),
        ("end", Step(isize::MAX)),
        ("alt-1", Choose(Layout::Downloads)),
        ("alt-2", Choose(Layout::Photos)),
        ("alt-3", Choose(Layout::Documents)),
        ("alt-4", Choose(Layout::Music)),
        ("space", Toggle),
        ("secondary-a", ToggleAll),
        ("secondary-s", Save),
        ("secondary-p", Rules),
        ("secondary-r", Refresh),
        ("backspace", Remove),
        ("delete", Remove),
    ] {
        let context = match key {
            "space" | "secondary-a" | "home" | "end" | "backspace" | "delete" | "enter"
            | "escape" => "RoveOrganize && !RoveTextInput",
            _ => "RoveOrganize",
        };
        cx.bind_keys([KeyBinding::new(key, OrganizeKey(action), Some(context))]);
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Popup {
    None,
    Confirm,
    Save,
    List,
    Remove,
}

#[derive(Clone, Copy)]
enum Line {
    Folder(usize, usize),
    File(usize),
}

pub(crate) struct Organizer {
    pub focus_handle: FocusHandle,
    entries: Arc<[FileEntry]>,
    root: PathBuf,
    presets: Vec<Preset>,
    fields: [Entity<TextInput>; 3],
    _subscriptions: Vec<Subscription>,
    layout: Option<Layout>,
    error: Option<String>,
    plan: Option<Arc<engine::Plan>>,
    marks: Vec<bool>,
    // Sort order and filters can change between edits. Preserve explicit
    // exclusions by path, never by a display name or previous row number.
    excluded: std::collections::HashSet<PathBuf>,
    marked: usize,
    fallback: usize,
    lines: Vec<Line>,
    positions: Vec<usize>,
    scroll: UniformListScrollHandle,
    cursor: usize,
    popup: Popup,
    rule_cursor: usize,
    rule_scroll: UniformListScrollHandle,
    save_error: bool,
    pending: Arc<AtomicBool>,
    applying: bool,
    focus_list: bool,
}

impl EventEmitter<OrganizeEvent> for Organizer {}
impl Focusable for Organizer {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}
impl Drop for Organizer {
    fn drop(&mut self) {
        self.cancel();
    }
}

impl Organizer {
    pub fn new(
        entries: Vec<FileEntry>,
        destination: PathBuf,
        presets: Vec<Preset>,
        cx: &mut Context<Self>,
    ) -> Self {
        let initial = Layout::Downloads;
        let [pattern, mask] = initial.values();
        let fields = [
            (tr::RULE.get(), pattern),
            (tr::ALL.get(), mask),
            (tr::RULE_NAME.get(), String::new()),
        ]
        .map(|(hint, value)| {
            cx.new(|cx| {
                let mut field = TextInput::new(hint, cx);
                field.set_text(value, cx);
                field
            })
        });
        let subscriptions = fields
            .iter()
            .enumerate()
            .map(|(i, field)| {
                cx.subscribe(field, move |view: &mut Self, _, event, cx| {
                    if view.applying {
                        return;
                    }
                    match event {
                        InputEvent::Changed(_) if i < 2 => {
                            view.layout = None;
                            view.refresh(false, cx);
                        }
                        InputEvent::Changed(_) => {
                            view.save_error = false;
                            cx.notify();
                        }
                        InputEvent::Submitted(_) if i == 2 => view.save(cx),
                        InputEvent::Cancelled if i < 2 => cx.emit(OrganizeEvent::Close),
                        InputEvent::Submitted(_) | InputEvent::Cancelled => {
                            view.popup = Popup::None;
                            view.focus_list = true;
                            cx.notify();
                        }
                    }
                })
            })
            .collect();
        let mut view = Self {
            root: destination,
            entries: entries.into(),
            presets,
            fields,
            _subscriptions: subscriptions,
            layout: Some(initial),
            focus_handle: cx.focus_handle(),
            error: None,
            plan: None,
            marks: vec![],
            excluded: Default::default(),
            marked: 0,
            fallback: 0,
            lines: vec![],
            positions: vec![],
            scroll: UniformListScrollHandle::new(),
            cursor: 0,
            popup: Popup::None,
            rule_cursor: 0,
            rule_scroll: UniformListScrollHandle::new(),
            save_error: false,
            pending: Arc::new(AtomicBool::new(false)),
            applying: false,
            focus_list: false,
        };
        view.refresh(false, cx);
        view
    }

    pub fn focus_prompt(&self, window: &mut Window, cx: &App) {
        if self.popup == Popup::Save {
            self.fields[2].read(cx).focus_handle.focus(window);
        } else {
            self.focus_handle.focus(window);
        }
    }
    pub fn cancel(&self) {
        self.pending.store(true, Ordering::Release);
    }
    pub fn is_applying(&self) -> bool {
        self.applying
    }

    fn refresh(&mut self, reload: bool, cx: &mut Context<Self>) {
        self.cancel();
        let token = Arc::new(AtomicBool::new(false));
        self.pending = token.clone();
        let root = self.root.clone();
        let entries = self.entries.clone();
        let pattern = self.fields[0].read(cx).text();
        let mask = self.fields[1].read(cx).text();
        self.popup = Popup::None;
        self.plan = None;
        self.error = None;
        self.marks.clear();
        self.lines.clear();
        self.positions.clear();
        self.cursor = 0;
        self.marked = 0;
        self.fallback = 0;
        cx.spawn(async move |entity, cx| {
            Timer::after(Duration::from_millis(100)).await;
            if token.load(Ordering::Acquire) {
                return;
            }
            let cancel = token.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    let entries: Arc<[FileEntry]> = if reload {
                        engine::refresh_selected(&entries, &root)?.into()
                    } else {
                        entries
                    };
                    let plan = engine::preview(&entries, &root, &pattern, &mask, &cancel)?;
                    Ok::<_, String>((entries, plan))
                })
                .await;
            let _ = entity.update(cx, |view, cx| {
                if !Arc::ptr_eq(&view.pending, &token) || token.load(Ordering::Acquire) {
                    return;
                }
                match result {
                    Ok((entries, plan)) => {
                        view.entries = entries;
                        view.replace(plan);
                    }
                    Err(message) => view.error = Some(message),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn replace(&mut self, plan: engine::Plan) {
        let mut first = 0;
        while first < plan.rows.len() {
            let folder = plan.rows[first].target.parent();
            let mut end = first + 1;
            while end < plan.rows.len() && plan.rows[end].target.parent() == folder {
                end += 1;
            }
            self.lines.push(Line::Folder(first, end));
            for (offset, row) in plan.rows[first..end].iter().enumerate() {
                self.positions.push(self.lines.len());
                self.lines.push(Line::File(first + offset));
                self.marks
                    .push(row.problem.is_none() && !self.excluded.contains(&row.path));
            }
            first = end;
        }
        self.plan = Some(Arc::new(plan));
        self.recount();
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
    }

    fn recount(&mut self) {
        self.marked = self.marks.iter().filter(|&&m| m).count();
        self.fallback = self.plan.as_ref().map_or(0, |p| {
            p.rows
                .iter()
                .zip(&self.marks)
                .filter(|(r, m)| r.fallback && **m)
                .count()
        });
    }

    fn toggle(&mut self, start: usize, end: usize, cx: &mut Context<Self>) {
        let Some(plan) = &self.plan else {
            return;
        };
        if self.applying || self.popup != Popup::None || end > plan.rows.len() || start >= end {
            return;
        }
        let mark = (start..end).any(|i| plan.rows[i].problem.is_none() && !self.marks[i]);
        for (row, selected) in plan.rows[start..end]
            .iter()
            .zip(&mut self.marks[start..end])
        {
            if row.problem.is_some() || *selected == mark {
                continue;
            }
            if mark {
                self.excluded.remove(&row.path);
                self.marked += 1;
                self.fallback += usize::from(row.fallback);
            } else {
                self.excluded.insert(row.path.clone());
                self.marked -= 1;
                self.fallback -= usize::from(row.fallback);
            }
            *selected = mark;
        }
        cx.notify();
    }

    fn apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(plan) = self.plan.clone() else {
            return;
        };
        if self.applying || self.marked == 0 || self.error.is_some() || self.popup != Popup::Confirm
        {
            return;
        }
        let marks = self.marks.clone();
        let token = self.pending.clone();
        self.applying = true;
        self.popup = Popup::None;
        self.focus_handle.focus(window);
        let work = cx
            .background_executor()
            .spawn(async move { engine::apply(&plan, &marks, &token) });
        cx.spawn(async move |entity, cx| {
            let result = work.await;
            let _ = entity.update(cx, |view, cx| {
                view.applying = false;
                match result {
                    Ok((paths, undo)) => {
                        cx.emit(OrganizeEvent::Applied(paths, RefCell::new(Some(undo))))
                    }
                    Err(error) => view.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn set_fields(&mut self, values: [String; 2], window: &mut Window, cx: &mut Context<Self>) {
        for (field, value) in self.fields.iter().zip(values) {
            field.update(cx, |v, cx| v.set_text(value, cx));
        }
        self.focus_handle.focus(window);
        self.popup = Popup::None;
        self.refresh(false, cx);
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        if self.popup != Popup::Save {
            return;
        }
        let preset = Preset {
            name: self.fields[2].read(cx).text().trim().into(),
            pattern: self.fields[0].read(cx).text(),
            mask: self.fields[1].read(cx).text(),
        };
        self.save_error = self.presets.len() >= MAX_PRESETS
            || !preset.valid()
            || self
                .presets
                .iter()
                .any(|p| p.name.to_lowercase() == preset.name.to_lowercase());
        if !self.save_error {
            self.presets.push(preset);
            self.rule_cursor = self.presets.len() - 1;
            self.popup = Popup::None;
            self.focus_list = true;
            cx.emit(OrganizeEvent::Presets(self.presets.clone()));
        }
        cx.notify();
    }

    fn handle(&mut self, action: Intent, window: &mut Window, cx: &mut Context<Self>) {
        use Intent::*;
        if self.applying {
            if action == Close {
                self.cancel();
            }
            return;
        }
        if action == Close {
            if self.popup == Popup::None {
                cx.emit(OrganizeEvent::Close);
            } else {
                self.popup = if self.popup == Popup::Remove {
                    Popup::List
                } else {
                    Popup::None
                };
                self.focus_handle.focus(window);
                cx.notify();
            }
            return;
        }
        match self.popup {
            Popup::Confirm => {
                if action == Enter {
                    self.apply(window, cx);
                }
                return;
            }
            Popup::Save => {
                if matches!(action, Save | Review | Enter) {
                    self.save(cx);
                }
                return;
            }
            Popup::Remove => {
                if action == Enter && self.rule_cursor < self.presets.len() {
                    self.presets.remove(self.rule_cursor);
                    self.rule_cursor = self.rule_cursor.min(self.presets.len().saturating_sub(1));
                    self.popup = Popup::List;
                    cx.emit(OrganizeEvent::Presets(self.presets.clone()));
                    cx.notify();
                }
                return;
            }
            Popup::List => {
                match action {
                    Step(delta) | Page(delta) if !self.presets.is_empty() => {
                        self.rule_cursor = self
                            .rule_cursor
                            .saturating_add_signed(delta)
                            .min(self.presets.len() - 1);
                        self.rule_scroll
                            .scroll_to_item(self.rule_cursor, ScrollStrategy::Center);
                    }
                    Enter | Review if !self.presets.is_empty() => {
                        let p = self.presets[self.rule_cursor].clone();
                        self.layout = None;
                        self.set_fields([p.pattern, p.mask], window, cx);
                    }
                    Remove if !self.presets.is_empty() => self.popup = Popup::Remove,
                    _ => (),
                }
                cx.notify();
                return;
            }
            Popup::None => (),
        }
        match action {
            Close | Remove => return,
            Refresh => self.refresh(true, cx),
            Choose(layout) => {
                self.layout = Some(layout);
                self.set_fields(layout.values(), window, cx);
            }
            Next(delta) => {
                let current = self.fields[..2]
                    .iter()
                    .position(|f| f.read(cx).focus_handle.is_focused(window))
                    .unwrap_or(2);
                let next = (current as i8 + delta).rem_euclid(3) as usize;
                if next == 2 {
                    self.focus_handle.focus(window);
                } else {
                    self.fields[next].read(cx).focus_handle.focus(window);
                }
            }
            Step(delta) | Page(delta) => {
                if self.marks.is_empty() {
                    return;
                }
                let jump = if matches!(action, Page(_)) {
                    delta
                        * ((f32::from(window.viewport_size().height) - 250.) / 26.).max(1.) as isize
                } else {
                    delta
                };
                self.cursor = self
                    .cursor
                    .saturating_add_signed(jump)
                    .min(self.marks.len() - 1);
                self.focus_handle.focus(window);
                self.scroll
                    .scroll_to_item(self.positions[self.cursor], ScrollStrategy::Center);
            }
            Toggle => {
                self.toggle(self.cursor, self.cursor + 1, cx);
                self.handle(Step(1), window, cx);
            }
            ToggleAll => self.toggle(0, self.marks.len(), cx),
            Save if self.plan.is_some() => {
                self.fields[2].update(cx, |f, cx| f.set_text("", cx));
                self.popup = Popup::Save;
                self.save_error = false;
                self.focus_prompt(window, cx);
            }
            Save => (),
            Rules => {
                self.popup = Popup::List;
                self.focus_handle.focus(window);
                self.rule_scroll
                    .scroll_to_item(self.rule_cursor, ScrollStrategy::Center);
            }
            Enter => self.fields[0].read(cx).focus_handle.focus(window),
            Review if self.error.is_some() => self.refresh(true, cx),
            Review if self.marked > 0 => {
                self.popup = Popup::Confirm;
                self.focus_handle.focus(window);
            }
            _ => (),
        }
        cx.notify();
    }
}
