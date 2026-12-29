//! Native task lifecycle. Provider output is evidence of activity, never the source of a diff.
use crate::agents::{ClientHandle, Provider};
use crate::ai_panel::{
    AiApproval, AiChange, AiChangeKind, AiMessage, AiMessageKind, AiPanelEvent, AiPanelState,
    AiQuestion, AiQuestionRequest, AiTaskStatus, AiTaskSummary, ApprovalDecision,
};
use crate::ai_workspace::{self, ChangeKind, Review, Workspace};
use crate::app::Rove;
use crate::codex_client::{self, ClientEvent, TokenUsage};
mod checks;
mod collaboration;
mod flow;
mod fragments;
use crate::pipeline::{FlowAction, FlowPhase, FlowState, Role, StepStatus, Template};
use gpui::{Context, Timer, Window};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};

mod queue;
mod review;
mod runtime;
use crate::tr;
use queue::{Task, Ticket};

// Only summaries are capped. Older workspaces remain on disk.
const MAX_HISTORY: usize = 30;
const MAX_MESSAGES: usize = 160;
const MAX_BODY: usize = 24 * 1024;

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
enum Phase {
    #[default]
    Draft,
    Queued,
    Starting,
    Running,
    Completed,
    Cancelled,
    Failed,
    Applying,
    Applied,
}
impl Phase {
    fn ui(self) -> AiTaskStatus {
        match self {
            Self::Draft => AiTaskStatus::Draft,
            Self::Queued => AiTaskStatus::Queued,
            Self::Starting => AiTaskStatus::Starting,
            Self::Running => AiTaskStatus::Running,
            Self::Completed => AiTaskStatus::Completed,
            Self::Cancelled => AiTaskStatus::Cancelled,
            Self::Failed => AiTaskStatus::Failed,
            Self::Applying => AiTaskStatus::Applying,
            Self::Applied => AiTaskStatus::Applied,
        }
    }
    fn busy(self) -> bool {
        matches!(
            self,
            Self::Queued | Self::Starting | Self::Running | Self::Applying
        )
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Message {
    id: String,
    kind: String,
    title: String,
    body: String,
    exit_code: Option<i32>,
    running: bool,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum ReviewOrigin {
    #[default]
    Fresh,
    Unverified,
}

fn restored_review() -> ReviewOrigin {
    ReviewOrigin::Unverified
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Record {
    // History deliberately omits transient path/hunk choices. Never infer
    // consent from their absence, even for a legacy or compacted task.
    #[serde(skip, default = "restored_review")]
    review_origin: ReviewOrigin,
    #[serde(default)]
    needs_copy_review: bool,
    version: u32,
    id: String,
    title: String,
    prompt: String,
    thread_id: Option<String>,
    #[serde(default)]
    provider: Provider,
    #[serde(default)]
    review_only: bool,
    #[serde(default)]
    parent_id: Option<String>,
    #[serde(default)]
    parent_title: Option<String>,
    #[serde(default)]
    reviewed_digest: Option<String>,
    #[serde(default)]
    flow: Option<FlowState>,
    #[serde(skip)]
    flow_badge: Option<((usize, usize), FlowPhase)>,
    phase: Phase,
    messages: Vec<Message>,
    usage: TokenUsage,
    #[serde(default)]
    error: Option<String>,
    updated: i64,
    // Preserve the v1 timestamp in seconds. A shutdown can flush a full
    // queue within one second, so also persist the fractional part.
    #[serde(default)]
    updated_nanos: u32,
    #[serde(default)]
    context: String,
    #[serde(default)]
    changes: usize,
    #[serde(default)]
    elapsed_secs: Option<u64>,
}
impl Record {
    fn summary(&self) -> Self {
        Self {
            version: self.version,
            flow_badge: self
                .flow
                .as_ref()
                .map(|f| (f.progress(), f.phase))
                .or(self.flow_badge),
            provider: self.provider,
            review_only: self.review_only,
            parent_id: self.parent_id.clone(),
            parent_title: self.parent_title.clone(),
            id: self.id.clone(),
            title: self.title.clone(),
            phase: self.phase,
            updated: self.updated,
            updated_nanos: self.updated_nanos,
            context: self.context.clone(),
            changes: self.changes,
            elapsed_secs: self.elapsed_secs,
            ..Self::default()
        }
    }
    fn bound_messages(&mut self) {
        let mut bytes: usize = self
            .messages
            .iter()
            .map(|message| message.body.len() + message.title.len())
            .sum();
        while bytes > 512 * 1024 && self.messages.len() > 1 {
            let first = self.messages.remove(0);
            bytes = bytes.saturating_sub(first.body.len() + first.title.len());
        }
    }
    fn message(&mut self, id: String, kind: &str, title: String, body: String, running: bool) {
        if self.messages.len() >= MAX_MESSAGES {
            self.messages.remove(0);
        }
        self.messages.push(Message {
            id,
            kind: kind.into(),
            title,
            body: bounded(&body),
            exit_code: None,
            running,
        });
        self.bound_messages();
    }
    fn append(&mut self, id: &str, text: &str, replace: bool) {
        if let Some(message) = self.messages.iter_mut().find(|message| message.id == id) {
            message.body = bounded(&if replace {
                text.to_owned()
            } else {
                format!("{}{}", message.body, text)
            });
        }
        self.bound_messages();
    }
}

/// A single writer preserves lifecycle order without filesystem IO on the UI thread.
#[derive(Clone)]
struct Store {
    sender: mpsc::Sender<StoreEvent>,
    error: Arc<Mutex<Option<String>>>,
}
enum StoreEvent {
    Save(PathBuf, Box<Record>),
    Flush(mpsc::SyncSender<()>),
}
impl Store {
    fn flush(&self) {
        // Save and Flush share a FIFO. A slow sync_all must not be mistaken
        // for an acknowledgement of the last cancellation record.
        let (done, receive) = mpsc::sync_channel(1);
        if self.sender.send(StoreEvent::Flush(done)).is_err() || receive.recv().is_err() {
            *self.error.lock().unwrap_or_else(|e| e.into_inner()) =
                Some(tr::tasks::STORAGE_UNAVAILABLE.get().into());
        }
    }
}

impl Default for Store {
    fn default() -> Self {
        let (sender, receiver) = mpsc::channel::<StoreEvent>();
        let error = Arc::new(Mutex::new(None));
        let sink = error.clone();
        std::thread::spawn(move || {
            for event in receiver {
                match event {
                    StoreEvent::Save(directory, record) => {
                        if let Err(problem) = save_record(&directory, &record) {
                            *sink.lock().unwrap_or_else(|e| e.into_inner()) =
                                Some(problem.to_string());
                        }
                    }
                    StoreEvent::Flush(done) => {
                        let _ = done.send(());
                    }
                }
            }
        });
        Self { sender, error }
    }
}

struct Pending(Arc<AtomicUsize>);
impl Pending {
    fn new(count: &Arc<AtomicUsize>) -> Self {
        count.fetch_add(1, Ordering::AcqRel);
        Self(count.clone())
    }
}
impl Drop for Pending {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

pub(crate) use queue::AiTasks;

impl Rove {
    pub fn load_ai_history(&mut self, cx: &mut Context<Self>) {
        let read = cx
            .background_executor()
            .spawn(async { load_history(&ai_workspace::default_store_root()) });
        cx.spawn(async move |entity, cx| {
            let history = read.await;
            let _ = entity.update(cx, |this, cx| {
                this.ai.merge_history(history);
                this.sync_ai(cx);
            });
        })
        .detach();
    }

    pub fn open_ai(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ai_visible
            && self
                .ai_panel
                .read(cx)
                .focus_handle
                .contains_focused(window, cx)
        {
            self.ai_visible = false;
            self.focus.focus(window);
            cx.notify();
            return;
        }
        self.ai_visible = true;
        self.terminal_visible = false;
        self.shell_visible = false;
        if self.ai.tasks.is_empty()
            || self
                .ai
                .find(self.ai.current)
                .is_some_and(|t| t.record.phase == Phase::Draft && t.record.parent_id.is_none())
        {
            self.new_ai_draft();
        }
        self.sync_ai(cx);
        if self.ai_visible {
            self.focus_ai(window, cx);
        }
    }

    fn focus_ai(&self, window: &mut Window, cx: &mut Context<Self>) {
        let panel = self.ai_panel.read(cx);
        if self
            .ai
            .find(self.ai.current)
            .is_some_and(|t| t.record.phase == Phase::Draft)
        {
            panel.focus_prompt(window, cx);
        } else {
            panel.focus_handle.focus(window);
        }
    }

    pub fn open_claude_task(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.terminal_visible = false;
        self.shell_visible = false;
        self.ai_visible = true;
        self.draft_with_provider(Provider::Claude);
        self.sync_ai(cx);
        if self.ai_visible {
            self.focus_ai(window, cx);
        }
    }

    fn new_ai_draft(&mut self) {
        let provider = self
            .ai
            .find(self.ai.current)
            .map_or(Provider::Codex, |t| t.record.provider);
        self.draft_with_provider(provider);
    }

    fn draft_with_provider(&mut self, provider: Provider) {
        let tab = self.panes[self.active].tab();
        if tab.remote.is_some() || tab.archive.is_some() {
            let error = tr::tasks::LOCAL_FOLDER_REQUIRED.get();
            if let Some(task) = self.ai.task(self.ai.current) {
                task.state.error = Some(error.into());
            } else {
                self.status = Some(error.into());
                self.ai_visible = false;
            }
            return;
        }
        let source = tab.path.clone();
        let selected = self.selected_paths();
        if let Some(existing) = self.ai.tasks.iter().find(|t| {
            t.record.phase == Phase::Draft
                && t.record.parent_id.is_none()
                && t.record.provider == provider
                && t.source == source
                && t.selected == selected
        }) {
            self.ai.current = existing.ticket.id;
            return;
        }
        let paths = if selected.is_empty() {
            vec![source.display().to_string()]
        } else {
            selected.iter().map(|p| p.display().to_string()).collect()
        };
        let name = source
            .file_name()
            .unwrap_or(source.as_os_str())
            .to_string_lossy();
        let context = match selected.as_slice() {
            [] => name.to_string(),
            [path] => path
                .file_name()
                .unwrap_or(path.as_os_str())
                .to_string_lossy()
                .into_owned(),
            many => format!("{name} · {}", many.len()),
        };
        let record = Record {
            version: 1,
            title: tr::tasks::new_task(&provider.label()),
            provider,
            context,
            ..Default::default()
        };
        self.ai.insert(Task {
            source,
            selected,
            record,
            state: AiPanelState {
                context_paths: paths,
                ..Default::default()
            },
            ..Default::default()
        });
    }

    fn sync_ai(&mut self, cx: &mut Context<Self>) {
        self.ai.compact();
        if self.ai_visible
            && let Some(mut state) = self.ai.panel()
        {
            if state.status == AiTaskStatus::Draft {
                state.templates = self.places.flows.clone();
            }
            self.ai_panel
                .update(cx, |panel, cx| panel.set_state(state, cx));
        }
        if self.ai_visible && !self.ai.ticking && self.ai.tasks.iter().any(|t| t.started.is_some())
        {
            self.ai.ticking = true;
            cx.spawn(async move |view, cx| {
                loop {
                    Timer::after(std::time::Duration::from_secs(1)).await;
                    if !view
                        .update(cx, |this, cx| {
                            if this.quitting
                                || !this.ai_visible
                                || !this.ai.tasks.iter().any(|t| t.started.is_some())
                            {
                                this.ai.ticking = false;
                                return false;
                            }
                            this.sync_ai(cx);
                            true
                        })
                        .unwrap_or(false)
                    {
                        break;
                    }
                }
            })
            .detach();
        }
        cx.notify();
    }

    pub fn ai_event(&mut self, event: &AiPanelEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.quitting {
            return;
        }
        let id = self.ai.current;
        match event {
            AiPanelEvent::Submit(prompt) | AiPanelEvent::Continue(prompt) => {
                self.submit_ai(prompt.trim(), cx);
                self.ai_panel.read(cx).focus_handle.focus(window);
            }
            AiPanelEvent::SetFlow(template) => self.set_flow(template.clone(), false),
            AiPanelEvent::SaveFlow(template) => self.set_flow(Some(template.clone()), true),
            AiPanelEvent::DeleteFlow(name) => {
                self.places.flows.retain(|t| t.name != *name);
                if let Some(t) = self.ai.task(id).filter(|t| t.record.phase == Phase::Draft)
                    && t.state.flow_draft.as_ref().is_some_and(|f| f.name == *name)
                {
                    t.state.flow_draft = None;
                }
            }
            AiPanelEvent::FlowAction(action) => self.flow_action(id, action, cx),
            AiPanelEvent::SetProvider(provider) => {
                if let Some(t) = self
                    .ai
                    .task(id)
                    .filter(|t| t.record.phase == Phase::Draft && !t.record.review_only)
                {
                    t.state.flow_draft = None;
                    t.record.provider = *provider;
                    if t.state.auto_review.is_some() {
                        t.state.auto_review = Some(provider.other());
                    }
                }
            }
            AiPanelEvent::SetAutoReview(target) => {
                if let Some(t) = self
                    .ai
                    .task(id)
                    .filter(|t| t.record.phase == Phase::Draft && !t.record.review_only)
                {
                    t.state.flow_draft = None;
                    t.state.auto_review = target.filter(|p| *p != t.record.provider);
                }
            }
            AiPanelEvent::RequestReview(provider) => {
                if self.branch_ai(id, *provider, true, true, cx) {
                    self.ai_panel.read(cx).focus_handle.focus(window);
                }
            }
            AiPanelEvent::Handoff(provider) => {
                if self.branch_ai(id, *provider, false, true, cx) {
                    self.sync_ai(cx);
                    self.focus_ai(window, cx);
                    return;
                }
            }
            AiPanelEvent::ToggleHunk { key, index } => {
                if let Some(t) = self.ai.task(id) {
                    t.toggle_part(key, *index);
                }
            }
            AiPanelEvent::NewTask => {
                self.new_ai_draft();
                self.sync_ai(cx);
                if self.ai_visible {
                    self.focus_ai(window, cx);
                }
                return;
            }
            AiPanelEvent::Close => {
                self.ai_visible = false;
                self.focus.focus(window);
            }
            AiPanelEvent::ToggleExpanded => self.ai_expanded = !self.ai_expanded,
            AiPanelEvent::TogglePause => {
                self.ai.paused = !self.ai.paused;
                self.pump_ai(cx);
            }
            AiPanelEvent::SetParallelism(limit) => {
                self.ai.parallelism = (*limit).clamp(1, 4);
                self.pump_ai(cx);
            }
            AiPanelEvent::Prioritize(key) => {
                self.ai.prioritize(key);
                self.pump_ai(cx);
            }
            AiPanelEvent::SelectTask(key) => {
                self.select_ai(key, cx);
                self.sync_ai(cx);
                self.focus_ai(window, cx);
                return;
            }
            AiPanelEvent::Cancel => self.cancel_ai(id, cx),
            AiPanelEvent::ApplySelected => self.apply_ai(id, cx),
            AiPanelEvent::SelectChange(key) => self.preview_ai(id, key.clone(), cx),
            AiPanelEvent::RefreshReview => {
                if !self.ai.find(id).is_some_and(|t| t.in_flow())
                    && self
                        .ai
                        .find(id)
                        .is_some_and(|t| !t.busy() && t.workspace.is_some())
                {
                    self.finish_ai(id, cx);
                }
            }
            AiPanelEvent::BrowseWorkspace => {
                if let Some(workspace) = self.ai.find(id).and_then(|t| t.workspace.clone()) {
                    self.navigate(0, workspace.source_root, true, cx);
                    self.navigate(1, workspace.working_root, true, cx);
                    self.ai_expanded = false;
                    self.focus.focus(window);
                }
            }
            AiPanelEvent::ToggleChange(key) => {
                if let Some(t) = self.ai.task(id) {
                    t.toggle_whole(key);
                }
            }
            AiPanelEvent::SetAllChanges(selected) => {
                if let Some(t) = self.ai.task(id) {
                    t.mark_all(*selected);
                }
            }
            AiPanelEvent::Approve {
                task_id,
                id: request_id,
                decision,
            } => {
                if let Some(t) = self.ai.task(id).filter(|t| &t.key == task_id)
                    && t.is_copy_request(request_id)
                {
                    if *decision == ApprovalDecision::Once {
                        t.allow_copy();
                        self.pump_ai(cx);
                    } else {
                        self.cancel_ai(id, cx);
                    }
                    self.ai_panel.read(cx).focus_handle.focus(window);
                } else if let Some(t) = self.ai.task(id).filter(|t| &t.key == task_id)
                    && let (Some(client), Some(request)) =
                        (&t.client, t.approvals.get(request_id).cloned())
                {
                    let action = match decision {
                        ApprovalDecision::Once => codex_client::ApprovalDecision::Accept,
                        _ => codex_client::ApprovalDecision::Decline,
                    };
                    match client.approve(request, action) {
                        Ok(()) => {
                            t.approvals.remove(request_id);
                            t.state.approvals.retain(|a| &a.id != request_id);
                            self.ai_panel.read(cx).focus_handle.focus(window);
                        }
                        Err(e) => t.state.error = Some(e),
                    }
                }
            }
            AiPanelEvent::Answer {
                task_id,
                id: request_id,
                answers,
            } => {
                if let Some(t) = self.ai.task(id).filter(|t| &t.key == task_id)
                    && let (Some(client), Some(request)) =
                        (&t.client, t.pending_question_id(request_id))
                {
                    let answers: BTreeMap<_, _> = answers
                        .iter()
                        .map(|(k, v)| (k.clone(), vec![v.clone()]))
                        .collect();
                    match client.answer(request, answers) {
                        Ok(()) => {
                            t.resolve_question(request_id);
                            self.ai_panel.read(cx).focus_handle.focus(window);
                        }
                        Err(e) => t.state.error = Some(e),
                    }
                }
            }
        }
        self.sync_ai(cx);
    }
}

fn bounded(text: &str) -> String {
    if text.len() <= MAX_BODY {
        return text.into();
    }
    let mut end = MAX_BODY;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    crate::tr::common::output_truncated(&(&text[..end]))
}
fn status_label(status: &str) -> &str {
    match status {
        "completed" => crate::tr::tasks::DONE.get(),
        "failed" => crate::tr::tasks::ERROR.get(),
        "declined" => crate::tr::tasks::DENIED.get(),
        "interrupted" => crate::tr::tasks::STOPPED.get(),
        "inProgress" => crate::tr::tasks::RUNNING.get(),
        _ => crate::tr::tasks::UPDATING.get(),
    }
}
fn namespace_event(event: &mut ClientEvent, run_id: &str) {
    match event {
        ClientEvent::MessageDelta { item_id, .. }
        | ClientEvent::MessageCompleted { item_id, .. }
        | ClientEvent::CommandStarted { item_id, .. }
        | ClientEvent::CommandOutput { item_id, .. }
        | ClientEvent::CommandCompleted { item_id, .. } => *item_id = format!("{run_id}:{item_id}"),
        _ => {}
    }
}
fn change_rows(
    review: Option<&Review>,
    previous: Option<&Review>,
    rows: &[AiChange],
) -> Vec<AiChange> {
    let selection: HashMap<_, _> = rows
        .iter()
        .filter_map(|row| {
            let change = previous?.changes.get(row.key.parse::<usize>().ok()?)?;
            Some((&change.path, (change, row)))
        })
        .collect();
    review
        .map(|review| {
            review
                .changes
                .iter()
                .enumerate()
                .map(|(index, change)| AiChange {
                    also_changed_by: None,
                    partial: false,
                    key: index.to_string(),
                    path: change.path.display().to_string(),
                    kind: match change.kind {
                        ChangeKind::Added => AiChangeKind::Added,
                        ChangeKind::Modified => AiChangeKind::Modified,
                        ChangeKind::Deleted => AiChangeKind::Deleted,
                    },
                    added: 0,
                    removed: 0,
                    selected: selection.get(&change.path).map_or(
                        previous.is_none(),
                        |(old, row)| {
                            row.selected
                                && !row.partial
                                && old.before == change.before
                                && old.after == change.after
                        },
                    ),
                })
                .collect()
        })
        .unwrap_or_default()
}
fn save_record(directory: &Path, record: &Record) -> io::Result<()> {
    let target = directory.join("task.json");
    let temporary = directory.join(".task.json.tmp");
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&temporary)?;
    serde_json::to_writer(&mut file, record)?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    fs::rename(temporary, target)
}
fn load_history(root: &Path) -> Vec<(PathBuf, Record)> {
    let mut history: Vec<_> = fs::read_dir(root)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter_map(|entry| {
            if !entry.file_type().ok()?.is_dir() {
                return None;
            }
            let record = read_record(&entry.path()).ok()?;
            Some((entry.path(), record.summary()))
        })
        .collect();
    // Filesystem iteration order is unspecified. Break ties in legacy
    // second-resolution records by their timestamp-prefixed workspace IDs.
    history.sort_unstable_by(|(_, a), (_, b)| {
        (b.updated, b.updated_nanos, &b.id).cmp(&(a.updated, a.updated_nanos, &a.id))
    });
    history.truncate(MAX_HISTORY);
    history
}
fn read_record(directory: &Path) -> io::Result<Record> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(directory.join("task.json"))?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > 4 * 1024 * 1024 {
        return Err(io::Error::other(crate::tr::tasks::UNSUPPORTED_FILE.get()));
    }
    let mut bytes = Vec::new();
    file.take(4 * 1024 * 1024 + 1).read_to_end(&mut bytes)?;
    let mut record: Record = serde_json::from_slice(&bytes)?;
    if record.version != 1 {
        return Err(io::Error::other(
            crate::tr::tasks::UNSUPPORTED_VERSION.get(),
        ));
    }
    if let Some(flow) = &mut record.flow {
        if !flow.restore() {
            return Err(io::Error::other(tr::tasks::INVALID_SAVED_WORKFLOW.get()));
        }
        if flow.phase == FlowPhase::Stopped {
            record.review_only = !flow.may_edit();
            record.thread_id = None;
        }
    }
    if record.phase.busy() {
        record.phase = Phase::Cancelled;
    }
    for message in &mut record.messages {
        message.running = false;
        if message.kind == "info"
            && message.title == Provider::Codex.label()
            && message.id.starts_with("diagnostic-")
        {
            message.body = codex_client::safe_diagnostic(&message.body);
        }
    }
    record.bound_messages();
    Ok(record)
}

#[cfg(test)]
mod tests {
    use super::namespace_event;
    use super::{
        Message, Phase, Record, bounded, change_rows, load_history, read_record, save_record,
    };
    use crate::ai_workspace::{Change, ChangeKind, EntryKind, EntryStamp, Review};
    use crate::codex_client::ClientEvent;
    #[test]
    fn resumed_server_item_ids_do_not_replace_previous_messages() {
        let mut record = Record::default();
        for (run, text) in [("first", "First answer"), ("resumed", "Second answer")] {
            let mut event = ClientEvent::MessageCompleted {
                item_id: "reused-server-id".into(),
                text: text.into(),
            };
            namespace_event(&mut event, run);
            if let ClientEvent::MessageCompleted { item_id, text } = event {
                if !record.messages.iter().any(|message| message.id == item_id) {
                    record.message(
                        item_id.clone(),
                        "assistant",
                        "Codex".into(),
                        String::new(),
                        false,
                    );
                }
                record.append(&item_id, &text, true);
            }
        }
        assert_eq!(record.messages.len(), 2);
        assert_eq!(record.messages[0].body, "First answer");
        assert_eq!(record.messages[1].body, "Second answer");
    }
    #[test]
    fn partial_apply_keeps_excluded_changes_unselected_when_indices_shift() {
        let change = |name: &str| Change {
            path: name.into(),
            kind: ChangeKind::Added,
            before: None,
            after: Some(EntryStamp {
                kind: EntryKind::File,
                size: 1,
                mode: 0o644,
                hash: "fixture".into(),
            }),
            preview: String::new(),
            preview_truncated: false,
        };
        let before = Review {
            changes: vec![change("a.txt"), change("b.txt")],
            exclusions: Default::default(),
        };
        let mut rows = change_rows(Some(&before), None, &[]);
        rows[1].selected = false;
        let after = Review {
            changes: vec![change("b.txt")],
            exclusions: Default::default(),
        };
        let refreshed = change_rows(Some(&after), Some(&before), &rows);
        assert_eq!(refreshed[0].key, "0");
        assert!(!refreshed[0].selected);
    }
    #[test]
    fn recovers_interrupted_task_without_replaying_live_state() {
        let root = std::env::temp_dir().join(format!("rove-history-{}", std::process::id()));
        let task = root.join("task");
        std::fs::create_dir_all(&task).unwrap();
        let record = Record {
            version: 1,
            id: "one".into(),
            phase: Phase::Running,
            error: Some("Connection timed out".into()),
            messages: vec![Message {
                id: "m".into(),
                kind: "command".into(),
                title: "test".into(),
                body: "output".into(),
                exit_code: None,
                running: true,
            }],
            ..Record::default()
        };
        save_record(&task, &record).unwrap();
        let restored = load_history(&root);
        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].1.phase, Phase::Cancelled);
        assert!(restored[0].1.messages.is_empty());
        assert!(!read_record(&task).unwrap().messages[0].running);
        assert_eq!(
            read_record(&task).unwrap().error.as_deref(),
            Some("Connection timed out")
        );
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn legacy_task_timestamps_still_load_as_whole_seconds() {
        let old = Record {
            version: 1,
            updated: 1_700_000_000,
            ..Record::default()
        };
        let mut json = serde_json::to_value(old).unwrap();
        json.as_object_mut().unwrap().remove("updated_nanos");
        let restored: Record = serde_json::from_value(json).unwrap();
        assert_eq!(
            (restored.updated, restored.updated_nanos),
            (1_700_000_000, 0)
        );
    }
    #[test]
    fn bounds_unicode_output() {
        let output = bounded(&"🦀".repeat(20_000));
        assert!(output.len() < 25 * 1024);
        assert!(output.contains("output truncated"));
    }
}
