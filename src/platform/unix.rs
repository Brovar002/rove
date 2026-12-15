//! Unix process primitives. Transport code owns cancellation, timeouts and
//! the lifetime of each child and its descriptors.
use std::ffi::OsStr;
use std::io;
use std::os::fd::RawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};

pub(crate) fn find_executable(path: &OsStr, name: &str) -> Option<PathBuf> {
    std::env::split_paths(path)
        .map(|dir| dir.join(name))
        .find(|p| {
            p.metadata()
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
}

/// Spawn a protocol client in its own group with pipes for all three streams.
/// GPUI worker threads can block SIGCHLD and SIGTERM. A child inheriting that
/// mask can miss exits from its helpers even after exec.
pub(crate) fn spawn_piped(mut command: Command) -> io::Result<Child> {
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    // SAFETY: change only the forked child, using async-signal-safe functions.
    unsafe {
        command.pre_exec(|| {
            let mut mask: libc::sigset_t = std::mem::zeroed();
            if libc::sigemptyset(&mut mask) != 0
                || libc::sigprocmask(libc::SIG_SETMASK, &mask, std::ptr::null_mut()) != 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    command.spawn()
}

/// Callers hold the pipe or PTY descriptor for the duration of both calls.
pub(crate) fn nonblocking(fd: RawFd) -> io::Result<()> {
    // SAFETY: fcntl borrows fd and changes only its file status flags.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Only for a process group owned by the caller. Never target all processes
/// or the application's own group through kill's special values -1 and 0.
pub(crate) fn signal_group(leader: libc::pid_t, signal: libc::c_int) {
    if leader > 1 {
        // SAFETY: a negative PID selects the caller's private child group.
        unsafe { libc::kill(-leader, signal) };
    }
}

/// The PTY waiter can reap the child concurrently. Check parentage and
/// liveness again after foreground-group teardown before using a raw PID.
pub(crate) fn stop_child(pid: u32) {
    if pid > 1 && pid <= libc::pid_t::MAX as u32 && matches!(has_exited(pid), Ok(false)) {
        // SAFETY: this is a positive, live child PID reported by waitid.
        unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
    }
}

pub(crate) fn has_exited(pid: u32) -> io::Result<bool> {
    // SAFETY: siginfo_t is a C output structure, initialized to zero to distinguish
    // WNOHANG's "no status" result. WNOWAIT deliberately keeps the PID reserved.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let result = unsafe {
        libc::waitid(
            libc::P_PID,
            pid as libc::id_t,
            &mut info,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        )
    };
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        // SAFETY: waitid has initialized the child-status variant of siginfo_t.
        Ok(unsafe { info.si_pid() } != 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::os::fd::AsRawFd;
    use std::os::unix::net::UnixStream;

    #[test]
    fn nonblocking_keeps_the_other_end_blocking() {
        let (mut reader, writer) = UnixStream::pair().unwrap();
        let flags = |s: &UnixStream| {
            // SAFETY: both descriptors outlive this check.
            unsafe { libc::fcntl(s.as_raw_fd(), libc::F_GETFL) }
        };
        let before = flags(&reader);
        let other = flags(&writer);
        nonblocking(reader.as_raw_fd()).unwrap();
        assert_eq!(flags(&reader), before | libc::O_NONBLOCK);
        assert_eq!(flags(&writer), other);
        assert_eq!(
            reader.read(&mut [0]).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
    }
}
