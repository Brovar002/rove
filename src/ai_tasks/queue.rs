//! Selection is presentation state. Every async result is routed by task AND turn.
//! A slot stays occupied through process shutdown, even after an interrupt.
use super::*;
use std::collections::{HashSet, VecDeque};
use std::time::Instant;

pub(super) const MAX_QUEUED: usize = 16;
const MAX_IDLE: usize = 8;
#[derive(Clone, Copy, Debug, Eq, PartialEq, Default)]
pub(super) struct Ticket {
    pub id: u64,
    pub turn: u64,
}

#[derive(Default)]
pub(super) struct Task {
    pub ticket: Ticket,
    pub key: String,
    pub source: PathBuf,
    pub selected: Vec<PathBuf>,
    pub workspace: Option<Workspace>,
    pub state: AiPanelState,
    pub record: Record,
    pub review: Option<Review>,
    pub branch: Option<Arc<collaboration::Branch>>,
    pub partial: BTreeMap<PathBuf, Vec<usize>>,
    pub client: Option<Arc<ClientHandle>>,
    pub approvals: HashMap<String, Value>,
    pub questions: VecDeque<(Value, AiQuestionRequest)>,
    pub run_id: String,
    pub test_command: Option<String>,
    pub cancellation: Arc<AtomicBool>,
    pub preview_generation: u64,
    pub preparing: bool,
    pub copy_allowed: bool,
    pub reviewing: bool,
    pub occupied: bool,
    pub started: Option<Instant>,
    pub overlaps: usize,
}
impl Task {
    pub fn status(&self) -> AiTaskStatus {
        if self.reviewing {
            AiTaskStatus::Reviewing
        } else if !self.state.approvals.is_empty() {
            AiTaskStatus::WaitingApproval
        } else if self.state.question.is_some() {
            AiTaskStatus::WaitingInput
        } else if self.preparing {
            AiTaskStatus::Starting
        } else {
            self.record.phase.ui()
        }
    }
    pub fn busy(&self) -> bool {
        self.preparing || self.reviewing || self.occupied || self.record.phase.busy()
    }
    pub fn elapsed(&self) -> Option<u64> {
        self.started
            .map(|t| t.elapsed().as_secs())
            .or(self.record.elapsed_secs)
    }
    pub fn stop_clock(&mut self) {
        if let Some(start) = self.started.take() {
            self.record.elapsed_secs = Some(start.elapsed().as_secs());
        }
    }
    pub fn request_copy_review(&mut self) {
        use tr::agent_fixes as labels;
        let Some(copy) = &self.workspace else { return };
        if !self.record.needs_copy_review || self.record.phase != Phase::Queued {
            return;
        }
        self.copy_allowed = false;
        let mut lines = vec![
            labels::COPY_NOTICE.get().to_owned(),
            format!("{} · {}", labels::COPY_INCLUDED.get(), copy.included.total),
        ];
        lines.extend(
            copy.included
                .examples
                .iter()
                .map(|path| format!("  {path:?}")),
        );
        if copy.included.total > copy.included.examples.len() {
            lines.push(format!(
                "  … +{}",
                copy.included.total - copy.included.examples.len()
            ));
        }
        let excluded = &copy.exclusions;
        lines.push(format!(
            "{} · {}",
            labels::COPY_EXCLUDED.get(),
            excluded.total
        ));
        let examples = excluded.entries.iter().take(16);
        let omitted = excluded.total.saturating_sub(examples.len());
        lines.extend(examples.map(|e| format!("  {:?} · {}", e.path, e.reason)));
        if omitted > 0 {
            lines.push(format!("  … +{omitted}"));
        }
        self.state.approvals = vec![AiApproval {
            id: format!("copy/{}", self.run_id),
            title: labels::REVIEW_COPY.get().into(),
            detail: lines.join("\n"),
            allow_session: false,
        }];
    }
    pub fn is_copy_request(&self, id: &str) -> bool {
        self.record.needs_copy_review
            && self.record.phase == Phase::Queued
            && id.strip_prefix("copy/") == Some(self.run_id.as_str())
            && self
                .state
                .approvals
                .iter()
                .any(|approval| approval.id == id)
    }
    pub fn allow_copy(&mut self) {
        self.copy_allowed = true;
        self.state.approvals.clear();
    }
    pub fn pending_question_id(&self, id: &str) -> Option<Value> {
        self.questions
            .front()
            .filter(|(_, prompt)| prompt.id == id)
            .map(|(request, _)| request.clone())
    }
    pub fn resolve_question(&mut self, id: &str) {
        self.questions.retain(|(_, prompt)| prompt.id != id);
        self.state.question = self.questions.front().map(|(_, prompt)| prompt.clone());
    }
    pub fn clean_turn(&mut self) {
        self.state.approvals.clear();
        self.state.question = None;
        self.approvals.clear();
        self.questions.clear();
        for msg in &mut self.record.messages {
            msg.running = false;
        }
    }
    pub fn materialize(&mut self) {
        self.state.task_id = Some(self.key.clone());
        self.state.flow = self.record.flow.clone();
        if let Some(flow) = &mut self.state.flow
            && flow.phase == FlowPhase::Active
            && let Some(start) = self.started
        {
            let step = &mut flow.steps[flow.index];
            step.seconds = step.seconds.saturating_add(start.elapsed().as_secs());
            step.tokens = step.tokens.saturating_add(self.record.usage.total_tokens);
            flow.tokens = flow.tokens.saturating_add(self.record.usage.total_tokens);
        }
        self.state.title = self.record.title.clone();
        self.state.provider = self.record.provider;
        self.state.review_only = self.record.review_only;
        self.state.parent_title = self.record.parent_title.clone();
        self.state.status = self.status();
        self.record.bound_messages();

        self.state.messages = self
            .record
            .messages
            .iter()
            .map(|message| AiMessage {
                id: message.id.clone(),
                kind: match message.kind.as_str() {
                    "user" => AiMessageKind::User,
                    "command" => AiMessageKind::Command,
                    "error" => AiMessageKind::Error,
                    "info" => AiMessageKind::Info,
                    _ => AiMessageKind::Assistant,
                },
                title: message.title.clone(),
                body: message.body.clone(),
                exit_code: message.exit_code,
                running: message.running,
            })
            .collect();
        self.state.workspace_available = self.workspace.is_some();
        self.state.can_apply = !self.in_flow()
            && !self.record.review_only
            && !self.state.hunk_loading
            && !self.busy()
            && self.client.is_none()
            && self.state.changes.iter().any(|change| change.selected);
    }
    pub fn summary(&self, queue_position: Option<usize>) -> AiTaskSummary {
        AiTaskSummary {
            id: self.key.clone(),
            flow_progress: self.record.flow.as_ref().map(FlowState::progress),
            flow_phase: self.record.flow.as_ref().map(|f| f.phase),
            provider: self.record.provider,
            review_only: self.record.review_only,
            title: self.record.title.clone(),
            status: self.status(),
            context: self.record.context.clone(),
            changes: self.record.changes,
            queue_position,
            elapsed_secs: self
                .record
                .flow
                .as_ref()
                .map(|f| {
                    f.elapsed().saturating_add(if f.unfinished() {
                        self.started.map_or(0, |time| time.elapsed().as_secs())
                    } else {
                        0
                    })
                })
                .or_else(|| self.elapsed()),
        }
    }
}

