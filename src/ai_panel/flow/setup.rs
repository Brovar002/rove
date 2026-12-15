//! The workflow picker and its editor replace the panel in place. Editing is
//! local to this view; only an explicit save changes the persistent template.
use super::*;
use crate::pipeline::{MAX_ROUNDS, MAX_STEPS, MAX_TEMPLATES};

const ROLES: [Role; 5] = [
    Role::Plan,
    Role::Implement,
    Role::Review,
    Role::Fix,
    Role::Test,
];

pub(in crate::ai_panel) struct Setup {
    index: usize,
    items: Vec<Template>,
    first_custom: usize,
    list: ScrollHandle,
    editor: Option<Editor>,
    confirm_delete: bool,
    problem: String,
}
impl Setup {
    pub(super) fn new(state: &AiPanelState) -> Self {
        let mut items = Template::presets(state.provider);
        let first_custom = items.len() + 2;
        items.extend(state.templates.iter().cloned());
        let index = state
            .flow_draft
            .as_ref()
            .and_then(|current| {
                items
                    .iter()
                    .position(|t| t.name == current.name || t == current)
            })
            .map(|n| n + 2)
            .unwrap_or(usize::from(state.auto_review.is_some()));
        let list = ScrollHandle::new();
        list.scroll_to_item(index);
        Self {
            index,
            items,
            first_custom,
            list,
            editor: None,
            confirm_delete: false,
            problem: String::new(),
        }
    }
    fn selected(&self) -> Option<&Template> {
        self.items.get(self.index.checked_sub(2)?)
    }
    fn custom(&self) -> bool {
        self.index >= self.first_custom
    }
    fn name(&self, i: usize) -> String {
        match i {
            0 => tr::agents::SINGLE_AGENT.get().into(),
            1 => tr::agents::AUTO_REVIEW.get().into(),
            _ => self.items[i - 2].name.clone(),
        }
    }
    fn select(&mut self, n: usize, cx: &mut Context<AiPanel>) {
        self.confirm_delete = false;
        self.problem.clear();
        if let Some(edit) = &mut self.editor {
            edit.index = n.min(edit.plan.steps.len() - 1);
            edit.update_step(cx);
        } else {
            self.index = n.min(self.items.len() + 1);
        }
        self.list.scroll_to_item(self.current());
        cx.notify();
    }
    fn current(&self) -> usize {
        self.editor.as_ref().map_or(self.index, |e| e.index)
    }
}
struct Editor {
    index: usize,
    original: Option<String>,
    plan: Template,
    name: Entity<TextInput>,
    instruction: Entity<TextInput>,
    limit: Entity<TextInput>,
    _subs: Vec<Subscription>,
}
impl Editor {
    fn new(plan: Template, custom: bool, w: &mut Window, cx: &mut Context<AiPanel>) -> Self {
        let mut subscriptions = Vec::new();
        let mut input = |hint: &'static str, text: String| {
            let field = cx.new(|cx| {
                let mut field = TextInput::new(hint, cx);
                field.focus_handle = field.focus_handle.clone().tab_index(0).tab_stop(true);
                field.set_text(text, cx);
                field
            });
            subscriptions.push(cx.subscribe_in(&field, w, |p, _, event, w, cx| {
                match event {
                    InputEvent::Changed(_) => {
                        if let Some(setup) = &mut p.flow_ui.setup {
                            setup.problem.clear();
                        }
                    }
                    InputEvent::Submitted(_) | InputEvent::Cancelled => p.focus_handle.focus(w),
                }
                cx.notify()
            }));
            field
        };
        let original = custom.then(|| plan.name.clone());
        let name = input(
            tr::agents::WORKFLOW_NAME.get(),
            original.clone().unwrap_or_default(),
        );
        let instruction = input("", String::new());
        let limit = input("0", plan.token_limit.to_string());
        let editor = Self {
            index: 0,
            original,
            plan,
            name,
            instruction,
            limit,
            _subs: subscriptions,
        };
        editor.update_step(cx);
        editor
    }
    fn flush(&mut self, cx: &App) {
        let s = &mut self.plan.steps[self.index];
        let value = self.instruction.read(cx).text();
        if local(s) {
            self.plan.command = value
        } else {
            s.instruction = value
        }
    }
    fn update_step(&self, cx: &mut Context<AiPanel>) {
        let s = &self.plan.steps[self.index];
        let (text, hint) = if local(s) {
            (
                self.plan.command.clone(),
                tr::agents::COMMAND_CONFIRMATION_HINT.get(),
            )
        } else {
            (
                s.instruction.clone(),
                tr::agents::INSTRUCTION_PLACEHOLDER.get(),
            )
        };
        self.instruction.update(cx, |field, cx| {
            field.set_text(text, cx);
            field.set_placeholder(hint, cx);
        });
    }
    fn collect(&mut self, state: &AiPanelState, cx: &App) -> Result<Template, String> {
        self.flush(cx);
        let mut plan = self.plan.clone();
        plan.name = self.name.read(cx).text().trim().to_owned();
        let text = self.limit.read(cx).text();
        plan.token_limit = if text.trim().is_empty() {
            0
        } else {
            text.trim()
                .parse::<u64>()
                .map_err(|_| tr::agents::INVALID_TOKEN_LIMIT.get())?
        };
        if !plan.steps.iter().any(local) {
            plan.command.clear();
        }
        plan.validate()?;
        if plan.reserved_name() {
            return Err(tr::agents::WORKFLOW_COPY_NAME.get().into());
        }
        let normalized = plan.name.to_lowercase();
        if !self
            .original
            .as_ref()
            .is_some_and(|s| s.to_lowercase() == normalized)
        {
            if state
                .templates
                .iter()
                .any(|t| t.name.to_lowercase() == normalized)
            {
                return Err(tr::agents::DUPLICATE_WORKFLOW_NAME.get().into());
            }
            if state.templates.len() >= MAX_TEMPLATES {
                return Err(tr::agents::WORKFLOW_LIMIT_REACHED.get().into());
            }
        }
        Ok(plan)
    }
}
enum EditAction {
    Add,
    Remove,
    Move(isize),
    Role(Role),
    NextRole,
    Provider(Option<Provider>),
    Rounds(u8),
}

