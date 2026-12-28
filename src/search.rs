//! Alt+F7. Search stays alive underneath F3/F4 so a result can be checked in place.
mod engine;
mod panel;
pub(crate) use engine::{Query, Stats};
pub(crate) use panel::{PanelResults, rerun};

use crate::input::{InputEvent, TextInput};
use crate::theme::rgb;
use engine::{Batch, Hit};
use gpui::{prelude::*, *};
use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

const BASE: u32 = 0x101419;
const PANEL: u32 = 0x151b21;
const LINE: u32 = 0x303f4b;
const SOFT: u32 = 0x24313b;
const TEXT: u32 = 0xd6e0e8;
const MUTED: u32 = 0x8293a1;
const ACCENT: u32 = 0x62b5df;
const CURSOR: u32 = 0xc3dce8;
const DARK: u32 = 0x14212a;
const MATCH: u32 = 0xe1ce98;
const ROW: f32 = 25.;

actions!(
    rove_search,
    [
        CloseSearch,
        FindCopies,
        NextField,
        PreviousField,
        StartSearch,
        ToggleCase,
        ToggleHidden,
        FocusSearch,
        RevealResult,
        SendToPanel,
        PreviewResult,
        EditResult,
        Up,
        Down,
        First,
        Last,
        PageUp,
        PageDown
    ]
);

pub fn init(cx: &mut App) {
    let search = Some("RoveSearch");
    let results = Some("RoveSearch && !RoveTextInput");
    cx.bind_keys([
        KeyBinding::new("escape", CloseSearch, search),
        KeyBinding::new("alt-d", FindCopies, search),
        KeyBinding::new("secondary-w", CloseSearch, search),
        KeyBinding::new("tab", NextField, search),
        KeyBinding::new("shift-tab", PreviousField, search),
        KeyBinding::new("secondary-enter", StartSearch, search),
        KeyBinding::new("secondary-i", ToggleCase, search),
        KeyBinding::new("alt-h", ToggleHidden, search),
        KeyBinding::new("secondary-f", FocusSearch, search),
        KeyBinding::new("enter", RevealResult, results),
        KeyBinding::new("alt-p", SendToPanel, search),
        KeyBinding::new("f3", PreviewResult, search),
        KeyBinding::new("f4", EditResult, search),
        KeyBinding::new("up", Up, search),
        KeyBinding::new("down", Down, search),
        KeyBinding::new("home", First, results),
        KeyBinding::new("end", Last, results),
        KeyBinding::new("pageup", PageUp, search),
        KeyBinding::new("pagedown", PageDown, search),
    ]);
}

#[derive(Debug)]
pub(crate) enum SearchEvent {
    Panel(RefCell<Option<PanelResults>>, Option<PathBuf>),
    Close,
    Duplicates(bool),
    Reveal(PathBuf),
    Preview(PathBuf, Option<Range<u64>>),
    Edit(PathBuf, u64),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Idle,
    Running,
    Finished,
    Stopped,
}

pub struct FileSearch {
    pub focus_handle: FocusHandle,
    root: PathBuf,
    fields: [Entity<TextInput>; 2],
    _subscriptions: Vec<Subscription>,
    case_sensitive: bool,
    hidden: bool,
    phase: Phase,
    results: Vec<Hit>,
    cursor: usize,
    scroll: UniformListScrollHandle,
    error: Option<String>,
    stats: Stats,
    cancellation: Arc<AtomicBool>,
    focus_pending: bool,
    editing: HashMap<PathBuf, Arc<()>>,
    panel_pending: bool,
}

impl EventEmitter<SearchEvent> for FileSearch {}
impl Focusable for FileSearch {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}
impl Drop for FileSearch {
    fn drop(&mut self) {
        self.cancellation.store(true, Ordering::Relaxed);
    }
}

