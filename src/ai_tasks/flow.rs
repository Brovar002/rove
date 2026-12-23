//! The queue owns a slot for a single step, not the entire workflow. A task
//! keeps one source baseline and one working copy throughout. Each provider
//! invocation has a fresh session and independently scoped permissions.
use super::*;

impl Task {
    pub(super) fn in_flow(&self) -> bool {
        self.record.flow.as_ref().is_some_and(FlowState::unfinished)
    }
    pub(super) fn flow_waiting(&self) -> bool {
        self.record
            .flow
            .as_ref()
            .is_some_and(|f| f.unfinished() && f.phase != FlowPhase::Active)
    }
    pub(super) fn stop_flow(&mut self) {
        if let Some(flow) = &mut self.record.flow
            && flow.unfinished()
        {
            flow.stop(tr::tasks::WORKFLOW_STOPPED.get());
            self.record.review_only = !flow.may_edit();
            self.record.thread_id = None;
            self.test_command = None;
        }
    }

    pub(super) fn begin_flow(&mut self, prompt: &str) -> Result<(), String> {
        if self.in_flow() {
            return Err(tr::tasks::WORKFLOW_ACTIVE.get().into());
        }
        // An ordinary follow-up is never treated as another automatic run.
        if self.record.phase != Phase::Draft {
            if self.record.flow.take().is_some() {
                self.record.thread_id = None;
            }
            return Ok(());
        }
        let Some(template) = self.state.flow_draft.clone() else {
            return Ok(());
        };
        if prompt.len() > 23 * 1024 {
            return Err(tr::tasks::WORKFLOW_PROMPT_TOO_LONG.get().into());
        }
        let flow = FlowState::new(template)?;
        self.record.provider = flow.step().provider;
        self.record.review_only = flow.step().role.read_only();
        self.record.title = prompt.chars().take(72).collect();
        self.record.flow = Some(flow);
        self.record.usage = TokenUsage::default();
        self.state.flow_draft = None;
        self.state.auto_review = None;
        Ok(())
    }

    fn settle(&mut self) {
        let Some(flow) = &self.record.flow else {
            return;
        };
        if flow.unfinished() {
            return;
        }
        self.record.thread_id = None;
        self.record.review_only = !flow.may_edit();
        self.record.phase = if flow.phase == FlowPhase::Ready {
            Phase::Completed
        } else {
            Phase::Cancelled
        };
        self.record.elapsed_secs = Some(flow.elapsed());
        self.test_command = None;
        // A final read-only review does not turn the author's changes into
        // read-only rows. The last writing provider owns any later handoff.
        if let Some(author) = flow.steps.iter().rev().find(|step| {
            matches!(step.step.role, Role::Implement | Role::Fix) && step.status == StepStatus::Done
        }) {
            self.record.provider = author.step.provider;
        }
    }

    pub(super) fn fail_preparation(&mut self, error: &str) {
        if let Some(flow) = &mut self.record.flow
            && flow.phase == FlowPhase::Active
        {
            flow.complete(error, 0, 0, false);
        }
    }
}

impl Rove {
    pub(super) fn set_flow(&mut self, mut template: Option<Template>, save: bool) {
        let Some(t) = self
            .ai
            .task(self.ai.current)
            .filter(|t| t.record.phase == Phase::Draft && !t.record.review_only)
        else {
            return;
        };
        t.state.error = None;
        if let Some(choice) = &mut template {
            choice.name = choice.name.trim().to_owned();
            if let Err(e) = choice.validate() {
                t.state.error = Some(e);
                return;
            }
            if save {
                if choice.reserved_name() {
                    t.state.error = Some(tr::tasks::RESERVED_WORKFLOW_NAME.get().into());
                    return;
                }
                let existing = self
                    .places
                    .flows
                    .iter_mut()
                    .find(|p| p.name.to_lowercase() == choice.name.to_lowercase());
                if let Some(slot) = existing {
                    *slot = choice.clone();
                } else if self.places.flows.len() < crate::pipeline::MAX_TEMPLATES {
                    self.places.flows.push(choice.clone());
                } else {
                    t.state.error = Some(tr::tasks::WORKFLOW_LIMIT.get().into());
                    return;
                }
            }
        }
        t.state.flow_draft = template;
        t.state.auto_review = None;
    }

    // Only the foreground task can release a manual gate. Background callbacks
    // route results by ticket and never read controls from the visible panel.
    pub(super) fn flow_action(&mut self, id: u64, action: &FlowAction, cx: &mut Context<Self>) {
        let Some(task) = self.ai.task(id).filter(|t| t.in_flow()) else {
            return;
        };
        if matches!(action, FlowAction::Stop) {
            task.stop_flow();
            if task.busy() {
                self.cancel_ai(id, cx);
            } else {
                task.settle();
                self.ai.recount();
                self.ai.persist(id);
            }
            return;
        }
        let immediate_pause = matches!(action, FlowAction::Pause)
            && !task.preparing
            && !task.record.needs_copy_review
            && task.record.phase == Phase::Queued;
        let flow = task.record.flow.as_mut().unwrap();
        if immediate_pause {
            flow.phase = FlowPhase::Paused;
            flow.pause_requested = false;
            flow.reason = tr::tasks::PAUSED_BEFORE_START.get().into();
            task.record.phase = Phase::Completed;
            self.ai.queue.retain(|i| *i != id);
            self.ai.persist(id);
            self.pump_ai(cx);
            return;
        }
        if task.reviewing && !matches!(action, FlowAction::Pause) {
            return;
        }
        if !flow.act(action) {
            return;
        }
        if let FlowAction::RunCheck(command) = action {
            task.test_command = Some(command.trim().to_owned());
        }
        if matches!(action, FlowAction::Pause | FlowAction::Intervene(_)) {
            self.ai.persist(id);
            return;
        }
        task.state.error = None;
        self.continue_flow(id, cx);
        self.pump_ai(cx);
    }

