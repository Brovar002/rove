//! Noninteractive, one-shot commands for Rove's command line.
//!
//! Exit and cancellation stop the job's process group. A descendant that
//! leaves the group can keep a pipe open, so output draining has a deadline.
//! Interactive programs require a PTY-backed terminal session.

use crate::platform::unix::{has_exited, nonblocking, signal_group};
use std::collections::VecDeque;
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

pub const OUTPUT_LIMIT: usize = 512 * 1024;
const TRUNCATION_NOTICE: crate::i18n::Message = crate::tr::shell::TRUNCATION_NOTICE;
const BUFFER_LIMIT: usize = {
    let [en, ru] = TRUNCATION_NOTICE.variants();
    OUTPUT_LIMIT
        - if en.len() > ru.len() {
            en.len()
        } else {
            ru.len()
        }
};
const POLL_INTERVAL: Duration = Duration::from_millis(20);
const DRAIN_GRACE: Duration = Duration::from_millis(250);

pub struct ShellSnapshot {
    pub output: String,
    pub finished: bool,
    /// Conventional shell status, including 128 + signal for a killed process.
    pub exit_code: Option<i32>,
}

pub struct ShellJob {
    state: Arc<Mutex<JobState>>,
}

struct JobState {
    child: Child,
    running: bool,
    finished: bool,
    exit_code: Option<i32>,
    output: VecDeque<u8>,
    truncated: bool,
}

impl ShellJob {
    pub fn spawn(command: &str, directory: &Path) -> io::Result<Self> {
        Self::spawn_process(crate::platform::process::shell_command(command, directory))
    }

    pub(crate) fn spawn_process(mut process: Command) -> io::Result<Self> {
        let mut child = process
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .spawn()?;
        let stdout = child
            .stdout
            .take()
            .expect("stdout was configured as a pipe");
        let stderr = child
            .stderr
            .take()
            .expect("stderr was configured as a pipe");
        if let Err(error) =
            nonblocking(stdout.as_raw_fd()).and_then(|_| nonblocking(stderr.as_raw_fd()))
        {
            kill_group(child.id());
            let _ = child.wait();
            return Err(error);
        }

        let state = Arc::new(Mutex::new(JobState {
            child,
            running: true,
            finished: false,
            exit_code: None,
            output: VecDeque::new(),
            truncated: false,
        }));
        let worker_state = Arc::clone(&state);
        let worker = thread::Builder::new()
            .name("rove-command".into())
            .spawn(move || {
                supervise(
                    worker_state,
                    PipeReader::new(stdout),
                    PipeReader::new(stderr),
                )
            });
        if let Err(error) = worker {
            let mut state = lock(&state);
            kill_group(state.child.id());
            let _ = state.child.wait();
            state.running = false;
            return Err(error);
        }
        Ok(Self { state })
    }

    pub fn snapshot(&self) -> ShellSnapshot {
        let state = lock(&self.state);
        let bytes: Vec<u8> = state.output.iter().copied().collect();
        let mut output = String::with_capacity(bytes.len() + TRUNCATION_NOTICE.get().len());
        if state.truncated {
            output.push_str(TRUNCATION_NOTICE.get());
        }
        output.push_str(&String::from_utf8_lossy(&bytes));
        ShellSnapshot {
            output,
            finished: state.finished,
            exit_code: state.exit_code,
        }
    }

    pub fn cancel(&self) {
        let state = lock(&self.state);
        if state.running {
            // The supervisor reaps under this same lock. While running is true,
            // the child PID belongs to us even when it is already a zombie.
            kill_group(state.child.id());
        }
    }
}

impl Drop for ShellJob {
    fn drop(&mut self) {
        self.cancel();
    }
}

impl JobState {
    fn append(&mut self, text: &str) {
        if text.len() >= BUFFER_LIMIT {
            let mut start = text.len() - BUFFER_LIMIT;
            while !text.is_char_boundary(start) {
                start += 1;
            }
            self.output.clear();
            self.output.extend(text[start..].bytes());
            self.truncated = true;
            return;
        }

        let excess = (self.output.len() + text.len()).saturating_sub(BUFFER_LIMIT);
        if excess > 0 {
            self.output.drain(..excess);
            while self.output.front().is_some_and(|byte| byte & 0xc0 == 0x80) {
                self.output.pop_front();
            }
            self.truncated = true;
        }
        self.output.extend(text.bytes());
    }

    fn record_exit(&mut self, result: io::Result<Option<std::process::ExitStatus>>) {
        match result {
            Ok(Some(status)) => {
                self.exit_code = status
                    .code()
                    .or_else(|| status.signal().map(|signal| 128 + signal));
                self.running = false;
            }
            Ok(None) => {}
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => {
                self.append(&crate::tr::shell::status_read_failed(&error));
                self.running = false;
            }
        }
    }
}

