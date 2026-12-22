use super::*;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ApplyReport {
    #[serde(with = "super::path_list_bytes")]
    pub applied: Vec<PathBuf>,
    #[serde(with = "super::path_bytes")]
    pub backup_dir: PathBuf,
    #[serde(with = "super::path_bytes")]
    pub journal_path: PathBuf,
}

#[derive(Serialize)]
struct Journal<'a> {
    version: u32,
    workspace_id: &'a str,
    #[serde(with = "super::path_bytes")]
    source_root: &'a Path,
    changes: &'a [Change],
}

#[derive(Serialize)]
struct Event<'a> {
    phase: &'a str,
    index: Option<usize>,
    message: Option<&'a str>,
}

struct Transaction {
    directory: Dir,
    backups: Dir,
    staged: Dir,
    discarded: Dir,
    events: File,
    path: PathBuf,
}

impl Transaction {
    fn new(workspace: &Workspace, source: &Dir, changes: &[Change]) -> io::Result<Self> {
        let name = format!(".rove-ai-recovery-{}", fresh_id());
        source.mkdir(OsStr::new(&name), 0o700)?;
        let directory = source.child(OsStr::new(&name))?;
        // Keep the journal and previous versions out of external Git clients too.
        open_at(
            &directory,
            OsStr::new(".gitignore"),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
            0o600,
        )?
        .write_all(b"*\n")?;
        directory.mkdir(OsStr::new("backups"), 0o700)?;
        directory.mkdir(OsStr::new("staged"), 0o700)?;
        directory.mkdir(OsStr::new("discarded"), 0o700)?;
        let journal = Journal {
            version: 1,
            workspace_id: &workspace.id,
            source_root: &workspace.source_root,
            changes,
        };
        write_json(&directory, "journal.json", &journal)?;
        let events = open_at(
            &directory,
            OsStr::new("events.jsonl"),
            libc::O_WRONLY | libc::O_APPEND | libc::O_CREAT | libc::O_EXCL,
            0o600,
        )?;
        Ok(Self {
            backups: directory.child(OsStr::new("backups"))?,
            staged: directory.child(OsStr::new("staged"))?,
            discarded: directory.child(OsStr::new("discarded"))?,
            directory,
            events,
            path: workspace.source_root.join(name),
        })
    }

    fn event(
        &mut self,
        phase: &str,
        index: Option<usize>,
        message: Option<&str>,
    ) -> io::Result<()> {
        serde_json::to_writer(
            &mut self.events,
            &Event {
                phase,
                index,
                message,
            },
        )
        .map_err(io::Error::other)?;
        self.events.write_all(b"\n")?;
        self.events.sync_data()
    }
}

enum Undo {
    Restore {
        path: PathBuf,
        backup: OsString,
    },
    RemovePublished {
        path: PathBuf,
        identity: Identity,
        expected: EntryStamp,
    },
    RemoveDirectory {
        path: PathBuf,
        identity: Identity,
    },
    RestoreMode {
        path: PathBuf,
        identity: Identity,
        before: u32,
        after: u32,
    },
}

// A simultaneous fork can briefly keep a copy of this descriptor until exec.
// Explicit unlock releases the transaction even while that duplicate is alive.
struct ApplyLock(File);

impl ApplyLock {
    fn acquire(file: File) -> io::Result<Self> {
        file.try_lock()?;
        Ok(Self(file))
    }
}

impl Drop for ApplyLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

