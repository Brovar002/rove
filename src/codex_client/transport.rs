use super::protocol::Protocol;
use super::*;
use crate::platform::unix::{nonblocking, signal_group, spawn_piped};
use std::collections::VecDeque;
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
pub(super) struct Timeouts {
    pub request: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            request: Duration::from_secs(60),
        }
    }
}

pub(super) fn spawn(
    mut command: Command,
    workdir: PathBuf,
    prompt: String,
    resume: Option<String>,
    timeouts: Timeouts,
    stopping: Arc<AtomicBool>,
    read_only: bool,
) -> Result<(ClientHandle, async_channel::Receiver<ClientEvent>), String> {
    if stopping.load(Ordering::Acquire) {
        return Err(crate::tr::codex::TASK_CANCELLED.get().into());
    }
    let runtime_executable = PathBuf::from(command.get_program())
        .canonicalize()
        .map_err(|error| crate::tr::codex::executable_not_found(&error))?;
    if runtime_executable.to_str().is_none() {
        return Err(crate::tr::codex::INVALID_EXECUTABLE_PATH.get().into());
    }
    let (wake_read, wake_write) = UnixStream::pair().map_err(|error| error.to_string())?;
    wake_read
        .set_nonblocking(true)
        .map_err(|error| error.to_string())?;
    wake_write
        .set_nonblocking(true)
        .map_err(|error| error.to_string())?;
    command.current_dir(&workdir);
    let mut child =
        spawn_piped(command).map_err(|error| crate::tr::codex::server_start_failed(&error))?;
    let stdin = child.stdin.take().expect("piped stdin");
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    if let Err(error) = nonblocking(stdin.as_raw_fd())
        .and_then(|_| nonblocking(stdout.as_raw_fd()))
        .and_then(|_| nonblocking(stderr.as_raw_fd()))
    {
        shutdown(&mut child);
        return Err(error.to_string());
    }
    let (controls, commands) = mpsc::sync_channel(64);
    let (events, receiver) = async_channel::bounded(EVENT_CAPACITY);
    let done = Arc::new(AtomicBool::new(false));
    let worker_stop = stopping.clone();
    let worker_done = done.clone();
    let worker_events = events.clone();
    // Keeping ownership in an Option lets the caller reap the child if thread creation fails.
    let startup = Arc::new(Mutex::new(Some((child, stdin, stdout, stderr))));
    let worker_startup = startup.clone();
    let worker = thread::Builder::new()
        .name("rove-codex".into())
        .spawn(move || {
            let (child, stdin, stdout, stderr) = worker_startup
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .take()
                .expect("worker owns process");
            let mut io = Worker {
                child,
                stdin,
                stdout,
                stderr,
                wake: wake_read,
                commands,
                stopping: worker_stop,
                protocol: Protocol::new(
                    workdir,
                    runtime_executable,
                    prompt,
                    resume,
                    worker_events,
                    timeouts.request,
                    read_only,
                ),
                stdout_lines: Lines::new(MAX_LINE),
                stderr_lines: Lines::new(64 * 1024),
                writes: VecDeque::new(),
                write_offset: 0,
                stdout_closed: false,
                stderr_closed: false,
            };
            let result = io.run();
            if let Err(error) = result {
                let _ = events.try_send(ClientEvent::Error(error));
            }
            let status = shutdown(&mut io.child);
            let _ = events.try_send(ClientEvent::Exited(status));
            worker_done.store(true, Ordering::Release);
        });
    let worker = match worker {
        Ok(worker) => worker,
        Err(error) => {
            if let Some((mut child, ..)) = startup
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .take()
            {
                shutdown(&mut child);
            }
            return Err(error.to_string());
        }
    };
    Ok((
        ClientHandle {
            controls,
            wake: Arc::new(wake_write),
            stopping,
            done,
            worker: Mutex::new(Some(worker)),
        },
        receiver,
    ))
}

