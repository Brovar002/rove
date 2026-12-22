//! macOS process launch settings and child discovery.
use portable_pty::CommandBuilder;
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

pub(crate) const SSH: &str = "/usr/bin/ssh";
pub(crate) fn shell_name() -> &'static str {
    "zsh"
}
const SHELL: &str = "/bin/zsh";
const SYSTEM_BINS: [&str; 4] = ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"];

pub(crate) fn shell_command(command: &str, directory: &Path) -> Command {
    let mut shell = Command::new(SHELL);
    shell.args(["-f", "-c", command]).current_dir(directory);
    shell
}

pub(crate) fn terminal_shell() -> CommandBuilder {
    let mut shell = CommandBuilder::new(SHELL);
    shell.arg("-f");
    // %~ follows cd without writing to shell profiles.
    shell.env("PS1", "%F{cyan}%3~%f %(?.%F{green}❯.%F{red}%? ❯)%f ");
    shell
}

/// A desktop launch can inherit a short PATH. Keep existing entries first.
/// For a restricted CLI, accept only absolute roots and prefer its own user
/// installs to the extra system directories.
fn search_path(path: Option<&OsStr>, home: Option<&Path>, user_bins: Option<&[&str]>) -> OsString {
    let mut dirs: Vec<PathBuf> = path
        .map(|s| std::env::split_paths(s).collect())
        .unwrap_or_default();
    if let Some(bins) = user_bins {
        dirs.retain(|d| d.is_absolute());
        if let Some(home) = home.filter(|p| p.is_absolute()) {
            dirs.extend(bins.iter().map(|name| home.join(name)));
        }
        dirs.extend(SYSTEM_BINS.map(PathBuf::from));
    } else {
        dirs.extend(SYSTEM_BINS.map(PathBuf::from));
        if let Some(home) = home {
            dirs.push(home.join(".cargo/bin"));
            dirs.push(home.join(".local/bin"));
        }
    }
    std::env::join_paths(dirs).unwrap_or_else(|_| "/usr/bin:/bin".into())
}

pub(crate) fn executable_path() -> OsString {
    search_path(
        std::env::var_os("PATH").as_deref(),
        crate::platform::paths::user_home().as_deref(),
        None,
    )
}

pub(crate) fn absolute_executable_path(user_bins: &[&str]) -> OsString {
    search_path(
        std::env::var_os("PATH").as_deref(),
        crate::platform::paths::user_home().as_deref(),
        Some(user_bins),
    )
}

const PROFILE: &str = r#"
(version 1)
(deny default)
(import "system.sb")
(deny network*)
(allow process-exec process-fork)
(allow sysctl-read)
(allow file-read-metadata)
(allow file-read*
    (subpath (param "WORK"))
    (subpath "/bin") (subpath "/sbin") (subpath "/usr")
    (subpath "/opt/homebrew") (subpath "/System") (subpath "/Library/Developer")
    (subpath "/Applications/Xcode.app")
    (literal "/private/etc/zshenv") (literal "/private/etc/paths")
    (literal "/dev/null") (literal "/dev/urandom") (literal "/dev/random")
    (literal "/dev/zero") (literal "/dev/fd"))
(allow file-write* (subpath (param "WORK")) (literal "/dev/null"))
"#;

/// Launch only in the sandbox. A missing sandbox or invalid profile is a hard
/// failure, never a request to execute the command directly.
pub(crate) fn isolated_check(work: &Path, temp: &Path, command: &str) -> io::Result<Command> {
    let mut process = Command::new("/usr/bin/sandbox-exec");
    process
        .arg("-D")
        .arg(format!(
            "WORK={}",
            work.to_str()
                .ok_or_else(|| io::Error::other(crate::tr::tasks::INVALID_CHECK_PATH.get()))?
        ))
        .args(["-p", PROFILE, SHELL, "-f", "-c", command])
        .env_clear()
        .current_dir(work)
        .env("HOME", temp)
        .env("TMPDIR", temp)
        .env("PWD", work)
        .env("LANG", "en_US.UTF-8")
        .env(
            "PATH",
            "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin",
        )
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("CARGO_NET_OFFLINE", "true")
        .env("CI", "1");
    Ok(process)
}