pub(super) fn apply(
    workspace: &Workspace,
    review: &Review,
    selected: &[PathBuf],
    partial: &BTreeMap<PathBuf, Vec<usize>>,
) -> io::Result<ApplyReport> {
    let task = Dir::open_absolute(&workspace.task_dir)?;
    let lock = open_at(
        &task,
        OsStr::new("apply.lock"),
        libc::O_RDWR | libc::O_CREAT,
        0o600,
    )?;
    if !lock.metadata()?.is_file() {
        return Err(invalid(crate::tr::workspace::INVALID_LOCK_FILE.get()));
    }
    let _guard = ApplyLock::acquire(lock)?;
    let previous_record = workspace.current_record()?;
    let baseline = workspace.baseline_manifest()?;
    let source = workspace.source_directory()?;
    let working = workspace.working_directory()?;
    let mut changes = selected_changes(review, selected, &baseline, &workspace.options)?;
    // Never silently apply an entire file when a hunk selection was supplied
    // for a different file or for an unsupported kind of change.
    for path in partial.keys() {
        let index = changes
            .binary_search_by(|change| change.path.cmp(path))
            .map_err(|_| hunks::unavailable())?;
        if changes[index].kind != ChangeKind::Modified {
            return Err(hunks::unavailable());
        }
    }
    validate_dependencies(&changes, &baseline, &source, &workspace.options)?;
    for change in &changes {
        require_stamp(
            &source,
            &change.path,
            &change.before,
            &workspace.options,
            crate::tr::workspace::ORIGINAL_CHANGED.get(),
        )?;
        require_stamp(
            &working,
            &change.path,
            &change.after,
            &workspace.options,
            crate::tr::workspace::COPY_CHANGED_SINCE_REVIEW.get(),
        )?;
    }
    let updated = prepare_baseline(workspace, &task, &working, &baseline, &mut changes, partial)?;
    let updated_directory = checked_directory(
        &updated.workspace.baseline_root,
        updated.workspace.baseline_identity,
    )?;
    let mut transaction = match Transaction::new(workspace, &source, &changes) {
        Ok(transaction) => transaction,
        Err(error) => {
            let _ = remove_owned_snapshot(
                &task,
                &updated.workspace.baseline_root,
                updated.workspace.baseline_identity,
                workspace.options.max_entries,
            );
            return Err(error);
        }
    };
    let mut undo = Vec::new();
    let mut durable_commit = false;
    let result = apply_changes(
        workspace,
        &source,
        &updated_directory,
        &changes,
        &mut transaction,
        &mut undo,
    )
    .and_then(|_| {
        source.0.sync_all()?;
        transaction.event("FilesCommitted", None, None)?;
        match write_json(&task, "workspace.json", &updated) {
            Ok(()) => {
                durable_commit = true;
                Ok(())
            }
            Err(error) => {
                // rename may have committed the pointer before a directory fsync failed.
                // Never restore original files while the visible baseline already points forward.
                let committed = read_json::<Record>(&task, "workspace.json").is_ok_and(|record| {
                    record.workspace.id == updated.workspace.id
                        && record.workspace.baseline_identity == updated.workspace.baseline_identity
                });
                if committed {
                    let _ =
                        transaction.event("MetadataSyncWarning", None, Some(&error.to_string()));
                    Ok(())
                } else {
                    Err(error)
                }
            }
        }
    });
    if let Err(error) = result {
        let _ = transaction.event("ApplyFailed", None, Some(&error.to_string()));
        let recovery = rollback(&source, &workspace.options, &mut transaction, undo);
        let phase = if recovery.is_empty() {
            "RolledBack"
        } else {
            "RecoveryRequired"
        };
        let _ = transaction.event(phase, None, None);
        if recovery.is_empty() {
            let _ = remove_owned_snapshot(
                &task,
                &updated.workspace.baseline_root,
                updated.workspace.baseline_identity,
                workspace.options.max_entries,
            );
        }
        let mut message = crate::tr::workspace::LogAndBackups {
            error: &error,
            path: &transaction.path.display(),
        }
        .render();
        if !recovery.is_empty() {
            message.push_str(crate::tr::workspace::CONCURRENT_EDITS_SAVED.get());
            message.push_str(&recovery.into_iter().take(8).collect::<Vec<_>>().join(", "));
        }
        return Err(io::Error::other(message));
    }
    let _ = transaction.event("Completed", None, None);
    let _ = transaction.directory.0.sync_all();
    if durable_commit
        && let Err(error) = remove_owned_snapshot(
            &task,
            &previous_record.workspace.baseline_root,
            previous_record.workspace.baseline_identity,
            workspace.options.max_entries,
        )
    {
        let _ = transaction.event("SnapshotCleanupWarning", None, Some(&error.to_string()));
    }
    Ok(ApplyReport {
        applied: changes.into_iter().map(|change| change.path).collect(),
        backup_dir: transaction.path.join("backups"),
        journal_path: transaction.path.join("journal.json"),
    })
}

