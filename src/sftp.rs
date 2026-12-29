//! A single SFTP v3 subsystem over OpenSSH pipes. Password prompts run
//! in a separate, short-lived prompt process started by OpenSSH.
pub(crate) mod askpass;
mod edit;
pub(crate) mod permissions;
pub(crate) use edit::RemoteDocument;
mod reconnect;
pub(crate) mod relay;
pub(crate) mod sync;
#[cfg(test)]
pub(crate) mod tests;
mod transfer;
pub(crate) mod trash;
mod wire;

use crate::files::{self, FileEntry};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::{
    Arc, Mutex, MutexGuard, TryLockError,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant, UNIX_EPOCH};
use wire::Wire;

pub(crate) const MAX_PREVIEW_BYTES: u64 = 32 * 1024 * 1024;
const MAX_PATH: usize = 4096;
const MAX_ENTRIES: usize = 100_000;
const MAX_DEPTH: usize = 64;
const CHUNK: usize = 128 * 1024;
static CLEANUP: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Endpoint {
    pub host: String,
    pub user: String,
    /// Zero and an empty user let a configured SSH alias choose its defaults.
    pub port: u16,
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}
fn check(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Acquire) {
        Err(io::Error::new(
            io::ErrorKind::Interrupted,
            crate::tr::sftp::CANCELLED.get(),
        ))
    } else {
        Ok(())
    }
}
fn disconnected() -> io::Error {
    io::Error::new(
        io::ErrorKind::NotConnected,
        crate::tr::sftp::CONNECTION_CLOSED.get(),
    )
}

fn remote_path(path: &Path) -> io::Result<()> {
    if !path.is_absolute()
        || path.as_os_str().as_bytes().contains(&0)
        || path.as_os_str().len() > MAX_PATH
        || path.components().any(|c| matches!(c, Component::ParentDir))
    {
        return Err(invalid(crate::tr::sftp::ABSOLUTE_PATH_REQUIRED.get()));
    }
    Ok(())
}

fn remote_entry(path: &Path) -> io::Result<()> {
    remote_path(path)?;
    if path.file_name().is_none() || path.as_os_str().as_bytes().ends_with(b"/.") {
        return Err(invalid(crate::tr::sftp::ROOT_SELECTION_FORBIDDEN.get()));
    }
    Ok(())
}

// F2 and server trash must act on the row selected by the user. SFTP v3
// exposes no inode, so retain every comparable field from the listing.
#[derive(Clone)]
pub(crate) struct RenameSource {
    path: PathBuf,
    size: u64,
    mode: u32,
    modified: u32,
}

#[derive(Debug)]
pub(crate) struct Unconfirmed;

impl std::fmt::Display for Unconfirmed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(crate::tr::transport_fixes::UNCONFIRMED.get())
    }
}

impl std::error::Error for Unconfirmed {}

fn unconfirmed() -> io::Error {
    io::Error::other(Unconfirmed)
}

fn stale() -> io::Error {
    io::Error::other(crate::tr::remote_trash::STALE.get())
}

impl RenameSource {
    pub(crate) fn prepare(parent: &Path, entry: &FileEntry) -> io::Result<Self> {
        remote_entry(&entry.path)?;
        if entry.path.parent() != Some(parent) {
            return Err(stale());
        }
        let modified = entry
            .modified
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .and_then(|d| u32::try_from(d.as_secs()).ok())
            .ok_or_else(stale)?;
        Ok(Self {
            path: entry.path.clone(),
            size: entry.size,
            mode: entry.mode.ok_or_else(stale)?.get().into(),
            modified,
        })
    }

    fn verify(&self, wire: &mut Wire, path: &Path, cancel: &AtomicBool) -> io::Result<wire::Attr> {
        // Wire::stat is LSTAT. The last component may be a broken symlink.
        let now = wire.stat(path, cancel)?;
        if now.size != Some(self.size)
            || now.mtime != Some(self.modified)
            || now.mode != Some(self.mode)
            || !(now.is_file() || now.is_dir() || now.is_link())
        {
            return Err(stale());
        }
        Ok(now)
    }
}

/// Only a login method and an optional identity path can be persisted.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Login {
    #[default]
    Keys,
    Identity(String),
    Password,
}

impl Login {
    pub(crate) fn validate(&self) -> Result<(), &'static str> {
        if let Self::Identity(path) = self
            && (path.len() > MAX_PATH
                || path.chars().any(char::is_control)
                || path.contains(['%', '$'])
                || !(path.starts_with("~/") || path.starts_with('/'))
                || Path::new(path).file_name().is_none())
        {
            return Err(crate::tr::profiles::INVALID_KEY.get());
        }
        Ok(())
    }
}

fn ssh_command(endpoint: &Endpoint, login: &Login) -> io::Result<Command> {
    transport(endpoint, login, None)
}