impl FileSearch {
    pub fn new(root: PathBuf, show_hidden: bool, cx: &mut Context<Self>) -> Self {
        let fields = [
            cx.new(|cx| TextInput::new(crate::tr::search::NAME_PLACEHOLDER.get(), cx)),
            cx.new(|cx| TextInput::new(crate::tr::search::CONTENT_PLACEHOLDER.get(), cx)),
        ];
        let subscriptions = fields
            .iter()
            .map(|field| {
                cx.subscribe(field, |view: &mut Self, _, event, cx| match event {
                    InputEvent::Changed(_) => view.reset(cx),
                    InputEvent::Submitted(_) => view.start(cx),
                    InputEvent::Cancelled => view.escape(cx),
                })
            })
            .collect();
        Self {
            focus_handle: cx.focus_handle(),
            root,
            fields,
            _subscriptions: subscriptions,
            hidden: show_hidden,
            case_sensitive: false,
            phase: Phase::Idle,
            results: Vec::new(),
            cursor: 0,
            scroll: UniformListScrollHandle::new(),
            error: None,
            stats: Stats::default(),
            cancellation: Arc::new(AtomicBool::new(false)),
            focus_pending: false,
            editing: HashMap::new(),
            panel_pending: false,
        }
    }

    pub(crate) fn for_query(root: PathBuf, query: Query, cx: &mut Context<Self>) -> Self {
        let mut view = Self::new(root, query.hidden, cx);
        view.case_sensitive = query.case_sensitive;
        for (field, text) in view.fields.iter().zip([query.name, query.text]) {
            field.update(cx, |input, cx| {
                input.set_text(text, cx);
                input.select_contents(cx);
            });
        }
        view
    }

    pub fn focus_prompt(&self, window: &mut Window, cx: &App) {
        let field = usize::from(
            self.fields[0].read(cx).text().is_empty() && !self.fields[1].read(cx).text().is_empty(),
        );
        self.fields[field].read(cx).focus_handle.focus(window);
    }

    fn query(&self, cx: &App) -> Query {
        Query {
            name: self.fields[0].read(cx).text(),
            text: self.fields[1].read(cx).text(),
            case_sensitive: self.case_sensitive,
            hidden: self.hidden,
        }
    }

    fn send_to_panel(&mut self, cx: &mut Context<Self>) {
        if self.results.is_empty() {
            return;
        }
        if !self.editing.is_empty() {
            self.panel_pending = true;
            return;
        }
        let current = self
            .results
            .get(self.cursor)
            .map(|hit| hit.entry.path.clone());
        let results = PanelResults::snapshot(
            self.query(cx),
            &self.results,
            self.stats.clone(),
            self.phase != Phase::Finished,
        );
        cx.emit(SearchEvent::Panel(RefCell::new(Some(results)), current));
    }