pub(crate) struct AiTasks {
    pub(super) tasks: Vec<Task>,
    pub(super) current: u64,
    serial: u64,
    pub(super) queue: VecDeque<u64>,
    pub(super) parallelism: usize,
    pub(super) paused: bool,
    pub(super) history: Vec<(PathBuf, Record)>,
    pub(super) store: Store,
    pub(super) pending: Arc<AtomicUsize>,
    pub(super) ticking: bool,
}

impl Default for AiTasks {
    fn default() -> Self {
        Self {
            tasks: vec![],
            current: 0,
            serial: 0,
            queue: VecDeque::new(),
            parallelism: 2,
            paused: false,
            history: vec![],
            store: Store::default(),
            pending: Arc::default(),
            ticking: false,
        }
    }
}
impl AiTasks {
    pub(super) fn find(&self, id: u64) -> Option<&Task> {
        self.tasks.iter().find(|t| t.ticket.id == id)
    }
    pub(super) fn task(&mut self, id: u64) -> Option<&mut Task> {
        self.tasks.iter_mut().find(|t| t.ticket.id == id)
    }
    pub(super) fn turn(&mut self, ticket: Ticket) -> Option<&mut Task> {
        self.task(ticket.id).filter(|t| t.ticket == ticket)
    }
    pub(super) fn insert(&mut self, mut task: Task) -> u64 {
        self.serial += 1;
        task.ticket.id = self.serial;
        if task.key.is_empty() {
            task.key = format!("live:{}", self.serial);
        }
        self.current = self.serial;
        self.tasks.push(task);
        self.current
    }
    pub fn busy_count(&self) -> usize {
        self.tasks.iter().filter(|t| t.busy()).count()
    }
    pub fn waiting(&self) -> usize {
        self.tasks
            .iter()
            .filter(|t| {
                !t.state.approvals.is_empty() || t.state.question.is_some() || t.flow_waiting()
            })
            .count()
    }
    pub fn button_label(&self) -> String {
        let name = tr::common::AGENTS.get();
        let waiting = self.waiting();
        let count = self.busy_count();
        if waiting > 0 {
            format!("{name} !{waiting}")
        } else if count > 0 {
            format!("{name} {count}")
        } else {
            name.into()
        }
    }
    pub fn writing(&self) -> bool {
        self.tasks.iter().any(|t| t.record.phase == Phase::Applying)
    }
    pub fn applying(&self) -> bool {
        self.writing() || self.pending.load(Ordering::Acquire) > 0
    }
    pub(super) fn prioritize(&mut self, key: &str) {
        if let Some(id) = self
            .tasks
            .iter()
            .find(|t| t.key == key)
            .map(|t| t.ticket.id)
            && let Some(i) = self.queue.iter().position(|q| *q == id)
        {
            self.queue.remove(i);
            self.queue.push_front(id);
        }
    }

