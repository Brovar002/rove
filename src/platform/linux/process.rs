//! Linux shells, desktop command lookup and termination of private jobs.
use portable_pty::CommandBuilder;
use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

pub(crate) const SSH: &str = "/usr/bin/ssh";

fn usable_shell(path: &Path) -> bool {
    path.is_absolute()
        && !matches!(
            path.file_name().and_then(OsStr::to_str),
            Some("nologin" | "false")
        )
        && path
            .metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

fn shell() -> &'static Path {
    static SHELL: OnceLock<PathBuf> = OnceLock::new();
    SHELL.get_or_init(|| {
        std::env::var_os("SHELL")
            .map(PathBuf::from)
            .filter(|path| usable_shell(path))
            .or_else(|| usable_shell(Path::new("/bin/bash")).then(|| PathBuf::from("/bin/bash")))
            .unwrap_or_else(|| PathBuf::from("/bin/sh"))
    })
}

fn basename(path: &Path) -> &str {
    path.file_name().and_then(OsStr::to_str).unwrap_or("sh")
}

pub(crate) fn shell_name() -> &'static str {
    basename(shell())
}

fn clean_startup(name: &str) -> &'static [&'static str] {
    match name {
        "bash" => &["--noprofile", "--norc"],
        "zsh" => &["-f"],
        "fish" => &["--no-config"],
        _ => &[],
    }
}

pub(crate) fn shell_command(command: &str, directory: &Path) -> Command {
    let mut process = Command::new(shell());
    process
        .args(clean_startup(shell_name()))
        .args(["-c", command])
        .current_dir(directory)
        .env_remove("BASH_ENV")
        .env_remove("ENV")
        .env("PATH", executable_path());
    process
}

pub(crate) fn terminal_shell() -> CommandBuilder {
    terminal_shell_for(shell())
}

pub(crate) fn terminal_shell_for(path: &Path) -> CommandBuilder {
    let name = basename(path);
    let mut command = CommandBuilder::new(path);
    command.args(clean_startup(name));
    command.env_remove("BASH_ENV");
    command.env_remove("ENV");
    match name {
        "bash" => command.env("PS1", r"\[\e[36m\]\w\[\e[0m\] ❯ "),
        "zsh" => command.env("PS1", "%F{cyan}%3~%f ❯ "),
        _ => (),
    }
    command
}

// An empty or relative PATH element must not make a local file in the
// selected pane a candidate for launching Codex, Claude or a shell helper.
fn search_path(path: Option<&OsStr>, home: Option<&Path>, user_bins: &[&str]) -> OsString {
    let mut dirs: Vec<PathBuf> = path
        .into_iter()
        .flat_map(std::env::split_paths)
        .filter(|path| path.is_absolute())
        .collect();
    if let Some(home) = home.filter(|p| p.is_absolute()) {
        dirs.extend(user_bins.iter().map(|name| home.join(name)));
    }
    for dir in ["/usr/local/bin", "/usr/bin", "/bin"] {
        if !dirs.iter().any(|entry| entry == Path::new(dir)) {
            dirs.push(PathBuf::from(dir));
        }
    }
    std::env::join_paths(dirs).unwrap_or_else(|_| super::paths::SYSTEM_PATH.into())
}

pub(crate) fn executable_path() -> OsString {
    absolute_executable_path(&[".local/bin", ".cargo/bin"])
}

pub(crate) fn absolute_executable_path(user_bins: &[&str]) -> OsString {
    search_path(
        std::env::var_os("PATH").as_deref(),
        crate::platform::paths::user_home().as_deref(),
        user_bins,
    )
}

// A working directory and an empty environment alone cannot isolate commands.
// Refuse to start a check until the Linux sandbox is available.
pub(crate) fn isolated_check(_work: &Path, _temp: &Path, _command: &str) -> io::Result<Command> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        crate::tr::tasks::CHECK_ISOLATION_UNAVAILABLE.get(),
    ))
}

const TREE_LIMIT: usize = 4096;

// Field 2 in /proc/<pid>/stat is enclosed in parentheses, but a process name
// can itself contain whitespace, parentheses, newlines and non-UTF-8 bytes.
fn parent_from_stat(stat: &[u8]) -> Option<i32> {
    let close = stat.iter().rposition(|b| *b == b')')?;
    let field = stat[close + 1..]
        .split(|b| b.is_ascii_whitespace())
        .filter(|b| !b.is_empty())
        .nth(1)?;
    std::str::from_utf8(field).ok()?.parse().ok()
}

fn parent_pid(pid: i32) -> Option<i32> {
    let stat = fs::read(format!("/proc/{pid}/stat")).ok()?;
    parent_from_stat(&stat)
}

fn child_pids(pid: i32) -> Vec<i32> {
    // All threads can launch children. Stay inside this process's task tree
    // instead of scanning the machine's entire process list.
    let Ok(threads) = fs::read_dir(format!("/proc/{pid}/task")) else {
        return Vec::new();
    };
    let mut result = Vec::new();
    for thread in threads.take(TREE_LIMIT).flatten() {
        if let Ok(ids) = fs::read_to_string(thread.path().join("children")) {
            result.extend(
                ids.split_ascii_whitespace()
                    .filter_map(|s| s.parse::<i32>().ok())
                    .filter(|&n| n > 1)
                    .take(TREE_LIMIT - result.len()),
            );
            if result.len() == TREE_LIMIT {
                break;
            }
        }
    }
    result
}

