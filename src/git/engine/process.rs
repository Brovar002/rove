use super::*;
use sha2::{Digest, Sha256};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const MAX_BYTES: usize = 8 * 1024 * 1024;
pub(super) type Stamp = [u8; 32];

pub(super) fn hash(bytes: &[u8]) -> Stamp {
    Sha256::digest(bytes).into()
}

pub(super) fn line(bytes: &[u8]) -> Result<&str> {
    std::str::from_utf8(bytes.strip_suffix(b"\n").unwrap_or(bytes))
        .map_err(|_| tr::git::INVALID_ENCODING.get().into())
}

pub(super) fn git(root: &Path) -> Command {
    let mut cmd = super::super::status_command(root);
    cmd.env("GIT_EDITOR", crate::platform::paths::DISABLED_HELPER)
        .env(
            "GIT_SEQUENCE_EDITOR",
            crate::platform::paths::DISABLED_HELPER,
        )
        .env("GIT_ASKPASS", crate::platform::paths::DISABLED_HELPER)
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("LC_ALL", "C");
    for key in [
        "gc.auto=0",
        "maintenance.auto=false",
        "core.quotePath=true",
        "log.showSignature=false",
        "commit.gpgSign=false",
        "core.splitIndex=false",
        "core.pager=cat",
        "color.ui=false",
        "diff.noprefix=false",
        "diff.mnemonicPrefix=false",
        "diff.relative=false",
        "status.relativePaths=false",
        "diff.renames=false",
        "diff.suppressBlankEmpty=false",
        "checkout.guess=false",
        "advice.detachedHead=false",
    ] {
        cmd.args(["-c", key]);
    }
    cmd
}

pub(super) fn stale() -> String {
    tr::git::STALE_SNAPSHOT.get().into()
}

pub(super) fn checked_path(path: &Path) -> Result<()> {
    if path.as_os_str().is_empty()
        || path.components().any(
            |c| !matches!(c,Component::Normal(s) if !s.as_bytes().eq_ignore_ascii_case(b".git")),
        )
    {
        return Err(tr::git::INVALID_PATH.get().into());
    }
    Ok(())
}

pub(super) fn checked(root: &Path) -> Result<()> {
    // Includes and external drivers may load arbitrary commands or config files.
    // Ask only for key names. Honor worktree-specific config restrictions too.
    let keys = run(git(root).args(["config", "--no-includes", "--name-only", "--null", "--list"]))?;
    for bytes in keys.split(|b| *b == 0) {
        let key = String::from_utf8_lossy(bytes).to_ascii_lowercase();
        if key.starts_with("filter.")
            || key.starts_with("include.")
            || key.starts_with("includeif.")
            || (key.starts_with("merge.") && key.ends_with(".driver"))
            || key == "core.alternaterefscommand"
            || key == "core.gitproxy"
            || key == "core.externalcommand"
            || key == "diff.external"
            || (key.starts_with("diff.")
                && (key.ends_with(".command") || key.ends_with(".textconv")))
        {
            return Err(tr::git::UNSUPPORTED_CONFIG.get().into());
        }
    }
    Ok(())
}

pub(super) fn run(cmd: &mut Command) -> Result<Vec<u8>> {
    let (ok, out) = execute(cmd, None, false)?;
    if !ok {
        return Err(problem());
    }
    Ok(out)
}

pub(super) fn attempt(cmd: &mut Command) -> Result<(bool, Vec<u8>)> {
    execute(cmd, None, false)
}

pub(super) fn write(cmd: &mut Command, input: Option<Vec<u8>>) -> Result<()> {
    if !execute(cmd, input, true)?.0 {
        return Err(problem());
    }
    Ok(())
}

pub(super) fn problem() -> String {
    tr::git::OPERATION_FAILED.get().into()
}

fn execute(cmd: &mut Command, input: Option<Vec<u8>>, mutation: bool) -> Result<(bool, Vec<u8>)> {
    let deadline = Instant::now() + Duration::from_secs(if mutation { 120 } else { 10 });
    if input.is_some() {
        cmd.stdin(Stdio::piped());
    }
    let mut child = cmd.spawn().map_err(|e| tr::git::launch_failed(&e))?;
    let writer = child.stdin.take().map(|mut pipe| {
        std::thread::spawn(move || pipe.write_all(input.as_deref().unwrap_or_default()))
    });
    let mut data = Vec::new();
    let mut buf = [0u8; 16384];
    let mut eof = false;
    let mut failure = problem();
    while Instant::now() < deadline {
        if eof {
            match child.try_wait() {
                Ok(Some(status)) => {
                    if let Some(thread) = writer
                        && !matches!(thread.join(), Ok(Ok(())))
                    {
                        return Err(problem());
                    }
                    return match status.code() {
                        Some(0) => Ok((true, data)),
                        Some(1) => Ok((false, data)),
                        _ => Err(problem()),
                    };
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(3)),
                Err(_) => break,
            }
            continue;
        }
        let Some(pipe) = child.stdout.as_mut() else {
            break;
        };
        let mut fd = libc::pollfd {
            fd: pipe.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: fd borrows the open child pipe until read returns.
        let ready = unsafe { libc::poll(&mut fd, 1, 50) };
        if ready == 0
            || (ready < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted)
        {
            continue;
        }
        if ready < 0 {
            break;
        }
        match pipe.read(&mut buf) {
            Ok(0) => eof = true,
            Ok(n) if data.len() + n <= MAX_BYTES => data.extend_from_slice(&buf[..n]),
            Ok(_) => {
                failure = tr::git::OUTPUT_LIMIT.get().into();
                break;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    // status_command creates an isolated process group. The unreaped
    // leader still holds the pid and prevents it from being reused.
    crate::platform::unix::signal_group(child.id() as i32, libc::SIGKILL);
    let _ = child.wait();
    if let Some(thread) = writer {
        let _ = thread.join();
    }
    if Instant::now() >= deadline {
        return Err(tr::git::TIMEOUT.get().into());
    }
    Err(failure)
}

// Commits are unsigned and use identity fields only. Never pass the global
// config to a repository command or expose credential-helper settings.
pub(super) fn with_identity(cmd: &mut Command, root: &Path) -> Result<()> {
    for key in ["user.name", "user.email"] {
        let (found, local) = attempt(git(root).args(["config", "--get", key]))?;
        let config = if found {
            Some(local)
        } else {
            global_identity(root, key)?
        };
        let Some(value) = config else {
            return Err(tr::git::missing_identity(&key));
        };
        let value = line(&value)?.trim();
        if value.is_empty() || value.chars().any(|c| c.is_control()) {
            return Err(stale());
        }
        cmd.arg("-c").arg(format!("{key}={value}"));
    }
    Ok(())
}

fn global_identity(root: &Path, key: &str) -> Result<Option<Vec<u8>>> {
    let Some(home) = crate::platform::paths::user_home() else {
        return Ok(None);
    };
    for file in [home.join(".gitconfig"), home.join(".config/git/config")] {
        if !file.symlink_metadata().is_ok_and(|m| m.is_file()) {
            continue;
        }
        let (exists, data) = attempt(
            super::super::base_command(root)
                .args(["config", "--no-includes", "--file"])
                .arg(&file)
                .args(["--get", key]),
        )?;
        if exists {
            return Ok(Some(data));
        }
    }
    Ok(None)
}
