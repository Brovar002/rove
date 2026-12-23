//! File exchange via the desktop's text/uri-list target. Keep the provider
//! in the foreground: ownership loss ends the helper and invalidates a cut.
pub(crate) mod wayland;
use crate::platform::{fs, unix};
use crate::tr::clipboard as tr;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, percent_encode};
use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const PATH: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'/')
    .remove(b'.')
    .remove(b'-')
    .remove(b'_')
    .remove(b'~');
const TARGET: &str = "text/uri-list";
const MAX_BYTES: usize = 8 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_millis(750);

pub(crate) struct Prepared {
    text: String,
    generation: isize,
}

impl Prepared {
    pub(crate) fn new(paths: &[PathBuf]) -> Result<Self, String> {
        let mut text = String::new();
        for path in paths {
            if !valid_entry(path) {
                return Err(tr::ABSOLUTE_PATH_REQUIRED.get().into());
            }
            text.push_str("file://");
            text.extend(percent_encode(path.as_os_str().as_bytes(), PATH));
            text.push_str("\r\n");
            if text.len() > MAX_BYTES - 64 {
                return Err(tr::PREPARATION_FAILED.get().into());
            }
        }
        // A URI-list comment is ignored by other readers. It lets us reject
        // a second owner that offers the same names during a selection change.
        let generation = ((fs::temporary_nonce() as isize) & isize::MAX) | 1;
        text.push_str(&format!("# rove {generation}\r\n"));
        Ok(Self { text, generation })
    }
}

fn valid_entry(path: &Path) -> bool {
    path.is_absolute()
        && path.file_name().is_some()
        && !path.as_os_str().as_bytes().contains(&0)
        && !path.components().any(|c| c == Component::ParentDir)
}

fn parse_uri(value: &str) -> Option<PathBuf> {
    let (scheme, rest) = value.split_once(':')?;
    if !scheme.eq_ignore_ascii_case("file") || rest.contains(['?', '#', '\0']) {
        return None;
    }
    let raw = if let Some(authority) = rest.strip_prefix("//") {
        let slash = authority.find('/')?;
        let host = &authority[..slash];
        if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") {
            return None;
        }
        &authority[slash..]
    } else {
        rest
    };
    for escape in raw.split('%').skip(1) {
        let code = escape.get(..2)?;
        if !code.bytes().all(|b| b.is_ascii_hexdigit()) || code.eq_ignore_ascii_case("2f") {
            return None;
        }
    }
    let bytes = percent_decode_str(raw.trim_end_matches('/')).collect();
    let path = PathBuf::from(OsString::from_vec(bytes));
    valid_entry(&path).then_some(path)
}

#[derive(Clone, Copy)]
enum Desktop {
    Wayland,
    X11,
}

impl Desktop {
    fn detect() -> Option<Self> {
        let available = |key| std::env::var_os(key).is_some_and(|s| !s.is_empty());
        if available("WAYLAND_DISPLAY") {
            Some(Self::Wayland)
        } else if available("DISPLAY") && Path::new("/usr/bin/xclip").is_file() {
            Some(Self::X11)
        } else {
            None
        }
    }

    fn command(self, write: bool) -> Command {
        let mut command = match self {
            Self::Wayland => {
                let mut cmd = Command::new(if write {
                    "/usr/bin/wl-copy"
                } else {
                    "/usr/bin/wl-paste"
                });
                cmd.args([
                    if write {
                        "--foreground"
                    } else {
                        "--no-newline"
                    },
                    "--type",
                    TARGET,
                ]);
                cmd
            }
            Self::X11 => {
                let mut cmd = Command::new("/usr/bin/xclip");
                cmd.args(["-selection", "clipboard", "-target", TARGET]);
                if write {
                    cmd.args(["-quiet", "-in"]);
                } else {
                    cmd.arg("-out");
                }
                cmd
            }
        };
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        command
    }

    fn write(self, data: &[u8]) -> io::Result<Helper> {
        let mut child = Helper(self.command(true).stdin(Stdio::piped()).spawn()?);
        let mut input = child.0.stdin.take().ok_or(io::ErrorKind::BrokenPipe)?;
        unix::nonblocking(input.as_raw_fd())?;
        let deadline = Instant::now() + TIMEOUT;
        let mut remaining = data;
        while !remaining.is_empty() {
            let count = bounded(deadline, || input.write(remaining))?;
            if count == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            remaining = &remaining[count..];
        }
        drop(input);
        // Both tools must stay alive to serve a clipboard selection.
        std::thread::sleep(Duration::from_millis(12));
        if child.0.try_wait()?.is_some() {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        Ok(child)
    }

    fn read(self) -> io::Result<String> {
        let mut child = Helper(self.command(false).stdout(Stdio::piped()).spawn()?);
        let mut output = child.0.stdout.take().ok_or(io::ErrorKind::BrokenPipe)?;
        unix::nonblocking(output.as_raw_fd())?;
        let deadline = Instant::now() + TIMEOUT;
        let mut data = Vec::new();
        let mut buffer = [0; 16 * 1024];
        loop {
            let count = bounded(deadline, || output.read(&mut buffer))?;
            if count == 0 {
                break;
            }
            if data.len() + count > MAX_BYTES {
                return Err(io::ErrorKind::InvalidData.into());
            }
            data.extend_from_slice(&buffer[..count]);
        }
        let status = bounded(deadline, || {
            child.0.try_wait()?.ok_or(io::ErrorKind::WouldBlock.into())
        })?;
        if !status.success() {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        String::from_utf8(data).map_err(|_| io::ErrorKind::InvalidData.into())
    }
}

// A stalled selection owner must never leave the UI waiting indefinitely.
fn bounded<T>(deadline: Instant, mut operation: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    while Instant::now() < deadline {
        match operation() {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(1));
            }
            result => return result,
        }
    }
    Err(io::ErrorKind::TimedOut.into())
}

