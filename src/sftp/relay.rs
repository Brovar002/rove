//! F5 between two live SFTP sessions. Only a bounded block of the payload
//! crosses the client at a time. Nothing is stored on the local filesystem.
use super::transfer::{
    DownloadMode, Pending, Receipt,
    plan::{Node, Plan as Tree},
    temporary_name, validate_sources,
};
use super::{
    CLEANUP, Login, RenameSource, Sftp, Wire, check, invalid, remote_entry, remote_path,
    trash::{directory, reserved},
    wire::Attr,
};
use crate::{
    app::Tab,
    tr::{self, relay_extra as text},
    transfer_options::Options,
};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

#[cfg(test)]
mod tests;

/// Cached rows and connection descriptors only. The queue owns the live pair.
#[derive(Clone)]
pub(crate) struct Plan {
    pub from: String,
    pub to: String,
    pub from_login: Login,
    pub to_login: Login,
    pub source: PathBuf,
    pub target: PathBuf,
    pub sources: Vec<PathBuf>,
    pub options: Options,
    stamps: Vec<RenameSource>,
}

fn changed() -> io::Error {
    io::Error::other(text::CHANGED.get())
}

impl Plan {
    /// Export the same untrusted listing attributes checked by an ordinary F5.
    /// No session, open handle or cached file content is part of this snapshot.
    pub(crate) fn listing(&self) -> impl Iterator<Item = (&Path, u64, u32, u32)> {
        self.stamps
            .iter()
            .map(|s| (s.path.as_path(), s.size, s.mode, s.modified))
    }

    pub(crate) fn restore(
        (from, from_login, source): (String, Login, PathBuf),
        (to, to_login, target): (String, Login, PathBuf),
        rows: Vec<(PathBuf, u64, u32, u32)>,
    ) -> io::Result<Self> {
        remote_path(&source)?;
        remote_path(&target)?;
        if reserved(&target) {
            return Err(invalid(tr::remote_trash::UNSAFE_FOLDER.get()));
        }
        let sources: Vec<_> = rows.iter().map(|r| r.0.clone()).collect();
        validate_sources(&sources)?;
        let mut stamps = Vec::with_capacity(rows.len());
        for (path, size, mode, modified) in rows {
            if path.parent() != Some(&source)
                || (from == to && target.starts_with(&path))
                || !matches!(mode & 0o170000, 0o040000 | 0o100000)
            {
                return Err(changed());
            }
            stamps.push(RenameSource {
                path,
                size,
                mode,
                modified,
            });
        }
        Ok(Self {
            from,
            to,
            from_login,
            to_login,
            source,
            target,
            sources,
            stamps,
            options: Options::default(),
        })
    }

    pub(crate) fn prepare(
        source: &Tab,
        target: &Tab,
        sources: Vec<PathBuf>,
    ) -> Result<Self, &'static str> {
        let stale = tr::clipboard::VERIFICATION_FAILED.get();
        let from = source.remote.as_ref().ok_or(stale)?;
        let to = target.remote.as_ref().ok_or(stale)?;
        if source.loading
            || target.loading
            || from.listing
            || to.listing
            || from.issue.is_some()
            || to.issue.is_some()
            || !from.client().is_connected()
            || !to.client().is_connected()
        {
            return Err(stale);
        }
        if from.client().same_session(&to.client()) {
            return Err(text::SEPARATE_SESSIONS.get());
        }
        if reserved(&to.directory) {
            return Err(tr::remote_trash::UNSAFE_FOLDER.get());
        }
        validate_sources(&sources).map_err(|_| stale)?;
        let rows = (sources.len() > 1).then(|| {
            source
                .entries
                .iter()
                .map(|row| (row.path.as_path(), row))
                .collect::<HashMap<_, _>>()
        });
        let stamps = sources
            .iter()
            .map(|path| {
                let row = match &rows {
                    Some(index) => index.get(path.as_path()).copied(),
                    None => source
                        .current_entry()
                        .filter(|row| row.path == *path)
                        .or_else(|| source.entries.iter().find(|row| row.path == *path)),
                }
                .ok_or(stale)?;
                if row.is_symlink {
                    return Err(tr::sftp::UNSUPPORTED_ITEM_TYPE.get());
                }
                if from.authority == to.authority && to.directory.starts_with(path) {
                    return Err(text::OVERLAP.get());
                }
                RenameSource::prepare(&from.directory, row).map_err(|_| stale)
            })
            .collect::<Result<_, _>>()?;
        Ok(Self {
            from: from.authority.clone(),
            to: to.authority.clone(),
            from_login: from.login.clone(),
            to_login: to.login.clone(),
            source: from.directory.clone(),
            target: to.directory.clone(),
            sources,
            stamps,
            options: Options::default(),
        })
    }

    pub(crate) fn run(
        &self,
        from: &Sftp,
        to: &Sftp,
        cancel: &AtomicBool,
        paused: &AtomicBool,
        mut progress: impl FnMut(usize, u64, u64, usize, bool),
    ) -> io::Result<()> {
        if from.same_session(to) {
            return Err(invalid(text::SEPARATE_SESSIONS.get()));
        }
        // Opposite transfers acquire the same two bounded, cancellable locks
        // in a stable order even if the user swapped the panes.
        let (mut input, mut output) = if Arc::as_ptr(&from.0) < Arc::as_ptr(&to.0) {
            (from.lock(cancel)?, to.lock(cancel)?)
        } else {
            let output = to.lock(cancel)?;
            (from.lock(cancel)?, output)
        };
        remote_path(&self.source)?;
        remote_path(&self.target)?;
        directory(&mut input, &self.source, false, cancel)?;
        directory(&mut output, &self.target, false, cancel)?;
        if self.sources.len() != self.stamps.len()
            || self
                .sources
                .iter()
                .zip(&self.stamps)
                .any(|(path, stamp)| path != &stamp.path || path.parent() != Some(&self.source))
        {
            return Err(changed());
        }
        let mut tree = Tree::with_options(&self.options);
        let mut items = tree.download(&mut input, &self.sources, DownloadMode::Copy, cancel)?;
        let mut relay = Relay {
            input: &mut input,
            output: &mut output,
            cancel,
            paused,
            progress: &mut progress,
            tree,
            done: 0,
            published: 0,
        };
        // Resolve every top-level conflict before creating the first stage.
        for ((path, stamp), node) in self.sources.iter().zip(&self.stamps).zip(&mut items) {
            if !node.selected {
                continue;
            }
            if stamp.verify(relay.input, path, cancel)? != node.stamp {
                return Err(changed());
            }
            let dest = self.target.join(path.file_name().ok_or_else(changed)?);
            remote_entry(&dest)?;
            if self.options.skip_identical && relay.identical(path, &dest, node.stamp)? {
                let size = node.stamp.size.ok_or_else(changed)?;
                relay.tree.skip_file(node, size);
            } else {
                relay.output.check_absent(&dest, cancel)?;
            }
        }
        relay.report();
        check(cancel)?;
        for (path, node) in self.sources.iter().zip(&mut items) {
            if node.selected {
                relay.publish(path, node, &self.target)?;
            }
        }
        Ok(())
    }
}