/// Request an interactive PTY from the same host, independently of the SFTP
/// transport. No bytes from a local command line are ever sent to this shell.
pub(crate) fn shell_command(
    endpoint: &Endpoint,
    login: &Login,
    directory: &Path,
) -> io::Result<Command> {
    remote_path(directory)?;
    transport(endpoint, login, Some(directory))
}

/// OpenSSH joins all trailing arguments into one command for the login shell.
/// Pass only octal escapes through that shell. A POSIX shell decodes them into
/// one literal path, including quotes, non-UTF-8 bytes and trailing newlines.
/// An inaccessible directory must end the session instead of dropping the
/// user into an unexpected working directory.
fn shell_bootstrap(directory: &Path) -> String {
    use std::fmt::Write as _;
    let mut command = String::from(
        r#"exec /bin/sh -c 'rove_dir=$(printf "%b." "$1") && cd -P "${rove_dir%.}" && exec "${SHELL:-/bin/sh}" -i' rove '"#,
    );
    for byte in directory.as_os_str().as_bytes() {
        write!(command, "\\0{byte:03o}").expect("writing to a String");
    }
    command.push('\'');
    command
}

fn transport(endpoint: &Endpoint, login: &Login, directory: Option<&Path>) -> io::Result<Command> {
    let host = &endpoint.host;
    let user = &endpoint.user;
    if host.is_empty()
        || host.len() > 255
        || host.starts_with('-')
        || matches!(host.as_str(), "." | "..")
        || !(host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            || host.parse::<std::net::Ipv6Addr>().is_ok())
    {
        return Err(invalid(crate::tr::sftp::HOST_REQUIRED.get()));
    }
    if user.len() > 255
        || user.starts_with('-')
        || !user
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-+".contains(&b))
    {
        return Err(invalid(crate::tr::sftp::INVALID_USERNAME.get()));
    }
    let mut command = Command::new(crate::platform::process::SSH);
    if directory.is_some() {
        command.args(["-tt", "-o", "EscapeChar=none"]);
    } else {
        command.args(["-T", "-s", "-o", "RequestTTY=no"]);
    }
    command.args(["-a", "-x"]);
    for option in [
        "StrictHostKeyChecking=yes",
        "UpdateHostKeys=no",
        "ConnectTimeout=12",
        "ConnectionAttempts=1",
        "ServerAliveInterval=20",
        "ServerAliveCountMax=2",
        "ClearAllForwardings=yes",
        "ForwardAgent=no",
        "ForwardX11=no",
        "Tunnel=no",
        "ControlMaster=no",
        "ControlPath=none",
        "ControlPersist=no",
        "PermitLocalCommand=no",
        "ForkAfterAuthentication=no",
        "StdinNull=no",
        "KbdInteractiveAuthentication=no",
        "NumberOfPasswordPrompts=1",
        "AddKeysToAgent=no",
    ] {
        command.args(["-o", option]);
    }
    login.validate().map_err(invalid)?;
    match login {
        Login::Password => {
            command.args([
                "-o",
                "BatchMode=no",
                "-o",
                "PubkeyAuthentication=no",
                "-o",
                "PasswordAuthentication=yes",
                "-o",
                "PreferredAuthentications=password",
            ]);
            askpass::configure(&mut command)?;
        }
        Login::Keys | Login::Identity(_) => {
            command
                .args([
                    "-o",
                    "BatchMode=yes",
                    "-o",
                    "PasswordAuthentication=no",
                    "-o",
                    "PreferredAuthentications=publickey",
                ])
                .env("SSH_ASKPASS_REQUIRE", "never");
            if let Login::Identity(path) = login {
                let key = if let Some(rest) = path.strip_prefix("~/") {
                    crate::platform::paths::user_home()
                        .ok_or_else(|| invalid(crate::tr::profiles::INVALID_KEY.get()))?
                        .join(rest)
                } else {
                    PathBuf::from(path)
                };
                command.args(["-o", "IdentitiesOnly=yes", "-i"]).arg(key);
            }
        }
    }
    if endpoint.port != 0 {
        command.arg("-p").arg(endpoint.port.to_string());
    }
    if !user.is_empty() {
        command.arg("-l").arg(user);
    }
    command.arg("--").arg(host);
    if let Some(directory) = directory {
        command.arg(shell_bootstrap(directory));
        // Keep password prompts parseable without forcing ASCII in the PTY.
        command.env_remove("LC_ALL").env("LC_MESSAGES", "C");
    } else {
        command.arg("sftp").env("LC_ALL", "C");
    }
    Ok(command)
}

#[derive(Clone)]
pub(crate) struct Sftp(Arc<Mutex<Wire>>, Option<reconnect::Connector>);

impl std::fmt::Debug for Sftp {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str("Sftp")
    }
}

impl Sftp {
    pub(crate) fn connect(
        endpoint: &Endpoint,
        login: &Login,
        cancel: &AtomicBool,
    ) -> io::Result<Self> {
        let command = ssh_command(endpoint, login)?;
        let mut session = Self::start(command, cancel)?;
        if !matches!(login, Login::Password) {
            let endpoint = endpoint.clone();
            let login = login.clone();
            session.1 = Some(Arc::new(move || ssh_command(&endpoint, &login)));
        }
        Ok(session)
    }

