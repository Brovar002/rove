use super::transport::Out;
use super::*;
use crate::codex_client::TokenUsage;
use serde_json::Value;
use std::collections::HashMap;

const MAX_LINE: usize = 8 * 1024 * 1024;
const MAX_TEXT: usize = 64 * 1024;
const MAX_PENDING: usize = 128;

fn clipped(s: &str) -> String {
    let n = s.len().min(MAX_TEXT);
    s[..s.floor_char_boundary(n)].to_owned()
}

fn malformed() -> String {
    tr::claude::INVALID_RESPONSE.get().into()
}

struct Tool {
    command: String,
    write: Option<PathBuf>,
}

pub(super) struct Stream {
    root: PathBuf,
    expected: Option<String>,
    buffer: Vec<u8>,
    pub ready: bool,
    pub result: Option<Result<(), String>>,
    active: Option<String>,
    last_text: Option<String>,
    tools: HashMap<String, Tool>,
    sequence: u64,
}

impl Stream {
    pub fn new(root: PathBuf, expected: Option<String>) -> Self {
        Self {
            root,
            expected,
            buffer: vec![],
            ready: false,
            result: None,
            active: None,
            last_text: None,
            tools: HashMap::new(),
            sequence: 0,
        }
    }
    pub fn feed(&mut self, chunk: &[u8], out: &Out) -> Result<(), String> {
        for part in chunk.split_inclusive(|&byte| byte == b'\n') {
            if self.buffer.len() + part.len() > MAX_LINE {
                return Err(tr::claude::RESPONSE_LINE_TOO_LONG.get().into());
            }
            self.buffer.extend_from_slice(part);
            if part.last() == Some(&b'\n') {
                self.end_input(out)?
            }
        }
        Ok(())
    }
    pub fn end_input(&mut self, out: &Out) -> Result<(), String> {
        if self.buffer.iter().all(u8::is_ascii_whitespace) {
            self.buffer.clear();
            return Ok(());
        }
        let entry: Value = serde_json::from_slice(&self.buffer).map_err(|_| malformed())?;
        self.buffer.clear();
        self.receive(&entry, out)
    }
    pub fn finish(&mut self, out: &Out) -> Result<(), String> {
        self.end_input(out)?;
        self.result
            .take()
            .ok_or_else(|| tr::claude::MISSING_RESULT.get().to_owned())?
    }

    fn receive(&mut self, row: &Value, out: &Out) -> Result<(), String> {
        if self.result.is_some() {
            return Ok(());
        }
        if let Some(session) = row["session_id"].as_str() {
            if !is_session_id(session) || self.expected.as_ref().is_some_and(|id| id != session) {
                return Err(tr::claude::SESSION_MISMATCH.get().into());
            }
            if !self.ready {
                self.expected = Some(session.into());
                self.ready = true;
                out.emit(ClientEvent::ThreadReady {
                    thread_id: session.into(),
                })?;
                out.emit(ClientEvent::TurnStarted {
                    turn_id: "claude".into(),
                })?;
            }
        }
        match row["type"].as_str().ok_or_else(malformed)? {
            "stream_event" => self.delta(&row["event"], out)?,
            "assistant" => {
                let mut text = String::new();
                for block in row["message"]["content"].as_array().into_iter().flatten() {
                    match block["type"].as_str() {
                        Some("text") => {
                            let value = block["text"].as_str().unwrap_or_default();
                            let n = value.len().min(MAX_TEXT - text.len());
                            text.push_str(&value[..value.floor_char_boundary(n)]);
                        }
                        Some("tool_use") => self.begin_tool(block, out)?,
                        _ => {} // Never expose reasoning or tool parameters as text.
                    }
                }
                if !text.is_empty() {
                    self.message(text, out)?;
                }
            }
            "user" => {
                for block in row["message"]["content"].as_array().into_iter().flatten() {
                    if block["type"] == "tool_result" {
                        self.end_tool(block, out)?;
                    }
                }
            }
            "result" => self.complete(row, out)?,
            _ => {}
        }
        Ok(())
    }

