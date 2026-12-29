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

/// Run an absolute, system-provided decoder with bounded resources.
/// On Linux the forked GUI (or an instruction translator such as Rosetta)
/// can already exceed a decoder's address-space budget. Let a small, native
/// process apply the limits immediately before exec when util-linux is present.
/// prlimit replaces itself, preserving the PID, process group and open pipes.
pub(crate) fn decoder_command(
    program: &std::path::Path,
    address_space: u64,
    output_limit: Option<u64>,
) -> Command {
    debug_assert!(program.is_absolute());
    #[cfg(target_os = "linux")]
    if std::path::Path::new("/usr/bin/prlimit").is_file() {
        let mut command = Command::new("/usr/bin/prlimit");
        command.arg(format!("--as={address_space}"));
        if let Some(size) = output_limit {
            command.arg(format!("--fsize={size}"));
        }
        command.arg("--").arg(program);
        return command;
    }

    // macOS uses the file-size guard only. Minimal Linux installations
    // without prlimit still enforce both guards directly in the child.
    let mut command = Command::new(program);
    #[cfg(target_os = "macos")]
    let _ = address_space;
    // SAFETY: only setrlimit and errno access occur in the child after fork.
    unsafe {
        command.pre_exec(move || {
            if let Some(size) = output_limit {
                let disk = libc::rlimit {
                    rlim_cur: size,
                    rlim_max: size,
                };
                if libc::setrlimit(libc::RLIMIT_FSIZE, &disk) != 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            #[cfg(target_os = "linux")]
            {
                let ram = libc::rlimit {
                    rlim_cur: address_space,
                    rlim_max: address_space,
                };
                if libc::setrlimit(libc::RLIMIT_AS, &ram) != 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    command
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

    #[cfg(target_os = "linux")]
    #[test]
    fn decoder_inherits_hard_and_soft_limits_without_changing_parent() {
        let limits = |source: &str, name: &str| {
            let line = source.lines().find_map(|s| s.strip_prefix(name)).unwrap();
            line.split_whitespace()
                .take(2)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        let parent = std::fs::read_to_string("/proc/self/limits").unwrap();
        let size = "Max file size";
        let ram = "Max address space";
        for disk in [None, Some(10 * 1024 * 1024)] {
            let output = decoder_command(
                std::path::Path::new("/usr/bin/cat"),
                512 * 1024 * 1024,
                disk,
            )
            .env_clear()
            .arg("/proc/self/limits")
            .output()
            .unwrap();
            assert!(output.status.success());
            let child = String::from_utf8(output.stdout).unwrap();
            assert_eq!(limits(&child, ram), ["536870912", "536870912"]);
            if disk.is_some() {
                assert_eq!(limits(&child, size), ["10485760", "10485760"]);
            } else {
                assert_eq!(limits(&child, size), limits(&parent, size));
            }
        }
        let current = std::fs::read_to_string("/proc/self/limits").unwrap();
        assert_eq!(limits(&parent, size), limits(&current, size));
        assert_eq!(limits(&parent, ram), limits(&current, ram));
    }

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
