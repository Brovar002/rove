//! A workflow stays within its task. The draft selector and step details take
//! the place of the ordinary content instead of creating a second task board.
mod setup;
use super::*;
use crate::pipeline::{FlowPhase, MAX_TOKENS, Role, Step, StepStatus};
use crate::tr;
use setup::Setup;

actions!(
    rove_flow,
    [
        Workflow, Advance, Bypass, Adjust, Edit, Save, AddStep, RemoveStep, StepUp, StepDown
    ]
);

pub(super) fn init(cx: &mut App) {
    let panel = Some("RoveAI");
    let setup = Some("RoveFlowSetup");
    cx.bind_keys([
        KeyBinding::new("secondary-alt-f", Workflow, panel),
        KeyBinding::new("secondary-alt-i", Adjust, panel),
        KeyBinding::new(
            "secondary-alt-right",
            Bypass,
            Some("RoveAI && !RoveTextInput"),
        ),
        KeyBinding::new(
            "secondary-alt-enter",
            Advance,
            Some("RoveAI && !RoveTextInput"),
        ),
        KeyBinding::new("secondary-e", Edit, setup),
        KeyBinding::new("secondary-s", Save, setup),
        KeyBinding::new("secondary-shift-n", AddStep, setup),
        KeyBinding::new(crate::keymap::REMOVE, RemoveStep, setup),
        KeyBinding::new("secondary-alt-up", StepUp, setup),
        KeyBinding::new("secondary-alt-down", StepDown, setup),
    ]);
}

pub(super) struct Ui {
    pub setup: Option<Setup>,
    index: usize,
    pub detail: bool,
    steps: ScrollHandle,
    detail_scroll: ScrollHandle,
    adjust: bool,
    input: Entity<TextInput>,
    _subscription: Subscription,
}

impl Ui {
    pub fn new(cx: &mut Context<AiPanel>) -> Self {
        let input = cx.new(|cx| TextInput::new("", cx));
        let subscription = cx.subscribe(&input, |panel, _, event, cx| {
            if matches!(event, InputEvent::Cancelled) {
                if panel.flow_ui.adjust {
                    panel.flow_ui.adjust = false;
                    if let Some(flow) = &panel.state.flow {
                        panel.flow_ui.load_input(flow, cx);
                    }
                } else {
                    cx.emit(AiPanelEvent::Close);
                }
            }
            cx.notify();
        });
        Self {
            setup: None,
            index: 0,
            detail: false,
            steps: ScrollHandle::new(),
            detail_scroll: ScrollHandle::new(),
            adjust: false,
            input,
            _subscription: subscription,
        }
    }

    pub fn sync(
        &mut self,
        old: &AiPanelState,
        new: &AiPanelState,
        changed: bool,
        cx: &mut Context<AiPanel>,
    ) -> bool {
        if changed || new.status != AiTaskStatus::Draft {
            self.setup = None;
        }
        let Some(next) = &new.flow else { return false };
        let reset = changed
            || old
                .flow
                .as_ref()
                .is_none_or(|prev| prev.index != next.index || prev.phase != next.phase);
        if reset {
            self.index = next.index.min(next.steps.len().saturating_sub(1));
            self.steps.scroll_to_item(self.index);
            self.detail = false;
            self.adjust = false;
            self.load_input(next, cx);
        }
        changed || (reset && next.phase != FlowPhase::Active) || old.flow.is_none()
    }
    fn load_input(&self, flow: &FlowState, cx: &mut Context<AiPanel>) {
        let Some(s) = flow.steps.get(flow.index) else {
            return;
        };
        let (text, hint) = if self.adjust {
            (
                s.step.instruction.clone(),
                tr::agents::STEP_INSTRUCTION.get(),
            )
        } else if flow.phase == FlowPhase::Check {
            (
                flow.template.command.clone(),
                tr::agents::COMMAND_PLACEHOLDER.get(),
            )
        } else if limited(flow) {
            (
                flow.template.token_limit.to_string(),
                tr::agents::NEW_LIMIT_HINT.get(),
            )
        } else {
            (String::new(), "")
        };
        self.input.update(cx, |field, cx| {
            field.set_text(text, cx);
            field.set_placeholder(hint, cx);
        });
    }
}
pub(super) fn phase_label(phase: FlowPhase) -> &'static str {
    match phase {
        FlowPhase::Active => tr::agents::RUNNING.get(),
        FlowPhase::Paused => tr::agents::PAUSED.get(),
        FlowPhase::Blocked => tr::agents::BLOCKED.get(),
        FlowPhase::Check => tr::agents::CONFIRM_TEST.get(),
        FlowPhase::Ready => tr::agents::READY.get(),
        FlowPhase::Stopped => tr::common::STOPPED.get(),
    }
}

