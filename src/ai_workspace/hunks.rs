//! A hunk is an index into a verified pair of file contents, never a patch
//! supplied by the UI. Recompute the same ranges under the task lock and
//! write the result only into the unpublished next baseline.
use super::*;
use std::time::Instant;

const MAX_BYTES: usize = 128 * 1024;
const MAX_HUNKS: usize = 256;
const MAX_LINES: usize = 16_384;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Hunk {
    pub title: String,
    pub diff: String,
}

struct Plan {
    hunks: Vec<Hunk>,
    merged: Vec<u8>,
    original: File,
}

pub(super) fn unavailable() -> io::Error {
    invalid(crate::tr::workspace::STALE_HUNK_SELECTION.get())
}

impl Workspace {
    /// An empty list means the change should be handled as a whole file.
    pub fn hunks(&self, change: &Change) -> io::Result<Vec<Hunk>> {
        validate_relative(&change.path)?;
        let plan = plan(
            &self.baseline_directory()?,
            &self.working_directory()?,
            change,
            &[],
            &self.options,
        )?;
        Ok(plan.map(|p| p.hunks).unwrap_or_default())
    }

    /// The map only contains files with explicit hunk selections. All other
    /// selected paths are applied in full in the same recoverable transaction.
    pub fn apply_parts(
        &self,
        review: &Review,
        selected: &[PathBuf],
        partial: &BTreeMap<PathBuf, Vec<usize>>,
    ) -> io::Result<ApplyReport> {
        apply::apply(self, review, selected, partial)
    }
}

fn verified_file(root: &Dir, path: &Path, expected: &EntryStamp) -> io::Result<(File, Vec<u8>)> {
    let (parent, name) = parent_of(root, path)?;
    let mut file = open_at(&parent, &name, libc::O_RDONLY, 0)?;
    let before = file.metadata()?;
    if !before.is_file() || before.len() != expected.size || before.mode() & 0o7777 != expected.mode
    {
        return Err(unavailable());
    }
    let mut bytes = Vec::with_capacity(expected.size as usize);
    (&mut file)
        .take(expected.size + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 != expected.size
        || metadata_version(&before) != metadata_version(&file.metadata()?)
        || format!("{:x}", Sha256::digest(&bytes)) != expected.hash
    {
        return Err(unavailable());
    }
    Ok((file, bytes))
}

fn plan(
    baseline: &Dir,
    working: &Dir,
    change: &Change,
    selected: &[usize],
    options: &WorkspaceOptions,
) -> io::Result<Option<Plan>> {
    let (Some(before), Some(after)) = (&change.before, &change.after) else {
        return Ok(None);
    };
    let cap = options.max_preview_bytes.min(MAX_BYTES);
    if change.kind != ChangeKind::Modified
        || before.kind != EntryKind::File
        || after.kind != EntryKind::File
        || before.mode != after.mode
        || before.size.max(after.size) > cap as u64
        || before.hash == after.hash
    {
        return Ok(None);
    }
    let (original, old) = verified_file(baseline, &change.path, before)?;
    let (_, new) = verified_file(working, &change.path, after)?;
    let (Ok(old), Ok(new)) = (std::str::from_utf8(&old), std::str::from_utf8(&new)) else {
        return Ok(None);
    };
    if old.contains('\0')
        || new.contains('\0')
        || [old, new]
            .iter()
            .any(|text| text.bytes().filter(|b| matches!(b, b'\n' | b'\r')).count() > MAX_LINES)
    {
        return Ok(None);
    }
    // A timed-out Myers diff can contain approximate groups. Never render
    // or apply those since indices could then refer to different edits.
    let deadline = Instant::now() + Duration::from_millis(150);
    let diff = similar::TextDiff::configure()
        .deadline(deadline)
        .diff_lines(old, new);
    if Instant::now() >= deadline {
        return Ok(None);
    }
    let mut output = Plan {
        original,
        hunks: Vec::new(),
        merged: Vec::new(),
    };
    let mut used = 0;
    let mut cursor = 0;
    for (index, hunk) in diff
        .unified_diff()
        .context_radius(3)
        .iter_hunks()
        .enumerate()
    {
        let rendered = hunk.to_string();
        used += rendered.len();
        if used > cap || index >= MAX_HUNKS {
            return Ok(None);
        }
        output.hunks.push(Hunk {
            title: hunk.header().to_string(),
            diff: rendered,
        });
        if !selected.contains(&index) {
            continue;
        }
        let first = hunk.ops().first().ok_or_else(unavailable)?;
        let last = hunk.ops().last().ok_or_else(unavailable)?;
        let unchanged = &diff.old_slices()[cursor..first.old_range().start];
        let replacement = &diff.new_slices()[first.new_range().start..last.new_range().end];
        // Preserve the actual line endings, BOM and final-line terminator.
        // In particular, never reconstruct content from the displayed diff.
        for line in unchanged.iter().chain(replacement) {
            output.merged.extend_from_slice(line.as_bytes());
        }
        cursor = last.old_range().end;
    }
    if output.hunks.len() < 2 {
        return Ok(None);
    }
    if !selected.is_empty() {
        if selected.iter().any(|&i| i >= output.hunks.len())
            || selected.iter().copied().collect::<BTreeSet<_>>().len() != selected.len()
        {
            return Err(unavailable());
        }
        for line in &diff.old_slices()[cursor..] {
            output.merged.extend_from_slice(line.as_bytes());
        }
        if output.merged.len() as u64 > options.max_file_bytes {
            return Err(invalid(crate::tr::workspace::HUNKS_SIZE_LIMIT.get()));
        }
    }
    Ok(Some(output))
}

/// Materialize selected changes as a fresh file under the next snapshot.
/// The agent's working file stays intact for follow-up and subsequent reviews.
pub(super) fn project(
    baseline: &Dir,
    working: &Dir,
    destination: &Dir,
    change: &Change,
    selected: &[usize],
    options: &WorkspaceOptions,
) -> io::Result<EntryStamp> {
    if selected.is_empty() || selected.len() > MAX_HUNKS {
        return Err(unavailable());
    }
    let plan = plan(baseline, working, change, selected, options)?.ok_or_else(unavailable)?;
    let (parent, name) = parent_of(destination, &change.path)?;
    let mut out = open_at(
        &parent,
        &name,
        libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
        0o600,
    )?;
    out.write_all(&plan.merged)?;
    crate::platform::fs::copy_file(
        &plan.original,
        &out,
        crate::platform::fs::CopyMode::Metadata,
    )?;
    let mode = change.before.as_ref().ok_or_else(unavailable)?.mode;
    out.set_permissions(fs::Permissions::from_mode(mode))?;
    // Copying metadata also preserved the old timestamp. A new combination
    // of edits must be visible to incremental builds that only check mtime.
    out.set_modified(SystemTime::now())?;
    out.sync_all()?;
    let expected = EntryStamp {
        kind: EntryKind::File,
        mode,
        size: plan.merged.len() as u64,
        hash: format!("{:x}", Sha256::digest(&plan.merged)),
    };
    if stamp_at(&parent, &name, options)?.as_ref() != Some(&expected)
        || entry_stamp(working, &change.path, options)? != change.after
    {
        return Err(unavailable());
    }
    Ok(expected)
}
