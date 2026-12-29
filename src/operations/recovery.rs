//! Write-ahead records for local staging directories. A live worker holds
//! an exclusive lock. Process exit releases it without needing a clean shutdown.
//! Discovery never runs an interrupted operation or recursively deletes a tree.
use super::*;
use crate::{session, tr};
use serde::{Deserialize, Serialize};
use std::ffi::CString;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;

const MAX_RECORD: u64 = 64 * 1024;
// A batch contains two UTF-8 filenames and a fingerprint per row. Allow
// escaped control bytes in each name, but retain the small single-file limit.
const MAX_BATCH_RECORD: u64 = 4096 * journal::MAX_ACTIONS as u64;
const VERSION: u8 = 1;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Status {
    Recoverable,
    Occupied,
    Partial,
    Offline,
    Changed,
}

#[derive(Clone, Debug)]
pub(crate) struct Item {
    pub target: PathBuf,
    pub held: PathBuf,
    pub state: Status,
    receipt: PathBuf,
    record: Record,
}

#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq)]
pub(super) enum Kind {
    Copy,
    Resume(Box<PartialCopy>),
    #[serde(alias = "Zip")]
    Archive,
    Replacement {
        existing: Fingerprint,
        previous_dir: Id,
    },
    Batch(crate::bulk::RenameBatch),
    Rename(Fingerprint),
    Undo(Fingerprint),
}

#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq)]
pub(super) struct PartialCopy {
    #[serde(with = "session::stored_path")]
    pub(super) source: PathBuf,
    pub(super) stamp: Fingerprint,
    pub(super) moving: bool,
    pub(super) replaced: Option<Fingerprint>,
    pub(super) incoming: Id,
}

type Id = (u64, u64);
fn id(fp: &Fingerprint) -> Id {
    (fp.device, fp.inode)
}

fn changed() -> io::Error {
    io::Error::other(tr::recovery::CHANGED.get())
}

fn directory_id(path: &Path) -> io::Result<Id> {
    let dir = fingerprint(path)?;
    if !dir.is_directory() {
        return Err(changed());
    }
    Ok(id(&dir))
}

#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
struct Record {
    version: u8,
    #[serde(with = "session::stored_path")]
    target: PathBuf,
    parent: Id,
    stage: Id,
    kind: Kind,
}

fn store() -> PathBuf {
    session::state_path().with_file_name("recovery")
}

fn private_dir(root: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(root)?;
    if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            tr::recovery::PRIVATE_FOLDER.get(),
        ));
    }
    Ok(())
}

// A concurrent fork may keep a duplicate descriptor open until exec.
// Release the lock at the end of the operation so discovery and restore
// can follow each other immediately, even while that duplicate exists.
struct ReceiptLock(File);

impl std::ops::Deref for ReceiptLock {
    type Target = File;
    fn deref(&self) -> &File {
        &self.0
    }
}

impl Drop for ReceiptLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

pub(crate) struct Ticket {
    path: PathBuf,
    lock: ReceiptLock,
    parent: Id,
}

fn still_ours(path: &Path, file: &File) -> bool {
    file.metadata().is_ok_and(|open| {
        fs::symlink_metadata(path).is_ok_and(|current| {
            current.is_file() && (current.dev(), current.ino()) == (open.dev(), open.ino())
        })
    })
}

impl Ticket {
    fn write(root: &Path, stage: &Stage, target: &Path, kind: Kind) -> io::Result<Self> {
        let parent = stage.path.parent().ok_or_else(changed)?.canonicalize()?;
        if target.parent().ok_or_else(changed)?.canonicalize()? != parent
            || directory_id(&stage.path)? != id(&stage.identity)
        {
            return Err(changed());
        }
        let parent_id = directory_id(&parent)?;
        let record = Record {
            version: VERSION,
            target: parent.join(target.file_name().ok_or_else(changed)?),
            parent: parent_id,
            stage: id(&stage.identity),
            kind,
        };
        Self::persist(root, &stage.path, stage.ticket.as_ref(), record)
    }

