use super::sync::{self, Kind, Plan};
use super::*;
use std::time::{Duration, Instant};

#[derive(Default)]
struct Totals {
    copies: usize,
    replacements: usize,
    folders: usize,
    bytes: u64,
}

impl Totals {
    fn count(&self) -> usize {
        self.copies + self.replacements + self.folders
    }
}

pub(super) struct SyncView {
    plan: Arc<Plan>,
    marks: Vec<bool>,
    confirming: bool,
    reverse_selection: Option<(Vec<bool>, usize)>,
    totals: Totals,
    cursor: usize,
    scroll: UniformListScrollHandle,
    progress: Option<sync::Progress>,
    cancel: Arc<AtomicBool>,
}

impl SyncView {
    fn new(plan: Plan, previous: Option<Self>) -> Self {
        let mut previous = previous.filter(|old| old.plan.source != plan.source);
        let (marks, cursor) = previous
            .as_mut()
            .and_then(|old| old.reverse_selection.take())
            .filter(|(marks, _)| marks.len() == plan.items.len())
            .unwrap_or_else(|| (plan.initial_marks(), 0));
        let mut view = Self {
            marks,
            confirming: false,
            reverse_selection: previous.map(|old| (old.marks, old.cursor)),
            plan: Arc::new(plan),
            totals: Totals::default(),
            cursor,
            scroll: UniformListScrollHandle::new(),
            progress: None,
            cancel: Arc::new(AtomicBool::new(false)),
        };
        if cursor != 0 {
            view.navigate(0);
        }
        view.count();
        view
    }
    fn count(&mut self) {
        let mut totals = Totals::default();
        for (item, _) in self
            .plan
            .items
            .iter()
            .zip(&self.marks)
            .filter(|(_, mark)| **mark)
        {
            match item.kind {
                Kind::Directory => {
                    totals.folders += 1;
                    continue;
                }
                Kind::Copy => totals.copies += 1,
                Kind::Replace => totals.replacements += 1,
            }
            totals.bytes = totals.bytes.saturating_add(item.source.size);
        }
        self.totals = totals;
    }
    fn navigate(&mut self, delta: isize) {
        self.cursor = self
            .cursor
            .saturating_add_signed(delta)
            .min(self.plan.items.len().saturating_sub(1));
        self.scroll
            .scroll_to_item(self.cursor, ScrollStrategy::Center);
    }
    fn toggle(&mut self, index: usize) {
        if self.progress.is_some() || index >= self.marks.len() {
            return;
        }
        self.cursor = index;
        self.plan.toggle(index, &mut self.marks);
        self.count();
    }
}

// A second Tab can arrive while a large reverse plan is still being built.
// Always toggle the requested direction, even before the next paint.
pub(super) fn requested_source(
    key: &str,
    current: usize,
    preparing: Option<usize>,
) -> Option<usize> {
    match key {
        "left" => Some(1),
        "right" => Some(0),
        "tab" | "shift-tab" => Some(1 - preparing.unwrap_or(current)),
        _ => None,
    }
}

impl FolderCompare {
    pub fn is_applying(&self) -> bool {
        self.sync
            .as_ref()
            .is_some_and(|sync| sync.progress.is_some())
    }

    pub fn cancel_sync(&self) {
        if let Some(sync) = &self.sync
            && sync.progress.is_some()
        {
            sync.cancel.store(true, Ordering::Release);
        }
    }

