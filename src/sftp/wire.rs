//! Bounded, sequential SFTP v3 frames. Only a complete response returns the
//! transport to its idle state. A broken or timed-out frame ends the session.
use super::{CHUNK, CLEANUP, MAX_ENTRIES, MAX_PATH, check, disconnected, remote_path};
use crate::platform::unix::{nonblocking, signal_group, spawn_piped};
use std::collections::HashSet;
use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const MAX_PACKET: usize = 512 * 1024;
const MAX_NAMES: usize = 32 * 1024 * 1024;
const REQUEST_TIME: Duration = Duration::from_secs(30);
const MAX_STDERR: usize = 4096;
const INIT: u8 = 1;
const VERSION: u8 = 2;
const OPEN: u8 = 3;
const CLOSE: u8 = 4;
const READ: u8 = 5;
const WRITE: u8 = 6;
const LSTAT: u8 = 7;
const FSTAT: u8 = 8;
const FSETSTAT: u8 = 10;
const EXTENDED: u8 = 200;
const OPENDIR: u8 = 11;
const READDIR: u8 = 12;
const REMOVE: u8 = 13;
const MKDIR: u8 = 14;
const RMDIR: u8 = 15;
const REALPATH: u8 = 16;
const RENAME: u8 = 18;
const STATUS: u8 = 101;
const HANDLE: u8 = 102;
const DATA: u8 = 103;
const NAME: u8 = 104;
const ATTRS: u8 = 105;
const OPEN_READ: u32 = 1;
const OPEN_CREATE_EXCLUSIVE: u32 = 2 | 8 | 32;
const PERMISSIONS: u32 = 4;

fn malformed() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        crate::tr::sftp::INVALID_RESPONSE.get(),
    )
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Attr {
    pub size: Option<u64>,
    pub mode: Option<u32>,
    pub mtime: Option<u32>,
    pub owner: Option<(u32, u32)>,
}

impl Attr {
    fn kind(&self) -> u32 {
        self.mode.unwrap_or(0) & 0o170000
    }
    pub fn is_dir(&self) -> bool {
        self.kind() == 0o040000
    }
    pub fn is_link(&self) -> bool {
        self.kind() == 0o120000
    }
    pub fn is_file(&self) -> bool {
        self.kind() == 0o100000
    }
}

struct Message(Vec<u8>);
impl Message {
    fn new(kind: u8) -> Self {
        Self(vec![0, 0, 0, 0, kind, 0, 0, 0, 0])
    }
    fn path(kind: u8, path: &Path) -> Self {
        let mut message = Self::new(kind);
        message.string(path.as_os_str().as_bytes());
        message
    }
    fn u32(&mut self, n: u32) {
        self.0.extend_from_slice(&n.to_be_bytes());
    }
    fn string(&mut self, bytes: &[u8]) {
        self.u32(bytes.len() as u32);
        self.0.extend_from_slice(bytes);
    }
    fn at(kind: u8, handle: &[u8], offset: u64) -> Self {
        let mut message = Self::new(kind);
        message.string(handle);
        message.0.extend_from_slice(&offset.to_be_bytes());
        message
    }
}

struct Reply {
    bytes: Vec<u8>,
    pos: usize,
    eof: bool,
}
impl Reply {
    fn new(bytes: Vec<u8>) -> Self {
        Self {
            bytes,
            pos: 0,
            eof: false,
        }
    }
    fn take(&mut self, count: usize) -> io::Result<&[u8]> {
        let start = self.pos;
        self.pos = self.pos.checked_add(count).ok_or_else(malformed)?;
        self.bytes.get(start..self.pos).ok_or_else(malformed)
    }
    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn string(&mut self) -> io::Result<&[u8]> {
        let count = self.u32()? as usize;
        self.take(count)
    }
    fn name(&mut self) -> io::Result<(OsString, Attr)> {
        let bytes = self.string()?;
        if bytes.is_empty() || bytes.len() > MAX_PATH || bytes.contains(&0) {
            return Err(malformed());
        }
        let name = OsString::from_vec(bytes.to_vec());
        self.string()?; // Ignore the unstructured longname column.
        let attr = self.attrs()?;
        Ok((name, attr))
    }
    fn attrs(&mut self) -> io::Result<Attr> {
        let flags = self.u32()?;
        if flags & !0x8000000f != 0 {
            return Err(malformed());
        }
        let mut attr = Attr::default();
        if flags & 1 != 0 {
            attr.size = Some(u64::from_be_bytes(self.take(8)?.try_into().unwrap()));
        }
        if flags & 2 != 0 {
            attr.owner = Some((self.u32()?, self.u32()?));
        }
        if flags & PERMISSIONS != 0 {
            attr.mode = Some(self.u32()?);
        }
        if flags & 8 != 0 {
            self.u32()?;
            attr.mtime = Some(self.u32()?);
        }
        if flags & 0x80000000 != 0 {
            let count = self.u32()?;
            if count > 64 {
                return Err(malformed());
            }
            for _ in 0..count {
                self.string()?;
                self.string()?;
            }
        }
        Ok(attr)
    }
}

