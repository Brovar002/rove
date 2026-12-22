//! Task navigation, queue controls and per-task, in-memory input buffers.
use super::*;
use crate::tr;

pub(super) const RAIL: f32 = 264.;

#[derive(Default)]
pub(super) struct Fields {
    prompt: String,
    question: Option<AiQuestionRequest>,
    answers: HashMap<String, String>,
}
impl Fields {
    fn answers_for(
        &self,
        question: Option<&AiQuestionRequest>,
    ) -> Option<&HashMap<String, String>> {
        (question.is_some() && self.question.as_ref() == question).then_some(&self.answers)
    }
}

impl AiTaskStatus {
    fn glyph(self) -> &'static str {
        match self {
            Self::Starting | Self::Running => "●",
            Self::WaitingApproval | Self::WaitingInput => "!",
            Self::Applying | Self::Reviewing => "◐",
            Self::Queued => "◷",
            Self::Draft => "○",
            Self::Failed => "×",
            Self::Completed | Self::Applied => "✓",
            Self::Cancelled => "–",
        }
    }
    fn can_cancel(self) -> bool {
        self.is_busy() && !matches!(self, Self::Applying | Self::Reviewing)
    }
}

#[derive(Default, Debug, PartialEq, Eq)]
struct Counts {
    busy: usize,
    queued: usize,
    attention: usize,
}

impl AiPanelState {
    fn totals(&self) -> Counts {
        let mut totals = Counts::default();
        for row in &self.tasks {
            if row.flow_phase.is_some_and(super::flow::waiting) {
                totals.attention += 1;
                continue;
            }
            if row.queue_position.is_some() {
                totals.queued += 1;
                continue;
            }
            match row.status {
                AiTaskStatus::Queued => totals.queued += 1,
                AiTaskStatus::Starting | AiTaskStatus::Running => totals.busy += 1,
                AiTaskStatus::WaitingApproval | AiTaskStatus::WaitingInput => {
                    totals.busy += 1;
                    totals.attention += 1;
                }
                _ => {}
            }
        }
        totals
    }
    fn selected_summary(&self) -> Option<&AiTaskSummary> {
        let id = self.task_id.as_ref()?;
        self.tasks.iter().find(|t| t.id == *id)
    }
    fn can_prioritize(&self) -> bool {
        self.status == AiTaskStatus::Queued
            && self
                .selected_summary()
                .and_then(|t| t.queue_position)
                .is_some_and(|p| p > 1)
    }
    fn next_id(&self, delta: isize) -> Option<String> {
        if self.tasks.len() < 2 {
            return None;
        }
        let current = self
            .tasks
            .iter()
            .position(|t| Some(&t.id) == self.task_id.as_ref());
        let next = current
            .map(|n| (n as isize + delta).rem_euclid(self.tasks.len() as isize) as usize)
            .unwrap_or(0);
        Some(self.tasks[next].id.clone())
    }
}

fn task_title(title: &str, columns: usize) -> String {
    if title.width() <= columns {
        return title.to_owned();
    }
    let mut left = columns.saturating_sub(1);
    let mut end = 0;
    for cluster in title.graphemes(true) {
        let Some(next) = left.checked_sub(cluster.width()) else {
            break;
        };
        end += cluster.len();
        left = next;
    }
    format!("{}…", title[..end].trim_end())
}

pub(super) use crate::kit::duration;