    pub(crate) fn batch(
        target: &Path,
        parent: Id,
        stage: &Path,
        id: Id,
        batch: crate::bulk::RenameBatch,
    ) -> io::Result<Self> {
        let folder = target.parent().ok_or_else(changed)?.canonicalize()?;
        if directory_id(&folder)? != parent || directory_id(stage)? != id {
            return Err(changed());
        }
        let record = Record {
            version: VERSION,
            target: folder.join(target.file_name().ok_or_else(changed)?),
            parent,
            stage: id,
            kind: Kind::Batch(batch),
        };
        Self::persist(&store_for(stage), stage, None, record)
    }

    // The lock follows the inode when switching phases. Before publishing
    // we must know whether a missing slot is at its old or its new name,
    // including for cycles consisting of several links to the same inode.
    pub(crate) fn publishing(&mut self, value: bool) -> io::Result<()> {
        switch_phase(&mut self.path, &self.lock, value)
    }

    fn persist(
        root: &Path,
        stage: &Path,
        previous: Option<&Self>,
        record: Record,
    ) -> io::Result<Self> {
        let path = root
            .join(stage.file_name().ok_or_else(changed)?)
            .with_extension("json");
        let bytes = serde_json::to_vec(&record).map_err(io::Error::other)?;
        if bytes.len() as u64 > record_limit(&path) {
            return Err(changed());
        }

        DirBuilder::new().recursive(true).mode(0o700).create(root)?;
        private_dir(root)?;
        let temp = path.with_extension("tmp");
        let mut lock = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)?;
        let result = (|| {
            lock.try_lock()?;
            lock.write_all(&bytes)?;
            // An unfinished copy contains no originals. Sync the replacement
            // record before the first rename that puts user data at risk.
            let protect = !matches!(record.kind, Kind::Copy | Kind::Archive);
            if protect {
                lock.sync_all()?;
            }
            if let Some(old) = previous {
                if old.path != path || !still_ours(&path, &old.lock) {
                    return Err(changed());
                }
                fs::rename(&temp, &path)?;
            } else {
                rename_exclusive(&temp, &path)?;
            }
            if protect {
                File::open(root)?.sync_all()?;
            }
            Ok(())
        })();
        if let Err(error) = result {
            if still_ours(&temp, &lock) {
                let _ = fs::remove_file(&temp);
            }
            return Err(error);
        }
        Ok(Self {
            path,
            lock: ReceiptLock(lock),
            parent: record.parent,
        })
    }

    pub(crate) fn retire_if_finished(&self, stage: &Path) {
        // A missing mount also makes the stage disappear. Keep its record
        // until we can confirm the original parent is present.
        if stage.parent().and_then(|p| directory_id(p).ok()) == Some(self.parent)
            && matches!(optional_fingerprint(stage), Ok(None))
            && still_ours(&self.path, &self.lock)
        {
            let _ = fs::remove_file(&self.path);
        }
        #[cfg(test)]
        if let Some(root) = self.path.parent()
            && root.extension().is_some_and(|ext| ext == "test-state")
            && root.parent() == Some(std::env::temp_dir().as_path())
        {
            if still_ours(&self.path, &self.lock) {
                let _ = fs::remove_file(&self.path);
            }
            let _ = fs::remove_dir(root);
        }
    }
}

fn store_for(stage: &Path) -> PathBuf {
    // Unit tests never use the developer's session or its journal.
    #[cfg(test)]
    if std::env::var_os("ROVE_TEST_TRANSFER_CHILD").is_none() {
        return std::env::temp_dir()
            .join(stage.file_name().unwrap())
            .with_extension("test-state");
    }
    let _ = stage;
    store()
}