    /// A delayed edit belongs to one query and file, even if the user
    /// moves the cursor, edits another result, or starts a new search.
    pub(crate) fn refresh_edited(
        &mut self,
        path: &std::path::Path,
        text: Arc<str>,
        bom: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.results.iter().any(|hit| hit.entry.path == path) {
            return;
        }
        let token = Arc::new(());
        let path = path.to_owned();
        self.editing.insert(path.clone(), token.clone());
        let query = self.query(cx);
        let source = path.clone();
        let task = cx
            .background_executor()
            .spawn(async move { engine::edited(&source, &text, bom, &query) });
        cx.spawn(async move |entity, cx| {
            let result = task.await;
            let _ = entity.update(cx, |view, cx| {
                if !view
                    .editing
                    .get(&path)
                    .is_some_and(|t| Arc::ptr_eq(t, &token))
                {
                    return;
                }
                view.editing.remove(&path);
                if let Some(index) = view.results.iter().position(|hit| hit.entry.path == path) {
                    if let Ok(Some((entry, excerpt))) = result {
                        let hit = &mut view.results[index];
                        hit.entry = entry;
                        hit.excerpt = excerpt;
                    } else {
                        if let Err(error) = result {
                            view.stats.failed(&path, error);
                        }
                        view.results.remove(index);
                        if index < view.cursor {
                            view.cursor -= 1;
                        }
                        view.cursor = view.cursor.min(view.results.len().saturating_sub(1));
                    }
                }
                if view.editing.is_empty() && std::mem::take(&mut view.panel_pending) {
                    view.send_to_panel(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn reset(&mut self, cx: &mut Context<Self>) {
        self.cancellation.store(true, Ordering::Relaxed);
        self.results.clear();
        self.editing.clear();
        self.panel_pending = false;
        self.phase = Phase::Idle;
        self.stats = Stats::default();
        self.error = None;
        self.cursor = 0;
        self.focus_pending = false;
        cx.notify();
    }

    fn escape(&mut self, cx: &mut Context<Self>) {
        self.panel_pending = false;
        if self.phase == Phase::Running {
            self.cancellation.store(true, Ordering::Relaxed);
            self.phase = Phase::Stopped;
            cx.notify();
        } else {
            cx.emit(SearchEvent::Close);
        }
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        self.reset(cx);
        let query = self.query(cx);
        if query.name.is_empty() && query.text.is_empty() {
            self.error = Some(crate::tr::search::QUERY_REQUIRED.get().into());
            return;
        }
        let root = self.root.clone();
        let cancellation = Arc::new(AtomicBool::new(false));
        self.cancellation = cancellation.clone();
        self.phase = Phase::Running;
        self.focus_pending = true;
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        let (sender, receiver) = async_channel::bounded::<Result<Batch, String>>(4);
        let worker_cancel = cancellation.clone();
        cx.background_executor()
            .spawn(async move {
                let result = engine::run(root, query, &worker_cancel, |batch| {
                    sender.send_blocking(Ok(batch)).is_ok()
                });
                if let Err(error) = result {
                    let _ = sender.send_blocking(Err(error));
                }
            })
            .detach();
        cx.spawn(async move |entity, cx| {
            while let Ok(batch) = receiver.recv().await {
                if cancellation.load(Ordering::Relaxed) {
                    break;
                }
                if entity
                    .update(cx, |view, cx| {
                        if !Arc::ptr_eq(&view.cancellation, &cancellation)
                            || view.phase != Phase::Running
                        {
                            return;
                        }
                        match batch {
                            Ok(batch) => {
                                view.stats = batch.stats;
                                view.results.extend(batch.hits);
                                if batch.finished {
                                    view.phase = Phase::Finished;
                                }
                            }
                            Err(error) => {
                                view.error = Some(error);
                                view.phase = Phase::Finished;
                            }
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }

    fn toggle(&mut self, case: bool, cx: &mut Context<Self>) {
        if case {
            self.case_sensitive = !self.case_sensitive;
        } else {
            self.hidden = !self.hidden;
        }
        if self.phase != Phase::Idle {
            self.start(cx);
        } else {
            cx.notify();
        }
    }

    fn cycle(&self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let index = self
            .fields
            .iter()
            .position(|field| field.read(cx).focus_handle.is_focused(window))
            .unwrap_or(2);
        let count = if self.phase == Phase::Idle { 2 } else { 3 };
        let next = (index as isize + delta).rem_euclid(count) as usize;
        if let Some(field) = self.fields.get(next) {
            field.read(cx).focus_handle.focus(window);
        } else {
            self.focus_handle.focus(window);
        }
        cx.notify();
    }

    fn move_cursor(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        if self.results.is_empty() {
            return;
        }
        if self.focus_handle.is_focused(window) {
            self.cursor = self
                .cursor
                .saturating_add_signed(delta)
                .min(self.results.len() - 1);
        }
        self.focus_handle.focus(window);
        self.scroll
            .scroll_to_item(self.cursor, ScrollStrategy::Center);
        cx.notify();
    }

    fn reveal(&self, cx: &mut Context<Self>) {
        if let Some(hit) = self.results.get(self.cursor) {
            cx.emit(SearchEvent::Reveal(hit.entry.path.clone()));
        }
    }

    fn open(&self, edit: bool, cx: &mut Context<Self>) {
        if let Some(hit) = self
            .results
            .get(self.cursor)
            .filter(|hit| !hit.entry.is_dir)
        {
            if edit {
                cx.emit(SearchEvent::Edit(
                    hit.entry.path.clone(),
                    hit.excerpt.as_ref().map_or(0, |excerpt| excerpt.offset),
                ));
            } else {
                cx.emit(SearchEvent::Preview(
                    hit.entry.path.clone(),
                    hit.excerpt
                        .as_ref()
                        .map(|excerpt| excerpt.offset..excerpt.end),
                ));
            }
        }
    }

    fn header(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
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
                    .child(crate::tr::search::TITLE.get()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .window_control_area(WindowControlArea::Drag)
                    .truncate()
                    .text_color(rgb(MUTED))
                    .child(self.root.display().to_string()),
            )
            .child(
                action(
                    "search-duplicates",
                    crate::tr::file_tools::DUPLICATES_HINT.get(),
                    false,
                )
                .on_click(
                    cx.listener(|view, _, _, cx| cx.emit(SearchEvent::Duplicates(view.hidden))),
                ),
            )
            .child(
                action("search-close", crate::tr::common::CLOSE_HINT.get(), false)
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(SearchEvent::Close))),
            )
    }

    fn form(&self, window: &Window, cx: &Context<Self>) -> impl IntoElement + use<> {
        let running = self.phase == Phase::Running;
        div()
            .flex_none()
            .flex()
            .items_center()
            .h(px(51.))
            .gap_2()
            .px_3()
            .border_y_1()
            .border_color(rgb(LINE))
            .bg(rgb(PANEL))
            .children(self.fields.iter().enumerate().map(|(index, field)| {
                let focus = field.read(cx).focus_handle.is_focused(window);
                div()
                    .flex_1()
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
                            .text_color(rgb(if focus { ACCENT } else { MUTED }))
                            .child(if index == 0 {
                                crate::tr::common::NAME.get()
                            } else {
                                crate::tr::common::TEXT.get()
                            }),
                    )
                    .child(div().flex_1().min_w_0().child(field.clone()))
            }))
            .child(
                action(
                    "search-case",
                    crate::tr::search::MATCH_CASE_HINT.get(),
                    self.case_sensitive,
                )
                .on_click(cx.listener(|view, _, _, cx| view.toggle(true, cx))),
            )
            .child(
                action(
                    "search-hidden",
                    crate::tr::common::HIDDEN_HINT.get(),
                    self.hidden,
                )
                .on_click(cx.listener(|view, _, _, cx| view.toggle(false, cx))),
            )
            .child(
                action(
                    "search-run",
                    if running {
                        crate::tr::search::STOP_HINT.get()
                    } else {
                        crate::tr::search::SUBMIT_HINT.get()
                    },
                    true,
                )
                .w(px(100.))
                .justify_center()
                .on_click(cx.listener(|view, _, _, cx| {
                    if view.phase == Phase::Running {
                        view.escape(cx)
                    } else {
                        view.start(cx)
                    }
                })),
            )
    }

    fn result_row(&self, index: usize, cx: &Context<Self>) -> impl IntoElement + use<> {
        let hit = &self.results[index];
        let active = index == self.cursor;
        let mut name = hit.entry.name.replace(['\n', '\r', '\t'], " ");
        if hit.entry.is_dir {
            name.push('/');
        }
        let relative = hit.entry.path.parent().unwrap_or(&self.root);
        let relative = relative.strip_prefix(&self.root).unwrap_or(relative);
        let directory = if relative.as_os_str().is_empty() {
            "./".to_owned()
        } else {
            format!("{}/", relative.display())
        };
        let text = if active { DARK } else { TEXT };
        let muted = if active { 0x355365 } else { MUTED };
        div()
            .id(("search-hit", index))
            .h(px(ROW))
            .w_full()
            .flex()
            .items_center()
            .bg(rgb(if active { CURSOR } else { PANEL }))
            .text_color(rgb(text))
            .cursor_pointer()
            .when(!active, |row| row.hover(|s| s.bg(rgb(0x1e2b35))))
            .child(
                div()
                    .w(px(56.))
                    .pr_3()
                    .text_right()
                    .flex_none()
                    .text_color(rgb(muted))
                    .child((index + 1).to_string()),
            )
            .child(
                div()
                    .w(gpui::relative(0.27))
                    .min_w_0()
                    .px_2()
                    .truncate()
                    .text_color(rgb(if hit.entry.is_dir && !active {
                        0x9db7c7
                    } else {
                        text
                    }))
                    .child(highlighted(name, hit.name_match.clone(), active)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .px_2()
                    .truncate()
                    .text_color(rgb(muted))
                    .child(directory),
            )
            .when_some(hit.excerpt.as_ref(), |row, excerpt| {
                row.child(
                    div()
                        .w(px(72.))
                        .pr_3()
                        .text_right()
                        .flex_none()
                        .text_color(rgb(muted))
                        .child(excerpt.line.to_string()),
                )
                .child(
                    div()
                        .w(gpui::relative(0.36))
                        .min_w_0()
                        .px_2()
                        .truncate()
                        .child(highlighted(
                            excerpt.text.clone(),
                            Some(excerpt.highlight.clone()),
                            active,
                        )),
                )
            })
            .on_click(cx.listener(move |view, event: &ClickEvent, window, cx| {
                view.cursor = index;
                view.focus_handle.focus(window);
                if event.click_count() == 2 {
                    view.reveal(cx);
                }
                cx.notify();
            }))
    }

    fn body(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.results.is_empty() {
            let message = if let Some(error) = &self.error {
                error.clone()
            } else {
                match self.phase {
                    Phase::Idle => crate::tr::search::QUERY_HELP.get(),
                    Phase::Running => crate::tr::search::READING_FOLDERS.get(),
                    Phase::Stopped => crate::tr::search::STOPPED.get(),
                    Phase::Finished => crate::tr::common::EMPTY_SEARCH.get(),
                }
                .into()
            };
            return div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_2()
                .px_6()
                .text_color(rgb(if self.error.is_some() { MATCH } else { TEXT }))
                .child(message)
                .when(self.phase == Phase::Idle, |v| {
                    v.child(
                        div()
                            .text_color(rgb(MUTED))
                            .text_size(px(11.))
                            .child(crate::tr::search::PATTERN_HELP.get()),
                    )
                })
                .into_any_element();
        }
        uniform_list(
            "search-results",
            self.results.len(),
            cx.processor(|view, range: Range<usize>, _, cx| {
                range
                    .map(|index| view.result_row(index, cx))
                    .collect::<Vec<_>>()
            }),
        )
        .size_full()
        .track_scroll(self.scroll.clone())
        .into_any_element()
    }

    fn footer(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let hit = self.results.get(self.cursor);
        let is_file = hit.is_some_and(|hit| !hit.entry.is_dir);
        let status = match self.phase {
            Phase::Idle => crate::tr::search::INCLUDES_SUBFOLDERS.get(),
            Phase::Running => crate::tr::search::SEARCHING.get(),
            Phase::Stopped => crate::tr::common::STOPPED.get(),
            Phase::Finished if self.stats.limit => crate::tr::common::LIMIT_REACHED.get(),
            Phase::Finished => crate::tr::search::COMPLETE.get(),
        };
        let mut stats = if self.phase == Phase::Idle {
            status.to_owned()
        } else {
            crate::tr::search::Progress {
                checked: &self.stats.checked,
                found: &self.results.len(),
                status: &status,
            }
            .render()
        };
        if self.stats.skipped > 0 {
            stats.push_str(&crate::tr::search::binary_count(&self.stats.skipped));
        }
        if self.stats.inaccessible > 0 {
            stats.push_str(&crate::tr::search::unavailable_count(
                &self.stats.inaccessible,
            ));
        }
        div()
            .flex_none()
            .flex()
            .flex_col()
            .when_some(self.stats.first_error.clone(), |view, error| {
                view.child(
                    div()
                        .h(px(24.))
                        .px_3()
                        .truncate()
                        .text_color(rgb(MATCH))
                        .child(error),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .h(px(30.))
                    .px_3()
                    .border_y_1()
                    .border_color(rgb(LINE))
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(11.))
                            .text_color(rgb(ACCENT))
                            .child(stats),
                    )
                    .when_some(hit, |row, hit| {
                        row.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_right()
                                .truncate()
                                .text_size(px(11.))
                                .text_color(rgb(MUTED))
                                .child(hit.entry.path.display().to_string()),
                        )
                    }),
            )
            .child(
                div()
                    .h(px(37.))
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .child(
                        action("search-go", crate::tr::search::REVEAL_HINT.get(), false)
                            .when(hit.is_none(), |a| a.opacity(0.4))
                            .on_click(cx.listener(|view, _, _, cx| view.reveal(cx))),
                    )
                    .child(
                        action("search-preview", crate::tr::search::VIEW_HINT.get(), false)
                            .when(!is_file, |a| a.opacity(0.4))
                            .on_click(cx.listener(|view, _, _, cx| view.open(false, cx))),
                    )
                    .child(
                        action("search-edit", crate::tr::search::EDIT_HINT.get(), false)
                            .when(!is_file, |a| a.opacity(0.4))
                            .on_click(cx.listener(|view, _, _, cx| view.open(true, cx))),
                    )
                    .child(
                        action(
                            "search-panel",
                            crate::tr::search_extra::TO_PANEL_HINT.get(),
                            hit.is_some(),
                        )
                        .when(hit.is_none(), |a| a.opacity(0.4))
                        .on_click(cx.listener(|view, _, _, cx| view.send_to_panel(cx))),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_right()
                            .text_size(px(11.))
                            .text_color(rgb(MUTED))
                            .child(crate::tr::search::NAVIGATION_HINT.get()),
                    ),
            )
    }
}

impl Render for FileSearch {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.focus_pending {
            self.focus_pending = false;
            self.focus_handle.focus(window);
        }
        let content = !self.fields[1].read(cx).text().is_empty();
        let page = ((f32::from(window.viewport_size().height) - 200.) / ROW).max(1.) as isize;
        div()
            .id("rove-search")
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(rgb(BASE))
            .font_family(crate::platform::MONO_FONT)
            .text_size(px(12.))
            .line_height(px(ROW))
            .text_color(rgb(TEXT))
            .key_context("RoveSearch")
            .on_action(cx.listener(|view, _: &FindCopies, _, cx| {
                cx.emit(SearchEvent::Duplicates(view.hidden))
            }))
            .track_focus(&self.focus_handle)
            // macOS may route a menu equivalent directly to the file-panel action.
            .on_action(cx.listener(|view, _: &crate::app::Preview, _, cx| view.open(false, cx)))
            .on_action(cx.listener(|view, _: &crate::app::EditFile, _, cx| view.open(true, cx)))
            .on_action(cx.listener(|view, _: &crate::app::Open, window, cx| {
                if view.focus_handle.is_focused(window) {
                    view.reveal(cx);
                } else {
                    view.start(cx);
                }
            }))
            .on_action(
                cx.listener(|view, _: &crate::app::FocusFilter, window, cx| {
                    view.focus_prompt(window, cx);
                    cx.notify();
                }),
            )
            .on_action(cx.listener(|view, _: &crate::app::FindFiles, window, cx| {
                view.focus_prompt(window, cx);
                cx.notify();
            }))
            .on_action(cx.listener(|view, _: &CloseSearch, _, cx| view.escape(cx)))
            .on_action(cx.listener(|view, _: &NextField, window, cx| view.cycle(1, window, cx)))
            .on_action(
                cx.listener(|view, _: &PreviousField, window, cx| view.cycle(-1, window, cx)),
            )
            .on_action(cx.listener(|view, _: &StartSearch, _, cx| view.start(cx)))
            .on_action(cx.listener(|view, _: &ToggleCase, _, cx| view.toggle(true, cx)))
            .on_action(cx.listener(|view, _: &ToggleHidden, _, cx| view.toggle(false, cx)))
            .on_action(cx.listener(|view, _: &FocusSearch, window, cx| {
                view.focus_prompt(window, cx);
                cx.notify();
            }))
            .on_action(cx.listener(|view, _: &SendToPanel, _, cx| view.send_to_panel(cx)))
            .on_action(cx.listener(|view, _: &RevealResult, _, cx| view.reveal(cx)))
            .on_action(cx.listener(|view, _: &PreviewResult, _, cx| view.open(false, cx)))
            .on_action(cx.listener(|view, _: &EditResult, _, cx| view.open(true, cx)))
            .on_action(cx.listener(|view, _: &Up, window, cx| view.move_cursor(-1, window, cx)))
            .on_action(cx.listener(|view, _: &Down, window, cx| view.move_cursor(1, window, cx)))
            .on_action(
                cx.listener(|view, _: &First, window, cx| view.move_cursor(isize::MIN, window, cx)),
            )
            .on_action(
                cx.listener(|view, _: &Last, window, cx| view.move_cursor(isize::MAX, window, cx)),
            )
            .on_action(
                cx.listener(move |view, _: &PageUp, window, cx| {
                    view.move_cursor(-page, window, cx)
                }),
            )
            .on_action(
                cx.listener(move |view, _: &PageDown, window, cx| {
                    view.move_cursor(page, window, cx)
                }),
            )
            .child(self.header(cx))
            .child(self.form(window, cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .m(px(6.))
                    .mb_0()
                    .border_1()
                    .border_color(rgb(LINE))
                    .bg(rgb(PANEL))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .h(px(27.))
                            .flex_none()
                            .flex()
                            .items_center()
                            .border_b_1()
                            .border_color(rgb(SOFT))
                            .text_color(rgb(MUTED))
                            .child(div().w(px(56.)).flex_none().pr_3().text_right().child("№"))
                            .child(
                                div()
                                    .w(gpui::relative(0.27))
                                    .px_2()
                                    .child(crate::tr::common::NAME.get()),
                            )
                            .child(div().flex_1().px_2().child(crate::tr::common::FOLDER.get()))
                            .when(content, |v| {
                                v.child(
                                    div()
                                        .w(px(72.))
                                        .flex_none()
                                        .pr_3()
                                        .text_right()
                                        .child(crate::tr::search::LINE.get()),
                                )
                                .child(
                                    div()
                                        .w(gpui::relative(0.36))
                                        .px_2()
                                        .child(crate::tr::search::FIRST_MATCH.get()),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .overflow_hidden()
                            .child(self.body(cx)),
                    ),
            )
            .child(self.footer(cx))
    }
}

fn action(id: &'static str, label: &'static str, selected: bool) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(28.))
        .flex_none()
        .flex()
        .items_center()
        .px_2()
        .text_size(px(11.))
        .cursor_pointer()
        .text_color(rgb(if selected { ACCENT } else { TEXT }))
        .border_1()
        .border_color(rgb(if selected { ACCENT } else { LINE }))
        .hover(|style| style.bg(rgb(0x253441)))
        .child(label)
}

fn highlighted(text: String, range: Option<Range<usize>>, selected: bool) -> StyledText {
    let style = HighlightStyle {
        color: Some(rgb(if selected { 0x713b09 } else { MATCH }).into()),
        font_weight: Some(FontWeight::MEDIUM),
        ..Default::default()
    };
    StyledText::new(text).with_highlights(range.into_iter().map(|range| (range, style)))
}