impl AiPanel {
    pub(super) fn sync_fields(
        &mut self,
        next: &AiPanelState,
        changed: bool,
        cx: &mut Context<Self>,
    ) {
        if changed {
            if let Some(id) = &self.state.task_id {
                let prompt = self.prompt.read(cx).text();
                let answers: HashMap<_, _> = self
                    .question_inputs
                    .iter()
                    .map(|(key, value)| (key.clone(), value.read(cx).text()))
                    .filter(|(_, value)| !value.is_empty())
                    .collect();
                if !prompt.is_empty() || !answers.is_empty() {
                    self.unsent.insert(
                        id.clone(),
                        Fields {
                            prompt,
                            question: self.state.question.clone(),
                            answers,
                        },
                    );
                }
            }
            self.unsent
                .retain(|id, _| next.tasks.iter().any(|t| &t.id == id));
            let fields = next
                .task_id
                .as_ref()
                .and_then(|id| self.unsent.remove(id))
                .unwrap_or_default();
            self.sync_questions(next.question.as_ref(), cx);
            if let Some(answers) = fields.answers_for(next.question.as_ref()) {
                for (id, input) in &self.question_inputs {
                    if let Some(answer) = answers.get(id) {
                        input.update(cx, |field, cx| field.set_text(answer.clone(), cx));
                    }
                }
            }
            self.prompt
                .update(cx, |input, cx| input.set_text(fields.prompt, cx));
            self.context_scroll.scroll_to_item(0, ScrollStrategy::Top);
        } else {
            if self.state.question != next.question {
                self.sync_questions(next.question.as_ref(), cx);
            }
            // Keep the text when a validation error prevented dispatch.
            if !self.state.status.is_busy()
                && matches!(
                    next.status,
                    AiTaskStatus::Starting | AiTaskStatus::Running | AiTaskStatus::Queued
                )
            {
                self.prompt.update(cx, |input, cx| input.set_text("", cx));
            }
        }
        let current = next
            .task_id
            .as_ref()
            .and_then(|id| next.tasks.iter().position(|t| t.id == *id));
        if let Some(i) = current
            && (changed || self.state.tasks.get(i).map(|t| &t.id) != next.task_id.as_ref())
        {
            self.history_scroll
                .scroll_to_item(i, ScrollStrategy::Center);
        }
    }

    pub(super) fn cycle_task(&self, delta: isize, cx: &mut Context<Self>) {
        if let Some(id) = self.state.next_id(delta) {
            cx.emit(AiPanelEvent::SelectTask(id));
        }
    }