impl AiPanel {
    fn next_edit_field(&self, w: &mut Window, cx: &App, back: bool) {
        if let Some(editor) = self.flow_ui.setup.as_ref().and_then(|s| s.editor.as_ref()) {
            let fields = [&editor.name, &editor.instruction, &editor.limit];
            let next = fields
                .iter()
                .position(|f| f.read(cx).focus_handle.is_focused(w))
                .map_or(if back { 2 } else { 0 }, |i| {
                    (i + if back { 2 } else { 1 }) % 3
                });
            fields[next].read(cx).focus_handle.focus(w);
        }
    }

    fn edit_action(&mut self, action: EditAction, w: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = &mut self.flow_ui.setup else {
            return;
        };
        let Some(ed) = &mut s.editor else { return };
        ed.flush(cx);
        let list = &mut ed.plan.steps;
        let i = ed.index;
        match action {
            EditAction::Add if list.len() < MAX_STEPS => {
                let provider = list[i].provider;
                list.insert(i + 1, Step::new(Role::Review, provider.other()));
                ed.index += 1;
            }
            EditAction::Remove if list.len() > 1 => {
                list.remove(i);
                ed.index = i.min(list.len() - 1);
            }
            EditAction::Move(by) => {
                ed.index = i.saturating_add_signed(by).min(list.len() - 1);
                list.swap(i, ed.index);
            }
            EditAction::Role(role) => list[i].role = role,
            EditAction::NextRole => {
                let role = ROLES.iter().position(|r| *r == list[i].role).unwrap_or(0);
                list[i].role = ROLES[(role + 1) % ROLES.len()];
            }
            EditAction::Provider(who) if !local(&list[i]) => {
                list[i].provider = who.unwrap_or_else(|| list[i].provider.other())
            }
            EditAction::Rounds(n) => ed.plan.rounds = n,
            _ => return,
        }
        let current = ed.index;
        s.select(current, cx);
        self.focus_handle.focus(w);
    }
    fn edit_selected(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = &mut self.flow_ui.setup else {
            return;
        };
        if s.editor.is_some() {
            return;
        }
        let plan = s.selected().cloned().unwrap_or_else(|| {
            let mut first = Template::presets(self.state.provider).remove(0);
            if s.index == 0 {
                first.steps.truncate(1);
            }
            first
        });
        let editor = Editor::new(plan, s.custom(), w, cx);
        editor.name.read(cx).focus_handle.focus(w);
        s.editor = Some(editor);
        s.select(0, cx);
    }
    fn choose(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = &mut self.flow_ui.setup else {
            return;
        };
        if self.state.status != AiTaskStatus::Draft {
            return;
        }
        if s.confirm_delete {
            if let Some(t) = s.selected() {
                cx.emit(AiPanelEvent::DeleteFlow(t.name.clone()));
            }
        } else if let Some(ed) = &mut s.editor {
            match ed.collect(&self.state, cx) {
                Ok(template) => cx.emit(AiPanelEvent::SaveFlow(template)),
                Err(problem) => {
                    s.problem = problem;
                    cx.notify();
                    return;
                }
            }
        } else if s.index == 1 {
            cx.emit(AiPanelEvent::SetAutoReview(Some(
                self.state.provider.other(),
            )));
        } else {
            cx.emit(AiPanelEvent::SetFlow(s.selected().cloned()));
        }
        self.flow_ui.setup = None;
        self.focus_prompt(w, cx);
        cx.notify()
    }
    fn setup_back(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = &mut self.flow_ui.setup else {
            return;
        };
        if s.confirm_delete || s.editor.is_some() {
            s.editor = None;
            s.select(s.index, cx);
            self.focus_handle.focus(w);
        } else {
            self.flow_ui.setup = None;
            self.focus_prompt(w, cx);
        }
        cx.notify();
    }
    fn setup_step(
        &mut self,
        n: Option<usize>,
        delta: isize,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(s) = &mut self.flow_ui.setup else {
            return;
        };
        if let Some(ed) = &mut s.editor {
            ed.flush(cx);
        }
        s.select(
            n.unwrap_or_else(|| s.current().saturating_add_signed(delta)),
            cx,
        );
        self.focus_handle.focus(w);
    }
    fn ask_delete(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = &mut self.flow_ui.setup else {
            return;
        };
        if s.editor.is_some() {
            self.edit_action(EditAction::Remove, w, cx);
        } else if s.custom() {
            s.confirm_delete = true;
            cx.notify();
        }
    }
}

