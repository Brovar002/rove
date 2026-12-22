//! Provider choice, peer review and per-file text hunk navigation.
//! All durable selections and side effects belong to the controller.
use super::*;
use crate::tr;

pub(super) fn tone(provider: Provider) -> u32 {
    match provider {
        Provider::Codex => ACCENT,
        Provider::Claude => 0xe7a987,
    }
}

impl AiPanelState {
    pub(super) fn selectable(&self) -> bool {
        !self.in_flow() && !self.status.is_busy() && !self.review_only && !self.hunk_loading
    }

    pub(super) fn may_apply(&self) -> bool {
        self.can_apply && self.selectable() && self.changes.iter().any(|change| change.selected)
    }

    fn can_pass_result(&self) -> bool {
        !self.in_flow() && self.status == AiTaskStatus::Completed && self.workspace_available
    }

    fn can_review(&self) -> bool {
        self.can_pass_result() && !self.review_only
    }

    fn next_reviewer(&self) -> Option<Provider> {
        self.auto_review.is_none().then(|| self.provider.other())
    }

    fn hunk_selection(&self, index: usize) -> Option<AiPanelEvent> {
        if !self.selectable() || self.hunks.get(index).is_none() {
            return None;
        }
        Some(AiPanelEvent::ToggleHunk {
            key: self.selected_change.clone()?,
            index,
        })
    }

    fn hunk_total(&self) -> usize {
        self.hunks.iter().filter(|h| h.selected).count()
    }
}

impl AiPanel {
    pub(super) fn pick_provider(&self, provider: Provider, cx: &mut Context<Self>) {
        if self.state.status == AiTaskStatus::Draft
            && self.state.flow_draft.is_none()
            && self.state.provider != provider
        {
            cx.emit(AiPanelEvent::SetProvider(provider));
        }
    }

    pub(super) fn review_with_peer(&mut self, cx: &mut Context<Self>) {
        if self.state.status == AiTaskStatus::Draft
            && !self.state.review_only
            && self.state.flow_draft.is_none()
        {
            cx.emit(AiPanelEvent::SetAutoReview(self.state.next_reviewer()));
        } else if self.state.can_review() {
            if self.confirm_review {
                self.confirm_review = false;
                cx.emit(AiPanelEvent::RequestReview(self.state.provider.other()));
            } else {
                self.confirm_review = true;
            }
            cx.notify();
        }
    }

    pub(super) fn hand_off(&mut self, cx: &mut Context<Self>) {
        if self.state.can_pass_result() {
            self.confirm_review = false;
            cx.emit(AiPanelEvent::Handoff(self.state.provider.other()));
            cx.notify();
        }
    }

    pub(super) fn go_parent(&self, cx: &mut Context<Self>) {
        if let Some(parent) = &self.state.parent {
            cx.emit(AiPanelEvent::SelectTask(parent.clone()));
        }
    }

    pub(super) fn step_hunk(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.section != Section::Diff || self.state.hunks.is_empty() || self.state.hunk_loading {
            return;
        }
        let next = self
            .hunk_cursor
            .saturating_add_signed(delta)
            .min(self.state.hunks.len() - 1);
        if next != self.hunk_cursor {
            self.hunk_cursor = next;
            self.rebuild_diff();
            self.diff_scroll.scroll_to_item(0, ScrollStrategy::Top);
            cx.notify();
        }
    }

    pub(super) fn toggle_hunk(&self, cx: &mut Context<Self>) {
        if let Some(event) = self.state.hunk_selection(self.hunk_cursor) {
            cx.emit(event);
        }
    }

    fn provider_button(&self, provider: Provider, cx: &Context<Self>) -> AnyElement {
        let selected = self.state.provider == provider;
        let id = self.state.task_id.clone();
        let color = tone(provider);
        let hint = tr::agents::SWITCH_AGENT_HINT.get();
        div()
            .id(match provider {
                Provider::Codex => "use-codex",
                Provider::Claude => "use-claude",
            })
            .flex_none()
            .h(px(27.))
            .rounded(px(4.))
            .px_3()
            .flex()
            .items_center()
            .cursor_pointer()
            .text_color(rgb(if selected { color } else { MUTED }))
            .when(selected, |v| {
                v.bg(rgb(if provider == Provider::Codex {
                    0x223542
                } else {
                    0x382a26
                }))
                .font_weight(FontWeight::SEMIBOLD)
            })
            .when(!selected, |v| {
                v.hover(move |s| s.bg(rgb(0x1b2a34)).text_color(rgb(color)))
            })
            .child(provider.label())
            .tooltip(move |_, cx| cx.new(|_| PanelHint(hint.into())).into())
            .on_click(cx.listener(move |panel, _, _, cx| {
                if panel.state.task_id == id {
                    panel.pick_provider(provider, cx)
                }
            }))
            .into_any_element()
    }

