//! The activity bar stays compact. F12 opens the full queue and session history.
use super::*;
use crate::operations::{OperationSnapshot, Pause, volume};
use crate::tr::transfers as text;
use crate::transfers::{Retry, Summary, Work};
use std::time::Duration;

#[derive(Clone, Copy)]
enum Action {
    Toggle,
    Cancel,
    Earlier,
    Later,
    Retry,
}

#[derive(Clone, Copy)]
enum Stage<'a> {
    Active(&'a OperationSnapshot, Duration),
    Queued(usize),
    Recent(&'a OperationSnapshot, Duration, Option<&'a Retry>),
}

struct Row<'a> {
    info: &'a Summary,
    stage: Stage<'a>,
}

impl Row<'_> {
    fn state(&self) -> (&'static str, Icon, u32) {
        match self.stage {
            Stage::Queued(_) => (text::WAITING.get(), Icon::Clock, MUTED),
            Stage::Active(s, _) if s.cancelled => (tr::remote::STOPPING.get(), Icon::Stop, GOLD),
            Stage::Active(s, _) if s.pause == Pause::Requested => {
                (text::PAUSING.get(), Icon::Pause, GOLD)
            }
            Stage::Active(s, _) if s.pause == Pause::Paused => {
                (text::PAUSED.get(), Icon::Pause, GOLD)
            }
            Stage::Active(s, _) => (s.status(), Icon::Play, ACCENT),
            Stage::Recent(s, _, _) if !s.errors.is_empty() => {
                (text::FAILED.get(), Icon::Alert, RED)
            }
            Stage::Recent(s, _, _) if s.cancelled => {
                (tr::common::CANCELLED.get(), Icon::Stop, GOLD)
            }
            // Filters can skip many nested entries while successfully
            // publishing a whole tree. Reserve "Skipped" for a true no-op.
            Stage::Recent(s, _, _) if s.skipped_items > 0 && s.published_items == 0 => {
                (tr::operations::SKIPPED.get(), Icon::Check, GOLD)
            }
            Stage::Recent(..) => (tr::common::DONE.get(), Icon::Check, GREEN),
        }
    }

    fn snapshot(&self) -> Option<&OperationSnapshot> {
        match self.stage {
            Stage::Active(s, _) | Stage::Recent(s, ..) => Some(s),
            Stage::Queued(_) => None,
        }
    }

    fn metrics(&self) -> String {
        match self.stage {
            Stage::Queued(index) => format!("#{}", index + 1),
            Stage::Active(s, _) if s.total_bytes > 0 => {
                format!("{:.0}%", super::progress::fraction(s) * 100.)
            }
            Stage::Active(_, elapsed) | Stage::Recent(_, elapsed, _) => {
                crate::kit::duration(elapsed.as_secs())
            }
        }
    }

    fn actions(&self, waiting: usize) -> Vec<(Action, &'static str, &'static str, Icon)> {
        let mut buttons = Vec::new();
        match self.stage {
            Stage::Active(s, _) if !s.cancelled && s.pause != Pause::Publishing => {
                if self.info.kind.can_pause() && s.conflict.is_none() {
                    let (label, icon) = if matches!(s.pause, Pause::Paused | Pause::Requested) {
                        (tr::agents::RESUME.get(), Icon::Play)
                    } else {
                        (tr::agents::PAUSE.get(), Icon::Pause)
                    };
                    buttons.push((Action::Toggle, label, "Space", icon));
                }
                buttons.push((Action::Cancel, tr::common::CANCEL.get(), "Del", Icon::Stop));
            }
            Stage::Queued(index) => {
                if index > 0 {
                    buttons.push((
                        Action::Earlier,
                        text::EARLIER.get(),
                        "Alt+↑",
                        Icon::ChevronUp,
                    ));
                }
                if index + 1 < waiting {
                    buttons.push((Action::Later, text::LATER.get(), "Alt+↓", Icon::Down));
                }
                buttons.push((Action::Cancel, text::REMOVE.get(), "Del", Icon::Close));
            }
            Stage::Recent(_, _, Some(retry)) => {
                let label = if matches!(retry, Retry::Review { .. }) {
                    text::REVIEW.get()
                } else {
                    tr::common::RETRY.get()
                };
                buttons.push((Action::Retry, label, "↵", Icon::Refresh));
            }
            _ => {}
        }
        buttons
    }
}