fn switch_phase(path: &mut PathBuf, lock: &ReceiptLock, publishing: bool) -> io::Result<()> {
    let name = stage_name(path).ok_or_else(changed)?;
    if !name.starts_with(".rove-rename-") || !still_ours(path, lock) {
        return Err(changed());
    }
    let next = path.with_file_name(name).with_extension(if publishing {
        "publishing.json"
    } else {
        "json"
    });
    if *path != next {
        rename_exclusive(path, &next)?;
        *path = next;
    }
    File::open(path.parent().ok_or_else(changed)?)?.sync_all()
}

impl Stage {
    pub(super) fn track(&mut self, target: &Path, kind: Kind) -> io::Result<()> {
        let root = store_for(&self.path);
        self.ticket = Some(Ticket::write(&root, self, target, kind).map_err(|error| {
            if volume::storage_error(&error).is_some() {
                error
            } else {
                io::Error::new(error.kind(), tr::recovery::record_failed(&error))
            }
        })?);
        Ok(())
    }

    pub(super) fn protect_previous(
        &mut self,
        target: &Path,
        existing: &Fingerprint,
    ) -> io::Result<()> {
        let previous_dir = directory_id(&self.path.join("previous"))?;
        self.track(
            target,
            Kind::Replacement {
                existing: existing.clone(),
                previous_dir,
            },
        )
    }
}

fn stage_name(path: &Path) -> Option<&str> {
    let stem = path.file_name()?.to_str()?.strip_suffix(".json")?;
    if stem.starts_with(".rove-rename-") {
        let name = stem.strip_suffix(".publishing").unwrap_or(stem);
        let mut fields = name.strip_prefix(".rove-rename-")?.split('-');
        return (fields.clone().count() == 2
            && fields.all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_hexdigit())))
        .then_some(name);
    }
    let mut fields = stem.strip_prefix(".rove-operation-")?.split('-');
    (fields.clone().count() == 3
        && fields.all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())))
    .then_some(stem)
}

fn record_limit(path: &Path) -> u64 {
    if stage_name(path).is_some_and(|s| s.starts_with(".rove-rename-")) {
        MAX_BATCH_RECORD
    } else {
        MAX_RECORD
    }
}

fn publishing(path: &Path) -> bool {
    path.file_stem()
        .is_some_and(|s| s.as_bytes().ends_with(b".publishing"))
}

fn read_locked(path: &Path) -> io::Result<Option<(ReceiptLock, Record)>> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)?;
    let meta = file.metadata()?;
    let limit = record_limit(path);
    if !meta.is_file()
        || meta.len() > limit
        || meta.nlink() != 1
        || meta.uid() != unsafe { libc::geteuid() }
        || meta.mode() & 0o077 != 0
    {
        return Err(changed());
    }
    match file.try_lock() {
        Ok(()) => {}
        Err(fs::TryLockError::WouldBlock) => return Ok(None),
        Err(fs::TryLockError::Error(error)) => return Err(error),
    }
    let file = ReceiptLock(file);
    if !still_ours(path, &file) {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    (&*file).take(limit + 1).read_to_end(&mut bytes)?;
    let record: Record = serde_json::from_slice(&bytes).map_err(|_| changed())?;
    if bytes.len() as u64 > limit
        || matches!(record.kind, Kind::Batch(_)) != (limit == MAX_BATCH_RECORD)
        || record.version != VERSION
        || !record.target.is_absolute()
        || record.target.file_name().is_none()
        || record.target.as_os_str().as_bytes().contains(&0)
        || record
            .target
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(changed());
    }
    Ok(Some((file, record)))
}

// Read the private receipt directory once per command, even when merging
// thousands of small files. Reopen and lock the matching receipt before use.
#[derive(Default)]
pub(super) struct ResumeIndex(HashMap<PathBuf, Vec<PathBuf>>);

