//! Local duplicate groups are reviewed explicitly. A mark never chooses the
//! surviving file implicitly at the point where a Trash job starts.
mod engine;
mod view;

use crate::operations::{
    OperationSnapshot,
    journal::{Batch, MAX_ACTIONS},
};
use crate::tr::{common, duplicates as tr};
use engine::{Group, Item, Pair, Phase, Progress};
use gpui::{prelude::*, *};
use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

actions!(
    rove_duplicates,
    [
        Close, Up, Down, PageUp, PageDown, First, Last, Switch, Groups, Files, Mark, Keep, Select,
        Review, Apply, Open, Preview, Refresh, Hidden, Stop
    ]
);

pub(crate) fn init(cx: &mut App) {
    let scope = Some("RoveDuplicates");
    cx.bind_keys([
        KeyBinding::new("escape", Close, scope),
        KeyBinding::new("secondary-w", Close, scope),
        KeyBinding::new("up", Up, scope),
        KeyBinding::new("down", Down, scope),
        KeyBinding::new("pageup", PageUp, scope),
        KeyBinding::new("pagedown", PageDown, scope),
        KeyBinding::new("home", First, scope),
        KeyBinding::new("end", Last, scope),
        KeyBinding::new("tab", Switch, scope),
        KeyBinding::new("left", Groups, scope),
        KeyBinding::new("right", Files, scope),
        KeyBinding::new("space", Mark, scope),
        KeyBinding::new("k", Keep, scope),
        KeyBinding::new("secondary-a", Select, scope),
        KeyBinding::new("f8", Review, scope),
        KeyBinding::new("secondary-enter", Apply, scope),
        KeyBinding::new("enter", Open, scope),
        KeyBinding::new("f3", Preview, scope),
        KeyBinding::new("secondary-r", Refresh, scope),
        KeyBinding::new("alt-h", Hidden, scope),
        KeyBinding::new("ctrl-c", Stop, scope),
    ]);
}

pub(crate) enum DuplicateEvent {
    Close,
    Preview(PathBuf),
    Reveal(PathBuf),
    Changed(RefCell<Batch>),
}

struct Set {
    group: Group,
    keeper: usize,
    marked: Vec<bool>,
    cursor: usize,
}

impl Set {
    fn new(group: Group) -> Self {
        Self {
            keeper: 0,
            marked: vec![false; group.items.len()],
            cursor: 1,
            group,
        }
    }
    fn toggle(&mut self, index: usize) -> bool {
        if self.keeper == index {
            let Some(other) = self
                .marked
                .iter()
                .enumerate()
                .position(|(i, mark)| i != index && !*mark)
            else {
                return false;
            };
            self.keeper = other;
        }
        self.marked[index] = !self.marked[index];
        true
    }
    fn keep(&mut self) {
        self.keeper = self.cursor;
        self.marked[self.cursor] = false;
    }
    fn mark_all(&mut self, select: bool) {
        self.marked.fill(select);
        self.marked[self.keeper] = false;
    }
    fn plan(&self, out: &mut Vec<Pair>) {
        for (index, marked) in self.marked.iter().enumerate() {
            if *marked {
                out.push(Pair {
                    keeper: self.group.items[self.keeper].clone(),
                    copy: self.group.items[index].clone(),
                });
            }
        }
    }
}

#[derive(Default)]
struct Summary {
    bytes: u64,
    count: usize,
    extra: u64,
    copies: usize,
}

#[derive(Default)]
struct ReviewList {
    rows: Vec<Pair>,
    cursor: usize,
    scroll: UniformListScrollHandle,
}

pub(crate) struct Duplicates {
    pub focus_handle: FocusHandle,
    root: PathBuf,
    hidden: bool,
    groups: Vec<Set>,
    index: usize,
    groups_active: bool,
    group_scroll: UniformListScrollHandle,
    file_scroll: UniformListScrollHandle,
    summary: Summary,
    review: Option<ReviewList>,
    token: Arc<AtomicBool>,
    progress: Progress,
    scanning: bool,
    applying: bool,
    message: Option<(String, bool)>,
}
impl EventEmitter<DuplicateEvent> for Duplicates {}
impl Drop for Duplicates {
    fn drop(&mut self) {
        self.cancel();
    }
}

enum Update {
    Progress(Progress),
    Scanned(std::io::Result<(Vec<Group>, Progress)>),
    Applied(Box<std::io::Result<(OperationSnapshot, Batch)>>),
}

