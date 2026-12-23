//! Offline Git operations for the full-screen repository view. Call on the
//! background executor. Every mutation rechecks the inspected repository state.
mod patch;
mod process;
mod resolve;
#[cfg(test)]
mod tests;

use crate::tr;
use process::{Stamp, attempt, checked, checked_path, git, hash, line, run, stale};
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

pub use patch::diff;
pub use resolve::conflict;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Snapshot {
    pub root: PathBuf,
    pub branch: String,
    pub changes: Vec<Change>,
    pub branches: Vec<String>,
    pub stashes: Vec<Stash>,
    head: Option<String>,
    index: Stamp,
    git_dir: PathBuf,
    pub merging: bool,
    special: bool,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Change {
    pub path: PathBuf,
    pub code: char,
    pub staged: bool,
    pub conflict: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Stash {
    pub id: String,
    pub label: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Commit {
    pub id: String,
    pub title: String,
    pub author: String,
    pub date: String,
    path: PathBuf,
    previous: Option<PathBuf>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Diff {
    pub text: String,
    pub hunks: Vec<Hunk>,
    signature: Stamp,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Hunk {
    pub title: String,
    pub text: String,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Conflict {
    pub ours: String,
    pub theirs: String,
    pub worktree: String,
    ours_mode: u32,
    theirs_mode: u32,
    stamp: Stamp,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Side {
    Ours,
    Theirs,
    Manual,
}

#[derive(Clone, Debug)]
pub enum Action {
    Toggle(Change, Diff, Option<usize>),
    Commit(String),
    Switch(String),
    SaveStash(String),
    ApplyStash(Stash),
    Resolve(Change, Conflict, Side),
}

type Result<T> = std::result::Result<T, String>;
use process::write;
use std::fs;
use std::os::unix::fs::MetadataExt;

fn clean_path(base: &Snapshot, file: &Path) -> Result<PathBuf> {
    let relative = if file.is_absolute() {
        file.strip_prefix(&base.root).map_err(|_| stale())?
    } else {
        file
    };
    checked_path(relative)?;
    Ok(relative.to_path_buf())
}

fn valid_oid(id: &str) -> bool {
    matches!(id.len(), 40 | 64) && id.bytes().all(|b| b.is_ascii_hexdigit())
}

fn relative_records(bytes: &[u8]) -> Result<Vec<Change>> {
    let mut changes = Vec::new();
    for row in bytes.split(|&b| b == 0).filter(|r| !r.is_empty()) {
        let [x, y, b' ', name @ ..] = row else {
            return Err(stale());
        };
        let path = Path::new(OsStr::from_bytes(name)).to_owned();
        checked_path(&path)?;
        if *x == b'U' || *y == b'U' || matches!((*x, *y), (b'A', b'A') | (b'D', b'D')) {
            changes.push(Change {
                path,
                code: 'U',
                staged: false,
                conflict: true,
            });
        } else {
            for (code, staged) in [(*x, true), (*y, false)] {
                if code != b' ' && !(staged && code == b'?') {
                    changes.push(Change {
                        path: path.clone(),
                        code: char::from(code),
                        staged,
                        conflict: false,
                    });
                }
            }
        }
        if changes.len() > 50_000 {
            return Err(tr::git::CHANGE_LIMIT.get().into());
        }
    }
    changes.sort_by_key(|c| (!c.conflict, c.staged));
    Ok(changes)
}

pub fn snapshot(folder: &Path) -> Result<Snapshot> {
    let folder = folder.canonicalize().map_err(|_| stale())?;
    let root = super::repo_root(&folder)
        .ok_or_else(|| tr::git::OUTSIDE_REPOSITORY.get().to_owned())?
        .to_owned();
    checked(&root)?;
    let dir = run(git(&root).args(["rev-parse", "--absolute-git-dir"]))?;
    let git_dir = PathBuf::from(OsStr::from_bytes(dir.strip_suffix(b"\n").unwrap_or(&dir)));
    if !git_dir.is_absolute() || !git_dir.is_dir() {
        return Err(stale());
    }
    let (exists, out) = attempt(git(&root).args(["rev-parse", "--verify", "--quiet", "HEAD"]))?;
    let head = if exists {
        let id = line(&out)?;
        if !valid_oid(id) {
            return Err(stale());
        }
        Some(id.to_owned())
    } else {
        None
    };
    let (attached, current) = attempt(git(&root).args(["symbolic-ref", "-q", "--short", "HEAD"]))?;
    let branch = if attached {
        line(&current)?.to_owned()
    } else {
        format!("HEAD · {}", head.as_ref().map_or("?", |id| &id[..8]))
    };
    let changes = relative_records(&run(git(&root).args([
        "status",
        "--porcelain=v1",
        "-z",
        "--no-renames",
        "--untracked-files=all",
        "--ignore-submodules=dirty",
    ]))?)?;
    let refs = run(git(&root).args([
        "for-each-ref",
        "--format=%(refname:lstrip=2)%00%(objectname)",
        "refs/heads/",
    ]))?;
    let branches = line(&refs)?
        .lines()
        .filter_map(|s| s.split_once('\0'))
        .map(|(name, _)| name.to_owned())
        .collect();
    let stash = run(git(&root).args([
        "stash",
        "list",
        "--max-count=300",
        "--format=%H%x00%cs%x00%gs",
    ]))?;
    let stashes = String::from_utf8_lossy(&stash)
        .lines()
        .filter_map(|line| {
            let mut fields = line.splitn(3, '\0');
            let id = fields.next()?.to_owned();
            if !valid_oid(&id) {
                return None;
            }
            Some(Stash {
                id,
                label: format!("{}  {}", fields.next()?, fields.next()?),
            })
        })
        .collect();
    let merging = git_dir.join("MERGE_HEAD").exists();
    let special = [
        "rebase-apply",
        "rebase-merge",
        "sequencer",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "BISECT_LOG",
    ]
    .iter()
    .any(|name| git_dir.join(name).exists());
    let index = repository_stamp(&root, &git_dir, &changes, &refs)?;
    Ok(Snapshot {
        root,
        branch,
        changes,
        branches,
        stashes,
        head,
        index,
        git_dir,
        merging,
        special,
    })
}

fn repository_stamp(root: &Path, git_dir: &Path, changes: &[Change], refs: &[u8]) -> Result<Stamp> {
    use sha2::{Digest, Sha256};
    let mut digest = Sha256::new();
    digest.update(refs);
    for file in [
        git_dir.join("index"),
        git_dir.join("MERGE_HEAD"),
        git_dir.join("config"),
    ]
    .into_iter()
    .chain(changes.iter().map(|c| root.join(&c.path)))
    {
        match file.symlink_metadata() {
            Ok(meta) => {
                for field in [
                    meta.dev(),
                    meta.ino(),
                    meta.size(),
                    meta.mtime() as _,
                    meta.mtime_nsec() as _,
                    meta.ctime() as _,
                    meta.ctime_nsec() as _,
                    meta.mode() as u64,
                ] {
                    digest.update(field.to_be_bytes());
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => digest.update([0]),
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(digest.finalize().into())
}

pub fn history(base: &Snapshot, file: &Path) -> Result<Vec<Commit>> {
    if base.head.is_none() {
        return Ok(vec![]);
    }
    let path = clean_path(base, file)?;
    checked(&base.root)?;
    let data = run(git(&base.root)
        .args([
            "log",
            "--follow",
            "-M",
            "-z",
            "--name-status",
            "--no-show-signature",
            "--no-ext-diff",
            "--no-textconv",
            "-n",
            "250",
            "--format=%x00%H%x00%cs%x00%an%x00%s",
            "--",
        ])
        .arg(&path))?;
    // The empty field starts a commit. Name-status fields use raw path bytes
    // and let us follow each rename back to the filename at that revision.
    let mut fields = data.split(|b| *b == 0).peekable();
    let mut output = Vec::new();
    let mut current = path;
    while let Some(boundary) = fields.next() {
        if !boundary.is_empty() {
            return Err(stale());
        }
        let Some(raw) = fields.next() else { break };
        let id = line(raw)?.to_owned();
        if !valid_oid(&id) {
            return Err(stale());
        }
        let mut next = || {
            fields
                .next()
                .map(|b| String::from_utf8_lossy(b).into_owned())
                .ok_or_else(stale)
        };
        let date = next()?;
        let author = next()?;
        let title = next()?;
        let mut commit = Commit {
            id,
            title,
            author,
            date,
            path: current.clone(),
            previous: None,
        };
        while fields.peek().is_some_and(|b| !b.is_empty()) {
            let status = fields.next().unwrap();
            let status = status.strip_prefix(b"\n").unwrap_or(status);
            let name = Path::new(OsStr::from_bytes(fields.next().ok_or_else(stale)?));
            checked_path(name)?;
            if matches!(status.first(), Some(b'R' | b'C')) {
                let to = Path::new(OsStr::from_bytes(fields.next().ok_or_else(stale)?));
                if to == commit.path {
                    commit.previous = Some(name.to_owned());
                    current = name.to_owned();
                }
            }
        }
        output.push(commit);
    }
    Ok(output)
}

pub fn show(base: &Snapshot, commit: &Commit) -> Result<String> {
    checked(&base.root)?;
    checked_path(&commit.path)?;
    if !valid_oid(&commit.id) {
        return Err(stale());
    }
    let mut cmd = git(&base.root);
    cmd.args([
        "show",
        "--format=",
        "--first-parent",
        "--no-show-signature",
        "--no-ext-diff",
        "--no-textconv",
        "--no-color",
        "-M",
        &commit.id,
        "--",
    ])
    .arg(&commit.path);
    if let Some(old) = &commit.previous {
        checked_path(old)?;
        cmd.arg(old);
    }
    Ok(String::from_utf8_lossy(&run(&mut cmd)?).into_owned())
}

pub fn stash_diff(base: &Snapshot, stash: &Stash) -> Result<String> {
    checked(&base.root)?;
    if !base.stashes.contains(stash) || !valid_oid(&stash.id) {
        return Err(stale());
    }
    let bytes = run(git(&base.root).args([
        "stash",
        "show",
        "--include-untracked",
        "--no-ext-diff",
        "--no-textconv",
        "--no-color",
        "-p",
        &stash.id,
    ]))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

pub fn mutate(base: &Snapshot, action: Action) -> Result<String> {
    let current = snapshot(&base.root)?;
    if &current != base {
        return Err(stale());
    }
    let root = &base.root;
    match action {
        Action::Toggle(change, seen, hunk) => patch::toggle(base, &change, &seen, hunk)?,
        Action::Resolve(change, seen, side) => return resolve::apply(base, &change, &seen, side),
        Action::Commit(message) => {
            if message.trim().is_empty()
                || message.len() > 32768
                || base.special
                || base.changes.iter().any(|c| c.conflict)
                || (!base.merging && !base.changes.iter().any(|c| c.staged))
            {
                return Err(tr::git::COMMIT_BLOCKED.get().into());
            }
            let mut cmd = git(root);
            process::with_identity(&mut cmd, root)?;
            write(
                cmd.args([
                    "commit",
                    "--quiet",
                    "--no-gpg-sign",
                    "--cleanup=verbatim",
                    "--file=-",
                ]),
                Some(format!("{}\n", message.trim()).into_bytes()),
            )?;
        }
        Action::Switch(branch) => {
            require_clean(base)?;
            if !base.branches.contains(&branch) || branch.starts_with('-') || branch == base.branch
            {
                return Err(stale());
            }
            write(
                git(root).args([
                    "switch",
                    "--quiet",
                    "--no-guess",
                    "--no-overwrite-ignore",
                    "--no-recurse-submodules",
                    "--",
                    &branch,
                ]),
                None,
            )?;
        }
        Action::SaveStash(message) => {
            if base.special
                || base.merging
                || base.head.is_none()
                || base.changes.is_empty()
                || base.changes.iter().any(|c| c.conflict)
            {
                return Err(tr::git::STASH_BLOCKED.get().into());
            }
            let mut cmd = git(root);
            process::with_identity(&mut cmd, root)?;
            // Stash constructs :(literal) pathspecs internally for its cleanup.
            // Passing the global literal flag through leaves untracked files behind.
            // These calls never use user-supplied pathspecs.
            cmd.args([
                "--no-literal-pathspecs",
                "stash",
                "push",
                "--include-untracked",
                "--quiet",
            ]);
            if !message.trim().is_empty() {
                cmd.args(["--message", message.trim()]);
            }
            write(&mut cmd, None)?;
        }
        Action::ApplyStash(stash) => {
            require_clean(base)?;
            if !base.stashes.contains(&stash) || !valid_oid(&stash.id) {
                return Err(stale());
            }
            write(
                git(root).args([
                    "--no-literal-pathspecs",
                    "stash",
                    "apply",
                    "--index",
                    &stash.id,
                ]),
                None,
            )
            .map_err(|_| tr::git::APPLY_STASH_FAILED.get().to_owned())?;
        }
    }
    Ok(tr::common::DONE.get().into())
}

fn require_clean(base: &Snapshot) -> Result<()> {
    if !base.changes.is_empty() || base.special || base.merging {
        return Err(tr::git::CLEAN_WORKTREE_REQUIRED.get().into());
    }
    Ok(())
}
