//! Read-only Git branch and badges. Work is scheduled by directory refreshes, never by
//! painting a row. In particular there is no timer running in an idle panel.
mod controller;
pub(crate) mod engine;
pub(crate) mod screen;
use crate::app::Rove;
use gpui::{Context, Timer};
use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

const QUIET: Duration = Duration::from_millis(130);
const INTERVAL: Duration = Duration::from_millis(1200);
const DEADLINE: Duration = Duration::from_secs(3);
const MAX_OUTPUT: usize = 8 * 1024 * 1024;
type Marks = HashMap<OsString, Mark>;

// Strongest status wins when multiple descendants map to a single folder.
#[derive(Clone, Copy, PartialOrd, Ord, PartialEq, Eq, Debug)]
enum Mark {
    Untracked,
    Added,
    Deleted,
    Modified,
    Conflict,
}

impl Mark {
    fn from_xy(x: u8, y: u8) -> Option<Self> {
        Some(match (x, y) {
            (b'?', b'?') => Self::Untracked,
            (b'U', _) | (_, b'U') | (b'A', b'A') | (b'D', b'D') => Self::Conflict,
            (_, b'D') | (b'D', _) => Self::Deleted,
            (_, b'M' | b'T') | (b'M' | b'T', _) => Self::Modified,
            (b'A' | b'R' | b'C', _) | (_, b'A' | b'R' | b'C') => Self::Added,
            _ => return None,
        })
    }

    fn badge(self) -> (&'static str, u32) {
        match self {
            Self::Untracked => ("?", 0x92a6b5),
            Self::Added => ("A", 0x91cda1),
            Self::Deleted => ("D", 0xe7a1a1),
            Self::Modified => ("M", 0xd8bc80),
            Self::Conflict => ("!", 0xff827a),
        }
    }
}

#[derive(Default)]
pub(crate) struct GitState {
    folder: PathBuf,
    marks: Marks,
    branch: Option<String>,
    worker: Option<Arc<AtomicBool>>,
    started: Option<Instant>,
    again: bool,
}

impl Drop for GitState {
    fn drop(&mut self) {
        if let Some(worker) = &self.worker {
            worker.store(true, Ordering::Release);
        }
    }
}

impl GitState {
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn branch(&self) -> Option<&str> {
        self.branch.as_deref()
    }

    pub fn badge(&self, path: &Path) -> Option<(&'static str, u32)> {
        if self.marks.is_empty() || path.parent()? != self.folder {
            return None;
        }
        self.marks.get(path.file_name()?).map(|mark| mark.badge())
    }
}

impl Rove {
    pub fn refresh_git(&mut self, pane: usize, cx: &mut Context<Self>) {
        if self.quitting {
            return;
        }
        let tab = self.panes[pane].tab_mut();
        if tab.remote.is_some() || tab.archive.is_some() || tab.error.is_some() {
            tab.git.clear();
            return;
        }
        if tab.git.folder != tab.path {
            tab.git.clear();
            tab.git.folder = tab.path.clone();
        }
        if tab.git.worker.is_some() {
            tab.git.again = true;
            return;
        }
        let id = tab.id;
        let cancel = Arc::new(AtomicBool::new(false));
        tab.git.worker = Some(cancel.clone());
        let delay = tab.git.started.map_or(QUIET, |time| {
            QUIET.max(INTERVAL.saturating_sub(time.elapsed()))
        });
        cx.spawn(async move |entity, cx| {
            Timer::after(delay).await;
            if cancel.load(Ordering::Acquire) {
                return;
            }
            let Ok(Some(folder)) = entity.update(cx, |this, _| {
                for side in &mut this.panes {
                    let visible = side.tab().id == id;
                    if let Some(tab) = side.tabs.iter_mut().find(|t| t.id == id) {
                        if !visible
                            || this.quitting
                            || tab.remote.is_some()
                            || tab.archive.is_some()
                            || tab.path != tab.git.folder
                        {
                            tab.git.clear();
                            return None;
                        }
                        // Refreshes during the debounce are covered by this read.
                        tab.git.again = false;
                        tab.git.started = Some(Instant::now());
                        return Some(tab.path.clone());
                    }
                }
                None
            }) else {
                return;
            };
            let flag = cancel.clone();
            let (marks, branch) = cx
                .background_executor()
                .spawn(async move { read_status(&folder, &flag).unwrap_or_default() })
                .await;
            if cancel.load(Ordering::Acquire) {
                return;
            }
            let _ = entity.update(cx, |this, cx| {
                for (pane, side) in this.panes.iter_mut().enumerate() {
                    let visible = side.tab().id == id;
                    let Some(tab) = side.tabs.iter_mut().find(|t| t.id == id) else {
                        continue;
                    };
                    if !visible
                        || this.quitting
                        || tab.remote.is_some()
                        || tab.archive.is_some()
                        || tab.path != tab.git.folder
                    {
                        tab.git.clear();
                        break;
                    }
                    tab.git.worker = None;
                    if tab.git.branch != branch || tab.git.marks != marks {
                        tab.git.branch = branch;
                        tab.git.marks = marks;
                        cx.notify();
                    }
                    if tab.git.again {
                        this.refresh_git(pane, cx);
                    }
                    break;
                }
            });
        })
        .detach();
    }
}

