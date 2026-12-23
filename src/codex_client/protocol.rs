use super::*;
use serde_json::json;
use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
enum RequestKind {
    Initialize,
    ReadConfig,
    OpenThread,
    StartTurn,
    Interrupt,
    #[cfg(test)]
    Steer,
}

struct PendingRequest {
    kind: RequestKind,
    method: String,
    deadline: Instant,
}

enum PendingUserRequest {
    Approval {
        request: ApprovalRequest,
        params: Value,
    },
    Input(UserInputRequest),
}

pub(super) struct Protocol {
    workdir: PathBuf,
    runtime_executable: PathBuf,
    profile_name: String,
    read_only: bool,
    initial_prompt: Option<String>,
    resume_id: Option<String>,
    thread_id: Option<String>,
    turn_id: Option<String>,
    completed_turns: VecDeque<String>,
    starting_turn: bool,
    interrupt_requested: bool,
    next_id: u64,
    pending: HashMap<u64, PendingRequest>,
    user_requests: HashMap<String, PendingUserRequest>,
    file_changes: HashMap<String, Vec<PathBuf>>,
    outgoing: VecDeque<Vec<u8>>,
    events: async_channel::Sender<ClientEvent>,
    dropped_log: bool,
    timeout: Duration,
}

impl Protocol {
    pub fn new(
        workdir: PathBuf,
        runtime_executable: PathBuf,
        prompt: String,
        resume_id: Option<String>,
        events: async_channel::Sender<ClientEvent>,
        timeout: Duration,
        read_only: bool,
    ) -> Self {
        Self {
            workdir,
            runtime_executable,
            profile_name: String::new(),
            read_only,
            initial_prompt: (!prompt.is_empty()).then_some(prompt),
            resume_id,
            thread_id: None,
            turn_id: None,
            completed_turns: VecDeque::new(),
            starting_turn: false,
            interrupt_requested: false,
            next_id: 1,
            pending: HashMap::new(),
            user_requests: HashMap::new(),
            file_changes: HashMap::new(),
            outgoing: VecDeque::new(),
            events,
            dropped_log: false,
            timeout,
        }
    }

    pub fn begin(&mut self) -> Result<(), String> {
        self.request("initialize", json!({
            "clientInfo": {"name":"rove", "title":"Rove", "version":env!("CARGO_PKG_VERSION")},
            "capabilities": {
                "experimentalApi": true,
                "optOutNotificationMethods": [
                    "item/reasoning/summaryTextDelta", "item/reasoning/summaryPartAdded", "item/reasoning/textDelta",
                    "codex/event/agent_reasoning", "codex/event/agent_reasoning_delta",
                    "codex/event/agent_reasoning_raw_content", "codex/event/agent_reasoning_raw_content_delta"
                ]
            }
        }), RequestKind::Initialize)
    }

    pub fn outgoing(&mut self) -> Option<Vec<u8>> {
        self.outgoing.pop_front()
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.pending.values().map(|request| request.deadline).min()
    }

    pub fn check_timeout(&self) -> Result<(), String> {
        if let Some(request) = self.pending.values().min_by_key(|request| request.deadline)
            && request.deadline <= Instant::now()
        {
            Err(crate::tr::codex::method_timeout(&request.method))
        } else {
            Ok(())
        }
    }

    pub fn event(&mut self, event: ClientEvent) -> Result<(), String> {
        if self.dropped_log && self.events.try_send(ClientEvent::LogTruncated).is_ok() {
            self.dropped_log = false;
        }
        match self.events.try_send(event) {
            Ok(()) => Ok(()),
            Err(async_channel::TrySendError::Full(event)) if event.is_stream() => {
                self.dropped_log = true;
                Ok(())
            }
            Err(async_channel::TrySendError::Full(_)) => {
                Err(crate::tr::codex::EVENT_QUEUE_OVERFLOW.get().into())
            }
            Err(async_channel::TrySendError::Closed(_)) => {
                Err(crate::tr::codex::EVENT_RECEIVER_CLOSED.get().into())
            }
        }
    }