    pub(super) fn focus_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.in_flow() && self.question_inputs.is_empty() {
            self.focus_flow(window, cx);
            return;
        }
        if let Some((_, input)) = self.question_inputs.first() {
            self.section = Section::Questions;
            input.read(cx).focus_handle.focus(window);
            cx.notify();
        } else if !self.state.status.is_busy() {
            self.focus_prompt(window, cx);
        }
    }

    pub(super) fn stop_selected(&self, cx: &mut Context<Self>) {
        if self.state.in_flow() {
            cx.emit(AiPanelEvent::FlowAction(FlowAction::Stop));
        } else if self.state.status.can_cancel() {
            cx.emit(AiPanelEvent::Cancel);
        }
    }
    pub(super) fn prioritize_selected(&self, cx: &mut Context<Self>) {
        if self.state.can_prioritize()
            && let Some(id) = &self.state.task_id
        {
            cx.emit(AiPanelEvent::Prioritize(id.clone()));
        }
    }

    fn concurrency(&self, cx: &Context<Self>) -> AnyElement {
        let selected = self.state.parallelism.clamp(1, 4);
        div()
            .flex_none()
            .flex()
            .items_center()
            .child(
                div()
                    .pr_2()
                    .text_color(rgb(MUTED))
                    .child(tr::agents::LIMIT.get()),
            )
            .children((1..=4usize).map(|n| {
                let active = n == selected;
                div()
                    .id(("ai-workers", n))
                    .w(px(23.))
                    .h(px(24.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .rounded(px(4.))
                    .hover(|s| s.bg(rgb(0x253441)))
                    .when(active, |s| {
                        s.bg(rgb(0x253b4b))
                            .text_color(rgb(ACCENT))
                            .font_weight(FontWeight::SEMIBOLD)
                    })
                    .child(n.to_string())
                    .tooltip(move |_, cx| {
                        cx.new(|_| PanelHint(tr::agents::concurrency_hint(&n)))
                            .into()
                    })
                    .on_click(
                        cx.listener(move |_, _, _, cx| cx.emit(AiPanelEvent::SetParallelism(n))),
                    )
            }))
            .into_any_element()
    }

    pub(super) fn header(&self, cx: &Context<Self>) -> AnyElement {
        let totals = self.state.totals();
        let meter = |number: usize, name: &'static str, tone: u32| {
            div()
                .flex_none()
                .flex()
                .items_center()
                .gap_1()
                .child(
                    div()
                        .text_color(rgb(if number == 0 { MUTED } else { tone }))
                        .child(number.to_string()),
                )
                .child(div().text_color(rgb(MUTED)).child(name))
        };
        let new_task = kit::button("ai-new-task", Tone::Active)
            .tab_index(0)
            .child(kit::glyph(Icon::Plus, ACCENT))
            .child(tr::common::NEW_ACTION.get())
            .child(kit::key(hotkey!(primary, "N")))
            .on_click(cx.listener(|_, _, _, cx| cx.emit(AiPanelEvent::NewTask)));
        let paused = self.state.paused;
        let pause = kit::button("ai-pause", Tone::Quiet)
            .tab_index(0)
            .child(kit::glyph(
                if paused { Icon::Play } else { Icon::Pause },
                if paused { YELLOW } else { MUTED },
            ))
            .child(if paused {
                tr::agents::RESUME_QUEUE.get()
            } else {
                tr::agents::PAUSE_QUEUE.get()
            })
            .when(paused, |v| v.text_color(rgb(YELLOW)))
            .tooltip(|_, cx| {
                cx.new(|_| PanelHint(tr::agents::QUEUE_TOGGLE_HINT.get().into()))
                    .into()
            })
            .on_click(cx.listener(|_, _, _, cx| cx.emit(AiPanelEvent::TogglePause)));
        let size = kit::button("ai-size", Tone::Quiet)
            .tab_index(0)
            .px_1()
            .child(kit::glyph(
                if self.panel_height > 420. {
                    Icon::Collapse
                } else {
                    Icon::Expand
                },
                MUTED,
            ))
            .tooltip(|_, cx| {
                cx.new(|_| PanelHint(tr::agents::RESIZE_PANEL.get().into()))
                    .into()
            })
            .on_click(cx.listener(|_, _, _, cx| cx.emit(AiPanelEvent::ToggleExpanded)));
        let close = kit::button("ai-close", Tone::Quiet)
            .tab_index(0)
            .px_1()
            .child(kit::glyph(Icon::Close, MUTED))
            .tooltip(|_, cx| {
                cx.new(|_| PanelHint(tr::agents::CLOSE_PANEL_HINT.get().into()))
                    .into()
            })
            .on_click(cx.listener(|_, _, _, cx| cx.emit(AiPanelEvent::Close)));
        div()
            .h(px(42.))
            .flex_none()
            .pr_2()
            .flex()
            .items_center()
            .gap_2()
            .text_size(px(11.))
            .border_b_1()
            .border_color(rgb(LINE))
            .child(
                div()
                    .w(px(RAIL))
                    .h_full()
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_3()
                    .border_r_1()
                    .border_color(rgb(LINE))
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .items_center()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_size(px(13.))
                            .child(kit::glyph(Icon::Agents, ACCENT))
                            .child(tr::common::AGENTS.get()),
                    )
                    .child(new_task),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .flex()
                    .gap_3()
                    .pl_1()
                    .when(totals.busy > 0, |v| {
                        v.child(meter(totals.busy, tr::agents::ACTIVE.get(), ACCENT))
                    })
                    .when(totals.queued > 0, |v| {
                        v.child(meter(totals.queued, tr::agents::QUEUED.get(), 0xc3abc5))
                    })
                    .when(totals.attention > 0, |v| {
                        v.child(meter(totals.attention, tr::agents::WAITING.get(), YELLOW))
                    }),
            )
            .child(self.concurrency(cx))
            .child(pause)
            .child(size)
            .child(close)
            .into_any_element()
    }

    pub(super) fn rail(&self, cx: &mut Context<Self>) -> AnyElement {
        let count = self.state.tasks.len();
        let title = if self.state.paused {
            tr::agents::QUEUE_PAUSED.get()
        } else {
            tr::agents::TASKS.get()
        };
        div()
            .flex_none()
            .w(px(RAIL))
            .h_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .border_r_1()
            .border_color(rgb(LINE))
            .child(
                div()
                    .h(px(30.))
                    .flex_none()
                    .px_3()
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_size(px(11.))
                    .text_color(rgb(MUTED))
                    .border_b_1()
                    .border_color(rgb(LINE))
                    .child(
                        div()
                            .text_color(rgb(if self.state.paused { YELLOW } else { MUTED }))
                            .child(format!("{title} · {count}")),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_1()
                            .child(kit::key(hotkey!(primary, "[")))
                            .child(kit::key(hotkey!(primary, "]"))),
                    ),
            )
            .child(
                uniform_list(
                    "agent-tasks",
                    count,
                    cx.processor(|panel, range: std::ops::Range<usize>, _, cx| {
                        range
                            .map(|index| panel.task_row(index, cx))
                            .collect::<Vec<_>>()
                    }),
                )
                .flex_1()
                .min_h_0()
                .track_scroll(self.history_scroll.clone()),
            )
            .into_any_element()
    }

    fn task_row(&self, index: usize, cx: &Context<Self>) -> AnyElement {
        let task = &self.state.tasks[index];
        let id = task.id.clone();
        let selected = self.state.task_id.as_ref() == Some(&id);
        let status = task.status;
        let label = if let Some(pos) = task.queue_position {
            format!("{} · {pos}", status.label())
        } else if let Some(phase) = task.flow_phase.filter(|_| {
            !matches!(
                status,
                AiTaskStatus::WaitingApproval
                    | AiTaskStatus::WaitingInput
                    | AiTaskStatus::Applied
                    | AiTaskStatus::Applying
            )
        }) {
            super::flow::phase_label(phase).into()
        } else if task.review_only && status == AiTaskStatus::Completed {
            tr::agents::REVIEWED.get().into()
        } else {
            status.label().into()
        };
        let (glyph, tone) = match task.flow_phase {
            Some(FlowPhase::Paused) => ("Ⅱ", YELLOW),
            Some(FlowPhase::Check | FlowPhase::Blocked) => ("!", YELLOW),
            _ => (status.glyph(), status.color()),
        };
        let title = if status == AiTaskStatus::Draft {
            tr::agents::NEW_TASK.get().into()
        } else if task.title.is_empty() {
            status.label().into()
        } else {
            task.title.clone()
        };
        let details = if task.context.is_empty() {
            title.clone()
        } else {
            format!("{title}\n{}", task.context)
        };
        let name = task
            .context
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or(&task.context)
            .to_string();
        div()
            .id(SharedString::from(format!("ai-task-{id}")))
            .cursor_pointer()
            .h(px(if self.panel_height < 320. { 50. } else { 58. }))
            .w_full()
            .flex()
            .items_center()
            .px_2()
            .gap_2()
            .border_l_2()
            .border_color(rgb(if selected { ACCENT } else { PANEL }))
            .bg(rgb(if selected { 0x223542 } else { PANEL }))
            .when(!selected, |v| v.hover(|s| s.bg(rgb(0x1b2a34))))
            .child(
                div()
                    .w(px(16.))
                    .flex_none()
                    .text_center()
                    .text_color(rgb(tone))
                    .child(glyph),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .when(selected, |s| s.font_weight(FontWeight::SEMIBOLD))
                                    .child(task_title(
                                        &title,
                                        match task.elapsed_secs {
                                            Some(t) if t >= 3600 => 22,
                                            Some(_) => 24,
                                            None => 29,
                                        },
                                    )),
                            )
                            .when_some(task.elapsed_secs, |v, t| {
                                v.child(
                                    div()
                                        .flex_none()
                                        .text_color(rgb(MUTED))
                                        .text_size(px(10.))
                                        .child(duration(t)),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_size(px(10.))
                            .child(
                                div()
                                    .flex_none()
                                    .text_color(rgb(super::coordination::tone(task.provider)))
                                    .child(if let Some((i, n)) = task.flow_progress {
                                        tr::agents::StepCount {
                                            index: &i,
                                            total: &n,
                                        }
                                        .render()
                                    } else if task.review_only {
                                        tr::agents::provider_review(&task.provider.label())
                                    } else {
                                        task.provider.label().to_string()
                                    }),
                            )
                            .when(status != AiTaskStatus::Draft, |s| {
                                s.child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_color(rgb(tone))
                                        .child(label),
                                )
                            })
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .truncate()
                                    .text_color(rgb(MUTED))
                                    .child(name),
                            )
                            .when(task.changes > 0, |v| {
                                v.child(
                                    div()
                                        .flex_none()
                                        .text_color(rgb(GREEN))
                                        .child(format!("Δ {}", task.changes)),
                                )
                            }),
                    ),
            )
            .tooltip(move |_, cx| cx.new(|_| PanelHint(details.clone())).into())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |_, _, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                    cx.emit(AiPanelEvent::SelectTask(id.clone()));
                }),
            )
            .into_any_element()
    }

    pub(super) fn footer(&self, window: &Window, cx: &Context<Self>) -> AnyElement {
        let status = self.state.status;
        let busy = status.is_busy();
        let queued = status == AiTaskStatus::Queued;
        let changes = self.state.changes.len();
        let selected = self.state.changes.iter().filter(|c| c.selected).count();
        let apply = self.state.may_apply();
        let totals = self.state.totals();
        let enqueue =
            self.state.paused || totals.queued > 0 || totals.busy >= self.state.parallelism.max(1);
        let caption = if enqueue {
            tr::agents::QUEUE.get()
        } else if status == AiTaskStatus::Draft {
            tr::agents::RUN.get()
        } else {
            tr::agents::CONTINUE_TASK.get()
        };
        let cancel_id = self.state.task_id.clone();
        let apply_id = cancel_id.clone();
        let send_id = cancel_id.clone();
        let roomy = self.draft_layout();
        let ready = !self.prompt.read(cx).text().trim().is_empty();
        let focused = self.prompt.read(cx).focus_handle.is_focused(window);
        div()
            .flex_none()
            .flex()
            .flex_col()
            .bg(rgb(PANEL))
            .when(!roomy, |el| {
                el.border_t_1()
                    .border_color(rgb(if focused { ACCENT } else { LINE }))
            })
            .when(roomy, |v| {
                v.mx_3()
                    .my_2()
                    .border_1()
                    .rounded(px(5.))
                    .border_color(rgb(if focused { ACCENT } else { 0x476479 }))
            })
            .when(!busy, |v| {
                v.child(
                    div()
                        .h(px(if roomy { 52. } else { 42. }))
                        .px_2()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(kit::glyph(
                            Icon::ChevronRight,
                            if focused { ACCENT } else { MUTED },
                        ))
                        .child(div().flex_1().min_w_0().child(self.prompt.clone()))
                        .when(!focused, |v| {
                            v.child(
                                div()
                                    .id("ai-focus-prompt")
                                    .cursor_pointer()
                                    .child(kit::key(hotkey!(primary, "L")))
                                    .on_click(cx.listener(|p, _, w, cx| p.focus_prompt(w, cx))),
                            )
                        })
                        .child(
                            kit::button(
                                "ai-submit",
                                if ready { Tone::Primary } else { Tone::Disabled },
                            )
                            .when(ready, |b| b.tab_index(0))
                            .child(kit::glyph(Icon::Play, if ready { 0x14212a } else { MUTED }))
                            .child(caption)
                            .child(hotkey!(primary, "↵"))
                            .on_click(cx.listener(
                                move |panel, _, _, cx| {
                                    if ready && panel.state.task_id == send_id {
                                        panel.submit(cx)
                                    }
                                },
                            )),
                        ),
                )
            })
            .when(
                status != AiTaskStatus::Draft
                    && (busy || self.state.workspace_available || changes > 0),
                |v| {
                    v.child(
                        div()
                            .h(px(35.))
                            .px_3()
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_size(px(11.))
                            .when(self.state.workspace_available, |row| {
                                row.child(
                                    control("ai-workspace", tr::agents::ORIGINAL_COPY.get(), true)
                                        .on_click(cx.listener(|_, _, _, cx| {
                                            cx.emit(AiPanelEvent::BrowseWorkspace)
                                        })),
                                )
                            })
                            .when(queued && self.state.can_prioritize(), |row| {
                                row.child(
                                    control("ai-first", tr::agents::MOVE_TO_FRONT.get(), true)
                                        .on_click(cx.listener(|panel, _, _, cx| {
                                            panel.prioritize_selected(cx)
                                        })),
                                )
                            })
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .truncate()
                                    .text_color(rgb(YELLOW))
                                    .when(self.state.overlaps > 0, |v| {
                                        v.child(tr::agents::shared_files(&self.state.overlaps))
                                    })
                                    .when(queued && self.state.paused, |v| {
                                        v.child(tr::agents::QUEUE_PAUSED_NOTICE.get())
                                    }),
                            )
                            .when(status.can_cancel(), |row| {
                                row.child(
                                    control(
                                        "ai-cancel",
                                        if queued {
                                            tr::common::CANCEL.get()
                                        } else {
                                            tr::common::STOP.get()
                                        },
                                        true,
                                    )
                                    .tooltip(|_, cx| {
                                        cx.new(|_| {
                                            PanelHint(tr::agents::STOP_TASK_HINT.get().into())
                                        })
                                        .into()
                                    })
                                    .on_click(cx.listener(
                                        move |panel, _, _, cx| {
                                            if panel.state.task_id == cancel_id {
                                                panel.stop_selected(cx)
                                            }
                                        },
                                    )),
                                )
                            })
                            .when(changes > 0 && !busy && !self.state.review_only, |row| {
                                row.child(
                                    control(
                                        "ai-apply",
                                        if self.state.changes.iter().any(|c| c.partial) {
                                            tr::agents::apply_selection(&selected)
                                        } else {
                                            tr::agents::apply(&selected)
                                        },
                                        apply,
                                    )
                                    .tooltip(|_, cx| {
                                        cx.new(|_| {
                                            PanelHint(tr::agents::APPLY_SELECTION_HINT.get().into())
                                        })
                                        .into()
                                    })
                                    .when(apply, |button| {
                                        button.bg(rgb(0x223542)).text_color(rgb(ACCENT))
                                    })
                                    .on_click(cx.listener(
                                        move |panel, _, _, cx| {
                                            if apply
                                                && panel.state.task_id == apply_id
                                                && panel.state.may_apply()
                                            {
                                                cx.emit(AiPanelEvent::ApplySelected);
                                            }
                                        },
                                    )),
                                )
                            }),
                    )
                },
            )
            .into_any_element()
    }
}