fn selected_changes(
    review: &Review,
    selected: &[PathBuf],
    baseline: &Manifest,
    options: &WorkspaceOptions,
) -> io::Result<Vec<Change>> {
    if selected.is_empty() || selected.len() > options.max_entries {
        return Err(invalid(crate::tr::workspace::EMPTY_SELECTION.get()));
    }
    let mut reviewed = BTreeMap::new();
    for change in &review.changes {
        validate_relative(&change.path)?;
        if reviewed.insert(change.path.clone(), change).is_some() {
            return Err(invalid(crate::tr::workspace::DUPLICATE_REVIEW_PATH.get()));
        }
    }
    let mut changes = Vec::new();
    let mut used = BTreeSet::new();
    let mut bytes = 0_u64;
    for path in selected {
        validate_relative(path)?;
        if exclusion_reason(path).is_some() {
            return Err(invalid(crate::tr::workspace::PATH_EXCLUDED.get()));
        }
        if !used.insert(path.clone()) {
            continue;
        }
        let change = reviewed
            .get(path)
            .ok_or_else(|| invalid(crate::tr::workspace::UNREVIEWED_SELECTION.get()))?;
        if change.before.as_ref() != baseline.get(path) || change.before == change.after {
            return Err(invalid(
                crate::tr::workspace::CHANGE_BASELINE_MISMATCH.get(),
            ));
        }
        let expected_kind = match (&change.before, &change.after) {
            (None, _) => ChangeKind::Added,
            (_, None) => ChangeKind::Deleted,
            _ => ChangeKind::Modified,
        };
        if change.kind != expected_kind {
            return Err(invalid(crate::tr::workspace::INVALID_CHANGE_TYPE.get()));
        }
        bytes = bytes.saturating_add(change.after.as_ref().map_or(0, |stamp| stamp.size));
        if bytes > options.max_total_bytes {
            return Err(invalid(crate::tr::workspace::CHANGES_SIZE_LIMIT.get()));
        }
        let mut change = (*change).clone();
        change.preview.clear();
        changes.push(change);
    }
    changes.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(changes)
}

