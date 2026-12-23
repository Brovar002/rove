//! Claude Code print mode, with an explicit tool allow-list per turn.
//! https://code.claude.com/docs/en/cli-reference
//! https://code.claude.com/docs/en/headless
//! Authentication is handled by the CLI. This module never reads its profile.
mod protocol;
#[cfg(test)]
mod tests;
mod transport;

use crate::codex_client::ClientEvent;
use crate::platform::{process, unix};
use crate::tr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::thread::JoinHandle;

pub(crate) struct ClaudeHandle {
    cancel: Arc<AtomicBool>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl ClaudeHandle {
    pub(crate) fn interrupt(&self) -> Result<(), String> {
        self.cancel.store(true, Ordering::Release);
        Ok(())
    }
    pub(crate) fn stop(&self) {
        let _ = self.interrupt();
        if let Some(worker) = self.worker.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = worker.join();
        }
    }
}
impl Drop for ClaudeHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

type Started = Result<(ClaudeHandle, async_channel::Receiver<ClientEvent>), String>;
const READ: &str = "Read,Glob,Grep";
const EDIT: &str = "Read,Glob,Grep,Edit,Write";

pub(crate) fn start(
    workspace: &crate::ai_workspace::Workspace,
    prompt: String,
    existing_thread_id: Option<String>,
    cancellation: Arc<AtomicBool>,
    read_only: bool,
) -> Started {
    if cancellation.load(Ordering::Acquire) {
        return Err(tr::claude::TASK_CANCELLED.get().into());
    }
    let path = process::absolute_executable_path(&[".local/bin", ".claude/local"]);
    let executable =
        unix::find_executable(&path, "claude").ok_or(tr::claude::CLI_NOT_FOUND.get())?;
    let mut command = Command::new(executable);
    command.env("PATH", path);
    workspace
        .verify_working_directory()
        .map_err(|error| error.to_string())?;
    run(
        command,
        workspace.working_root.clone(),
        prompt,
        existing_thread_id,
        cancellation,
        read_only,
    )
}

// --resume also accepts names. Only accept an exact UUID from the stored turn,
// never an arbitrary name, path, flag, or "last session" fallback.
fn is_session_id(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(index, c)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                c == b'-'
            } else {
                c.is_ascii_hexdigit()
            }
        })
}

fn run(
    mut command: Command,
    workdir: PathBuf,
    prompt: String,
    resume: Option<String>,
    cancel: Arc<AtomicBool>,
    read_only: bool,
) -> Started {
    if prompt.trim().is_empty() || prompt.len() > 64 * 1024 {
        return Err(tr::claude::INVALID_TASK_LENGTH.get().into());
    }
    if resume.as_deref().is_some_and(|id| !is_session_id(id)) {
        return Err(tr::claude::INVALID_SESSION_ID.get().into());
    }
    let workdir = workdir
        .canonicalize()
        .map_err(|error| tr::claude::working_copy_unavailable(&error))?;
    if !workdir.is_dir() {
        return Err(tr::claude::INVALID_WORKING_FOLDER.get().into());
    }
    let tools = if read_only { READ } else { EDIT };
    // --bare would ignore Claude's existing login. Never retry a rejected
    // restriction with weaker flags. No Bash, external tools or custom hooks.
    command.current_dir(&workdir).args([
        "-p",
        "--restricted",
        "--safe-mode",
        "--strict-mcp-config",
        "--settings",
        r#"{"disableAllHooks":true}"#,
        "--tools",
        tools,
        "--allowedTools",
        tools,
        "--disallowedTools",
        "mcp__*",
        "--permission-mode",
        "dontAsk",
        "--verbose",
        "--output-format",
        "stream-json",
        "--include-partial-messages",
    ]);
    if let Some(id) = &resume {
        command.args(["--resume", id]);
    }
    if cancel.load(Ordering::Acquire) {
        return Err(tr::claude::TASK_CANCELLED.get().into());
    }
    transport::start(command, workdir, prompt, resume, cancel)
}
