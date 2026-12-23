use super::*;
fn approval_detail(request: &codex_client::ApprovalRequest) -> String {
    use tr::agent_fixes as labels;
    // Keep untrusted line breaks and control characters inside quoted fields.
    // The full scope comes before the explanation, even for long reasons.
    let mut lines = Vec::new();
    if let Some(cwd) = &request.cwd {
        lines.push(format!("{} · {cwd:?}", labels::APPROVAL_CWD.get()));
    }
    if !request.paths.is_empty() {
        lines.push(format!(
            "{} · {}",
            labels::APPROVAL_PATHS.get(),
            request.paths.len()
        ));
        lines.extend(request.paths.iter().map(|path| format!("  {path:?}")));
    }
    if let Some(command) = &request.command {
        lines.push(format!("{} · {command:?}", tr::agents::COMMAND.get()));
    }
    if let Some(reason) = &request.reason {
        lines.push(format!("{} · {reason:?}", labels::APPROVAL_REASON.get()));
    }
    lines.join("\n")
}

enum Effect {
    None,
    Persist,
    Finish,
}
impl Task {
    fn receive(&mut self, mut event: ClientEvent) -> Effect {
        namespace_event(&mut event, &self.run_id);
        match event {
            ClientEvent::ThreadReady { thread_id } => {
                self.record.thread_id = Some(thread_id);
                return Effect::Persist;
            }
            ClientEvent::TurnStarted { .. } => self.record.phase = Phase::Running,
            ClientEvent::MessageDelta { item_id, text } => {
                if !self
                    .record
                    .messages
                    .iter()
                    .any(|message| message.id == item_id)
                {
                    self.record.message(
                        item_id.clone(),
                        "assistant",
                        self.record.provider.label().into(),
                        String::new(),
                        true,
                    );
                }
                self.record.append(&item_id, &text, false);
            }
            ClientEvent::MessageCompleted { item_id, text } => {
                if !self
                    .record
                    .messages
                    .iter()
                    .any(|message| message.id == item_id)
                {
                    self.record.message(
                        item_id.clone(),
                        "assistant",
                        self.record.provider.label().into(),
                        String::new(),
                        false,
                    );
                }
                self.record.append(&item_id, &text, true);
                if let Some(message) = self
                    .record
                    .messages
                    .iter_mut()
                    .find(|message| message.id == item_id)
                {
                    message.running = false;
                }
            }
            ClientEvent::CommandStarted {
                item_id,
                command,
                cwd,
            } => self.record.message(
                item_id,
                "command",
                command,
                if self.record.provider == Provider::Claude {
                    String::new()
                } else {
                    format!("{}\n", cwd.display())
                },
                true,
            ),
            ClientEvent::CommandOutput { item_id, text } => {
                self.record.append(&item_id, &text, false)
            }
            ClientEvent::CommandCompleted {
                item_id,
                command,
                exit_code,
                status,
                output,
            } => {
                if !self
                    .record
                    .messages
                    .iter()
                    .any(|message| message.id == item_id)
                {
                    self.record
                        .message(item_id.clone(), "command", command, String::new(), false);
                }
                if let Some(message) = self
                    .record
                    .messages
                    .iter_mut()
                    .find(|message| message.id == item_id)
                {
                    if !output.is_empty() {
                        message.body = bounded(&output);
                    }
                    message.running = false;
                    message.exit_code = exit_code.and_then(|code| i32::try_from(code).ok());
                    if status != "completed" {
                        message
                            .body
                            .push_str(&format!("\n{}", status_label(&status)));
                    }
                }
            }
            ClientEvent::FileChanged { paths, status, .. } => {
                self.record.message(
                    format!("files-{}", self.record.messages.len()),
                    "info",
                    crate::tr::tasks::files(&status_label(&status)),
                    paths
                        .iter()
                        .map(|path| path.display().to_string())
                        .collect::<Vec<_>>()
                        .join("\n"),
                    false,
                );
            }
            ClientEvent::Usage(usage) => self.record.usage = usage,
            ClientEvent::ApprovalRequired(request) => {
                let id = format!("{}:{}", self.run_id, request.id);
                let detail = approval_detail(&request);
                self.approvals.insert(id.clone(), request.id);
                self.state.approvals.push(AiApproval {
                    id,
                    title: crate::tr::tasks::CODEX_APPROVAL_REQUEST.get().into(),
                    detail,
                    allow_session: false,
                });
            }
            ClientEvent::UserInputRequired(request) => {
                let id = format!("{}:{}", self.run_id, request.id);
                let prompt = AiQuestionRequest {
                    id,
                    questions: request
                        .questions
                        .into_iter()
                        .map(|question| AiQuestion {
                            id: question.id,
                            title: question.question,
                            options: question
                                .options
                                .into_iter()
                                .map(|option| option.label)
                                .collect(),
                        })
                        .collect(),
                };
                if self.questions.is_empty() {
                    self.state.question = Some(prompt.clone());
                }
                self.questions.push_back((request.id, prompt));
            }
            ClientEvent::RequestResolved { id } => {
                let id = format!("{}:{}", self.run_id, id);
                self.approvals.remove(&id);
                self.resolve_question(&id);
                self.state.approvals.retain(|approval| approval.id != id);
            }
            ClientEvent::PolicyDeclined { reason, .. } => self.record.message(
                format!("policy-{}", self.record.messages.len()),
                "info",
                crate::tr::tasks::WORKING_COPY_BOUNDARY.get().into(),
                reason,
                false,
            ),
            ClientEvent::Diagnostic(text) => self.record.message(
                format!("diagnostic-{}", self.record.messages.len()),
                "info",
                self.record.provider.label().into(),
                if self.record.provider == Provider::Codex {
                    codex_client::safe_diagnostic(&text)
                } else {
                    text
                },
                false,
            ),
            ClientEvent::LogTruncated => self.record.message(
                "truncated".into(),
                "info",
                crate::tr::tasks::OUTPUT_TRUNCATED.get().into(),
                crate::tr::tasks::OUTPUT_OMITTED.get().into(),
                false,
            ),
            ClientEvent::TurnCompleted { status, error, .. } => {
                self.record.phase = match status.as_str() {
                    "completed" => Phase::Completed,
                    "interrupted" => Phase::Cancelled,
                    _ => Phase::Failed,
                };
                self.state.error = error;
                return Effect::Finish;
            }
            ClientEvent::Error(error) => {
                self.state.error = Some(error);
                self.record.phase = Phase::Failed;
                return Effect::Finish;
            }
            ClientEvent::Exited(code) => {
                if self.record.phase == Phase::Running {
                    self.record.phase = Phase::Failed;
                    self.state.error = Some(
                        crate::tr::tasks::ProcessExited {
                            code: &(format!("{code:?}")),
                            provider: &self.record.provider.label(),
                        }
                        .render(),
                    );
                    return Effect::Finish;
                }
            }
        }
        Effect::None
    }
}