// Porcelain v1 -z puts the branch in a separate NUL-terminated record.
// Never decode the path records as text: Git permits arbitrary filename bytes.
fn split_branch(bytes: &[u8]) -> (Option<&str>, &[u8]) {
    let Some(header) = bytes.strip_prefix(b"## ") else {
        return (None, bytes);
    };
    let Some(end) = header.iter().position(|&b| b == 0) else {
        return (None, bytes);
    };
    let branch = std::str::from_utf8(&header[..end]).ok().and_then(|line| {
        let name = line
            .strip_prefix("No commits yet on ")
            .or_else(|| line.strip_prefix("Initial commit on "))
            .unwrap_or(line);
        // "HEAD (no branch)" identifies a detached checkout. Neither
        // ASCII spaces nor ".." are valid inside a Git branch name.
        if name.starts_with("HEAD (") {
            return Some("HEAD");
        }
        let name = name.split_once("...").map_or(name, |(local, _)| local);
        (!name.is_empty() && !name.contains(' ') && !name.chars().any(char::is_control))
            .then_some(name)
    });
    (branch, &header[end + 1..])
}

fn parse_status(bytes: &[u8], relative: &Path) -> Marks {
    let mut marks = Marks::new();
    for record in bytes.split(|&byte| byte == 0) {
        let [x, y, b' ', name @ ..] = record else {
            continue;
        };
        let Some(mark) = Mark::from_xy(*x, *y) else {
            continue;
        };
        // With -z and --no-renames each record contains one raw, repository-
        // relative path. Whitespace, newlines and non-UTF-8 bytes are legal.
        let path = Path::new(std::ffi::OsStr::from_bytes(name));
        let Ok(inner) = path.strip_prefix(relative) else {
            continue;
        };
        let Some(Component::Normal(child)) = inner.components().next() else {
            continue;
        };
        if let Some(existing) = marks.get_mut(child) {
            *existing = (*existing).max(mark);
        } else {
            marks.insert(child.to_os_string(), mark);
        }
    }
    marks
}

fn repo_root(path: &Path) -> Option<&Path> {
    for directory in path.ancestors() {
        if directory.file_name().is_some_and(|s| s == ".git") {
            return None;
        }
        match directory.join(".git").symlink_metadata() {
            Ok(meta) if meta.is_dir() || meta.is_file() => return Some(directory),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            _ => return None,
        }
    }
    None
}

fn recovery_excludes() -> Option<&'static std::ffi::OsStr> {
    static SETTING: std::sync::OnceLock<Option<OsString>> = std::sync::OnceLock::new();
    SETTING
        .get_or_init(|| {
            let exe = std::env::current_exe().ok()?;
            let manifest = std::env::var_os("CARGO_MANIFEST_DIR").map(PathBuf::from);
            let path = crate::platform::paths::git_excludes_path(&exe, manifest.as_deref())?;
            let rules = crate::platform::paths::GIT_RULES;
            let meta = path.symlink_metadata().ok()?;
            if !meta.is_file()
                || meta.len() != rules.len() as u64
                || std::fs::read(&path).ok()?.as_slice() != rules
            {
                return None;
            }
            let mut arg = OsString::from("core.excludesFile=");
            arg.push(path);
            Some(arg)
        })
        .as_deref()
}