impl AiPanelState {
    pub(super) fn in_flow(&self) -> bool {
        self.flow
            .as_ref()
            .is_some_and(|f| !matches!(f.phase, FlowPhase::Ready | FlowPhase::Stopped))
    }
}
fn local(step: &Step) -> bool {
    step.role == Role::Test
}
pub(super) fn provider_label(step: &Step) -> &'static str {
    if local(step) {
        tr::common::LOCAL.get()
    } else {
        step.provider.label()
    }
}
pub(super) fn provider_color(step: &Step) -> u32 {
    if local(step) {
        GREEN
    } else {
        coordination::tone(step.provider)
    }
}

fn limited(flow: &FlowState) -> bool {
    flow.phase == FlowPhase::Blocked
        && flow
            .steps
            .get(flow.index)
            .is_some_and(|s| s.status == StepStatus::Pending)
}
pub(super) fn waiting(phase: FlowPhase) -> bool {
    matches!(
        phase,
        FlowPhase::Paused | FlowPhase::Check | FlowPhase::Blocked
    )
}
// A command can only come from the visible confirmation field. No fallback
// to the stored template, a step's output, or a previous workflow's input.
fn primary(flow: &FlowState, adjust: bool, input: Option<&str>) -> Option<FlowAction> {
    let step = flow.steps.get(flow.index)?;
    if adjust {
        let text = input?;
        return (matches!(flow.phase, FlowPhase::Paused | FlowPhase::Blocked)
            && !local(&step.step)
            && text.len() <= 4096
            && !text.contains('\0'))
        .then(|| FlowAction::Intervene(text.to_owned()));
    }
    match flow.phase {
        FlowPhase::Active => Some(FlowAction::Pause),
        FlowPhase::Paused => Some(FlowAction::Resume),
        FlowPhase::Check if cfg!(target_os = "macos") && local(&step.step) => {
            let text = input?;
            (!text.trim().is_empty() && text.len() <= 4096 && !text.chars().any(char::is_control))
                .then(|| FlowAction::RunCheck(text.to_owned()))
        }
        FlowPhase::Blocked if limited(flow) => {
            let limit = input?.trim().parse::<u64>().ok()?;
            (limit == 0 || limit > flow.tokens && limit <= MAX_TOKENS)
                .then_some(FlowAction::RaiseLimit(limit))
        }
        FlowPhase::Blocked if step.status == StepStatus::Failed => Some(FlowAction::Retry),
        _ => None,
    }
}
fn budget_text(limit: u64) -> String {
    if limit == 0 {
        tr::agents::UNLIMITED.get().into()
    } else {
        limit.to_string()
    }
}

pub(super) fn draft_summary(template: &Template) -> String {
    let steps = template.expanded();
    let mut names = Vec::new();
    for step in &steps {
        let name = provider_label(step);
        if !names.contains(&name) {
            names.push(name);
        }
    }
    let names = names.join(" + ");
    let count = steps.len();
    let budget = budget_text(template.token_limit);
    tr::agents::WorkflowSummary {
        budget: &budget,
        count: &count,
        names: &names,
    }
    .render()
}