impl Rove {
    pub(super) fn submit_ai(&mut self, prompt: &str, cx: &mut Context<Self>) {
        self.submit_to(self.ai.current, prompt, cx);
    }
    pub(super) fn submit_to(&mut self, id: u64, prompt: &str, cx: &mut Context<Self>) {
        let full = self.ai.queue.len() >= queue::MAX_QUEUED;
        let Some(t) = self.ai.task(id).filter(|t| !t.busy()) else {
            return;
        };
        if prompt.is_empty() {
            return;
        }
        if prompt.len() > 64 * 1024 || full || t.source.as_os_str().is_empty() {
            t.state.error = Some(
                if full {
                    tr::tasks::QUEUE_CAPACITY_REACHED.get()
                } else if prompt.len() > 64 * 1024 {
                    tr::common::TASK_TOO_LONG.get()
                } else {
                    tr::tasks::FOLDER_REQUIRED.get()
                }
                .into(),
            );
            return;
        }
        if let Err(e) = t.begin_flow(prompt) {
            t.state.error = Some(e);
            return;
        }
        t.ticket.turn += 1;
        t.cancellation = Arc::default();
        t.state.error = None;
        t.run_id = format!(
            "{}-{id}-{}",
            chrono::Utc::now().timestamp_micros(),
            t.ticket.turn
        );
        t.record.prompt = prompt.to_owned();
        if t.record.phase == Phase::Draft && !t.record.review_only {
            t.record.title = prompt.chars().take(72).collect();
        }
        t.record.phase = Phase::Queued;
        t.record.elapsed_secs = None;
        t.record.message(
            format!("user-{}", t.run_id),
            "user",
            tr::common::TASK.get().into(),
            prompt.to_owned(),
            false,
        );
        t.discard_review();
        t.request_copy_review();
        self.ai.queue.push_back(id);
        self.ai.recount();
        self.ai.persist(id);
        self.pump_ai(cx);
    }