impl ResumeIndex {
    pub(super) fn load(shared: &Shared) -> io::Result<Self> {
        let mut index = Self::default();
        #[cfg(test)]
        if std::env::var_os("ROVE_TEST_TRANSFER_CHILD").is_none() {
            return Ok(index);
        }
        let root = store();
        if let Err(e) = private_dir(&root) {
            return if e.kind() == io::ErrorKind::NotFound {
                Ok(index)
            } else {
                Err(e)
            };
        }
        for entry in fs::read_dir(root)? {
            shared.checkpoint();
            shared.check_cancelled()?;
            let path = entry?.path();
            if stage_name(&path).is_some_and(|s| s.starts_with(".rove-operation-"))
                && let Ok(Some((_, record))) = read_locked(&path)
                && matches!(record.kind, Kind::Resume(_))
            {
                index.0.entry(record.target).or_default().push(path);
            }
        }
        Ok(index)
    }

    pub(super) fn take(
        &mut self,
        source: &Source,
        target: &Target,
        moving: bool,
    ) -> io::Result<Option<(Stage, Id)>> {
        let parent = target.path.parent().ok_or_else(changed)?;
        #[cfg(test)]
        if std::env::var_os("ROVE_TEST_TRANSFER_CHILD").is_none() {
            for entry in fs::read_dir(parent)? {
                let stage = entry?.path();
                let path = store_for(&stage)
                    .join(stage.file_name().unwrap())
                    .with_extension("json");
                if stage_name(&path).is_some() && path.exists() {
                    self.0.entry(target.path.clone()).or_default().push(path);
                }
            }
        }
        for receipt in self.0.remove(&target.path).unwrap_or_default() {
            let Ok(Some((lock, record))) = read_locked(&receipt) else {
                continue;
            };
            let Kind::Resume(part) = record.kind else {
                continue;
            };
            if record.target != target.path
                || part.source != source.path
                || part.stamp != source.manifest[Path::new("")]
                || part.moving != moving
                || part.replaced != target.replace
                || directory_id(parent)? != record.parent
            {
                continue;
            }
            let path = parent.join(stage_name(&receipt).ok_or_else(changed)?);
            let Some(identity) = optional_fingerprint(&path)? else {
                continue;
            };
            private_dir(&path)?;
            if id(&identity) != record.stage || path.canonicalize()? != path {
                return Err(changed());
            }
            let incoming = path.join("incoming");
            let Some(file) = optional_fingerprint(&incoming)? else {
                continue;
            };
            if !file.is_file() || id(&file) != part.incoming {
                return Err(changed());
            }
            let ticket = Ticket {
                path: receipt,
                lock,
                parent: record.parent,
            };
            return Ok(Some((
                Stage {
                    pending: Some(incoming),
                    owned: Manifest::new(),
                    #[cfg(test)]
                    fixture: false,
                    archive_list: None,
                    ticket: Some(ticket),
                    path,
                    identity,
                    preserve: true,
                },
                part.incoming,
            )));
        }
        Ok(None)
    }
}

impl Item {
    pub(crate) fn resumable_source(&self) -> Option<&Path> {
        if self.state == Status::Partial
            && let Kind::Resume(copy) = &self.record.kind
        {
            Some(&copy.source)
        } else {
            None
        }
    }

    pub(crate) fn is_batch(&self) -> bool {
        matches!(self.record.kind, Kind::Batch(_))
    }
}

impl Record {
    // A user may rename the retained item while Rove is closed. Its missing
    // name alone is not evidence that the staging area has been cleared.
    fn remaining(&self, stage: &Path) -> io::Result<Option<Status>> {
        let mut partial = false;
        for entry in fs::read_dir(stage)? {
            let entry = entry?;
            let name = entry.file_name();
            match &self.kind {
                Kind::Replacement { previous_dir, .. }
                    if name == "previous"
                        && directory_id(&entry.path())? == *previous_dir
                        && fs::read_dir(entry.path())?.next().is_none() => {}
                Kind::Replacement { .. } if name == "incoming" => partial = true,
                Kind::Archive if name == "paths" => {}
                _ => return Ok(Some(Status::Changed)),
            }
        }
        Ok(partial.then_some(Status::Partial))
    }