impl Duplicates {
    pub(crate) fn new(root: PathBuf, hidden: bool, cx: &mut Context<Self>) -> Self {
        let mut view = Self {
            focus_handle: cx.focus_handle(),
            root,
            hidden,
            groups: Vec::new(),
            index: 0,
            groups_active: true,
            group_scroll: UniformListScrollHandle::new(),
            file_scroll: UniformListScrollHandle::new(),
            summary: Summary::default(),
            review: None,
            token: Arc::new(AtomicBool::new(false)),
            progress: Progress::default(),
            scanning: false,
            applying: false,
            message: None,
        };
        view.start(None, cx);
        view
    }

    pub(crate) fn is_applying(&self) -> bool {
        self.applying
    }

    pub(crate) fn cancel(&self) {
        self.token.store(true, Ordering::Release);
    }

    fn running(&self) -> bool {
        self.scanning || self.applying
    }

    fn start(&mut self, plan: Option<Vec<Pair>>, cx: &mut Context<Self>) {
        self.cancel();
        let token = Arc::new(AtomicBool::new(false));
        self.token = token.clone();
        let root = self.root.clone();
        let hidden = self.hidden;
        self.applying = plan.is_some();
        self.scanning = !self.applying;
        self.progress = Progress::default();
        if self.applying {
            self.progress.phase = Phase::Verifying;
        }
        self.review = None;
        self.groups.clear();
        self.index = 0;
        self.summary = Summary::default();
        self.group_scroll = UniformListScrollHandle::new();
        self.file_scroll = UniformListScrollHandle::new();
        let (sender, receiver) = async_channel::bounded(2);
        let cancel = token.clone();
        cx.background_executor()
            .spawn(async move {
                let report = |p| {
                    let _ = sender.force_send(Update::Progress(p));
                };
                let result = if let Some(pairs) = plan {
                    Update::Applied(Box::new(engine::recycle(pairs, cancel, report)))
                } else {
                    Update::Scanned(engine::scan(&root, hidden, &cancel, report))
                };
                let _ = sender.send(result).await;
            })
            .detach();
        cx.spawn(async move |entity, cx| {
            while let Ok(update) = receiver.recv().await {
                let more = entity.update(cx, |view, cx| {
                    if !Arc::ptr_eq(&view.token, &token) {
                        return false;
                    }
                    match update {
                        Update::Progress(p) => view.progress = p,
                        Update::Scanned(result) => {
                            view.scanning = false;
                            if token.load(Ordering::Acquire) {
                                view.message = Some((common::STOPPED.get().into(), false));
                            } else {
                                match result {
                                    Ok((groups, progress)) => {
                                        view.groups = groups.into_iter().map(Set::new).collect();
                                        view.progress = progress;
                                        for set in &view.groups {
                                            view.summary.extra = view
                                                .summary
                                                .extra
                                                .saturating_add(set.group.extra());
                                            view.summary.copies += set.group.items.len() - 1;
                                        }
                                        view.groups_active = view.groups.len() > 1;
                                    }
                                    Err(error) => view.message = Some((error.to_string(), true)),
                                }
                            }
                        }
                        Update::Applied(result) => {
                            view.applying = false;
                            let cancelled = token.load(Ordering::Acquire);
                            view.message = Some(match *result {
                                Ok((snapshot, batch)) => {
                                    let n = snapshot.published_items;
                                    if n > 0 {
                                        cx.emit(DuplicateEvent::Changed(RefCell::new(batch)));
                                    }
                                    let no_undo = n > 0 && !snapshot.can_undo;
                                    let mut moved = tr::moved(&n);
                                    if no_undo {
                                        moved.push_str("   ·   ");
                                        moved.push_str(tr::NO_UNDO.get());
                                    }
                                    if let Some(error) = snapshot.errors.first() {
                                        (format!("{moved}   ·   {error}"), true)
                                    } else if cancelled || snapshot.cancelled {
                                        (
                                            format!("{}   ·   {moved}", common::STOPPED.get()),
                                            no_undo,
                                        )
                                    } else {
                                        (moved, no_undo)
                                    }
                                }
                                Err(_) if cancelled => (common::STOPPED.get().into(), false),
                                Err(error) => (error.to_string(), true),
                            });
                            if !cancelled {
                                view.start(None, cx);
                            }
                        }
                    }
                    cx.notify();
                    true
                });
                if !matches!(more, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        if self.applying {
            self.cancel();
        } else if self.review.is_some() {
            self.review = None;
        } else if self.scanning && !self.token.load(Ordering::Acquire) {
            self.cancel();
        } else {
            cx.emit(DuplicateEvent::Close);
        }
        cx.notify();
    }

    fn current(&self) -> Option<&Item> {
        if let Some(review) = &self.review {
            return review.rows.get(review.cursor).map(|p| &p.copy);
        }
        let group = self.groups.get(self.index)?;
        group.group.items.get(group.cursor)
    }

    fn open(&self, preview: bool, cx: &mut Context<Self>) {
        if let Some(file) = self.current() {
            if preview {
                cx.emit(DuplicateEvent::Preview(file.path.clone()));
            } else if self.review.is_none() {
                cx.emit(DuplicateEvent::Reveal(file.path.clone()));
            }
        }
    }

    fn reload(&mut self, toggle: bool, cx: &mut Context<Self>) {
        if self.applying || self.review.is_some() {
            return;
        }
        self.message = None;
        self.hidden ^= toggle;
        self.start(None, cx);
    }

    fn select_group(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.groups.len() {
            return;
        }
        self.index = index;
        self.groups_active = true;
        self.file_scroll
            .scroll_to_item(self.groups[index].cursor, ScrollStrategy::Center);
        cx.notify();
    }

    fn focus_groups(&mut self, focus: bool, cx: &mut Context<Self>) {
        if self.review.is_none() {
            self.groups_active = focus;
            cx.notify();
        }
    }

    fn navigate(&mut self, delta: isize, cx: &mut Context<Self>) {
        let step = |i: usize, n: usize| i.saturating_add_signed(delta).min(n.saturating_sub(1));
        if let Some(review) = &mut self.review {
            review.cursor = step(review.cursor, review.rows.len());
            review
                .scroll
                .scroll_to_item(review.cursor, ScrollStrategy::Center);
        } else if self.groups_active {
            let i = step(self.index, self.groups.len());
            self.select_group(i, cx);
            self.group_scroll
                .scroll_to_item(self.index, ScrollStrategy::Center);
        } else if let Some(set) = self.groups.get_mut(self.index) {
            set.cursor = step(set.cursor, set.group.items.len());
            self.file_scroll
                .scroll_to_item(set.cursor, ScrollStrategy::Center);
        }
        cx.notify();
    }

    fn mark(&mut self, keep: bool, cx: &mut Context<Self>) {
        if self.review.is_some() {
            return;
        }
        let Some(set) = self.groups.get_mut(self.index) else {
            return;
        };
        self.groups_active = false;
        self.message = None;
        let i = set.cursor;
        if keep {
            if set.marked[i] {
                self.summary.count -= 1;
                self.summary.bytes = self.summary.bytes.saturating_sub(set.group.size);
            }
            set.keep();
        } else if set.toggle(i) {
            if set.marked[i] {
                self.summary.count += 1;
                self.summary.bytes = self.summary.bytes.saturating_add(set.group.size);
            } else {
                self.summary.count -= 1;
                self.summary.bytes = self.summary.bytes.saturating_sub(set.group.size);
            }
            self.navigate(1, cx);
        } else {
            self.message = Some((tr::CHOOSE.get().into(), false));
        }
        cx.notify();
    }

    fn select_all(&mut self, cx: &mut Context<Self>) {
        if self.review.is_some() || self.groups.is_empty() {
            return;
        }
        self.message = None;
        let select = self.summary.count != self.summary.copies;
        for set in &mut self.groups {
            set.mark_all(select);
        }
        self.summary.count = if select { self.summary.copies } else { 0 };
        self.summary.bytes = if select { self.summary.extra } else { 0 };
        cx.notify();
    }

    fn review(&mut self, apply: bool, cx: &mut Context<Self>) {
        if self.running() || self.summary.count == 0 {
            return;
        }
        if self.summary.count > MAX_ACTIONS {
            self.message = Some((tr::too_many(&MAX_ACTIONS), true));
            cx.notify();
            return;
        }
        if self.review.is_some() {
            if apply && let Some(review) = self.review.take() {
                self.message = None;
                self.start(Some(review.rows), cx);
            }
            return;
        }
        let mut review = ReviewList::default();
        for set in &self.groups {
            set.plan(&mut review.rows);
        }
        self.review = Some(review);
        self.message = None;
        cx.notify();
    }
}