fn step_style(s: StepStatus) -> (&'static str, &'static str, u32) {
    match s {
        StepStatus::Pending => ("○", tr::agents::PENDING.get(), MUTED),
        StepStatus::Running => ("●", tr::agents::RUNNING.get(), ACCENT),
        StepStatus::Done => ("✓", tr::common::DONE.get(), GREEN),
        StepStatus::Failed => ("×", tr::agents::FAILED.get(), RED),
        StepStatus::Skipped => ("–", tr::agents::SKIPPED.get(), MUTED),
        StepStatus::Stopped => ("■", tr::agents::STOPPED.get(), YELLOW),
    }
}

impl AiPanel {
    pub(super) fn open_flow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.status == AiTaskStatus::Draft && !self.state.review_only {
            self.flow_ui.setup = Some(Setup::new(&self.state));
        } else if self.state.flow.is_some() {
            self.section = Section::Steps;
            self.flow_ui.detail = false;
        } else {
            return;
        }
        self.focus_handle.focus(window);
        cx.notify();
    }
    pub(super) fn workflow_button(&self, cx: &Context<Self>) -> AnyElement {
        let label = self
            .state
            .flow_draft
            .as_ref()
            .map(|t| t.name.clone())
            .or_else(|| {
                self.state
                    .auto_review
                    .map(|p| tr::agents::auto_review_provider(&p.label()))
            })
            .unwrap_or_else(|| tr::agents::SINGLE_AGENT.get().into());
        let id = self.state.task_id.clone();
        let tone = if self.state.flow_draft.is_some() || self.state.auto_review.is_some() {
            ACCENT
        } else {
            TEXT
        };
        kit::button("flow-picker", Tone::Standard)
            .max_w(px(if self.panel_width < 740. { 282. } else { 335. }))
            .flex_shrink()
            .child(
                div()
                    .text_color(rgb(MUTED))
                    .child(tr::agents::WORKFLOW.get()),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(rgb(tone))
                    .child(label),
            )
            .child(kit::glyph(Icon::ChevronRight, ACCENT))
            .tooltip(|_, cx| {
                cx.new(|_| PanelHint(tr::agents::WORKFLOW_PICKER_HINT.get().into()))
                    .into()
            })
            .on_click(cx.listener(move |panel, _, w, cx| {
                if panel.state.task_id == id {
                    panel.open_flow(w, cx);
                }
            }))
            .into_any_element()
    }
    pub(super) fn focus_flow(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(flow) = &self.state.flow else { return };
        self.section = Section::Steps;
        if self.flow_ui.adjust
            || (flow.phase == FlowPhase::Check && cfg!(target_os = "macos"))
            || limited(flow)
        {
            self.flow_ui.input.read(cx).focus_handle.focus(w);
        } else {
            self.focus_handle.focus(w);
        }
        cx.notify();
    }
    pub(super) fn adjust_flow(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(flow) = &self.state.flow else { return };
        if !matches!(flow.phase, FlowPhase::Paused | FlowPhase::Blocked)
            || flow.steps.get(flow.index).is_none_or(|s| local(&s.step))
        {
            return;
        }
        self.flow_ui.adjust = !self.flow_ui.adjust;
        self.flow_ui.load_input(flow, cx);
        self.focus_flow(w, cx);
    }
    pub(super) fn skip_flow(&self, cx: &mut Context<Self>) {
        if self.section == Section::Steps
            && !self.flow_ui.adjust
            && self.state.flow.as_ref().is_some_and(|f| waiting(f.phase))
        {
            cx.emit(AiPanelEvent::FlowAction(FlowAction::Skip));
        }
    }
    pub(super) fn toggle_flow_pause(&self, cx: &mut Context<Self>) {
        let Some(flow) = &self.state.flow else { return };
        match flow.phase {
            FlowPhase::Active => cx.emit(AiPanelEvent::FlowAction(FlowAction::Pause)),
            FlowPhase::Paused if !self.flow_ui.adjust => {
                cx.emit(AiPanelEvent::FlowAction(FlowAction::Resume))
            }
            _ => {}
        }
    }

    pub(super) fn flow_primary(&mut self, submit: bool, w: &mut Window, cx: &mut Context<Self>) {
        let Some(flow) = &self.state.flow else { return };
        if self.section != Section::Steps {
            return;
        }
        let field = self.flow_ui.input.read(cx);
        if submit && !field.focus_handle.is_focused(w) {
            return;
        }
        let text = field.text();
        let Some(action) = primary(flow, self.flow_ui.adjust, submit.then_some(text.as_str()))
        else {
            return;
        };
        if self.flow_ui.adjust {
            self.flow_ui.adjust = false;
            self.flow_ui.load_input(flow, cx);
        }
        self.focus_handle.focus(w);
        cx.emit(AiPanelEvent::FlowAction(action));
        cx.notify();
    }
    pub(super) fn move_flow(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some(flow) = &self.state.flow else { return };
        if self.flow_ui.detail {
            let mut off = self.flow_ui.detail_scroll.offset();
            off.y -= px(ROW_HEIGHT * delta as f32);
            self.flow_ui.detail_scroll.set_offset(off);
        } else {
            self.flow_ui.index = self
                .flow_ui
                .index
                .saturating_add_signed(delta)
                .min(flow.steps.len().saturating_sub(1));
            self.flow_ui.steps.scroll_to_item(self.flow_ui.index);
        }
        cx.notify();
    }
    pub(super) fn open_step(&mut self, cx: &mut Context<Self>) {
        self.flow_ui.detail = !self.flow_ui.detail;
        if !self.flow_ui.detail {
            self.flow_ui.steps.scroll_to_item(self.flow_ui.index);
        }
        self.flow_ui.detail_scroll.set_offset(point(px(0.), px(0.)));
        cx.notify();
    }
}