    fn review_button(&self, cx: &Context<Self>) -> AnyElement {
        let expected = self.state.task_id.clone();
        let peer = self.state.provider.other();
        let draft = self.state.status == AiTaskStatus::Draft;
        let active = if draft {
            self.state.auto_review.is_some()
        } else {
            self.confirm_review
        };
        let (label, hint) = if draft {
            let mark = if active { "[×]" } else { "[ ]" };
            (
                tr::agents::AutoReviewToggle {
                    mark: &mark,
                    provider: &peer.label(),
                }
                .render(),
                tr::agents::AUTO_REVIEW_HINT.get(),
            )
        } else {
            (
                tr::agents::review(&peer.label()),
                tr::agents::REQUEST_REVIEW_HINT.get(),
            )
        };
        control("ai-review-button", label, true)
            .when(active, |v| {
                v.border_color(rgb(tone(peer))).text_color(rgb(tone(peer)))
            })
            .tooltip(move |_, cx| cx.new(|_| PanelHint(hint.into())).into())
            .on_click(cx.listener(move |panel, _, _, cx| {
                if panel.state.task_id == expected
                    && panel.state.provider.other() == peer
                    && (panel.state.status == AiTaskStatus::Draft) == draft
                {
                    if panel.confirm_review {
                        panel.confirm_review = false;
                        cx.notify();
                    } else {
                        panel.review_with_peer(cx);
                    }
                }
            }))
            .into_any_element()
    }

    fn handoff_button(&self, cx: &Context<Self>) -> AnyElement {
        let expected = self.state.task_id.clone();
        let peer = self.state.provider.other();
        let hint = if self.state.review_only {
            tr::agents::REVISION_DRAFT_HINT.get()
        } else {
            tr::agents::HANDOFF_DRAFT_HINT.get()
        };
        let label = if self.state.review_only {
            tr::agents::revise(&peer.label())
        } else {
            tr::agents::hand_off(&peer.label())
        };
        control("ai-handoff", label, true)
            .text_color(rgb(tone(peer)))
            .tooltip(move |_, cx| cx.new(|_| PanelHint(hint.into())).into())
            .on_click(cx.listener(move |panel, _, _, cx| {
                if panel.state.task_id == expected && panel.state.provider.other() == peer {
                    panel.hand_off(cx);
                }
            }))
            .into_any_element()
    }