fn prepare_baseline(
    workspace: &Workspace,
    task: &Dir,
    working: &Dir,
    baseline: &Manifest,
    changes: &mut [Change],
    partial: &BTreeMap<PathBuf, Vec<usize>>,
) -> io::Result<Record> {
    let mut record = workspace.current_record()?;
    let original = workspace.baseline_directory()?;
    // Start from the last accepted snapshot. Copying the whole working tree
    // here would hide unselected changes from the next review.
    let mut updated = baseline.clone();
    let mut changed_paths = BTreeMap::new();
    for (index, change) in changes.iter().enumerate() {
        changed_paths.insert(change.path.clone(), index);
        if let Some(after) = &change.after {
            updated.insert(change.path.clone(), after.clone());
        } else {
            updated.remove(&change.path);
        }
    }
    if updated.len() > workspace.options.max_entries {
        return Err(invalid(crate::tr::workspace::SELECTION_SIZE_LIMIT.get()));
    }
    let name = format!("baseline-{}", fresh_id());
    task.mkdir(OsStr::new(&name), 0o700)?;
    let destination = task.child(OsStr::new(&name))?;
    let identity = destination.identity()?;
    let path = workspace.task_dir.join(&name);
    let result = (|| {
        let mut bytes = 0u64;
        for (path, expected) in &mut updated {
            if let Some(indices) = partial.get(path) {
                let index = changed_paths.get(path).ok_or_else(hunks::unavailable)?;
                let change = &mut changes[*index];
                *expected = hunks::project(
                    &original,
                    working,
                    &destination,
                    change,
                    indices,
                    &workspace.options,
                )?;
                // Both the journal and the transactional publisher must expect
                // the projected content, not the unfiltered working file.
                change.after = Some(expected.clone());
            }
            bytes = bytes.saturating_add(expected.size);
            if bytes > workspace.options.max_total_bytes {
                return Err(invalid(crate::tr::workspace::SELECTION_SIZE_LIMIT.get()));
            }
            if partial.contains_key(path) {
                continue;
            }
            let source = if changed_paths.contains_key(path) {
                working
            } else {
                &original
            };
            if entry_stamp(source, path, &workspace.options)?.as_ref() != Some(expected) {
                return Err(invalid(
                    crate::tr::workspace::CONTENT_CHANGED_DURING_SNAPSHOT.get(),
                ));
            }
            let (from_parent, from_name) = parent_of(source, path)?;
            let (to_parent, to_name) = parent_of(&destination, path)?;
            copy_entry(
                &from_parent,
                &from_name,
                &to_parent,
                &to_name,
                expected,
                &workspace.options,
            )?;
        }
        for (path, stamp) in updated.iter().rev() {
            if stamp.kind == EntryKind::Directory {
                destination
                    .descend(path)?
                    .0
                    .set_permissions(fs::Permissions::from_mode(stamp.mode))?;
            }
        }
        record.workspace.baseline_root = workspace.task_dir.join(name);
        record.workspace.baseline_identity = destination.identity()?;
        record.baseline = updated
            .into_iter()
            .map(|(path, stamp)| ManifestEntry { path, stamp })
            .collect();
        Ok(record)
    })();
    if result.is_err() {
        let _ = remove_owned_snapshot(task, &path, identity, workspace.options.max_entries);
    }
    result
}

fn validate_dependencies(
    changes: &[Change],
    baseline: &Manifest,
    source: &Dir,
    options: &WorkspaceOptions,
) -> io::Result<()> {
    let selected: BTreeMap<_, _> = changes
        .iter()
        .map(|change| (change.path.clone(), change))
        .collect();
    for change in changes {
        if change
            .before
            .as_ref()
            .is_some_and(|stamp| stamp.kind == EntryKind::Directory)
            && !change
                .after
                .as_ref()
                .is_some_and(|stamp| stamp.kind == EntryKind::Directory)
        {
            for path in baseline
                .keys()
                .filter(|path| *path != &change.path && path.starts_with(&change.path))
            {
                if !selected
                    .get(path)
                    .is_some_and(|child| child.after.is_none())
                {
                    return Err(invalid(crate::tr::workspace::folder_contents_required(
                        &change.path.display(),
                    )));
                }
            }
        }
        if change.after.is_some() {
            let mut parent = change.path.parent();
            while let Some(path) = parent.filter(|path| !path.as_os_str().is_empty()) {
                let selected_parent = selected.get(path);
                if selected_parent.is_some_and(|parent| {
                    !parent
                        .after
                        .as_ref()
                        .is_some_and(|stamp| stamp.kind == EntryKind::Directory)
                }) {
                    return Err(invalid(
                        crate::tr::workspace::PARENT_MARKED_FOR_DELETION.get(),
                    ));
                }
                if !selected_parent.is_some_and(|parent| {
                    parent
                        .after
                        .as_ref()
                        .is_some_and(|stamp| stamp.kind == EntryKind::Directory)
                }) && !entry_stamp(source, path, options)?
                    .is_some_and(|stamp| stamp.kind == EntryKind::Directory)
                {
                    return Err(invalid(crate::tr::workspace::parent_folder_required(
                        &path.display(),
                    )));
                }
                parent = path.parent();
            }
        }
    }
    Ok(())
}

fn require_stamp(
    root: &Dir,
    path: &Path,
    expected: &Option<EntryStamp>,
    options: &WorkspaceOptions,
    message: &str,
) -> io::Result<()> {
    if entry_stamp(root, path, options)? != *expected {
        return Err(invalid(format!("{message} — {}", path.display())));
    }
    Ok(())
}