    fn write(&mut self, value: Value) -> Result<(), String> {
        if self.outgoing.len() >= 64 {
            return Err(crate::tr::codex::REQUEST_QUEUE_FULL.get().into());
        }
        let mut bytes = serde_json::to_vec(&value).map_err(|error| error.to_string())?;
        if bytes.len() > MAX_LINE {
            return Err(crate::tr::codex::SERVER_REQUEST_TOO_LARGE.get().into());
        }
        bytes.push(b'\n');
        self.outgoing.push_back(bytes);
        Ok(())
    }

    fn request(&mut self, method: &str, params: Value, kind: RequestKind) -> Result<(), String> {
        #[cfg(test)]
        if self.initial_prompt.is_none() && method == "thread/start" {
            self.event(ClientEvent::Diagnostic(format!(
                "Rove handshake params {}",
                params
            )))?;
        }
        if self.pending.len() >= 32 {
            return Err(crate::tr::codex::PENDING_REQUEST_LIMIT.get().into());
        }
        let id = self.next_id;
        self.next_id += 1;
        self.write(json!({"id": id, "method": method, "params": params}))?;
        self.pending.insert(
            id,
            PendingRequest {
                kind,
                method: method.to_owned(),
                deadline: Instant::now() + self.timeout,
            },
        );
        Ok(())
    }

    fn response(&mut self, id: Value, result: Value) -> Result<(), String> {
        self.write(json!({"id": id, "result": result}))
    }