// Hold a pidfd before checking ancestry. A delayed cleanup must never signal
// another process if the kernel reuses a short-lived child's numeric PID.
struct Child {
    pid: i32,
    parent: i32,
    fd: OwnedFd,
}

impl Child {
    fn open(pid: i32, parent: i32) -> Option<Self> {
        if pid <= 1 {
            return None;
        }
        // SAFETY: pidfd_open takes a PID and zero flags, and returns a fresh fd.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0u32) };
        if fd < 0 {
            return None;
        }
        // SAFETY: the successful call returned a new descriptor owned only here.
        let fd = unsafe { OwnedFd::from_raw_fd(fd as i32) };
        (parent_pid(pid) == Some(parent)).then_some(Self { pid, parent, fd })
    }

    fn alive(&self) -> bool {
        let mut poll = libc::pollfd {
            fd: self.fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: the live fd and the single writable buffer outlive poll.
        unsafe { libc::poll(&mut poll, 1, 0) == 0 }
    }

    fn stop(&self) {
        if parent_pid(self.pid) == Some(self.parent) {
            // SAFETY: the held pidfd identifies the same child as at discovery.
            // A null siginfo pointer requests the normal kernel-generated signal.
            unsafe {
                libc::syscall(
                    libc::SYS_pidfd_send_signal,
                    self.fd.as_raw_fd(),
                    libc::SIGKILL,
                    std::ptr::null::<libc::siginfo_t>(),
                    0u32,
                );
            }
        }
    }
}

/// Interactive commands can leave the shell's process group. Stop children
/// before the shell itself. Without procfs or pidfds, leave process-group and
/// direct-child cleanup to the transport rather than guessing ownership.
pub(crate) fn terminate_descendants(parent: i32) {
    let own = std::process::id() as i32;
    let Some(root) = Child::open(parent, own) else {
        return;
    };
    let mut tree = vec![root];
    let mut seen = HashSet::from([own, parent]);
    let mut i = 0;
    while i < tree.len() && tree.len() < TREE_LIMIT {
        let leader = tree[i].pid;
        for pid in child_pids(leader) {
            if !tree[i].alive() {
                break;
            }
            if seen.insert(pid)
                && let Some(child) = Child::open(pid, leader)
                && tree[i].alive()
            {
                tree.push(child);
                if tree.len() == TREE_LIMIT {
                    break;
                }
            }
        }
        i += 1;
    }
    for child in tree.iter().skip(1).rev() {
        child.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_search_prevents_current_directory_lookup() {
        let search = search_path(
            Some(OsStr::new("tools::/custom:/usr/bin")),
            Some(Path::new("/home/test")),
            &[".bin"],
        );
        assert_eq!(
            search,
            "/custom:/usr/bin:/home/test/.bin:/usr/local/bin:/bin"
        );
        assert!(!usable_shell(Path::new("shell")));
    }

    #[test]
    fn shell_commands_are_single_arguments_in_the_selected_directory() {
        let root = Path::new("/example folder");
        let text = "echo 'a b'";
        let cmd = shell_command(text, root);
        assert_eq!(cmd.get_current_dir(), Some(root));
        let args: Vec<_> = cmd.get_args().collect();
        assert_eq!(&args[args.len() - 2..], ["-c", text]);
        assert_eq!(cmd.get_program(), shell());
    }

    #[test]
    fn a_shells_children_are_read_from_its_own_task_tree() {
        use std::io::{BufRead, BufReader};
        use std::process::Stdio;

        // Only a private test shell and its pipe reader are involved. Waiting
        // closes the pipe, so this test never needs to send a signal.
        let mut job = Command::new("/bin/sh")
            .env_clear()
            .args(["-c", "exec 3<&0; /bin/cat <&3 >/dev/null & echo $!; wait"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(job.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let pid = job.id() as i32;
        let child = line.trim().parse::<i32>().unwrap();
        let listed = child_pids(pid);
        let owner = parent_pid(child);
        let procfs = Path::new(&format!("/proc/{pid}/task/{pid}/children")).exists();
        assert!(job.wait().unwrap().success());
        if procfs {
            assert_eq!(owner, Some(pid));
            assert_eq!(listed, [child]);
        }
    }

    #[test]
    fn process_names_do_not_corrupt_parent_lookup() {
        assert_eq!(
            parent_from_stat(b"90 (bad) name ) \xff\n) S 321 0 0"),
            Some(321)
        );
        assert_eq!(parent_from_stat(b"90 (incomplete"), None);
    }

    #[test]
    fn no_unsandboxed_fallback_for_agent_checks() {
        let err = isolated_check(Path::new("/test"), Path::new("/test/tmp"), "false").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Unsupported);
    }
}