impl AiPanel {
    pub(super) fn starters(&self, cx: &Context<Self>) -> AnyElement {
        let roomy = self.draft_layout();
        let enabled = self.prompt.read(cx).text().trim().is_empty();
        let hints = [
            (Icon::Search, tr::agents::REVIEW_HINT.get()),
            (Icon::Book, tr::agents::EXPLAIN_HINT.get()),
            (Icon::Code, tr::agents::ADD_TESTS_HINT.get()),
        ];
        let options = [
            (tr::common::REVIEW.get(), tr::agents::REVIEW_PROMPT.get()),
            (tr::agents::EXPLAIN.get(), tr::agents::EXPLAIN_PROMPT.get()),
            (
                tr::agents::ADD_TESTS.get(),
                tr::agents::ADD_TESTS_PROMPT.get(),
            ),
        ];
        div()
            .flex_none()
            .flex()
            .when(roomy, |v| {
                v.flex_col()
                    .mx_3()
                    .mt_3()
                    .border_t_1()
                    .border_color(rgb(LINE))
                    .pt_2()
            })
            .when(!roomy, |v| v.items_center().gap_1())
            .children(options.into_iter().enumerate().map(|(i, (label, text))| {
                let task = self.state.task_id.clone();
                let (icon, hint) = hints[i];
                let starter = kit::button(
                    ("ai-starter", i),
                    if enabled { Tone::Quiet } else { Tone::Disabled },
                )
                .when(!enabled, |b| b.border_color(rgb(BASE)))
                .when(enabled, |v| v.tab_index(0));
                starter
                    .when(roomy, |v| {
                        v.h(px(35.))
                            .w_full()
                            .justify_start()
                            .gap_3()
                            .child(kit::glyph(icon, ACCENT))
                            .child(div().w(px(100.)).child(label))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(rgb(MUTED))
                                    .child(hint),
                            )
                            .child(kit::glyph(Icon::ChevronRight, MUTED))
                    })
                    .when(!roomy, |v| v.h(px(25.)).child(label))
                    .tooltip(move |_, cx| cx.new(|_| PanelHint(text.into())).into())
                    .on_click(cx.listener(move |panel, _, w, cx| {
                        if panel.state.task_id == task
                            && panel.state.status == AiTaskStatus::Draft
                            && panel.prompt.read(cx).text().trim().is_empty()
                        {
                            panel
                                .prompt
                                .update(cx, |field, cx| field.set_text(text, cx));
                            panel.focus_prompt(w, cx);
                            cx.notify();
                        }
                    }))
            }))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AiPanelState, AiQuestion, AiQuestionRequest, AiTaskStatus as S, AiTaskSummary, Counts,
        Fields, duration, task_title,
    };
    #[test]
    fn task_title_keeps_whole_graphemes() {
        assert_eq!(task_title("Hello", 5), "Hello");
        assert_eq!(task_title("短い名前", 5), "短い…");
        assert_eq!(task_title("е\u{301}ще текст", 4), "е\u{301}ще…");
    }
    fn state(statuses: &[S]) -> AiPanelState {
        AiPanelState {
            task_id: Some("0".into()),
            tasks: statuses
                .iter()
                .enumerate()
                .map(|(index, status)| AiTaskSummary {
                    id: index.to_string(),
                    status: *status,
                    ..AiTaskSummary::default()
                })
                .collect(),
            ..AiPanelState::default()
        }
    }
    #[test]
    fn counts_keep_queued_and_archived_tasks_out_of_active_count() {
        let board = state(&[
            S::Queued,
            S::Draft,
            S::Applied,
            S::Starting,
            S::Running,
            S::WaitingInput,
            S::WaitingApproval,
            S::Cancelled,
            S::Failed,
            S::Completed,
        ]);
        assert_eq!(
            board.totals(),
            Counts {
                busy: 4,
                queued: 1,
                attention: 2
            }
        );
        let mut preparing = state(&[S::Starting]);
        preparing.tasks[0].queue_position = Some(1);
        assert_eq!(
            preparing.totals(),
            Counts {
                queued: 1,
                ..Counts::default()
            }
        );
        assert!(S::Queued.is_busy() && S::Queued.can_cancel());
        assert!(!S::Applying.can_cancel() && !S::Reviewing.can_cancel());
    }
    #[test]
    fn selecting_tasks_wraps_and_only_waiting_jobs_can_jump_forward() {
        let mut board = state(&[S::Queued, S::Queued, S::Running]);
        assert_eq!(board.next_id(1).as_deref(), Some("1"));
        assert_eq!(board.next_id(-1).as_deref(), Some("2"));
        board.status = S::Queued;
        board.tasks[0].queue_position = Some(1);
        board.tasks[1].queue_position = Some(2);
        assert!(!board.can_prioritize());
        board.task_id = Some("1".into());
        assert!(board.can_prioritize());
        board.status = S::Starting;
        assert!(!board.can_prioritize());
        assert_eq!(state(&[]).next_id(-1), None);
    }
    #[test]
    fn changed_question_content_invalidates_drafts_even_when_request_ids_match() {
        let mut request = AiQuestionRequest {
            id: "1".into(),
            questions: vec![AiQuestion {
                id: "a".into(),
                title: "Pick file".into(),
                ..AiQuestion::default()
            }],
        };
        let fields = Fields {
            question: Some(request.clone()),
            ..Fields::default()
        };
        assert!(fields.answers_for(Some(&request)).is_some());
        request.questions[0].title = "Pick folder".into();
        assert!(fields.answers_for(Some(&request)).is_none());
        assert!(fields.answers_for(None).is_none());
    }
    #[test]
    fn elapsed_time_is_compact_for_short_or_long_tasks() {
        assert_eq!(duration(0), "00:00");
        assert_eq!(duration(3599), "59:59");
        assert_eq!(duration(3601), "1:00:01");
    }
}
