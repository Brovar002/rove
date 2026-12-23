use super::TerminalExit;
use crate::platform::{process, unix};
use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::term::{Config, Osc52, Term};
use alacritty_terminal::vte::ansi::{Processor, Rgb};
use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::Instant;

pub(super) const BACKGROUND: u32 = 0x151b21;
pub(super) const FOREGROUND: u32 = 0xd6e0e8;
pub(super) const HISTORY_LINES: usize = 5_000;

pub(super) fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(|error| error.into_inner())
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Size {
    pub rows: u16,
    pub columns: u16,
}

impl Default for Size {
    fn default() -> Self {
        Self {
            rows: 24,
            columns: 80,
        }
    }
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.rows as usize
    }
    fn screen_lines(&self) -> usize {
        self.rows as usize
    }
    fn columns(&self) -> usize {
        self.columns as usize
    }
}

impl Size {
    fn pty(self) -> PtySize {
        PtySize {
            rows: self.rows,
            cols: self.columns,
            pixel_width: 0,
            pixel_height: 0,
        }
    }
}

#[derive(Default)]
pub(super) struct Updates {
    pub title: Option<String>,
    pub exited: Option<TerminalExit>,
    pub error: Option<String>,
}

#[derive(Clone)]
struct Notifications {
    state: Arc<Mutex<Updates>>,
    wake: async_channel::Sender<()>,
}

impl Notifications {
    fn redraw(&self) {
        let _ = self.wake.try_send(());
    }
    fn error(&self, error: impl ToString) {
        lock(&self.state).error = Some(error.to_string());
        self.redraw();
    }
}

enum Control {
    Input(Vec<u8>),
    Resize(Size),
    Exited,
    Stop,
}

// One byte budget covers all producers, including terminal protocol replies.
// Stop and resize never queue behind clipboard data.
pub(super) const INPUT_LIMIT: usize = 1024 * 1024;

#[derive(Default)]
struct Controls {
    pending: VecDeque<u8>,
    resize: Option<Size>,
    exited: bool,
    stop: bool,
}

impl Controls {
    fn submit(&mut self, command: Control) -> bool {
        match command {
            Control::Input(bytes) => {
                if self.stop || self.exited || bytes.len() > INPUT_LIMIT - self.pending.len() {
                    return false;
                }
                self.pending.extend(bytes);
            }
            Control::Resize(size) => self.resize = Some(size),
            Control::Exited => {
                self.exited = true;
                self.pending.clear();
            }
            Control::Stop => {
                self.stop = true;
                self.pending.clear();
            }
        }
        true
    }

    fn write_to(&mut self, writer: &mut dyn Write) -> io::Result<()> {
        let (bytes, _) = self.pending.as_slices();
        if bytes.is_empty() || self.stop || self.exited {
            return Ok(());
        }
        // The PTY is nonblocking. Bound each turn so a large paste cannot
        // monopolize the queue mutex or the worker.
        let count = writer.write(&bytes[..bytes.len().min(16 * 1024)])?;
        if count == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        self.pending.drain(..count);
        Ok(())
    }
}

#[derive(Clone)]
struct Controller {
    controls: Arc<Mutex<Controls>>,
    wake: Arc<UnixStream>,
}

impl Controller {
    fn send(&self, message: Control) -> bool {
        if !lock(&self.controls).submit(message) {
            return false;
        }
        let mut socket = &*self.wake;
        // A full wake socket already guarantees that poll will return.
        while let Err(e) = socket.write(&[1]) {
            if e.kind() != io::ErrorKind::Interrupted {
                break;
            }
        }
        true
    }
}

#[derive(Clone)]
pub(super) struct Proxy {
    controller: Controller,
    notifications: Notifications,
    dimensions: Arc<Mutex<Size>>,
}