struct Helper(Child);
impl Drop for Helper {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

enum Provider {
    Helper(Helper),
    Native(std::sync::Arc<str>),
}
static OWNER: Mutex<Option<(isize, Provider)>> = Mutex::new(None);

fn owner() -> std::sync::MutexGuard<'static, Option<(isize, Provider)>> {
    OWNER.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) struct Board {
    desktop: Desktop,
    unowned: isize,
    #[cfg(test)]
    private: Option<std::cell::RefCell<Option<Prepared>>>,
}

impl Board {
    pub(crate) fn system() -> Result<Self, String> {
        static EXTERNAL: AtomicIsize = AtomicIsize::new(-1);
        static DESKTOP: OnceLock<Option<Desktop>> = OnceLock::new();
        let desktop = DESKTOP
            .get_or_init(Desktop::detect)
            .ok_or_else(|| tr::UNAVAILABLE.get().to_owned())?;
        Ok(Self {
            desktop,
            // A helper can exit just before write_to reads the generation.
            // Never authorize a subsequent move with a shared sentinel.
            unowned: EXTERNAL.fetch_sub(1, Ordering::Relaxed),
            #[cfg(test)]
            private: None,
        })
    }

    pub(crate) fn generation(&self) -> isize {
        #[cfg(test)]
        if let Some(private) = &self.private {
            return private.borrow().as_ref().map_or(0, |item| item.generation);
        }
        // Called during rendering. Never start a reader or fetch the contents here.
        let mut current = owner();
        if let Some((generation, provider)) = current.as_mut() {
            let Provider::Helper(child) = provider else {
                return *generation;
            };
            match child.0.try_wait() {
                Ok(None) => return *generation,
                Err(_) => return self.unowned,
                Ok(Some(_)) => {}
            }
        }
        *current = None;
        self.unowned
    }

    pub(crate) fn publish(&self, item: Prepared) -> Result<(), String> {
        #[cfg(test)]
        if let Some(private) = &self.private {
            private.replace(Some(item));
            return Ok(());
        }
        let helper = self
            .desktop
            .write(item.text.as_bytes())
            .map_err(|_| tr::COPY_FAILED.get().to_owned())?;
        // Reaping the previous provider may wait for a process. Do it on
        // this worker after releasing the lock used by render-time refresh.
        let previous = owner().replace((item.generation, Provider::Helper(helper)));
        drop(previous);
        Ok(())
    }

    fn contents(&self) -> String {
        #[cfg(test)]
        if let Some(private) = &self.private {
            return private
                .borrow()
                .as_ref()
                .map_or_else(String::new, |p| p.text.clone());
        }
        let start = match owner().as_ref() {
            Some((_, Provider::Native(text))) => return text.to_string(),
            Some((generation, _)) => Some(*generation),
            None => None,
        };
        // Failing to read the offer proves nothing about its ownership.
        // Never feed partial bytes to the parser or kill a newer provider.
        let Ok(text) = self.desktop.read() else {
            return String::new();
        };
        let mut current = owner();
        if let Some((generation, _)) = current.as_ref()
            && Some(*generation) == start
            && !text.is_empty()
            && !text.ends_with(&format!("# rove {generation}\r\n"))
        {
            let previous = current.take();
            drop(current);
            drop(previous);
        }
        text
    }

    pub(crate) fn paths(&self) -> impl Iterator<Item = PathBuf> {
        self.contents()
            .lines()
            .filter_map(parse_uri)
            .collect::<Vec<_>>()
            .into_iter()
    }

    #[cfg(test)]
    pub(crate) fn private() -> Self {
        Self {
            desktop: Desktop::X11,
            unowned: -1,
            private: Some(std::cell::RefCell::new(None)),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_private(run: impl FnOnce(&Self)) {
        run(&Self::private());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStringExt;

    #[test]
    fn private_file_lists_preserve_raw_names_and_get_unique_generations() {
        let paths = [
            PathBuf::from("/tmp/Отчёт 100% #1 ? 🦀.txt"),
            PathBuf::from(OsString::from_vec(b"/tmp/name-\xff\n%2F".to_vec())),
        ];
        Board::with_private(|board| {
            let item = Prepared::new(&paths).unwrap();
            assert!(item.text.contains("%FF%0A%252F\r\n"));
            board.publish(item).unwrap();
            let first = board.generation();
            assert_eq!(board.paths().collect::<Vec<_>>(), paths);
            board.publish(Prepared::new(&paths).unwrap()).unwrap();
            assert_ne!(board.generation(), first);
            assert!(Prepared::new(&[PathBuf::from("invalid")]).is_err());
            assert_eq!(board.paths().collect::<Vec<_>>(), paths);
        });
    }

    #[test]
    fn only_unambiguous_local_file_uris_are_accepted() {
        assert_eq!(
            parse_uri("file://localhost/tmp/a%20b/"),
            Some(PathBuf::from("/tmp/a b"))
        );
        for invalid in [
            "# comment",
            "file://elsewhere/tmp/f",
            "file:relative",
            "file:///",
            "file:///tmp/%2e%2e/f",
            "file:///tmp/%00",
            "file:///tmp/%2f",
            "file:///tmp/bad%",
            "file:///tmp/f?q",
            "file:///tmp/f#part",
            "https://example.test/a",
        ] {
            assert!(parse_uri(invalid).is_none(), "{invalid}");
        }
    }

    #[test]
    fn stalled_owner_has_a_deadline() {
        assert_eq!(
            bounded::<()>(Instant::now(), || unreachable!())
                .unwrap_err()
                .kind(),
            io::ErrorKind::TimedOut
        );
    }
}