    pub(super) fn open_sync(&mut self, source: usize, cx: &mut Context<Self>) {
        if self.is_applying() {
            return;
        }
        if self.phase == Phase::Running {
            self.pending_sync = Some(source);
            cx.notify();
            return;
        }
        if self.phase != Phase::Finished {
            self.notice = Some((
                crate::tr::compare::COMPLETE_SCAN_REQUIRED.get().into(),
                true,
            ));
            cx.notify();
            return;
        }
        self.diff = None;
        self.notice = None;
        self.preparing = Some(source);
        let roots = self.roots.clone();
        let stamps = self.progress.roots;
        let rows = self.rows.clone();
        let worker = rows.clone();
        let build = cx
            .background_executor()
            .spawn(async move { Plan::new(roots, stamps, &worker, source) });
        cx.spawn(async move |entity, cx| {
            let result = build.await;
            let _ = entity.update(cx, |view, cx| {
                if !Arc::ptr_eq(&view.rows, &rows) || view.preparing != Some(source) {
                    return;
                }
                view.preparing = None;
                match result {
                    Ok(data) => view.sync = Some(SyncView::new(data, view.sync.take())),
                    Err(error) => {
                        view.sync = None;
                        view.notice = Some((error, true));
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn apply_sync(&mut self, cx: &mut Context<Self>) {
        let Some(sync) = &mut self.sync else {
            return;
        };
        if sync.progress.is_some()
            || sync.totals.count() == 0
            || self.preparing.is_some()
            || self.phase != Phase::Finished
        {
            return;
        }
        if !sync.confirming {
            sync.confirming = true;
            cx.notify();
            return;
        }
        sync.confirming = false;
        sync.progress = Some(sync::Progress::default());
        let marks = sync.marks.clone();
        let plan = sync.plan.clone();
        let cancel = sync.cancel.clone();
        let (sender, receiver) = async_channel::bounded(2);
        let job = cx.background_executor().spawn(async move {
            let mut last = Instant::now();
            let mut publishing = false;
            sync::apply(&plan, &marks, &cancel, |progress| {
                if publishing != progress.publishing || last.elapsed() >= Duration::from_millis(70)
                {
                    let _ = sender.try_send(progress);
                    last = Instant::now();
                    publishing = progress.publishing;
                }
            })
        });
        cx.spawn(async move |entity, cx| {
            while let Ok(progress) = receiver.recv().await {
                let _ = entity.update(cx, |view, cx| {
                    if let Some(sync) = &mut view.sync {
                        sync.progress = Some(progress);
                        cx.notify();
                    }
                });
            }
            let result = job.await;
            let _ = entity.update(cx, |view, cx| {
                view.sync = None;
                view.refresh(cx);
                view.notice = Some(match result {
                    Ok(report) => {
                        let backup = report
                            .backup
                            .map(|p| crate::tr::compare::previous_versions(&p.display()))
                            .unwrap_or_default();
                        (
                            crate::tr::compare::ItemsSynced {
                                backup: &backup,
                                count: &report.count,
                            }
                            .render(),
                            false,
                        )
                    }
                    Err(error) => (error, true),
                });
                cx.emit(CompareEvent::Synced);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn sync_key(&mut self, key: &str, page: isize, cx: &mut Context<Self>) {
        let Some(sync) = &mut self.sync else {
            return;
        };
        if sync.progress.is_some() {
            if matches!(key, "ctrl-c" | "escape" | "cmd-w") {
                self.cancel_sync();
                cx.notify();
            }
            return;
        }
        if sync.confirming {
            match key {
                "escape" | "cmd-w" => sync.confirming = false,
                "enter" => self.apply_sync(cx),
                _ => return,
            }
            cx.notify();
            return;
        }
        if let Some(source) = requested_source(key, sync.plan.source, self.preparing) {
            if source == sync.plan.source {
                self.preparing = None;
            } else if self.preparing != Some(source) {
                self.open_sync(source, cx);
            }
            cx.notify();
            return;
        }
        if self.preparing.is_some() && !matches!(key, "escape" | "cmd-w") {
            return;
        }
        match key {
            "escape" | "cmd-w" => {
                self.sync = None;
                self.preparing = None;
            }
            "ctrl-c" => {}
            "cmd-enter" => self.apply_sync(cx),
            "cmd-r" => {
                self.pending_sync = Some(sync.plan.source);
                self.refresh(cx);
            }
            "space" | "enter" => sync.toggle(sync.cursor),
            "cmd-a" => {
                let mark = sync.totals.count() != sync.marks.len();
                sync.marks.fill(mark);
                sync.count();
            }
            "up" => sync.navigate(-1),
            "down" => sync.navigate(1),
            "pageup" => sync.navigate(-page),
            "pagedown" => sync.navigate(page),
            "home" => sync.navigate(isize::MIN),
            "end" => sync.navigate(isize::MAX),
            _ => {}
        }
        cx.notify();
    }

    fn sync_row(&self, index: usize, cx: &Context<Self>) -> impl IntoElement + use<> {
        let sync = self.sync.as_ref().unwrap();
        let item = &sync.plan.items[index];
        let (label, tone) = match item.kind {
            Kind::Directory => (crate::tr::compare::NEW_FOLDER.get(), ACCENT),
            Kind::Copy => (crate::tr::common::COPY.get(), GREEN),
            Kind::Replace => (crate::tr::common::REPLACE.get(), GOLD),
        };
        let current = sync.cursor == index;
        let marked = sync.marks[index];
        let mut path = item.path.to_string_lossy().replace(['\n', '\r', '\t'], " ");
        if item.kind == Kind::Directory {
            path.push('/');
        }
        let mut sizes = [String::from("—"), String::from("—")];
        sizes[sync.plan.source] = if item.kind == Kind::Directory {
            crate::tr::common::DIRECTORY_TAG.get().into()
        } else {
            human_size(item.source.size)
        };
        if let Some(old) = item.old {
            sizes[1 - sync.plan.source] = human_size(old.size);
        }
        div()
            .id(("sync-op", index))
            .h(px(ROW))
            .w_full()
            .flex()
            .items_center()
            .bg(rgb(if current { CURSOR } else { PANEL }))
            .text_color(rgb(if current { DARK } else { TEXT }))
            .when(sync.progress.is_none(), |row| {
                row.cursor_pointer()
                    .when(!current, |r| r.hover(|style| style.bg(rgb(0x1e2b35))))
            })
            .child(
                div()
                    .w(px(52.))
                    .text_center()
                    .text_color(rgb(if current { DARK } else { ACCENT }))
                    .child(if marked { "[×]" } else { "[ ]" }),
            )
            .child(
                div()
                    .w(px(132.))
                    .text_color(rgb(if current { DARK } else { tone }))
                    .child(label),
            )
            .child(div().flex_1().min_w_0().pr_2().truncate().child(path))
            .children(sizes.into_iter().map(|size| {
                div()
                    .w(px(108.))
                    .pr_3()
                    .text_right()
                    .text_color(rgb(if current { DARK } else { MUTED }))
                    .child(size)
            }))
            .on_click(cx.listener(move |view, _, window, cx| {
                view.focus_handle.focus(window);
                if view.preparing.is_none()
                    && let Some(sync) = &mut view.sync
                    && !sync.confirming
                    && sync.progress.is_none()
                {
                    sync.toggle(index);
                    cx.notify();
                }
            }))
    }

    pub(super) fn render_sync(&self, columns: usize, cx: &mut Context<Self>) -> AnyElement {
        let sync = self.sync.as_ref().unwrap();
        let applying = sync.progress.is_some();
        let busy = applying || self.preparing.is_some();
        let source = sync.plan.source;
        let totals = &sync.totals;
        let count = totals.count();
        let progress = if let Some(progress) = sync.progress {
            if sync.cancel.load(Ordering::Acquire) {
                crate::tr::compare::ROLLING_BACK.get().into()
            } else if progress.publishing {
                crate::tr::compare::Applying {
                    applied: &progress.applied,
                    count: &count,
                }
                .render()
            } else {
                crate::tr::compare::PreparationProgress {
                    bytes: &human_size(progress.bytes),
                    count: &count,
                    prepared: &progress.prepared,
                    total: &human_size(totals.bytes),
                }
                .render()
            }
        } else if busy {
            crate::tr::compare::UPDATING_PLAN.get().into()
        } else {
            crate::tr::compare::SelectionSummary {
                bytes: &human_size(totals.bytes),
                copies: &totals.copies,
                count: &count,
                folders: &totals.folders,
                replacements: &totals.replacements,
                total: &sync.plan.items.len(),
            }
            .render()
        };
        let side = |n: usize| {
            let from = n == source;
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .px_3()
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(rgb(if from { ACCENT } else { GREEN }))
                        .child(if from {
                            crate::tr::compare::FROM.get()
                        } else {
                            crate::tr::common::TO.get()
                        }),
                )
                .child(crate::workflow_ui::paths::label(
                    ("sync-root", n),
                    crate::workflow_ui::clean(&self.roots[n]),
                    columns,
                ))
        };
        // The confirmation and the plan must share the same focus handle
        // and action bindings, including Enter and Escape.
        let root = div()
            .id("rove-sync")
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
            .on_action(
                cx.listener(|view, _: &crate::app::Refresh, _, cx| view.sync_key("cmd-r", 0, cx)),
            )
            .on_action(
                cx.listener(|view, _: &crate::app::CloseTab, _, cx| view.sync_key("cmd-w", 0, cx)),
            )
            .on_action(
                cx.listener(|view, _: &crate::app::Open, _, cx| view.sync_key("enter", 0, cx)),
            );
        if sync.confirming {
            return root
                .justify_center()
                .px_4()
                .gap_3()
                .child(
                    div()
                        .text_color(rgb(GOLD))
                        .child(crate::tr::review::SYNC_REVIEW.get()),
                )
                .child(
                    div()
                        .flex()
                        .child(side(source))
                        .child("→")
                        .child(side(1 - source)),
                )
                .child(progress)
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(
                            button("sync-edit", crate::tr::review::SYNC_EDIT.get(), false)
                                .on_click(
                                    cx.listener(|view, _, _, cx| view.sync_key("escape", 0, cx)),
                                ),
                        )
                        .child(
                            button("sync-confirm", crate::tr::review::SYNC_CONFIRM.get(), true)
                                .on_click(
                                    cx.listener(|view, _, _, cx| view.sync_key("enter", 0, cx)),
                                ),
                        ),
                )
                .into_any_element();
        }
        let direction = |n: usize| {
            button(
                if n == 0 {
                    "sync-to-right"
                } else {
                    "sync-to-left"
                },
                if n == 0 {
                    crate::tr::compare::DIRECTION_RIGHT.get()
                } else {
                    crate::tr::compare::DIRECTION_LEFT.get()
                },
                source == n,
            )
            .when(busy, |v| v.opacity(0.5))
            .on_click(cx.listener(move |view, _, _, cx| {
                view.sync_key(if n == 0 { "right" } else { "left" }, 0, cx)
            }))
        };
        root.child(
            div()
                .h(px(52.))
                .pl(px(crate::platform::TITLEBAR_INSET))
                .pr_3()
                .pb_2()
                .flex_none()
                .flex()
                .items_end()
                .gap_2()
                .child(
                    div()
                        .text_size(px(14.))
                        .font_weight(FontWeight::MEDIUM)
                        .child(crate::tr::compare::SYNC_PLAN.get()),
                )
                .child(div().flex_1())
                .child(direction(0))
                .child(direction(1))
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(rgb(MUTED))
                        .child(crate::tr::compare::CHANGE_DIRECTION.get()),
                ),
        )
        .child(
            div()
                .flex_none()
                .h(px(60.))
                .flex()
                .items_center()
                .border_y_1()
                .border_color(rgb(LINE))
                .bg(rgb(PANEL))
                .child(side(0))
                .child(
                    div()
                        .text_size(px(19.))
                        .text_color(rgb(ACCENT))
                        .child(if source == 0 { "→" } else { "←" }),
                )
                .child(side(1)),
        )
        .child(
            div()
                .flex_none()
                .h(px(32.))
                .px_3()
                .flex()
                .items_center()
                .gap_3()
                .child(
                    div()
                        .text_color(rgb(MUTED))
                        .text_size(px(11.))
                        .child(if self.hidden {
                            crate::tr::compare::FULL_TREE_NOTICE.get()
                        } else {
                            crate::tr::compare::VISIBLE_TREE_NOTICE.get()
                        }),
                )
                .child(div().flex_1())
                .when(sync.plan.skipped > 0, |v| {
                    v.child(
                        div()
                            .text_size(px(11.))
                            .text_color(rgb(GOLD))
                            .child(crate::tr::compare::skipped(&sync.plan.skipped)),
                    )
                }),
        )
        .child(
            div()
                .mx(px(6.))
                .flex_1()
                .min_h_0()
                .border_1()
                .border_color(rgb(LINE))
                .bg(rgb(PANEL))
                .flex()
                .flex_col()
                .child(
                    div()
                        .flex_none()
                        .h(px(28.))
                        .flex()
                        .items_center()
                        .border_b_1()
                        .border_color(rgb(SOFT))
                        .text_color(rgb(MUTED))
                        .child(div().w(px(52.)).text_center().child("✓"))
                        .child(div().w(px(132.)).child(crate::tr::compare::ACTION.get()))
                        .child(div().flex_1().child(crate::tr::common::PATH.get()))
                        .child(
                            div()
                                .w(px(108.))
                                .text_right()
                                .pr_3()
                                .child(crate::tr::compare::LEFT.get()),
                        )
                        .child(
                            div()
                                .w(px(108.))
                                .text_right()
                                .pr_3()
                                .child(crate::tr::compare::RIGHT.get()),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .overflow_hidden()
                        .when(sync.plan.items.is_empty(), |v| {
                            v.child(
                                div()
                                    .size_full()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_color(rgb(MUTED))
                                    .child(crate::tr::compare::EMPTY_DIRECTION.get()),
                            )
                        })
                        .when(!sync.plan.items.is_empty(), |v| {
                            v.child(
                                uniform_list(
                                    "sync-operations",
                                    sync.plan.items.len(),
                                    cx.processor(|view, range: Range<usize>, _, cx| {
                                        range
                                            .map(|index| view.sync_row(index, cx))
                                            .collect::<Vec<_>>()
                                    }),
                                )
                                .size_full()
                                .track_scroll(sync.scroll.clone()),
                            )
                        }),
                ),
        )
        .child(
            div()
                .flex_none()
                .px_3()
                .pt_1()
                .text_size(px(11.))
                .text_color(rgb(MUTED))
                .child(crate::tr::compare::BACKUP_NOTICE.get()),
        )
        .child(
            div()
                .flex_none()
                .px_3()
                .pb_1()
                .text_color(rgb(ACCENT))
                .child(progress),
        )
        .child(
            div()
                .h(px(43.))
                .px_3()
                .flex_none()
                .flex()
                .gap_2()
                .items_center()
                .border_t_1()
                .border_color(rgb(LINE))
                .child(
                    button(
                        "sync-back",
                        if applying {
                            crate::tr::compare::CANCEL_HINT.get()
                        } else {
                            crate::tr::compare::BACK_TO_COMPARISON.get()
                        },
                        false,
                    )
                    .on_click(cx.listener(|view, _, _, cx| view.sync_key("escape", 0, cx))),
                )
                .when(!applying, |v| {
                    v.child(
                        button(
                            "sync-all",
                            if count == sync.plan.items.len() {
                                crate::tr::compare::DESELECT_ALL.get()
                            } else {
                                crate::tr::compare::SELECT_ALL.get()
                            },
                            false,
                        )
                        .on_click(cx.listener(|view, _, _, cx| view.sync_key("cmd-a", 0, cx))),
                    )
                })
                .child(div().flex_1())
                .when(!applying, |v| {
                    v.child(
                        div()
                            .text_size(px(11.))
                            .text_color(rgb(MUTED))
                            .child(crate::tr::compare::SELECTION_KEYS.get()),
                    )
                })
                .child(
                    button(
                        "sync-apply",
                        crate::tr::compare::APPLY.get(),
                        !busy && count > 0,
                    )
                    .when(busy || count == 0, |v| v.opacity(0.4))
                    .on_click(cx.listener(|view, _, _, cx| view.sync_key("cmd-enter", 0, cx))),
                ),
        )
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::requested_source;
    #[test]
    fn direction_keys_follow_the_latest_request() {
        for source in 0..=1 {
            let next = requested_source("tab", source, None);
            assert_eq!(next, Some(1 - source));
            assert_eq!(requested_source("tab", source, next), Some(source));
            assert_eq!(requested_source("shift-tab", source, next), Some(source));
            assert_eq!(requested_source("right", source, next), Some(0));
            assert_eq!(requested_source("left", source, next), Some(1));
            assert_eq!(requested_source("cmd-enter", source, next), None);
        }
    }
}