impl EventListener for Proxy {
    fn send_event(&self, event: Event) {
        match event {
            Event::PtyWrite(text) => {
                self.controller.send(Control::Input(text.into_bytes()));
            }
            Event::Title(title) => {
                lock(&self.notifications.state).title = Some(
                    title
                        .chars()
                        .filter(|character| !character.is_control())
                        .take(200)
                        .collect(),
                );
                self.notifications.redraw();
            }
            Event::ResetTitle => {
                lock(&self.notifications.state).title = Some(String::new());
                self.notifications.redraw();
            }
            Event::ColorRequest(index, format) => {
                self.controller
                    .send(Control::Input(format(palette(index)).into_bytes()));
            }
            Event::TextAreaSizeRequest(format) => {
                let size = *lock(&self.dimensions);
                self.controller.send(Control::Input(
                    format(WindowSize {
                        num_lines: size.rows,
                        num_cols: size.columns,
                        cell_width: 7,
                        cell_height: 18,
                    })
                    .into_bytes(),
                ));
            }
            Event::Wakeup | Event::CursorBlinkingChange => self.notifications.redraw(),
            _ => {}
        }
    }
}

pub(super) struct Session {
    pub term: Arc<Mutex<Term<Proxy>>>,
    pub updates: Arc<Mutex<Updates>>,
    controller: Controller,
    worker: Option<JoinHandle<()>>,
    waiter: Option<JoinHandle<()>>,
    pub alive: Arc<AtomicBool>,
}

impl Session {
    pub fn spawn(command: CommandBuilder) -> Result<(Self, async_channel::Receiver<()>), String> {
        let size = Size::default();
        let pair = native_pty_system()
            .openpty(size.pty())
            .map_err(|error| error.to_string())?;
        let fd = pair
            .master
            .as_raw_fd()
            .ok_or(crate::tr::terminal::PTY_DESCRIPTOR_UNAVAILABLE.get())?;
        unix::nonblocking(fd).map_err(|error| error.to_string())?;
        let reader = pair
            .master
            .try_clone_reader()
            .map_err(|error| error.to_string())?;
        let writer = pair
            .master
            .take_writer()
            .map_err(|error| error.to_string())?;
        let (wake_read, wake_write) = UnixStream::pair().map_err(|error| error.to_string())?;
        wake_read
            .set_nonblocking(true)
            .map_err(|error| error.to_string())?;
        wake_write
            .set_nonblocking(true)
            .map_err(|error| error.to_string())?;
        let controls = Arc::new(Mutex::new(Controls::default()));
        let controller = Controller {
            controls: controls.clone(),
            wake: Arc::new(wake_write),
        };
        let (wake, updates_receiver) = async_channel::bounded(1);
        let updates = Arc::new(Mutex::new(Updates::default()));
        let notifications = Notifications {
            state: updates.clone(),
            wake,
        };
        let dimensions = Arc::new(Mutex::new(size));
        let proxy = Proxy {
            controller: controller.clone(),
            notifications: notifications.clone(),
            dimensions: dimensions.clone(),
        };
        let term = Arc::new(Mutex::new(Term::new(
            Config {
                scrolling_history: HISTORY_LINES,
                kitty_keyboard: false,
                osc52: Osc52::Disabled,
                ..Config::default()
            },
            &size,
            proxy,
        )));
        let child = pair
            .slave
            .spawn_command(command)
            .map_err(|error| error.to_string())?;
        drop(pair.slave);
        let process_id = child.process_id();
        let killer = child.clone_killer();
        let child = Arc::new(Mutex::new(child));
        let alive = Arc::new(AtomicBool::new(true));
        let worker_term = term.clone();
        let worker_alive = alive.clone();
        let worker_notifications = notifications.clone();
        let worker = thread::Builder::new()
            .name("rove-pty".into())
            .spawn(move || {
                IoWorker {
                    master: pair.master,
                    reader,
                    writer,
                    wake: wake_read,
                    controls,
                    term: worker_term,
                    notifications: worker_notifications,
                    dimensions,
                    parser: Processor::new(),
                    process_id,
                    alive: worker_alive,
                    killer,
                }
                .run();
            });
        let worker = match worker {
            Ok(worker) => worker,
            Err(error) => {
                let mut child = lock(&child);
                let _ = child.kill();
                let _ = child.wait();
                return Err(error.to_string());
            }
        };
        let waiter_child = child.clone();
        let waiter_alive = alive.clone();
        let waiter_controller = controller.clone();
        let waiter = thread::Builder::new()
            .name("rove-pty-exit".into())
            .spawn(move || {
                let result = lock(&waiter_child).wait();
                waiter_alive.store(false, Ordering::Release);
                // portable-pty synthesizes code 1 for a signal. It is not a
                // command exit code, especially when the PTY runs OpenSSH.
                lock(&notifications.state).exited = Some(match result {
                    Ok(status) if status.signal().is_some() => TerminalExit::Signal,
                    Ok(status) => TerminalExit::Code(status.exit_code()),
                    Err(_) => TerminalExit::Unavailable,
                });
                notifications.redraw();
                waiter_controller.send(Control::Exited);
            });
        let waiter = match waiter {
            Ok(waiter) => waiter,
            Err(error) => {
                controller.send(Control::Stop);
                let _ = worker.join();
                let _ = lock(&child).wait();
                return Err(error.to_string());
            }
        };
        Ok((
            Self {
                term,
                updates,
                controller,
                worker: Some(worker),
                waiter: Some(waiter),
                alive,
            },
            updates_receiver,
        ))
    }