impl Rove {
    fn transfer_count(&self) -> usize {
        usize::from(self.transfers.active.is_some())
            + self.operation_queue.len()
            + self.transfers.recent.len()
    }
    fn transfer_row(&self, mut i: usize) -> Option<Row<'_>> {
        if let Some(active) = &self.transfers.active {
            if i == 0 {
                return Some(Row {
                    info: &active.summary,
                    stage: Stage::Active(self.operation_snapshot.as_ref()?, active.elapsed()),
                });
            }
            i -= 1;
        }
        if let Some(queued) = self.operation_queue.get(i) {
            return Some(Row {
                info: &queued.summary,
                stage: Stage::Queued(i),
            });
        }
        let record = self.transfers.recent.get(i - self.operation_queue.len())?;
        Some(Row {
            info: &record.summary,
            stage: Stage::Recent(&record.snapshot, record.elapsed, record.retry.as_ref()),
        })
    }

    fn transfer_index(&self) -> usize {
        let Some(id) = self.transfers.selected else {
            return 0;
        };
        (0..self.transfer_count())
            .find(|&i| self.transfer_row(i).is_some_and(|r| r.info.id == id))
            .unwrap_or(0)
    }

    pub(crate) fn open_transfers(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.overlay_open() {
            return;
        }
        let focus = cx.focus_handle();
        focus.focus(w);
        self.transfers.focus = Some(focus);
        self.select_transfer(0, cx);
    }

    pub(crate) fn close_transfers(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.transfers.focus = None;
        self.transfers.selected = None;
        self.restore_list_focus(w, cx);
        cx.notify();
    }

    fn select_transfer(&mut self, index: usize, cx: &mut Context<Self>) {
        let index = index.min(self.transfer_count().saturating_sub(1));
        self.transfers.selected = self.transfer_row(index).map(|row| row.info.id);
        self.transfers
            .scroll
            .scroll_to_item(index, ScrollStrategy::Center);
        cx.notify();
    }

    fn transfer_key(&mut self, event: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        if self.has_conflict() {
            return;
        }
        let key = &event.keystroke;
        let index = self.transfer_index();
        let action = match key.key.as_str() {
            "escape" | "f12" => return self.close_transfers(w, cx),
            "up" if key.modifiers.alt => Action::Earlier,
            "down" if key.modifiers.alt => Action::Later,
            "up" => return self.select_transfer(index.saturating_sub(1), cx),
            "down" => return self.select_transfer(index + 1, cx),
            "home" => return self.select_transfer(0, cx),
            "end" => return self.select_transfer(usize::MAX, cx),
            "space" => Action::Toggle,
            "delete" | "backspace" => Action::Cancel,
            "enter" => Action::Retry,
            _ => return,
        };
        if !event.is_held
            && let Some(row) = self.transfer_row(index)
        {
            self.act_on_transfer(row.info.id, action, w, cx)
        }
    }

    fn act_on_transfer(&mut self, id: u64, action: Action, w: &mut Window, cx: &mut Context<Self>) {
        if self.has_conflict() {
            return;
        }
        let Some(index) = (0..self.transfer_count())
            .find(|&i| self.transfer_row(i).is_some_and(|r| r.info.id == id))
        else {
            return;
        };
        let Some(row) = self.transfer_row(index) else {
            return;
        };
        match (row.stage, action) {
            (Stage::Active(s, _), Action::Toggle) if row.info.kind.can_pause() && !s.cancelled => {
                if let Some(job) = &self.operation_job {
                    job.toggle_pause();
                }
            }
            (Stage::Active(s, _), Action::Cancel)
                if !s.cancelled && s.pause != Pause::Publishing =>
            {
                self.cancel_operation(cx)
            }
            (Stage::Queued(i), Action::Cancel) => {
                self.operation_queue.remove(i);
                self.select_transfer(index, cx);
            }
            (Stage::Queued(i), Action::Earlier) if i > 0 => {
                self.operation_queue.swap(i, i - 1);
                self.select_transfer(index - 1, cx);
            }
            (Stage::Queued(i), Action::Later) if i + 1 < self.operation_queue.len() => {
                self.operation_queue.swap(i, i + 1);
                self.select_transfer(index + 1, cx);
            }
            (Stage::Recent(_, _, Some(retry)), Action::Retry) => {
                let retry = retry.clone();
                self.close_transfers(w, cx);
                self.retry_operation(retry, w, cx);
            }
            _ => {}
        }
        cx.notify();
    }

    fn retry_operation(&mut self, retry: Retry, w: &mut Window, cx: &mut Context<Self>) {
        let (authority, local, remote) = match &retry {
            Retry::Relay(plan) => {
                if let Some(pane) = (0..2).find(|&side| self.relay_sessions(side, plan).is_some()) {
                    self.review_relay(pane, plan.clone(), w, cx);
                } else {
                    self.status = Some(text::REOPEN.get().into());
                }
                return;
            }
            Retry::Local(..) => {
                let Retry::Local(request, expected, options) = retry else {
                    unreachable!()
                };
                self.enqueue(
                    Work::Local(crate::everyday::QueuedOperation {
                        expected: Some(volume::Expected::Listed(expected)),
                        options,
                        request,
                        cut: None,
                    }),
                    cx,
                );
                return;
            }
            Retry::Transfer(copy) => (&copy.authority, &copy.local, &copy.remote),
            Retry::Review {
                authority,
                local,
                remote,
                ..
            } => (authority, local, remote),
        };
        let Some(pane) = (0..2).find(|&i| {
            let other = self.panes[1 - i].tab();
            self.panes[i].tab().remote.as_ref().is_some_and(|r| {
                &r.authority == authority && &r.directory == remote && r.client().is_connected()
                    && r.issue.is_none()
                    && !matches!(&retry,Retry::Transfer(copy) if copy.login!=r.login || Some(copy.local_id)!=other.directory_id || !other.is_folder())
            }) && other.remote.is_none()
                && other.archive.is_none()
                && &other.path == local
        }) else {
            self.status = Some(text::REOPEN.get().into());
            return;
        };
        match retry {
            Retry::Transfer(copy) => self.review_transfer(pane, copy, w, cx),
            Retry::Review { upload, .. } => {
                self.active = if upload { 1 - pane } else { pane };
                self.open_compare(true, w, cx);
            }
            Retry::Local(..) | Retry::Relay(_) => unreachable!(),
        }
    }

    fn transfer_line(
        &self,
        index: usize,
        selected: Option<u64>,
        cx: &Context<Self>,
    ) -> Option<Stateful<Div>> {
        let row = self.transfer_row(index)?;
        let id = row.info.id;
        let current = selected == Some(id);
        let (state, symbol, tone) = row.state();
        let path = if row.info.source.is_empty() {
            &row.info.target
        } else {
            &row.info.source
        };
        let name = path
            .rsplit('/')
            .find(|s| !s.is_empty())
            .unwrap_or(path)
            .to_owned();
        let count = row.info.count;
        let stripe = matches!(row.stage, Stage::Active(..));
        Some(
            div()
                .id(("transfer-line", id))
                .h(px(38.))
                .w_full()
                .flex()
                .gap_3()
                .items_center()
                .pr_4()
                .cursor_pointer()
                .bg(rgb(if current { ACTIVE_ROW } else { PANEL }))
                .hover(move |v| v.bg(rgb(if current { ACTIVE_ROW } else { SOFT })))
                .child(
                    div()
                        .w(px(2.))
                        .h_full()
                        .bg(rgb(if current { ACCENT } else { PANEL })),
                )
                .child(glyph(symbol, tone))
                .child(
                    div()
                        .w(px(142.))
                        .flex_none()
                        .truncate()
                        .text_color(rgb(if stripe { ACCENT } else { TEXT }))
                        .child(row.info.kind.label()),
                )
                .child(div().min_w_0().flex_1().truncate().child(name))
                .when(count > 1, |v| {
                    v.child(
                        div()
                            .text_size(px(11.))
                            .text_color(rgb(MUTED))
                            .child(format!("×{count}")),
                    )
                })
                .child(div().text_size(px(11.)).text_color(rgb(tone)).child(state))
                .child(
                    div()
                        .w(px(65.))
                        .text_right()
                        .text_color(rgb(DETAIL))
                        .child(row.metrics()),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.transfers.selected = Some(id);
                    cx.notify();
                })),
        )
    }

    pub(crate) fn transfer_panel(&self, w: &Window, cx: &Context<Self>) -> AnyElement {
        let count = self.transfer_count();
        let selected = self.transfer_row(self.transfer_index());
        let id = selected.as_ref().map(|r| r.info.id);
        let queued = self.operation_queue.len();
        let recent = self.transfers.recent.len();
        let focus = self.transfers.focus.as_ref().unwrap();
        let height = (f32::from(w.viewport_size().height) - 160.).clamp(335., 536.);
        let list_h = (count.clamp(1, 7) as f32 * 38.).min(height - 230.);
        let mut content = div()
            .flex()
            .flex_col()
            .w(px(786.))
            .max_w_full()
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(LINE))
            .rounded(px(3.))
            .shadow_lg()
            .child(
                div()
                    .h(px(46.))
                    .px_4()
                    .bg(rgb(BASE))
                    .border_b_1()
                    .border_color(rgb(LINE))
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(glyph(Icon::Clock, ACCENT))
                    .child(
                        div()
                            .text_size(px(14.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(text::TITLE.get()),
                    )
                    .when(queued > 0, |v| {
                        v.child(
                            div()
                                .text_color(rgb(ACCENT))
                                .child(tr::workflow::queued(&queued)),
                        )
                    })
                    .child(div().flex_1())
                    .when(queued > 0, |v| {
                        v.child(
                            button("clear-queued", Tone::Quiet)
                                .child(glyph(Icon::Stop, MUTED))
                                .child(text::CLEAR_WAITING.get())
                                .tooltip(|_, cx| {
                                    cx.new(|_| Tip(tr::workflow::CLEAR_QUEUE.get().into()))
                                        .into()
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.operation_queue.clear();
                                    this.select_transfer(0, cx);
                                })),
                        )
                    })
                    .when(recent > 0, |v| {
                        v.child(
                            button("forget-recent", Tone::Quiet)
                                .child(text::CLEAR.get())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.transfers.recent.clear();
                                    if this.operation_job.is_none() {
                                        this.operation_snapshot = None;
                                        this.operation_errors.clear();
                                    }
                                    this.select_transfer(0, cx);
                                })),
                        )
                    })
                    .child(
                        button("close-transfers", Tone::Quiet)
                            .child(key("Esc"))
                            .on_click(cx.listener(|this, _, w, cx| this.close_transfers(w, cx))),
                    ),
            );
        if let Some(row) = selected {
            let item = row.info.id;
            let info = row.info;
            content = content
                .child(
                    uniform_list(
                        "transfer-list",
                        count,
                        cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                            range
                                .filter_map(|index| this.transfer_line(index, id, cx))
                                .collect::<Vec<_>>()
                        }),
                    )
                    .track_scroll(self.transfers.scroll.clone())
                    .h(px(list_h)),
                )
                .when(matches!(row.stage, Stage::Active(..)), |el| {
                    let s = row.snapshot().unwrap();
                    let color = if s.pause == Pause::Paused {
                        GOLD
                    } else {
                        ACCENT
                    };
                    el.child(
                        div().h(px(2.)).bg(rgb(SOFT)).child(
                            div()
                                .h_full()
                                .bg(rgb(color))
                                .w(relative(super::progress::fraction(s))),
                        ),
                    )
                })
                .child(div().h(px(1.)).bg(rgb(LINE)))
                .child(
                    div()
                        .id("transfer-details")
                        .max_h(px(121.))
                        .overflow_y_scroll()
                        .bg(rgb(BASE))
                        .px_4()
                        .py_2()
                        .when(!info.source.is_empty(), |el| {
                            el.child(detail(tr::common::SOURCE.get(), info.source.clone()))
                        })
                        .when(!info.target.is_empty(), |el| {
                            el.child(detail(tr::common::TO.get(), info.target.clone()))
                        })
                        .when_some(row.snapshot(), |el, s| {
                            el.when_some(s.detail.as_ref(), |v, detail| {
                                v.child(div().text_color(rgb(GREEN)).child(detail.clone()))
                            })
                            .children(s.errors.iter().map(|error| {
                                div()
                                    .whitespace_normal()
                                    .text_color(rgb(RED))
                                    .child(error.clone())
                            }))
                            .when(s.skipped_items > 0, |v| {
                                v.child(
                                    div()
                                        .flex()
                                        .gap_3()
                                        .when(s.published_items > 0, |line| {
                                            line.child(
                                                div().text_color(rgb(GREEN)).child(
                                                    tr::workflow::completed(&s.published_items),
                                                ),
                                            )
                                        })
                                        .child(
                                            div()
                                                .text_color(rgb(GOLD))
                                                .child(tr::workflow::skipped(&s.skipped_items)),
                                        ),
                                )
                            })
                        }),
                )
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .items_center()
                        .h(px(49.))
                        .px_4()
                        .border_t_1()
                        .border_color(rgb(LINE))
                        .child(
                            div()
                                .flex_1()
                                .text_size(px(11.))
                                .text_color(rgb(MUTED))
                                .truncate()
                                .child(match row.stage {
                                    Stage::Active(s, elapsed)
                                        if s.total_bytes > 0 && s.pause == Pause::Running =>
                                    {
                                        crate::remote::progress::describe(
                                            s.completed_bytes,
                                            s.total_bytes,
                                            elapsed,
                                        )
                                        .0
                                    }
                                    Stage::Active(s, _) if s.total_bytes > 0 => {
                                        format!(
                                            "{} / {}",
                                            files::human_size(s.completed_bytes),
                                            files::human_size(s.total_bytes)
                                        )
                                    }
                                    Stage::Recent(s, duration, _)
                                        if s.completed_bytes > 0
                                            && s.errors.is_empty()
                                            && !s.cancelled
                                            && s.skipped_items == 0 =>
                                    {
                                        format!(
                                            "{}  ·  {}",
                                            files::human_size(s.completed_bytes),
                                            crate::kit::duration(duration.as_secs())
                                        )
                                    }
                                    _ => text::KEYS.get().to_owned(),
                                }),
                        )
                        .children(row.actions(queued).into_iter().map(
                            |(action, caption, shortcut, symbol)| {
                                button(
                                    ("transfer-action", action as usize),
                                    if matches!(action, Action::Cancel) {
                                        Tone::Danger
                                    } else {
                                        Tone::Standard
                                    },
                                )
                                .child(glyph(
                                    symbol,
                                    if matches!(action, Action::Cancel) {
                                        RED
                                    } else {
                                        ACCENT
                                    },
                                ))
                                .child(caption)
                                .child(key(shortcut))
                                .on_click(cx.listener(
                                    move |this, _, w, cx| this.act_on_transfer(item, action, w, cx),
                                ))
                            },
                        )),
                );
        } else {
            content = content.child(
                div()
                    .h(px(142.))
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .child(div().text_color(rgb(TEXT)).child(text::EMPTY.get()))
                    .child(div().text_color(rgb(MUTED)).child(text::EMPTY_HINT.get())),
            );
        }
        div()
            .id("transfer-panel")
            .absolute()
            .inset_0()
            .occlude()
            .bg(rgba(0x060b12b8))
            .flex()
            .items_center()
            .justify_center()
            .track_focus(focus)
            .on_key_down(cx.listener(Self::transfer_key))
            .child(content)
            .into_any_element()
    }
}

