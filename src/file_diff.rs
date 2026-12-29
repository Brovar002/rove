//! Keyboard-first two-file comparison. The panel owns its focus and one
//! immutable snapshot pair. Only a separate confirmation starts a write.
mod engine;
#[cfg(test)]
mod tests;
mod view;

use crate::{app::Tab, tr::file_diff as text};
use engine::{Endpoint, Model};
use gpui::{prelude::*, *};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

const ROW: f32 = 23.;

#[derive(Clone, PartialEq, Action)]
#[action(namespace=rove_file_diff,no_json)]
struct DiffKey(&'static str);

pub(crate) fn init(cx: &mut App) {
    for key in [
        "escape",
        "cmd-w",
        "cmd-r",
        "cmd-z",
        "cmd-enter",
        "alt-left",
        "alt-right",
        "up",
        "down",
        "left",
        "right",
        "home",
        "end",
        "pageup",
        "pagedown",
    ] {
        cx.bind_keys([KeyBinding::new(
            &crate::keymap::binding(key),
            DiffKey(key),
            Some("RoveFileDiff"),
        )]);
    }
}

pub(crate) enum DiffEvent {
    Close,
    Saved,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Reading,
    Ready,
    Saving,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Pending {
    target: usize,
    undo: bool,
    change: usize,
}

pub(crate) struct FileDiff {
    pub focus_handle: FocusHandle,
    pair: [Endpoint; 2],
    model: Option<Arc<Model>>,
    phase: Phase,
    selected: usize,
    review: Option<Pending>,
    scroll: UniformListScrollHandle,
    offset: usize,
    follow_change: bool,
    issue: Option<String>,
    just_saved: bool,
    cancel: Arc<AtomicBool>,
}

impl EventEmitter<DiffEvent> for FileDiff {}
impl Focusable for FileDiff {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}
impl Drop for FileDiff {
    fn drop(&mut self) {
        self.cancel();
    }
}

impl FileDiff {
    pub(crate) fn open(left: &Tab, right: &Tab, cx: &mut App) -> Result<Entity<Self>, String> {
        let pair = Endpoint::pair(left, right)?;
        Ok(cx.new(|cx| {
            let mut view = Self {
                focus_handle: cx.focus_handle(),
                pair,
                model: None,
                selected: 0,
                phase: Phase::Reading,
                review: None,
                scroll: UniformListScrollHandle::new(),
                issue: None,
                just_saved: false,
                offset: 0,
                follow_change: false,
                cancel: Default::default(),
            };
            view.load(true, cx);
            view
        }))
    }

    pub(crate) fn busy(&self) -> bool {
        self.phase == Phase::Saving
    }

    pub(crate) fn cancel(&self) {
        self.cancel.store(true, Ordering::Release);
    }

    pub(crate) fn request_close(&mut self, cx: &mut Context<Self>) {
        if !self.busy() {
            self.cancel();
            cx.emit(DiffEvent::Close);
        }
    }

    fn load(&mut self, initial: bool, cx: &mut Context<Self>) {
        if self.busy() || self.review.is_some() || (!initial && self.phase == Phase::Reading) {
            return;
        }
        self.cancel();
        self.cancel = Default::default();
        let anchor = self
            .model
            .as_ref()
            .and_then(|m| m.diff.changes.get(self.selected))
            .map_or(0, |change| change.start);
        self.phase = Phase::Reading;
        self.issue = None;
        self.just_saved = false;
        self.model = None;
        self.offset = 0;
        self.selected = 0;
        self.scroll = UniformListScrollHandle::new();
        let pair = self.pair.clone();
        let cancel = self.cancel.clone();
        let worker = cancel.clone();
        let task = cx
            .background_executor()
            .spawn(async move { Model::load(&pair, initial, &worker) });
        cx.spawn(async move |entity, cx| {
            let outcome = task.await;
            let _ = entity.update(cx, |this, cx| {
                if !Arc::ptr_eq(&cancel, &this.cancel) || cancel.load(Ordering::Acquire) {
                    return;
                }
                this.phase = Phase::Ready;
                match outcome {
                    Ok(model) => {
                        this.selected = model.diff.nearest(anchor);
                        this.model = Some(Arc::new(model));
                        this.reveal();
                    }
                    Err(error) => this.issue = Some(error.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn reveal(&mut self) {
        if let Some(model) = &self.model {
            let undo = self.review.filter(|p| p.undo).and(model.undo.as_ref());
            self.follow_change = undo.is_none();
            let at = undo.map_or_else(
                || model.diff.changes.get(self.selected).map_or(0, |h| h.start),
                |u| u.row,
            );
            self.scroll
                .scroll_to_item_strict(at.saturating_sub(3), ScrollStrategy::Top);
        }
    }

    fn select(&mut self, index: usize, reveal: bool, cx: &mut Context<Self>) {
        if self.phase != Phase::Ready || self.review.is_some() {
            return;
        }
        if let Some(data) = &self.model
            && index < data.diff.changes.len()
        {
            self.selected = index;
            self.just_saved = false;
            if reveal {
                self.reveal();
            }
            cx.notify();
        }
    }

    fn step(&mut self, by: isize, cx: &mut Context<Self>) {
        let Some(model) = &self.model else {
            return;
        };
        let count = model.diff.changes.len();
        if count > 0 {
            let next = if by == isize::MIN {
                0
            } else if by == isize::MAX {
                count - 1
            } else {
                (self.selected as isize + by).rem_euclid(count as isize) as usize
            };
            self.select(next, true, cx);
        }
    }

    fn page(&mut self, down: bool, window: &Window) {
        let Some(model) = &self.model else {
            return;
        };
        let page = ((f32::from(window.viewport_size().height) - 160.) / ROW).max(1.) as usize;
        let first = {
            let s = self.scroll.0.borrow();
            s.deferred_scroll_to_item
                .as_ref()
                .map(|pos| pos.item_index)
                .unwrap_or_else(|| (-f32::from(s.base_handle.offset().y) / ROW).round() as usize)
        };
        let row = if down {
            first.saturating_add(page)
        } else {
            first.saturating_sub(page)
        }
        .min(model.diff.rows.len().saturating_sub(1));
        self.scroll.scroll_to_item_strict(row, ScrollStrategy::Top);
        if let Some(index) = model
            .diff
            .rows
            .iter()
            .skip(row)
            .take(page)
            .find_map(|r| r.change)
        {
            self.selected = index;
        }
    }

    fn propose(&mut self, target: usize, undo: bool, cx: &mut Context<Self>) {
        if self.busy() || self.review.is_some() || self.issue.is_some() {
            return;
        }
        let Some(model) = &self.model else {
            return;
        };
        if !model.docs[target].writable() {
            return;
        }
        if undo {
            if model.undo.as_ref().is_none_or(|u| u.target != target) {
                return;
            }
        } else if self.selected >= model.diff.changes.len() {
            return;
        }
        self.review = Some(Pending {
            target,
            undo,
            change: self.selected,
        });
        self.reveal();
        cx.notify();
    }

    fn dismiss_review(&mut self) {
        if self.review.take().is_some_and(|p| p.undo) {
            self.reveal();
        }
    }

    fn undo(&mut self, cx: &mut Context<Self>) {
        if let Some(undo) = self.model.as_ref().and_then(|m| m.undo.as_ref()) {
            self.propose(undo.target, true, cx);
        }
    }

    fn apply(&mut self, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        let (Some(model), Some(pending)) = (self.model.clone(), self.review.take()) else {
            return;
        };
        let undo_row = model.undo.as_ref().map_or(0, |u| u.row);
        self.phase = Phase::Saving;
        let pair = self.pair.clone();
        let cancel = self.cancel.clone();
        let task = cx.background_executor().spawn(async move {
            model.apply(&pair, pending.change, pending.target, pending.undo, &cancel)
        });
        cx.spawn(async move |entity, cx| {
            let result = task.await;
            let _ = entity.update(cx, |this, cx| {
                this.phase = Phase::Ready;
                match result {
                    Ok(data) => {
                        this.selected = if pending.undo {
                            data.diff.nearest(undo_row)
                        } else {
                            pending
                                .change
                                .min(data.diff.changes.len().saturating_sub(1))
                        };
                        this.model = Some(Arc::new(data));
                        this.offset = 0;
                        this.just_saved = true;
                        this.reveal();
                        cx.emit(DiffEvent::Saved);
                    }
                    Err(error) => {
                        // Both snapshots may be stale. Require a deliberate
                        // reload before permitting another write.
                        this.issue = Some(error.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn key(&mut self, key: &DiffKey, w: &mut Window, cx: &mut Context<Self>) {
        w.prevent_default();
        cx.stop_propagation();
        if self.busy() {
            return;
        }
        if self.review.is_some() {
            match key.0 {
                "escape" | "cmd-w" => self.dismiss_review(),
                "cmd-enter" => self.apply(cx),
                _ => {}
            }
        } else {
            match key.0 {
                "escape" | "cmd-w" => self.request_close(cx),
                "cmd-r" => self.load(false, cx),
                "cmd-z" => self.undo(cx),
                "alt-left" | "alt-right" => {
                    self.propose(usize::from(key.0 == "alt-right"), false, cx)
                }
                "up" => self.step(-1, cx),
                "down" => self.step(1, cx),
                "pageup" | "pagedown" => self.page(key.0 == "pagedown", w),
                "home" => self.step(isize::MIN, cx),
                "end" => self.step(isize::MAX, cx),
                "left" => self.offset = self.offset.saturating_sub(12),
                "right" => self.offset = (self.offset + 12).min(self.max_offset(w)),
                _ => {}
            }
        }
        cx.notify();
    }
}

// Return a deferred check so the benchmark can time loading both files and
// aligning their rows while keeping validation and disposal outside the timer.
#[cfg(test)]
pub(crate) fn benchmark_load(left: &Tab, right: &Tab) -> impl FnOnce() -> (usize, usize) {
    let pair = Endpoint::pair(left, right).unwrap();
    let model = Model::load(&pair, true, &AtomicBool::new(false)).unwrap();
    move || {
        let model = std::hint::black_box(&model);
        (model.diff.rows.len(), model.diff.changes.len())
    }
}
