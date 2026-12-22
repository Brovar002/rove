//! Live batch rename preview. Every keystroke invalidates the previously
//! reviewed plan; only the explicit Apply action can touch the filesystem.
mod engine;

use crate::files::FileEntry;
use crate::input::{InputEvent, TextInput};
use crate::theme::rgb;
use engine::{Case, Preview, Settings};
use gpui::{prelude::*, *};
use std::ops::Range;
use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

const BASE: u32 = 0x101419;
const PANEL: u32 = 0x151b21;
const LINE: u32 = 0x303f4b;
const SOFT: u32 = 0x24313b;
const TEXT: u32 = 0xd6e0e8;
const MUTED: u32 = 0x8293a1;
const ACCENT: u32 = 0x62b5df;
const CURSOR: u32 = 0xc3dce8;
const DARK: u32 = 0x14212a;
const GOLD: u32 = 0xe1ce98;
const RED: u32 = 0xf09c93;
const ROW: f32 = 25.;
const DEFAULTS: [&str; 5] = ["{name}{ext}", "", "", "1", "3"];
fn labels() -> [&'static str; 5] {
    [
        crate::tr::bulk::PATTERN.get(),
        crate::tr::bulk::FIND.get(),
        crate::tr::bulk::REPLACE_WITH.get(),
        crate::tr::bulk::START_AT.get(),
        crate::tr::bulk::DIGITS.get(),
    ]
}

actions!(
    rove_bulk,
    [
        Close,
        Apply,
        Next,
        Previous,
        Down,
        Up,
        PageDown,
        PageUp,
        First,
        Last,
        CaseMode,
        Reset,
        FocusTemplate
    ]
);
pub fn init(cx: &mut App) {
    let context = Some("RoveBulk");
    let list = Some("RoveBulk && !RoveTextInput");
    cx.bind_keys([
        KeyBinding::new("escape", Close, context),
        KeyBinding::new("secondary-w", Close, context),
        KeyBinding::new("secondary-enter", Apply, context),
        KeyBinding::new("tab", Next, context),
        KeyBinding::new("shift-tab", Previous, context),
        KeyBinding::new("down", Down, context),
        KeyBinding::new("up", Up, context),
        KeyBinding::new("pageup", PageUp, context),
        KeyBinding::new("pagedown", PageDown, context),
        KeyBinding::new("home", First, list),
        KeyBinding::new("end", Last, list),
        KeyBinding::new("secondary-i", CaseMode, context),
        KeyBinding::new("secondary-r", Reset, context),
        KeyBinding::new("enter", FocusTemplate, list),
    ]);
}

#[derive(Clone, Debug)]
pub enum BulkEvent {
    Close,
    Applied(Vec<(PathBuf, PathBuf)>),
}

pub struct BulkRename {
    pub focus_handle: FocusHandle,
    entries: Arc<[FileEntry]>,
    fields: [Entity<TextInput>; 5],
    _subscriptions: Vec<Subscription>,
    case: Case,
    cursor: usize,
    scroll: UniformListScrollHandle,
    pending: Arc<AtomicBool>,
    calculating: bool,
    applying: bool,
    focus_list: bool,
    plan: Option<Arc<Preview>>,
    error: Option<String>,
}
impl EventEmitter<BulkEvent> for BulkRename {}
impl Focusable for BulkRename {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}
impl Drop for BulkRename {
    fn drop(&mut self) {
        self.pending.store(true, Ordering::Relaxed);
    }
}

