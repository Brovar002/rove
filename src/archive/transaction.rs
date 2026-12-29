//! Atomic ZIP publication. The old file becomes the private undo record.
//! A changed target or a missing original always stops before replacement.
use super::{
    Archive, Stamp, changed, check,
    rewrite::{self, Change},
    source_file, transfer,
};
use crate::{platform::fs as at, tr::zip_actions as words};
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

fn protected() -> io::Error {
    io::Error::other(words::PROTECTED.get())
}

fn parent(path: &Path) -> io::Result<&Path> {
    path.parent().ok_or_else(protected)
}

fn pin(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY | libc::O_CLOEXEC)
        .open(path)
}

fn identity(file: &File) -> io::Result<(u64, u64)> {
    let meta = file.metadata()?;
    Ok((meta.dev(), meta.ino()))
}

fn current(path: &Path) -> io::Result<Stamp> {
    let meta = fs::symlink_metadata(path)?;
    let stamp = Stamp::from(meta);
    if !stamp.replaceable {
        return Err(protected());
    }
    Ok(stamp)
}

// A swap updates ctime. The same file must still have the same size, mtime
// and contents when it reappears after an intervening Undo.
fn same(a: &Stamp, b: &Stamp) -> bool {
    a.dev == b.dev && a.inode == b.inode && a.len == b.len && a.modified == b.modified
}

fn hash(path: &Path, stamp: &Stamp, cancel: &AtomicBool) -> io::Result<[u8; 32]> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let mut file = source_file(path)?;
    let before = Stamp::from(file.metadata()?);
    if !same(&before, stamp) {
        return Err(changed());
    }
    let mut digest = Sha256::new();
    let mut bytes = vec![0; 128 * 1024];
    loop {
        check(cancel)?;
        let n = file.read(&mut bytes)?;
        if n == 0 {
            break;
        }
        digest.update(&bytes[..n]);
    }
    if before != current(path)? {
        return Err(changed());
    }
    Ok(digest.finalize().into())
}

fn copy_metadata(original: &File, staged: &File) -> io::Result<()> {
    let metadata = original.metadata()?;
    if metadata.uid() != staged.metadata()?.uid() {
        return Err(protected());
    }
    if metadata.gid() != staged.metadata()?.gid() {
        use std::os::fd::AsRawFd;
        // SAFETY: this is our open file. Leave its owner unchanged.
        if unsafe { libc::fchown(staged.as_raw_fd(), !0, metadata.gid()) } != 0 {
            return Err(protected());
        }
    }
    at::copy_file(original, staged, at::CopyMode::AttributesAndAcl)?;
    staged.set_permissions(fs::Permissions::from_mode(metadata.mode() & 0o777))?;
    staged.sync_all()
}

struct Backup {
    path: PathBuf,
    dir: (u64, u64),
    owned: Option<Stamp>,
    // Armed immediately before mutating files outside the ZIP. A failing
    // Trash operation can move a file without returning a recovery receipt.
    retain: bool,
}
impl Backup {
    fn new(parent: &Path) -> io::Result<Self> {
        let dir = parent.join(format!(".rove-zip-{:032x}", at::temporary_nonce()));
        fs::DirBuilder::new().mode(0o700).create(&dir)?;
        let pinned = pin(&dir)?;
        Ok(Self {
            path: dir.join("version.zip"),
            dir: identity(&pinned)?,
            owned: None,
            retain: false,
        })
    }
    fn inherit(&mut self, original: &File) -> io::Result<File> {
        let before = current(&self.path)?;
        self.owned = Some(before.clone());
        let staged = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&self.path)?;
        if Stamp::from(staged.metadata()?) != before {
            return Err(changed());
        }
        let copied = copy_metadata(original, &staged);
        // Installing metadata changes ctime. Refresh our cleanup receipt
        // before any further cancellation point, even on a partial failure.
        let after = Stamp::from(staged.metadata()?);
        if !same(&before, &after) || current(&self.path)? != after {
            return Err(changed());
        }
        self.owned = Some(after);
        copied?;
        Ok(staged)
    }

    fn error(&self) -> io::Error {
        io::Error::other(words::backup(&self.path.display()))
    }

    fn explain(&self, error: io::Error) -> io::Error {
        if self.retain {
            io::Error::other(format!("{error} {}", self.error()))
        } else {
            error
        }
    }

    fn rollback(
        &mut self,
        published: &Archive,
        parent_id: (u64, u64),
        error: io::Error,
    ) -> io::Error {
        if swap(published.path(), &published.stamp, self, parent_id).is_err() {
            self.retain = true;
        }
        self.explain(error)
    }
}
impl Drop for Backup {
    fn drop(&mut self) {
        if self.retain {
            return;
        }
        let Some(dir) = self.path.parent() else {
            return;
        };
        if !pin(dir)
            .and_then(|d| identity(&d))
            .is_ok_and(|id| id == self.dir)
        {
            return;
        }
        if let Some(expected) = &self.owned
            && current(&self.path).is_ok_and(|stamp| &stamp == expected)
        {
            let _ = fs::remove_file(&self.path);
        }
        let _ = fs::remove_dir(dir);
    }
}