    fn inspect(&self, path: &Path) -> io::Result<Option<Item>> {
        let parent = self.target.parent().ok_or_else(changed)?;
        let stage = parent.join(stage_name(path).ok_or_else(changed)?);
        let name = self.target.file_name().ok_or_else(changed)?;
        let mut item = Item {
            target: self.target.clone(),
            held: match self.kind {
                Kind::Copy | Kind::Resume(_) | Kind::Rename(_) => stage.join("incoming"),
                Kind::Archive => stage.join(
                    crate::archive::Format::from_path(&self.target)
                        .ok_or_else(changed)?
                        .staged_name(),
                ),
                Kind::Replacement { .. } => stage.join("previous").join(name),
                Kind::Undo(_) => stage.join(name),
                Kind::Batch(_) => stage.clone(),
            },
            state: Status::Changed,
            receipt: path.to_owned(),
            record: self.clone(),
        };
        let check = || -> io::Result<Option<Status>> {
            if directory_id(parent)? != self.parent || parent.canonicalize()? != parent {
                return Ok(Some(Status::Changed));
            }
            let Some(current) = optional_fingerprint(&stage)? else {
                return Ok(None);
            };
            if !current.is_directory() || id(&current) != self.stage {
                return Ok(Some(Status::Changed));
            }
            if let Kind::Batch(batch) = &self.kind {
                let output = pinned_directory(parent, self.parent)?;
                let input = pinned_directory(&stage, self.stage)?;
                return Ok(match batch.inspect(&output, &input, publishing(path)) {
                    Ok(true) => Some(Status::Recoverable),
                    Ok(false) => None,
                    Err(_) => Some(Status::Changed),
                });
            }
            if let Kind::Replacement { previous_dir, .. } = &self.kind {
                let previous = stage.join("previous");
                if let Some(dir) = optional_fingerprint(&previous)? {
                    if !dir.is_directory() || id(&dir) != *previous_dir {
                        return Ok(Some(Status::Changed));
                    }
                } else {
                    return self.remaining(&stage);
                }
            }
            let Some(held) = optional_fingerprint(&item.held)? else {
                return self.remaining(&stage);
            };
            let original = match &self.kind {
                Kind::Resume(part) if !held.is_file() || part.incoming != id(&held) => {
                    return Ok(Some(Status::Changed));
                }
                Kind::Copy | Kind::Resume(_) | Kind::Archive => return Ok(Some(Status::Partial)),
                Kind::Batch(_) => unreachable!(),
                Kind::Replacement { existing, .. }
                | Kind::Rename(existing)
                | Kind::Undo(existing) => existing,
            };
            if !held.same_after_rename(original) {
                return Ok(Some(Status::Changed));
            }
            Ok(Some(if optional_fingerprint(&self.target)?.is_some() {
                Status::Occupied
            } else {
                Status::Recoverable
            }))
        };
        item.state = match check() {
            Ok(Some(state)) => state,
            Ok(None) => return Ok(None),
            Err(_) => Status::Offline,
        };
        if item.state == Status::Partial && matches!(self.kind, Kind::Replacement { .. }) {
            item.held = stage.join("incoming");
        }
        Ok(Some(item))
    }
}

pub(crate) fn discover() -> io::Result<Vec<Item>> {
    discover_in(&store())
}