    pub(super) fn continue_flow(&mut self, id: u64, cx: &mut Context<Self>) {
        let full = self.ai.queue.len() >= queue::MAX_QUEUED;
        let Some(t) = self.ai.task(id) else { return };
        let Some(flow) = &mut t.record.flow else {
            return;
        };
        if self.quitting && flow.unfinished() {
            flow.stop(tr::tasks::STOPPED_ON_EXIT.get());
        }
        if flow.phase == FlowPhase::Active && full {
            flow.phase = if flow.step().role == Role::Test {
                FlowPhase::Check
            } else {
                FlowPhase::Paused
            };
            flow.reason = tr::tasks::QUEUE_FULL.get().into();
            t.test_command = None;
        }
        if flow.phase == FlowPhase::Active {
            let step = flow.step().clone();
            if step.role == Role::Test && t.test_command.is_none() {
                flow.phase = FlowPhase::Check;
                self.ai.persist(id);
                return;
            }
            t.record.thread_id = None;
            t.record.provider = step.provider;
            t.record.review_only = step.role.read_only();
            t.record.usage = TokenUsage::default();
            t.record.phase = Phase::Queued;
            t.record.elapsed_secs = None;
            t.state.error = None;
            t.ticket.turn += 1;
            t.cancellation = Arc::default();
            t.run_id = format!(
                "{}-{id}-{}",
                chrono::Utc::now().timestamp_micros(),
                t.ticket.turn
            );
            t.clear_preview();
            t.partial.clear();
            self.ai.queue.push_back(id);
        } else {
            t.settle();
            if !t.in_flow()
                && let Some(review) = t.review.as_ref()
            {
                // Keep remaining edits available even if the last step only read the copy.
                for row in &mut t.state.changes {
                    row.selected =
                        !t.record.review_only && t.record.review_origin == ReviewOrigin::Fresh;
                }
                if !review.changes.is_empty() && id == self.ai.current && !self.quitting {
                    self.preview_ai(id, "0".into(), cx);
                }
            }
        }
        self.ai.recount();
        self.ai.persist(id);
    }

    pub(super) fn finish_flow_step(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(t) = self.ai.task(id) else { return };
        let ok = t.record.phase == Phase::Completed && t.review.is_some();
        let is_check = t
            .record
            .flow
            .as_ref()
            .is_some_and(|f| f.step().role == Role::Test);
        let detail = if is_check {
            t.record
                .messages
                .last()
                .map(|m| m.body.clone())
                .unwrap_or_default()
        } else if ok {
            t.record
                .messages
                .iter()
                .rev()
                .find(|m| m.id.starts_with(&t.run_id) && m.kind == "assistant")
                .map(|m| m.body.clone())
                .unwrap_or_else(|| tr::tasks::COMPLETED.get().into())
        } else {
            t.state
                .error
                .clone()
                .unwrap_or_else(|| tr::tasks::INTERRUPTED.get().into())
        };
        if let Some(flow) = &mut t.record.flow {
            flow.complete(
                &detail,
                t.record.elapsed_secs.unwrap_or_default(),
                t.record.usage.total_tokens,
                ok,
            );
        }
        self.continue_flow(id, cx);
    }

    pub(super) fn launch_check(&mut self, ticket: Ticket, cx: &mut Context<Self>) {
        let Some(t) = self.ai.turn(ticket) else {
            return;
        };
        let (Some(command), Some(workspace), Some(review)) =
            (t.test_command.take(), t.workspace.clone(), t.review.clone())
        else {
            t.record.phase = Phase::Failed;
            t.state.error = Some(tr::tasks::TEST_COPY_FAILED.get().into());
            self.finish_ai(ticket.id, cx);
            return;
        };
        let cancel = t.cancellation.clone();
        t.record.phase = Phase::Running;
        let pending = Pending::new(&self.ai.pending);
        self.ai.persist(ticket.id);
        let job = cx
            .background_executor()
            .spawn(async move { checks::run(workspace, review, command, &cancel) });
        cx.spawn(async move |view, cx| {
            let _pending = pending;
            let result = job.await;
            let _ = view.update(cx, |this, cx| {
                let Some(t) = this.ai.turn(ticket) else {
                    return;
                };
                let (code, output) = match result {
                    Ok(report) => (report.code, report.output),
                    Err(e) => (None, e.to_string()),
                };
                if t.record.phase != Phase::Cancelled {
                    if code == Some(0) {
                        t.record.phase = Phase::Completed;
                    } else {
                        t.record.phase = Phase::Failed;
                        t.state.error = Some(tr::tasks::LOCAL_CHECK_FAILED.get().into());
                    }
                }
                let marker = code.map_or_else(|| "—".to_owned(), |c| c.to_string());
                t.record.message(
                    format!("check-{}", t.run_id),
                    "info",
                    tr::tasks::LOCAL_TESTS.get().into(),
                    tr::tasks::ExitCode {
                        marker: &marker,
                        output: &output,
                    }
                    .render(),
                    false,
                );
                this.finish_ai(ticket.id, cx);
                this.sync_ai(cx);
            });
        })
        .detach();
    }
}
