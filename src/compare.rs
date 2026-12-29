//! Two-pane directory comparison with an explicit one-way update preview.
//! names and a filtered index, so changing a filter never rereads the tree.
mod engine;
mod remote;
mod sync;
mod sync_view;

use crate::files::human_size;
use crate::theme::rgb;
use engine::{Batch, Node, Progress, Row, Status};
use gpui::{prelude::*, *};
pub(crate) use remote::RemoteSide;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use unicode_width::UnicodeWidthStr;

const BASE: u32 = 0x101419;
const PANEL: u32 = 0x151b21;
const LINE: u32 = 0x303f4b;
const SOFT: u32 = 0x24313b;
const TEXT: u32 = 0xd6e0e8;
const MUTED: u32 = 0x8293a1;
const ACCENT: u32 = 0x62b5df;
const CURSOR: u32 = 0xc3dce8;
const DARK: u32 = 0x14212a;
const GOLD: u32 = 0xd8c596;
const RED: u32 = 0xdf9a98;
const GREEN: u32 = 0xa2c7a6;
const ROW: f32 = 24.;
const CENTER: f32 = 138.;

#[derive(Clone, PartialEq, Action)]
#[action(namespace=rove_compare, no_json)]
struct CompareKey(&'static str);

pub fn init(cx: &mut App) {
    for key in [
        "escape",
        "cmd-w",
        "cmd-r",
        "cmd-shift-y",
        "cmd-enter",
        "cmd-a",
        "alt-h",
        "ctrl-c",
        "tab",
        "shift-tab",
        "left",
        "right",
        "up",
        "down",
        "pageup",
        "pagedown",
        "home",
        "end",
        "enter",
        "f3",
        "space",
        "0",
        "1",
        "2",
        "3",
        "4",
        "5",
        "6",
        "7",
    ] {
        cx.bind_keys([KeyBinding::new(
            &crate::keymap::binding(key),
            CompareKey(key),
            Some("RoveCompare"),
        )]);
    }
}

#[derive(Clone, Debug)]
pub enum CompareEvent {
    Close,
    Synced,
    QueueRemote {
        plan: Arc<crate::sftp::sync::Plan>,
        selected: Vec<bool>,
        authority: String,
        login: crate::sftp::Login,
    },
    Reveal(Option<PathBuf>, Option<PathBuf>),
    Preview(PathBuf),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Filter {
    All,
    Changes,
    Only(Status),
}

const FILTERS: [(Filter, crate::i18n::Message); 8] = [
    (Filter::All, crate::tr::compare::ALL),
    (Filter::Changes, crate::tr::compare::DIFFERENCES),
    (Filter::Only(Status::Left), crate::tr::compare::LEFT),
    (Filter::Only(Status::Right), crate::tr::compare::RIGHT),
    (Filter::Only(Status::Different), crate::tr::compare::CHANGED),
    (Filter::Only(Status::Type), crate::tr::compare::TYPE_FILTER),
    (Filter::Only(Status::Error), crate::tr::compare::ERRORS),
    (Filter::Only(Status::Equal), crate::tr::compare::SAME),
];

impl Filter {
    fn accepts(self, status: Status) -> bool {
        match self {
            Self::All => true,
            Self::Changes => status != Status::Equal,
            Self::Only(expected) => status == expected,
        }
    }
}
impl Status {
    fn label(self) -> (&'static str, u32) {
        match self {
            Self::Left => (crate::tr::compare::LEFT_ONLY.get(), ACCENT),
            Self::Right => (crate::tr::compare::RIGHT_ONLY.get(), GREEN),
            Self::Different => (crate::tr::compare::STATUS_CHANGED.get(), GOLD),
            Self::Type => (crate::tr::compare::STATUS_TYPE_MISMATCH.get(), RED),
            Self::Error => (crate::tr::compare::UNAVAILABLE.get(), RED),
            Self::Equal => (crate::tr::compare::STATUS_SAME.get(), MUTED),
        }
    }
}

#[derive(Default)]
struct Diff {
    lines: Vec<String>,
    columns: usize,
    scroll: UniformListScrollHandle,
    cursor: usize,
}

#[derive(PartialEq, Eq)]
enum Phase {
    Running,
    Stopped,
    Finished,
    Failed,
}

pub struct FolderCompare {
    pub focus_handle: FocusHandle,
    roots: [PathBuf; 2],
    hidden: bool,
    cancel: Arc<AtomicBool>,
    progress: Progress,
    phase: Phase,
    error: Option<String>,
    rows: Arc<Vec<Row>>,
    visible: Vec<usize>,
    counts: [usize; 8],
    filter: Filter,
    cursor: usize,
    side: usize,
    scroll: UniformListScrollHandle,
    diff: Option<Diff>,
    generation: u64,
    sync: Option<sync_view::SyncView>,
    remote: Option<Box<remote::RemoteView>>,
    initial_source: usize,
    pending_sync: Option<usize>,
    preparing: Option<usize>,
    notice: Option<(String, bool)>,
}

impl EventEmitter<CompareEvent> for FolderCompare {}
impl Focusable for FolderCompare {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}
impl Drop for FolderCompare {
    fn drop(&mut self) {
        self.cancel_sync();
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl FolderCompare {
    pub fn new_local(
        roots: [PathBuf; 2],
        show_hidden: bool,
        source: usize,
        sync: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut view = Self::empty(roots, show_hidden, cx);
        view.initial_source = source;
        view.side = source;
        view.refresh(cx);
        view.pending_sync = sync.then_some(source);
        view
    }

    fn empty(roots: [PathBuf; 2], show_hidden: bool, cx: &mut Context<Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            roots,
            hidden: show_hidden,
            cancel: Arc::new(AtomicBool::new(false)),
            progress: Progress::default(),
            phase: Phase::Running,
            error: None,
            rows: Arc::new(Vec::new()),
            visible: Vec::new(),
            counts: [0; 8],
            filter: Filter::Changes,
            cursor: 0,
            side: 0,
            scroll: UniformListScrollHandle::new(),
            diff: None,
            generation: 0,
            sync: None,
            remote: None,
            initial_source: 0,
            pending_sync: None,
            preparing: None,
            notice: None,
        }
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.is_applying() {
            return;
        }
        self.sync = None;
        self.notice = None;
        self.preparing = None;
        self.cancel.store(true, Ordering::Relaxed);
        self.cancel = Arc::new(AtomicBool::new(false));
        self.phase = Phase::Running;
        self.progress = Progress::default();
        self.error = None;
        self.rows = Arc::new(Vec::new());
        self.visible.clear();
        self.counts = [0; 8];
        self.cursor = 0;
        self.diff = None;
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        let (sender, receiver) = async_channel::bounded(4);
        let roots = self.roots.clone();
        let hidden = self.hidden;
        let cancel = self.cancel.clone();
        let worker_cancel = cancel.clone();
        cx.background_executor()
            .spawn(async move {
                engine::run(roots, hidden, &worker_cancel, |batch| {
                    sender.send_blocking(batch).is_ok()
                });
            })
            .detach();
        cx.spawn(async move |entity, cx| {
            while let Ok(batch) = receiver.recv().await {
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                if entity
                    .update(cx, |view, cx| {
                        if !Arc::ptr_eq(&view.cancel, &cancel) || view.phase != Phase::Running {
                            return;
                        }
                        view.append(batch);
                        if view.phase != Phase::Running
                            && let Some(source) = view.pending_sync.take()
                            && view.phase == Phase::Finished
                        {
                            view.open_sync(source, cx);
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

    fn append(&mut self, batch: Batch) {
        let need_side = self.visible.is_empty();
        self.progress = batch.progress;
        if batch.finished {
            self.phase = if batch.error.is_some() {
                Phase::Failed
            } else {
                Phase::Finished
            };
            self.error = batch.error;
        }
        for row in batch.rows {
            for ((filter, _), count) in FILTERS.iter().zip(&mut self.counts) {
                if filter.accepts(row.status) {
                    *count += 1;
                }
            }
            if self.filter.accepts(row.status) {
                self.visible.push(self.rows.len());
            }
            Arc::make_mut(&mut self.rows).push(row);
        }
        if need_side {
            self.prefer_present_side();
        }
    }

    fn selected(&self) -> Option<&Row> {
        self.visible
            .get(self.cursor)
            .and_then(|n| self.rows.get(*n))
    }
    fn prefer_present_side(&mut self) {
        if let Some(row) = self.selected()
            && (row.nodes[self.side].is_none() || (!row.file(self.side) && row.file(1 - self.side)))
        {
            self.side = 1 - self.side;
        }
    }

    fn select_filter(&mut self, filter: Filter, cx: &mut Context<Self>) {
        let selected = self.visible.get(self.cursor).copied();
        self.filter = filter;
        self.diff = None;
        self.visible.clear();
        self.visible.extend(
            self.rows
                .iter()
                .enumerate()
                .filter_map(|(index, row)| filter.accepts(row.status).then_some(index)),
        );
        self.cursor = selected
            .and_then(|index| self.visible.binary_search(&index).ok())
            .unwrap_or_default();
        self.prefer_present_side();
        self.scroll
            .scroll_to_item(self.cursor, ScrollStrategy::Center);
        cx.notify();
    }

    fn navigate(&mut self, delta: isize, cx: &mut Context<Self>) {
        if let Some(diff) = &mut self.diff {
            diff.cursor = diff
                .cursor
                .saturating_add_signed(delta)
                .min(diff.lines.len().saturating_sub(1));
            diff.scroll
                .scroll_to_item(diff.cursor, ScrollStrategy::Center);
        } else {
            self.cursor = self
                .cursor
                .saturating_add_signed(delta)
                .min(self.visible.len().saturating_sub(1));
            self.prefer_present_side();
            self.scroll
                .scroll_to_item(self.cursor, ScrollStrategy::Center);
        }
        cx.notify();
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        if self.phase == Phase::Running {
            self.cancel.store(true, Ordering::Relaxed);
            self.phase = Phase::Stopped;
            self.pending_sync = None;
            cx.notify();
        }
    }
    fn toggle_hidden(&mut self, cx: &mut Context<Self>) {
        self.hidden = !self.hidden;
        self.refresh(cx);
    }
    fn reveal(&self, cx: &mut Context<Self>) {
        if let Some(row) = self.selected() {
            cx.emit(CompareEvent::Reveal(
                row.path(&self.roots, 0),
                row.path(&self.roots, 1),
            ));
        }
    }
    fn preview(&self, cx: &mut Context<Self>) {
        if let Some(row) = self.selected().filter(|row| row.file(self.side)) {
            cx.emit(CompareEvent::Preview(
                self.roots[self.side].join(&row.relative),
            ));
        }
    }

    fn toggle_diff(&mut self, cx: &mut Context<Self>) {
        if self.diff.take().is_some() {
            cx.notify();
            return;
        }
        let Some(row) = self.selected().filter(|entry| entry.has_diff()).cloned() else {
            return;
        };
        let roots = self.roots.clone();
        self.generation += 1;
        let generation = self.generation;
        self.diff = Some(Diff {
            lines: vec![crate::tr::compare::COMPARING_TEXT.get().into()],
            ..Diff::default()
        });
        let read = cx
            .background_executor()
            .spawn(async move { engine::diff(&roots, &row) });
        cx.spawn(async move |entity, cx| {
            let lines = read.await.unwrap_or_else(|error| vec![error]);
            let _ = entity.update(cx, |view, cx| {
                if generation == view.generation
                    && let Some(diff) = &mut view.diff
                {
                    diff.columns = lines
                        .iter()
                        .map(|line| line.width())
                        .max()
                        .unwrap_or_default();
                    diff.lines = lines;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn key(&mut self, key: &CompareKey, window: &mut Window, cx: &mut Context<Self>) {
        let page = ((f32::from(window.viewport_size().height) - 200.) / ROW).max(1.) as isize;
        if self.remote.is_some() {
            self.remote_key(key.0, page, cx);
            return;
        }
        if self.sync.is_some() {
            self.sync_key(key.0, page, cx);
            return;
        }
        match key.0 {
            "escape" if self.diff.is_some() => self.toggle_diff(cx),
            "escape" | "cmd-w" => cx.emit(CompareEvent::Close),
            "ctrl-c" => self.stop(cx),
            "cmd-r" => self.refresh(cx),
            "cmd-shift-y" => self.open_sync(self.initial_source, cx),
            "alt-h" => self.toggle_hidden(cx),
            "left" => self.side = 0,
            "right" => self.side = 1,
            "tab" | "shift-tab" => self.side = 1 - self.side,
            "up" => self.navigate(-1, cx),
            "down" => self.navigate(1, cx),
            "pageup" => self.navigate(-page, cx),
            "pagedown" => self.navigate(page, cx),
            "home" => self.navigate(isize::MIN, cx),
            "end" => self.navigate(isize::MAX, cx),
            "enter" => self.reveal(cx),
            "f3" => self.preview(cx),
            "space" => self.toggle_diff(cx),
            digit => {
                if let Some((filter, _)) = digit.parse::<usize>().ok().and_then(|n| FILTERS.get(n))
                {
                    self.select_filter(*filter, cx);
                }
            }
        }
        cx.notify();
    }

    fn header(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        div()
            .h(px(52.))
            .pl(px(crate::platform::TITLEBAR_INSET))
            .pr_3()
            .pb_2()
            .flex_none()
            .flex()
            .gap_2()
            .items_end()
            .child(
                div()
                    .text_size(px(14.))
                    .font_weight(FontWeight::MEDIUM)
                    .child(crate::tr::compare::COMPARE_FOLDERS.get()),
            )
            .child(div().flex_1())
            .child(
                button(
                    "compare-sync",
                    crate::tr::compare::SYNC_HINT.get(),
                    self.pending_sync.is_some() || self.preparing.is_some(),
                )
                .on_click(cx.listener(|view, _, _, cx| view.open_sync(view.initial_source, cx))),
            )
            .when(self.phase == Phase::Running, |bar| {
                bar.child(
                    button("compare-stop", crate::tr::compare::STOP_HINT.get(), false)
                        .on_click(cx.listener(|view, _, _, cx| view.stop(cx))),
                )
            })
            .child(
                button(
                    "compare-hidden",
                    crate::tr::common::HIDDEN_HINT.get(),
                    self.hidden,
                )
                .on_click(cx.listener(|view, _, _, cx| view.toggle_hidden(cx))),
            )
            .child(
                button(
                    "compare-refresh",
                    crate::tr::compare::REFRESH_HINT.get(),
                    false,
                )
                .on_click(cx.listener(|view, _, _, cx| view.refresh(cx))),
            )
            .child(
                button("compare-close", crate::tr::common::CLOSE_HINT.get(), false)
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(CompareEvent::Close))),
            )
    }

    fn filters(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        div()
            .h(px(38.))
            .px_2()
            .flex_none()
            .flex()
            .gap_1()
            .items_center()
            .border_y_1()
            .border_color(rgb(LINE))
            .bg(rgb(PANEL))
            .children(FILTERS.iter().enumerate().map(|(index, &(filter, label))| {
                let label = label.get();
                let selected = self.filter == filter;
                let count = self.counts[index];
                let count = if count >= 10_000 {
                    format!("{}k", count / 1000)
                } else {
                    count.to_string()
                };
                let tone = match filter {
                    Filter::Only(status) => status.label().1,
                    _ => TEXT,
                };
                div()
                    .id(("compare-filter", index))
                    .h_full()
                    .px(px(7.))
                    .flex()
                    .items_center()
                    .gap_1()
                    .text_size(px(11.))
                    .cursor_pointer()
                    .when(selected, |tab| {
                        tab.bg(rgb(0x1c2a35)).border_b_2().border_color(rgb(ACCENT))
                    })
                    .hover(|style| style.bg(rgb(0x253441)))
                    .child(
                        div()
                            .text_color(rgb(if selected { ACCENT } else { MUTED }))
                            .child(index.to_string()),
                    )
                    .child(
                        div()
                            .text_color(rgb(if selected { TEXT } else { tone }))
                            .child(label),
                    )
                    .child(
                        div()
                            .text_color(rgb(if selected { ACCENT } else { MUTED }))
                            .child(count),
                    )
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.focus_handle.focus(window);
                        view.select_filter(filter, cx);
                    }))
            }))
    }

    fn paths(&self, columns: usize, cx: &Context<Self>) -> impl IntoElement + use<> {
        let panel = |side: usize| {
            let active = self.side == side;
            div()
                .id(("compare-root", side))
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .items_center()
                .px_2()
                .gap_2()
                .cursor_pointer()
                .text_color(rgb(if active { TEXT } else { MUTED }))
                .border_b_1()
                .border_color(rgb(if active { ACCENT } else { LINE }))
                .hover(|style| style.bg(rgb(SOFT)))
                .child(
                    div()
                        .text_color(rgb(if active { ACCENT } else { MUTED }))
                        .child(if side == 0 { "L" } else { "R" }),
                )
                .child(
                    crate::workflow_ui::paths::label(
                        ("compare-path", side),
                        crate::workflow_ui::clean(&self.roots[side]),
                        columns,
                    )
                    .flex_1(),
                )
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.side = side;
                    view.focus_handle.focus(window);
                    cx.notify();
                }))
        };
        div()
            .flex()
            .items_center()
            .flex_none()
            .h(px(32.))
            .text_size(px(11.))
            .bg(rgb(PANEL))
            .child(panel(0))
            .child(center(crate::tr::compare::STATUS.get(), MUTED))
            .child(panel(1))
    }

    fn line(&self, index: usize, cx: &Context<Self>) -> impl IntoElement + use<> {
        let row = &self.rows[self.visible[index]];
        let (label, tone) = row.status.label();
        let selected = index == self.cursor;
        let cell = |side: usize| {
            let highlight = selected && side == self.side;
            let (path, meta) = match &row.nodes[side] {
                None => ("—".to_owned(), String::new()),
                Some(node) => {
                    let mut name = row
                        .relative
                        .to_string_lossy()
                        .replace(['\n', '\r', '\t'], " ");
                    let meta = match node {
                        Node::File(bytes) => human_size(*bytes),
                        Node::Folder => {
                            name.push('/');
                            crate::tr::common::DIRECTORY_TAG.get().into()
                        }
                        Node::Link(_) => crate::tr::compare::LINK.get().into(),
                        Node::Unreadable => "?".into(),
                    };
                    (name, meta)
                }
            };
            let text = if highlight {
                DARK
            } else if row.nodes[side].is_none() {
                MUTED
            } else if matches!(row.nodes[side], Some(Node::Folder)) {
                0x9db7c7
            } else {
                TEXT
            };
            div()
                .id((
                    if side == 0 {
                        "compare-left"
                    } else {
                        "compare-right"
                    },
                    index,
                ))
                .h_full()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .px_2()
                .gap_1()
                .cursor_pointer()
                .text_color(rgb(text))
                .when(highlight, |cell| cell.bg(rgb(CURSOR)))
                .child(div().flex_1().min_w_0().truncate().child(path))
                .child(
                    div()
                        .flex_none()
                        .text_size(px(11.))
                        .text_color(rgb(if highlight { 0x355365 } else { MUTED }))
                        .child(meta),
                )
                .on_click(cx.listener(move |view, event: &ClickEvent, window, cx| {
                    view.cursor = index;
                    view.side = side;
                    view.focus_handle.focus(window);
                    if event.click_count() == 2 {
                        view.reveal(cx);
                    }
                    cx.notify();
                    cx.stop_propagation();
                }))
        };
        div()
            .id(("compare-row", index))
            .w_full()
            .h(px(ROW))
            .flex()
            .items_center()
            .cursor_pointer()
            .bg(rgb(if selected { SOFT } else { PANEL }))
            .when(!selected, |row| row.hover(|s| s.bg(rgb(0x1e2b35))))
            .child(cell(0))
            .child(center(label, tone))
            .child(cell(1))
            .on_click(cx.listener(move |view, event: &ClickEvent, window, cx| {
                view.cursor = index;
                view.prefer_present_side();
                view.focus_handle.focus(window);
                if event.click_count() == 2 {
                    view.toggle_diff(cx);
                }
                cx.notify();
            }))
    }

    fn body(&self, width: f32, cx: &mut Context<Self>) -> AnyElement {
        if let Some(diff) = &self.diff {
            return div()
                .id("compare-diff-horizontal")
                .size_full()
                .overflow_x_scroll()
                .child(
                    uniform_list(
                        "compare-diff",
                        diff.lines.len(),
                        cx.processor(|view, range: Range<usize>, _, _| {
                            let Some(diff) = &view.diff else {
                                return Vec::new();
                            };
                            range
                                .map(|index| {
                                    let line = &diff.lines[index];
                                    let (color, bg) = if line.starts_with("+ ") {
                                        (GREEN, 0x182b24)
                                    } else if line.starts_with("- ") {
                                        (RED, 0x302021)
                                    } else if line.starts_with("@@") {
                                        (ACCENT, 0x1e2b35)
                                    } else {
                                        (TEXT, BASE)
                                    };
                                    div()
                                        .h(px(ROW))
                                        .w_full()
                                        .px_3()
                                        .whitespace_nowrap()
                                        .text_color(rgb(color))
                                        .bg(rgb(bg))
                                        .child(line.clone())
                                })
                                .collect::<Vec<_>>()
                        }),
                    )
                    .h_full()
                    .w(px((diff.columns as f32 * 7.3 + 30.).max(width - 16.)))
                    .track_scroll(diff.scroll.clone()),
                )
                .into_any_element();
        }
        if self.visible.is_empty() {
            let message = match self.phase {
                Phase::Running => crate::tr::compare::COMPARING_FILES.get(),
                Phase::Stopped => crate::tr::compare::COMPARISON_STOPPED.get(),
                Phase::Failed => crate::tr::compare::COMPARISON_INCOMPLETE.get(),
                Phase::Finished if self.rows.is_empty() => crate::tr::compare::EMPTY_FOLDERS.get(),
                Phase::Finished if self.filter == Filter::Changes => {
                    crate::tr::compare::FOLDERS_MATCH.get()
                }
                Phase::Finished => crate::tr::compare::EMPTY_FILTER.get(),
            };
            return div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_color(rgb(MUTED))
                .child(message)
                .into_any_element();
        }
        uniform_list(
            "compare-results",
            self.visible.len(),
            cx.processor(|view, range: Range<usize>, _, cx| {
                range.map(|index| view.line(index, cx)).collect::<Vec<_>>()
            }),
        )
        .size_full()
        .track_scroll(self.scroll.clone())
        .into_any_element()
    }

    fn footer(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let status = match self.phase {
            Phase::Running => crate::tr::compare::COMPARING.get(),
            Phase::Finished => crate::tr::common::DONE.get(),
            Phase::Stopped => crate::tr::common::STOPPED.get(),
            Phase::Failed => crate::tr::compare::PARTIAL_RESULT.get(),
        };
        let row = self.selected();
        let detail = row
            .map(|row| {
                if let Some(note) = &row.note {
                    return note.clone();
                }
                if row
                    .nodes
                    .iter()
                    .any(|side| matches!(side, Some(Node::Link(_))))
                {
                    return row
                        .nodes
                        .iter()
                        .map(|node| match node {
                            Some(Node::Link(target)) => format!("→ {}", target.display()),
                            Some(_) => crate::tr::compare::DIFFERENT_TYPE.get().to_owned(),
                            None => "—".to_owned(),
                        })
                        .collect::<Vec<_>>()
                        .join("   │   ");
                }
                row.relative.display().to_string()
            })
            .unwrap_or_default();
        let position = if row.is_some() {
            format!("{} / {}", self.cursor + 1, self.visible.len())
        } else {
            "0".into()
        };
        let preview = row.is_some_and(|row| row.file(self.side));
        let can_diff = row.is_some_and(Row::has_diff);
        div()
            .flex()
            .flex_col()
            .flex_none()
            .when(
                self.preparing.is_some() || self.pending_sync.is_some(),
                |footer| {
                    footer.child(div().px_3().text_color(rgb(ACCENT)).child(
                        if self.pending_sync.is_some() {
                            crate::tr::compare::PLAN_PENDING.get()
                        } else {
                            crate::tr::compare::PREPARING_ACTIONS.get()
                        },
                    ))
                },
            )
            .when_some(self.notice.clone(), |footer, (message, warning)| {
                footer.child(
                    div()
                        .px_3()
                        .text_color(rgb(if warning { GOLD } else { GREEN }))
                        .child(message),
                )
            })
            .when_some(self.error.clone(), |footer, error| {
                footer.child(div().px_3().text_color(rgb(RED)).truncate().child(error))
            })
            .child(
                div()
                    .h(px(30.))
                    .flex()
                    .gap_3()
                    .items_center()
                    .border_y_1()
                    .border_color(rgb(LINE))
                    .px_3()
                    .text_size(px(11.))
                    .child(
                        div().flex_none().text_color(rgb(ACCENT)).child(
                            crate::tr::compare::PathsCompared {
                                paths: &self.progress.entries,
                                size: &human_size(self.progress.bytes),
                                status: &status,
                            }
                            .render(),
                        ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(rgb(if row.is_some_and(|r| r.status == Status::Error) {
                                RED
                            } else {
                                MUTED
                            }))
                            .child(detail),
                    )
                    .child(div().text_color(rgb(TEXT)).child(position)),
            )
            .child(
                div()
                    .h(px(38.))
                    .flex()
                    .gap_2()
                    .items_center()
                    .px_2()
                    .child(
                        button(
                            "compare-reveal",
                            crate::tr::compare::GO_TO_FILES.get(),
                            false,
                        )
                        .when(row.is_none(), |a| a.opacity(0.35))
                        .on_click(cx.listener(|view, _, _, cx| view.reveal(cx))),
                    )
                    .child(
                        button(
                            "compare-preview",
                            if self.side == 0 {
                                crate::tr::compare::VIEW_LEFT.get()
                            } else {
                                crate::tr::compare::VIEW_RIGHT.get()
                            },
                            false,
                        )
                        .when(!preview, |a| a.opacity(0.35))
                        .on_click(cx.listener(|view, _, _, cx| view.preview(cx))),
                    )
                    .child(
                        button(
                            "compare-diff-toggle",
                            if self.diff.is_some() {
                                crate::tr::compare::BACK_TO_LIST.get()
                            } else {
                                crate::tr::compare::SHOW_DIFF.get()
                            },
                            self.diff.is_some(),
                        )
                        .when(!can_diff, |a| a.opacity(0.35))
                        .on_click(cx.listener(|view, _, _, cx| view.toggle_diff(cx))),
                    )
                    .child(
                        button("compare-side", crate::tr::compare::SWITCH_SIDE.get(), false)
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.side = 1 - view.side;
                                cx.notify();
                            })),
                    )
                    .child(div().flex_1())
                    .child(div().text_color(rgb(MUTED)).text_size(px(11.)).child(
                        if self.diff.is_some() {
                            crate::tr::compare::DIFF_NAVIGATION.get()
                        } else {
                            crate::tr::compare::SIDE_SELECT.get()
                        },
                    )),
            )
    }
}

impl Render for FolderCompare {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let width = f32::from(window.viewport_size().width);
        // Allow for the direction controls and gutters before dividing the
        // width between two 12px monospace path labels.
        let columns = ((width - 264.) / (2. * 8.)).max(12.) as usize;
        if self.remote.is_some() {
            return self.render_remote(columns, cx);
        }
        if self.sync.is_some() {
            return self.render_sync(columns, cx);
        }
        div()
            .id("folder-compare")
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(rgb(BASE))
            .font_family(crate::platform::MONO_FONT)
            .text_size(px(12.))
            .line_height(px(ROW))
            .text_color(rgb(TEXT))
            .key_context("RoveCompare")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::key))
            .on_action(cx.listener(|view, _: &crate::app::SyncFolders, _, cx| {
                view.open_sync(view.initial_source, cx)
            }))
            .on_action(cx.listener(|view, _: &crate::app::Preview, _, cx| view.preview(cx)))
            .on_action(cx.listener(|view, _: &crate::app::Open, _, cx| view.reveal(cx)))
            .on_action(cx.listener(|view, _: &crate::app::Refresh, _, cx| view.refresh(cx)))
            .on_action(
                cx.listener(|view, _: &crate::app::ToggleHidden, _, cx| view.toggle_hidden(cx)),
            )
            .on_action(
                cx.listener(|_, _: &crate::app::CloseTab, _, cx| cx.emit(CompareEvent::Close)),
            )
            .child(self.header(cx))
            .child(self.filters(cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .m(px(6.))
                    .mb_0()
                    .flex()
                    .flex_col()
                    .bg(rgb(PANEL))
                    .border_1()
                    .border_color(rgb(LINE))
                    .child(self.paths(columns, cx))
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .overflow_hidden()
                            .child(self.body(width, cx)),
                    ),
            )
            .child(self.footer(cx))
            .into_any_element()
    }
}

fn center(label: &'static str, tone: u32) -> Div {
    div()
        .h_full()
        .w(px(CENTER))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .border_x_1()
        .border_color(rgb(LINE))
        .text_size(px(11.))
        .text_color(rgb(tone))
        .child(label)
}
fn button(id: &'static str, label: &'static str, selected: bool) -> Stateful<Div> {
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