#[link(name = "proc")]
unsafe extern "C" {
    fn proc_listchildpids(parent: i32, buffer: *mut libc::c_void, size: i32) -> i32;
}

fn child_pids(parent: i32, buffer: &mut [i32; 1024]) -> &[i32] {
    // SAFETY: libproc takes a capacity in bytes, but returns the number of
    // PIDs written. Never inspect a stale slot or an out-of-range count.
    let count = unsafe {
        proc_listchildpids(
            parent,
            buffer.as_mut_ptr().cast(),
            std::mem::size_of_val(buffer) as i32,
        )
    };
    &buffer[..(count.max(0) as usize).min(buffer.len())]
}

/// A terminal job can move to a different process group from its parent shell.
/// Walk only a child owned by Rove, then stop descendants before their parents.
pub(crate) fn terminate_descendants(parent: i32) {
    let own_pid = std::process::id() as i32;
    let mut buffer = [0; 1024];
    if parent <= 1 || !child_pids(own_pid, &mut buffer).contains(&parent) {
        return;
    }
    let mut tree = vec![(own_pid, parent)];
    let mut seen = std::collections::HashSet::from([own_pid, parent]);
    let mut position = 0;
    while position < tree.len() && tree.len() < 4_096 {
        let leader = tree[position].1;
        for &pid in child_pids(leader, &mut buffer) {
            if pid > 1 && seen.insert(pid) {
                tree.push((leader, pid));
                if tree.len() == 4_096 {
                    break;
                }
            }
        }
        position += 1;
    }
    for (leader, pid) in tree.into_iter().skip(1).rev() {
        // Children may exit or be reparented during discovery. Recheck the
        // relationship before signaling, and fail closed on a libproc error.
        if child_pids(leader, &mut buffer).contains(&pid) {
            // SAFETY: the positive PID was reported as a child of this leader.
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn libproc_counts_pids_for_a_single_child() {
        use std::io::{BufRead, BufReader};
        use std::process::Stdio;

        // A private pipe keeps cat alive without relying on process timing.
        let mut shell = Command::new("/bin/sh")
            .env_clear()
            .args(["-c", "exec 3<&0; /bin/cat <&3 >/dev/null & echo $!; wait"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(shell.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let mut buffer = [0; 1024];
        let listed = child_pids(shell.id() as i32, &mut buffer);
        // wait() closes the input pipe, allowing both processes to exit.
        assert!(shell.wait().unwrap().success());
        assert_eq!(listed, [line.trim().parse::<i32>().unwrap()]);
    }

    #[test]
    fn desktop_and_restricted_path_search_preserve_priority() {
        let path = Some(OsStr::new("tools:/custom/bin::/tools"));
        let home = Some(Path::new("/test-home"));
        let desktop = search_path(path, home, None);
        assert_eq!(
            desktop,
            "tools:/custom/bin::/tools:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/test-home/.cargo/bin:/test-home/.local/bin"
        );
        let bins = Some([".local/bin", ".provider"].as_slice());
        let restricted = search_path(path, home, bins);
        assert_eq!(
            restricted,
            "/custom/bin:/tools:/test-home/.local/bin:/test-home/.provider:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin"
        );
        let relative = search_path(path, Some(Path::new("relative")), bins);
        assert!(std::env::split_paths(&relative).all(|p| p.is_absolute()));
    }

    #[test]
    fn checks_require_the_sandbox_and_preserve_arguments() {
        let work = Path::new("/test copy");
        let temp = work.join(".rove-tmp");
        let check = isolated_check(work, &temp, "echo 'a b'").unwrap();
        assert_eq!(check.get_program(), "/usr/bin/sandbox-exec");
        assert_eq!(check.get_current_dir(), Some(work));
        let args: Vec<_> = check.get_args().collect();
        assert_eq!(
            args,
            [
                "-D",
                "WORK=/test copy",
                "-p",
                PROFILE,
                SHELL,
                "-f",
                "-c",
                "echo 'a b'"
            ]
        );
        assert!(PROFILE.contains("(deny network*)"));
        for key in ["HOME", "TMPDIR"] {
            assert!(
                check
                    .get_envs()
                    .any(|(name, val)| name == key && val == Some(temp.as_os_str()))
            );
        }
    }
}