    /// Admit in FIFO order. Preparing a snapshot is local work and may run
    /// while paused; a queued prompt never reaches the provider until admitted.
    pub(super) fn admit(&mut self) -> Option<Ticket> {
        if self.paused || self.tasks.iter().filter(|t| t.occupied).count() >= self.parallelism {
            return None;
        }
        // Preserve FIFO for runnable tasks. Waiting for the user to inspect
        // one copy must not occupy a worker or block already approved tasks.
        let position = self.queue.iter().position(|id| {
            self.find(*id)
                .is_some_and(|task| !task.record.needs_copy_review || task.copy_allowed)
        })?;
        let id = self.queue[position];
        let task = self.task(id)?;
        if task.preparing || task.workspace.is_none() || task.record.phase != Phase::Queued {
            return None;
        }
        task.occupied = true;
        task.record.phase = Phase::Starting;
        task.started = Some(Instant::now());
        let ticket = task.ticket;
        self.queue.remove(position);
        Some(ticket)
    }
    pub(super) fn next_snapshot(&mut self) -> Option<Ticket> {
        if self.tasks.iter().any(|t| t.preparing) {
            return None;
        }
        let id = self
            .queue
            .iter()
            .copied()
            .find(|id| self.find(*id).is_some_and(|t| t.workspace.is_none()))?;
        let t = self.task(id)?;
        t.preparing = true;
        Some(t.ticket)
    }
    pub(super) fn persist(&mut self, id: u64) {
        let Some(t) = self.task(id) else { return };
        let Some(workspace) = &t.workspace else {
            return;
        };
        let now = chrono::Utc::now();
        t.record.updated = now.timestamp();
        t.record.updated_nanos = now.timestamp_subsec_nanos();
        t.record.error = t.state.error.clone();
        t.record.elapsed_secs = t.elapsed();
        let directory = workspace.task_dir.clone();
        let record = t.record.clone();
        let summary = record.summary();
        let _ = self
            .store
            .sender
            .send(StoreEvent::Save(directory.clone(), Box::new(record)));
        self.history.retain(|(_, r)| r.id != summary.id);
        self.history.insert(0, (directory, summary));
        self.history.truncate(MAX_HISTORY);
    }
    pub(super) fn merge_history(&mut self, saved: Vec<(PathBuf, Record)>) {
        for entry in saved {
            if !self.history.iter().any(|(_, r)| r.id == entry.1.id) {
                self.history.push(entry);
            }
        }
        self.history.truncate(MAX_HISTORY);
    }
    pub fn stop_for_quit(&mut self) -> Vec<Arc<ClientHandle>> {
        self.paused = true;
        self.queue.clear();
        let mut clients = Vec::new();
        let mut save = Vec::new();
        for t in &mut self.tasks {
            t.cancellation.store(true, Ordering::Release);
            if matches!(
                t.record.phase,
                Phase::Running | Phase::Starting | Phase::Queued
            ) {
                t.stop_flow();
                t.clean_turn();
                t.stop_clock();
                t.record.phase = Phase::Cancelled;
                save.push(t.ticket.id);
            }
            if let Some(client) = t.client.take() {
                clients.push(client);
            }
        }
        for id in save {
            self.persist(id);
        }
        clients
    }
    pub fn flush(&self) {
        self.store.flush();
    }