    pub fn receive(&mut self, message: Value) -> Result<(), String> {
        let object = message
            .as_object()
            .ok_or(crate::tr::codex::EXPECTED_JSON_OBJECT.get())?;
        if let Some(method) = object.get("method").and_then(Value::as_str) {
            if method.contains("reasoning") {
                return Ok(());
            }
            let params = object.get("params").unwrap_or(&Value::Null);
            if let Some(id) = object.get("id") {
                return self.server_request(id.clone(), method, params);
            }
            return self.notification(method, params);
        }
        let pending = object
            .get("id")
            .and_then(Value::as_u64)
            .and_then(|id| self.pending.remove(&id));
        let Some(pending) = pending else {
            if let Some(error) = object.get("error") {
                let message = string(error, "message");
                return Err(crate::tr::codex::protocol_error(
                    &(if message.is_empty() {
                        crate::tr::codex::UNMATCHED_RESPONSE.get().into()
                    } else {
                        message
                    }),
                ));
            }
            return Ok(());
        };
        if let Some(error) = object.get("error") {
            let text = string(error, "message");
            let nonfatal = matches!(pending.kind, RequestKind::Interrupt);
            #[cfg(test)]
            let nonfatal = nonfatal || matches!(pending.kind, RequestKind::Steer);
            if nonfatal {
                return self.event(ClientEvent::Error(if text.is_empty() {
                    crate::tr::codex::REQUEST_REJECTED.get().into()
                } else {
                    text
                }));
            }
            return Err(if text.is_empty() {
                crate::tr::codex::REQUEST_REJECTED.get().into()
            } else {
                text
            });
        }
        let result = object
            .get("result")
            .ok_or(crate::tr::codex::MISSING_RESULT.get())?;
        match pending.kind {
            RequestKind::Initialize => {
                self.write(json!({"method":"initialized","params":{}}))?;
                self.request(
                    "config/read",
                    json!({"includeLayers":false,"cwd":self.workdir}),
                    RequestKind::ReadConfig,
                )
            }
            RequestKind::ReadConfig => {
                let config = result
                    .get("config")
                    .and_then(Value::as_object)
                    .ok_or(crate::tr::codex::MISSING_SETTINGS.get())?;
                // Only server names are retained. Configuration values never reach events or disk.
                let servers = match config.get("mcp_servers") {
                    Some(Value::Object(servers)) => servers
                        .keys()
                        .map(|name| (name.clone(), json!({"enabled":false})))
                        .collect::<serde_json::Map<_, _>>(),
                    Some(Value::Null) | None => serde_json::Map::new(),
                    _ => {
                        return Err(crate::tr::codex::UNKNOWN_MCP_FORMAT.get().into());
                    }
                };
                self.profile_name = format!(
                    "rove-{}-{}",
                    std::process::id(),
                    std::time::SystemTime::now()
                        .duration_since(std::time::SystemTime::UNIX_EPOCH)
                        .map_err(|error| error.to_string())?
                        .as_nanos()
                );
                while config
                    .get("permissions")
                    .and_then(|profiles| profiles.get(&self.profile_name))
                    .is_some()
                {
                    self.profile_name.push('x');
                }
                let mut filesystem = serde_json::Map::new();
                filesystem.insert(":root".into(), json!("deny"));
                filesystem.insert(":minimal".into(), json!("read"));
                // Codex invokes this same executable as its sandboxed filesystem helper.
                // Grant the exact binary, keeping its parent directories and auth/config files denied.
                filesystem.insert(
                    self.runtime_executable.to_string_lossy().into_owned(),
                    json!("read"),
                );
                filesystem.insert(
                    self.workdir.to_string_lossy().into_owned(),
                    json!(if self.read_only { "read" } else { "write" }),
                );
                let mut profiles = serde_json::Map::new();
                profiles.insert(self.profile_name.clone(),json!({"description":"Rove isolated working copy","filesystem":filesystem,"network":{"enabled":false}}));
                let overrides = json!({
                    "mcp_servers":servers,"features.apps":false,"features.plugins":false,"features.hooks":false,
                    "features.multi_agent":false,"features.shell_snapshot":false,"features.standalone_web_search":false,
                    "cloud.skills.enabled":false,"web_search":"disabled","notify":[],"model_provider":"openai",
                    "permissions":profiles,"default_permissions":self.profile_name
                });
                let mut params = json!({"cwd":self.workdir, "approvalPolicy": if self.read_only {"never"}else{"on-request"}, "permissions":self.profile_name,"runtimeWorkspaceRoots":[self.workdir], "modelProvider":"openai", "config":overrides});
                let method = if let Some(id) = &self.resume_id {
                    params["threadId"] = json!(id);
                    params["excludeTurns"] = json!(true);
                    "thread/resume"
                } else {
                    "thread/start"
                };
                self.request(method, params, RequestKind::OpenThread)
            }
            RequestKind::OpenThread => {
                if result
                    .pointer("/activePermissionProfile/id")
                    .and_then(Value::as_str)
                    != Some(self.profile_name.as_str())
                {
                    return Err(crate::tr::codex::ISOLATION_UNVERIFIED.get().into());
                }
                let id = result
                    .pointer("/thread/id")
                    .and_then(Value::as_str)
                    .filter(|id| !id.is_empty())
                    .ok_or(crate::tr::codex::MISSING_THREAD_ID.get())?
                    .to_owned();
                if self
                    .resume_id
                    .as_ref()
                    .is_some_and(|expected| expected != &id)
                {
                    return Err(crate::tr::codex::THREAD_MISMATCH.get().into());
                }
                self.thread_id = Some(id.clone());
                self.event(ClientEvent::ThreadReady { thread_id: id })?;
                if let Some(prompt) = self.initial_prompt.take() {
                    self.start_turn(prompt)?;
                }
                Ok(())
            }
            RequestKind::StartTurn => {
                self.starting_turn = false;
                let turn = result
                    .get("turn")
                    .ok_or(crate::tr::codex::MISSING_TASK_STATUS.get())?;
                let id = string(turn, "id");
                if id.is_empty() {
                    return Err(crate::tr::codex::MISSING_TASK_ID.get().into());
                }
                self.started(id)?;
                if self.interrupt_requested {
                    self.interrupt()?;
                }
                Ok(())
            }
            RequestKind::Interrupt => Ok(()),
            #[cfg(test)]
            RequestKind::Steer => Ok(()),
        }
    }