pub(crate) fn discover_in(root: &Path) -> io::Result<Vec<Item>> {
    match private_dir(root) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    }
    let mut items = Vec::new();
    let mut unreadable = false;
    for entry in fs::read_dir(root)? {
        let path = entry?.path();
        if stage_name(&path).is_none() {
            continue;
        }
        let (file, record) = match read_locked(&path) {
            Ok(Some(active)) => active,
            Ok(None) => continue,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => {
                // A malformed entry must not hide valid records. Preserve it.
                unreadable = true;
                continue;
            }
        };
        if let Some(item) = record.inspect(&path)? {
            items.push(item);
        } else if still_ours(&path, &file) {
            // Only retire stale metadata after verifying the original parent.
            // Never chase a name on an absent or different volume.
            if record.target.parent().and_then(|p| directory_id(p).ok()) == Some(record.parent) {
                let _ = fs::remove_file(&path);
            }
        }
    }
    if unreadable && items.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            tr::recovery::UNREADABLE.get(),
        ));
    }
    items.sort_by(|a, b| {
        a.target
            .cmp(&b.target)
            .then_with(|| a.receipt.cmp(&b.receipt))
    });
    Ok(items)
}

pub(super) fn pinned_directory(path: &Path, expected: Id) -> io::Result<File> {
    let dir = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)?;
    if id(&Fingerprint::from_metadata(&dir.metadata()?)) != expected {
        return Err(changed());
    }
    Ok(dir)
}

pub(crate) fn restore(item: &Item) -> io::Result<PathBuf> {
    if !matches!(item.state, Status::Recoverable | Status::Occupied) {
        return Err(changed());
    }
    private_dir(item.receipt.parent().ok_or_else(changed)?)?;
    let (lock, record) = read_locked(&item.receipt)?.ok_or_else(changed)?;
    if record != item.record {
        return Err(changed());
    }

    // Pin both directories. A volume or path swapped after confirmation must
    // not redirect the rename. RENAME_EXCL protects concurrent new files.
    let parent = record.target.parent().ok_or_else(changed)?;
    let stage = parent.join(stage_name(&item.receipt).ok_or_else(changed)?);
    let output = pinned_directory(parent, record.parent)?;
    let stage_dir = pinned_directory(&stage, record.stage)?;
    let previous = match &record.kind {
        Kind::Batch(batch) => {
            if item.state != Status::Recoverable
                || item.held != stage
                || item.target != record.target
            {
                return Err(changed());
            }
            let mut receipt = item.receipt.clone();
            batch.restore(&output, &stage_dir, publishing(&receipt), || {
                switch_phase(&mut receipt, &lock, false)
            })?;
            if directory_id(&stage).ok() == Some(record.stage) {
                let _ = fs::remove_dir(&stage);
            }
            if still_ours(&receipt, &lock) {
                let _ = fs::remove_file(receipt);
            }
            return Ok(record.target);
        }
        Kind::Replacement { previous_dir, .. } => {
            Some(pinned_directory(&stage.join("previous"), *previous_dir)?)
        }
        Kind::Rename(_) | Kind::Undo(_) => None,
        Kind::Copy | Kind::Resume(_) | Kind::Archive => return Err(changed()),
    };
    let input = previous.as_ref().unwrap_or(&stage_dir);
    let dest = if item.state == Status::Occupied {
        available_name(&record.target)?
    } else {
        record.target.clone()
    };
    let checked = record.inspect(&item.receipt)?.ok_or_else(changed)?;
    if checked.state != item.state || checked.held != item.held || checked.target != item.target {
        return Err(changed());
    }
    let from = CString::new(checked.held.file_name().ok_or_else(changed)?.as_bytes())
        .map_err(|_| changed())?;
    let to =
        CString::new(dest.file_name().ok_or_else(changed)?.as_bytes()).map_err(|_| changed())?;
    crate::platform::fs::rename_at(
        input,
        &from,
        &output,
        &to,
        crate::platform::fs::Rename::Exclusive,
    )?;
    // A copy in progress may still have an incoming payload. Leave the record
    // and that payload intact for inspection. Only remove verified empty dirs.
    if matches!(record.inspect(&item.receipt), Ok(None)) {
        if let Kind::Replacement { previous_dir, .. } = &record.kind {
            let path = stage.join("previous");
            if directory_id(&path).ok() == Some(*previous_dir) {
                let _ = fs::remove_dir(path);
            }
        }
        if directory_id(&stage).ok() == Some(record.stage) {
            let _ = fs::remove_dir(&stage);
        }
        if still_ours(&item.receipt, &lock) {
            let _ = fs::remove_file(&item.receipt);
        }
    }
    Ok(dest)
}

