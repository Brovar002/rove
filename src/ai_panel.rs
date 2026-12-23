//! Native task and review UI. The controller owns task execution, permissions,
//! workspace state, selected changes and applying edits. This view emits intents.

mod board;
mod coordination;
mod flow;
use crate::agents::Provider;
use crate::icons::Icon;
use crate::input::{InputEvent, TextInput};
use crate::kit::{self, Tone};
use crate::pipeline::{FlowAction, FlowPhase, FlowState, Template};
use crate::theme::rgb;
use board::Fields;
use gpui::{prelude::*, *};
use std::collections::{HashMap, VecDeque};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

const BASE: u32 = 0x101419;
const PANEL: u32 = 0x151b21;
const LINE: u32 = 0x303f4b;
const TEXT: u32 = 0xd6e0e8;
const MUTED: u32 = 0x8293a1;
const ACCENT: u32 = 0x62b5df;
const GREEN: u32 = 0xa2c7a6;
const RED: u32 = 0xdf9a98;
const YELLOW: u32 = 0xd8d6ba;
const ROW_HEIGHT: f32 = 21.0;
const MAX_LOG_BYTES: usize = 512 * 1024;
const MAX_LOG_ROWS: usize = 4000;
const MAX_DIFF_BYTES: usize = 256 * 1024;
const MAX_DIFF_ROWS: usize = 6000;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AiPanelState {
    pub task_id: Option<String>,
    pub provider: Provider,
    pub auto_review: Option<Provider>,
    pub flow: Option<FlowState>,
    pub templates: Vec<Template>,
    pub flow_draft: Option<Template>,
    pub review_only: bool,
    pub parent: Option<String>,
    pub parent_title: Option<String>,
    pub hunks: Vec<AiHunk>,
    pub hunk_loading: bool,
    pub title: String,
    pub status: AiTaskStatus,
    pub context_paths: Vec<String>,
    pub messages: Vec<AiMessage>,
    pub changes: Vec<AiChange>,
    pub selected_change: Option<String>,
    pub selected_diff: String,
    pub approvals: Vec<AiApproval>,
    pub question: Option<AiQuestionRequest>,
    pub tasks: Vec<AiTaskSummary>,
    pub parallelism: usize,
    pub paused: bool,
    pub overlaps: usize,
    pub error: Option<String>,
    pub can_apply: bool,
    pub workspace_available: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AiTaskStatus {
    #[default]
    Draft,
    Queued,
    Starting,
    Running,
    WaitingApproval,
    WaitingInput,
    Reviewing,
    Completed,
    Cancelled,
    Failed,
    Applying,
    Applied,
}

impl AiTaskStatus {
    pub fn is_busy(self) -> bool {
        matches!(
            self,
            Self::Queued
                | Self::Starting
                | Self::Running
                | Self::WaitingApproval
                | Self::WaitingInput
                | Self::Reviewing
                | Self::Applying
        )
    }

    fn label(self) -> &'static str {
        match self {
            Self::Draft => crate::tr::agents::NEW_TASK.get(),
            Self::Queued => crate::tr::agents::QUEUED_STATUS.get(),
            Self::Starting => crate::tr::common::PREPARING.get(),
            Self::Running => crate::tr::agents::TASK_RUNNING.get(),
            Self::WaitingApproval => crate::tr::agents::NEEDS_APPROVAL.get(),
            Self::WaitingInput => crate::tr::agents::NEEDS_INPUT.get(),
            Self::Reviewing => crate::tr::agents::CHECKING_CHANGES.get(),
            Self::Completed => crate::tr::agents::READY_FOR_REVIEW.get(),
            Self::Cancelled => crate::tr::common::STOPPED.get(),
            Self::Failed => crate::tr::agents::ERROR.get(),
            Self::Applying => crate::tr::agents::APPLYING.get(),
            Self::Applied => crate::tr::agents::APPLIED.get(),
        }
    }

    fn color(self) -> u32 {
        match self {
            Self::WaitingApproval | Self::WaitingInput => YELLOW,
            Self::Completed | Self::Applied => GREEN,
            Self::Failed => RED,
            Self::Queued => 0xc3abc5,
            Self::Draft | Self::Cancelled => MUTED,
            _ => ACCENT,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AiMessage {
    pub id: String,
    pub kind: AiMessageKind,
    pub title: String,
    pub body: String,
    pub exit_code: Option<i32>,
    pub running: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AiMessageKind {
    User,
    Assistant,
    Command,
    #[default]
    Info,
    Error,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AiChange {
    pub partial: bool,
    pub also_changed_by: Option<String>,
    pub key: String,
    pub path: String,
    pub kind: AiChangeKind,
    pub added: usize,
    pub removed: usize,
    pub selected: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AiHunk {
    pub title: String,
    pub diff: String,
    pub selected: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AiChangeKind {
    Added,
    #[default]
    Modified,
    Deleted,
}

impl AiChangeKind {
    fn label(self) -> &'static str {
        match self {
            Self::Added => "A",
            Self::Modified => "M",
            Self::Deleted => "D",
        }
    }

    fn color(self) -> u32 {
        match self {
            Self::Added => GREEN,
            Self::Deleted => RED,
            Self::Modified => ACCENT,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AiApproval {
    pub id: String,
    pub title: String,
    pub detail: String,
    pub allow_session: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApprovalDecision {
    Once,
    Session,
    Deny,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AiQuestionRequest {
    pub id: String,
    pub questions: Vec<AiQuestion>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AiQuestion {
    pub id: String,
    pub title: String,
    pub options: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AiTaskSummary {
    pub flow_progress: Option<(usize, usize)>,
    pub flow_phase: Option<crate::pipeline::FlowPhase>,
    pub provider: Provider,
    pub review_only: bool,
    pub id: String,
    pub context: String,
    pub changes: usize,
    pub queue_position: Option<usize>,
    pub elapsed_secs: Option<u64>,
    pub title: String,
    pub status: AiTaskStatus,
}

#[derive(Clone, Debug)]
pub enum AiPanelEvent {
    SetFlow(Option<Template>),
    SaveFlow(Template),
    DeleteFlow(String),
    FlowAction(FlowAction),
    SetProvider(Provider),
    SetAutoReview(Option<Provider>),
    RequestReview(Provider),
    Handoff(Provider),
    ToggleHunk {
        key: String,
        index: usize,
    },
    Submit(String),
    Continue(String),
    NewTask,
    TogglePause,
    SetParallelism(usize),
    Prioritize(String),
    Cancel,
    Approve {
        task_id: String,
        id: String,
        decision: ApprovalDecision,
    },
    Answer {
        task_id: String,
        id: String,
        answers: Vec<(String, String)>,
    },
    SelectTask(String),
    SelectChange(String),
    ToggleChange(String),
    SetAllChanges(bool),
    RefreshReview,
    ApplySelected,
    BrowseWorkspace,
    ToggleExpanded,
    Close,
}

actions!(
    rove_ai_panel,
    [
        ClosePanel,
        NewAgentTask,
        SwitchProvider,
        ReviewWithPeer,
        HandOffTask,
        ParentTask,
        PreviousHunk,
        NextHunk,
        ApplySelection,
        PreviousAgentTask,
        NextAgentTask,
        PauseQueue,
        PrioritizeTask,
        CancelTask,
        FocusComposer,
        OneSlot,
        TwoSlots,
        ThreeSlots,
        FourSlots,
        SubmitPrompt,
        NextSection,
        PreviousSection,
        ScrollUp,
        ScrollDown,
        ToggleSelectedChange,
        OpenSelectedChange,
        FocusNext,
        FocusPrevious
    ]
);

pub fn init(cx: &mut App) {
    flow::init(cx);
    let panel = Some("RoveAI");
    cx.bind_keys([
        KeyBinding::new("secondary-n", NewAgentTask, panel),
        KeyBinding::new("secondary-alt-p", SwitchProvider, panel),
        KeyBinding::new("secondary-alt-r", ReviewWithPeer, panel),
        KeyBinding::new("secondary-alt-j", HandOffTask, panel),
        KeyBinding::new("secondary-alt-b", ParentTask, panel),
        KeyBinding::new("left", PreviousHunk, Some("RoveAI && !RoveTextInput")),
        KeyBinding::new("right", NextHunk, Some("RoveAI && !RoveTextInput")),
        KeyBinding::new(
            "secondary-shift-enter",
            ApplySelection,
            Some("RoveAI && !RoveTextInput"),
        ),
        KeyBinding::new("secondary-shift-a", ClosePanel, panel),
        KeyBinding::new("secondary-,", crate::app::OpenSettings, panel),
        KeyBinding::new("secondary-[", PreviousAgentTask, panel),
        KeyBinding::new("secondary-]", NextAgentTask, panel),
        KeyBinding::new("secondary-shift-p", PauseQueue, panel),
        KeyBinding::new("secondary-up", PrioritizeTask, panel),
        KeyBinding::new("secondary-l", FocusComposer, panel),
        KeyBinding::new("ctrl-c", CancelTask, Some("RoveAI && !RoveTextInput")),
        KeyBinding::new("secondary-1", OneSlot, panel),
        KeyBinding::new("secondary-2", TwoSlots, panel),
        KeyBinding::new("secondary-3", ThreeSlots, panel),
        KeyBinding::new("secondary-4", FourSlots, panel),
        KeyBinding::new("escape", ClosePanel, Some("RoveAI")),
        KeyBinding::new("secondary-w", ClosePanel, Some("RoveAI")),
        KeyBinding::new("tab", FocusNext, Some("RoveAI")),
        KeyBinding::new("shift-tab", FocusPrevious, Some("RoveAI")),
        KeyBinding::new("secondary-enter", SubmitPrompt, Some("RoveAI")),
        KeyBinding::new("ctrl-tab", NextSection, panel),
        KeyBinding::new("ctrl-shift-tab", PreviousSection, panel),
        KeyBinding::new("up", ScrollUp, Some("RoveAI && !RoveTextInput")),
        KeyBinding::new("down", ScrollDown, Some("RoveAI && !RoveTextInput")),
        KeyBinding::new(
            "space",
            ToggleSelectedChange,
            Some("RoveAI && !RoveTextInput"),
        ),
        KeyBinding::new(
            "enter",
            OpenSelectedChange,
            Some("RoveAI && !RoveTextInput"),
        ),
    ]);
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Section {
    #[default]
    Activity,
    Context,
    Steps,
    Changes,
    Diff,
    Approvals,
    Questions,
}

struct DisplayRow {
    text: String,
    color: u32,
    background: Option<u32>,
}

pub struct AiPanel {
    pub focus_handle: FocusHandle,
    state: AiPanelState,
    section: Section,
    prompt: Entity<TextInput>,
    _prompt_subscription: Subscription,
    unsent: HashMap<String, Fields>,
    question_inputs: Vec<(String, Entity<TextInput>)>,
    question_subscriptions: Vec<Subscription>,
    log_rows: Vec<DisplayRow>,
    diff_rows: crate::git::screen::PatchPreview,
    logs_truncated: bool,
    messages_omitted: bool,
    diff_truncated: bool,
    diff_omitted: bool,
    panel_width: f32,
    panel_height: f32,
    activity_scroll: UniformListScrollHandle,
    context_scroll: UniformListScrollHandle,
    changes_scroll: UniformListScrollHandle,
    diff_scroll: UniformListScrollHandle,
    history_scroll: UniformListScrollHandle,
    detail_scroll: ScrollHandle,
    hunk_cursor: usize,
    confirm_review: bool,
    flow_ui: flow::Ui,
}

impl EventEmitter<AiPanelEvent> for AiPanel {}

impl Focusable for AiPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl AiPanel {
    pub fn refresh_language(&mut self, cx: &mut Context<Self>) {
        self.prompt.update(cx, |input, cx| {
            input.set_placeholder(crate::tr::agents::TASK_PLACEHOLDER.get(), cx)
        });
        for (_, question) in &self.question_inputs {
            question.update(cx, |input, cx| {
                input.set_placeholder(crate::tr::agents::ANSWER_PLACEHOLDER.get(), cx)
            });
        }
        self.rebuild_logs();
        cx.notify();
    }

    pub fn new(cx: &mut Context<Self>) -> Self {
        let prompt = cx.new(|cx| {
            let mut input = TextInput::new(crate::tr::agents::TASK_PLACEHOLDER.get(), cx);
            input.focus_handle = input.focus_handle.clone().tab_index(0).tab_stop(true);
            input
        });
        let prompt_subscription = cx.subscribe(&prompt, |_: &mut Self, _, event, cx| match event {
            InputEvent::Submitted(_) => cx.notify(),
            InputEvent::Cancelled => cx.emit(AiPanelEvent::Close),
            InputEvent::Changed(_) => cx.notify(),
        });
        Self {
            focus_handle: cx.focus_handle(),
            state: AiPanelState::default(),
            section: Section::Activity,
            prompt,
            _prompt_subscription: prompt_subscription,
            unsent: HashMap::new(),
            question_inputs: Vec::new(),
            question_subscriptions: Vec::new(),
            log_rows: Vec::new(),
            diff_rows: crate::git::screen::PatchPreview::new("", None, MAX_DIFF_ROWS),
            logs_truncated: false,
            messages_omitted: false,
            diff_truncated: false,
            diff_omitted: false,
            panel_width: 440.,
            panel_height: 0.,
            activity_scroll: UniformListScrollHandle::new(),
            context_scroll: UniformListScrollHandle::new(),
            changes_scroll: UniformListScrollHandle::new(),
            diff_scroll: UniformListScrollHandle::new(),
            history_scroll: UniformListScrollHandle::new(),
            detail_scroll: ScrollHandle::new(),
            hunk_cursor: 0,
            confirm_review: false,
            flow_ui: flow::Ui::new(cx),
        }
    }

    pub fn set_state(&mut self, mut state: AiPanelState, cx: &mut Context<Self>) {
        let messages_omitted = bound_messages(&mut state.messages);
        let diff_omitted = state.selected_diff.len() > MAX_DIFF_BYTES;
        if diff_omitted {
            let mut end = MAX_DIFF_BYTES;
            while !state.selected_diff.is_char_boundary(end) {
                end -= 1;
            }
            state.selected_diff.truncate(end);
        }
        if self.state == state
            && self.messages_omitted == messages_omitted
            && self.diff_omitted == diff_omitted
        {
            return;
        }
        let task_changed = self.state.task_id != state.task_id;
        let logs_changed =
            self.state.messages != state.messages || self.messages_omitted != messages_omitted;
        let reset_hunk = task_changed
            || self.state.selected_change != state.selected_change
            || self.state.hunks.len() != state.hunks.len();
        if reset_hunk {
            self.hunk_cursor = 0;
        }
        if task_changed
            || self.state.status != state.status
            || self.state.provider != state.provider
            || self.state.changes != state.changes
        {
            self.confirm_review = false;
        }
        let diff_changed = reset_hunk
            || self.state.hunks.get(self.hunk_cursor).map(|h| &h.diff)
                != state.hunks.get(self.hunk_cursor).map(|h| &h.diff)
            || self.state.selected_diff != state.selected_diff
            || self.diff_omitted != diff_omitted;
        let follow = near_bottom(&self.activity_scroll);
        let new_approval = state.approvals.iter().any(|approval| {
            !self
                .state
                .approvals
                .iter()
                .any(|previous| previous.id == approval.id)
        });
        self.sync_fields(&state, task_changed, cx);
        let open_steps = self.flow_ui.sync(&self.state, &state, task_changed, cx);
        if task_changed {
            self.section = Section::Activity;
            self.activity_scroll.scroll_to_item(0, ScrollStrategy::Top);
            self.changes_scroll.scroll_to_item(0, ScrollStrategy::Top);
        }
        if open_steps {
            self.section = Section::Steps;
        }
        if state.question.is_some() && (task_changed || state.question != self.state.question) {
            self.section = Section::Questions;
            self.detail_scroll.set_offset(point(px(0.), px(0.)));
        } else if new_approval || (task_changed && !state.approvals.is_empty()) {
            self.section = Section::Approvals;
            self.detail_scroll.set_offset(point(px(0.), px(0.)));
        }
        if (self.section == Section::Questions && state.question.is_none())
            || (self.section == Section::Approvals && state.approvals.is_empty())
        {
            self.section = if state.flow.is_some() {
                Section::Steps
            } else {
                Section::Activity
            };
        }
        self.state = state;
        if !self
            .sections()
            .iter()
            .any(|(section, _)| *section == self.section)
        {
            self.section = Section::Activity;
        }
        self.messages_omitted = messages_omitted;
        self.diff_omitted = diff_omitted;
        if logs_changed || task_changed {
            self.rebuild_logs();
            if follow && !self.log_rows.is_empty() {
                self.activity_scroll
                    .scroll_to_item(self.log_rows.len() - 1, ScrollStrategy::Bottom);
            }
        }
        if diff_changed || task_changed {
            self.rebuild_diff();
            self.diff_scroll.scroll_to_item(0, ScrollStrategy::Top);
        }
        cx.notify();
    }

    /// The controller can focus the composer when opening a draft panel.
    pub fn focus_prompt(&self, window: &mut Window, cx: &App) {
        self.prompt.read(cx).focus_handle.focus(window);
    }

    fn sync_questions(&mut self, request: Option<&AiQuestionRequest>, cx: &mut Context<Self>) {
        self.question_inputs.clear();
        self.question_subscriptions.clear();
        if let Some(request) = request {
            for question in &request.questions {
                let input = cx.new(|cx| {
                    let mut input = TextInput::new(crate::tr::agents::ANSWER_PLACEHOLDER.get(), cx);
                    input.focus_handle = input.focus_handle.clone().tab_index(0).tab_stop(true);
                    input
                });
                let subscription = cx.subscribe(&input, |_: &mut Self, _, event, cx| match event {
                    InputEvent::Submitted(_) => cx.notify(),
                    InputEvent::Cancelled => cx.emit(AiPanelEvent::Close),
                    InputEvent::Changed(_) => cx.notify(),
                });
                self.question_inputs.push((question.id.clone(), input));
                self.question_subscriptions.push(subscription);
            }
        }
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        if self.state.status.is_busy() || self.state.in_flow() {
            return;
        }
        let prompt = self.prompt.read(cx).text().trim().to_owned();
        if prompt.is_empty() {
            return;
        }
        let event = if self.state.status == AiTaskStatus::Draft {
            AiPanelEvent::Submit(prompt)
        } else {
            AiPanelEvent::Continue(prompt)
        };
        self.section = Section::Activity;
        cx.emit(event);
        cx.notify();
    }

    fn answers(&self, cx: &App) -> Option<Vec<(String, String)>> {
        self.state.question.as_ref()?;
        self.question_inputs
            .iter()
            .map(|(id, input)| {
                let answer = input.read(cx).text().trim().to_owned();
                (!answer.is_empty()).then(|| (id.clone(), answer))
            })
            .collect()
    }

    fn answer(&self, cx: &mut Context<Self>) {
        if let (Some(request), Some(answers)) = (&self.state.question, self.answers(cx)) {
            let Some(task_id) = self.state.task_id.clone() else {
                return;
            };
            cx.emit(AiPanelEvent::Answer {
                task_id,
                id: request.id.clone(),
                answers,
            });
        }
    }

    fn rebuild_logs(&mut self) {
        self.logs_truncated = self.messages_omitted;
        let columns = ((self.panel_width - 28.) / 7.3).max(24.) as usize;
        let mut rows = VecDeque::new();
        for message in &self.state.messages {
            let color = match message.kind {
                AiMessageKind::User => ACCENT,
                AiMessageKind::Error => RED,
                AiMessageKind::Command => YELLOW,
                _ => TEXT,
            };
            let label = match message.kind {
                AiMessageKind::User => crate::tr::agents::YOU.get(),
                AiMessageKind::Assistant => crate::tr::agents::AGENT.get(),
                AiMessageKind::Command if self.state.provider == Provider::Claude => {
                    crate::tr::agents::TOOL.get()
                }
                AiMessageKind::Command => crate::tr::agents::COMMAND.get(),
                AiMessageKind::Info => "Rove",
                AiMessageKind::Error => crate::tr::agents::ERROR.get(),
            };
            let suffix = if message.kind == AiMessageKind::Command {
                if message.running {
                    crate::tr::agents::RUNNING_SUFFIX.get().into()
                } else if self.state.provider == Provider::Claude {
                    String::new()
                } else if let Some(code) = message.exit_code {
                    crate::tr::agents::exit_code(&code)
                } else {
                    crate::tr::agents::EXIT_CODE_UNAVAILABLE.get().into()
                }
            } else {
                String::new()
            };
            let title = if message.title.is_empty() {
                format!("{label}{suffix}")
            } else {
                format!("{label} · {}{suffix}", message.title)
            };
            for text in wrap_text(&title, columns) {
                rows.push_back(DisplayRow {
                    text,
                    color,
                    background: Some(0x1b252e),
                });
            }
            for text in wrap_text(&message.body, columns) {
                rows.push_back(DisplayRow {
                    text,
                    color: if message.kind == AiMessageKind::Error {
                        RED
                    } else {
                        TEXT
                    },
                    background: None,
                });
            }
            rows.push_back(DisplayRow {
                text: String::new(),
                color: MUTED,
                background: None,
            });
            while rows.len() > MAX_LOG_ROWS {
                rows.pop_front();
                self.logs_truncated = true;
            }
        }
        if self.logs_truncated {
            rows.push_front(DisplayRow {
                text: crate::tr::agents::LOG_TRUNCATED.get().into(),
                color: MUTED,
                background: None,
            });
        }
        self.log_rows = rows.into();
    }

    fn rebuild_diff(&mut self) {
        let hunk = self.state.hunks.get(self.hunk_cursor);
        let text = hunk.map_or(&self.state.selected_diff, |h| &h.diff);
        let mut end = text.len().min(MAX_DIFF_BYTES);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        self.diff_truncated = (hunk.is_none() && self.diff_omitted) || end < text.len();
        let name = if hunk.is_some() {
            None
        } else {
            self.state
                .changes
                .iter()
                .find(|change| Some(&change.key) == self.state.selected_change.as_ref())
                .map(|change| change.path.as_str())
        };
        self.diff_rows = crate::git::screen::PatchPreview::new(&text[..end], name, MAX_DIFF_ROWS);
        self.diff_truncated |= self.diff_rows.clipped();
    }

    fn sections(&self) -> Vec<(Section, String)> {
        let mut sections = vec![
            (Section::Activity, crate::tr::agents::ACTIVITY.get().into()),
            (Section::Context, crate::tr::common::CONTEXT.get().into()),
        ];
        if self.state.flow.is_some() {
            sections.insert(0, (Section::Steps, crate::tr::agents::STEPS.get().into()));
        }
        if self.state.workspace_available || !self.state.changes.is_empty() {
            sections.push((
                Section::Changes,
                crate::tr::agents::files(&self.state.changes.len()),
            ));
            if !self.state.changes.is_empty() {
                sections.push((Section::Diff, crate::tr::agents::DIFF.get().into()));
            }
        }
        if !self.state.approvals.is_empty() {
            sections.push((
                Section::Approvals,
                crate::tr::agents::access(&self.state.approvals.len()),
            ));
        }
        if self.state.question.is_some() {
            sections.push((Section::Questions, crate::tr::agents::QUESTION.get().into()));
        }
        sections
    }

    fn cycle_section(&mut self, delta: isize, cx: &mut Context<Self>) {
        let sections = self.sections();
        let current = sections
            .iter()
            .position(|(section, _)| *section == self.section)
            .unwrap_or(0);
        let next = (current as isize + delta).rem_euclid(sections.len() as isize) as usize;
        self.section = sections[next].0;
        cx.notify();
    }

    fn scroll(&self, delta: f32, cx: &mut Context<Self>) {
        let handle = match self.section {
            Section::Activity if self.state.status == AiTaskStatus::Draft => &self.context_scroll,
            Section::Activity => &self.activity_scroll,
            Section::Context => &self.context_scroll,
            Section::Changes => &self.changes_scroll,
            Section::Diff => &self.diff_scroll,
            _ => {
                let mut offset = self.detail_scroll.offset();
                offset.y += px(delta);
                self.detail_scroll.set_offset(offset);
                cx.notify();
                return;
            }
        };
        let scroll = &handle.0.borrow().base_handle;
        let mut offset = scroll.offset();
        offset.y += px(delta);
        scroll.set_offset(offset);
        cx.notify();
    }

    fn move_vertical(&mut self, direction: isize, cx: &mut Context<Self>) {
        if self.section == Section::Steps {
            self.move_flow(direction, cx);
            return;
        }
        if self.section != Section::Changes {
            self.scroll(-direction as f32 * ROW_HEIGHT, cx);
            return;
        }
        if self.state.changes.is_empty() {
            return;
        }
        let current = self
            .state
            .changes
            .iter()
            .position(|change| Some(&change.key) == self.state.selected_change.as_ref());
        let next = current
            .map(|index| {
                (index as isize + direction).clamp(0, self.state.changes.len() as isize - 1)
                    as usize
            })
            .unwrap_or(0);
        self.changes_scroll
            .scroll_to_item(next, ScrollStrategy::Center);
        if current != Some(next) {
            cx.emit(AiPanelEvent::SelectChange(
                self.state.changes[next].key.clone(),
            ));
        }
        cx.notify();
    }

    fn toggle_selected_change(&self, cx: &mut Context<Self>) {
        if !self.state.selectable() {
            return;
        }
        if let Some(change) = self
            .state
            .changes
            .iter()
            .find(|change| Some(&change.key) == self.state.selected_change.as_ref())
        {
            cx.emit(AiPanelEvent::ToggleChange(change.key.clone()));
        }
    }

    fn open_selected_change(&mut self, cx: &mut Context<Self>) {
        if self.state.changes.is_empty() {
            return;
        }
        if self.state.selected_change.is_none() {
            cx.emit(AiPanelEvent::SelectChange(
                self.state.changes[0].key.clone(),
            ));
        }
        self.section = Section::Diff;
        cx.notify();
    }

    fn tabs(&self, cx: &Context<Self>) -> impl IntoElement {
        div()
            .id("ai-sections")
            .h(px(32.))
            .flex_none()
            .px_2()
            .flex()
            .items_center()
            .gap_1()
            .overflow_x_scroll()
            .border_b_1()
            .border_color(rgb(LINE))
            .children(
                self.sections()
                    .into_iter()
                    .enumerate()
                    .map(|(index, (section, label))| {
                        div()
                            .id(("ai-section", index))
                            .h(px(29.))
                            .px_2()
                            .flex_none()
                            .flex()
                            .items_center()
                            .cursor_pointer()
                            .text_size(px(11.))
                            .text_color(rgb(if self.section == section {
                                ACCENT
                            } else {
                                MUTED
                            }))
                            .when(self.section == section, |tab| {
                                tab.border_b_2().border_color(rgb(ACCENT))
                            })
                            .hover(|style| style.bg(rgb(0x253441)))
                            .child(label)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |panel, _, window, cx| {
                                    window.prevent_default();
                                    cx.stop_propagation();
                                    panel.section = section;
                                    panel.focus_handle.focus(window);
                                    cx.notify();
                                }),
                            )
                    }),
            )
    }

    fn context(&self, cx: &mut Context<Self>) -> AnyElement {
        let count = self.state.context_paths.len();
        if count == 0 {
            return empty(crate::tr::agents::CONTEXT_REQUIRED.get())
                .h(px(48.))
                .into_any_element();
        }
        let draft = self.state.status == AiTaskStatus::Draft;
        let roomy = self.draft_layout();
        let short = self.panel_height < 320.;
        let height = if short { 24. } else { 30. };
        let list = uniform_list(
            "ai-context-list",
            count,
            cx.processor(move |panel, range: std::ops::Range<usize>, _, _| {
                range
                    .map(|index| {
                        let path = panel.state.context_paths[index].clone();
                        let shown = kit::display_path(std::path::Path::new(&path));
                        let (head, leaf) = shown
                            .rsplit_once('/')
                            .filter(|(_, name)| !name.is_empty())
                            .map_or((String::new(), shown.clone()), |(prefix, name)| {
                                (format!("{prefix}/"), name.to_owned())
                            });
                        div()
                            .id(("ai-context", index))
                            .h(px(height))
                            .px_3()
                            .w_full()
                            .flex()
                            .gap_2()
                            .items_center()
                            .hover(|s| s.bg(rgb(0x1b2a34)))
                            .child(kit::glyph(Icon::Link, ACCENT))
                            .child(
                                div()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .text_color(rgb(MUTED))
                                            .child(head),
                                    )
                                    .child(
                                        div()
                                            .flex_none()
                                            .max_w(px(290.))
                                            .truncate()
                                            .text_color(rgb(TEXT))
                                            .child(leaf),
                                    ),
                            )
                            .tooltip(move |_, cx| cx.new(|_| PanelHint(path.clone())).into())
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .min_h_0()
        .track_scroll(self.context_scroll.clone());
        div()
            .flex()
            .flex_col()
            .min_h_0()
            .when(!roomy, |v| v.size_full())
            .child(
                div()
                    .px_3()
                    .h(px(if short { 30. } else { 36. }))
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_size(px(11.))
                    .text_color(rgb(MUTED))
                    .child(crate::tr::common::CONTEXT.get())
                    .child(div().text_color(rgb(ACCENT)).child(count.to_string()))
                    .child(div().flex_1())
                    .when(
                        draft && !roomy && self.prompt.read(cx).text().trim().is_empty(),
                        |v| v.child(self.starters(cx)),
                    ),
            )
            .child(if roomy {
                list.h(px(height
                    * count.min(if self.panel_height < 585. { 2 } else { 4 })
                        as f32))
            } else {
                list.flex_1()
            })
            .into_any_element()
    }

    fn draft_layout(&self) -> bool {
        self.state.status == AiTaskStatus::Draft && self.panel_height >= 487.
    }

    fn draft_view(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let center = div()
            .w_full()
            .max_w(px(712.))
            .max_h(relative(1.))
            .min_h_0()
            .flex()
            .flex_col()
            .child(self.task_header(cx))
            .child(self.context(cx))
            .child(self.footer(window, cx))
            .child(self.draft_notice())
            .child(self.starters(cx));
        div()
            .size_full()
            .flex()
            .flex_col()
            .px(px(20.))
            .items_center()
            .justify_center()
            .overflow_hidden()
            .child(center)
            .into_any_element()
    }

    fn activity(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.state.status == AiTaskStatus::Draft {
            return self.context(cx);
        }
        if self.log_rows.is_empty() {
            return empty(crate::tr::agents::EMPTY_ACTIVITY.get()).into_any_element();
        }
        uniform_list(
            "ai-activity-list",
            self.log_rows.len(),
            cx.processor(|panel, range: std::ops::Range<usize>, _, _| {
                range
                    .map(|index| display_row(&panel.log_rows[index]))
                    .collect::<Vec<_>>()
            }),
        )
        .h_full()
        .track_scroll(self.activity_scroll.clone())
        .into_any_element()
    }

    fn changes(&self, cx: &mut Context<Self>) -> AnyElement {
        let selectable = self.state.selectable() && !self.state.changes.is_empty();
        div()
            .size_full()
            .flex()
            .flex_col()
            .when(!self.state.in_flow() && !self.state.review_only, |v| {
                v.child(
                    div()
                        .h(px(31.))
                        .flex_none()
                        .px_3()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            control(
                                "ai-select-all",
                                crate::tr::agents::SELECT_ALL.get(),
                                selectable,
                            )
                            .on_click(cx.listener(
                                |panel, _, _, cx| {
                                    if !panel.state.selectable() {
                                        return;
                                    }
                                    cx.emit(AiPanelEvent::SetAllChanges(true));
                                },
                            )),
                        )
                        .child(
                            control(
                                "ai-select-none",
                                crate::tr::agents::DESELECT_ALL.get(),
                                selectable,
                            )
                            .on_click(cx.listener(
                                |panel, _, _, cx| {
                                    if !panel.state.selectable() {
                                        return;
                                    }
                                    cx.emit(AiPanelEvent::SetAllChanges(false));
                                },
                            )),
                        )
                        .child(
                            control(
                                "ai-refresh-review",
                                crate::tr::agents::REFRESH_DIFF.get(),
                                self.state.workspace_available && !self.state.status.is_busy(),
                            )
                            .on_click(cx.listener(
                                |panel, _, _, cx| {
                                    if panel.state.workspace_available
                                        && !panel.state.in_flow()
                                        && !panel.state.status.is_busy()
                                    {
                                        cx.emit(AiPanelEvent::RefreshReview);
                                    }
                                },
                            )),
                        ),
                )
            })
            .child(if self.state.changes.is_empty() {
                empty(crate::tr::agents::EMPTY_CHANGES.get())
                    .flex_1()
                    .min_h_0()
                    .into_any_element()
            } else {
                uniform_list(
                    "ai-changes-list",
                    self.state.changes.len(),
                    cx.processor(|panel, range: std::ops::Range<usize>, _, cx| {
                        range
                            .map(|index| panel.change_row(index, cx))
                            .collect::<Vec<_>>()
                    }),
                )
                .flex_1()
                .min_h_0()
                .track_scroll(self.changes_scroll.clone())
                .into_any_element()
            })
            .into_any_element()
    }

    fn change_row(&self, index: usize, cx: &Context<Self>) -> impl IntoElement + use<> {
        let change = &self.state.changes[index];
        let key = change.key.clone();
        let toggle_key = key.clone();
        let selected = self.state.selected_change.as_ref() == Some(&key);
        div()
            .id(("ai-file", index))
            .h(px(30.))
            .px_3()
            .w_full()
            .flex()
            .items_center()
            .gap_2()
            .cursor_pointer()
            .border_l_2()
            .border_color(rgb(if selected { ACCENT } else { BASE }))
            .when(selected, |row| row.bg(rgb(0x253b4b)))
            .when(!selected, |v| v.hover(|style| style.bg(rgb(0x253441))))
            .when(!self.state.in_flow() && !self.state.review_only, |v| {
                v.child(
                    div()
                        .id(("ai-check", index))
                        .size(px(17.))
                        .rounded(px(3.))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .border_1()
                        .bg(rgb(if change.selected { 0x223542 } else { PANEL }))
                        .border_color(rgb(if change.selected { ACCENT } else { LINE }))
                        .text_color(rgb(ACCENT))
                        .when(!self.state.selectable(), |checkbox| checkbox.opacity(0.4))
                        .when(self.state.selectable(), |checkbox| {
                            checkbox
                                .tab_index(0)
                                .focus(|style| style.border_color(rgb(TEXT)))
                        })
                        .child(if change.partial {
                            "−"
                        } else if change.selected {
                            "✓"
                        } else {
                            ""
                        })
                        .on_click(cx.listener(move |panel, _, _, cx| {
                            cx.stop_propagation();
                            if panel.state.selectable() {
                                cx.emit(AiPanelEvent::ToggleChange(toggle_key.clone()));
                            }
                        })),
                )
            })
            .child(
                div()
                    .w(px(14.))
                    .flex_none()
                    .text_color(rgb(change.kind.color()))
                    .child(change.kind.label()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(change.path.clone()),
            )
            .when(change.partial, |row| {
                row.child(
                    div()
                        .flex_none()
                        .text_size(px(10.))
                        .text_color(rgb(YELLOW))
                        .child(crate::tr::agents::PARTIAL.get()),
                )
            })
            .when_some(
                change
                    .also_changed_by
                    .as_ref()
                    .and_then(|id| self.state.tasks.iter().find(|t| &t.id == id)),
                |row, other| {
                    let id = other.id.clone();
                    let title = other.title.clone();
                    row.child(
                        div()
                            .id(("overlap", index))
                            .px_2()
                            .flex_none()
                            .max_w(px(210.))
                            .truncate()
                            .text_color(rgb(YELLOW))
                            .text_size(px(11.))
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(0x403621)))
                            .tooltip(|_, cx| {
                                cx.new(|_| {
                                    PanelHint(crate::tr::agents::SHARED_TASK_HINT.get().into())
                                })
                                .into()
                            })
                            .child(format!("!  {title}  ↗"))
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.stop_propagation();
                                cx.emit(AiPanelEvent::SelectTask(id.clone()));
                            })),
                    )
                },
            )
            .when(change.added != 0 || change.removed != 0, |row| {
                row.child(
                    div()
                        .flex_none()
                        .text_size(px(10.))
                        .text_color(rgb(GREEN))
                        .child(format!("+{}", change.added)),
                )
                .child(
                    div()
                        .flex_none()
                        .text_size(px(10.))
                        .text_color(rgb(RED))
                        .child(format!("−{}", change.removed)),
                )
            })
            .on_click(cx.listener(move |panel, _, window, cx| {
                panel.section = Section::Diff;
                panel.focus_handle.focus(window);
                cx.emit(AiPanelEvent::SelectChange(key.clone()));
                cx.notify();
            }))
    }

    fn diff(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.state.hunk_loading {
            return empty(crate::tr::common::LOADING_DIFF.get()).into_any_element();
        }
        if self.state.selected_change.is_none() {
            return empty(crate::tr::agents::DIFF_PLACEHOLDER.get()).into_any_element();
        }
        if self.state.selected_diff.is_empty() && self.state.hunks.is_empty() {
            return empty(crate::tr::agents::DIFF_UNAVAILABLE.get()).into_any_element();
        }
        let title = self
            .state
            .changes
            .iter()
            .find(|change| Some(&change.key) == self.state.selected_change.as_ref())
            .map(|change| change.path.clone())
            .unwrap_or_default();
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(self.diff_header(title, cx))
            .when(self.diff_truncated, |body| {
                body.child(
                    div()
                        .px_3()
                        .py_1()
                        .text_size(px(10.))
                        .text_color(rgb(YELLOW))
                        .child(crate::tr::agents::DIFF_TRUNCATED.get()),
                )
            })
            .child(
                div()
                    .id("ai-diff-horizontal")
                    .flex_1()
                    .min_h_0()
                    .overflow_x_scroll()
                    .child(
                        uniform_list(
                            "ai-diff-list",
                            self.diff_rows.len(),
                            cx.processor(|panel, range: std::ops::Range<usize>, _, _| {
                                range
                                    .map(|index| panel.diff_rows.row(index))
                                    .collect::<Vec<_>>()
                            }),
                        )
                        .h_full()
                        .w(px(
                            (self.diff_rows.columns() as f32 * 7.3 + 122.).max(self.panel_width)
                        ))
                        .track_scroll(self.diff_scroll.clone()),
                    ),
            )
            .into_any_element()
    }

    fn approvals(&self, cx: &Context<Self>) -> AnyElement {
        if self.state.approvals.is_empty() {
            return empty(crate::tr::agents::EMPTY_APPROVALS.get()).into_any_element();
        }
        div()
            .id("ai-approvals")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.detail_scroll)
            .px_3()
            .py_2()
            .flex()
            .flex_col()
            .gap_4()
            .children(
                self.state
                    .approvals
                    .iter()
                    .enumerate()
                    .map(|(index, approval)| {
                        let action =
                            |name: &'static str,
                             title: &'static str,
                             decision: ApprovalDecision| {
                                let expected = approval.clone();
                                let task = self.state.task_id.clone();
                                let key = SharedString::from(format!(
                                    "{name}-{:?}-{}",
                                    task, approval.id
                                ));
                                control((key, index), title, true).on_click(cx.listener(
                                    move |panel, _, _, cx| {
                                        if let Some(task_id) = &task
                                            && panel.state.task_id == task
                                            && panel.state.approvals.contains(&expected)
                                        {
                                            cx.emit(AiPanelEvent::Approve {
                                                task_id: task_id.clone(),
                                                id: expected.id.clone(),
                                                decision,
                                            });
                                        }
                                    },
                                ))
                            };
                        div()
                            .flex_none()
                            .w_full()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .pb_3()
                            .border_b_1()
                            .border_color(rgb(LINE))
                            .child(div().text_color(rgb(YELLOW)).child(approval.title.clone()))
                            .child(
                                div()
                                    .id(("ai-approval-detail", index))
                                    .w_full()
                                    .overflow_x_scroll()
                                    .whitespace_nowrap()
                                    .text_size(px(11.))
                                    .child(approval.detail.clone()),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap_2()
                                    .child(action(
                                        "ai-allow",
                                        crate::tr::agents::ALLOW_ONCE.get(),
                                        ApprovalDecision::Once,
                                    ))
                                    .when(approval.allow_session, |row| {
                                        row.child(action(
                                            "ai-session",
                                            crate::tr::agents::ALLOW_FOR_TASK.get(),
                                            ApprovalDecision::Session,
                                        ))
                                    })
                                    .child(action(
                                        "ai-deny",
                                        crate::tr::agents::DENY.get(),
                                        ApprovalDecision::Deny,
                                    )),
                            )
                    }),
            )
            .into_any_element()
    }

    fn questions(&self, cx: &Context<Self>) -> AnyElement {
        let Some(request) = &self.state.question else {
            return empty(crate::tr::agents::EMPTY_QUESTIONS.get()).into_any_element();
        };
        div()
            .id("ai-questions")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.detail_scroll)
            .px_3()
            .py_2()
            .flex()
            .flex_col()
            .gap_4()
            .children(
                request
                    .questions
                    .iter()
                    .enumerate()
                    .map(|(index, question)| {
                        let input = self
                            .question_inputs
                            .iter()
                            .find(|(id, _)| id == &question.id)
                            .map(|(_, input)| input.clone());
                        div()
                            .flex_none()
                            .w_full()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(div().text_color(rgb(YELLOW)).child(question.title.clone()))
                            .child(div().flex().flex_col().gap_1().children(
                                question.options.iter().enumerate().map(
                                    |(option_index, option)| {
                                        let option = option.clone();
                                        let target = input.clone();
                                        div()
                                            .id((
                                                SharedString::from(format!("ai-question-{index}")),
                                                option_index,
                                            ))
                                            .w_full()
                                            .px_2()
                                            .py_1()
                                            .border_1()
                                            .border_color(rgb(LINE))
                                            .cursor_pointer()
                                            .hover(|style| style.bg(rgb(0x253441)))
                                            .child(option.clone())
                                            .on_click(cx.listener(move |_, _, window, cx| {
                                                if let Some(input) = &target {
                                                    input.update(cx, |input, cx| {
                                                        input.set_text(option.clone(), cx)
                                                    });
                                                    input.read(cx).focus_handle.focus(window);
                                                    cx.notify();
                                                }
                                            }))
                                    },
                                ),
                            ))
                            .children(input)
                    }),
            )
            .child(
                control(
                    "ai-answer",
                    crate::tr::agents::SEND_ANSWER.get(),
                    self.answers(cx).is_some(),
                )
                .on_click({
                    let expected = request.clone();
                    let task = self.state.task_id.clone();
                    cx.listener(move |panel, _, _, cx| {
                        if panel.state.task_id == task
                            && panel.state.question.as_ref() == Some(&expected)
                        {
                            panel.answer(cx);
                        }
                    })
                }),
            )
            .into_any_element()
    }

    fn body(&self, cx: &mut Context<Self>) -> AnyElement {
        match self.section {
            Section::Activity => self.activity(cx),
            Section::Steps => self.steps_view(cx),
            Section::Context => self.context(cx),
            Section::Changes => self.changes(cx),
            Section::Diff => self.diff(cx),
            Section::Approvals => self.approvals(cx),
            Section::Questions => self.questions(cx),
        }
    }
}

impl Render for AiPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.flow_ui.setup.is_some() {
            return self.setup_screen(cx);
        }
        let panel = cx.weak_entity();
        div()
            .id("rove-ai-panel")
            .relative()
            .size_full()
            .min_w_0()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(rgb(PANEL))
            .font_family(crate::platform::MONO_FONT)
            .text_size(px(12.))
            .line_height(px(ROW_HEIGHT))
            .text_color(rgb(TEXT))
            .key_context("RoveAI")
            .tab_group()
            .tab_stop(false)
            .track_focus(&self.focus_handle)
            .capture_any_mouse_down(
                cx.listener(|panel, _, window, _| panel.focus_handle.focus(window)),
            )
            .on_action(cx.listener(|panel, _: &ClosePanel, _, cx| {
                if panel.section == Section::Steps && panel.flow_ui.detail {
                    panel.open_step(cx);
                } else if panel.confirm_review {
                    panel.confirm_review = false;
                    cx.notify();
                } else {
                    cx.emit(AiPanelEvent::Close)
                }
            }))
            .on_action(cx.listener(|panel, _: &flow::Workflow, w, cx| panel.open_flow(w, cx)))
            .on_action(
                cx.listener(|panel, _: &flow::Advance, w, cx| panel.flow_primary(false, w, cx)),
            )
            .on_action(cx.listener(|panel, _: &flow::Bypass, _, cx| panel.skip_flow(cx)))
            .on_action(cx.listener(|panel, _: &flow::Adjust, w, cx| panel.adjust_flow(w, cx)))
            .on_action(cx.listener(|_, _: &NewAgentTask, _, cx| cx.emit(AiPanelEvent::NewTask)))
            .on_action(cx.listener(|panel, _: &SwitchProvider, _, cx| {
                panel.pick_provider(panel.state.provider.other(), cx)
            }))
            .on_action(cx.listener(|panel, _: &ReviewWithPeer, _, cx| panel.review_with_peer(cx)))
            .on_action(cx.listener(|panel, _: &HandOffTask, _, cx| panel.hand_off(cx)))
            .on_action(cx.listener(|panel, _: &ParentTask, _, cx| panel.go_parent(cx)))
            .on_action(cx.listener(|panel, _: &PreviousHunk, _, cx| panel.step_hunk(-1, cx)))
            .on_action(cx.listener(|panel, _: &NextHunk, _, cx| panel.step_hunk(1, cx)))
            .on_action(cx.listener(|panel, _: &ApplySelection, window, cx| {
                if panel.focus_handle.is_focused(window)
                    && matches!(panel.section, Section::Diff | Section::Changes)
                    && panel.state.may_apply()
                {
                    cx.emit(AiPanelEvent::ApplySelected);
                }
            }))
            .on_action(cx.listener(|panel, _: &NextAgentTask, _, cx| panel.cycle_task(1, cx)))
            .on_action(cx.listener(|panel, _: &PreviousAgentTask, _, cx| panel.cycle_task(-1, cx)))
            .on_action(cx.listener(|_, _: &PauseQueue, _, cx| cx.emit(AiPanelEvent::TogglePause)))
            .on_action(
                cx.listener(|panel, _: &PrioritizeTask, _, cx| panel.prioritize_selected(cx)),
            )
            .on_action(cx.listener(|panel, _: &CancelTask, _, cx| panel.stop_selected(cx)))
            .on_action(
                cx.listener(|panel, _: &FocusComposer, window, cx| {
                    panel.focus_composer(window, cx)
                }),
            )
            .on_action(
                cx.listener(|_, _: &OneSlot, _, cx| cx.emit(AiPanelEvent::SetParallelism(1))),
            )
            .on_action(
                cx.listener(|_, _: &TwoSlots, _, cx| cx.emit(AiPanelEvent::SetParallelism(2))),
            )
            .on_action(
                cx.listener(|_, _: &ThreeSlots, _, cx| cx.emit(AiPanelEvent::SetParallelism(3))),
            )
            .on_action(
                cx.listener(|_, _: &FourSlots, _, cx| cx.emit(AiPanelEvent::SetParallelism(4))),
            )
            .on_action(cx.listener(|_, _: &FocusNext, window, _| window.focus_next()))
            .on_action(cx.listener(|_, _: &FocusPrevious, window, _| window.focus_prev()))
            .on_action(cx.listener(|panel, _: &SubmitPrompt, w, cx| {
                if panel.section == Section::Steps && panel.state.in_flow() {
                    panel.flow_primary(true, w, cx);
                } else if panel.section == Section::Questions {
                    panel.answer(cx);
                } else {
                    panel.submit(cx);
                }
            }))
            .on_action(cx.listener(|panel, _: &NextSection, window, cx| {
                panel.focus_handle.focus(window);
                panel.cycle_section(1, cx);
            }))
            .on_action(cx.listener(|panel, _: &PreviousSection, window, cx| {
                panel.focus_handle.focus(window);
                panel.cycle_section(-1, cx);
            }))
            .on_action(cx.listener(|panel, _: &ScrollUp, window, cx| {
                if panel.focus_handle.is_focused(window) {
                    panel.move_vertical(-1, cx);
                } else {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|panel, _: &ScrollDown, window, cx| {
                if panel.focus_handle.is_focused(window) {
                    panel.move_vertical(1, cx);
                } else {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|panel, _: &ToggleSelectedChange, window, cx| {
                if panel.focus_handle.is_focused(window) && panel.section == Section::Steps {
                    panel.toggle_flow_pause(cx);
                } else if panel.focus_handle.is_focused(window) && panel.section == Section::Diff {
                    panel.toggle_hunk(cx);
                } else if panel.focus_handle.is_focused(window) && panel.section == Section::Changes
                {
                    panel.toggle_selected_change(cx);
                } else {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|panel, _: &OpenSelectedChange, window, cx| {
                if panel.focus_handle.is_focused(window) && panel.section == Section::Steps {
                    panel.open_step(cx);
                } else if panel.focus_handle.is_focused(window) && panel.section == Section::Changes
                {
                    panel.open_selected_change(cx);
                } else {
                    cx.propagate();
                }
            }))
            .child(self.header(cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .overflow_hidden()
                    .child(self.rail(cx))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .flex()
                            .flex_col()
                            .overflow_hidden()
                            .when(!self.draft_layout(), |v| v.child(self.task_header(cx)))
                            .when(self.confirm_review, |v| v.child(self.review_notice(cx)))
                            .when(self.state.status != AiTaskStatus::Draft, |v| {
                                v.child(self.tabs(cx))
                            })
                            .when(
                                self.state.status == AiTaskStatus::Draft && !self.draft_layout(),
                                |view| view.child(self.draft_notice()),
                            )
                            .when_some(self.state.error.clone(), |view, error| {
                                view.child(
                                    div()
                                        .id("ai-error")
                                        .max_h(px(if self.state.in_flow() { 27. } else { 63. }))
                                        .flex_none()
                                        .px_3()
                                        .py_1()
                                        .overflow_y_scroll()
                                        .bg(rgb(0x302021))
                                        .text_size(px(11.))
                                        .text_color(rgb(RED))
                                        .child(error),
                                )
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_h_0()
                                    .min_w_0()
                                    .bg(rgb(BASE))
                                    .overflow_hidden()
                                    .child(if self.draft_layout() {
                                        self.draft_view(window, cx)
                                    } else {
                                        self.body(cx)
                                    }),
                            )
                            .when(!self.draft_layout(), |v| {
                                v.child(if self.state.in_flow() {
                                    self.flow_footer(cx)
                                } else {
                                    self.footer(window, cx)
                                })
                            }),
                    ),
            )
            .child(
                canvas(
                    |bounds, _, _| bounds.size,
                    move |_, size, _, cx| {
                        let width = f32::from(size.width) - board::RAIL;
                        let height = f32::from(size.height);
                        if let Some(entity) = panel.upgrade()
                            && ((entity.read(cx).panel_width - width).abs() >= 4.
                                || (entity.read(cx).panel_height - height).abs() >= 2.)
                        {
                            cx.defer(move |cx| {
                                entity.update(cx, |panel, cx| {
                                    panel.panel_width = width;
                                    panel.panel_height = height;
                                    panel.rebuild_logs();
                                    cx.notify();
                                })
                            });
                        }
                    },
                )
                .absolute()
                .inset_0(),
            )
            .into_any_element()
    }
}

struct PanelHint(String);
impl Render for PanelHint {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .max_w(px(640.))
            .px_2()
            .py_1()
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(LINE))
            .font_family(crate::platform::MONO_FONT)
            .text_size(px(11.))
            .text_color(rgb(TEXT))
            .child(self.0.clone())
    }
}

fn control(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    enabled: bool,
) -> Stateful<Div> {
    kit::button(id, if enabled { Tone::Quiet } else { Tone::Disabled })
        .h(px(25.))
        .px_2()
        .when(enabled, |v| {
            v.tab_index(0)
                .focus(|s| s.bg(rgb(0x223542)).text_color(rgb(ACCENT)))
        })
        .child(label.into())
}

fn empty(message: &'static str) -> Div {
    div()
        .size_full()
        .px_4()
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(11.))
        .text_color(rgb(MUTED))
        .child(message)
}

fn display_row(row: &DisplayRow) -> Div {
    div()
        .h(px(ROW_HEIGHT))
        .w_full()
        .px_3()
        .flex()
        .items_center()
        .whitespace_nowrap()
        .text_color(rgb(row.color))
        .when_some(row.background, |view, color| view.bg(rgb(color)))
        .child(row.text.clone())
}

fn near_bottom(handle: &UniformListScrollHandle) -> bool {
    let handle = handle.0.borrow();
    let base = &handle.base_handle;
    base.max_offset().height + base.offset().y <= px(ROW_HEIGHT * 2.)
}

fn bound_messages(messages: &mut Vec<AiMessage>) -> bool {
    let mut remaining = MAX_LOG_BYTES;
    let mut start = messages.len();
    let mut truncated = false;
    for (index, message) in messages.iter_mut().enumerate().rev().take(200) {
        if remaining == 0 {
            break;
        }
        let title_limit = remaining.min(4096);
        if message.title.len() > title_limit {
            trim_tail(&mut message.title, title_limit);
            truncated = true;
        }
        remaining -= message.title.len();
        if message.body.len() > remaining {
            trim_tail(&mut message.body, remaining);
            truncated = true;
        }
        remaining -= message.body.len();
        start = index;
    }
    if start > 0 {
        messages.drain(..start);
        truncated = true;
    }
    truncated
}

fn trim_tail(text: &mut String, limit: usize) {
    let mut start = text.len().saturating_sub(limit);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    text.drain(..start);
}

fn wrap_text(text: &str, columns: usize) -> Vec<String> {
    let mut rows = VecDeque::new();
    for line in text.lines() {
        let mut row = String::new();
        let mut width = 0;
        for grapheme in line.graphemes(true) {
            let grapheme = if grapheme == "\t" { "    " } else { grapheme };
            let next_width = grapheme.width();
            if width + next_width > columns && !row.is_empty() {
                rows.push_back(std::mem::take(&mut row));
                if rows.len() > MAX_LOG_ROWS {
                    rows.pop_front();
                }
                width = 0;
            }
            row.push_str(grapheme);
            width += next_width;
        }
        rows.push_back(row);
        if rows.len() > MAX_LOG_ROWS {
            rows.pop_front();
        }
    }
    rows.into()
}

#[cfg(test)]
mod tests {
    use super::{AiMessage, MAX_LOG_BYTES, MAX_LOG_ROWS, bound_messages, wrap_text};
    use unicode_width::UnicodeWidthStr;

    #[test]
    fn bounded_messages_retain_recent_complete_utf8() {
        let mut messages: Vec<_> = (0..220)
            .map(|index| AiMessage {
                id: index.to_string(),
                title: "Команда".into(),
                body: "🦀".repeat(10_000),
                ..AiMessage::default()
            })
            .collect();
        assert!(bound_messages(&mut messages));
        assert_eq!(messages.last().unwrap().id, "219");
        assert!(messages.len() <= 200);
        assert!(
            messages
                .iter()
                .map(|message| message.title.len() + message.body.len())
                .sum::<usize>()
                <= MAX_LOG_BYTES
        );
        assert!(
            messages
                .iter()
                .all(|message| !message.body.contains('\u{fffd}'))
        );
    }

    #[test]
    fn wrapping_preserves_graphemes_and_display_width() {
        let text = "Привет 文🦀 a\u{301} end";
        let rows = wrap_text(text, 8);
        assert_eq!(rows.join(""), text);
        assert!(rows.iter().all(|row| row.width() <= 8));
        assert!(!rows.iter().any(|row| row.starts_with('\u{301}')));
    }

    #[test]
    fn newline_heavy_logs_keep_a_bounded_tail() {
        let text = (0..MAX_LOG_ROWS + 100)
            .map(|index| format!("line {index}\n"))
            .collect::<String>();
        let rows = wrap_text(&text, 80);
        assert_eq!(rows.len(), MAX_LOG_ROWS);
        assert_eq!(rows.last().unwrap(), &format!("line {}", MAX_LOG_ROWS + 99));
    }
}