    pub(super) fn pump_ai(&mut self, cx: &mut Context<Self>) {
        if self.quitting {
            return;
        }
        if let Some(ticket) = self.ai.next_snapshot() {
            let task = self.ai.find(ticket.id).unwrap();
            let source = task.source.clone();
            let cancel = task.cancellation.clone();
            let selected = task.selected.clone();
            let branch = task.branch.clone();
            let pending = Pending::new(&self.ai.pending);
            let prep = cx.background_executor().spawn(async move {
                if let Some(branch) = branch {
                    branch
                        .snapshot(&cancel)
                        .map(|(workspace, digest)| (workspace, Some(digest)))
                } else {
                    Workspace::prepare(&source, &selected, Default::default(), &cancel)
                        .map(|w| (w, None))
                }
            });
            cx.spawn(async move |view, cx| {
                let _pending = pending;
                let result = prep.await;
                let _ = view.update(cx, |this, cx| {
                    let Some(t) = this.ai.turn(ticket) else {
                        return;
                    };
                    t.preparing = false;
                    match result {
                        Ok((workspace, digest)) => {
                            // Branches inherit the explicitly requested review or handoff.
                            t.record.needs_copy_review = digest.is_none();
                            t.record.reviewed_digest = if t.in_flow() && digest.is_none() {
                                Some(collaboration::empty_signature())
                            } else {
                                digest
                            };
                            t.record.id = workspace.id.clone();
                            t.source = workspace.source_root.clone();
                            t.state.context_paths = vec![
                                tr::tasks::original_path(&workspace.source_root.display()),
                                tr::tasks::working_copy(&workspace.working_root.display()),
                            ];
                            if workspace.exclusions.total > 0 {
                                t.record.message(
                                    "exclusions".into(),
                                    "info",
                                    tr::common::CONTEXT.get().into(),
                                    tr::tasks::excluded_paths_notice(&workspace.exclusions.total),
                                    false,
                                );
                            }
                            t.workspace = Some(workspace);
                            t.request_copy_review();
                        }
                        Err(e) => {
                            t.state.auto_review = None;
                            if t.record.phase != Phase::Cancelled {
                                t.record.phase = Phase::Failed;
                                t.state.error = Some(e.to_string());
                                t.fail_preparation(&e.to_string());
                            }
                            this.ai.queue.retain(|i| *i != ticket.id);
                        }
                    }
                    this.ai.persist(ticket.id);
                    this.pump_ai(cx);
                    this.sync_ai(cx);
                });
            })
            .detach();
        }
        while let Some(ticket) = self.ai.admit() {
            self.launch_ai(ticket, cx);
        }
    }