#[cfg(test)]
pub(crate) fn test_crash_point(label: &str) {
    if std::env::var_os("ROVE_TEST_TRANSFER_CHILD").is_some()
        && std::env::var("ROVE_TEST_CRASH_POINT").as_deref() == Ok(label)
    {
        std::process::exit(73);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn cleanup_preserves_unverified_payloads_and_their_recovery_receipts() {
        for replace in [true, false] {
            let root = Stage::fixture();
            let store = root.path.join("records");
            let mut stage = Stage::new(&root.path).unwrap();
            let target = root.path.join("item");
            let held = stage.payload();
            stage.ticket = Some(Ticket::write(&store, &stage, &target, Kind::Copy).unwrap());
            fs::write(&held, b"partial").unwrap();
            stage.pending = Some(held.clone());
            stage
                .owned
                .insert(held.clone(), fingerprint(&held).unwrap());
            if replace {
                fs::rename(&held, root.path.join("kept")).unwrap();
            }
            fs::write(&held, b"unrelated user changes").unwrap();
            assert!(stage.check_owned(&held).is_err());
            drop(stage);
            let items = discover_in(&store).unwrap();
            assert_eq!(items.len(), 1);
            assert_eq!(items[0].state, Status::Partial);
            assert!(restore(&items[0]).is_err());
            assert_eq!(fs::read(held).unwrap(), b"unrelated user changes");
            if replace {
                assert_eq!(fs::read(root.path.join("kept")).unwrap(), b"partial");
            }
            assert!(!target.exists());
        }
    }

    #[test]
    fn archive_receipts_preserve_partial_outputs_and_support_legacy_zip_records() {
        assert_eq!(
            serde_json::from_str::<Kind>(r#""Zip""#).unwrap(),
            Kind::Archive
        );
        for name in ["draft.zip", "data.tgz", "docs.tar.xz"] {
            let root = Stage::fixture();
            let store = root.path.join("records");
            let mut stage = Stage::new(&root.path).unwrap();
            let target = root.path.join(name);
            let payload = stage
                .path
                .join(Format::from_path(&target).unwrap().staged_name());
            fs::write(&payload, b"unfinished").unwrap();
            fs::write(stage.path.join("paths"), b"list").unwrap();
            drop(Ticket::write(&store, &stage, &target, Kind::Archive).unwrap());
            stage.preserve = true;
            drop(stage);
            let items = discover_in(&store).unwrap();
            assert_eq!(items.len(), 1);
            assert_eq!(items[0].state, Status::Partial);
            assert_eq!(items[0].held, payload.canonicalize().unwrap());
            assert!(restore(&items[0]).is_err());
            assert_eq!(fs::read(payload).unwrap(), b"unfinished");
            assert!(!target.exists());
        }
    }

    #[test]
    fn retained_item_is_restorable_while_an_inherited_descriptor_remains_open() {
        let root = Stage::fixture();
        let store = root.path.join("state");
        let target = root.path.join("target");
        let stage = Stage::new(&root.path).unwrap();
        let held = stage.payload();
        fs::write(&held, b"saved").unwrap();
        let ticket = Ticket::write(
            &store,
            &stage,
            &target,
            Kind::Rename(fingerprint(&held).unwrap()),
        )
        .unwrap();
        let path = ticket.path.clone();
        let inherited_writer = ticket.lock.try_clone().unwrap();
        assert!(read_locked(&path).unwrap().is_none());
        drop(ticket);

        let (reader, record) = read_locked(&path).unwrap().unwrap();
        let item = record.inspect(&path).unwrap().unwrap();
        // Simulate a child between fork and exec without relying on process timing.
        let inherited = reader.try_clone().unwrap();
        assert!(read_locked(&path).unwrap().is_none());
        drop(reader);
        assert_eq!(restore(&item).unwrap(), target.canonicalize().unwrap());
        assert_eq!(fs::read(&target).unwrap(), b"saved");
        drop(inherited);
        drop(inherited_writer);
    }
    #[test]
    fn protected_rename_and_undo_survive_restart_and_skip_live_workers() {
        for undo in [false, true] {
            let root = Stage::fixture();
            let store = root.path.join("state");
            let mut stage = Stage::new(&root.path).unwrap();
            let target = root.path.join("draft\nΔ.txt");
            fs::write(&target, b"saved").unwrap();
            let fp = fingerprint(&target).unwrap();
            let (kind, held) = if undo {
                (Kind::Undo(fp), stage.path.join(target.file_name().unwrap()))
            } else {
                (Kind::Rename(fp), stage.payload())
            };
            let ticket = Ticket::write(&store, &stage, &target, kind).unwrap();
            assert_eq!(fs::metadata(&store).unwrap().mode() & 0o777, 0o700);
            assert_eq!(fs::metadata(&ticket.path).unwrap().mode() & 0o777, 0o600);
            stage.preserve = true;
            rename_exclusive(&target, &held).unwrap();
            assert!(discover_in(&store).unwrap().is_empty());
            drop(ticket);
            let item = discover_in(&store).unwrap().remove(0);
            assert_eq!(item.state, Status::Recoverable);
            assert_eq!(item.held, held.canonicalize().unwrap());
            assert_eq!(restore(&item).unwrap(), target.canonicalize().unwrap());
            assert_eq!(fs::read(&target).unwrap(), b"saved");
            assert!(discover_in(&store).unwrap().is_empty());
            assert_eq!(fs::read_dir(&store).unwrap().count(), 0);
        }
    }

    #[test]
    fn corrupt_or_symlinked_records_do_not_hide_valid_items_or_modify_any_files() {
        let root = Stage::fixture();
        let store = root.path.join("state");
        let target = root.path.join("target");
        let stage = Stage::new(&root.path).unwrap();
        let ticket = Ticket::write(&store, &stage, &target, Kind::Copy).unwrap();
        fs::write(stage.payload(), "in progress").unwrap();
        drop(ticket);
        let invalid = store.join(".rove-operation-1-2-3.json");
        let link = store.join(".rove-operation-4-5-6.json");
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&invalid)
            .unwrap()
            .write_all(b"{broken")
            .unwrap();
        fs::write(&target, b"keep").unwrap();
        symlink(&target, &link).unwrap();
        let items = discover_in(&store).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].state, Status::Partial);
        assert!(restore(&items[0]).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"keep");
        assert_eq!(fs::read(&invalid).unwrap(), b"{broken");
        assert!(link.is_symlink());
        fs::remove_file(stage.payload()).unwrap();
        assert!(discover_in(&store).is_err());
    }

    #[test]
    fn swap_of_a_staging_directory_is_never_followed() {
        let root = Stage::fixture();
        let store = root.path.join("state");
        let target = root.path.join("item");
        let stage = Stage::new(&root.path).unwrap();
        let held = stage.payload();
        fs::write(&held, b"keep").unwrap();
        let kind = Kind::Rename(fingerprint(&held).unwrap());
        drop(Ticket::write(&store, &stage, &target, kind).unwrap());
        let item = discover_in(&store).unwrap().remove(0);
        let other = root.path.join("other");
        fs::rename(&stage.path, &other).unwrap();
        symlink(&other, &stage.path).unwrap();
        assert_eq!(discover_in(&store).unwrap()[0].state, Status::Changed);
        assert!(restore(&item).is_err());
        assert_eq!(fs::read(other.join("incoming")).unwrap(), b"keep");
        assert!(!target.exists());
    }
}