fn backup_name(index: usize) -> OsString {
    OsString::from(format!("{index:05}"))
}

fn apply_changes(
    workspace: &Workspace,
    source: &Dir,
    working: &Dir,
    changes: &[Change],
    transaction: &mut Transaction,
    undo: &mut Vec<Undo>,
) -> io::Result<()> {
    // Stage and verify every reviewed replacement before changing any original entry.
    for (index, change) in changes.iter().enumerate() {
        if let Some(after) = &change.after
            && after.kind != EntryKind::Directory
        {
            let (parent, name) = parent_of(working, &change.path)?;
            copy_entry(
                &parent,
                &name,
                &transaction.staged,
                &backup_name(index),
                after,
                &workspace.options,
            )?;
        }
    }
    transaction.event("Prepared", None, None)?;
    let mut removal: Vec<_> = changes
        .iter()
        .enumerate()
        .filter(|(_, change)| {
            change.before.is_some()
                && !(change
                    .before
                    .as_ref()
                    .is_some_and(|stamp| stamp.kind == EntryKind::Directory)
                    && change
                        .after
                        .as_ref()
                        .is_some_and(|stamp| stamp.kind == EntryKind::Directory))
        })
        .collect();
    removal.sort_by_key(|(_, change)| std::cmp::Reverse(change.path.components().count()));
    for (index, change) in removal {
        workspace.source_directory()?;
        require_stamp(
            source,
            &change.path,
            &change.before,
            &workspace.options,
            crate::tr::workspace::SOURCE_CHANGED_BEFORE_APPLY.get(),
        )?;
        let (parent, name) = parent_of(source, &change.path)?;
        let directory = change
            .before
            .as_ref()
            .is_some_and(|stamp| stamp.kind == EntryKind::Directory);
        if directory && !parent.child(&name)?.names(1)?.is_empty() {
            return Err(invalid(crate::tr::workspace::unreviewed_files(
                &change.path.display(),
            )));
        }
        let previous = backup_name(index);
        transaction.event("BackingUp", Some(index), None)?;
        rename_exclusive(&parent, &name, &transaction.backups, &previous)?;
        undo.push(Undo::Restore {
            path: change.path.clone(),
            backup: previous.clone(),
        });
        if stamp_at(&transaction.backups, &previous, &workspace.options)? != change.before {
            return Err(invalid(crate::tr::workspace::CHANGED_ITEM_BACKED_UP.get()));
        }
        if directory && !transaction.backups.child(&previous)?.names(1)?.is_empty() {
            return Err(invalid(
                crate::tr::workspace::CONCURRENT_ADDITIONS_SAVED.get(),
            ));
        }
        transaction.backups.0.sync_all()?;
        parent.0.sync_all()?;
        transaction.event("BackedUp", Some(index), None)?;
    }

    let mut directories: Vec<_> = changes
        .iter()
        .enumerate()
        .filter(|(_, change)| {
            change
                .after
                .as_ref()
                .is_some_and(|stamp| stamp.kind == EntryKind::Directory)
                && !change
                    .before
                    .as_ref()
                    .is_some_and(|stamp| stamp.kind == EntryKind::Directory)
        })
        .collect();
    directories.sort_by_key(|(_, change)| change.path.components().count());
    for (index, change) in directories {
        workspace.source_directory()?;
        let (parent, name) = parent_of(source, &change.path)?;
        transaction.event("CreatingDirectory", Some(index), None)?;
        let staged_name = backup_name(index);
        transaction.staged.mkdir(&staged_name, 0o700)?;
        let identity = transaction.staged.child(&staged_name)?.identity()?;
        rename_exclusive(&transaction.staged, &staged_name, &parent, &name)?;
        undo.push(Undo::RemoveDirectory {
            path: change.path.clone(),
            identity,
        });
        parent.0.sync_all()?;
        transaction.event("DirectoryCreated", Some(index), None)?;
    }

    for (index, change) in changes.iter().enumerate() {
        if let Some(after) = &change.after
            && after.kind != EntryKind::Directory
        {
            workspace.source_directory()?;
            let (parent, name) = parent_of(source, &change.path)?;
            transaction.event("Publishing", Some(index), None)?;
            let identity = identity_at(&transaction.staged, &backup_name(index))?
                .ok_or_else(|| invalid(crate::tr::workspace::STAGED_FILE_MISSING.get()))?;
            rename_exclusive(&transaction.staged, &backup_name(index), &parent, &name)?;
            undo.push(Undo::RemovePublished {
                path: change.path.clone(),
                identity,
                expected: after.clone(),
            });
            if identity_at(&parent, &name)? != Some(identity)
                || stamp_at(&parent, &name, &workspace.options)?.as_ref() != Some(after)
            {
                return Err(invalid(crate::tr::workspace::DESTINATION_CHANGED.get()));
            }
            parent.0.sync_all()?;
            transaction.event("Published", Some(index), None)?;
        }
    }

    // A final mode can remove traversal rights. Set it after publishing the
    // children, deepest first, so rollback restores parent access first.
    let mut modes: Vec<_> = changes
        .iter()
        .enumerate()
        .filter(|(_, change)| {
            change
                .after
                .as_ref()
                .is_some_and(|stamp| stamp.kind == EntryKind::Directory)
        })
        .collect();
    modes.sort_by_key(|(_, change)| std::cmp::Reverse(change.path.components().count()));
    for (index, change) in modes {
        let after = change.after.as_ref().unwrap();
        let directory = source.descend(&change.path)?;
        let before = directory.0.metadata()?.mode() & 0o7777;
        if let Some(expected) = &change.before
            && expected.kind == EntryKind::Directory
            && expected.mode != before
        {
            return Err(invalid(
                crate::tr::workspace::SOURCE_PERMISSIONS_CHANGED.get(),
            ));
        }
        if before != after.mode {
            transaction.event("ChangingMode", Some(index), None)?;
            let identity = directory.identity()?;
            directory
                .0
                .set_permissions(fs::Permissions::from_mode(after.mode))?;
            undo.push(Undo::RestoreMode {
                path: change.path.clone(),
                identity,
                before,
                after: after.mode,
            });
            transaction.event("ModeChanged", Some(index), None)?;
        }
    }
    Ok(())
}