struct Relay<'a> {
    input: &'a mut Wire,
    output: &'a mut Wire,
    cancel: &'a AtomicBool,
    paused: &'a AtomicBool,
    progress: &'a mut dyn FnMut(usize, u64, u64, usize, bool),
    tree: Tree,
    done: u64,
    published: usize,
}

impl Relay<'_> {
    fn report(&mut self) {
        (self.progress)(
            self.published,
            self.done,
            self.tree.total,
            self.tree.skipped,
            false,
        );
    }

    fn identical(&mut self, source: &Path, dest: &Path, stamp: Attr) -> io::Result<bool> {
        if !stamp.is_file() {
            return Ok(false);
        }
        let other = match self.output.stat(dest, self.cancel) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e),
            Ok(attr) if attr.is_file() && attr.size == stamp.size => attr,
            Ok(_) => return Ok(false),
        };
        let size = stamp.size.ok_or_else(changed)?;
        let cancel = self.cancel;
        self.verify(size, |input, output, checked| {
            let before = Receipt::digest_of(input, source, stamp, cancel, checked)?;
            let existing = Receipt::digest_of(output, dest, other, cancel, checked)?;
            if input.stat(source, cancel)? != stamp {
                return Err(changed());
            }
            Ok(before == existing)
        })
    }

    // Each verification reads the original and the destination separately.
    // A pause during either read can invalidate an earlier block without a
    // detectable size or SFTP v3 timestamp change. Repeat both after resuming.
    fn verify<T>(
        &mut self,
        size: u64,
        mut visit: impl FnMut(&mut Wire, &mut Wire, &mut dyn FnMut(u64)) -> io::Result<T>,
    ) -> io::Result<T> {
        let total = size.saturating_mul(2);
        loop {
            self.paused.store(false, Ordering::Release);
            let mut verified = 0u64;
            let mut advance = |n| {
                verified = verified.saturating_add(n);
                (self.progress)(self.published, verified, total, self.tree.skipped, true);
            };
            advance(0);
            let result = visit(self.input, self.output, &mut advance)?;
            if !self.paused.load(Ordering::Acquire) {
                return Ok(result);
            }
        }
    }

    fn publish(&mut self, source: &Path, node: &mut Node<Attr>, target: &Path) -> io::Result<()> {
        let cancel = self.cancel;
        let stage = target.join(temporary_name(""));
        let item = stage.join("item");
        let dest = target.join(source.file_name().ok_or_else(changed)?);
        remote_entry(&item)?;
        self.output.mkdir_checked(&stage, cancel, |wire| {
            directory(wire, target, false, cancel)
        })?;
        let mut pending = Pending::default();
        let result = (|| {
            pending.directory(self.output, &stage, cancel)?;
            directory(self.output, &stage, true, cancel)?;
            let start = self.done;
            self.copy(source, &item, node, &mut pending)?;
            self.verify(self.done - start, |input, output, advance| {
                verify_pair(
                    input,
                    output,
                    (source, &item),
                    node,
                    &pending,
                    cancel,
                    advance,
                )
            })?;
            pending.verify(self.output, cancel, false)?;
            self.output.rename_checked(&item, &dest, cancel, |wire| {
                directory(wire, target, false, cancel)?;
                pending.entries[&stage].verify(wire, &stage, cancel, false)?;
                pending.entries[&item].verify(wire, &item, cancel, false)
            })
        })();
        if let Err(error) = result {
            if pending.discard(self.output, &stage) {
                return Err(error);
            }
            return Err(io::Error::other(
                tr::sftp::CheckStagingFolder {
                    error: &error,
                    path: &stage.display(),
                }
                .render(),
            ));
        }
        let cleaned = self.output.cleanup(|wire| {
            pending.entries[&stage].verify(wire, &stage, &CLEANUP, false)?;
            wire.discard(&stage, true)
        });
        // The rename is final even if removing its empty wrapper fails.
        self.published += 1;
        self.report();
        cleaned.map_err(|_| io::Error::other(tr::sftp::cleanup_failed(&stage.display())))
    }

    fn copy(
        &mut self,
        source: &Path,
        dest: &Path,
        node: &mut Node<Attr>,
        pending: &mut Pending,
    ) -> io::Result<()> {
        let cancel = self.cancel;
        remote_entry(dest)?;
        self.report();
        check(cancel)?;
        let parent = dest.parent().ok_or_else(changed)?;
        let folder = pending.entries.get(parent).ok_or_else(changed)?;
        let before = self.input.stat(source, cancel)?;
        // A READDIR reply can omit fields. Capture a complete LSTAT only
        // after checking all fields that were available during planning.
        let planned = node.stamp;
        if planned.mode != before.mode
            || (planned.size.is_some() && planned.size != before.size)
            || (planned.owner.is_some() && planned.owner != before.owner)
            || (planned.mtime.is_some() && planned.mtime != before.mtime)
        {
            return Err(changed());
        }
        node.stamp = before;
        if before.is_dir() {
            directory(self.input, source, false, cancel)?;
            self.output.mkdir_checked(dest, cancel, |wire| {
                folder.verify(wire, parent, cancel, false)
            })?;
            pending.directory(self.output, dest, cancel)?;
            for (name, child) in &mut node.children {
                self.copy(
                    &source.join(name.as_os_str()),
                    &dest.join(name.as_os_str()),
                    child,
                    pending,
                )?;
            }
            return Ok(());
        }
        folder.verify(self.output, parent, cancel, false)?;
        let executable = before.mode.is_some_and(|mode| mode & 0o100 != 0);
        let handle = self.output.open(dest, true, executable, cancel)?;
        let mut offset = 0;
        let mut hash = Sha256::new();
        let copied = Receipt::stream(self.input, source, before, cancel, |block| {
            self.output.write(&handle, offset, block, cancel)?;
            hash.update(block);
            offset += block.len() as u64;
            self.done = self
                .done
                .checked_add(block.len() as u64)
                .ok_or_else(changed)?;
            (self.progress)(
                self.published,
                self.done,
                self.tree.total,
                self.tree.skipped,
                false,
            );
            check(cancel)
        });
        // Even a cancelled file gets a receipt for its acknowledged prefix.
        // Never delete a replacement or a write of uncertain length.
        let metadata = self.output.cleanup(|wire| wire.fstat(&handle, &CLEANUP));
        let closed = self.output.close(&handle);
        let metadata = metadata?;
        if !metadata.is_file() || metadata.size != Some(offset) {
            return Err(changed());
        }
        pending.entries.insert(
            dest.to_owned(),
            Receipt {
                metadata,
                digest: Some(hash.finalize().into()),
            },
        );
        copied?;
        closed
    }
}

fn verify_pair(
    input: &mut Wire,
    output: &mut Wire,
    paths: (&Path, &Path),
    node: &Node<Attr>,
    pending: &Pending,
    cancel: &AtomicBool,
    checked: &mut dyn FnMut(u64),
) -> io::Result<()> {
    let (source, dest) = paths;
    let receipt = pending.entries.get(dest).ok_or_else(changed)?;
    if !node.stamp.is_file() || node.stamp.size == Some(0) {
        checked(0);
        check(cancel)?;
    }
    if let Some(expected) = receipt.digest {
        if Receipt::digest_of(input, source, node.stamp, cancel, checked)? != expected
            || Receipt::digest_of(output, dest, receipt.metadata, cancel, checked)? != expected
        {
            return Err(changed());
        }
    } else {
        directory(input, source, false, cancel)?;
        receipt.verify(output, dest, cancel, false)?;
        for (name, child) in &node.children {
            verify_pair(
                input,
                output,
                (&source.join(name), &dest.join(name)),
                child,
                pending,
                cancel,
                checked,
            )?;
        }
    }
    if input.stat(source, cancel)? != node.stamp {
        return Err(changed());
    }
    Ok(())
}