    fn start_turn(&mut self, prompt: String) -> Result<(), String> {
        let thread_id = self
            .thread_id
            .as_ref()
            .ok_or(crate::tr::codex::THREAD_NOT_READY.get())?;
        self.request(
            "turn/start",
            json!({
                "threadId":thread_id, "cwd":self.workdir, "approvalPolicy": if self.read_only {"never"}else{"on-request"},
                "permissions":self.profile_name,"runtimeWorkspaceRoots":[self.workdir], "input":[{"type":"text","text":prompt}]
            }),
            RequestKind::StartTurn,
        )?;
        self.starting_turn = true;
        self.file_changes.clear();
        Ok(())
    }

    fn started(&mut self, id: String) -> Result<(), String> {
        if self.completed_turns.contains(&id) || self.turn_id.as_ref() == Some(&id) {
            return Ok(());
        }
        self.turn_id = Some(id.clone());
        self.event(ClientEvent::TurnStarted { turn_id: id })
    }

    fn interrupt(&mut self) -> Result<(), String> {
        self.interrupt_requested = true;
        if let (Some(thread), Some(turn)) = (&self.thread_id, &self.turn_id) {
            self.request(
                "turn/interrupt",
                json!({"threadId":thread,"turnId":turn}),
                RequestKind::Interrupt,
            )?;
            self.interrupt_requested = false;
        }
        Ok(())
    }

    pub fn control(&mut self, message: Control) -> Result<(), String> {
        match message {
            Control::Interrupt => self.interrupt(),
            #[cfg(test)]
            Control::Followup(prompt) => {
                if self.starting_turn {
                    return self.event(ClientEvent::Error(
                        "Follow-up sent while starting a test turn".into(),
                    ));
                }
                if let (Some(thread), Some(turn)) = (&self.thread_id, &self.turn_id) {
                    self.request("turn/steer", json!({"threadId":thread,"expectedTurnId":turn,"input":[{"type":"text","text":prompt}]}), RequestKind::Steer)
                } else if self.thread_id.is_some() {
                    self.start_turn(prompt)
                } else {
                    self.event(ClientEvent::Error(
                        crate::tr::codex::THREAD_NOT_READY.get().into(),
                    ))
                }
            }
            Control::Approve(id, decision) => self.approve(id, decision),
            Control::Answer(id, answers) => self.answer(id, answers),
        }
    }

    fn notification(&mut self, method: &str, params: &Value) -> Result<(), String> {
        if let Some(thread) = params.get("threadId").and_then(Value::as_str)
            && self.thread_id.as_ref().is_some_and(|id| id != thread)
        {
            return Ok(());
        }
        match method {
            "turn/started" => {
                let id = params
                    .pointer("/turn/id")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if !id.is_empty() {
                    self.started(id.to_owned())?;
                }
            }
            "turn/completed" => {
                let turn = params.get("turn").unwrap_or(&Value::Null);
                let id = string(turn, "id");
                if id.is_empty() || self.completed_turns.contains(&id) {
                    return Ok(());
                }
                if self.turn_id.as_ref().is_some_and(|active| active != &id) {
                    return Ok(());
                }
                self.turn_id = None;
                self.starting_turn = false;
                self.interrupt_requested = false;
                self.completed_turns.push_back(id.clone());
                if self.completed_turns.len() > 32 {
                    self.completed_turns.pop_front();
                }
                self.resolve_all()?;
                self.event(ClientEvent::TurnCompleted {
                    turn_id: id,
                    status: string(turn, "status"),
                    error: turn
                        .pointer("/error/message")
                        .and_then(Value::as_str)
                        .map(|text| bounded(text, MAX_TEXT)),
                })?;
            }
            "item/agentMessage/delta" => self.event(ClientEvent::MessageDelta {
                item_id: string(params, "itemId"),
                text: string(params, "delta"),
            })?,
            "item/commandExecution/outputDelta" => self.event(ClientEvent::CommandOutput {
                item_id: string(params, "itemId"),
                text: string(params, "delta"),
            })?,
            "item/started" | "item/completed" => self.item(
                params.get("item").unwrap_or(&Value::Null),
                method == "item/completed",
            )?,
            "thread/tokenUsage/updated" => {
                let usage = params.pointer("/tokenUsage/total").unwrap_or(&Value::Null);
                self.event(ClientEvent::Usage(TokenUsage {
                    input_tokens: number(usage, "inputTokens"),
                    cached_input_tokens: number(usage, "cachedInputTokens"),
                    output_tokens: number(usage, "outputTokens"),
                    total_tokens: number(usage, "totalTokens"),
                }))?;
            }
            "serverRequest/resolved" => {
                if let Some(id) = params.get("requestId") {
                    self.user_requests.remove(&id.to_string());
                    self.event(ClientEvent::RequestResolved { id: id.clone() })?;
                }
            }
            "error" => {
                let message = string(params.get("error").unwrap_or(params), "message");
                if params.get("willRetry").and_then(Value::as_bool) == Some(true) {
                    self.event(ClientEvent::Diagnostic(crate::tr::codex::retrying(
                        &diagnostic_label(&message),
                    )))?;
                } else {
                    self.event(ClientEvent::Error(message))?;
                }
            }
            "warning" => self.event(ClientEvent::Diagnostic(
                diagnostic_label(&string(params, "message")).into(),
            ))?,
            _ => {}
        }
        Ok(())
    }