    fn next_message(&mut self) -> String {
        self.sequence += 1;
        format!("claude-text-{}", self.sequence)
    }
    fn delta(&mut self, event: &Value, out: &Out) -> Result<(), String> {
        match event["type"].as_str() {
            Some("message_start") => self.active = None,
            Some("content_block_delta") if event["delta"]["type"] == "text_delta" => {
                let Some(text) = event["delta"]["text"].as_str() else {
                    return Ok(());
                };
                if self.active.is_none() {
                    self.active = Some(self.next_message())
                }
                out.emit(ClientEvent::MessageDelta {
                    item_id: self.active.clone().unwrap(),
                    text: clipped(text),
                })?;
            }
            _ => {}
        }
        Ok(())
    }
    fn message(&mut self, text: String, out: &Out) -> Result<(), String> {
        let item_id = self.active.take().unwrap_or_else(|| self.next_message());
        self.last_text = Some(text.clone());
        out.emit(ClientEvent::MessageCompleted { item_id, text })
    }

    fn begin_tool(&mut self, block: &Value, out: &Out) -> Result<(), String> {
        let name = block["name"].as_str().unwrap_or_default();
        let Some(id) = block["id"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 256)
        else {
            return Err(malformed());
        };
        if self.tools.len() >= MAX_PENDING {
            return Err(malformed());
        }
        let input = &block["input"];
        let path = input["file_path"]
            .as_str()
            .or_else(|| input["path"].as_str())
            .filter(|s| s.len() <= 4096)
            .map(Path::new)
            .and_then(|path| {
                if path.is_absolute() {
                    path.strip_prefix(&self.root).ok()
                } else {
                    Some(path)
                }
            })
            .filter(|p| {
                p.components().all(|c| {
                    matches!(
                        c,
                        std::path::Component::Normal(_) | std::path::Component::CurDir
                    )
                })
            });
        let name = if matches!(name, "Read" | "Edit" | "Write" | "Grep" | "Glob") {
            name
        } else {
            "Claude"
        };
        let command = match path {
            Some(p) => format!("{name} {}", p.display()),
            None => name.to_owned(),
        };
        let write = path
            .filter(|_| matches!(name, "Edit" | "Write"))
            .map(Path::to_owned);
        self.tools.insert(
            id.into(),
            Tool {
                command: command.clone(),
                write,
            },
        );
        out.emit(ClientEvent::CommandStarted {
            item_id: format!("tool-{id}"),
            command,
            cwd: self.root.clone(),
        })
    }
    fn end_tool(&mut self, block: &Value, out: &Out) -> Result<(), String> {
        let Some(id) = block["tool_use_id"].as_str() else {
            return Ok(());
        };
        let Some(Tool { command, write }) = self.tools.remove(id) else {
            return Ok(());
        };
        let failed = block["is_error"] == true;
        let item_id = format!("tool-{id}");
        let status = if failed { "failed" } else { "completed" };
        out.emit(ClientEvent::CommandCompleted {
            item_id: item_id.clone(),
            command,
            exit_code: None,
            status: status.into(),
            output: String::new(),
        })?;
        if !failed && let Some(path) = write {
            out.emit(ClientEvent::FileChanged {
                item_id,
                paths: vec![path],
                status: status.into(),
            })?;
        }
        Ok(())
    }
    fn complete(&mut self, row: &Value, out: &Out) -> Result<(), String> {
        let usage = &row["usage"];
        let count = |name: &str| usage[name].as_u64().unwrap_or(0);
        let cached = count("cache_read_input_tokens");
        let input = count("input_tokens")
            .saturating_add(count("cache_creation_input_tokens"))
            .saturating_add(cached);
        let output = count("output_tokens");
        out.emit(ClientEvent::Usage(TokenUsage {
            input_tokens: input,
            cached_input_tokens: cached,
            output_tokens: output,
            total_tokens: input.saturating_add(output),
        }))?;
        let text = row["result"].as_str().map(clipped).unwrap_or_default();
        if row["is_error"] == true || row["subtype"] != "success" {
            let error = if text.is_empty() {
                tr::claude::TASK_FAILED.get().into()
            } else {
                text
            };
            self.result = Some(Err(error));
            return Ok(());
        }
        if let Some(denied) = row["permission_denials"]
            .as_array()
            .filter(|d| !d.is_empty())
        {
            out.emit(ClientEvent::Diagnostic(tr::claude::tool_requests_denied(
                &denied.len(),
            )))?;
        }
        if !text.is_empty() && (self.active.is_some() || self.last_text.as_ref() != Some(&text)) {
            self.message(text, out)?;
        }
        self.result = Some(Ok(()));
        Ok(())
    }
}