impl AiPanel {
    pub(super) fn steps_view(&self, cx: &Context<Self>) -> AnyElement {
        let Some(flow) = &self.state.flow else {
            return div().into_any_element();
        };
        let Some(active) = flow.steps.get(self.flow_ui.index) else {
            return div().into_any_element();
        };
        let index = self.flow_ui.index;
        let base = div()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .text_size(px(11.));
        if self.flow_ui.detail {
            return base
                .child(
                    div()
                        .flex()
                        .px_3()
                        .h(px(30.))
                        .items_center()
                        .gap_3()
                        .flex_none()
                        .child(
                            control("flow-list", tr::agents::BACK_TO_STEPS.get(), true)
                                .on_click(cx.listener(|p, _, _, cx| p.open_step(cx))),
                        )
                        .child(active.step.role.label())
                        .child(
                            div()
                                .text_color(rgb(provider_color(&active.step)))
                                .child(provider_label(&active.step)),
                        )
                        .child(
                            div().text_color(rgb(MUTED)).child(
                                tr::agents::StepUsage {
                                    duration: &(board::duration(active.seconds)),
                                    tokens: &active.tokens,
                                }
                                .render(),
                            ),
                        ),
                )
                .child(
                    div()
                        .id("flow-detail")
                        .flex_1()
                        .min_h_0()
                        .px_3()
                        .py_1()
                        .overflow_y_scroll()
                        .track_scroll(&self.flow_ui.detail_scroll)
                        .whitespace_normal()
                        .when(!active.step.instruction.is_empty(), |v| {
                            v.child(
                                div()
                                    .text_color(rgb(MUTED))
                                    .child(active.step.instruction.clone()),
                            )
                        })
                        .child(if active.detail.is_empty() {
                            step_style(active.status).1.to_owned()
                        } else {
                            active.detail.clone()
                        }),
                )
                .into_any_element();
        }
        let limit = budget_text(flow.template.token_limit);
        let tokens = flow.tokens;
        base.child(
            div()
                .flex()
                .px_3()
                .h(px(28.))
                .flex_none()
                .items_center()
                .gap_3()
                .border_b_1()
                .border_color(rgb(LINE))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(flow.template.name.clone()),
                )
                .child(
                    div()
                        .text_color(rgb(MUTED))
                        .child(tr::agents::DETAILS.get()),
                )
                .child(
                    div()
                        .text_color(rgb(if limited(flow) { YELLOW } else { MUTED }))
                        .child(
                            tr::agents::TokenBudget {
                                limit: &limit,
                                tokens: &tokens,
                            }
                            .render(),
                        ),
                ),
        )
        .child(
            div()
                .id("flow-steps")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(&self.flow_ui.steps)
                .children(flow.steps.iter().enumerate().map(|(i, row)| {
                    let (glyph, status, color) = step_style(row.status);
                    let color = if i == flow.index && waiting(flow.phase) {
                        YELLOW
                    } else {
                        color
                    };
                    let status = if i == flow.index && waiting(flow.phase) {
                        phase_label(flow.phase)
                    } else {
                        status
                    };
                    div()
                        .id(("flow-row", i))
                        .flex()
                        .items_center()
                        .px_3()
                        .gap_3()
                        .h(px(if self.panel_height < 420. { 27. } else { 36. }))
                        .border_l_2()
                        .border_color(rgb(if i == index { ACCENT } else { BASE }))
                        .cursor_pointer()
                        .when(i == index, |el| el.bg(rgb(0x223542)))
                        .when(i != index, |el| el.hover(|el| el.bg(rgb(0x253441))))
                        .child(div().w(px(17.)).text_color(rgb(color)).child(glyph))
                        .child(
                            div()
                                .w(px(92.))
                                .text_color(rgb(provider_color(&row.step)))
                                .child(provider_label(&row.step)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(12.))
                                .text_color(rgb(
                                    if row.status == StepStatus::Pending && i != flow.index {
                                        MUTED
                                    } else {
                                        TEXT
                                    },
                                ))
                                .child(row.step.role.label()),
                        )
                        .child(
                            div()
                                .w(px(130.))
                                .truncate()
                                .text_color(rgb(color))
                                .child(status),
                        )
                        .child(div().w(px(88.)).text_right().text_color(rgb(MUTED)).child(
                            if row.tokens == 0 {
                                "—".into()
                            } else {
                                tr::agents::tokens(&row.tokens)
                            },
                        ))
                        .child(div().w(px(70.)).text_right().text_color(rgb(MUTED)).child(
                            if row.status == StepStatus::Pending {
                                "—".into()
                            } else {
                                board::duration(row.seconds)
                            },
                        ))
                        .on_click(cx.listener(move |panel, _, w, cx| {
                            panel.focus_handle.focus(w);
                            panel.flow_ui.index = i;
                            panel.open_step(cx);
                        }))
                }))
                .child(
                    div()
                        .flex()
                        .h(px(28.))
                        .gap_3()
                        .items_center()
                        .px_3()
                        .border_t_1()
                        .border_color(rgb(LINE))
                        .text_color(rgb(MUTED))
                        .child(div().w(px(17.)).child(
                            if self.state.status == AiTaskStatus::Applied {
                                "✓"
                            } else {
                                "○"
                            },
                        ))
                        .child(div().w(px(92.)).child(tr::agents::YOU.get()))
                        .child(if self.state.status == AiTaskStatus::Applied {
                            tr::agents::APPLIED.get()
                        } else {
                            tr::agents::MANUAL_APPLY.get()
                        })
                        .when(
                            !self.state.in_flow() && !self.state.changes.is_empty(),
                            |v| {
                                v.child(
                                    control("flow-open-diff", tr::agents::OPEN_DIFF.get(), true)
                                        .on_click(cx.listener(|p, _, w, cx| {
                                            p.focus_handle.focus(w);
                                            p.open_selected_change(cx);
                                        })),
                                )
                            },
                        ),
                ),
        )
        .into_any_element()
    }

    pub(super) fn flow_footer(&self, cx: &Context<Self>) -> AnyElement {
        let Some(flow) = &self.state.flow else {
            return div().into_any_element();
        };
        let Some(step) = flow.steps.get(flow.index) else {
            return div().into_any_element();
        };
        let adjust = self.flow_ui.adjust;
        let test = flow.phase == FlowPhase::Check;
        let budget = limited(flow);
        let editing = adjust || (test && cfg!(target_os = "macos")) || budget;
        let field = self.flow_ui.input.read(cx).text();
        let same = {
            let id = self.state.task_id.clone();
            let phase = flow.phase;
            let index = flow.index;
            move |p: &AiPanel| {
                p.state.task_id == id
                    && p.state
                        .flow
                        .as_ref()
                        .is_some_and(|f| f.index == index && f.phase == phase)
            }
        };
        let details = if adjust {
            tr::agents::INTERVENTION_HINT.get().into()
        } else if test {
            tr::agents::LOCAL_CHECK_NOTICE.get().into()
        } else if budget {
            tr::agents::limit_reached_hint(&flow.tokens)
        } else if flow.pause_requested {
            tr::agents::PAUSE_PENDING.get().into()
        } else {
            flow.reason.clone()
        };
        let button = if adjust {
            tr::common::REPLACE.get()
        } else if budget {
            tr::agents::SET_LIMIT.get()
        } else if test {
            tr::agents::RUN_TEST.get()
        } else if flow.phase == FlowPhase::Active {
            if flow.pause_requested {
                tr::agents::KEEP_RUNNING.get()
            } else {
                tr::agents::PAUSE.get()
            }
        } else if flow.phase == FlowPhase::Paused {
            tr::agents::RESUME.get()
        } else {
            tr::common::RETRY.get()
        };
        let enabled = primary(flow, adjust, editing.then_some(field.as_str())).is_some();
        let edit_guard = same.clone();
        let primary_guard = same.clone();
        let skip_guard = same.clone();
        let id = self.state.task_id.clone();
        div()
            .flex_none()
            .flex()
            .flex_col()
            .px_3()
            .border_t_1()
            .border_color(rgb(LINE))
            .text_size(px(11.))
            .when(!details.is_empty(), |v| {
                v.child(
                    div()
                        .id("flow-reason")
                        .text_color(rgb(YELLOW))
                        .truncate()
                        .child(details.clone())
                        .tooltip(move |_, cx| cx.new(|_| PanelHint(details.clone())).into()),
                )
            })
            .child(
                div()
                    .h(px(36.))
                    .flex()
                    .gap_2()
                    .items_center()
                    .when(editing, |v| {
                        v.child(
                            div()
                                .h(px(28.))
                                .rounded(px(4.))
                                .min_w_0()
                                .flex_1()
                                .border_1()
                                .border_color(rgb(ACCENT))
                                .bg(rgb(PANEL))
                                .px_2()
                                .child(self.flow_ui.input.clone()),
                        )
                    })
                    .when(!editing, |v| {
                        v.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color(rgb(MUTED))
                                .child(format!(
                                    "{} · {}",
                                    step.step.role.label(),
                                    phase_label(flow.phase)
                                )),
                        )
                    })
                    .when(
                        matches!(flow.phase, FlowPhase::Paused | FlowPhase::Blocked)
                            && !local(&step.step),
                        |v| {
                            v.child(
                                control(
                                    "flow-edit",
                                    if adjust {
                                        tr::common::BACK.get()
                                    } else {
                                        tr::agents::INSTRUCTION.get()
                                    },
                                    true,
                                )
                                .on_click(cx.listener(
                                    move |p, _, w, cx| {
                                        if edit_guard(p) {
                                            p.adjust_flow(w, cx);
                                        }
                                    },
                                )),
                            )
                        },
                    )
                    .when(!adjust && waiting(flow.phase), |v| {
                        v.child(control("flow-skip", tr::common::SKIP.get(), true).on_click(
                            cx.listener(move |p, _, w, cx| {
                                if skip_guard(p) {
                                    p.focus_handle.focus(w);
                                    cx.emit(AiPanelEvent::FlowAction(FlowAction::Skip));
                                }
                            }),
                        ))
                    })
                    .child(
                        kit::button(
                            "flow-primary",
                            if !enabled {
                                Tone::Disabled
                            } else if flow.phase == FlowPhase::Active {
                                Tone::Active
                            } else {
                                Tone::Primary
                            },
                        )
                        .when(enabled, |b| b.tab_index(0))
                        .child(format!(
                            "{button}{}",
                            if editing {
                                hotkey!("  ⌘", "  Ctrl+", "↵")
                            } else {
                                ""
                            }
                        ))
                        .on_click(cx.listener(move |p, _, w, cx| {
                            if enabled
                                && primary_guard(p)
                                && p.flow_ui.adjust == adjust
                                && field == p.flow_ui.input.read(cx).text()
                            {
                                p.section = Section::Steps;
                                if editing {
                                    p.flow_ui.input.read(cx).focus_handle.focus(w);
                                }
                                p.flow_primary(editing, w, cx);
                            }
                        })),
                    )
                    .when(!adjust, |v| {
                        v.child(
                            control("flow-stop", tr::common::STOP.get(), true)
                                .text_color(rgb(RED))
                                .on_click(cx.listener(move |p, _, w, cx| {
                                    if id == p.state.task_id && p.state.in_flow() {
                                        p.focus_handle.focus(w);
                                        cx.emit(AiPanelEvent::FlowAction(FlowAction::Stop));
                                    }
                                })),
                        )
                    }),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AiPanelState, AiTaskStatus, FlowAction, FlowPhase, FlowState, MAX_TOKENS, Provider,
        StepStatus, Template, primary,
    };

    fn plan() -> FlowState {
        FlowState::new(Template::presets(Provider::Codex).remove(1)).unwrap()
    }
    #[test]
    fn local_tests_require_explicit_nonempty_input() {
        let mut f = plan();
        f.phase = FlowPhase::Check;
        f.template.command = "pre-filled".into();
        assert_eq!(primary(&f, false, Some("echo x")), None);
        f.index = f.steps.len() - 1;
        assert_eq!(primary(&f, false, None), None);
        assert_eq!(primary(&f, false, Some("  ")), None);
        assert_eq!(primary(&f, false, Some("echo a\necho b")), None);
        assert_eq!(
            primary(&f, false, Some("echo x")),
            cfg!(target_os = "macos").then(|| FlowAction::RunCheck("echo x".into()))
        );
        assert_eq!(primary(&f, true, Some("do not send")), None);
    }
    #[test]
    fn token_gate_and_failed_step_have_different_actions() {
        let mut f = plan();
        f.phase = FlowPhase::Blocked;
        f.template.token_limit = 25;
        f.tokens = 29;
        for text in ["", "23", "29", "-1", &(MAX_TOKENS + 1).to_string()] {
            assert_eq!(primary(&f, false, Some(text)), None);
        }
        assert_eq!(
            primary(&f, false, Some("30")),
            Some(FlowAction::RaiseLimit(30))
        );
        assert_eq!(
            primary(&f, false, Some("0")),
            Some(FlowAction::RaiseLimit(0))
        );
        f.steps[0].status = StepStatus::Failed;
        assert_eq!(primary(&f, false, None), Some(FlowAction::Retry));
        assert_eq!(
            primary(&f, true, Some("try again")),
            Some(FlowAction::Intervene("try again".into()))
        );
    }
    #[test]
    fn manual_gates_block_applying_an_incomplete_result() {
        let flow = plan();
        let mut state = AiPanelState {
            status: AiTaskStatus::Completed,
            workspace_available: true,
            flow: Some(flow),
            ..Default::default()
        };
        for phase in [
            FlowPhase::Paused,
            FlowPhase::Blocked,
            FlowPhase::Active,
            FlowPhase::Check,
        ] {
            state.flow.as_mut().unwrap().phase = phase;
            assert!(state.in_flow());
            assert!(!state.selectable());
        }
        state.flow.as_mut().unwrap().phase = FlowPhase::Ready;
        assert!(state.selectable());
    }
}