    fn item(&mut self, item: &Value, completed: bool) -> Result<(), String> {
        let id = string(item, "id");
        match item.get("type").and_then(Value::as_str) {
            Some("agentMessage") if completed => self.event(ClientEvent::MessageCompleted {
                item_id: id,
                text: string(item, "text"),
            }),
            Some("commandExecution") if completed => self.event(ClientEvent::CommandCompleted {
                item_id: id,
                command: string(item, "command"),
                exit_code: item.get("exitCode").and_then(Value::as_i64),
                status: string(item, "status"),
                output: string(item, "aggregatedOutput"),
            }),
            Some("commandExecution") => self.event(ClientEvent::CommandStarted {
                item_id: id,
                command: string(item, "command"),
                cwd: item
                    .get("cwd")
                    .and_then(Value::as_str)
                    .map(PathBuf::from)
                    .unwrap_or_else(|| self.workdir.clone()),
            }),
            Some("fileChange") => {
                let mut paths = Vec::new();
                if let Some(changes) = item.get("changes").and_then(Value::as_array) {
                    if changes.len() > 1024 {
                        return Err(crate::tr::codex::CHANGE_PATH_LIMIT.get().into());
                    }
                    for change in changes {
                        for path in [
                            change.get("path"),
                            change.pointer("/kind/movePath"),
                            change.pointer("/kind/move_path"),
                        ]
                        .into_iter()
                        .flatten()
                        {
                            if path.is_null() {
                                continue;
                            }
                            let path = path
                                .as_str()
                                .filter(|path| path.len() <= 4096)
                                .ok_or(crate::tr::codex::INVALID_CHANGE_PATH.get())?;
                            paths.push(PathBuf::from(path));
                        }
                    }
                }
                if self.file_changes.len() >= 256 && !self.file_changes.contains_key(&id) {
                    return Err(crate::tr::codex::PENDING_CHANGE_LIMIT.get().into());
                }
                if completed {
                    self.file_changes.remove(&id);
                } else {
                    self.file_changes.insert(id.clone(), paths.clone());
                }
                self.event(ClientEvent::FileChanged {
                    item_id: id,
                    paths,
                    status: string(item, "status"),
                })
            }
            _ => Ok(()),
        }
    }