    pub fn write(&self, bytes: Vec<u8>) -> bool {
        self.alive.load(Ordering::Acquire) && self.controller.send(Control::Input(bytes))
    }

    pub fn resize(&self, size: Size) {
        self.controller.send(Control::Resize(size));
    }

    pub fn stop(&mut self) {
        self.controller.send(Control::Stop);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        if let Some(waiter) = self.waiter.take() {
            let _ = waiter.join();
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop();
    }
}

struct IoWorker {
    master: Box<dyn MasterPty + Send>,
    reader: Box<dyn Read + Send>,
    writer: Box<dyn Write + Send>,
    wake: UnixStream,
    controls: Arc<Mutex<Controls>>,
    term: Arc<Mutex<Term<Proxy>>>,
    notifications: Notifications,
    dimensions: Arc<Mutex<Size>>,
    parser: Processor,
    process_id: Option<u32>,
    alive: Arc<AtomicBool>,
    killer: Box<dyn portable_pty::ChildKiller + Send + Sync>,
}

impl IoWorker {
    fn run(mut self) {
        let fd = self
            .master
            .as_raw_fd()
            .expect("PTY fd checked before spawn");
        loop {
            let (stop, exited, resize, writable) = {
                let mut queue = lock(&self.controls);
                (
                    queue.stop,
                    queue.exited,
                    queue.resize.take(),
                    !queue.pending.is_empty(),
                )
            };
            if stop {
                self.terminate();
                break;
            }
            if exited {
                self.read_available();
                break;
            }
            if let Some(size) = resize.filter(|size| *size != *lock(&self.dimensions)) {
                *lock(&self.dimensions) = size;
                lock(&self.term).resize(size);
                if let Err(error) = self.master.resize(size.pty()) {
                    self.notifications.error(error);
                }
                self.notifications.redraw();
            }
            let timeout = self
                .parser
                .sync_timeout()
                .sync_timeout()
                .map_or(-1, |deadline| {
                    deadline
                        .saturating_duration_since(Instant::now())
                        .as_millis()
                        .min(i32::MAX as u128) as i32
                });
            let mut descriptors = [
                libc::pollfd {
                    fd,
                    events: libc::POLLIN | if writable { libc::POLLOUT } else { 0 },
                    revents: 0,
                },
                libc::pollfd {
                    fd: self.wake.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            // Both descriptors remain owned by this worker throughout poll.
            let result =
                unsafe { libc::poll(descriptors.as_mut_ptr(), descriptors.len() as _, timeout) };
            if result < 0 {
                if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                self.notifications.error(io::Error::last_os_error());
                self.terminate();
                break;
            }
            if descriptors[1].revents != 0 {
                let mut bytes = [0; 1024];
                let _ = self.wake.read(&mut bytes);
                if lock(&self.controls).stop {
                    continue;
                }
            }
            if descriptors[0].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0
                && !self.read_available()
            {
                break;
            }
            if descriptors[0].revents & libc::POLLOUT != 0 {
                let result = lock(&self.controls).write_to(&mut *self.writer);
                match result {
                    Ok(()) => {}
                    Err(error)
                        if matches!(
                            error.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                        ) => {}
                    Err(error) => {
                        self.notifications.error(error);
                        self.terminate();
                        break;
                    }
                }
            }
            if self
                .parser
                .sync_timeout()
                .sync_timeout()
                .is_some_and(|deadline| deadline <= Instant::now())
            {
                self.parser.stop_sync(&mut *lock(&self.term));
                self.notifications.redraw();
            }
        }
        if self.alive.load(Ordering::Acquire) {
            self.terminate();
        }
        self.parser.stop_sync(&mut *lock(&self.term));
        self.notifications.redraw();
    }

    fn read_available(&mut self) -> bool {
        let mut bytes = [0; 16_384];
        // Bound each pass so a continuously printing process cannot starve input or stop.
        for _ in 0..16 {
            match self.reader.read(&mut bytes) {
                Ok(0) => return false,
                Ok(count) => {
                    self.parser.advance(&mut *lock(&self.term), &bytes[..count]);
                    self.notifications.redraw();
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return true,
                Err(error) if error.raw_os_error() == Some(libc::EIO) => return false,
                Err(error) => {
                    self.notifications.error(error);
                    return false;
                }
            }
        }
        true
    }

    fn terminate(&mut self) {
        if self.alive.load(Ordering::Acquire) {
            if let Some(pid) = self.process_id {
                process::terminate_descendants(pid as i32);
            }
            // A shell may exit while its descendants are being inspected.
            if !self.alive.load(Ordering::Acquire) {
                return;
            }
            if let Some(group) = self
                .master
                .process_group_leader()
                .filter(|group| *group > 1)
            {
                // The PTY's foreground process group belongs to this terminal session.
                unix::signal_group(group, libc::SIGKILL);
            }
            if let Some(pid) = self.process_id {
                // The cloned portable-pty killer only sends SIGHUP on Unix.
                // An interactive program may ignore it, so closing the session uses SIGKILL.
                if self.alive.load(Ordering::Acquire) {
                    unix::stop_child(pid);
                }
            } else {
                let _ = self.killer.kill();
            }
        }
    }
}

pub(super) fn palette(index: usize) -> Rgb {
    const ANSI: [u32; 16] = [
        0x1b242c, 0xd8757c, 0x9dbb91, 0xd8c48e, 0x68a9d8, 0xb69bc7, 0x78bfc7, 0xd6e0e8, 0x687a88,
        0xf2989f, 0xb7d2a7, 0xead8a9, 0x8bc4ed, 0xd2b7e5, 0x9edce1, 0xf0f5f8,
    ];
    let value = match index {
        0..=15 => ANSI[index],
        16..=231 => {
            let index = index - 16;
            let level = |value| if value == 0 { 0 } else { 55 + value * 40 };
            (level(index / 36) << 16 | level(index / 6 % 6) << 8 | level(index % 6)) as u32
        }
        232..=255 => {
            let gray = 8 + (index as u32 - 232) * 10;
            gray << 16 | gray << 8 | gray
        }
        257 => crate::theme::value(BACKGROUND),
        258 => crate::theme::value(0x62b5df),
        259..=266 => super::dim(ANSI[index - 259]),
        268 => crate::theme::value(0x8293a1),
        _ => crate::theme::value(FOREGROUND),
    };
    Rgb {
        r: (value >> 16) as u8,
        g: (value >> 8) as u8,
        b: value as u8,
    }
}

pub(super) fn color(
    color: alacritty_terminal::vte::ansi::Color,
    overrides: &alacritty_terminal::term::color::Colors,
) -> u32 {
    use alacritty_terminal::vte::ansi::Color;
    let rgb = match color {
        Color::Spec(rgb) => rgb,
        Color::Indexed(index) => {
            overrides[index as usize].unwrap_or_else(|| palette(index as usize))
        }
        Color::Named(name) => overrides[name].unwrap_or_else(|| palette(name as usize)),
    };
    u32::from(rgb.r) << 16 | u32::from(rgb.g) << 8 | u32::from(rgb.b)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::index::{Column, Line, Point};
    use alacritty_terminal::vte::ansi::{Color, NamedColor};
    use std::time::Duration;

    fn fixture(script: &str) -> Session {
        let mut command = process::terminal_shell();
        command.args(["-c", script]);
        command.env_clear();
        command.env("PATH", "/usr/bin:/bin");
        command.env("TERM", "xterm-256color");
        command.env("LC_CTYPE", "UTF-8");
        command.cwd(std::env::temp_dir());
        Session::spawn(command).expect("start fixture PTY").0
    }

    fn text(session: &Session) -> String {
        lock(&session.term)
            .grid()
            .display_iter()
            .map(|cell| cell.c)
            .collect()
    }

    fn wait_until(mut condition: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(8);
        while !condition() {
            assert!(Instant::now() < deadline, "PTY fixture timed out");
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn stress_pty_drains_burst_before_worker_exit_and_caps_scrollback() {
        // Several MiB of ANSI output exceed one read pass and fill scrollback.
        // Leave the UI notification unread until the worker has drained the PTY.
        let mut command = CommandBuilder::new("/usr/bin/awk");
        command.env_clear();
        command.cwd(std::env::temp_dir());
        command.arg(
            r#"BEGIN {
            for (n = 0; n < 50000; n++)
                printf "\033[32mrow %05d\033[0m 0123456789abcdef0123456789abcdef\n", n
            printf "\033]0;burst complete\007END_OF_OUTPUT\n"
            exit 23
        }"#,
        );
        let (mut session, wakes) = Session::spawn(command).unwrap();
        wait_until(|| {
            session.worker.as_ref().unwrap().is_finished()
                && lock(&session.updates).exited.is_some()
        });
        assert_eq!(wakes.len(), 1);
        assert!(wakes.try_recv().is_ok());
        session.stop();
        let updates = lock(&session.updates);
        assert_eq!(updates.error, None);
        assert_eq!(updates.title.as_deref(), Some("burst complete"));
        assert_eq!(updates.exited, Some(TerminalExit::Code(23)));
        assert_eq!(lock(&session.term).grid().history_size(), HISTORY_LINES);
        let screen = text(&session);
        assert!(screen.contains("row 49999") && screen.contains("END_OF_OUTPUT"));
        assert!(!screen.contains("row 00000"));
    }

    #[test]
    fn input_budget_is_atomic_and_control_messages_are_independent() {
        let mut queue = Controls::default();
        assert!(queue.submit(Control::Input(vec![b'x'; INPUT_LIMIT - 1])));
        assert!(!queue.submit(Control::Input(b"ab".to_vec())));
        assert!(queue.submit(Control::Input(vec![b'y'])));
        assert_eq!(queue.pending.len(), INPUT_LIMIT);
        assert!(queue.submit(Control::Resize(Size::default())));
        let latest = Size {
            rows: 31,
            columns: 95,
        };
        assert!(queue.submit(Control::Resize(latest)));
        assert!(queue.resize == Some(latest));
        let mut out = Vec::new();
        queue.write_to(&mut out).unwrap();
        assert_eq!(out.len(), 16 * 1024);
        assert!(queue.submit(Control::Input(vec![b'z'; out.len()])));
        assert!(queue.submit(Control::Stop));
        assert!(queue.pending.is_empty());
        assert!(!queue.submit(Control::Input(vec![b'z'])));
    }

    #[test]
    fn stalled_input_cannot_prevent_resize_or_stop_and_reap() {
        let mut session = fixture("stty raw -echo; printf READY; exec sleep 30");
        wait_until(|| text(&session).contains("READY"));
        assert!(session.write(vec![b'x'; INPUT_LIMIT]));
        assert!(!session.write(vec![b'y'; INPUT_LIMIT]));
        session.resize(Size {
            rows: 31,
            columns: 95,
        });
        wait_until(|| lock(&session.term).screen_lines() == 31);
        session.stop();
        assert!(!session.alive.load(Ordering::Acquire));
        assert!(session.worker.is_none() && session.waiter.is_none());
        assert!(lock(&session.updates).exited.is_some());
    }

    #[test]
    fn stress_pty_close_during_output_and_resize_reaps_each_child() {
        for _ in 0..8 {
            let mut session = fixture(
                r#"trap '' HUP; printf '\033]0;ready\007'
                while true; do printf 'busy output 0123456789abcdef\n'; done"#,
            );
            wait_until(|| lock(&session.updates).title.as_deref() == Some("ready"));
            for step in 0..32 {
                session.resize(Size {
                    rows: 20 + step % 8,
                    columns: 80 + step,
                });
            }
            // The producer never consumes stdin. Stopping must still wake the worker.
            session.write(vec![b'x'; 128 * 1024]);
            session.stop();
            session.stop();
            wait_until(|| lock(&session.updates).exited.is_some());
            assert!(!session.alive.load(Ordering::Acquire));
            assert!(session.worker.is_none());
        }
    }

    #[test]
    fn real_pty_preserves_ansi_and_unicode() {
        let session = fixture(
            r"printf '\033[31mRED\033[0m\r\nПривет 界\r\n'; if test -t 0; then printf PTY_OK; fi",
        );
        wait_until(|| text(&session).contains("PTY_OK"));
        let term = lock(&session.term);
        assert_eq!(
            term.grid()[Point::new(Line(0), Column(0))].fg,
            Color::Named(NamedColor::Red)
        );
        assert!(
            term.grid()
                .display_iter()
                .map(|cell| cell.c)
                .collect::<String>()
                .contains("Привет 界")
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_pty_ctrl_u_clears_input_and_ctrl_c_interrupts_the_foreground_shell() {
        use alacritty_terminal::term::TermMode;
        use gpui::{Keystroke, Modifiers};
        use std::path::Path;

        let control = |key: &str| {
            let press = Keystroke {
                key: key.into(),
                key_char: None,
                modifiers: Modifiers {
                    control: true,
                    ..Modifiers::default()
                },
            };
            super::super::encode_key(&press, TermMode::NONE).unwrap()
        };
        let primary = if Path::new("/bin/bash").is_file() {
            "/bin/bash"
        } else {
            "/bin/sh"
        };
        for program in [primary, "/bin/zsh"] {
            let path = Path::new(program);
            if program == "/bin/zsh" && !path.is_file() {
                continue;
            }
            // Use the real terminal's clean startup flags without reading any shell profiles.
            let mut command = process::terminal_shell_for(path);
            command.env_clear();
            command.env("HOME", "/");
            command.env("HISTFILE", "/dev/null");
            command.env("PATH", "/usr/bin:/bin");
            command.env("TERM", "xterm-256color");
            command.cwd(std::env::temp_dir());
            command.args([
                "-c",
                r#"
                printf READ_READY
                IFS= read -r answer
                test "$answer" = kept || exit 3
                trap 'printf INT_OK; exit 0' INT
                printf INT_READY
                IFS= read -r rest
                exit 4
            "#,
            ]);
            let (session, _) = Session::spawn(command).expect("start shell PTY");
            wait_until(|| text(&session).contains("READ_READY"));
            session.write([b"discard".to_vec(), control("u"), b"kept\r".to_vec()].concat());
            wait_until(|| text(&session).contains("INT_READY"));
            session.write(control("c"));
            wait_until(|| lock(&session.updates).exited.is_some());
            assert_eq!(
                lock(&session.updates).exited,
                Some(TerminalExit::Code(0)),
                "{program}"
            );
            wait_until(|| text(&session).contains("INT_OK"));
        }
    }

    #[test]
    fn pty_distinguishes_shell_exit_status_from_a_terminated_client() {
        for (script, expected) in [
            ("exit 1", TerminalExit::Code(1)),
            ("./missing-rove-test-command; exit", TerminalExit::Code(127)),
            ("exit 255", TerminalExit::Code(255)),
            ("kill -TERM $$", TerminalExit::Signal),
        ] {
            let mut command = CommandBuilder::new("/bin/sh");
            command.args(["-c", script]);
            command.env_clear();
            let sandbox = crate::sftp::tests::Fixture::new();
            command.cwd(&sandbox.0);
            let (session, _) = Session::spawn(command).unwrap();
            wait_until(|| lock(&session.updates).exited.is_some());
            assert_eq!(lock(&session.updates).exited, Some(expected), "{script}");
        }
    }

    #[test]
    fn ssh_bootstrap_starts_an_interactive_pty_in_the_expected_directory() {
        let sandbox = crate::sftp::tests::Fixture::new();
        let directory = sandbox.0.join("remote/Folder 'one'");
        std::fs::create_dir(&directory).unwrap();
        std::fs::write(directory.join("remote-marker"), b"").unwrap();
        let host = super::super::SshHost {
            authority: "example.invalid".into(),
            endpoint: crate::sftp::Endpoint {
                host: "example.invalid".into(),
                user: String::new(),
                port: 0,
            },
            login: crate::sftp::Login::Keys,
        };
        // Feed the final shell argument into a local shell to emulate the
        // server login shell. Never launch ssh or consult a real profile.
        let invocation = host.command(&directory).unwrap();
        let mut shell = CommandBuilder::new("/bin/sh");
        shell.arg("-c");
        shell.arg(invocation.get_argv().last().unwrap());
        shell.env_clear();
        shell.env("PATH", "/usr/bin:/bin");
        shell.env("HOME", &sandbox.0);
        shell.env("SHELL", "/bin/sh");
        shell.env("TERM", "xterm-256color");
        shell.cwd(&sandbox.0);
        let (session, _) = Session::spawn(shell).unwrap();
        session.write(
            b"test -t 0 && test -f remote-marker && printf 'SSH_%s' READY; exit 0\r".to_vec(),
        );
        wait_until(|| lock(&session.updates).exited.is_some());
        wait_until(|| text(&session).contains("SSH_READY"));
        assert_eq!(lock(&session.updates).exited, Some(TerminalExit::Code(0)));
    }

    #[test]
    fn real_pty_resize_reaches_child() {
        let session = fixture("printf READY; IFS= read -r answer; stty size; printf RESIZED");
        wait_until(|| text(&session).contains("READY"));
        session.resize(Size {
            rows: 31,
            columns: 95,
        });
        wait_until(|| lock(&session.term).screen_lines() == 31);
        session.write(b"continue\r".to_vec());
        wait_until(|| text(&session).contains("RESIZED"));
        assert!(text(&session).contains("31 95"));
    }

    #[test]
    fn closing_terminal_kills_child_jobs_and_ignoring_shell() {
        let mut session =
            fixture("trap '' HUP; sleep 30 & child=$!; printf 'CHILD=%s\nREADY' $child; wait");
        wait_until(|| text(&session).contains("READY"));
        let output = text(&session);
        let child = output
            .split("CHILD=")
            .nth(1)
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap()
            .parse::<i32>()
            .unwrap();
        session.stop();
        wait_until(|| !session.alive.load(Ordering::Acquire));
        wait_until(|| unsafe { libc::kill(child, 0) } != 0);
    }

    #[test]
    fn alternate_screen_restores_primary_and_scrollback_is_bounded() {
        let size = Size {
            rows: 5,
            columns: 20,
        };
        let mut term = Term::new(
            Config {
                scrolling_history: 30,
                ..Config::default()
            },
            &size,
            VoidListener,
        );
        let mut parser: Processor = Processor::new();
        parser.advance(&mut term, b"primary\x1b[?1049halternate\x1b[?1049l");
        let text: String = term.grid().display_iter().map(|cell| cell.c).collect();
        assert!(text.contains("primary"));
        assert!(!text.contains("alternate"));
        for _ in 0..100 {
            parser.advance(&mut term, b"line\r\n");
        }
        assert_eq!(term.grid().history_size(), 30);
    }
}