fn rollback(
    source: &Dir,
    options: &WorkspaceOptions,
    transaction: &mut Transaction,
    undo: Vec<Undo>,
) -> Vec<String> {
    let mut errors = Vec::new();
    for (index, action) in undo.into_iter().rev().enumerate() {
        let result = match action {
            Undo::Restore { path, backup } => {
                parent_of(source, &path).and_then(|(parent, name)| {
                    rename_exclusive(&transaction.backups, &backup, &parent, &name)
                })
            }
            Undo::RemovePublished {
                path,
                identity,
                expected,
            } => parent_of(source, &path).and_then(|(parent, name)| {
                if identity_at(&parent, &name)? != Some(identity)
                    || stamp_at(&parent, &name, options)?.as_ref() != Some(&expected)
                {
                    return Err(invalid(
                        crate::tr::workspace::file_changed_during_operation(&path.display()),
                    ));
                }
                rename_exclusive(
                    &parent,
                    &name,
                    &transaction.discarded,
                    &OsString::from(index.to_string()),
                )
            }),
            Undo::RemoveDirectory { path, identity } => {
                parent_of(source, &path).and_then(|(parent, name)| {
                    if identity_at(&parent, &name)? != Some(identity) {
                        return Err(invalid(
                            crate::tr::workspace::FOLDER_REPLACED_DURING_OPERATION.get(),
                        ));
                    }
                    let name = c_name(&name)?;
                    platform_fs::unlink_at(&parent.0, &name, true)
                })
            }
            Undo::RestoreMode {
                path,
                identity,
                before,
                after,
            } => source.descend(&path).and_then(|directory| {
                if directory.identity()? != identity
                    || directory.0.metadata()?.mode() & 0o7777 != after
                {
                    return Err(invalid(
                        crate::tr::workspace::FOLDER_PERMISSIONS_CHANGED.get(),
                    ));
                }
                directory
                    .0
                    .set_permissions(fs::Permissions::from_mode(before))
            }),
        };
        if let Err(error) = result
            && errors.len() < 32
        {
            errors.push(error.to_string());
        }
        let _ = transaction.event("RollbackStep", Some(index), None);
    }
    errors
}