    fn server_request(&mut self, id: Value, method: &str, params: &Value) -> Result<(), String> {
        if !id.is_string() && !id.is_number() {
            return Err(crate::tr::codex::INVALID_REQUEST_ID.get().into());
        }
        if id.as_str().is_some_and(|id| id.len() > 512)
            || serde_json::to_vec(params)
                .map_err(|error| error.to_string())?
                .len()
                > MAX_TEXT
        {
            return self.reject_request(id, method, crate::tr::codex::REQUEST_TOO_LARGE.get());
        }
        if params.get("threadId").and_then(Value::as_str) != self.thread_id.as_deref() {
            return self.reject_request(id, method, crate::tr::codex::WRONG_THREAD.get());
        }
        if let Some(turn) = params.get("turnId").and_then(Value::as_str)
            && self.turn_id.as_ref().is_some_and(|active| active != turn)
        {
            return self.reject_request(id, method, crate::tr::codex::WRONG_TASK.get());
        }
        match method {
            "item/permissions/requestApproval" => {
                self.reject_request(id, method, crate::tr::codex::PERMISSIONS_DISABLED.get())
            }
            "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
                if self.read_only {
                    return self.reject_request(
                        id,
                        method,
                        crate::tr::codex::READ_ONLY_REVIEW.get(),
                    );
                }
                let kind = if method.contains("commandExecution") {
                    ApprovalKind::Command
                } else {
                    ApprovalKind::FileChange
                };
                let mut request = ApprovalRequest {
                    id: id.clone(),
                    item_id: string(params, "itemId"),
                    kind,
                    command: params
                        .get("command")
                        .and_then(Value::as_str)
                        .map(|text| bounded(text, MAX_TEXT)),
                    cwd: params.get("cwd").and_then(Value::as_str).map(PathBuf::from),
                    reason: params
                        .get("reason")
                        .and_then(Value::as_str)
                        .map(|text| bounded(text, MAX_TEXT)),
                    paths: self
                        .file_changes
                        .get(&string(params, "itemId"))
                        .cloned()
                        .unwrap_or_default(),
                };
                if let Some(reason) = approval_violation(&self.workdir, &request, params) {
                    return self.reject_request(id, method, &reason);
                }
                // Include validated grants as well as file-change events.
                // A grantRoot alone must never satisfy the file-change check.
                if request.kind == ApprovalKind::FileChange {
                    if let Some(path) = params.get("grantRoot").and_then(Value::as_str) {
                        request.paths.push(path.into());
                    }
                } else {
                    for access in ["read", "write"] {
                        let paths = params
                            .pointer(&format!("/additionalPermissions/fileSystem/{access}"))
                            .and_then(Value::as_array);
                        request.paths.extend(
                            paths
                                .into_iter()
                                .flatten()
                                .filter_map(Value::as_str)
                                .map(PathBuf::from),
                        );
                    }
                }
                self.reserve(&id)?;
                self.user_requests.insert(
                    id.to_string(),
                    PendingUserRequest::Approval {
                        request: request.clone(),
                        params: params.clone(),
                    },
                );
                self.event(ClientEvent::ApprovalRequired(request))
            }
            "item/tool/requestUserInput" | "tool/requestUserInput" => {
                let questions = params
                    .get("questions")
                    .and_then(Value::as_array)
                    .ok_or(crate::tr::codex::MISSING_QUESTIONS.get())?;
                if questions
                    .iter()
                    .any(|question| question.get("isSecret").and_then(Value::as_bool) == Some(true))
                {
                    return self.reject_request(
                        id,
                        method,
                        crate::tr::codex::SECRET_INPUT_DISABLED.get(),
                    );
                }
                if questions.len() > 8 {
                    return self.reject_request(id, method, crate::tr::codex::QUESTION_LIMIT.get());
                }
                let questions = questions
                    .iter()
                    .map(|question| Question {
                        id: string(question, "id"),
                        header: string(question, "header"),
                        question: string(question, "question"),
                        is_secret: question
                            .get("isSecret")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                        options: question
                            .get("options")
                            .and_then(Value::as_array)
                            .into_iter()
                            .flatten()
                            .take(16)
                            .map(|option| QuestionOption {
                                label: string(option, "label"),
                                description: string(option, "description"),
                            })
                            .collect(),
                    })
                    .collect();
                let request = UserInputRequest {
                    id: id.clone(),
                    questions,
                };
                self.reserve(&id)?;
                self.user_requests
                    .insert(id.to_string(), PendingUserRequest::Input(request.clone()));
                self.event(ClientEvent::UserInputRequired(request))
            }
            "mcpServer/elicitation/request" => {
                self.reject_request(id, method, crate::tr::codex::EXTERNAL_SERVICE_DENIED.get())
            }
            _ => {
                self.write(json!({"id":id,"error":{"code":-32601,"message":"Rove does not implement this server request"}}))?;
                self.event(ClientEvent::PolicyDeclined {
                    id,
                    reason: crate::tr::codex::unsupported_request(&method),
                })
            }
        }
    }

    fn reserve(&self, id: &Value) -> Result<(), String> {
        if self.user_requests.len() >= 32 || self.user_requests.contains_key(&id.to_string()) {
            Err(crate::tr::codex::REQUEST_CONFLICT.get().into())
        } else {
            Ok(())
        }
    }

    fn reject_request(&mut self, id: Value, method: &str, reason: &str) -> Result<(), String> {
        let result = match method {
            "item/permissions/requestApproval" => {
                json!({"permissions":{"network":null,"fileSystem":null},"scope":"turn"})
            }
            "item/tool/requestUserInput" | "tool/requestUserInput" => json!({"answers":{}}),
            "mcpServer/elicitation/request" => json!({"action":"decline","content":null}),
            _ => json!({"decision":"decline"}),
        };
        self.response(id.clone(), result)?;
        self.event(ClientEvent::PolicyDeclined {
            id,
            reason: reason.to_owned(),
        })
    }

    fn approve(&mut self, id: Value, decision: ApprovalDecision) -> Result<(), String> {
        let Some(pending) = self.user_requests.remove(&id.to_string()) else {
            return self.event(ClientEvent::Error(
                crate::tr::codex::APPROVAL_RESOLVED.get().into(),
            ));
        };
        let PendingUserRequest::Approval { request, params } = pending else {
            self.user_requests.insert(id.to_string(), pending);
            return self.event(ClientEvent::Error(
                crate::tr::codex::ANSWER_PENDING.get().into(),
            ));
        };
        if decision == ApprovalDecision::Accept
            && let Some(reason) = approval_violation(&self.workdir, &request, &params)
        {
            return self.reject_request(id, "item/commandExecution/requestApproval", &reason);
        }
        let decision = match decision {
            ApprovalDecision::Accept => "accept",
            ApprovalDecision::Decline => "decline",
            ApprovalDecision::Cancel => "cancel",
        };
        self.response(id.clone(), json!({"decision":decision}))?;
        self.event(ClientEvent::RequestResolved { id })
    }

    fn answer(&mut self, id: Value, answers: BTreeMap<String, Vec<String>>) -> Result<(), String> {
        let Some(PendingUserRequest::Input(request)) = self.user_requests.get(&id.to_string())
        else {
            return self.event(ClientEvent::Error(
                crate::tr::codex::INPUT_RESOLVED.get().into(),
            ));
        };
        if answers
            .keys()
            .any(|key| !request.questions.iter().any(|question| &question.id == key))
        {
            return self.event(ClientEvent::Error(
                crate::tr::codex::UNKNOWN_QUESTION.get().into(),
            ));
        }
        let answers: BTreeMap<_, _> = answers
            .into_iter()
            .map(|(key, answers)| (key, json!({"answers":answers})))
            .collect();
        self.response(id.clone(), json!({"answers":answers}))?;
        self.user_requests.remove(&id.to_string());
        self.event(ClientEvent::RequestResolved { id })
    }

    fn resolve_all(&mut self) -> Result<(), String> {
        let ids: Vec<Value> = self
            .user_requests
            .values()
            .map(|request| match request {
                PendingUserRequest::Approval { request, .. } => request.id.clone(),
                PendingUserRequest::Input(request) => request.id.clone(),
            })
            .collect();
        self.user_requests.clear();
        for id in ids {
            self.event(ClientEvent::RequestResolved { id })?;
        }
        Ok(())
    }
}