    pub(crate) fn flush_background(&self, cx: &gpui::App) -> gpui::Task<()> {
        let writer = self.store.clone();
        cx.background_executor()
            .spawn(async move { writer.flush() })
    }

    // Only keep a small working set of full logs, previews and reviews.
    // In-flight, selected and unpublished drafts must remain addressable.
    pub(super) fn compact(&mut self) {
        let mut idle = 0;
        let before = self.tasks.len();
        let active = self.current;
        let mut discard = HashSet::new();
        for t in self.tasks.iter().rev() {
            if t.ticket.id == active || t.busy() || t.in_flow() || t.record.phase == Phase::Draft {
                continue;
            }
            idle += 1;
            if idle > MAX_IDLE {
                discard.insert(t.ticket.id);
            }
        }
        self.tasks.retain(|t| !discard.contains(&t.ticket.id));
        if before != self.tasks.len() {
            self.recount();
        }
    }
    pub(super) fn recount(&mut self) {
        let mut authors = HashMap::<PathBuf, (u64, Option<u64>)>::new();
        let names: HashMap<_, _> = self
            .tasks
            .iter()
            .map(|t| (t.ticket.id, t.key.clone()))
            .collect();
        for t in &self.tasks {
            if let Some(review) = &t.review
                && !t.busy()
                && !t.in_flow()
                && !t.record.review_only
            {
                for change in &review.changes {
                    authors
                        .entry(t.source.join(&change.path))
                        .and_modify(|pair| pair.1 = Some(t.ticket.id))
                        .or_insert((t.ticket.id, None));
                }
            }
        }
        for t in &mut self.tasks {
            t.overlaps = 0;
            if t.record.review_only {
                continue;
            }
            for (index, change) in t.review.iter().flat_map(|r| &r.changes).enumerate() {
                let other = authors
                    .get(&t.source.join(&change.path))
                    .and_then(|(first, last)| {
                        if *first == t.ticket.id {
                            *last
                        } else {
                            Some(*first)
                        }
                    });
                if other.is_some() {
                    t.overlaps += 1;
                }
                if let Some(row) = t.state.changes.get_mut(index) {
                    row.also_changed_by = other.and_then(|id| names.get(&id).cloned());
                }
            }
        }
    }
    pub(super) fn panel(&mut self) -> Option<AiPanelState> {
        let mut summaries = Vec::new();
        for task in self.tasks.iter().rev() {
            let position = self
                .queue
                .iter()
                .position(|id| *id == task.ticket.id)
                .map(|p| p + 1);
            summaries.push(task.summary(position));
        }
        summaries.sort_by_key(|s| match (s.status, s.queue_position) {
            (AiTaskStatus::Draft, _) => (0, 0),
            (_, Some(pos)) => (2, pos),
            (status, _) if status.is_busy() => (1, 0),
            _ => (3, 0),
        });
        for (_, r) in &self.history {
            if self.tasks.iter().any(|t| t.record.id == r.id) {
                continue;
            }
            summaries.push(AiTaskSummary {
                id: format!("saved:{}", r.id),
                flow_progress: r.flow_badge.map(|x| x.0),
                flow_phase: r.flow_badge.map(|x| x.1),
                provider: r.provider,
                review_only: r.review_only,
                title: r.title.clone(),
                status: r.phase.ui(),
                context: r.context.clone(),
                changes: r.changes,
                queue_position: None,
                elapsed_secs: r.elapsed_secs,
            });
        }
        let writing = self.writing();
        let parallelism = self.parallelism;
        let paused = self.paused;
        let problem = self
            .store
            .error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        let parent = self
            .find(self.current)?
            .record
            .parent_id
            .as_ref()
            .and_then(|id| {
                self.tasks
                    .iter()
                    .find(|t| &t.record.id == id)
                    .map(|t| t.key.clone())
                    .or_else(|| {
                        self.history
                            .iter()
                            .any(|(_, r)| &r.id == id)
                            .then(|| format!("saved:{id}"))
                    })
            });
        let current = self.task(self.current)?;
        current.state.parent = parent;
        if let Some(error) = problem {
            current.state.error = Some(tr::tasks::save_failed(&error));
        }
        current.materialize();
        let mut state = current.state.clone();
        state.can_apply &= !writing;
        state.parallelism = parallelism;
        state.paused = paused;
        state.overlaps = current.overlaps;
        state.tasks = summaries;
        Some(state)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai_workspace::WorkspaceOptions;
    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            static SEQUENCE: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "rove-board-{}-{}-{}",
                std::process::id(),
                chrono::Utc::now().timestamp_nanos_opt().unwrap(),
                SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            fs::create_dir(path.join("source")).unwrap();
            fs::write(path.join("source/shared.txt"), "before").unwrap();
            Self(path)
        }
        fn task(&self, q: &mut AiTasks) -> u64 {
            let source = self.0.join("source");
            let options = WorkspaceOptions {
                store_root: Some(self.0.join("tasks")),
                ..Default::default()
            };
            let workspace = Workspace::prepare_with_options(&source, &[], options).unwrap();
            let id = q.insert(Task {
                record: Record {
                    id: workspace.id.clone(),
                    phase: Phase::Queued,
                    version: 1,
                    ..Default::default()
                },
                workspace: Some(workspace),
                source,
                ..Default::default()
            });
            q.queue.push_back(id);
            id
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    #[test]
    fn preview_stays_local_until_approved_and_does_not_block_another_task() {
        let f = Fixture::new();
        fs::write(f.0.join("source/.git-credentials"), "only a fixture").unwrap();
        let mut q = AiTasks::default();
        let a = f.task(&mut q);
        let b = f.task(&mut q);
        let t = q.task(a).unwrap();
        t.record.needs_copy_review = true;
        t.run_id = "fresh".into();
        t.request_copy_review();
        assert_eq!(t.status(), AiTaskStatus::WaitingApproval);
        let detail = &t.state.approvals[0].detail;
        assert!(detail.contains("shared.txt") && detail.contains(".git-credentials"));
        assert!(!detail.contains("only a fixture"));
        assert!(!t.is_copy_request("copy/other"));
        assert!(t.is_copy_request("copy/fresh"));
        assert_eq!(q.admit().unwrap().id, b);
        assert!(q.admit().is_none());
        let task = q.task(a).unwrap();
        task.allow_copy();
        assert!(!task.is_copy_request("copy/fresh"));
        assert_eq!(q.admit().unwrap().id, a);
        let workspace = q.find(a).unwrap().workspace.as_ref().unwrap();
        let cancel = AtomicBool::new(false);
        workspace.verify_initial_copy(&cancel).unwrap();
        fs::write(workspace.working_root.join("unexpected.P8"), "dummy").unwrap();
        assert!(workspace.verify_initial_copy(&cancel).is_err());
    }

    #[test]
    fn fifo_pause_priority_and_lower_limit_do_not_interrupt_active_turns() {
        let f = Fixture::new();
        let mut q = AiTasks::default();
        let a = f.task(&mut q);
        let b = f.task(&mut q);
        let c = f.task(&mut q);
        let d = f.task(&mut q);
        assert_eq!(q.admit().unwrap().id, a);
        assert_eq!(q.admit().unwrap().id, b);
        assert_eq!(q.admit(), None);
        q.parallelism = 1;
        q.prioritize(&format!("live:{d}"));
        q.task(a).unwrap().occupied = false;
        assert_eq!(q.admit(), None);
        assert!(q.find(b).unwrap().occupied);
        q.paused = true;
        q.task(b).unwrap().occupied = false;
        assert_eq!(q.admit(), None);
        q.paused = false;
        assert_eq!(q.admit().unwrap().id, d);
        assert_eq!(q.queue, VecDeque::from([c]));
    }
    #[test]
    fn selection_does_not_reroute_events_or_approve_another_task() {
        let mut q = AiTasks::default();
        let first = q.insert(Task::default());
        let second = q.insert(Task::default());
        let ticket = q.find(first).unwrap().ticket;
        let t = q.turn(ticket).unwrap();
        t.state.approvals.push(AiApproval {
            id: "7".into(),
            ..Default::default()
        });
        t.record.message(
            "reuse".into(),
            "assistant",
            "Agent".into(),
            "one".into(),
            false,
        );
        assert_eq!(q.waiting(), 1);
        let panel = q.panel().unwrap();
        assert_eq!(panel.task_id.as_deref(), Some("live:2"));
        assert!(panel.messages.is_empty() && panel.approvals.is_empty());
        assert_eq!(
            panel
                .tasks
                .iter()
                .find(|r| r.id == "live:1")
                .unwrap()
                .status,
            AiTaskStatus::WaitingApproval
        );
        q.task(first).unwrap().ticket.turn += 1;
        assert!(q.turn(ticket).is_none());
        assert_eq!(q.current, second);
    }
    #[test]
    fn concurrent_edits_are_isolated_and_a_stale_second_apply_is_refused() {
        let f = Fixture::new();
        let mut q = AiTasks::default();
        let a = f.task(&mut q);
        let b = f.task(&mut q);
        q.queue.clear();
        let path = PathBuf::from("shared.txt");
        for (i, text) in [(a, "alpha"), (b, "beta")] {
            let t = q.task(i).unwrap();
            let w = t.workspace.as_ref().unwrap();
            fs::write(w.working_root.join(&path), text).unwrap();
            t.review = Some(w.review().unwrap());
            t.state.changes = change_rows(t.review.as_ref(), None, &[]);
            t.record.phase = Phase::Completed;
        }
        q.recount();
        assert_eq!(q.panel().unwrap().overlaps, 1);
        assert_eq!(
            q.panel().unwrap().changes[0].also_changed_by.as_ref(),
            Some(&q.find(a).unwrap().key)
        );
        assert_eq!(
            fs::read_to_string(f.0.join("source/shared.txt")).unwrap(),
            "before"
        );
        let apply = |id| {
            let t = q.find(id).unwrap();
            t.workspace
                .as_ref()
                .unwrap()
                .apply(t.review.as_ref().unwrap(), std::slice::from_ref(&path))
        };
        apply(a).unwrap();
        assert!(apply(b).is_err());
        assert_eq!(
            fs::read_to_string(f.0.join("source/shared.txt")).unwrap(),
            "alpha"
        );
    }
    #[test]
    fn stress_queue_shutdown_and_restore_never_resubmit_or_cross_tasks() {
        let f = Fixture::new();
        let store = f.0.join("tasks");
        let mut expected = Vec::new();
        // Exercise the real asynchronous store and scheduler with synthetic turns.
        // Leave each round with a mix of queued, starting and running work.
        for parallelism in 1..=4 {
            let mut queue = AiTasks {
                paused: true,
                parallelism,
                ..Default::default()
            };
            let ids: Vec<_> = (0..MAX_QUEUED).map(|_| f.task(&mut queue)).collect();
            let last = *ids.last().unwrap();
            queue.prioritize(&format!("live:{last}"));
            assert!(queue.admit().is_none());
            queue.paused = false;
            for index in 0..parallelism {
                let ticket = queue.admit().unwrap();
                assert_eq!(ticket.id, if index == 0 { last } else { ids[index - 1] });
                let task = queue.turn(ticket).unwrap();
                if index == 0 {
                    task.record.phase = Phase::Running;
                    let mut flow =
                        FlowState::new(Template::presets(task.record.provider).remove(1)).unwrap();
                    flow.mark_running();
                    task.record.flow = Some(flow);
                    task.state.approvals.push(AiApproval {
                        id: "mock".into(),
                        ..Default::default()
                    });
                    for message in 0..200 {
                        task.record.message(
                            message.to_string(),
                            "command",
                            "fixture".into(),
                            task.record.id.clone(),
                            true,
                        );
                    }
                    assert_eq!(task.record.messages.len(), MAX_MESSAGES);
                }
                queue.persist(ticket.id);
            }
            assert!(queue.admit().is_none());
            assert_eq!(queue.waiting(), 1);
            let active = queue.panel().unwrap();
            assert_eq!(active.tasks.len(), MAX_QUEUED);
            assert_eq!(
                active
                    .tasks
                    .iter()
                    .filter(|s| s.queue_position.is_some())
                    .count(),
                MAX_QUEUED - parallelism
            );

            assert!(queue.stop_for_quit().is_empty());
            queue.flush();
            assert!(queue.queue.is_empty() && queue.waiting() == 0);
            assert!(queue.store.error.lock().unwrap().is_none());
            for task in &queue.tasks {
                assert!(task.cancellation.load(Ordering::Acquire));
                expected.push(task.record.id.clone());
                let path = &task.workspace.as_ref().unwrap().task_dir;
                // read_record normalizes unfinished tasks after a crash.
                // Inspect the persisted phase before that normalization.
                let saved: Record =
                    serde_json::from_slice(&fs::read(path.join("task.json")).unwrap()).unwrap();
                assert_eq!(
                    (saved.updated, saved.updated_nanos),
                    (task.record.updated, task.record.updated_nanos)
                );
                assert_eq!(saved.id, task.record.id);
                assert_eq!(saved.phase, Phase::Cancelled);
                if task.ticket.id == last {
                    assert_eq!(saved.flow.unwrap().phase, FlowPhase::Stopped);
                    assert_eq!(saved.messages.len(), MAX_MESSAGES);
                    assert!(
                        saved
                            .messages
                            .iter()
                            .all(|m| !m.running && m.body == saved.id)
                    );
                } else {
                    assert!(saved.messages.is_empty());
                }
            }
            drop(queue);

            let mut restored = AiTasks::default();
            restored.merge_history(load_history(&store));
            restored.merge_history(load_history(&store));
            assert_eq!(
                restored
                    .history
                    .iter()
                    .map(|(_, r)| &r.id)
                    .collect::<Vec<_>>(),
                expected.iter().rev().take(30).collect::<Vec<_>>()
            );
            assert!(
                restored
                    .history
                    .iter()
                    .all(|(_, r)| r.phase == Phase::Cancelled && r.messages.is_empty())
            );
            assert!(restored.admit().is_none() && restored.next_snapshot().is_none());
            assert_eq!(restored.busy_count(), 0);
        }
        // The recent-history cap limits display, never on-disk recovery.
        for id in &expected {
            assert_eq!(read_record(&store.join(id)).unwrap().id, *id);
        }
        assert_eq!(fs::read(f.0.join("source/shared.txt")).unwrap(), b"before");
    }

    #[test]
    fn slow_storage_cannot_acknowledge_unwritten_history() {
        use std::time::Duration;
        let (sender, events) = mpsc::channel();
        let writer = Store {
            sender,
            error: Arc::default(),
        };
        let (finished, wait) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            writer.flush();
            finished.send(()).unwrap();
        });
        let StoreEvent::Flush(ack) = events.recv_timeout(Duration::from_secs(5)).unwrap() else {
            panic!("missing flush")
        };
        // Hold the acknowledgement beyond the former two-second deadline.
        assert_eq!(
            wait.recv_timeout(Duration::from_millis(2100)),
            Err(mpsc::RecvTimeoutError::Timeout)
        );
        ack.send(()).unwrap();
        wait.recv_timeout(Duration::from_secs(5)).unwrap();
        thread.join().unwrap();
    }

    #[test]
    fn disconnected_history_writer_reports_failure() {
        let (sender, events) = mpsc::channel();
        let writer = Store {
            sender,
            error: Arc::default(),
        };
        drop(events);
        writer.flush();
        assert!(writer.error.lock().unwrap().is_some());
    }

    #[test]
    fn shutdown_cancels_the_queue_without_relaunching_it_from_history() {
        let f = Fixture::new();
        let mut q = AiTasks::default();
        let a = f.task(&mut q);
        let b = f.task(&mut q);
        q.admit().unwrap();
        q.stop_for_quit();
        q.flush();
        assert!(q.queue.is_empty());
        for id in [a, b] {
            assert!(q.find(id).unwrap().cancellation.load(Ordering::Acquire));
        }
        let records = load_history(&f.0.join("tasks"));
        assert_eq!(records.len(), 2);
        assert!(records.iter().all(|(_, r)| r.phase == Phase::Cancelled));
    }
}