    fn start(command: Command, cancel: &AtomicBool) -> io::Result<Self> {
        check(cancel)?;
        let wire = Wire::start(command, cancel)?;
        Ok(Self(Arc::new(Mutex::new(wire)), None))
    }

    pub(crate) fn same_session(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    pub(crate) fn is_connected(&self) -> bool {
        match self.0.try_lock() {
            Ok(mut wire) => wire.alive(),
            Err(TryLockError::WouldBlock) => true,
            Err(TryLockError::Poisoned(_)) => false,
        }
    }

    fn lock(&self, cancel: &AtomicBool) -> io::Result<MutexGuard<'_, Wire>> {
        let mut wire = self.exclusive(cancel)?;
        if wire.alive() {
            Ok(wire)
        } else {
            Err(disconnected())
        }
    }

    fn exclusive(&self, cancel: &AtomicBool) -> io::Result<MutexGuard<'_, Wire>> {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            check(cancel)?;
            match self.0.try_lock() {
                Ok(wire) => return Ok(wire),
                Err(TryLockError::Poisoned(_)) => return Err(disconnected()),
                Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20))
                }
                Err(TryLockError::WouldBlock) => {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        crate::tr::sftp::CONNECTION_BUSY.get(),
                    ));
                }
            }
        }
    }

    pub(crate) fn list(
        &self,
        dir: &Path,
        cancel: &AtomicBool,
    ) -> io::Result<(PathBuf, Vec<FileEntry>)> {
        let mut wire = self.lock(cancel)?;
        let dir = if dir.as_os_str().is_empty() || dir == Path::new(".") {
            Path::new(".")
        } else {
            remote_path(dir)?;
            dir
        };
        let root = wire.realpath(dir, cancel)?;
        let names = wire.list(&root, cancel)?;
        drop(wire);
        let mut entries = Vec::with_capacity(names.len());
        for (name, attrs) in names {
            check(cancel)?;
            let path = root.join(&name);
            remote_entry(&path)?;
            let is_dir = attrs.is_dir();
            entries.push(FileEntry {
                identity: None,
                // Keep the listed LSTAT fields for a later guarded rename.
                mode: attrs
                    .mode
                    .and_then(|m| u16::try_from(m).ok())
                    .and_then(std::num::NonZeroU16::new)
                    .filter(|_| attrs.size.is_some()),
                name: name.to_string_lossy().into_owned(),
                is_dir,
                is_symlink: attrs.is_link(),
                size: attrs.size.unwrap_or(0),
                modified: attrs
                    .mtime
                    .map(|n| UNIX_EPOCH + Duration::from_secs(n as u64)),
                kind: files::classify(&path, is_dir),
                path,
            });
        }
        entries.sort_by_cached_key(|e| (!e.is_dir, e.name.to_lowercase(), e.path.clone()));
        Ok((root, entries))
    }

    pub(crate) fn mkdir(&self, path: &Path, cancel: &AtomicBool) -> io::Result<()> {
        remote_entry(path)?;
        let parent = path.parent().ok_or_else(stale)?;
        let mut wire = self.lock(cancel)?;
        wire.mkdir_checked(path, cancel, |wire| {
            trash::directory(wire, parent, false, cancel)
        })?;
        // Never follow a replacement parent, even when the server reported
        // success. SFTP v3 cannot pin a directory across these requests.
        wire.cleanup(|wire| {
            trash::directory(wire, parent, false, &CLEANUP)?;
            trash::directory(wire, path, false, &CLEANUP)
        })
        .map_err(|_| unconfirmed())
    }

    pub(crate) fn rename(
        &self,
        selected: &RenameSource,
        destination: &Path,
        cancel: &AtomicBool,
    ) -> io::Result<()> {
        let source = &selected.path;
        remote_entry(destination)?;
        if source == destination {
            return Ok(());
        }
        if destination.starts_with(source) {
            return Err(invalid(crate::tr::sftp::MOVE_INTO_SELF.get()));
        }
        let parent = source.parent().ok_or_else(stale)?;
        if destination.parent() != Some(parent) {
            return Err(invalid(crate::tr::remote::INVALID_ITEM_NAME.get()));
        }
        let mut wire = self.lock(cancel)?;
        trash::directory(&mut wire, parent, false, cancel)?;
        wire.rename_checked(source, destination, cancel, |wire| {
            selected.verify(wire, source, cancel)?;
            trash::directory(wire, parent, false, cancel)
        })?;
        wire.cleanup(|wire| {
            trash::directory(wire, parent, false, &CLEANUP)?;
            selected.verify(wire, destination, &CLEANUP).map(|_| ())
        })
        .map_err(|_| unconfirmed())
    }
}