fn string(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(|text| bounded(text, MAX_TEXT))
        .unwrap_or_default()
}
fn number(value: &Value, key: &str) -> u64 {
    value.get(key).and_then(Value::as_u64).unwrap_or(0)
}

fn approval_violation(workdir: &Path, request: &ApprovalRequest, params: &Value) -> Option<String> {
    if params
        .get("environmentId")
        .is_some_and(|value| !value.is_null())
    {
        return Some(crate::tr::codex::REMOTE_UNAVAILABLE.get().into());
    }
    if params
        .get("networkApprovalContext")
        .is_some_and(|value| !value.is_null())
    {
        return Some(crate::tr::codex::NETWORK_DISABLED.get().into());
    }
    if request
        .cwd
        .as_ref()
        .is_some_and(|cwd| !within(workdir, cwd))
    {
        return Some(crate::tr::codex::INVALID_COMMAND_DIRECTORY.get().into());
    }
    if request.kind == ApprovalKind::FileChange {
        if request.paths.is_empty() || request.paths.iter().any(|path| !within(workdir, path)) {
            return Some(crate::tr::codex::UNAPPROVED_PATHS.get().into());
        }
        if params
            .get("grantRoot")
            .and_then(Value::as_str)
            .is_some_and(|path| !within(workdir, Path::new(path)))
        {
            return Some(crate::tr::codex::WRITE_OUTSIDE_WORKSPACE.get().into());
        }
        return None;
    }
    let Some(permissions) = params
        .get("additionalPermissions")
        .filter(|value| value.is_object())
    else {
        return Some(crate::tr::codex::ELEVATION_DENIED.get().into());
    };
    if request.cwd.is_none()
        || request
            .command
            .as_ref()
            .is_none_or(|command| command.trim().is_empty())
    {
        return Some(crate::tr::codex::MISSING_COMMAND_CONTEXT.get().into());
    }
    if permissions.as_object().is_some_and(|fields| {
        fields
            .keys()
            .any(|key| key != "network" && key != "fileSystem")
    }) {
        return Some(
            crate::tr::codex::UNSUPPORTED_PERMISSION_EXTENSION
                .get()
                .into(),
        );
    }
    if let Some(network) = permissions.get("network").filter(|value| !value.is_null())
        && network != &json!({"enabled":false})
    {
        return Some(crate::tr::codex::NETWORK_DISABLED.get().into());
    }
    if let Some(filesystem) = permissions
        .get("fileSystem")
        .filter(|value| !value.is_null())
    {
        let Some(fields) = filesystem.as_object() else {
            return Some(crate::tr::codex::UNKNOWN_FILE_ACCESS_FORMAT.get().into());
        };
        for (access, paths) in fields {
            if access != "read" && access != "write" {
                return Some(crate::tr::codex::UNKNOWN_FILE_ACCESS_FORMAT.get().into());
            }
            if paths.is_null() {
                continue;
            }
            let Some(paths) = paths.as_array() else {
                return Some(crate::tr::codex::UNKNOWN_PATH_LIST_FORMAT.get().into());
            };
            if paths.iter().any(|path| {
                path.as_str()
                    .is_none_or(|path| !within(workdir, Path::new(path)))
            }) {
                return Some(crate::tr::codex::OUTSIDE_WORKSPACE.get().into());
            }
        }
    }
    None
}

fn within(workdir: &Path, path: &Path) -> bool {
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        workdir.join(path)
    };
    // Resolve existing ancestors before appending missing names, preserving symlink/.. semantics.
    let mut ancestor = path.as_path();
    let mut suffix = Vec::new();
    loop {
        match ancestor.canonicalize() {
            Ok(mut resolved) => {
                for name in suffix.into_iter().rev() {
                    resolved.push(name);
                }
                return resolved.starts_with(workdir);
            }
            Err(_) => {
                let Some(name) = ancestor.file_name() else {
                    return false;
                };
                suffix.push(name.to_os_string());
                let Some(parent) = ancestor.parent() else {
                    return false;
                };
                ancestor = parent;
            }
        }
    }
}