fn base_command(root: &Path) -> Command {
    // Git silently ignores a missing excludes file, including during stash.
    let excludes = recovery_excludes();
    let mut git = Command::new(if excludes.is_some() {
        crate::platform::paths::GIT
    } else {
        crate::platform::paths::DISABLED_HELPER
    });
    git.current_dir(root)
        .env_clear()
        .env("PATH", crate::platform::paths::SYSTEM_PATH)
        .env("HOME", crate::platform::paths::GIT_HOME)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .args(["--no-pager", "--literal-pathspecs"]);
    for setting in [
        "credential.helper=",
        "core.hooksPath=/dev/null",
        "core.fsmonitor=false",
        "core.untrackedCache=false",
        "core.attributesFile=/dev/null",
        "protocol.allow=never",
        "submodule.recurse=false",
    ] {
        git.args(["-c", setting]);
    }
    if let Some(excludes) = excludes {
        git.arg("-c").arg(excludes);
    }
    git
}

fn status_command(root: &Path) -> Command {
    let mut git = base_command(root);
    git.env("GIT_DIR", root.join(".git"))
        .env("GIT_WORK_TREE", root);
    git
}

fn read_status(folder: &Path, cancel: &AtomicBool) -> Option<(Marks, Option<String>)> {
    let root = repo_root(folder)?;
    let relative = folder.strip_prefix(root).ok()?;
    let deadline = Instant::now() + DEADLINE;
    // A configured clean/process filter can execute arbitrary programs even
    // during a read-only status check. Skip repos with external filters or
    // config includes. Ask for names only and ignore system/user settings.
    let keys = capture(
        status_command(root).args(["config", "--no-includes", "--name-only", "--null", "--list"]),
        cancel,
        deadline,
        128 * 1024,
    )?;
    if keys.split(|&b| b == 0).any(|key| {
        key.starts_with(b"filter.")
            || key.starts_with(b"include.")
            || key.starts_with(b"includeif.")
    }) {
        return None;
    }
    let status = |untracked: &str| {
        capture(
            status_command(root)
                .env("LC_ALL", "C")
                .args([
                    "status",
                    "--porcelain=v1",
                    "--branch",
                    "--no-ahead-behind",
                    "-z",
                    "--no-renames",
                    untracked,
                    "--ignore-submodules=dirty",
                    "--",
                ])
                .arg(if relative.as_os_str().is_empty() {
                    Path::new(".")
                } else {
                    relative
                }),
            cancel,
            deadline,
            MAX_OUTPUT,
        )
    };
    let mut bytes = status("--untracked-files=normal")?;
    // Git collapses a wholly untracked folder to one record for the
    // folder itself. Expand only this case, under the same deadline.
    if !relative.as_os_str().is_empty()
        && split_branch(&bytes)
            .1
            .strip_prefix(b"?? ")
            .and_then(|line| line.strip_suffix(b"/\0"))
            == Some(relative.as_os_str().as_bytes())
    {
        bytes = status("--untracked-files=all")?;
    }
    let (branch, records) = split_branch(&bytes);
    Some((parse_status(records, relative), branch.map(str::to_owned)))
}

