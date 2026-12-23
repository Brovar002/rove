use super::*;

pub fn diff(base: &Snapshot, change: &Change) -> Result<Diff> {
    checked(&base.root)?;
    inspect(base, change)
}

fn inspect(base: &Snapshot, change: &Change) -> Result<Diff> {
    if !base.changes.contains(change) {
        return Err(stale());
    }
    checked_path(&change.path)?;
    let mut cmd = git(&base.root);
    cmd.args([
        "diff",
        "--no-color",
        "--no-textconv",
        "--no-ext-diff",
        "--no-renames",
        "--full-index",
        "--src-prefix=a/",
        "--dst-prefix=b/",
        "-U3",
    ]);
    let bytes = if change.code == '?' {
        let path = base.root.join(&change.path);
        let meta = path.symlink_metadata().map_err(|_| stale())?;
        if !meta.is_file() && !meta.is_symlink() {
            return Err(tr::git::UNSUPPORTED_ENTRY.get().into());
        }
        attempt(
            cmd.args(["--no-index", "--", "/dev/null"])
                .arg(&change.path),
        )?
        .1
    } else {
        cmd.args(["--ignore-submodules=dirty", "--submodule=short"]);
        if change.staged {
            cmd.arg("--cached");
        }
        run(cmd.arg("--").arg(&change.path))?
    };
    let signature = hash(&bytes);
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let mut hunks = Vec::new();
    if change.code == 'M'
        && !change.conflict
        && std::str::from_utf8(&bytes).is_ok()
        && !text.contains("\nold mode ")
        && !text.contains("\nnew mode ")
        && !text
            .lines()
            .any(|line| line.starts_with("index ") && line.ends_with(" 160000"))
        && !text.contains("\ndiff --git ")
    {
        let starts: Vec<_> = text
            .match_indices("\n@@ ")
            .map(|(i, _)| i + 1)
            .take(1001)
            .collect();
        if starts.len() <= 1000 {
            for (i, &start) in starts.iter().enumerate() {
                let end = starts.get(i + 1).copied().unwrap_or(text.len());
                let section = &text[start..end];
                hunks.push(Hunk {
                    title: section.lines().next().unwrap_or_default().into(),
                    text: section.into(),
                });
            }
        }
    }
    Ok(Diff {
        text,
        hunks,
        signature,
    })
}

pub(super) fn toggle(
    base: &Snapshot,
    change: &Change,
    seen: &Diff,
    hunk: Option<usize>,
) -> Result<()> {
    if change.conflict {
        return Err(tr::git::STAGE_CONFLICT.get().into());
    }
    let fresh = inspect(base, change)?;
    if fresh != *seen {
        return Err(stale());
    }
    if let Some(i) = hunk {
        let end = fresh.text.find("\n@@ ").ok_or_else(stale)? + 1;
        let mut bytes = fresh.text.as_bytes()[..end].to_vec();
        bytes.extend_from_slice(fresh.hunks.get(i).ok_or_else(stale)?.text.as_bytes());
        let mut cmd = git(&base.root);
        cmd.args(["apply", "--cached", "--whitespace=nowarn"]);
        if change.staged {
            cmd.arg("--reverse");
        }
        write(cmd.arg("-"), Some(bytes))
    } else if change.staged {
        // A pathspec for a deleted file can also select a staged replacement
        // directory. Require its children to be unstaged individually first.
        if base.changes.iter().any(|other| {
            other.staged && other.path != change.path && other.path.starts_with(&change.path)
        }) {
            return Err(tr::git::UNSUPPORTED_ENTRY.get().into());
        }
        let mut cmd = git(&base.root);
        if base.head.is_some() {
            cmd.args(["restore", "--staged", "--"]);
        } else {
            cmd.args(["rm", "--cached", "--quiet", "--force", "--"]);
        }
        write(cmd.arg(&change.path), None)
    } else {
        // update-index accepts exact paths, unlike add's recursive pathspecs.
        // Never use --replace here: that could evict other index entries.
        let mode = if change.code == 'D' {
            "--force-remove"
        } else {
            "--add"
        };
        write(
            git(&base.root)
                .args(["update-index", mode, "--"])
                .arg(&change.path),
            None,
        )
    }
}