fn rename_exclusive(from: &Dir, from_name: &OsStr, to: &Dir, to_name: &OsStr) -> io::Result<()> {
    let from_name = c_name(from_name)?;
    let to_name = c_name(to_name)?;
    platform_fs::rename_at(
        &from.0,
        &from_name,
        &to.0,
        &to_name,
        platform_fs::Rename::Exclusive,
    )
}

fn identity_at(parent: &Dir, name: &OsStr) -> io::Result<Option<Identity>> {
    Ok(stat_at(parent, name)?.map(|stat| Identity {
        device: platform_fs::device_number(stat.st_dev),
        inode: stat.st_ino,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_lock_releases_even_with_a_duplicate_open_descriptor() {
        let path = std::env::temp_dir().join(format!("rove-apply-lock-{}", fresh_id()));
        let first = File::create_new(&path).unwrap();
        let duplicate = first.try_clone().unwrap();
        let guard = ApplyLock::acquire(first).unwrap();
        let second = File::open(&path).unwrap();
        let attempt = ApplyLock::acquire(second);
        assert!(matches!(attempt,Err(ref e) if e.kind()==io::ErrorKind::WouldBlock));
        drop(guard);
        let next = ApplyLock::acquire(File::open(&path).unwrap()).unwrap();
        drop(next);
        drop(duplicate);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn rollback_restores_original_and_preserves_a_concurrent_destination() {
        let root = std::env::temp_dir().join(format!("rove-ai-rollback-{}", fresh_id()));
        fs::create_dir(&root).unwrap();
        let source = Dir::open_absolute(&fs::canonicalize(&root).unwrap()).unwrap();
        source.mkdir(OsStr::new("recovery"), 0o700).unwrap();
        let directory = source.child(OsStr::new("recovery")).unwrap();
        directory.mkdir(OsStr::new("backups"), 0o700).unwrap();
        directory.mkdir(OsStr::new("staged"), 0o700).unwrap();
        directory.mkdir(OsStr::new("discarded"), 0o700).unwrap();
        let mut transaction = Transaction {
            backups: directory.child(OsStr::new("backups")).unwrap(),
            staged: directory.child(OsStr::new("staged")).unwrap(),
            discarded: directory.child(OsStr::new("discarded")).unwrap(),
            events: open_at(
                &directory,
                OsStr::new("events"),
                libc::O_WRONLY | libc::O_CREAT,
                0o600,
            )
            .unwrap(),
            directory,
            path: root.join("recovery"),
        };
        fs::write(root.join("recovery/backups/0"), "original").unwrap();
        fs::write(root.join("file"), "concurrent edit").unwrap();
        let errors = rollback(
            &source,
            &WorkspaceOptions::default(),
            &mut transaction,
            vec![Undo::Restore {
                path: "file".into(),
                backup: "0".into(),
            }],
        );
        assert_eq!(errors.len(), 1);
        assert_eq!(
            fs::read_to_string(root.join("file")).unwrap(),
            "concurrent edit"
        );
        assert_eq!(
            fs::read_to_string(root.join("recovery/backups/0")).unwrap(),
            "original"
        );
        fs::remove_file(root.join("file")).unwrap();
        let errors = rollback(
            &source,
            &WorkspaceOptions::default(),
            &mut transaction,
            vec![Undo::Restore {
                path: "file".into(),
                backup: "0".into(),
            }],
        );
        assert!(errors.is_empty());
        assert_eq!(fs::read_to_string(root.join("file")).unwrap(), "original");
        fs::remove_dir_all(root).unwrap();
    }
}
