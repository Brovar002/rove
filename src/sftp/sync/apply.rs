//! Validate and stage the entire selection on the destination volume before
//! publishing anything. Each successful mutation adds a conditional inverse.
use super::io_side::Content;
use super::*;
use crate::platform::fs;
use std::ffi::OsString;

type Directories = BTreeMap<PathBuf, Meta>;

fn leaf(path: &Path) -> io::Result<&OsStr> {
    path.file_name().ok_or_else(|| stale(path))
}

fn ascend(path: &Path) -> io::Result<&Path> {
    path.parent().ok_or_else(|| stale(path))
}

impl Plan {
    pub(crate) fn apply(
        &self,
        selected: &[bool],
        cancel: &AtomicBool,
        mut update: impl FnMut(Progress),
    ) -> io::Result<Report> {
        let cx = Connection {
            client: &self.index.client,
            cancel,
        };
        check(cancel)?;
        let mut flags = selected.to_vec();
        if flags.len() != self.items.len()
            || !flags.iter().any(|&v| v)
            || self.local != self.index.roots[LOCAL]
            || self.remote != self.index.roots[REMOTE]
        {
            return Err(invalid(text::INVALID_SELECTION.get()));
        }
        self.select_dependencies(&mut flags);
        let mut progress = Progress::default();
        let source = if self.upload { LOCAL } else { REMOTE };
        let dest = 1 - source;
        for (i, item) in self.items.iter().enumerate() {
            if flags[i] {
                if self
                    .index
                    .entries
                    .get(&item.path)
                    .and_then(|pair| item_for(&item.path, pair, self.upload))
                    .as_ref()
                    != Some(item)
                {
                    return Err(invalid(text::INVALID_SELECTION.get()));
                }
                progress.total = progress.total.checked_add(item.bytes).ok_or_else(limit)?;
                // Check the source, staged copy and installed copy. Replacements
                // also check the existing destination and its moved backup.
                let old = match self.index.entries[&item.path][dest].map(|r| r.meta.node) {
                    Some(Node::File(n)) => n,
                    _ => 0,
                };
                progress.verify_total = item
                    .bytes
                    .checked_mul(3)
                    .and_then(|bytes| bytes.checked_add(old.checked_mul(2)?))
                    .and_then(|bytes| progress.verify_total.checked_add(bytes))
                    .ok_or_else(limit)?;
            }
        }
        let roots = [
            Directory::open(&self.local, false, cx)?,
            Directory::open(&self.remote, true, cx)?,
        ];
        for (i, root) in roots.iter().enumerate() {
            // The first comparison can still include directory times. Staging
            // subsequently changes them, so later checks use identity only.
            if self.index.ids[i] != root.meta {
                return Err(stale(&root.path));
            }
        }
        let nonce = fs::temporary_nonce();
        let name = OsString::from(format!(
            ".rove-sync-backup-{:016x}-{:x}",
            nonce >> 64,
            nonce as u64
        ));
        let recovery = roots[dest].path.join(&name);
        let stage = roots[dest]
            .mkdir(&name, cx.cleanup())
            .and_then(|id| roots[dest].child(&name, id, cx.cleanup()))
            .map_err(|error| recovery_error(error, &recovery))?;
        let mut tx = Transaction {
            plan: self,
            roots,
            source,
            dest,
            stage,
            stage_dirs: Directories::new(),
            created: Directories::new(),
            pending: BTreeMap::new(),
            committed: Vec::new(),
        };
        let result = (|| {
            update(progress);
            for (i, on) in flags.iter().enumerate() {
                if *on {
                    check(cancel)?;
                    tx.prepare(i, cx, |bytes| {
                        progress.bytes += bytes;
                        update(progress);
                    })?;
                    progress.scanned += 1;
                    update(progress);
                }
            }
            for (i, on) in flags.iter().enumerate() {
                if *on {
                    check(cancel)?;
                    tx.publish(i, cx, |phase, bytes| {
                        progress.phase = phase;
                        progress.verified += bytes;
                        update(progress);
                    })?;
                    progress.applied += 1;
                    progress.phase = Phase::Publish;
                    update(progress);
                }
            }
            check(cancel)
        })();

        let wrote = !tx.committed.is_empty();
        let rollback = result.is_ok() || tx.rollback(cx.cleanup());
        let retained = !rollback || !tx.clean(&name, cx.cleanup());
        if let Err(error) = result {
            if retained {
                return Err(recovery_error(error, &recovery));
            }
            let message = if !wrote {
                error.to_string()
            } else {
                format!("{error} · {}", messages::CHANGES_ROLLED_BACK.get())
            };
            return Err(io::Error::new(error.kind(), message));
        }
        Ok(Report {
            applied: progress.applied,
            bytes: progress.bytes,
            backup: retained.then_some(recovery),
        })
    }
}