pub(super) struct Wire {
    child: Child,
    input: ChildStdin,
    output: ChildStdout,
    stderr: ChildStderr,
    stderr_closed: bool,
    diagnostic: Vec<u8>,
    next_id: u32,
    closed: bool,
    cleanup_until: Option<Instant>,
    supports_fsync: bool,
    supports_copy_data: bool,
    #[cfg(test)]
    pub(super) lose_mutation_reply: bool,
    #[cfg(test)]
    pub(super) disconnect_after_data: bool,
    #[cfg(test)]
    reads: usize,
    #[cfg(test)]
    pub(super) reads_at_rename: Vec<usize>,
}

impl Drop for Wire {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Wire {
    pub fn start(command: Command, cancel: &AtomicBool) -> io::Result<Self> {
        let mut child = spawn_piped(command)?;
        let mut wire = Self {
            input: child.stdin.take().unwrap(),
            output: child.stdout.take().unwrap(),
            stderr: child.stderr.take().unwrap(),
            stderr_closed: false,
            child,
            diagnostic: Vec::new(),
            next_id: 1,
            closed: false,
            cleanup_until: None,
            supports_fsync: false,
            supports_copy_data: false,
            #[cfg(test)]
            lose_mutation_reply: false,
            #[cfg(test)]
            disconnect_after_data: false,
            #[cfg(test)]
            reads: 0,
            #[cfg(test)]
            reads_at_rename: Vec::new(),
        };
        nonblocking(wire.input.as_raw_fd())?;
        nonblocking(wire.output.as_raw_fd())?;
        nonblocking(wire.stderr.as_raw_fd())?;
        let mut reply = wire.exchange(Message::new(INIT), 3, cancel)?;
        if reply.bytes[0] != VERSION
            || u32::from_be_bytes(reply.bytes[1..5].try_into().unwrap()) != 3
        {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                crate::tr::sftp::UNSUPPORTED_VERSION.get(),
            ));
        }
        reply.take(5)?;
        while reply.pos < reply.bytes.len() {
            let name = reply.string()?;
            let fsync = name == b"fsync@openssh.com";
            let copy_data = name == b"copy-data";
            let version = reply.string()?;
            wire.supports_fsync |= fsync && version == b"1";
            wire.supports_copy_data |= copy_data && version == b"1";
        }
        check(cancel)?;
        Ok(wire)
    }

    pub(super) fn stop(&mut self) {
        if !self.closed {
            self.closed = true;
            if !matches!(self.child.try_wait(), Ok(Some(_))) {
                // This live child leads its own newly created group.
                signal_group(self.child.id() as i32, libc::SIGKILL);
                let _ = self.child.kill();
                let _ = self.child.wait();
            }
        }
    }

    pub fn alive(&mut self) -> bool {
        if !self.closed && !matches!(self.child.try_wait(), Ok(None)) {
            self.stop();
        }
        !self.closed
    }

    fn drain_stderr(&mut self) {
        let mut bytes = [0; 1024];
        for _ in 0..8 {
            match self.stderr.read(&mut bytes) {
                Ok(0) => {
                    self.stderr_closed = true;
                    return;
                }
                Err(_) => return,
                Ok(n) => {
                    self.diagnostic.extend_from_slice(&bytes[..n]);
                    let extra = self.diagnostic.len().saturating_sub(MAX_STDERR);
                    self.diagnostic.drain(..extra);
                }
            }
        }
    }

    fn failure(&mut self) -> io::Error {
        self.drain_stderr();
        let text = String::from_utf8_lossy(&self.diagnostic).to_ascii_lowercase();
        let message = if text.contains("host key verification")
            || text.contains("host identification has changed")
        {
            crate::tr::sftp::UNTRUSTED_HOST_KEY.get()
        } else if text.contains("permission denied") {
            crate::tr::sftp::AUTHENTICATION_FAILED.get()
        } else if text.contains("could not resolve") {
            crate::tr::sftp::HOST_NOT_FOUND.get()
        } else if text.contains("refused") {
            crate::tr::sftp::CONNECTION_REFUSED.get()
        } else if text.contains("subsystem request failed") {
            crate::tr::sftp::SUBSYSTEM_UNAVAILABLE.get()
        } else {
            crate::tr::sftp::CONNECTION_INTERRUPTED.get()
        };
        io::Error::new(io::ErrorKind::ConnectionAborted, message)
    }

    fn wait(
        &mut self,
        fd: RawFd,
        event: i16,
        deadline: &mut Instant,
        cancel: &AtomicBool,
    ) -> io::Result<()> {
        loop {
            let now = Instant::now();
            // Finish a response that's already in flight if possible, so a
            // cancelled transfer can still close handles and discard staging.
            if cancel.load(Ordering::Acquire) {
                *deadline = (*deadline).min(now + Duration::from_millis(750));
            }
            if now >= *deadline {
                check(cancel)?;
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    crate::tr::sftp::REQUEST_TIMEOUT.get(),
                ));
            }
            let mut fds = [
                libc::pollfd {
                    fd,
                    events: event,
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
            ];
            // SAFETY: both descriptors and this fixed-size array are live.
            let state = unsafe { libc::poll(fds.as_mut_ptr(), 2, 80) };
            if state < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error);
            }
            if fds[1].revents != 0 {
                self.drain_stderr();
            }
            if fds[0].revents & event != 0 {
                return Ok(());
            }
            if fds[0].revents != 0 {
                return Err(self.failure());
            }
        }
    }

    fn exchange(
        &mut self,
        mut message: Message,
        id: u32,
        cancel: &AtomicBool,
    ) -> io::Result<Reply> {
        check(cancel)?;
        if self.closed {
            return Err(disconnected());
        }
        let length = message.0.len() - 4;
        if length > MAX_PACKET {
            return Err(malformed());
        }
        message.0[..4].copy_from_slice(&(length as u32).to_be_bytes());
        message.0[5..9].copy_from_slice(&id.to_be_bytes());
        // The first reply also waits for SSH authentication, which can
        // include an interactive password prompt. Cancellation still uses
        // the normal short drain timeout.
        let timeout = if message.0[4] == INIT {
            Duration::from_secs(120)
        } else {
            REQUEST_TIME
        };
        // The cleanup budget controls admission, never an in-flight frame.
        // Drain a submitted request under its own timeout. Always release
        // handles, including when a long verification ran out of budget.
        let now = Instant::now();
        if message.0[4] != CLOSE && self.cleanup_until.is_some_and(|until| now >= until) {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                crate::tr::sftp::REQUEST_TIMEOUT.get(),
            ));
        }
        let mut deadline = now + timeout;
        let result = (|| {
            let mut data = message.0.as_slice();
            while !data.is_empty() {
                self.wait(self.input.as_raw_fd(), libc::POLLOUT, &mut deadline, cancel)?;
                match self.input.write(data) {
                    Ok(0) => return Err(self.failure()),
                    Ok(n) => data = &data[n..],
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                        ) =>
                    {
                        continue;
                    }
                    Err(_) => return Err(self.failure()),
                }
            }
            let mut read = |mut bytes: &mut [u8]| -> io::Result<()> {
                while !bytes.is_empty() {
                    self.wait(self.output.as_raw_fd(), libc::POLLIN, &mut deadline, cancel)?;
                    match self.output.read(bytes) {
                        Ok(0) => return Err(self.failure()),
                        Ok(n) => bytes = &mut bytes[n..],
                        Err(e)
                            if matches!(
                                e.kind(),
                                io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                            ) =>
                        {
                            continue;
                        }
                        Err(_) => return Err(self.failure()),
                    }
                }
                Ok(())
            };
            let mut size = [0; 4];
            read(&mut size)?;
            let n = u32::from_be_bytes(size) as usize;
            if !(5..=MAX_PACKET).contains(&n) {
                return Err(malformed());
            }
            let mut bytes = vec![0; n];
            read(&mut bytes)?;
            Ok(Reply::new(bytes))
        })();
        if result.is_err() {
            self.stop();
        }
        result
    }

    fn request(
        &mut self,
        message: Message,
        expected: u8,
        cancel: &AtomicBool,
    ) -> io::Result<Reply> {
        let kind = message.0[4];
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        let mut reply = self.exchange(message, id, cancel)?;
        #[cfg(test)]
        match kind {
            READ => self.reads += 1,
            RENAME => self.reads_at_rename.push(self.reads),
            _ => {}
        }
        let tag = reply.take(1)?[0];
        if reply.u32()? != id {
            self.stop();
            return Err(malformed());
        }
        if tag == STATUS {
            match reply.u32()? {
                0 if expected == STATUS => {}
                1 if matches!(kind, READ | READDIR) => reply.eof = true,
                2 => {
                    return Err(io::Error::new(
                        io::ErrorKind::NotFound,
                        crate::tr::sftp::REMOTE_PATH_MISSING.get(),
                    ));
                }
                3 => {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        crate::tr::sftp::ACCESS_DENIED.get(),
                    ));
                }
                4 => {
                    return Err(io::Error::other(crate::tr::sftp::OPERATION_REJECTED.get()));
                }
                6 | 7 => {
                    self.stop();
                    return Err(disconnected());
                }
                8 => {
                    return Err(io::Error::new(
                        io::ErrorKind::Unsupported,
                        crate::tr::sftp::UNSUPPORTED_OPERATION.get(),
                    ));
                }
                _ => return Err(malformed()),
            }
        } else if tag != expected {
            return Err(malformed());
        }
        Ok(reply)
    }

    pub fn realpath(&mut self, path: &Path, cancel: &AtomicBool) -> io::Result<PathBuf> {
        let mut reply = self.request(Message::path(REALPATH, path), NAME, cancel)?;
        if reply.u32()? != 1 {
            return Err(malformed());
        }
        let path = PathBuf::from(reply.name()?.0);
        remote_path(&path)?;
        Ok(path)
    }

    fn handle(&mut self, message: Message, cancel: &AtomicBool) -> io::Result<Vec<u8>> {
        let mut reply = self.request(message, HANDLE, cancel)?;
        let handle = reply.string()?;
        if handle.len() > 256 {
            return Err(malformed());
        }
        Ok(handle.to_vec())
    }

    pub fn open(
        &mut self,
        path: &Path,
        write: bool,
        executable: bool,
        cancel: &AtomicBool,
    ) -> io::Result<Vec<u8>> {
        let mut message = Message::path(OPEN, path);
        message.u32(if write {
            OPEN_CREATE_EXCLUSIVE
        } else {
            OPEN_READ
        });
        if write {
            message.u32(PERMISSIONS);
            message.u32(if executable { 0o700 } else { 0o600 });
        } else {
            message.u32(0);
        }
        self.handle(message, cancel)
    }

    /// Apply ordinary permission bits only through a verified handle.
    pub fn set_mode(&mut self, handle: &[u8], mode: u32, cancel: &AtomicBool) -> io::Result<()> {
        let mut message = Message::new(FSETSTAT);
        message.string(handle);
        message.u32(PERMISSIONS);
        message.u32(mode & 0o777);
        self.request(message, STATUS, cancel).map(|_| ())
    }

    pub fn finish_edit(&mut self, handle: &[u8], mode: u32, cancel: &AtomicBool) -> io::Result<()> {
        if self.fstat(handle, cancel)?.mode.map(|n| n & 0o7777) != Some(mode) {
            self.set_mode(handle, mode, cancel)?;
        }
        if self.supports_fsync {
            let mut message = Message::new(EXTENDED);
            message.string(b"fsync@openssh.com");
            message.string(handle);
            self.request(message, STATUS, cancel)?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn disable_copy_data(&mut self) {
        self.supports_copy_data = false;
    }

    pub fn supports_copy_data(&self) -> bool {
        self.supports_copy_data
    }

    // OpenSSH copy-data lets a fresh, exclusive output handle reuse a verified
    // prefix without ever opening the old path for writing. Bound each request
    // so cancellation remains responsive even on slower server volumes.
    pub fn copy_prefix(
        &mut self,
        source: &[u8],
        destination: &[u8],
        size: u64,
        cancel: &AtomicBool,
    ) -> io::Result<()> {
        let mut offset = 0u64;
        while offset < size {
            let count = (size - offset).min(8 * 1024 * 1024);
            let mut message = Message::new(EXTENDED);
            message.string(b"copy-data");
            message.string(source);
            message.0.extend_from_slice(&offset.to_be_bytes());
            message.0.extend_from_slice(&count.to_be_bytes());
            message.string(destination);
            message.0.extend_from_slice(&offset.to_be_bytes());
            self.request(message, STATUS, cancel)?;
            offset += count;
        }
        Ok(())
    }

    pub fn close(&mut self, handle: &[u8]) -> io::Result<()> {
        let mut message = Message::new(CLOSE);
        message.string(handle);
        self.cleanup(|this| this.request(message, STATUS, &CLEANUP).map(|_| ()))
    }

    pub fn list(&mut self, path: &Path, cancel: &AtomicBool) -> io::Result<Vec<(OsString, Attr)>> {
        let handle = self.handle(Message::path(OPENDIR, path), cancel)?;
        let result = (|| {
            let mut entries = Vec::new();
            let mut seen = HashSet::new();
            let mut bytes = 0;
            let mut count = 0;
            loop {
                let mut message = Message::new(READDIR);
                message.string(&handle);
                let mut reply = self.request(message, NAME, cancel)?;
                if reply.eof {
                    return Ok(entries);
                }
                let n = reply.u32()? as usize;
                count += n;
                if n == 0 || count > MAX_ENTRIES + 2 {
                    return Err(malformed());
                }
                for _ in 0..n {
                    let (name, attr) = reply.name()?;
                    if name == "." || name == ".." {
                        continue;
                    }
                    bytes += path.as_os_str().len() + 1 + name.len();
                    if bytes > MAX_NAMES
                        || name.as_bytes().contains(&b'/')
                        || !seen.insert(name.clone())
                    {
                        return Err(malformed());
                    }
                    let attr = if attr.mode.is_none() {
                        let child = path.join(&name);
                        remote_path(&child)?;
                        self.stat(&child, cancel)?
                    } else {
                        attr
                    };
                    entries.push((name, attr));
                }
            }
        })();
        let closed = self.close(&handle);
        let entries = result?;
        closed?;
        Ok(entries)
    }

    pub fn stat(&mut self, path: &Path, cancel: &AtomicBool) -> io::Result<Attr> {
        self.request(Message::path(LSTAT, path), ATTRS, cancel)?
            .attrs()
    }
    pub fn fstat(&mut self, handle: &[u8], cancel: &AtomicBool) -> io::Result<Attr> {
        let mut message = Message::new(FSTAT);
        message.string(handle);
        self.request(message, ATTRS, cancel)?.attrs()
    }

    pub fn check_absent(&mut self, path: &Path, cancel: &AtomicBool) -> io::Result<()> {
        match self.stat(path, cancel) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
            Ok(_) => Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                crate::tr::sftp::remote_conflict(&path.display()),
            )),
        }
    }
    pub fn mkdir(&mut self, path: &Path, cancel: &AtomicBool) -> io::Result<()> {
        self.mkdir_checked(path, cancel, |_| Ok(()))
    }

    pub fn mkdir_checked(
        &mut self,
        path: &Path,
        cancel: &AtomicBool,
        check_parent: impl FnOnce(&mut Self) -> io::Result<()>,
    ) -> io::Result<()> {
        self.check_absent(path, cancel)?;
        check_parent(self)?;
        let mut message = Message::path(MKDIR, path);
        message.u32(PERMISSIONS);
        message.u32(0o700);
        self.mutation(message, cancel)
    }

    fn mutation(&mut self, message: Message, cancel: &AtomicBool) -> io::Result<()> {
        // Cancellation before dispatch is definite. A lost or malformed
        // response after dispatch cannot establish that the server did nothing.
        check(cancel)?;
        let result = self.request(message, STATUS, cancel);
        #[cfg(test)]
        if self.lose_mutation_reply && result.is_ok() {
            self.stop();
            cancel.store(true, Ordering::Release);
            return Err(super::unconfirmed());
        }
        match result {
            Err(error) if self.closed || error.kind() == io::ErrorKind::InvalidData => {
                Err(super::unconfirmed())
            }
            other => other.map(|_| ()),
        }
    }
    pub fn rename(
        &mut self,
        source: &Path,
        destination: &Path,
        cancel: &AtomicBool,
    ) -> io::Result<()> {
        self.rename_checked(source, destination, cancel, |_| Ok(()))
    }
    pub fn rename_checked(
        &mut self,
        source: &Path,
        destination: &Path,
        cancel: &AtomicBool,
        check_source: impl FnOnce(&mut Self) -> io::Result<()>,
    ) -> io::Result<()> {
        // The v3 RENAME request requires a non-existent destination. The
        // posix-rename extension would overwrite existing files.
        self.check_absent(destination, cancel)?;
        check_source(self)?;
        let mut message = Message::path(RENAME, source);
        message.string(destination.as_os_str().as_bytes());
        self.mutation(message, cancel)
    }
    pub fn discard(&mut self, path: &Path, directory: bool) -> io::Result<()> {
        self.request(
            Message::path(if directory { RMDIR } else { REMOVE }, path),
            STATUS,
            &CLEANUP,
        )
        .map(|_| ())
    }
    pub fn cleanup<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        let previous = self.cleanup_until;
        self.cleanup_until =
            Some(previous.unwrap_or_else(|| Instant::now() + Duration::from_secs(3)));
        let result = f(self);
        self.cleanup_until = previous;
        result
    }
    pub fn read(&mut self, handle: &[u8], offset: u64, cancel: &AtomicBool) -> io::Result<Vec<u8>> {
        let mut message = Message::at(READ, handle, offset);
        message.u32(CHUNK as u32);
        let mut reply = self.request(message, DATA, cancel)?;
        if reply.eof {
            return Ok(Vec::new());
        }
        let bytes = reply.string()?;
        if bytes.is_empty() || bytes.len() > CHUNK {
            return Err(malformed());
        }
        #[cfg(test)]
        if self.disconnect_after_data {
            self.stop();
        }
        Ok(bytes.to_vec())
    }
    pub fn write(
        &mut self,
        handle: &[u8],
        offset: u64,
        bytes: &[u8],
        cancel: &AtomicBool,
    ) -> io::Result<()> {
        let mut message = Message::at(WRITE, handle, offset);
        message.string(bytes);
        self.request(message, STATUS, cancel)?;
        #[cfg(test)]
        if self.disconnect_after_data {
            self.stop();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sftp::tests::Fixture;

    #[test]
    fn expired_cleanup_releases_handles_and_preserves_channel_and_staging() {
        let f = Fixture::new();
        let file = f.0.join("remote/file");
        std::fs::write(&file, b"preserve").unwrap();
        let session = f.session();
        let mut wire = session.lock(&CLEANUP).unwrap();
        let handle = wire.open(&file, false, false, &CLEANUP).unwrap();
        wire.cleanup(|wire| {
            wire.cleanup_until = Some(Instant::now());
            assert_eq!(
                wire.read(&handle, 0, &CLEANUP).unwrap_err().kind(),
                io::ErrorKind::TimedOut
            );
            wire.close(&handle).unwrap();
            assert_eq!(
                wire.discard(&file, false).unwrap_err().kind(),
                io::ErrorKind::TimedOut
            );
        });
        assert!(wire.alive());
        assert_eq!(wire.stat(&file, &CLEANUP).unwrap().size, Some(8));
    }
}