    fn launch_ai(&mut self, ticket: Ticket, cx: &mut Context<Self>) {
        let id = ticket.id;
        let mut step = None;
        if let Some(t) = self.ai.turn(ticket)
            && let Some(f) = &mut t.record.flow
            && f.phase == FlowPhase::Active
        {
            f.mark_running();
            let role = f.step().role;
            let number = f.index + 1;
            let title = format!("{} · {}", number, role.label());
            let instructions = f.prompt(&t.record.prompt);
            t.record.message(
                format!("step-{}", t.run_id),
                "info",
                title,
                if role == Role::Test {
                    crate::tr::common::LOCAL.get().into()
                } else {
                    t.record.provider.label().to_owned()
                },
                true,
            );
            if role == Role::Test {
                self.launch_check(ticket, cx);
                return;
            }
            step = Some((role, instructions));
        }
        self.ai.persist(id);
        let t = self.ai.find(id).unwrap();
        let workspace = t.workspace.clone().unwrap();
        let verify_copy = t.record.needs_copy_review;
        let provider = t.record.provider;
        let read_only = t.record.review_only;
        let digest = t.record.reviewed_digest.clone();
        let seed = t.branch.clone();
        let thread_id = t.record.thread_id.clone();
        let prompt = t.record.prompt.clone();
        let cancel = t.cancellation.clone();
        let pending = Pending::new(&self.ai.pending);
        let start = cx.background_executor().spawn(async move {
            if verify_copy {
                workspace
                    .verify_initial_copy(&cancel)
                    .map_err(|error| error.to_string())?;
            }
            let input = if let Some((role, stage_prompt)) = step {
                collaboration::contextual_prompt(
                    &workspace,
                    stage_prompt,
                    seed.as_deref(),
                    role == Role::Review,
                    digest.as_deref(),
                )?
            } else {
                collaboration::prepare_turn(
                    &workspace,
                    prompt,
                    seed.as_deref(),
                    read_only,
                    digest.as_deref(),
                )?
            };
            provider.start(&workspace, input, thread_id, cancel, read_only)
        });
        cx.spawn(async move |entity, cx| {
            let _pending = pending;
            let (client, events) = match start.await {
                Err(error) => {
                    let _ = entity.update(cx, |this, cx| {
                        if let Some(t) = this.ai.turn(ticket) {
                            if t.record.phase != Phase::Cancelled {
                                t.record.phase = Phase::Failed;
                                t.state.error = Some(error);
                            }
                            this.finish_ai(id, cx);
                            this.sync_ai(cx);
                        }
                    });
                    return;
                }
                Ok((client, events)) => (Arc::new(client), events),
            };
            let accepted = entity
                .update(cx, |this, cx| {
                    if this.quitting {
                        return false;
                    }
                    let Some(t) = this
                        .ai
                        .turn(ticket)
                        .filter(|t| t.record.phase == Phase::Starting)
                    else {
                        return false;
                    };
                    t.branch = None;
                    t.record.needs_copy_review = false;
                    t.client = Some(client.clone());
                    t.record.phase = Phase::Running;
                    this.ai.persist(id);
                    this.sync_ai(cx);
                    true
                })
                .unwrap_or(false);
            if !accepted {
                cx.background_executor()
                    .spawn(async move { client.stop() })
                    .await;
                let _ = entity.update(cx, |this, cx| {
                    if this.ai.turn(ticket).is_some() {
                        this.finish_ai(id, cx);
                        this.sync_ai(cx);
                    }
                });
                return;
            }
            // Do not keep a strong handle in the receiver task. The owning task
            // always takes the client and stops its child on a background worker.
            drop(client);
            while let Ok(event) = events.recv().await {
                Timer::after(std::time::Duration::from_millis(25)).await;
                let mut batch = vec![event];
                while batch.len() < 128 {
                    match events.try_recv() {
                        Ok(e) => batch.push(e),
                        Err(_) => break,
                    }
                }
                if !entity
                    .update(cx, |this, cx| {
                        if this.quitting {
                            return false;
                        }
                        let Some(t) = this
                            .ai
                            .turn(ticket)
                            .filter(|t| t.record.phase == Phase::Running && !t.reviewing)
                        else {
                            return false;
                        };
                        let original_status = t.status();
                        let mut save = false;
                        for event in batch {
                            match t.receive(event) {
                                Effect::Persist => save = true,
                                Effect::Finish => {
                                    this.finish_ai(id, cx);
                                    this.sync_ai(cx);
                                    return false;
                                }
                                Effect::None => {}
                            }
                        }
                        let changed = original_status != t.status();
                        if save {
                            this.ai.persist(id)
                        }
                        if changed || this.ai.current == id && this.ai_visible {
                            this.sync_ai(cx);
                        }
                        true
                    })
                    .unwrap_or(false)
                {
                    return;
                }
            }
            let _ = entity.update(cx, |this, cx| {
                if let Some(t) = this
                    .ai
                    .turn(ticket)
                    .filter(|t| t.record.phase == Phase::Running && !t.reviewing)
                {
                    t.record.phase = Phase::Failed;
                    t.state.error = Some(tr::tasks::connection_closed(&t.record.provider.label()));
                    this.finish_ai(id, cx);
                    this.sync_ai(cx);
                }
            });
        })
        .detach();
    }