fn recovery_error(error: io::Error, folder: &Path) -> io::Error {
    // A disconnected server may have acted on a request even when its reply
    // was lost. Never retry a write automatically or hide the recovery path.
    let kind = if error.kind() == io::ErrorKind::Interrupted {
        // A cancellation with recovery files must still reach the error UI.
        io::ErrorKind::Other
    } else {
        error.kind()
    };
    io::Error::new(
        kind,
        format!("{error} · {}", text::recovery(&folder.display())),
    )
}

enum Change {
    Directory(usize),
    Backup(usize),
    Install(usize, Revision),
    Swap(usize, Revision),
}

struct Transaction<'a> {
    plan: &'a Plan,
    roots: [Directory; 2],
    source: usize,
    dest: usize,
    stage: Directory,
    stage_dirs: Directories,
    created: Directories,
    pending: BTreeMap<usize, Revision>,
    committed: Vec<Change>,
}

impl Transaction<'_> {
    fn parent(&self, side: usize, path: &Path, cx: Connection<'_>) -> io::Result<Directory> {
        let root = &self.roots[side];
        let mut dir = Directory::open(&root.path, side == REMOTE, cx)?;
        if !root.meta.same_directory(dir.meta) {
            return Err(stale(&root.path));
        }
        let mut prefix = PathBuf::new();
        for name in ascend(path)?.iter() {
            prefix.push(name);
            let meta = self
                .plan
                .index
                .entries
                .get(&prefix)
                .and_then(|pair| pair[side])
                .map(|e| e.meta)
                .or_else(|| self.created.get(&prefix).copied())
                .ok_or_else(|| stale(&prefix))?;
            dir = dir.child(name, meta, cx)?;
        }
        Ok(dir)
    }

    fn stage_parent(
        &mut self,
        path: &Path,
        create: bool,
        cx: Connection<'_>,
    ) -> io::Result<Directory> {
        let mut dir = Directory::open(&self.stage.path, self.dest == REMOTE, cx)?;
        if !self.stage.meta.same_directory(dir.meta) {
            return Err(stale(&self.stage.path));
        }
        let mut prefix = PathBuf::new();
        for name in ascend(path)?.iter() {
            prefix.push(name);
            let meta = if let Some(meta) = self.stage_dirs.get(&prefix) {
                *meta
            } else if create {
                let meta = dir.mkdir(name, cx)?;
                self.stage_dirs.insert(prefix.clone(), meta);
                meta
            } else {
                return Err(stale(&prefix));
            };
            dir = dir.child(name, meta, cx)?;
        }
        Ok(dir)
    }

    fn pending_name(&self, i: usize) -> io::Result<OsString> {
        let item = &self.plan.items[i];
        if self.dest == REMOTE && item.kind == Kind::Replace {
            // Reserve the relative name for the original on SFTP. All
            // ".rove-" names are excluded from the comparison itself.
            Ok(OsString::from(format!(".rove-pending-{i}")))
        } else {
            Ok(leaf(&item.path)?.to_owned())
        }
    }

    fn prepare(
        &mut self,
        i: usize,
        cx: Connection<'_>,
        advance: impl FnMut(u64),
    ) -> io::Result<()> {
        let item = &self.plan.items[i];
        let pair = self.plan.index.entries[&item.path];
        let source = pair[self.source].ok_or_else(|| stale(&item.path))?;
        let parent = self.parent(self.source, &item.path, cx)?;
        let name = leaf(&item.path)?;
        if item.kind == Kind::Directory {
            if parent.lookup(name, cx)? != Some(source.meta) {
                return Err(stale(&item.path));
            }
        } else {
            let stage = self.stage_parent(&item.path, true, cx)?;
            let temp = self.pending_name(i)?;
            let existing = if self.dest == LOCAL && pair[LOCAL].is_some() {
                Some(self.parent(LOCAL, &item.path, cx)?)
            } else {
                None
            };
            let content = Content {
                original_parent: existing.as_ref(),
                parent: &parent,
                name,
                source,
                old: pair[self.dest],
            };
            let revision = stage.stage(&temp, content, cx, advance)?;
            self.pending.insert(i, revision);
        }
        Ok(())
    }

    fn publish(
        &mut self,
        i: usize,
        cx: Connection<'_>,
        mut report: impl FnMut(Phase, u64),
    ) -> io::Result<()> {
        report(Phase::Verify, 0);
        let item = &self.plan.items[i];
        let pair = self.plan.index.entries[&item.path];
        let name = leaf(&item.path)?;
        let from = self.parent(self.source, &item.path, cx)?;
        let to = self.parent(self.dest, &item.path, cx)?;
        let source = pair[self.source].ok_or_else(|| stale(&item.path))?;
        if item.kind == Kind::Directory {
            if from.lookup(name, cx)? != Some(source.meta) {
                return Err(stale(&item.path));
            }
            report(Phase::Publish, 0);
            check(cx.cancel)?;
            let meta = to.mkdir(name, cx.cleanup())?;
            self.created.insert(item.path.clone(), meta);
            self.committed.push(Change::Directory(i));
            return Ok(());
        }
        let stage = self.stage_parent(&item.path, false, cx)?;
        let temp = self.pending_name(i)?;
        let revision = self.pending[&i];
        from.verify_progress(name, source, false, cx, |n| report(Phase::Verify, n))?;
        stage.verify_progress(&temp, revision, false, cx, |n| report(Phase::Verify, n))?;
        if let Some(old) = pair[self.dest] {
            to.verify_progress(name, old, false, cx, |n| report(Phase::Verify, n))?;
            report(Phase::Publish, 0);
            check(cx.cancel)?;
            // Never interrupt the two renames: a cancellation between them
            // could otherwise strand a previously visible file in the backup.
            let commit = cx.cleanup();
            if self.dest == LOCAL {
                stage.rename(&temp, &to, name, true, commit)?;
                self.pending.remove(&i);
                self.committed.push(Change::Swap(i, revision));
            } else {
                to.rename(name, &stage, name, false, commit)?;
                self.committed.push(Change::Backup(i));
                // SFTP has no exchange. Check the moved metadata immediately,
                // but keep the slow content check outside the two-rename gap.
                if stage.lookup(name, commit)? != Some(old.meta) {
                    return Err(stale(&item.path));
                }
                stage.rename(&temp, &to, name, false, commit)?;
                self.pending.remove(&i);
                self.committed.push(Change::Install(i, revision));
            }
            report(Phase::Verify, 0);
            stage.verify_progress(name, old, true, cx, |n| report(Phase::Verify, n))?;
        } else {
            report(Phase::Publish, 0);
            check(cx.cancel)?;
            stage.rename(&temp, &to, name, false, cx.cleanup())?;
            self.pending.remove(&i);
            self.committed.push(Change::Install(i, revision));
            report(Phase::Verify, 0);
        }
        to.verify_progress(name, revision, true, cx, |n| report(Phase::Verify, n))
    }

    fn rollback(&mut self, cx: Connection<'_>) -> bool {
        let mut complete = true;
        while let Some(action) = self.committed.pop() {
            if self.revert(action, cx).is_err() {
                complete = false;
            }
        }
        complete
    }

    fn revert(&mut self, action: Change, cx: Connection<'_>) -> io::Result<()> {
        let i = match action {
            Change::Directory(i)
            | Change::Backup(i)
            | Change::Install(i, _)
            | Change::Swap(i, _) => i,
        };
        let item = &self.plan.items[i];
        let name = leaf(&item.path)?;
        let dst = self.parent(self.dest, &item.path, cx)?;
        if matches!(action, Change::Directory(_)) {
            return dst.discard(name, self.created[&item.path].into(), cx);
        }
        let stage = self.stage_parent(&item.path, false, cx)?;
        let temp = self.pending_name(i)?;
        let original =
            || self.plan.index.entries[&item.path][self.dest].ok_or_else(|| stale(&item.path));
        match action {
            Change::Backup(_) => {
                let old = original()?;
                stage.verify_file(name, old, true, cx)?;
                stage.rename(name, &dst, name, false, cx)?;
                dst.verify_file(name, old, true, cx)
            }
            Change::Install(_, new) => {
                dst.verify_file(name, new, true, cx)?;
                dst.rename(name, &stage, &temp, false, cx)?;
                self.pending.insert(i, new);
                stage.verify_file(&temp, new, true, cx)
            }
            Change::Swap(_, new) => {
                let old = original()?;
                dst.verify_file(name, new, true, cx)?;
                stage.verify_file(name, old, true, cx)?;
                stage.rename(name, &dst, name, true, cx)?;
                self.pending.insert(i, new);
                stage.verify_file(name, new, true, cx)?;
                dst.verify_file(name, old, true, cx)
            }
            Change::Directory(_) => unreachable!(),
        }
    }

    fn clean(&mut self, stage_name: &OsStr, cx: Connection<'_>) -> bool {
        // Only remove entries which still match their recorded content.
        // Old versions and unexpected additions keep the directory nonempty.
        for (index, revision) in std::mem::take(&mut self.pending) {
            let path = &self.plan.items[index].path;
            if let Ok(dir) = self.stage_parent(path, false, cx)
                && let Ok(name) = self.pending_name(index)
            {
                let _ = dir.discard(&name, revision, cx);
            }
        }
        let dirs: Vec<_> = self.stage_dirs.keys().cloned().collect();
        for path in dirs.iter().rev() {
            if let Ok(dir) = self.stage_parent(path, false, cx)
                && let Ok(name) = leaf(path)
            {
                let _ = dir.discard(name, self.stage_dirs[path].into(), cx);
            }
        }
        self.roots[self.dest]
            .discard(stage_name, self.stage.meta.into(), cx)
            .is_ok()
    }
}
