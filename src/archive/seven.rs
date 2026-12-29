//! Optional reader for encrypted 7z/RAR streams. A single pinned input
//! descriptor and a password pipe go in. Only bounded stdout comes back.
//! The helper never chooses an output name or creates files for Rove.
mod listing;
#[cfg(test)]
mod tests;

use super::{
    BLOCK, Index, MAX_FILE, Password, check, extension, invalid, password_required, safe_path,
};
use crate::{platform::unix, tr::seven as text};
use std::fs::File;
use std::io::{self, Read, Seek, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::FileExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(120);

fn unsupported() -> io::Error {
    invalid(text::UNSUPPORTED.get())
}

fn helper() -> io::Result<&'static Path> {
    // Never use PATH, the active panel or an archive member as a launcher.
    #[cfg(target_os = "macos")]
    const PROGRAMS: &[&str] = &[
        "/opt/homebrew/bin/7zz",
        "/usr/local/bin/7zz",
        "/opt/local/bin/7zz",
        "/usr/bin/7zz",
    ];
    #[cfg(target_os = "linux")]
    const PROGRAMS: &[&str] = &["/usr/bin/7zz", "/usr/bin/7z"];
    if let Some(binary) = PROGRAMS.iter().map(Path::new).find(|p| p.is_file()) {
        return Ok(binary);
    }
    #[cfg(test)]
    if let Some(local) = option_env!("ROVE_TEST_7ZZ")
        .map(Path::new)
        .filter(|path| path.is_absolute() && path.is_file())
    {
        return Ok(local);
    }
    Err(io::Error::new(io::ErrorKind::NotFound, text::MISSING.get()))
}

fn format(file: &File, path: &Path) -> io::Result<&'static str> {
    let mut magic = [0; 8];
    file.read_exact_at(&mut magic, 0)?;
    if extension(path, "7z") && magic.starts_with(b"7z\xbc\xaf\x27\x1c") {
        Ok("-t7z")
    } else if extension(path, "rar") && magic.starts_with(b"Rar!\x1a\x07\x00") {
        Ok("-tRar")
    } else if extension(path, "rar") && magic == *b"Rar!\x1a\x07\x01\x00" {
        Ok("-tRar5")
    } else {
        Err(unsupported())
    }
}

enum Action<'a> {
    List,
    Test,
    Read(&'a Path),
}

fn command(file: &File, path: &Path, action: &Action<'_>) -> io::Result<Command> {
    let kind = format(file, path)?;
    let fd = file.as_raw_fd();
    if fd < 3 {
        return Err(unsupported());
    }
    let mut command = Command::new(helper()?);
    command
        .current_dir("/")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LANG", "C.UTF-8")
        .env("LC_ALL", "C.UTF-8")
        .env("TZ", "UTC")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0);
    match action {
        Action::List => command.args(["l", "-slt", "-ba", "-bso1"]),
        Action::Test => command.args(["t", "-bso0"]),
        Action::Read(_) => command.args(["x", "-so", "-bso0"]),
    };
    command
        .args([
            "-sccUTF-8",
            "-bd",
            "-bsp0",
            "-bse0",
            "-y",
            "-mmt2",
            "-ssc",
            "-spd",
            "-r-",
            kind,
            "--",
        ])
        .arg(format!("/dev/fd/{fd}"));
    if let Action::Read(name) = action {
        let raw = name.to_str().ok_or_else(unsupported)?;
        if safe_path(raw, false)?.as_os_str() != name.as_os_str() {
            return Err(unsupported());
        }
        command.arg(name);
    }
    // SAFETY: the source remains borrowed across spawn. Only the child
    // inherits this read-only descriptor. No allocations occur after fork.
    unsafe {
        command.pre_exec(move || {
            if libc::fcntl(fd, libc::F_SETFD, 0) < 0 {
                return Err(io::Error::last_os_error());
            }
            #[cfg(target_os = "linux")]
            {
                let ram = libc::rlimit {
                    rlim_cur: 768 * 1024 * 1024,
                    rlim_max: 768 * 1024 * 1024,
                };
                if libc::setrlimit(libc::RLIMIT_AS, &ram) != 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    Ok(command)
}

struct Running(Child);
impl Drop for Running {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            unix::signal_group(self.0.id() as i32, libc::SIGKILL);
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn run(
    mut file: &File,
    path: &Path,
    password: &Password,
    action: Action<'_>,
    cancel: &AtomicBool,
    mut consume: impl FnMut(&[u8]) -> io::Result<()>,
) -> io::Result<()> {
    check(cancel)?;
    file.rewind()?;
    let mut child = Running(command(file, path, &action)?.spawn()?);
    let mut stdout = child.0.stdout.take().ok_or_else(unsupported)?;
    unix::nonblocking(stdout.as_raw_fd())?;
    {
        let mut input = child.0.stdin.take().ok_or_else(unsupported)?;
        // A listing with clear headers can finish before reading stdin.
        if let Err(e) = input
            .write_all(password.bytes())
            .and_then(|_| input.write_all(b"\n"))
            && e.kind() != io::ErrorKind::BrokenPipe
        {
            return Err(e);
        }
    }
    let deadline = Instant::now() + TIMEOUT;
    let mut buffer = vec![0u8; BLOCK];
    loop {
        check(cancel)?;
        if Instant::now() >= deadline {
            return Err(io::Error::new(io::ErrorKind::TimedOut, text::TIMEOUT.get()));
        }
        match stdout.read(&mut buffer) {
            Ok(0) => {
                if let Some(status) = child.0.try_wait()? {
                    return if status.success() {
                        Ok(())
                    } else {
                        Err(password_required(true))
                    };
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            Ok(n) => consume(&buffer[..n])?,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                let mut poll = libc::pollfd {
                    fd: stdout.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                // SAFETY: poll borrows one valid structure and the pipe
                // remains open until the loop has completed.
                if unsafe { libc::poll(&mut poll, 1, 50) } < 0 {
                    let error = io::Error::last_os_error();
                    if error.kind() != io::ErrorKind::Interrupted {
                        return Err(error);
                    }
                }
            }
            Err(e) => return Err(e),
        }
    }
}

pub(super) fn index(
    file: &File,
    path: &Path,
    password: &Password,
    cancel: &AtomicBool,
) -> io::Result<Index> {
    let mut listing = listing::Listing::new(file.metadata()?.len());
    run(file, path, password, Action::List, cancel, |bytes| {
        listing.push(bytes)
    })?;
    let index = listing.finish()?;
    // Non-encrypted headers can be listed with any password. Authenticate
    // the payload in test mode only after validating declared size limits.
    run(file, path, password, Action::Test, cancel, |_| {
        Err(unsupported())
    })?;
    Ok(index)
}

pub(super) fn extract(
    file: &File,
    path: &Path,
    password: &Password,
    (member, expected): (&Path, u64),
    out: &mut File,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64),
) -> io::Result<()> {
    if expected > MAX_FILE {
        return Err(unsupported());
    }
    let mut written = 0;
    run(
        file,
        path,
        password,
        Action::Read(member),
        cancel,
        |bytes| {
            written += bytes.len() as u64;
            if written > expected {
                return Err(unsupported());
            }
            out.write_all(bytes)?;
            progress(bytes.len() as u64);
            Ok(())
        },
    )?;
    if written != expected {
        return Err(invalid(crate::tr::archive::TRUNCATED_ENTRY.get()));
    }
    Ok(())
}