fn swap(
    path: &Path,
    expected: &Stamp,
    backup: &mut Backup,
    parent_id: (u64, u64),
) -> io::Result<Stamp> {
    let target = pin(parent(path)?)?;
    let staging = pin(parent(&backup.path)?)?;
    if identity(&target)? != parent_id || identity(&staging)? != backup.dir {
        return Err(changed());
    }
    let other = backup.owned.clone().ok_or_else(changed)?;
    let name = at::c_path(Path::new(path.file_name().ok_or_else(protected)?))?;
    let exchange = || {
        at::rename_at(
            &target,
            &name,
            &staging,
            c"version.zip",
            at::Rename::Exchange,
        )
    };
    if &current(path)? != expected || current(&backup.path)? != other {
        return Err(changed());
    }
    exchange()?;
    backup.owned = None;
    // Keep an unexpected displaced item. Never delete the only copy when
    // either parent disappeared or got exchanged during the rename.
    let after = current(path).map_err(|_| backup.error())?;
    let displaced = current(&backup.path).map_err(|_| backup.error())?;
    if !same(&after, &other) || !same(&displaced, expected) {
        if same(&after, &other) && current(path)? == after && current(&backup.path)? == displaced {
            exchange().map_err(|_| backup.error())?;
            if let Ok(now) = current(&backup.path)
                && same(&now, &other)
            {
                backup.owned = Some(now);
            }
            return Err(changed());
        }
        return Err(backup.error());
    }
    backup.owned = Some(displaced);
    let _ = target.sync_all();
    let _ = staging.sync_all();
    Ok(after)
}

pub(crate) struct Update {
    pub archive: Archive,
    pub undo: Undo,
}

pub(crate) struct Undo {
    original: Archive,
    backup: Backup,
    parent: (u64, u64),
    installed: Stamp,
    digest: [u8; 32],
    side: Option<transfer::Undo>,
}

impl Undo {
    pub(crate) fn path(&self) -> &Path {
        self.original.path()
    }
    pub(crate) fn apply(&mut self, cancel: &AtomicBool) -> io::Result<Archive> {
        self.restore(cancel)
            .map_err(|error| self.backup.explain(error))
    }

    fn restore(&mut self, cancel: &AtomicBool) -> io::Result<Archive> {
        let path = self.original.path();
        let actual = current(path)?;
        if !same(&self.installed, &actual)
            || hash(path, &actual, cancel)? != self.digest
            || Some(current(&self.backup.path)?) != self.backup.owned
            || identity(&pin(parent(path)?)?)? != self.parent
        {
            return Err(changed());
        }
        check(cancel)?;
        if let Some(moves) = &mut self.side {
            moves.apply(cancel, || self.backup.retain = true)?;
            self.side = None;
        }
        let stamp = swap(path, &actual, &mut self.backup, self.parent)?;
        self.backup.retain = false;
        Ok(Archive {
            stamp,
            ..self.original.clone()
        })
    }
}

pub(crate) fn apply(
    archive: &Archive,
    change: &Change,
    move_files: Option<transfer::Transfer>,
    cancel: &AtomicBool,
) -> io::Result<Update> {
    check(cancel)?;
    if move_files
        .as_ref()
        .is_some_and(|action| !action.matches(change))
    {
        return Err(changed());
    }
    if !archive.writable() {
        return Err(io::Error::other(words::CANNOT_UPDATE.get()));
    }
    let path = archive.path();
    let folder = parent(path)?;
    let parent_id = identity(&pin(folder)?)?;
    let original = source_file(path)?;
    archive.verify(&original)?;
    if current(path)? != archive.stamp {
        return Err(changed());
    }
    let mut backup = Backup::new(folder)?;
    rewrite::build(archive, change, &backup.path, cancel)?;
    let staged = backup.inherit(&original)?;
    let mut ready = Archive::open(&backup.path, cancel)?;
    ready.verify(&staged)?;
    if backup.owned.as_ref() != Some(&ready.stamp) {
        return Err(changed());
    }
    let digest = hash(&backup.path, &ready.stamp, cancel)?;
    let prepared = move_files
        .map(|t| t.prepare(archive, &ready, cancel))
        .transpose()?;
    archive.verify(&original)?;
    check(cancel)?;
    ready.stamp = swap(path, &archive.stamp, &mut backup, parent_id)?;
    ready.path = path.to_owned();
    let side = if let Some(action) = prepared {
        match action.finish(&ready, || backup.retain = true) {
            Ok(undo) => {
                backup.retain = false;
                Some(undo)
            }
            Err(error) => return Err(backup.rollback(&ready, parent_id, error)),
        }
    } else {
        None
    };
    Ok(Update {
        undo: Undo {
            original: archive.clone(),
            backup,
            parent: parent_id,
            installed: ready.stamp.clone(),
            digest,
            side,
        },
        archive: ready,
    })
}

#[cfg(test)]
mod tests;