    pub(super) fn cancel_ai(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(task) = self.ai.task(id) else { return };
        if task.in_flow() {
            task.stop_flow();
        }
        match task.record.phase {
            Phase::Queued => {
                task.cancellation.store(true, Ordering::Release);
                task.record.phase = Phase::Cancelled;
                task.copy_allowed = false;
                task.state.approvals.clear();
                task.state.auto_review = None;
                self.ai.queue.retain(|i| *i != id);
                self.ai.persist(id);
                self.pump_ai(cx);
            }
            Phase::Starting | Phase::Running => {
                task.cancellation.store(true, Ordering::Release);
                task.record.phase = Phase::Cancelled;
                if let Some(client) = &task.client {
                    let _ = client.interrupt();
                    self.finish_ai(id, cx);
                } else {
                    // The launcher still owns the slot until its start attempt returns.
                    task.reviewing = true;
                    self.ai.persist(id);
                }
            }
            _ => {}
        }
    }

    pub(super) fn finish_ai(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(t) = self.ai.task(id) else { return };
        t.reviewing = true;
        t.clean_turn();
        t.stop_clock();
        let client = t.client.take();
        let workspace = t.workspace.clone();
        let ticket = t.ticket;
        let advance_flow = t.occupied && t.in_flow();
        // Only a completed agent run can schedule a single follow-up.
        // Refreshing a saved diff must never submit a new request.
        let auto = if t.occupied && !advance_flow {
            t.state
                .auto_review
                .take()
                .filter(|_| t.record.phase == Phase::Completed && !t.record.review_only)
        } else {
            None
        };
        let verified = t
            .record
            .review_only
            .then(|| t.record.reviewed_digest.clone())
            .flatten();
        self.ai.persist(id);
        let pending = Pending::new(&self.ai.pending);
        let review = cx.background_executor().spawn(async move {
            if let Some(client) = client {
                client.stop();
            }
            workspace
                .map(|workspace| {
                    let r = workspace.review()?;
                    if let Some(expected) = verified
                        && collaboration::signature(&r)? != expected
                    {
                        return Err(io::Error::other(
                            tr::tasks::COPY_CHANGED_DURING_REVIEW.get(),
                        ));
                    }
                    let digest = if advance_flow {
                        Some(collaboration::signature(&r)?)
                    } else {
                        None
                    };
                    Ok((r, digest))
                })
                .transpose()
        });
        cx.spawn(async move |entity, cx| {
            let _pending = pending;
            let result = review.await;
            let _ = entity.update(cx, |this, cx| {
                let Some(task) = this.ai.turn(ticket) else {
                    return;
                };
                task.reviewing = false;
                task.occupied = false;
                let can_review = result.as_ref().is_ok_and(|r| {
                    r.as_ref()
                        .is_some_and(|(r, _)| !r.changes.is_empty() || task.result_text().is_some())
                });
                match result {
                    Ok(snapshot) => {
                        let review = snapshot.map(|(r, digest)| {
                            if let Some(digest) = digest {
                                task.record.reviewed_digest = Some(digest);
                            }
                            r
                        });
                        this.install_review(id, review, cx);
                    }
                    Err(error) => {
                        task.state.error = Some(error.to_string());
                        task.record.phase = Phase::Failed;
                        task.discard_review();
                        this.ai.recount();
                    }
                }
                if advance_flow {
                    this.finish_flow_step(id, cx);
                }
                this.ai.persist(id);
                if !this.quitting {
                    if can_review && let Some(provider) = auto {
                        this.branch_ai(id, provider, true, false, cx);
                    }
                    this.pump_ai(cx);
                    this.sync_ai(cx);
                }
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codex_client::{ApprovalKind, ApprovalRequest, UserInputRequest};

    #[test]
    fn codex_diagnostics_keep_only_local_classes_in_task_history() {
        let mut task = Task::default();
        for marker in [
            "Authorization = synthetic-private-marker",
            r#"{"nested":{"apiKey":"synthetic-private-marker"}}"#,
            "network: synthetic-private-marker\nmore",
            "HTTP 401 | synthetic-private-marker",
            "synthetic-private-marker",
        ] {
            task.receive(ClientEvent::Diagnostic(marker.into()));
        }
        let messages = &task.record.messages;
        assert_eq!(messages.len(), 5);
        assert_eq!(
            messages[2].body,
            tr::agent_fixes::DIAGNOSTIC_CONNECTION.get()
        );
        assert_eq!(messages[3].body, tr::agent_fixes::DIAGNOSTIC_AUTH.get());
        assert!(
            !serde_json::to_string(&task.record)
                .unwrap()
                .contains("synthetic-private-marker")
        );
    }

    #[test]
    fn concurrent_servers_may_reuse_the_same_request_ids() {
        let mut a = Task {
            run_id: "one".into(),
            ..Default::default()
        };
        let mut b = Task {
            run_id: "two".into(),
            ..Default::default()
        };
        for task in [&mut a, &mut b] {
            task.receive(ClientEvent::UserInputRequired(UserInputRequest {
                id: 1.into(),
                questions: vec![],
            }));
            task.receive(ClientEvent::ApprovalRequired(ApprovalRequest {
                id: 2.into(),
                item_id: "shared".into(),
                kind: ApprovalKind::Command,
                command: None,
                cwd: None,
                reason: None,
                paths: vec![],
            }));
        }
        let a_question = &a.state.question.as_ref().unwrap().id;
        assert!(b.pending_question_id(a_question).is_none());
        assert!(!b.approvals.contains_key(&a.state.approvals[0].id));
        a.receive(ClientEvent::RequestResolved { id: 1.into() });
        a.receive(ClientEvent::RequestResolved { id: 2.into() });
        assert!(a.questions.is_empty() && a.approvals.is_empty());
        assert_eq!(b.questions.len(), 1);
        assert_eq!(b.approvals.len(), 1);
    }

    #[test]
    fn audit_pending_questions() {
        let mut task = Task::default();
        for id in [1, 2, 3] {
            let q = crate::codex_client::Question {
                id: format!("q{id}"),
                header: "Question".into(),
                question: format!("test {id}?"),
                options: vec![],
                is_secret: false,
            };
            task.receive(ClientEvent::UserInputRequired(UserInputRequest {
                id: id.into(),
                questions: vec![q],
            }));
        }
        let first = task.state.question.clone().unwrap();
        assert_eq!(first.questions[0].id, "q1");
        assert_eq!(task.pending_question_id(&first.id), Some(1.into()));
        task.receive(ClientEvent::RequestResolved { id: 2.into() });
        assert_eq!(task.state.question.as_ref(), Some(&first));
        assert_eq!(task.questions.len(), 2);
        task.resolve_question(&first.id);
        let next = task.state.question.clone().unwrap();
        assert_eq!(next.questions[0].title, "test 3?");
        assert_eq!(task.pending_question_id(&next.id), Some(3.into()));
        assert_eq!(task.pending_question_id(&first.id), None);
        task.receive(ClientEvent::RequestResolved { id: 1.into() });
        assert_eq!(task.state.question.as_ref(), Some(&next));
        task.receive(ClientEvent::RequestResolved { id: 3.into() });
        assert!(task.questions.is_empty() && task.state.question.is_none());
    }
    #[test]
    fn audit_approval_paths() {
        let mut task = Task::default();
        let mut paths: Vec<PathBuf> = (0..128)
            .map(|i| PathBuf::from(format!("src/file-{i}.rs")))
            .collect();
        paths.push("src/a.rs".into());
        paths.push("src/line\nbreak.rs".into());
        task.receive(ClientEvent::ApprovalRequired(ApprovalRequest {
            id: 1.into(),
            item_id: "test".into(),
            kind: ApprovalKind::FileChange,
            command: Some("pwd".into()),
            cwd: Some("/work".into()),
            reason: Some(format!("Update {}", "x".repeat(4096))),
            paths,
        }));
        let detail = &task.state.approvals[0].detail;
        for field in [
            "/work",
            "src/file-0.rs",
            "src/file-127.rs",
            "src/a.rs",
            r"src/line\nbreak.rs",
            "pwd",
            "Update",
        ] {
            assert!(detail.contains(field));
        }
        assert!(detail.find("src/a.rs").unwrap() < detail.find("Update").unwrap());
    }
}