fn supervise<O: Read + AsRawFd, E: Read + AsRawFd>(
    shared: Arc<Mutex<JobState>>,
    mut stdout: PipeReader<O>,
    mut stderr: PipeReader<E>,
) {
    let mut exited_at = None;
    let mut use_try_wait = false;
    loop {
        stdout.drain(&shared);
        stderr.drain(&shared);

        let running = {
            let mut state = lock(&shared);
            if state.running {
                let ready = if use_try_wait {
                    true
                } else {
                    match has_exited(state.child.id()) {
                        Ok(ready) => ready,
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => false,
                        Err(error) if error.raw_os_error() == Some(libc::ECHILD) => {
                            // Another reaper has already released the PID. Do not signal it.
                            state.running = false;
                            state.append(crate::tr::shell::STATUS_UNAVAILABLE.get());
                            false
                        }
                        Err(error) => {
                            state.append(&crate::tr::shell::monitor_failed(&error));
                            kill_group(state.child.id());
                            use_try_wait = true;
                            true
                        }
                    }
                };
                if ready {
                    // WNOWAIT left the exited leader unreaped, so its process
                    // group cannot have been reused while we clean up children.
                    if !use_try_wait {
                        kill_group(state.child.id());
                    }
                    let result = state.child.try_wait();
                    state.record_exit(result);
                }
            }
            state.running
        };

        if !running {
            let exited_at = exited_at.get_or_insert_with(Instant::now);
            if (stdout.closed() && stderr.closed()) || exited_at.elapsed() >= DRAIN_GRACE {
                // A descendant can deliberately escape the process group. A
                // bounded drain prevents it from holding this job open forever.
                stdout.finish(&shared);
                stderr.finish(&shared);
                lock(&shared).finished = true;
                return;
            }
        }

        let mut descriptors = [
            libc::pollfd {
                fd: stdout.fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: stderr.fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: descriptors contains two initialized, exclusively owned pipe
        // descriptors, or -1 for a closed pipe. poll does not retain the pointer.
        let result = unsafe {
            libc::poll(
                descriptors.as_mut_ptr(),
                descriptors.len() as libc::nfds_t,
                POLL_INTERVAL.as_millis() as libc::c_int,
            )
        };
        if result < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
            thread::sleep(POLL_INTERVAL);
        }
    }
}

fn lock(state: &Mutex<JobState>) -> MutexGuard<'_, JobState> {
    state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn kill_group(pid: u32) {
    // All callers still own the unreaped child and hold the reaping lock
    // when it is shared. process_group(0) made its PID the group ID.
    signal_group(pid as libc::pid_t, libc::SIGKILL);
}

struct PipeReader<R> {
    pipe: Option<R>,
    decoder: OutputDecoder,
}

impl<R: Read + AsRawFd> PipeReader<R> {
    fn new(pipe: R) -> Self {
        Self {
            pipe: Some(pipe),
            decoder: OutputDecoder::default(),
        }
    }

    fn closed(&self) -> bool {
        self.pipe.is_none()
    }

    fn fd(&self) -> libc::c_int {
        self.pipe.as_ref().map(AsRawFd::as_raw_fd).unwrap_or(-1)
    }

    fn drain(&mut self, state: &Mutex<JobState>) {
        let mut buffer = [0; 8192];
        // Bound each pass so an endless stdout producer cannot starve stderr,
        // cancellation, or process-exit handling.
        for _ in 0..8 {
            let Some(pipe) = &mut self.pipe else { return };
            match pipe.read(&mut buffer) {
                Ok(0) => {
                    self.finish(state);
                    return;
                }
                Ok(count) => lock(state).append(&self.decoder.decode(&buffer[..count])),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => {
                    lock(state).append(&crate::tr::shell::output_read_failed(&error));
                    self.finish(state);
                    return;
                }
            }
        }
    }

    fn finish(&mut self, state: &Mutex<JobState>) {
        if self.pipe.take().is_some() {
            lock(state).append(&self.decoder.finish());
        }
    }
}

#[derive(Default)]
struct OutputDecoder {
    pending: Vec<u8>,
    escape: EscapeState,
    previous_cr: bool,
}

#[derive(Clone, Copy, Default)]
enum EscapeState {
    #[default]
    Text,
    Escape,
    Intermediate,
    Csi,
    String {
        osc: bool,
    },
    StringEscape {
        osc: bool,
    },
}

impl OutputDecoder {
    fn decode(&mut self, bytes: &[u8]) -> String {
        for &byte in bytes {
            match self.escape {
                EscapeState::Text => match byte {
                    0x1b => self.escape = EscapeState::Escape,
                    b'\r' => {
                        self.pending.push(b'\n');
                        self.previous_cr = true;
                    }
                    b'\n' => {
                        if !self.previous_cr {
                            self.pending.push(b'\n');
                        }
                        self.previous_cr = false;
                    }
                    b'\t' | 0x20..=0x7e | 0x80..=0xff => {
                        self.pending.push(byte);
                        self.previous_cr = false;
                    }
                    _ => self.previous_cr = false,
                },
                EscapeState::Escape => {
                    self.escape = match byte {
                        b'[' => EscapeState::Csi,
                        b']' => EscapeState::String { osc: true },
                        b'P' | b'X' | b'^' | b'_' => EscapeState::String { osc: false },
                        0x20..=0x2f => EscapeState::Intermediate,
                        0x1b => EscapeState::Escape,
                        _ => EscapeState::Text,
                    };
                }
                EscapeState::Intermediate => {
                    if (0x30..=0x7e).contains(&byte) {
                        self.escape = EscapeState::Text;
                    }
                }
                EscapeState::Csi => {
                    if (0x40..=0x7e).contains(&byte) {
                        self.escape = EscapeState::Text;
                    }
                }
                EscapeState::String { osc } => match byte {
                    0x07 if osc => self.escape = EscapeState::Text,
                    0x1b => self.escape = EscapeState::StringEscape { osc },
                    _ => {}
                },
                EscapeState::StringEscape { osc } => {
                    self.escape = if byte == b'\\' || (osc && byte == 0x07) {
                        EscapeState::Text
                    } else {
                        EscapeState::String { osc }
                    };
                }
            }
        }

        let mut output = String::with_capacity(self.pending.len());
        let mut consumed = 0;
        while consumed < self.pending.len() {
            match std::str::from_utf8(&self.pending[consumed..]) {
                Ok(text) => {
                    output.push_str(text);
                    consumed = self.pending.len();
                }
                Err(error) => {
                    let valid_end = consumed + error.valid_up_to();
                    output.push_str(&String::from_utf8_lossy(&self.pending[consumed..valid_end]));
                    consumed = valid_end;
                    match error.error_len() {
                        Some(invalid) => {
                            output.push('\u{fffd}');
                            consumed += invalid;
                        }
                        None => break,
                    }
                }
            }
        }
        self.pending.drain(..consumed);
        output
    }

    fn finish(&mut self) -> String {
        let remaining = String::from_utf8_lossy(&self.pending).into_owned();
        self.pending.clear();
        remaining
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn completed(job: &ShellJob) -> ShellSnapshot {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let snapshot = job.snapshot();
            if snapshot.finished {
                return snapshot;
            }
            assert!(Instant::now() < deadline, "command did not finish in time");
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn captures_both_streams_utf8_ansi_and_exit_status() {
        let directory = std::env::temp_dir();
        let job = ShellJob::spawn(
            "printf '\\033['; /bin/sleep 0.03; printf '31m\\320'; /bin/sleep 0.03; printf '\\277\\033[0m\\n'; printf 'ошибка\\n' >&2; exit 7",
            &directory,
        ).unwrap();
        let result = completed(&job);
        assert!(result.output.contains("п\n"), "{}", result.output);
        assert!(result.output.contains("ошибка\n"));
        assert!(!result.output.contains('\u{1b}'));
        assert!(!result.output.contains('\u{fffd}'));
        assert_eq!(result.exit_code, Some(7));
    }

    #[test]
    fn retains_bounded_utf8_output_tail() {
        let job = ShellJob::spawn(
            "printf '%600000s' ''; printf 'конец🦀\\n'",
            &std::env::temp_dir(),
        )
        .unwrap();
        let result = completed(&job);
        assert!(result.output.len() <= OUTPUT_LIMIT);
        assert!(result.output.starts_with(TRUNCATION_NOTICE.get()));
        assert!(result.output.ends_with("конец🦀\n"));
        assert_eq!(result.exit_code, Some(0));
    }

    #[test]
    fn cancels_process_group_and_closes_inherited_pipes() {
        let job = ShellJob::spawn("/bin/sleep 30 & wait", &std::env::temp_dir()).unwrap();
        job.cancel();
        let result = completed(&job);
        assert_eq!(result.exit_code, Some(128 + libc::SIGKILL));

        // Even a naturally exited shell must not leave the output pipe open for
        // the lifetime of a background child.
        let job = ShellJob::spawn("/bin/sleep 30 & exit 0", &std::env::temp_dir()).unwrap();
        assert_eq!(completed(&job).exit_code, Some(0));
    }
}
