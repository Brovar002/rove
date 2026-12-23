//! Both providers use the same event pipeline and workspace review.
use crate::{
    claude_client,
    codex_client::{self, ClientEvent},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::{Arc, atomic::AtomicBool};

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Provider {
    #[default]
    Codex,
    Claude,
}

impl Provider {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Codex => "Codex",
            Self::Claude => "Claude",
        }
    }
    pub(crate) fn other(self) -> Self {
        match self {
            Self::Codex => Self::Claude,
            Self::Claude => Self::Codex,
        }
    }
    pub(crate) fn start(
        self,
        workspace: &crate::ai_workspace::Workspace,
        prompt: String,
        thread: Option<String>,
        cancel: Arc<AtomicBool>,
        read_only: bool,
    ) -> Result<(ClientHandle, async_channel::Receiver<ClientEvent>), String> {
        workspace
            .verify_working_directory()
            .map_err(|error| error.to_string())?;
        match self {
            Self::Codex => codex_client::start(workspace, prompt, thread, cancel, read_only)
                .map(|(handle, events)| (ClientHandle::Codex(handle), events)),
            Self::Claude => claude_client::start(workspace, prompt, thread, cancel, read_only)
                .map(|(handle, events)| (ClientHandle::Claude(handle), events)),
        }
    }
}

pub(crate) enum ClientHandle {
    Codex(codex_client::ClientHandle),
    Claude(claude_client::ClaudeHandle),
}

impl ClientHandle {
    pub fn stop(&self) {
        match self {
            Self::Codex(c) => c.stop(),
            Self::Claude(c) => c.stop(),
        }
    }
    pub fn interrupt(&self) -> Result<(), String> {
        match self {
            Self::Codex(c) => c.interrupt(),
            Self::Claude(c) => c.interrupt(),
        }
    }
    fn interactive(&self) -> Result<&codex_client::ClientHandle, String> {
        match self {
            Self::Codex(c) => Ok(c),
            Self::Claude(_) => Err(crate::tr::agents::CLAUDE_HEADLESS.get().into()),
        }
    }
    pub fn approve(
        &self,
        id: Value,
        decision: codex_client::ApprovalDecision,
    ) -> Result<(), String> {
        self.interactive()?.approve(id, decision)
    }
    pub fn answer(&self, id: Value, answers: BTreeMap<String, Vec<String>>) -> Result<(), String> {
        self.interactive()?.answer(id, answers)
    }
}