impl AiPanel {
    pub(in crate::ai_panel) fn setup_screen(&self, cx: &Context<Self>) -> AnyElement {
        let s = self.flow_ui.setup.as_ref().unwrap();
        let edit = s.editor.is_some();
        let count = s
            .editor
            .as_ref()
            .map_or_else(|| s.items.len() + 2, |ed| ed.plan.steps.len());
        let title = if edit {
            tr::agents::EDIT_WORKFLOW.get()
        } else {
            tr::agents::WORKFLOWS.get()
        };
        let accept = if edit {
            tr::agents::SAVE_AND_SELECT.get()
        } else if s.confirm_delete {
            tr::agents::DELETE_HINT.get()
        } else {
            tr::agents::SELECT.get()
        };
        let hint = if !s.problem.is_empty() {
            s.problem.clone()
        } else if s.confirm_delete {
            tr::agents::delete_workflow_confirm(&s.name(s.index))
        } else if edit {
            tr::agents::STEP_EDITOR_KEYS.get().into()
        } else {
            tr::agents::WORKFLOW_PICKER_KEYS.get().into()
        };
        div()
            .id("flow-dialog")
            .key_context("RoveAI RoveFlowSetup")
            .track_focus(&self.focus_handle)
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(rgb(PANEL))
            .font_family(crate::platform::MONO_FONT)
            .text_size(px(11.))
            .text_color(rgb(TEXT))
            .on_action(cx.listener(|p, _: &ClosePanel, w, cx| p.setup_back(w, cx)))
            .on_action(cx.listener(|p, _: &Workflow, w, cx| p.setup_back(w, cx)))
            .on_action(cx.listener(|p, _: &ScrollUp, w, cx| p.setup_step(None, -1, w, cx)))
            .on_action(cx.listener(|p, _: &ScrollDown, w, cx| p.setup_step(None, 1, w, cx)))
            .on_action(cx.listener(|p, _: &OpenSelectedChange, w, cx| {
                if p.flow_ui.setup.as_ref().is_some_and(|s| s.editor.is_none()) {
                    p.choose(w, cx)
                }
            }))
            .on_action(cx.listener(|p, _: &Save, w, cx| {
                if p.flow_ui.setup.as_ref().is_some_and(|s| s.editor.is_some()) {
                    p.choose(w, cx)
                }
            }))
            .on_action(cx.listener(|p, _: &Edit, w, cx| p.edit_selected(w, cx)))
            .on_action(cx.listener(|p, _: &RemoveStep, w, cx| p.ask_delete(w, cx)))
            .on_action(cx.listener(|p, _: &AddStep, w, cx| p.edit_action(EditAction::Add, w, cx)))
            .on_action(
                cx.listener(|p, _: &StepUp, w, cx| p.edit_action(EditAction::Move(-1), w, cx)),
            )
            .on_action(
                cx.listener(|p, _: &StepDown, w, cx| p.edit_action(EditAction::Move(1), w, cx)),
            )
            .on_action(
                cx.listener(|p, _: &NextSection, w, cx| p.edit_action(EditAction::NextRole, w, cx)),
            )
            .on_action(cx.listener(|p, _: &SwitchProvider, w, cx| {
                p.edit_action(EditAction::Provider(None), w, cx)
            }))
            .on_action(cx.listener(|p, _: &FocusComposer, w, cx| {
                if let Some(ed) = p.flow_ui.setup.as_ref().and_then(|s| s.editor.as_ref()) {
                    ed.instruction.read(cx).focus_handle.focus(w);
                }
            }))
            .on_action(
                cx.listener(|p, _: &OneSlot, w, cx| p.edit_action(EditAction::Rounds(1), w, cx)),
            )
            .on_action(
                cx.listener(|p, _: &TwoSlots, w, cx| p.edit_action(EditAction::Rounds(2), w, cx)),
            )
            .on_action(
                cx.listener(|p, _: &ThreeSlots, w, cx| p.edit_action(EditAction::Rounds(3), w, cx)),
            )
            .on_action(cx.listener(|p, _: &FocusNext, w, cx| p.next_edit_field(w, cx, false)))
            .on_action(cx.listener(|p, _: &FocusPrevious, w, cx| p.next_edit_field(w, cx, true)))
            .child(
                div()
                    .h(px(36.))
                    .flex_none()
                    .px_3()
                    .flex()
                    .gap_2()
                    .items_center()
                    .border_b_1()
                    .border_color(rgb(LINE))
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(13.))
                            .font_weight(FontWeight::MEDIUM)
                            .child(title),
                    )
                    .when(!edit && !s.confirm_delete, |v| {
                        v.when(s.custom(), |v| {
                            v.child(
                                control("flow-delete", tr::agents::DELETE.get(), true)
                                    .on_click(cx.listener(|p, _, w, cx| p.ask_delete(w, cx))),
                            )
                        })
                        .child(
                            control(
                                "flow-edit",
                                if s.custom() {
                                    tr::agents::EDIT_HINT.get()
                                } else {
                                    tr::agents::CUSTOMIZE_HINT.get()
                                },
                                true,
                            )
                            .on_click(cx.listener(|p, _, w, cx| p.edit_selected(w, cx))),
                        )
                    })
                    .child(
                        control("flow-back", tr::common::BACK_HINT.get(), true)
                            .on_click(cx.listener(|p, _, w, cx| p.setup_back(w, cx))),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(
                        div()
                            .flex_none()
                            .w(px(board::RAIL))
                            .flex()
                            .flex_col()
                            .border_r_1()
                            .border_color(rgb(LINE))
                            .child(
                                div()
                                    .id("flow-options")
                                    .flex_1()
                                    .min_h_0()
                                    .overflow_y_scroll()
                                    .track_scroll(&s.list)
                                    .children((0..count).map(|i| {
                                        let selected = s.current() == i;
                                        let (name, tag) = if let Some(ed) = &s.editor {
                                            let step = &ed.plan.steps[i];
                                            (
                                                format!("{:02}  {}", i + 1, step.role.label()),
                                                provider_label(step),
                                            )
                                        } else {
                                            (
                                                s.name(i),
                                                if i >= s.first_custom {
                                                    tr::agents::CUSTOM.get()
                                                } else {
                                                    ""
                                                },
                                            )
                                        };
                                        div()
                                            .id(("flow-option", i))
                                            .h(px(if self.panel_height < 420. { 30. } else { 40. }))
                                            .text_size(px(12.))
                                            .px_3()
                                            .flex()
                                            .gap_2()
                                            .items_center()
                                            .border_l_2()
                                            .border_color(rgb(if selected {
                                                ACCENT
                                            } else {
                                                PANEL
                                            }))
                                            .cursor_pointer()
                                            .when(selected, |v| {
                                                v.bg(rgb(0x223542)).text_color(rgb(ACCENT))
                                            })
                                            .when(!selected, |v| v.hover(|s| s.bg(rgb(0x1b2a34))))
                                            .child(div().flex_1().min_w_0().truncate().child(name))
                                            .child(div().text_color(rgb(MUTED)).child(tag))
                                            .on_click(cx.listener(move |p, _, w, cx| {
                                                p.setup_step(Some(i), 0, w, cx)
                                            }))
                                    })),
                            )
                            .when(edit, |v| {
                                v.child(
                                    div()
                                        .flex_none()
                                        .flex()
                                        .gap_1()
                                        .px_2()
                                        .py_1()
                                        .child(
                                            control(
                                                "flow-add",
                                                tr::agents::ADD_STEP.get(),
                                                count < MAX_STEPS,
                                            )
                                            .on_click(
                                                cx.listener(|p, _, w, cx| {
                                                    p.edit_action(EditAction::Add, w, cx)
                                                }),
                                            ),
                                        )
                                        .child(control("flow-remove", "−", count > 1).on_click(
                                            cx.listener(|p, _, w, cx| {
                                                p.edit_action(EditAction::Remove, w, cx)
                                            }),
                                        ))
                                        .child(control("flow-up", "↑", s.current() > 0).on_click(
                                            cx.listener(|p, _, w, cx| {
                                                p.edit_action(EditAction::Move(-1), w, cx)
                                            }),
                                        ))
                                        .child(
                                            control("flow-down", "↓", s.current() + 1 < count)
                                                .on_click(cx.listener(|p, _, w, cx| {
                                                    p.edit_action(EditAction::Move(1), w, cx)
                                                })),
                                        ),
                                )
                            }),
                    )
                    .child(
                        div()
                            .id("flow-sample")
                            .flex_1()
                            .min_w_0()
                            .bg(rgb(BASE))
                            .overflow_y_scroll()
                            .child(if let Some(e) = &s.editor {
                                self.editor_view(e, cx)
                            } else {
                                self.template_view(s)
                            }),
                    ),
            )
            .child(
                div()
                    .h(px(36.))
                    .flex_none()
                    .px_3()
                    .flex()
                    .gap_2()
                    .items_center()
                    .border_t_1()
                    .border_color(rgb(LINE))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(rgb(if s.problem.is_empty() && !s.confirm_delete {
                                MUTED
                            } else {
                                YELLOW
                            }))
                            .child(hint),
                    )
                    .child(
                        kit::button(
                            "flow-accept",
                            if s.confirm_delete {
                                Tone::Danger
                            } else {
                                Tone::Primary
                            },
                        )
                        .tab_index(0)
                        .child(accept)
                        .on_click(cx.listener(|p, _, w, cx| p.choose(w, cx))),
                    ),
            )
            .into_any_element()
    }

    fn template_view(&self, s: &Setup) -> AnyElement {
        let provider = self.state.provider;
        let mut view = div()
            .flex()
            .flex_col()
            .px(px(20.))
            .py(px(if self.panel_height > 420. { 18. } else { 8. }))
            .gap_2()
            .child(
                div()
                    .text_size(px(14.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(s.name(s.index)),
            );
        let Some(template) = s.selected() else {
            let text = if s.index == 0 {
                tr::agents::task_notice(&provider.label())
            } else {
                tr::agents::ReviewNotice {
                    provider: &provider.label(),
                    reviewer: &(provider.other().label()),
                }
                .render()
            };
            let step = |icon, agent: Provider, action: &'static str| {
                div()
                    .flex()
                    .gap_3()
                    .items_center()
                    .h(px(32.))
                    .child(kit::glyph(icon, coordination::tone(agent)))
                    .child(
                        div()
                            .w(px(90.))
                            .text_color(rgb(coordination::tone(agent)))
                            .child(agent.label()),
                    )
                    .child(action)
            };
            return view
                .child(div().text_color(rgb(MUTED)).whitespace_normal().child(text))
                .child(step(Icon::Code, provider, tr::agents::ISOLATED_COPY.get()))
                .when(s.index == 1, |v| {
                    v.child(step(
                        Icon::Search,
                        provider.other(),
                        tr::agents::READ_ONLY_REVIEW.get(),
                    ))
                })
                .child(
                    div()
                        .border_t_1()
                        .border_color(rgb(LINE))
                        .pt_2()
                        .flex()
                        .items_center()
                        .gap_3()
                        .child(kit::glyph(Icon::Check, GREEN))
                        .child(
                            div()
                                .w(px(90.))
                                .text_color(rgb(GREEN))
                                .child(tr::agents::YOU.get()),
                        )
                        .child(tr::agents::CHOOSE_EDITS.get()),
                )
                .into_any_element();
        };
        view = view.child(
            div()
                .text_color(rgb(MUTED))
                .whitespace_normal()
                .child(draft_summary(template)),
        );
        view.children(template.expanded().iter().enumerate().map(|(i, step)| {
            let note = if local(step) {
                if template.command.is_empty() {
                    tr::agents::REQUIRES_CONFIRMATION.get().into()
                } else {
                    template.command.clone()
                }
            } else if step.instruction.is_empty() {
                if step.role.read_only() {
                    tr::agents::READ_ONLY.get().to_owned()
                } else {
                    tr::agents::EDIT_ACCESS.get().to_owned()
                }
            } else {
                step.instruction.clone()
            };
            div()
                .h(px(if self.panel_height > 420. { 32. } else { 27. }))
                .flex_none()
                .flex()
                .gap_2()
                .items_center()
                .border_b_1()
                .border_color(rgb(LINE))
                .child(div().text_color(rgb(MUTED)).child(format!("{:02}", i + 1)))
                .child(
                    div()
                        .w(px(90.))
                        .text_color(rgb(provider_color(step)))
                        .child(provider_label(step)),
                )
                .child(div().w(px(120.)).child(step.role.label()))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(rgb(MUTED))
                        .child(note),
                )
        }))
        .child(
            div()
                .text_color(rgb(MUTED))
                .child(tr::agents::MANUAL_APPLY_NOTICE.get()),
        )
        .into_any_element()
    }

    fn editor_view(&self, e: &Editor, cx: &Context<Self>) -> AnyElement {
        let step = &e.plan.steps[e.index];
        let field = |input: &Entity<TextInput>| {
            div()
                .flex_1()
                .min_w_0()
                .h(px(26.))
                .px_2()
                .border_1()
                .rounded(px(4.))
                .border_color(rgb(0x476479))
                .bg(rgb(PANEL))
                .child(input.clone())
        };
        let label = |text: &'static str| {
            div()
                .w(px(100.))
                .flex_none()
                .text_color(rgb(MUTED))
                .child(text)
        };
        let row = || {
            div()
                .flex()
                .items_center()
                .gap_1()
                .h(px(if self.panel_height > 420. { 35. } else { 27. }))
        };
        div()
            .flex()
            .flex_col()
            .px_3()
            .py_2()
            .gap_1()
            .child(
                row()
                    .child(label(tr::common::NAME.get()))
                    .child(field(&e.name)),
            )
            .child(row().child(label(tr::agents::ROLE.get())).children(
                ROLES.into_iter().enumerate().map(|(i, role)| {
                    control(("flow-role", i), role.label(), true)
                        .when(step.role == role, |v| {
                            v.bg(rgb(0x223542)).text_color(rgb(ACCENT))
                        })
                        .on_click(cx.listener(move |p, _, w, cx| {
                            p.edit_action(EditAction::Role(role), w, cx)
                        }))
                }),
            ))
            .when(!local(step), |v| {
                v.child(
                    row().child(label(tr::agents::AGENT.get())).children(
                        [Provider::Codex, Provider::Claude]
                            .into_iter()
                            .enumerate()
                            .map(|(i, provider)| {
                                control(("flow-author", i), provider.label(), true)
                                    .when(step.provider == provider, |v| {
                                        v.text_color(rgb(coordination::tone(provider)))
                                            .bg(rgb(PANEL))
                                    })
                                    .on_click(cx.listener(move |p, _, w, cx| {
                                        p.edit_action(EditAction::Provider(Some(provider)), w, cx)
                                    }))
                            }),
                    ),
                )
            })
            .child(
                row()
                    .child(label(if local(step) {
                        tr::agents::COMMAND.get()
                    } else {
                        tr::agents::INSTRUCTION.get()
                    }))
                    .child(field(&e.instruction)),
            )
            .child(
                row()
                    .child(label(tr::agents::TOKEN_LIMIT.get()))
                    .child(field(&e.limit))
                    .child(
                        div()
                            .px_2()
                            .text_color(rgb(MUTED))
                            .child(tr::agents::UNLIMITED_HINT.get()),
                    )
                    .child(label(tr::agents::REVIEW_FIX.get()))
                    .children((1..=MAX_ROUNDS).map(|n| {
                        control(("flow-round", n as usize), n.to_string(), true)
                            .when(e.plan.rounds == n, |v| {
                                v.text_color(rgb(ACCENT)).bg(rgb(PANEL))
                            })
                            .on_click(cx.listener(move |p, _, w, cx| {
                                p.edit_action(EditAction::Rounds(n), w, cx)
                            }))
                    })),
            )
            .child(
                div()
                    .whitespace_normal()
                    .text_color(rgb(MUTED))
                    .child(if local(step) {
                        tr::agents::SAVED_COMMAND_NOTICE.get()
                    } else {
                        tr::agents::WORKFLOW_LIMITS_HINT.get()
                    }),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{AiPanelState, Provider, Setup, Template};
    #[test]
    fn workflow_picker_tracks_custom_and_single_agent_defaults() {
        let mut state = AiPanelState::default();
        assert_eq!(Setup::new(&state).current(), 0);
        state.auto_review = Some(Provider::Claude);
        assert_eq!(Setup::new(&state).current(), 1);
        state.auto_review = None;
        let mut custom = Template::presets(Provider::Codex).remove(1);
        custom.name = "Custom".into();
        state.templates.push(custom.clone());
        state.flow_draft = Some(custom.clone());
        let picker = Setup::new(&state);
        assert!(picker.custom());
        assert_eq!(picker.selected(), Some(&custom));
    }
}