const ACTIVE_ROW: u32 = 0x203343;
fn detail(title: &'static str, path: String) -> Div {
    div()
        .flex()
        .gap_3()
        .items_start()
        .child(
            div()
                .w(px(90.))
                .flex_none()
                .text_color(rgb(MUTED))
                .child(title),
        )
        .child(
            div()
                .min_w_0()
                .flex_1()
                .whitespace_normal()
                .text_color(rgb(DETAIL))
                .child(path),
        )
}

#[cfg(test)]
mod tests {
    use super::{Duration, OperationSnapshot, Row, Stage, Summary, text, tr};
    #[test]
    fn history_distinguishes_filtered_success_from_a_fully_skipped_job() {
        let summary = Summary {
            id: 1,
            kind: crate::transfers::Kind::Relay,
            source: "a".into(),
            target: "b".into(),
            server: None,
            count: 1,
        };
        let mut snapshot = OperationSnapshot::start_error();
        snapshot.skipped_items = 6;
        let label = |s: &OperationSnapshot| {
            Row {
                info: &summary,
                stage: Stage::Recent(s, Duration::ZERO, None),
            }
            .state()
            .0
        };
        assert_eq!(label(&snapshot), tr::operations::SKIPPED.get());
        snapshot.published_items = 1;
        assert_eq!(label(&snapshot), tr::common::DONE.get());
        snapshot.cancelled = true;
        assert_eq!(label(&snapshot), tr::common::CANCELLED.get());
        snapshot.errors.push("failed".into());
        assert_eq!(label(&snapshot), text::FAILED.get());
    }
}