// Read stdout as it becomes available, bounding both memory and elapsed
// time. A slow or oversized repository simply shows no badges.
fn capture(
    cmd: &mut Command,
    cancel: &AtomicBool,
    deadline: Instant,
    limit: usize,
) -> Option<Vec<u8>> {
    let active = || !cancel.load(Ordering::Acquire) && Instant::now() < deadline;
    if !active() {
        return None;
    }
    let mut child = cmd.spawn().ok()?;
    let mut data = Vec::new();
    let mut buffer = [0; 16384];
    let mut eof = false;
    while active() {
        if eof {
            match child.try_wait() {
                Ok(Some(status)) => return status.success().then_some(data),
                Ok(None) => std::thread::sleep(Duration::from_millis(5)),
                Err(_) => break,
            }
            continue;
        }
        let Some(pipe) = child.stdout.as_mut() else {
            break;
        };
        let mut poll_fd = libc::pollfd {
            fd: pipe.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: this is a single initialized pollfd borrowing a live pipe.
        let ready = unsafe { libc::poll(&mut poll_fd, 1, 50) };
        if ready == 0
            || (ready < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted)
        {
            continue;
        }
        if ready < 0 {
            break;
        }
        match pipe.read(&mut buffer) {
            Ok(0) => eof = true,
            Ok(n) if data.len() + n <= limit => data.extend_from_slice(&buffer[..n]),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            _ => break,
        }
    }
    // The unreaped child leads a private process group.
    crate::platform::unix::signal_group(child.id() as i32, libc::SIGKILL);
    let _ = child.wait();
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::ffi::OsStringExt;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn branch_header_handles_clean_tracking_unborn_and_detached_states() {
        for (status, expected) in [
            ("## main\0", "main"),
            (
                "## feature/ветка...origin/feature/ветка [ahead 2, behind 1]\0",
                "feature/ветка",
            ),
            ("## topic...origin/topic [gone]\0", "topic"),
            ("## No commits yet on trunk\0", "trunk"),
            ("## Initial commit on main\0", "main"),
            ("## HEAD (no branch)\0", "HEAD"),
        ] {
            let (branch, records) = split_branch(status.as_bytes());
            assert_eq!(branch, Some(expected));
            assert!(records.is_empty());
        }
    }

    #[test]
    fn branch_header_never_consumes_or_decodes_filename_bytes() {
        let paths = b"?? ## src/\xff\0 M a\nb\0";
        assert_eq!(split_branch(paths), (None, paths.as_slice()));
        for (header, expected) in [
            (b"## main...origin/main\0".as_slice(), Some("main")),
            (b"## \xff\0", None),
            (b"## \0", None),
            (b"## a\nb\0", None),
        ] {
            let raw = [header, paths].concat();
            assert_eq!(split_branch(&raw), (expected, paths.as_slice()));
        }
    }

    #[test]
    fn folds_descendants_and_keeps_filename_bytes() {
        let changes = parse_status(
            b"?? src/a/subpath/\0 M src/a/file\0A  src/b\n c\0 D src/gone/item\0UU src/a/f\0?? src/\xff\0?? src2/other\0?? src/../outside\0",
            Path::new("src"),
        );
        assert_eq!(changes.len(), 4);
        assert_eq!(changes[&OsString::from("a")], Mark::Conflict);
        assert_eq!(changes[&OsString::from("b\n c")], Mark::Added);
        assert_eq!(changes[&OsString::from("gone")], Mark::Deleted);
        assert_eq!(changes[&OsString::from_vec(vec![255])], Mark::Untracked);
    }

    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(1);
            let path = std::env::temp_dir().join(format!(
                "rove-git-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            Self(path.canonicalize().unwrap())
        }
        fn run(&self, arguments: &[&str]) {
            assert!(
                base_command(&self.0)
                    .args(arguments)
                    .status()
                    .unwrap()
                    .success()
            );
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn local_repository_scans_are_read_only_scoped_and_skip_filters() {
        let repo = Fixture::new();
        repo.run(&["init", "-q", "--template=", "--initial-branch=main", "."]);
        let root = &repo.0;
        let cancel = AtomicBool::new(false);
        let (marks, branch) = read_status(root, &cancel).unwrap();
        assert!(marks.is_empty());
        assert_eq!(branch.as_deref(), Some("main"));
        let sub = root.join("a[1]");
        fs::create_dir(&sub).unwrap();
        fs::write(sub.join("changed"), "before").unwrap();
        fs::write(root.join("new"), "new").unwrap();
        repo.run(&["add", "--", "."]);
        let index = root.join(".git/index");
        let original = fs::read(&index).unwrap();
        fs::write(sub.join("changed"), "after").unwrap();
        fs::write(sub.join("unknown"), "untracked").unwrap();
        let (marks, branch) = read_status(root, &cancel).unwrap();
        assert_eq!(branch.as_deref(), Some("main"));
        assert_eq!(marks[&OsString::from("new")], Mark::Added);
        assert_eq!(marks[&OsString::from("a[1]")], Mark::Modified);
        let (marks, _) = read_status(&sub, &cancel).unwrap();
        assert_eq!(marks.len(), 2);
        assert_eq!(marks[&OsString::from("unknown")], Mark::Untracked);
        assert_eq!(marks[&OsString::from("changed")], Mark::Modified);
        let unknown = root.join("new folder");
        fs::create_dir(&unknown).unwrap();
        fs::write(unknown.join("inside"), "new").unwrap();
        let (marks, branch) = read_status(&unknown, &cancel).unwrap();
        assert_eq!(branch.as_deref(), Some("main"));
        assert_eq!(marks[&OsString::from("inside")], Mark::Untracked);
        assert_eq!(fs::read(index).unwrap(), original);
        assert!(read_status(&sub, &AtomicBool::new(true)).is_none());
        repo.run(&["config", "--local", "filter.custom.clean", "false"]);
        assert!(read_status(root, &cancel).is_none());
    }
}
