use super::*;
use crate::platform::fs::{Rename, rename_at};
use std::ffi::CString;
use std::io::Read;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};

const LIMIT: u64 = 2 * 1024 * 1024;
fn unsupported() -> String {
    tr::git::UNSUPPORTED_CONFLICT.get().into()
}

fn text(data: Vec<u8>) -> Result<String> {
    if data.len() as u64 > LIMIT || data.contains(&0) {
        return Err(unsupported());
    }
    String::from_utf8(data).map_err(|_| unsupported())
}

fn work(path: &Path) -> Result<(String, Stamp)> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)
        .map_err(|_| unsupported())?;
    let meta = file.metadata().map_err(|_| stale())?;
    if !meta.is_file() || meta.len() > LIMIT {
        return Err(unsupported());
    }
    let mut bytes = Vec::new();
    file.take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| stale())?;
    let value = text(bytes)?;
    let mut id = Vec::new();
    for field in [
        meta.dev(),
        meta.ino(),
        meta.mode() as u64,
        meta.mtime() as _,
        meta.mtime_nsec() as _,
    ] {
        id.extend(field.to_be_bytes())
    }
    Ok((value, hash(&id)))
}

pub fn conflict(base: &Snapshot, change: &Change) -> Result<Conflict> {
    checked(&base.root)?;
    if !change.conflict || !base.changes.contains(change) {
        return Err(stale());
    }
    checked_path(&change.path)?;
    let path = base.root.join(&change.path);
    if path.canonicalize().ok().as_ref() != Some(&path) {
        return Err(unsupported());
    }
    let (worktree, stamp) = work(&path)?;
    let entries = run(git(&base.root)
        .args(["ls-files", "-u", "-z", "--"])
        .arg(&change.path))?;
    let mut versions = [None, None];
    for entry in entries.split(|&b| b == 0).filter(|r| !r.is_empty()) {
        let tab = entry.iter().position(|&b| b == b'\t').ok_or_else(stale)?;
        if entry[tab + 1..] != *change.path.as_os_str().as_bytes() {
            return Err(stale());
        }
        let mut fields = line(&entry[..tab])?.split_ascii_whitespace();
        let mode = fields.next().ok_or_else(stale)?;
        let oid = fields.next().filter(|s| valid_oid(s)).ok_or_else(stale)?;
        let i = match fields.next() {
            Some("2") => 0,
            Some("3") => 1,
            _ => continue,
        };
        let permissions = match mode {
            "100644" => 0o644,
            "100755" => 0o755,
            _ => return Err(unsupported()),
        };
        let content = text(run(git(&base.root).args(["cat-file", "blob", oid]))?)?;
        versions[i] = Some((content, permissions));
    }
    let [Some((ours, ours_mode)), Some((theirs, theirs_mode))] = versions else {
        return Err(unsupported());
    };
    Ok(Conflict {
        ours,
        theirs,
        worktree,
        ours_mode,
        theirs_mode,
        stamp,
    })
}

pub(super) fn apply(
    base: &Snapshot,
    change: &Change,
    seen: &Conflict,
    side: Side,
) -> Result<String> {
    let fresh = conflict(base, change)?;
    if fresh != *seen {
        return Err(stale());
    }
    let stage = || write(git(&base.root).args(["add", "--"]).arg(&change.path), None);
    let (content, mode) = match side {
        Side::Manual => {
            if seen.worktree.lines().any(|l| {
                ["<<<<<<<", "|||||||", "=======", ">>>>>>>"]
                    .iter()
                    .any(|s| l.starts_with(s))
            }) {
                return Err(tr::git::CONFLICT_MARKERS_REMAIN.get().into());
            }
            stage()?;
            return Ok(tr::git::CONFLICT_RESOLVED.get().into());
        }
        Side::Ours => (&fresh.ours, fresh.ours_mode),
        Side::Theirs => (&fresh.theirs, fresh.theirs_mode),
    };
    let backup = publish(base, &change.path, &fresh, content, mode)?;
    if stage().is_err() {
        return Err(tr::git::resolve_stage_failed(&backup.display()));
    }
    Ok(tr::git::resolved_backup(&backup.display()))
}

fn publish(
    base: &Snapshot,
    relative: &Path,
    expected: &Conflict,
    content: &str,
    mode: u32,
) -> Result<PathBuf> {
    use std::io::Write;
    let path = base.root.join(relative);
    let parent = path.parent().ok_or_else(stale)?;
    let name = CString::new(path.file_name().ok_or_else(stale)?.as_bytes()).map_err(|_| stale())?;
    let dir = base.git_dir.join("rove-recovery");
    match fs::DirBuilder::new().mode(0o700).create(&dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.to_string()),
    }
    if dir.canonicalize().ok().as_ref() != Some(&dir)
        || parent.canonicalize().ok().as_deref() != Some(parent)
    {
        return Err(stale());
    }
    let open = |p: &Path| {
        fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(p)
            .map_err(|e| e.to_string())
    };
    let source = open(parent)?;
    let backups = open(&dir)?;
    let token = format!(
        "{}-{}-original",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    );
    let backup = dir.join(&token);
    let tmp = CString::new(token).map_err(|_| stale())?;
    let mut output = fs::OpenOptions::new()
        .mode(0o600)
        .write(true)
        .create_new(true)
        .open(&backup)
        .map_err(|e| e.to_string())?;
    output
        .write_all(content.as_bytes())
        .and_then(|_| output.set_permissions(fs::Permissions::from_mode(mode)))
        .and_then(|_| output.sync_all())
        .map_err(|e| e.to_string())?;
    let (before, stamp) = work(&path)?;
    if stamp != expected.stamp || before != expected.worktree {
        return Err(stale());
    }
    // An atomic exchange retains the previous inode at the backup path.
    rename_at(&source, &name, &backups, &tmp, Rename::Exchange).map_err(|e| e.to_string())?;
    if !work(&backup).is_ok_and(|(old, id)| id == expected.stamp && old == expected.worktree) {
        return Err(tr::git::concurrent_edit_retained(&backup.display()));
    }
    Ok(backup)
}
