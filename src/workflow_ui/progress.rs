use super::*;
use crate::operations::{OperationPhase, OperationSnapshot};

fn fraction(s: &OperationSnapshot) -> f32 {
    if s.finished && !s.cancelled && s.errors.is_empty() {
        return 1.;
    }
    let (done, total) = if s.total_bytes > 0 {
        (s.completed_bytes, s.total_bytes)
    } else {
        (s.completed_items as u64, s.total_items as u64)
    };
    (done as f32 / total.max(1) as f32).clamp(0., 1.)
}

impl Rove {
    pub fn operation_progress(&self, cx: &Context<Self>) -> AnyElement {
        let Some(s) = self.operation_snapshot.as_ref() else {
            return div().into_any_element();
        };
        let errors = self
            .operation_errors
            .iter()
            .chain(s.errors.iter().filter(|_| !s.finished));
        let progress = fraction(s);
        let alert = !self.operation_errors.is_empty() || !s.errors.is_empty();
        let (tone, image) = if alert {
            (RED, Icon::Alert)
        } else if s.cancelled {
            (GOLD, Icon::Stop)
        } else if s.finished && s.skipped_items > 0 {
            (GOLD, Icon::ChevronRight)
        } else if s.finished {
            (GREEN, Icon::Check)
        } else if s.conflict.is_some() {
            (GOLD, Icon::Alert)
        } else {
            (ACCENT, Icon::Clock)
        };
        // completed_bytes measures progress through the plan. It includes
        // skipped files, so never report it as the number of bytes copied.
        let skipped = s.finished && s.skipped_items > 0 && !s.cancelled && s.errors.is_empty();
        let status = if skipped && s.total_items > 1 {
            tr::workflow::SkippedSummary {
                skipped: &s.skipped_items,
                total: &s.total_items,
            }
            .render()
        } else {
            s.status().to_owned()
        };
        let counter = if s.finished && s.skipped_items > 0 {
            if s.cancelled || !s.errors.is_empty() {
                tr::workflow::skipped(&s.skipped_items)
            } else {
                String::new()
            }
        } else if s.finished && (s.cancelled || !s.errors.is_empty()) {
            String::new()
        } else if s.total_bytes > 0 {
            if s.finished {
                files::human_size(s.completed_bytes)
            } else {
                format!(
                    "{} / {}",
                    files::human_size(s.completed_bytes),
                    files::human_size(s.total_bytes)
                )
            }
        } else {
            format!("{} / {}", s.completed_items, s.total_items)
        };
        let details = if s.finished && s.total_items > 1 && s.skipped_items > 0 {
            if s.errors.is_empty() && !s.cancelled {
                tr::workflow::completed(&s.completed_items.saturating_sub(s.skipped_items))
            } else {
                String::new()
            }
        } else {
            s.current_path
                .as_ref()
                .map(|p| caption(p, &self.home))
                .unwrap_or_default()
        };
        let can_undo = s.finished
            && s.can_undo
            && self.undo.available()
            && !self.overlay_open()
            && self.operation_queue.is_empty();
        let queued = self.operation_queue.len();
        div()
            .flex_none()
            .bg(rgb(PANEL))
            .border_t_1()
            .border_color(rgb(LINE))
            .child(
                div()
                    .h(px(37.))
                    .px_3()
                    .flex()
                    .gap_2()
                    .items_center()
                    .child(glyph(image, tone))
                    .child(div().flex_none().text_color(rgb(tone)).child(status))
                    .child(
                        compact("progress-path", details, 44)
                            .text_color(rgb(MUTED))
                            .text_size(px(11.)),
                    )
                    .when(s.phase == OperationPhase::Running, |v| {
                        v.child(
                            div()
                                .text_color(rgb(ACCENT))
                                .child(format!("{:.0}%", progress * 100.)),
                        )
                    })
                    .child(
                        div()
                            .text_color(rgb(DETAIL))
                            .text_size(px(11.))
                            .flex_none()
                            .child(counter),
                    )
                    .when(queued != 0, |v| {
                        v.child(
                            button("clear-operation-queue", Tone::Standard)
                                .child(tr::workflow::queued(&queued))
                                .child(glyph(Icon::Close, MUTED))
                                .tooltip(|_, cx| {
                                    cx.new(|_| Tip(tr::workflow::CLEAR_QUEUE.get().into()))
                                        .into()
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.operation_queue.clear();
                                    cx.notify();
                                })),
                        )
                    })
                    .when(can_undo, |v| {
                        v.child(
                            button("undo-operation", Tone::Active)
                                .child(glyph(Icon::Undo, ACCENT))
                                .child(tr::workflow::UNDO.get())
                                .child(key(hotkey!(primary, "Z")))
                                .on_click(
                                    cx.listener(|this, _, w, cx| this.undo_file_operation(w, cx)),
                                ),
                        )
                    })
                    .child(
                        button("cancel-current-operation", Tone::Quiet)
                            .when(s.finished, |b| {
                                b.child(glyph(Icon::Close, MUTED)).tooltip(|_, cx| {
                                    cx.new(|_| Tip(tr::workflow::DISMISS.get().into())).into()
                                })
                            })
                            .when(!s.finished, |b| {
                                b.child(glyph(Icon::Stop, RED))
                                    .child(tr::common::CANCEL.get())
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.operation_job.is_some() {
                                    this.cancel_operation(cx);
                                } else {
                                    this.operation_snapshot = None;
                                    this.operation_errors.clear();
                                    cx.notify();
                                }
                            })),
                    ),
            )
            .when(!s.finished, |v| {
                v.child(
                    div()
                        .h(px(2.))
                        .bg(rgb(LINE))
                        .child(div().h_full().w(relative(progress)).bg(rgb(tone))),
                )
            })
            .when(alert, |v| {
                v.child(
                    div()
                        .id("operation-errors")
                        .max_h(px(88.))
                        .overflow_y_scroll()
                        .px_3()
                        .pb_2()
                        .text_size(px(11.5))
                        .text_color(rgb(RED))
                        .children(
                            errors.map(|error| div().whitespace_normal().child(error.clone())),
                        ),
                )
            })
            .into_any_element()
    }
}
