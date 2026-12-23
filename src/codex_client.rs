//! Codex app-server stdio client. Starting a client is an explicit user action.
//! Protocol reference: https://learn.chatgpt.com/docs/app-server
mod preflight;
mod protocol;
mod transport;

use crate::platform::{process::executable_path, unix::find_executable};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::Write;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;

const MAX_TEXT: usize = 64 * 1024;
const MAX_LINE: usize = 8 * 1024 * 1024;
const EVENT_CAPACITY: usize = 256;

/// Only locally authored diagnostic labels can reach the task log. CLI error
/// formats change independently of Rove and may span several stderr lines.
pub(crate) fn diagnostic_label(text: &str) -> &'static str {
    use crate::tr::agent_fixes as labels;
    let lower = text.to_ascii_lowercase();
    if [
        "unauthorized",
        "authentication",
        "sign in",
        "not logged in",
        "http 401",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
    {
        labels::DIAGNOSTIC_AUTH.get()
    } else if ["connection", "timed out", "timeout", "network", "dns"]
        .iter()
        .any(|needle| lower.contains(needle))
    {
        labels::DIAGNOSTIC_CONNECTION.get()
    } else {
        labels::DIAGNOSTIC_OTHER.get()
    }
}

pub(crate) fn safe_diagnostic(text: &str) -> String {
    use crate::tr::agent_fixes as labels;
    for label in [
        labels::DIAGNOSTIC_AUTH.get(),
        labels::DIAGNOSTIC_CONNECTION.get(),
        labels::DIAGNOSTIC_OTHER.get(),
    ] {
        if text == label || text == crate::tr::codex::retrying(&label) {
            return text.into();
        }
    }
    diagnostic_label(text).into()
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum ApprovalDecision {
    Accept,
    Decline,
    Cancel,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum ApprovalKind {
    Command,
    FileChange,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ApprovalRequest {
    pub id: Value,
    pub item_id: String,
    pub kind: ApprovalKind,
    pub command: Option<String>,
    pub cwd: Option<PathBuf>,
    pub reason: Option<String>,
    pub paths: Vec<PathBuf>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct QuestionOption {
    pub label: String,
    pub description: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Question {
    pub id: String,
    pub header: String,
    pub question: String,
    pub options: Vec<QuestionOption>,
    pub is_secret: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UserInputRequest {
    pub id: Value,
    pub questions: Vec<Question>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TokenUsage {
    pub input_tokens: u64,
    pub cached_input_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum ClientEvent {
    ThreadReady {
        thread_id: String,
    },
    TurnStarted {
        turn_id: String,
    },
    MessageDelta {
        item_id: String,
        text: String,
    },
    MessageCompleted {
        item_id: String,
        text: String,
    },
    CommandStarted {
        item_id: String,
        command: String,
        cwd: PathBuf,
    },
    CommandOutput {
        item_id: String,
        text: String,
    },
    CommandCompleted {
        item_id: String,
        command: String,
        exit_code: Option<i64>,
        status: String,
        output: String,
    },
    FileChanged {
        item_id: String,
        paths: Vec<PathBuf>,
        status: String,
    },
    TurnCompleted {
        turn_id: String,
        status: String,
        error: Option<String>,
    },
    Usage(TokenUsage),
    ApprovalRequired(ApprovalRequest),
    UserInputRequired(UserInputRequest),
    RequestResolved {
        id: Value,
    },
    PolicyDeclined {
        id: Value,
        reason: String,
    },
    Diagnostic(String),
    LogTruncated,
    Error(String),
    Exited(Option<i32>),
}

impl ClientEvent {
    fn is_stream(&self) -> bool {
        matches!(
            self,
            Self::MessageDelta { .. } | Self::CommandOutput { .. } | Self::Diagnostic(_)
        )
    }
}

enum Control {
    Interrupt,
    #[cfg(test)]
    Followup(String),
    Approve(Value, ApprovalDecision),
    Answer(Value, BTreeMap<String, Vec<String>>),
}

pub struct ClientHandle {
    controls: mpsc::SyncSender<Control>,
    wake: Arc<UnixStream>,
    stopping: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl ClientHandle {
    /// Interrupts the current turn while keeping the thread and server available.
    pub fn interrupt(&self) -> Result<(), String> {
        self.send(Control::Interrupt)
    }

    /// Adds input to the active turn, or starts a new turn after completion.
    #[cfg(test)]
    pub fn followup(&self, prompt: String) -> Result<(), String> {
        validate_prompt(&prompt)?;
        self.send(Control::Followup(prompt))
    }

    pub fn approve(&self, request_id: Value, decision: ApprovalDecision) -> Result<(), String> {
        self.send(Control::Approve(request_id, decision))
    }

    pub fn answer(
        &self,
        request_id: Value,
        answers: BTreeMap<String, Vec<String>>,
    ) -> Result<(), String> {
        if answers.len() > 8
            || answers.values().flatten().map(String::len).sum::<usize>() > MAX_TEXT
        {
            return Err(crate::tr::codex::RESPONSE_TOO_LARGE.get().into());
        }
        self.send(Control::Answer(request_id, answers))
    }

    pub fn is_finished(&self) -> bool {
        self.done.load(Ordering::Acquire)
    }

    /// Stops the server and its child processes. Thread history remains in Codex.
    pub fn stop(&self) {
        self.stopping.store(true, Ordering::Release);
        wake(&self.wake);
        if let Some(worker) = self
            .worker
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
        {
            let _ = worker.join();
        }
    }

    fn send(&self, message: Control) -> Result<(), String> {
        if self.is_finished() || self.stopping.load(Ordering::Acquire) {
            return Err(crate::tr::codex::SESSION_ENDED.get().into());
        }
        self.controls
            .try_send(message)
            .map_err(|error| match error {
                mpsc::TrySendError::Full(_) => crate::tr::codex::QUEUE_FULL.get().to_owned(),
                mpsc::TrySendError::Disconnected(_) => {
                    crate::tr::codex::SESSION_ENDED.get().to_owned()
                }
            })?;
        wake(&self.wake);
        Ok(())
    }
}

impl Drop for ClientHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

pub fn start(
    workspace: &crate::ai_workspace::Workspace,
    prompt: String,
    existing_thread_id: Option<String>,
    cancellation: Arc<AtomicBool>,
    read_only: bool,
) -> Result<(ClientHandle, async_channel::Receiver<ClientEvent>), String> {
    if cancellation.load(Ordering::Acquire) {
        return Err(crate::tr::codex::TASK_CANCELLED.get().into());
    }
    validate_prompt(&prompt)?;
    let workdir = workspace
        .working_root
        .canonicalize()
        .map_err(|error| crate::tr::codex::working_folder_unavailable(&error))?;
    if workdir != workspace.working_root || !workdir.is_dir() {
        return Err(crate::tr::codex::INVALID_WORKING_FOLDER.get().into());
    }
    let executable = resolve_executable().ok_or(crate::tr::common::CODEX_NOT_FOUND.get())?;
    let mut command = canonical_command(&executable)?;
    command.args(["app-server", "--listen", "stdio://"]);
    // These are per-process overrides. The user's config file is never edited or read here.
    command.args(["-c", "show_raw_agent_reasoning=false"]);
    command.args(["-c", "shell_environment_policy.inherit=\"core\""]);
    command.args([
        "-c",
        "shell_environment_policy.ignore_default_excludes=false",
    ]);
    command.args([
        "-c",
        "shell_environment_policy.experimental_use_profile=false",
    ]);
    command.args(["-c", "features.shell_snapshot=false"]);
    command.args(["-c", "allow_login_shell=false"]);
    for setting in [
        "features.hooks=false",
        "features.codex_hooks=false",
        "features.apps=false",
        "features.plugins=false",
        "features.multi_agent=false",
        "features.standalone_web_search=false",
        "cloud.skills.enabled=false",
        "web_search=\"disabled\"",
        "notify=[]",
        "model_provider=\"openai\"",
    ] {
        command.args(["-c", setting]);
    }
    let tempdir = workdir.join(".rove-tmp");
    match std::fs::symlink_metadata(&tempdir) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {}
        Ok(_) => {
            return Err(crate::tr::codex::INVALID_TEMP_FOLDER.get().into());
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir(&tempdir).map_err(|error| error.to_string())?;
        }
        Err(error) => return Err(error.to_string()),
    }
    let tempdir = tempdir.canonicalize().map_err(|error| error.to_string())?;
    if !tempdir.starts_with(&workdir) {
        return Err(crate::tr::codex::TEMP_OUTSIDE_TASK.get().into());
    }
    preflight::verify(&executable, &tempdir, &cancellation)?;
    if cancellation.load(Ordering::Acquire) {
        return Err(crate::tr::codex::TASK_CANCELLED.get().into());
    }
    let tempdir = tempdir
        .to_str()
        .ok_or(crate::tr::codex::INVALID_TEMP_PATH.get())?;
    let temp_override = format!(
        "shell_environment_policy.set.TMPDIR={}",
        serde_json::to_string(tempdir).map_err(|error| error.to_string())?
    );
    command.args(["-c", &temp_override]);
    command.env("RUST_LOG", "warn");
    command.env("PATH", executable_path());
    // Capability probing can take seconds. Recheck the directory after it.
    workspace
        .verify_working_directory()
        .map_err(|error| error.to_string())?;
    transport::spawn(
        command,
        workdir,
        prompt,
        existing_thread_id,
        transport::Timeouts::default(),
        cancellation,
        read_only,
    )
}

fn validate_prompt(prompt: &str) -> Result<(), String> {
    if prompt.trim().is_empty() {
        return Err(crate::tr::codex::TASK_REQUIRED.get().into());
    }
    if prompt.len() > MAX_TEXT {
        return Err(crate::tr::common::TASK_TOO_LONG.get().into());
    }
    Ok(())
}

fn wake(socket: &UnixStream) {
    let mut socket = socket;
    let _ = socket.write(&[1]);
}

fn resolve_executable() -> Option<PathBuf> {
    find_executable(&executable_path(), "codex")
}

fn canonical_command(executable: &Path) -> Result<std::process::Command, String> {
    let executable = executable
        .canonicalize()
        .map_err(|error| crate::tr::codex::executable_path_failed(&error))?;
    // The sandboxed filesystem helper reuses argv[0]. Its launch path must match the exact read grant.
    Ok(std::process::Command::new(executable))
}

fn bounded(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_owned();
    }
    let mut end = limit.saturating_sub(32).min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    crate::tr::common::output_truncated(&(&text[..end]))
}

#[cfg(test)]
mod tests;
