use super::protocol::Stream;
use super::*;
use crate::platform::unix::{nonblocking, signal_group, spawn_piped};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::process::Child;
use std::thread;
use std::time::{Duration, Instant};

const POLL_INTERVAL_MS: i32 = 80;
const FINAL_WAIT: Duration = Duration::from_secs(8);
const STARTUP_WAIT: Duration = Duration::from_secs(120);

pub(super) struct Out {
    pub sender: async_channel::Sender<ClientEvent>,
    pub cancel: Arc<AtomicBool>,
}
impl Out {
    fn stopped(&self) -> bool {
        self.cancel.load(Ordering::Acquire) || self.sender.is_closed()
    }
    // Backpressure must also be interruptible. The view can close while the
    // producer is blocked on a large result or a slow consumer.
    pub fn emit(&self, mut event: ClientEvent) -> Result<(), String> {
        while !self.stopped() {
            match self.sender.try_send(event) {
                Ok(()) => return Ok(()),
                Err(async_channel::TrySendError::Closed(_)) => break,
                Err(async_channel::TrySendError::Full(e)) => {
                    event = e;
                    thread::sleep(Duration::from_millis(5));
                }
            }
        }
        Err(tr::claude::TASK_CANCELLED.get().into())
    }
}

// Created in its own process group. Keep ownership of the child until the
// output streams are closed, including all early return and panic paths.
struct Group {
    child: Child,
    reaped: bool,
}
impl Drop for Group {
    fn drop(&mut self) {
        if self.reaped {
            return;
        }
        let pid = self.child.id() as i32;
        // This PID is still reserved by the unreaped child. Signal only
        // the private group created below, never the application's group.
        if pid > 1 {
            signal_group(pid, libc::SIGTERM);
            thread::sleep(Duration::from_millis(90));
            signal_group(pid, libc::SIGKILL);
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub(super) fn start(
    command: Command,
    workdir: PathBuf,
    prompt: String,
    resume: Option<String>,
    cancel: Arc<AtomicBool>,
) -> Started {
    let mut group = Group {
        child: spawn_piped(command).map_err(|error| tr::claude::launch_failed(&error))?,
        reaped: false,
    };
    let (sender, receiver) = async_channel::bounded(96);
    let output = Out {
        sender,
        cancel: cancel.clone(),
    };
    let worker = thread::Builder::new()
        .name("rove-claude".into())
        .spawn(move || {
            let mut stream = Stream::new(workdir, resume);
            let result = drive(&mut group, &output, &mut stream, prompt.as_bytes());
            let code = result.as_ref().ok().copied();
            drop(group);
            if output.stopped() {
                let _ = output.sender.try_send(ClientEvent::TurnCompleted {
                    turn_id: "claude".into(),
                    status: "interrupted".into(),
                    error: None,
                });
            } else if let Err(error) = result {
                let _ = output.emit(ClientEvent::Error(error));
            } else {
                let _ = output.emit(ClientEvent::TurnCompleted {
                    turn_id: "claude".into(),
                    status: "completed".into(),
                    error: None,
                });
            }
            let _ = output.sender.try_send(ClientEvent::Exited(code));
        })
        .map_err(|e| e.to_string())?;
    Ok((
        ClaudeHandle {
            worker: Mutex::new(Some(worker)),
            cancel,
        },
        receiver,
    ))
}

fn read_pipe(
    reader: &mut impl Read,
    mut input: impl FnMut(&[u8]) -> Result<(), String>,
) -> Result<bool, String> {
    let mut bytes = [0u8; 16384];
    for _ in 0..8 {
        match reader.read(&mut bytes) {
            Ok(0) => return Ok(true),
            Ok(n) => input(&bytes[..n])?,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(false)
}

fn drive(
    group: &mut Group,
    out: &Out,
    stream: &mut Stream,
    mut prompt: &[u8],
) -> Result<i32, String> {
    let mut stdin = group.child.stdin.take();
    let mut stdout = group.child.stdout.take().unwrap();
    let mut stderr = group.child.stderr.take().unwrap();
    let mut output_fd = stdout.as_raw_fd();
    let mut error_fd = stderr.as_raw_fd();
    for fd in [stdin.as_ref().unwrap().as_raw_fd(), output_fd, error_fd] {
        nonblocking(fd).map_err(|error| error.to_string())?;
    }
    let mut diagnostics = Vec::new();
    let started = Instant::now();
    let mut finishing = None;
    loop {
        if out.stopped() {
            return Err(String::new());
        }
        if output_fd < 0
            && error_fd < 0
            && let Some(status) = group.child.try_wait().map_err(|e| e.to_string())?
        {
            group.reaped = true;
            if !status.success() && stream.result.is_none() {
                return Err(exit_problem(&diagnostics));
            }
            stream.finish(out)?;
            if !status.success() {
                return Err(exit_problem(&diagnostics));
            }
            return Ok(0);
        }
        if stream.result.is_some() || output_fd < 0 {
            if finishing.get_or_insert_with(Instant::now).elapsed() >= FINAL_WAIT {
                return Err(tr::claude::EXIT_TIMEOUT.get().into());
            }
        } else if !stream.ready && started.elapsed() > STARTUP_WAIT {
            return Err(tr::claude::SESSION_START_FAILED.get().into());
        }
        let mut fds = [
            libc::pollfd {
                fd: output_fd,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: error_fd,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: stdin.as_ref().map_or(-1, AsRawFd::as_raw_fd),
                events: libc::POLLOUT,
                revents: 0,
            },
        ];
        // SAFETY: all poll descriptors are owned above or -1 (ignored).
        if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, POLL_INTERVAL_MS) } < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e.to_string());
        }
        if fds[1].revents != 0
            && read_pipe(&mut stderr, |data| {
                let n = data.len().min(16384 - diagnostics.len());
                diagnostics.extend_from_slice(&data[..n]);
                Ok(())
            })?
        {
            error_fd = -1;
        }
        if fds[0].revents != 0 && read_pipe(&mut stdout, |data| stream.feed(data, out))? {
            output_fd = -1;
            stream.end_input(out)?;
        }
        if fds[2].revents != 0
            && let Some(writer) = &mut stdin
        {
            match writer.write(prompt) {
                Ok(0) => stdin = None,
                Ok(n) => {
                    prompt = &prompt[n..];
                    if prompt.is_empty() {
                        stdin = None;
                    }
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                    ) => {}
                Err(e) if e.kind() == io::ErrorKind::BrokenPipe => stdin = None,
                Err(e) => return Err(e.to_string()),
            }
        }
    }
}

fn exit_problem(bytes: &[u8]) -> String {
    // Do not forward arbitrary stderr to task history, which could contain
    // authentication diagnostics, startup settings, or terminal escapes.
    let text = String::from_utf8_lossy(bytes).to_lowercase();
    if text.contains("unknown option")
        || text.contains("unrecognized option")
        || text.contains("--restricted")
        || text.contains("--safe-mode")
    {
        tr::claude::RESTRICTED_MODE_REQUIRED.get().into()
    } else if [
        "login",
        "sign in",
        "not logged",
        "authenticate",
        "authentication",
        "api key",
        "api_key",
        "unauthorized",
    ]
    .iter()
    .any(|needle| text.contains(needle))
    {
        tr::claude::SIGN_IN_REQUIRED.get().into()
    } else {
        tr::claude::UNSUCCESSFUL_EXIT.get().into()
    }
}