    pub(super) fn task_header(&self, cx: &Context<Self>) -> AnyElement {
        let draft = self.state.status == AiTaskStatus::Draft;
        let title = if self.state.title.is_empty() {
            tr::common::TASK.get().to_owned()
        } else {
            self.state.title.clone()
        };
        let gate = self
            .state
            .flow
            .as_ref()
            .map(|f| f.phase)
            .filter(|p| super::flow::waiting(*p));
        let status = if let Some(phase) = gate {
            super::flow::phase_label(phase)
        } else if self.state.review_only && self.state.status == AiTaskStatus::Completed {
            tr::agents::REVIEWED.get()
        } else {
            self.state.status.label()
        };
        let provider = self.state.provider;
        div()
            .h(px(if self.draft_layout() { 46. } else { 36. }))
            .px_3()
            .flex_none()
            .flex()
            .gap_2()
            .items_center()
            .text_size(px(11.))
            .when(draft, |v| {
                v.child(
                    div()
                        .flex_none()
                        .text_size(px(if self.draft_layout() { 14. } else { 12. }))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(tr::agents::NEW_TASK.get()),
                )
            })
            .when(draft && self.state.flow_draft.is_none(), |v| {
                v.child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .child(self.provider_button(Provider::Codex, cx))
                        .child(self.provider_button(Provider::Claude, cx)),
                )
            })
            .when(!draft, |v| {
                if let Some(active) = self
                    .state
                    .flow
                    .as_ref()
                    .filter(|f| f.unfinished())
                    .and_then(|f| f.steps.get(f.index))
                {
                    return v.child(
                        div()
                            .flex_none()
                            .text_color(rgb(super::flow::provider_color(&active.step)))
                            .child(super::flow::provider_label(&active.step)),
                    );
                }
                v.child(div().flex_none().text_color(rgb(tone(provider))).child(
                    if self.state.review_only {
                        tr::agents::provider_review(&provider.label())
                    } else {
                        provider.label().to_string()
                    },
                ))
            })
            .when_some(self.state.parent.clone(), |v, parent| {
                let title = self.state.parent_title.clone().unwrap_or_default();
                v.child(
                    control("ai-parent-task", tr::agents::PARENT.get(), true)
                        .text_color(rgb(MUTED))
                        .tooltip(move |_, cx| {
                            cx.new(|_| PanelHint(format!("{title}  {}", hotkey!(alt, "B"))))
                                .into()
                        })
                        .on_click(cx.listener(move |panel, _, _, cx| {
                            if panel.state.parent.as_ref() == Some(&parent) {
                                panel.go_parent(cx)
                            }
                        })),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.))
                    .when(!draft, |v| v.child(title)),
            )
            .when(self.state.can_review(), |v| v.child(self.review_button(cx)))
            .when(draft && !self.state.review_only, |v| {
                v.child(self.workflow_button(cx))
            })
            .when(self.state.can_pass_result(), |v| {
                v.child(self.handoff_button(cx))
            })
            .when(!draft && !self.state.can_pass_result(), |v| {
                v.child(
                    div()
                        .flex_none()
                        .text_color(rgb(if gate.is_some() {
                            YELLOW
                        } else {
                            self.state.status.color()
                        }))
                        .child(status),
                )
            })
            .into_any_element()
    }

    pub(super) fn draft_notice(&self) -> AnyElement {
        let (text, color) = if let Some(template) = self.state.flow_draft.as_ref() {
            (super::flow::draft_summary(template), YELLOW)
        } else if let Some(provider) = self.state.auto_review {
            (tr::agents::review_context(&provider.label()), YELLOW)
        } else if self.state.parent.is_some() {
            (
                tr::agents::draft_notice(&self.state.provider.label()),
                MUTED,
            )
        } else {
            (
                tr::agents::working_copy_notice(&self.state.provider.label()),
                MUTED,
            )
        };
        div()
            .flex_none()
            .px_3()
            .py_1()
            .line_height(px(17.))
            .text_size(px(11.))
            .text_color(rgb(color))
            .whitespace_normal()
            .child(text)
            .into_any_element()
    }

    pub(super) fn review_notice(&self, cx: &Context<Self>) -> AnyElement {
        let expected = self.state.task_id.clone();
        let peer = self.state.provider.other();
        let text = tr::agents::read_only_context(&peer.label());
        div()
            .flex_none()
            .px_3()
            .py_1()
            .flex()
            .items_center()
            .gap_2()
            .text_size(px(11.))
            .bg(rgb(0x29251d))
            .text_color(rgb(YELLOW))
            .child(div().flex_1().min_w_0().whitespace_normal().child(text))
            .child(
                control("ai-cancel-review", tr::common::CANCEL_BUTTON.get(), true).on_click(
                    cx.listener(|panel, _, _, cx| {
                        panel.confirm_review = false;
                        cx.notify();
                    }),
                ),
            )
            .child(
                control("ai-confirm-review", tr::agents::SEND_REVIEW.get(), true)
                    .text_color(rgb(tone(peer)))
                    .on_click(cx.listener(move |panel, _, _, cx| {
                        if panel.state.task_id == expected
                            && panel.state.provider.other() == peer
                            && panel.confirm_review
                        {
                            panel.review_with_peer(cx);
                        }
                    })),
            )
            .into_any_element()
    }

    fn hunk_step_button(&self, delta: isize, cx: &Context<Self>) -> AnyElement {
        let (id, arrow, enabled) = if delta < 0 {
            ("ai-hunk-prev", "←", self.hunk_cursor > 0)
        } else {
            (
                "ai-hunk-next",
                "→",
                self.hunk_cursor + 1 < self.state.hunks.len(),
            )
        };
        control(id, arrow, enabled)
            .on_click(cx.listener(move |panel, _, window, cx| {
                panel.focus_handle.focus(window);
                panel.step_hunk(delta, cx);
            }))
            .into_any_element()
    }

    pub(super) fn diff_header(&self, title: String, cx: &Context<Self>) -> AnyElement {
        let count = self.state.hunks.len();
        let cursor = self.hunk_cursor;
        let current = self.state.hunks.get(cursor);
        let (added, removed) = self.diff_rows.totals();
        div()
            .h(px(32.))
            .flex_none()
            .px_3()
            .flex()
            .items_center()
            .gap_2()
            .text_color(rgb(MUTED))
            .text_size(px(11.))
            .border_b_1()
            .border_color(rgb(LINE))
            .child(
                div()
                    .id("ai-preview-path")
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(title.clone())
                    .tooltip(move |_, cx| cx.new(|_| PanelHint(title.clone())).into()),
            )
            .when(
                added + removed > 0 && (current.is_none() || self.panel_width > 770.),
                |v| {
                    v.child(
                        div()
                            .flex_none()
                            .text_color(rgb(GREEN))
                            .child(format!("+{added}")),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_color(rgb(RED))
                            .child(format!("−{removed}")),
                    )
                },
            )
            .when_some(current, |v, hunk| {
                let number = cursor + 1;
                let id = self.state.task_id.clone();
                let key = self.state.selected_change.clone();
                let title = hunk.title.clone();
                let selected = self.state.hunk_total();
                let eligible = self.state.selectable();
                let mark = if hunk.selected { "[×]" } else { "[ ]" };
                v.when(!self.state.review_only && !self.state.in_flow(), |row| {
                    row.child(
                        div()
                            .flex_none()
                            .text_color(rgb(if selected == count { GREEN } else { YELLOW }))
                            .child(
                                tr::agents::Included {
                                    count: &count,
                                    selected: &selected,
                                }
                                .render(),
                            ),
                    )
                })
                .child(self.hunk_step_button(-1, cx))
                .child(
                    div()
                        .id("ai-hunk-index")
                        .flex_none()
                        .text_color(rgb(TEXT))
                        .child(
                            tr::agents::Hunk {
                                count: &count,
                                number: &number,
                            }
                            .render(),
                        )
                        .tooltip(move |_, cx| cx.new(|_| PanelHint(title.clone())).into()),
                )
                .child(self.hunk_step_button(1, cx))
                .when(!self.state.review_only && !self.state.in_flow(), |row| {
                    row.child(
                        control("ai-toggle-hunk", tr::agents::mark_shortcut(&mark), eligible)
                            .text_color(rgb(if hunk.selected { ACCENT } else { MUTED }))
                            .tooltip(|_, cx| {
                                cx.new(|_| PanelHint(tr::agents::HUNK_TOGGLE_HINT.get().into()))
                                    .into()
                            })
                            .on_click(cx.listener(move |panel, _, window, cx| {
                                if panel.state.task_id == id
                                    && panel.state.selected_change == key
                                    && panel.hunk_cursor == cursor
                                {
                                    panel.focus_handle.focus(window);
                                    panel.toggle_hunk(cx);
                                }
                            })),
                    )
                })
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{AiChange, AiHunk, AiPanelEvent, AiPanelState, AiTaskStatus, Provider};

    #[test]
    fn only_a_finished_author_with_a_workspace_can_delegate_review() {
        let mut state = AiPanelState {
            status: AiTaskStatus::Completed,
            ..Default::default()
        };
        assert!(!state.can_review());
        state.workspace_available = true;
        assert!(state.can_review());
        state.review_only = true;
        assert!(!state.can_review());
        assert!(state.can_pass_result());
        state.status = AiTaskStatus::Applying;
        assert!(!state.can_pass_result());
    }

    #[test]
    fn auto_review_is_opt_in_and_targets_a_peer() {
        let mut state = AiPanelState::default();
        for provider in [Provider::Codex, Provider::Claude] {
            state.provider = provider;
            state.auto_review = None;
            assert_eq!(state.next_reviewer(), Some(provider.other()));
            state.auto_review = Some(provider.other());
            assert_eq!(state.next_reviewer(), None);
        }
    }

    #[test]
    fn hunk_toggle_is_scoped_to_active_file_and_blocked_for_reviews() {
        let mut state = AiPanelState {
            status: AiTaskStatus::Completed,
            hunks: vec![
                AiHunk {
                    selected: true,
                    ..Default::default()
                },
                AiHunk::default(),
            ],
            changes: vec![AiChange {
                selected: true,
                partial: true,
                ..Default::default()
            }],
            can_apply: true,
            selected_change: Some("32".into()),
            ..Default::default()
        };
        assert_eq!(state.hunk_total(), 1);
        assert!(
            matches!(state.hunk_selection(1),Some(AiPanelEvent::ToggleHunk{key,index:1})if key=="32")
        );
        assert!(state.hunk_selection(2).is_none());
        assert!(state.may_apply());
        state.hunk_loading = true;
        assert!(state.hunk_selection(1).is_none());
        assert!(!state.may_apply());
        state.hunk_loading = false;
        state.review_only = true;
        assert!(state.hunk_selection(1).is_none());
        assert!(!state.may_apply());
    }
}