impl BulkRename {
    pub fn new(entries: Vec<FileEntry>, cx: &mut Context<Self>) -> Self {
        let notes = [
            "{name}{ext}",
            crate::tr::bulk::PART_OF_NAME.get(),
            crate::tr::bulk::REMOVAL_HINT.get(),
            "1",
            "3",
        ];
        let fields = std::array::from_fn(|i| {
            cx.new(|cx| {
                let mut field = TextInput::new(notes[i], cx);
                field.set_text(DEFAULTS[i], cx);
                field.select_name(DEFAULTS[i].len(), cx);
                field
            })
        });
        let subscriptions = fields
            .iter()
            .map(|field| {
                cx.subscribe(field, |view: &mut Self, _, event, cx| {
                    if view.applying {
                        return;
                    }
                    match event {
                        InputEvent::Changed(_) => view.update_plan(cx),
                        InputEvent::Cancelled => cx.emit(BulkEvent::Close),
                        InputEvent::Submitted(_) => {
                            view.focus_list = true;
                            cx.notify();
                        }
                    }
                })
            })
            .collect();
        let mut view = Self {
            focus_handle: cx.focus_handle(),
            entries: entries.into(),
            fields,
            _subscriptions: subscriptions,
            case: Case::Original,
            cursor: 0,
            scroll: UniformListScrollHandle::new(),
            pending: Arc::new(AtomicBool::new(false)),
            calculating: false,
            applying: false,
            focus_list: false,
            plan: None,
            error: None,
        };
        view.update_plan(cx);
        view
    }
    pub fn focus_prompt(&self, window: &mut Window, cx: &App) {
        if self.applying {
            self.focus_handle.focus(window);
        } else {
            self.fields[0].read(cx).focus_handle.focus(window);
        }
    }
    pub fn is_applying(&self) -> bool {
        self.applying
    }
    fn close(&self, cx: &mut Context<Self>) {
        if !self.applying {
            cx.emit(BulkEvent::Close);
        }
    }
    fn update_plan(&mut self, cx: &mut Context<Self>) {
        if self.applying {
            return;
        }
        self.pending.store(true, Ordering::Relaxed);
        self.pending = Arc::new(AtomicBool::new(false));
        self.calculating = true;
        self.plan = None;
        self.error = None;
        let cancel = self.pending.clone();
        let entries = self.entries.clone();
        let [pattern, find, replacement, start, digits] =
            self.fields.each_ref().map(|field| field.read(cx).text());
        let settings = Settings {
            pattern,
            find,
            replacement,
            start,
            digits,
            case: self.case,
        };
        cx.spawn(async move |entity, cx| {
            Timer::after(Duration::from_millis(85)).await;
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let token = cancel.clone();
            let result = cx
                .background_executor()
                .spawn(async move { engine::preview(&entries, &settings, &token) })
                .await;
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let _ = entity.update(cx, |view, cx| {
                if !Arc::ptr_eq(&view.pending, &cancel) {
                    return;
                }
                view.calculating = false;
                match result {
                    Ok(plan) => view.plan = Some(Arc::new(plan)),
                    Err(error) => view.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
    fn can_apply(&self) -> bool {
        !self.applying
            && !self.calculating
            && self.error.is_none()
            && self
                .plan
                .as_ref()
                .is_some_and(|p| p.conflicts == 0 && p.changes > 0)
    }
    fn apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_apply() {
            if self.error.is_some() && self.plan.is_some() {
                self.update_plan(cx);
            } else if let Some(index) = self
                .plan
                .as_ref()
                .and_then(|plan| plan.rows.iter().position(|row| row.problem.is_some()))
            {
                self.cursor = index;
                self.reveal(window, cx);
            }
            return;
        }
        let Some(plan) = self.plan.clone() else {
            return;
        };
        self.applying = true;
        self.focus_handle.focus(window);
        let job = cx
            .background_executor()
            .spawn(async move { engine::apply(&plan) });
        cx.spawn(async move |entity, cx| {
            let result = job.await;
            let _ = entity.update(cx, |view, cx| {
                view.applying = false;
                match result {
                    Ok(paths) => cx.emit(BulkEvent::Applied(paths)),
                    Err(error) => view.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
    fn cycle(&self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        if self.applying {
            return;
        }
        let current = self
            .fields
            .iter()
            .position(|field| field.read(cx).focus_handle.is_focused(window))
            .unwrap_or(self.fields.len());
        let next = (current as isize + delta).rem_euclid(self.fields.len() as isize + 1) as usize;
        if let Some(field) = self.fields.get(next) {
            field.read(cx).focus_handle.focus(window);
        } else {
            self.focus_handle.focus(window);
        }
        cx.notify();
    }
    fn reveal(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_handle.focus(window);
        self.scroll
            .scroll_to_item(self.cursor, ScrollStrategy::Center);
        cx.notify();
    }
    fn step(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        if self.entries.is_empty() || self.applying {
            return;
        }
        self.cursor = self
            .cursor
            .saturating_add_signed(delta)
            .min(self.entries.len() - 1);
        self.reveal(window, cx);
    }
    fn cycle_case(&mut self, cx: &mut Context<Self>) {
        if self.applying {
            return;
        }
        self.case = match self.case {
            Case::Original => Case::Lower,
            Case::Lower => Case::Upper,
            Case::Upper => Case::Original,
        };
        self.update_plan(cx);
    }
    fn preset(&mut self, pattern: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        if self.applying {
            return;
        }
        self.fields[0].update(cx, |field, cx| {
            field.set_text(pattern, cx);
            field.select_name(pattern.len(), cx);
        });
        self.focus_prompt(window, cx);
        self.update_plan(cx);
    }
    fn reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.applying {
            return;
        }
        self.case = Case::Original;
        for (i, field) in self.fields.iter().enumerate() {
            field.update(cx, |input, cx| {
                input.set_text(DEFAULTS[i], cx);
                input.select_name(DEFAULTS[i].len(), cx);
            });
        }
        self.focus_prompt(window, cx);
        self.update_plan(cx);
    }
    fn field(&self, index: usize, window: &Window, cx: &App) -> Div {
        let field = &self.fields[index];
        let focus = field.read(cx).focus_handle.is_focused(window);
        div()
            .min_w_0()
            .h(px(30.))
            .flex()
            .items_center()
            .border_1()
            .border_color(rgb(if focus { ACCENT } else { LINE }))
            .child(
                div()
                    .pl_2()
                    .flex_none()
                    .text_size(px(11.))
                    .text_color(rgb(if focus { ACCENT } else { MUTED }))
                    .child(labels()[index]),
            )
            .child(div().flex_1().min_w_0().child(field.clone()))
    }
    fn header(&self, cx: &Context<Self>) -> Div {
        let parent = self
            .entries
            .first()
            .and_then(|entry| entry.path.parent())
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        div()
            .h(px(52.))
            .flex_none()
            .pl(px(crate::platform::TITLEBAR_INSET))
            .pr_3()
            .pb_2()
            .flex()
            .gap_3()
            .items_end()
            .child(
                div()
                    .text_size(px(14.))
                    .font_weight(FontWeight::MEDIUM)
                    .child(crate::tr::common::BATCH_RENAME.get()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .window_control_area(WindowControlArea::Drag)
                    .truncate()
                    .text_color(rgb(MUTED))
                    .child(parent),
            )
            .child(
                control("bulk-close", crate::tr::common::CLOSE_HINT.get(), false)
                    .when(self.applying, |b| b.opacity(0.35))
                    .on_click(cx.listener(|view, _, _, cx| view.close(cx))),
            )
    }
    fn tools(&self, window: &Window, cx: &Context<Self>) -> Div {
        let case = match self.case {
            Case::Original => crate::tr::bulk::PRESERVE_CASE.get(),
            Case::Lower => crate::tr::bulk::LOWERCASE.get(),
            Case::Upper => crate::tr::bulk::UPPERCASE.get(),
        };
        div()
            .flex_none()
            .flex()
            .flex_col()
            .gap_2()
            .px_3()
            .py_2()
            .border_y_1()
            .border_color(rgb(LINE))
            .bg(rgb(PANEL))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .child(self.field(0, window, cx).flex_1())
                    .child(self.field(3, window, cx).w(px(144.)).flex_none())
                    .child(self.field(4, window, cx).w(px(99.)).flex_none())
                    .child(
                        control(
                            "bulk-number-before",
                            crate::tr::bulk::PREFIX_PRESET.get(),
                            false,
                        )
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.preset("{n} — {name}{ext}", window, cx)
                        })),
                    )
                    .child(
                        control(
                            "bulk-number-after",
                            crate::tr::bulk::SUFFIX_PRESET.get(),
                            false,
                        )
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.preset("{name}_{n}{ext}", window, cx)
                        })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .child(self.field(1, window, cx).flex_1())
                    .child(self.field(2, window, cx).flex_1())
                    .child(
                        control("bulk-case", case, self.case != Case::Original)
                            .w(px(140.))
                            .justify_center()
                            .on_click(cx.listener(|view, _, _, cx| view.cycle_case(cx))),
                    )
                    .child(
                        control("bulk-reset", crate::tr::bulk::RESET_HINT.get(), false)
                            .on_click(cx.listener(|view, _, window, cx| view.reset(window, cx))),
                    ),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .text_color(rgb(MUTED))
                    .text_size(px(11.))
                    .line_height(px(17.))
                    .child(token("{name}"))
                    .child(crate::tr::bulk::NAME_FIELD_HINT.get())
                    .child(token("{ext}"))
                    .child(crate::tr::bulk::EXTENSION_FIELD_HINT.get())
                    .child(token("{n}"))
                    .child(crate::tr::bulk::NUMBER_FIELD_HINT.get()),
            )
    }
    fn row(&self, i: usize, cx: &Context<Self>) -> impl IntoElement + use<> {
        let entry = &self.entries[i];
        let row = self.plan.as_ref().and_then(|plan| plan.rows.get(i));
        let active = i == self.cursor;
        let conflict = row.and_then(|r| r.problem);
        let changed = row.is_some_and(|r| r.changed());
        let regular = if active { DARK } else { TEXT };
        let secondary = if active { 0x355365 } else { MUTED };
        let issues = if active { 0x862b27 } else { RED };
        let old = entry.name.replace(['\r', '\n', '\t'], " ");
        let new = row.map(|row| row.new.clone()).unwrap_or_default();
        let label = conflict.unwrap_or(if self.calculating {
            "…"
        } else if changed {
            crate::tr::common::DONE.get()
        } else if row.is_some() {
            crate::tr::bulk::UNCHANGED.get()
        } else {
            ""
        });
        div()
            .id(("bulk-row", i))
            .w_full()
            .h(px(ROW))
            .flex()
            .items_center()
            .cursor_pointer()
            .bg(rgb(if active {
                CURSOR
            } else if conflict.is_some() {
                0x281e21
            } else {
                PANEL
            }))
            .when(!active, |row| row.hover(|s| s.bg(rgb(0x21323e))))
            .child(
                div()
                    .w(px(58.))
                    .pr_3()
                    .flex_none()
                    .text_right()
                    .text_color(rgb(secondary))
                    .child((i + 1).to_string()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .px_2()
                    .truncate()
                    .text_color(rgb(if !active && entry.is_dir {
                        0x9db7c7
                    } else {
                        regular
                    }))
                    .child(old.clone()),
            )
            .child(
                div()
                    .w(px(34.))
                    .text_center()
                    .text_color(rgb(if active {
                        DARK
                    } else if changed {
                        ACCENT
                    } else {
                        MUTED
                    }))
                    .child(if changed {
                        "→"
                    } else if conflict.is_some() {
                        "!"
                    } else {
                        "·"
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .px_2()
                    .truncate()
                    .text_color(rgb(if conflict.is_some() {
                        issues
                    } else if changed {
                        regular
                    } else {
                        secondary
                    }))
                    .child(highlighted(&old, new, active, changed)),
            )
            .child(
                div()
                    .w(px(194.))
                    .px_3()
                    .truncate()
                    .flex_none()
                    .text_size(px(11.))
                    .text_color(rgb(if conflict.is_some() {
                        issues
                    } else if active {
                        secondary
                    } else if changed {
                        ACCENT
                    } else {
                        MUTED
                    }))
                    .child(label),
            )
            .on_click(cx.listener(move |view, _, window, cx| {
                view.cursor = i;
                view.focus_handle.focus(window);
                cx.notify();
            }))
    }
    fn footer(&self, cx: &Context<Self>) -> Div {
        let ready = self.can_apply();
        let (changes, conflicts) = self
            .plan
            .as_ref()
            .map_or((0, 0), |p| (p.changes, p.conflicts));
        let status = if self.applying {
            crate::tr::bulk::RENAMING.get().into()
        } else if self.calculating {
            crate::tr::bulk::CHECKING_NAMES.get().into()
        } else {
            crate::tr::bulk::RenameSummary {
                changes: &changes,
                conflicts: &conflicts,
                count: &self.entries.len(),
            }
            .render()
        };
        let retry = self.error.is_some() && self.plan.is_some();
        let current = self.plan.as_ref().and_then(|p| p.rows.get(self.cursor));
        div()
            .flex_none()
            .flex()
            .flex_col()
            .border_t_1()
            .border_color(rgb(LINE))
            .when_some(self.error.clone(), |footer, error| {
                footer.child(
                    div()
                        .px_3()
                        .py_1()
                        .text_color(rgb(RED))
                        .bg(rgb(0x302021))
                        .child(error),
                )
            })
            .when_some(current, |footer, row| {
                footer.child(
                    div()
                        .px_3()
                        .py_1()
                        .text_size(px(11.))
                        .text_color(rgb(MUTED))
                        .child(format!(
                            "{}  →  {}",
                            row.old.replace(['\n', '\r', '\t'], " "),
                            row.new
                        )),
                )
            })
            .child(
                div()
                    .h(px(41.))
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_3()
                    .bg(rgb(PANEL))
                    .border_t_1()
                    .border_color(rgb(SOFT))
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(rgb(if conflicts > 0 { RED } else { ACCENT }))
                            .child(status),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(rgb(MUTED))
                            .child(crate::tr::bulk::NAVIGATION_KEYS.get()),
                    )
                    .child(
                        control(
                            "bulk-apply",
                            if retry {
                                crate::tr::bulk::RECHECK.get()
                            } else {
                                crate::tr::bulk::RENAME.get()
                            },
                            ready,
                        )
                        .when(ready, |b| b.bg(rgb(0x1c3746)))
                        .when(!ready && !retry, |b| b.opacity(0.4))
                        .on_click(cx.listener(|view, _, window, cx| view.apply(window, cx))),
                    ),
            )
    }
}
impl Render for BulkRename {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.focus_list {
            self.focus_list = false;
            self.focus_handle.focus(window);
        }
        let page = ((f32::from(window.viewport_size().height) - 255.) / ROW).max(1.) as isize;
        div()
            .id("rove-bulk")
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(rgb(BASE))
            .font_family(crate::platform::MONO_FONT)
            .text_size(px(12.))
            .line_height(px(ROW))
            .text_color(rgb(TEXT))
            .key_context("RoveBulk")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|view, _: &Close, _, cx| view.close(cx)))
            .on_action(cx.listener(|view, _: &Apply, window, cx| view.apply(window, cx)))
            .on_action(cx.listener(|view, _: &Reset, window, cx| view.reset(window, cx)))
            .on_action(
                cx.listener(|view, _: &crate::app::Refresh, window, cx| view.reset(window, cx)),
            )
            .on_action(cx.listener(|view, _: &CaseMode, _, cx| view.cycle_case(cx)))
            .on_action(
                cx.listener(|view, _: &FocusTemplate, window, cx| view.focus_prompt(window, cx)),
            )
            .on_action(cx.listener(|view, _: &Next, window, cx| view.cycle(1, window, cx)))
            .on_action(cx.listener(|view, _: &Previous, window, cx| view.cycle(-1, window, cx)))
            .on_action(cx.listener(|view, _: &Up, window, cx| view.step(-1, window, cx)))
            .on_action(cx.listener(|view, _: &Down, window, cx| view.step(1, window, cx)))
            .on_action(
                cx.listener(move |view, _: &PageUp, window, cx| view.step(-page, window, cx)),
            )
            .on_action(
                cx.listener(move |view, _: &PageDown, window, cx| view.step(page, window, cx)),
            )
            .on_action(cx.listener(|view, _: &First, window, cx| view.step(isize::MIN, window, cx)))
            .on_action(cx.listener(|view, _: &Last, window, cx| view.step(isize::MAX, window, cx)))
            .child(self.header(cx))
            .child(self.tools(window, cx))
            .child(
                div()
                    .h(px(28.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .text_size(px(11.))
                    .text_color(rgb(MUTED))
                    .child(div().w(px(58.)).text_right().pr_3().child("№"))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .px_2()
                            .child(crate::tr::bulk::CURRENT.get()),
                    )
                    .child(div().w(px(34.)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .px_2()
                            .child(crate::tr::common::NEW_NAME.get()),
                    )
                    .child(div().w(px(194.)).px_3().child(crate::tr::bulk::CHECK.get())),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .bg(rgb(PANEL))
                    .overflow_hidden()
                    .child(
                        uniform_list(
                            "bulk-table",
                            self.entries.len(),
                            cx.processor(|view, range: Range<usize>, _, cx| {
                                range.map(|index| view.row(index, cx)).collect::<Vec<_>>()
                            }),
                        )
                        .size_full()
                        .track_scroll(self.scroll.clone()),
                    ),
            )
            .child(self.footer(cx))
            .when(self.applying, |view| {
                view.child(div().absolute().inset_0().occlude().bg(rgba(0x10141933)))
            })
    }
}
fn token(label: &'static str) -> Div {
    div().text_color(rgb(ACCENT)).child(label)
}
fn control(id: &'static str, label: &'static str, active: bool) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(28.))
        .flex_none()
        .flex()
        .items_center()
        .px_2()
        .text_size(px(11.))
        .cursor_pointer()
        .text_color(rgb(if active { ACCENT } else { TEXT }))
        .border_1()
        .border_color(rgb(if active { ACCENT } else { LINE }))
        .hover(|style| style.bg(rgb(0x253441)))
        .child(label)
}
fn highlighted(old: &str, new: String, active: bool, changed: bool) -> StyledText {
    if !changed {
        return StyledText::new(new);
    }
    let prefix = old
        .chars()
        .zip(new.chars())
        .take_while(|(a, b)| a == b)
        .map(|(ch, _)| ch.len_utf8())
        .sum::<usize>();
    let suffix = old[prefix..]
        .chars()
        .rev()
        .zip(new[prefix..].chars().rev())
        .take_while(|(a, b)| a == b)
        .map(|(ch, _)| ch.len_utf8())
        .sum::<usize>();
    let end = new.len() - suffix;
    let style = HighlightStyle {
        color: Some(rgb(if active { 0x713b09 } else { GOLD }).into()),
        font_weight: Some(FontWeight::MEDIUM),
        ..Default::default()
    };
    StyledText::new(new).with_highlights((prefix < end).then_some((prefix..end, style)))
}