struct Worker {
    child: Child,
    stdin: ChildStdin,
    stdout: ChildStdout,
    stderr: ChildStderr,
    wake: UnixStream,
    commands: mpsc::Receiver<Control>,
    stopping: Arc<AtomicBool>,
    protocol: Protocol,
    stdout_lines: Lines,
    stderr_lines: Lines,
    writes: VecDeque<Vec<u8>>,
    write_offset: usize,
    stdout_closed: bool,
    stderr_closed: bool,
}

impl Worker {
    fn run(&mut self) -> Result<(), String> {
        self.protocol.begin()?;
        loop {
            if self.stopping.load(Ordering::Acquire) {
                return Ok(());
            }
            while let Ok(command) = self.commands.try_recv() {
                self.protocol.control(command)?;
            }
            self.protocol.check_timeout()?;
            while let Some(bytes) = self.protocol.outgoing() {
                if self.writes.len() >= 64 {
                    return Err(crate::tr::codex::SERVER_INPUT_BLOCKED.get().into());
                }
                self.writes.push_back(bytes);
            }
            if let Some(status) = self.child.try_wait().map_err(|error| error.to_string())? {
                self.read_stdout()?;
                self.read_stderr()?;
                self.stdout_lines.finish()?;
                return if status.success() {
                    Ok(())
                } else {
                    Err(crate::tr::codex::server_exited(&status))
                };
            }
            if self.stdout_closed {
                self.stdout_lines.finish()?;
                return Err(crate::tr::codex::SERVER_OUTPUT_CLOSED.get().into());
            }
            let timeout = self.protocol.deadline().map_or(1000, |deadline| {
                deadline
                    .saturating_duration_since(Instant::now())
                    .as_millis()
                    .min(1000) as i32
            });
            let mut descriptors = [
                libc::pollfd {
                    fd: self.stdout.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: if self.stderr_closed {
                        -1
                    } else {
                        self.stderr.as_raw_fd()
                    },
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: self.stdin.as_raw_fd(),
                    events: if self.writes.is_empty() {
                        0
                    } else {
                        libc::POLLOUT
                    },
                    revents: 0,
                },
                libc::pollfd {
                    fd: self.wake.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            // Every fd is owned by this worker for the lifetime of the poll call.
            let result =
                unsafe { libc::poll(descriptors.as_mut_ptr(), descriptors.len() as _, timeout) };
            if result < 0 {
                if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(io::Error::last_os_error().to_string());
            }
            if descriptors[3].revents != 0 {
                let mut buffer = [0; 128];
                while self.wake.read(&mut buffer).is_ok_and(|count| count > 0) {}
            }
            if descriptors[0].revents != 0 {
                self.read_stdout()?;
            }
            if descriptors[1].revents != 0 {
                self.read_stderr()?;
            }
            if descriptors[2].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                return Err(crate::tr::codex::SERVER_INPUT_CLOSED.get().into());
            }
            if descriptors[2].revents & libc::POLLOUT != 0 {
                self.write_pending()?;
            }
        }
    }

    fn write_pending(&mut self) -> Result<(), String> {
        let Some(front) = self.writes.front() else {
            return Ok(());
        };
        match self.stdin.write(&front[self.write_offset..]) {
            Ok(0) => Err(crate::tr::codex::SERVER_INPUT_STOPPED.get().into()),
            Ok(count) => {
                self.write_offset += count;
                if self.write_offset == front.len() {
                    self.writes.pop_front();
                    self.write_offset = 0;
                }
                Ok(())
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                Ok(())
            }
            Err(error) => Err(error.to_string()),
        }
    }

    fn read_stdout(&mut self) -> Result<(), String> {
        let mut buffer = [0; 16 * 1024];
        for _ in 0..32 {
            match self.stdout.read(&mut buffer) {
                Ok(0) => {
                    self.stdout_closed = true;
                    break;
                }
                Ok(count) => {
                    for line in self.stdout_lines.push(&buffer[..count])? {
                        if line.iter().all(u8::is_ascii_whitespace) {
                            continue;
                        }
                        let message: Value = serde_json::from_slice(&line)
                            .map_err(|error| crate::tr::codex::invalid_json(&error))?;
                        self.protocol.receive(message)?;
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error.to_string()),
            }
        }
        Ok(())
    }

    fn read_stderr(&mut self) -> Result<(), String> {
        let mut buffer = [0; 4096];
        for _ in 0..16 {
            match self.stderr.read(&mut buffer) {
                Ok(0) => {
                    self.stderr_closed = true;
                    let tail = std::mem::take(&mut self.stderr_lines.buffer);
                    if !tail.is_empty() {
                        self.diagnostic(&tail)?;
                    }
                    break;
                }
                Ok(count) => {
                    for line in self.stderr_lines.push(&buffer[..count])? {
                        self.diagnostic(&line)?;
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error.to_string()),
            }
        }
        Ok(())
    }

    fn diagnostic(&mut self, bytes: &[u8]) -> Result<(), String> {
        let text = plain_diagnostic(bytes);
        // Debug reasoning streams and credential-bearing diagnostics never become UI events.
        let lower = text.to_ascii_lowercase();
        if [
            "reasoning",
            "authorization:",
            "api_key=",
            "access_token=",
            "refresh_token=",
        ]
        .iter()
        .any(|needle| lower.contains(needle))
        {
            return Ok(());
        }
        self.protocol
            .event(ClientEvent::Diagnostic(bounded(text.trim(), 4096)))
    }
}

struct DiagnosticText(String);

impl alacritty_terminal::vte::Perform for DiagnosticText {
    fn print(&mut self, character: char) {
        self.0.push(character);
    }

    fn execute(&mut self, byte: u8) {
        if matches!(byte, b'\n' | b'\t') {
            self.0.push(char::from(byte));
        }
    }
}

pub(super) fn plain_diagnostic(bytes: &[u8]) -> String {
    let mut text = DiagnosticText(String::with_capacity(bytes.len()));
    let mut parser = alacritty_terminal::vte::Parser::new();
    parser.advance(&mut text, bytes);
    text.0
}

pub(super) struct Lines {
    buffer: Vec<u8>,
    limit: usize,
}
impl Lines {
    pub fn new(limit: usize) -> Self {
        Self {
            buffer: Vec::new(),
            limit,
        }
    }
    pub fn push(&mut self, bytes: &[u8]) -> Result<Vec<Vec<u8>>, String> {
        let mut lines = Vec::new();
        for fragment in bytes.split_inclusive(|byte| *byte == b'\n') {
            if self.buffer.len() + fragment.len() > self.limit {
                return Err(crate::tr::codex::RESPONSE_LINE_TOO_LONG.get().into());
            }
            self.buffer.extend_from_slice(fragment);
            if fragment.last() == Some(&b'\n') {
                lines.push(std::mem::take(&mut self.buffer));
            }
        }
        Ok(lines)
    }
    pub fn finish(&self) -> Result<(), String> {
        if self.buffer.iter().all(u8::is_ascii_whitespace) {
            Ok(())
        } else {
            Err(crate::tr::codex::TRUNCATED_RESPONSE.get().into())
        }
    }
}

fn shutdown(child: &mut Child) -> Option<i32> {
    if let Ok(Some(status)) = child.try_wait() {
        return status.code();
    }
    let pid = child.id() as i32;
    crate::platform::process::terminate_descendants(pid);
    // This group was created exclusively for this app-server process.
    signal_group(pid, libc::SIGTERM);
    let deadline = Instant::now() + Duration::from_millis(150);
    while Instant::now() < deadline {
        if let Ok(Some(status)) = child.try_wait() {
            return status.code();
        }
        thread::sleep(Duration::from_millis(5));
    }
    signal_group(pid, libc::SIGKILL);
    let _ = child.kill();
    child.wait().ok().and_then(|status| status.code())
}
