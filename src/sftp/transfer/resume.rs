//! Opt-in recovery for individually selected regular files. Only a locked,
//! local receipt can name a private stage. A file at the requested destination
//! is always a conflict, never an implicit partial transfer.
use super::*;
use std::io::Seek;
use std::os::unix::fs::DirBuilderExt;

fn mismatch() -> io::Error {
    io::Error::other(crate::tr::sftp_extra::RESUME_CHANGED.get())
}

type Id = (u64, u64);
#[derive(serde::Serialize, serde::Deserialize)]
struct Record {
    stage: String,
    local: Option<(Id, Id)>,
}

impl Record {
    fn read(file: &File, upload: bool) -> io::Result<Self> {
        let meta = file.metadata()?;
        if !meta.is_file()
            || meta.nlink() != 1
            || meta.mode() & 0o077 != 0
            || !(1..=512).contains(&meta.len())
        {
            return Err(mismatch());
        }
        let record: Self = serde_json::from_reader(file.take(513)).map_err(|_| mismatch())?;
        if !record
            .stage
            .strip_prefix(".rove-sftp-")
            .is_some_and(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            || record.local.is_some() == upload
        {
            return Err(mismatch());
        }
        Ok(record)
    }
}

fn location(copy: &RemoteCopy, source: &Path) -> PathBuf {
    #[cfg(not(test))]
    let base = crate::platform::paths::state_directory();
    #[cfg(test)]
    let base = copy.local.parent().expect("fixture root").to_owned();
    let mut hash = Sha256::new();
    hash.update([u8::from(copy.upload)]);
    hash.update(copy.local_id.0.to_be_bytes());
    hash.update(copy.local_id.1.to_be_bytes());
    for bytes in [
        copy.authority.as_bytes(),
        format!("{:?}", copy.login).as_bytes(),
        source.as_os_str().as_bytes(),
        copy.remote.as_os_str().as_bytes(),
        copy.local.as_os_str().as_bytes(),
    ] {
        hash.update((bytes.len() as u64).to_be_bytes());
        hash.update(bytes);
    }
    base.join("sftp-resume")
        .join(format!("{:x}", hash.finalize()))
}

impl RemoteCopy {
    pub(crate) fn has_partial(&self) -> bool {
        self.options.resume
            && self
                .sources
                .iter()
                .zip(&self.stamps)
                .any(|(source, stamp)| {
                    !stamp.directory
                        && OpenOptions::new()
                            .read(true)
                            .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
                            .open(location(self, source))
                            .is_ok_and(|file| Record::read(&file, self.upload).is_ok())
                })
    }
}

// A child forked by another worker can briefly retain this open file
// description. Release flock explicitly even if that descriptor is still live.
struct ReceiptLock(File);
impl Drop for ReceiptLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

pub(super) struct Checkpoint {
    path: PathBuf,
    lock: ReceiptLock,
    previous: Option<Record>,
    // Set only once the receipt names this attempt, not its predecessor.
    pub active: bool,
}

impl Drop for Checkpoint {
    fn drop(&mut self) {
        if self.previous.is_none() && !self.active {
            self.remove();
        }
    }
}

impl Checkpoint {
    #[cfg(test)]
    pub(super) fn duplicate_handle(&self) -> io::Result<File> {
        self.lock.0.try_clone()
    }

    pub fn open(guard: Option<&RemoteCopy>, source: &Path, file: bool) -> io::Result<Option<Self>> {
        let Some(copy) = guard.filter(|copy| file && copy.options.resume) else {
            return Ok(None);
        };
        let path = location(copy, source);
        let parent = path.parent().ok_or_else(mismatch)?;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)?;
        let dir = fs::symlink_metadata(parent)?;
        if !dir.is_dir() || dir.mode() & 0o077 != 0 {
            return Err(mismatch());
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
            .open(&path)?;
        match file.try_lock() {
            Ok(()) => {}
            Err(fs::TryLockError::WouldBlock) => {
                return Err(io::Error::other(crate::tr::sftp_extra::RESUME_BUSY.get()));
            }
            Err(fs::TryLockError::Error(error)) => return Err(error),
        }
        let lock = ReceiptLock(file);
        let meta = lock.0.metadata()?;
        let linked = fs::symlink_metadata(&path)?;
        if !meta.is_file()
            || meta.nlink() != 1
            || meta.mode() & 0o077 != 0
            || meta.len() > 512
            || (meta.dev(), meta.ino()) != (linked.dev(), linked.ino())
        {
            return Err(mismatch());
        }
        let previous = if meta.len() == 0 {
            None
        } else {
            Some(Record::read(&lock.0, copy.upload)?)
        };
        Ok(Some(Self {
            path,
            lock,
            previous,
            active: false,
        }))
    }

    fn remember(&mut self, stage: &OsStr, local: Option<(Id, Id)>) -> io::Result<()> {
        let record = Record {
            stage: stage.to_str().ok_or_else(mismatch)?.to_owned(),
            local,
        };
        let bytes = serde_json::to_vec(&record)?;
        self.lock.0.rewind()?;
        self.lock.0.write_all(&bytes)?;
        self.lock.0.set_len(bytes.len() as u64)?;
        self.lock.0.sync_all()?;
        self.active = true;
        Ok(())
    }

    fn remove(&self) {
        if let (Ok(linked), Ok(own)) = (fs::symlink_metadata(&self.path), self.lock.0.metadata())
            && (linked.dev(), linked.ino()) == (own.dev(), own.ino())
        {
            let _ = fs::remove_file(&self.path);
        }
    }

    pub fn finish(self) {
        self.remove();
    }

    pub fn local_stage<'a>(&mut self, parent: &'a File) -> io::Result<LocalStage<'a>> {
        let Some(record) = &self.previous else {
            return LocalStage::new(parent);
        };
        let name = component(OsStr::new(&record.stage))?;
        let dir = match open_at(parent, &name, DIR, 0) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                self.previous = None;
                return LocalStage::new(parent);
            }
            result => result?,
        };
        let root = LocalEntry::new(name, &dir)?;
        let (expected, _) = record.local.ok_or_else(mismatch)?;
        if root.identity != expected || dir.metadata()?.mode() & 0o077 != 0 {
            return Err(mismatch());
        }
        Ok(LocalStage {
            parent,
            root,
            dir,
            retain: true,
        })
    }

    pub fn local_output(
        &mut self,
        parent: &File,
        stage: &LocalEntry,
        name: &CString,
        mode: u32,
    ) -> io::Result<File> {
        let file = if let Some(record) = &self.previous {
            let (_, expected) = record.local.ok_or_else(mismatch)?;
            let stamp = stat_at(parent, name)?;
            if (platform_fs::device_number(stamp.st_dev), stamp.st_ino) != expected
                || stamp.st_mode & libc::S_IFMT != libc::S_IFREG
                || stamp.st_nlink != 1
            {
                return Err(mismatch());
            }
            let file = open_at(parent, name, libc::O_RDWR | libc::O_APPEND, 0)?;
            let meta = file.metadata()?;
            if (meta.dev(), meta.ino()) != expected
                || meta.nlink() != 1
                || meta.mode() & 0o7777 != mode
            {
                return Err(mismatch());
            }
            self.active = true;
            file
        } else {
            let file = open_at(
                parent,
                name,
                libc::O_RDWR | libc::O_CREAT | libc::O_EXCL,
                mode,
            )?;
            let meta = file.metadata()?;
            self.remember(
                OsStr::from_bytes(stage.name.to_bytes()),
                Some((stage.identity, (meta.dev(), meta.ino()))),
            )?;
            file
        };
        Ok(file)
    }

    // SFTP v3 cannot report inode identity or link counts. Never reopen the
    // old remote file for writing. Compare its entire prefix, then use an
    // exclusive destination and server-side copy-data where available.
    pub fn upload_prefix(
        &mut self,
        wire: &mut Wire,
        remote: &Path,
        handle: &[u8],
        (input, hash): (&mut File, &mut Sha256),
        cancel: &AtomicBool,
        verify: &mut dyn FnMut(u64, u64),
    ) -> io::Result<u64> {
        let stage = remote.parent().ok_or_else(mismatch)?;
        let name = stage.file_name().ok_or_else(mismatch)?;
        let Some(previous) = &self.previous else {
            self.remember(name, None)?;
            return Ok(0);
        };
        let root = stage.parent().ok_or_else(mismatch)?.join(&previous.stage);
        let mut pending = Pending::default();
        match pending.directory(wire, &root, cancel) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                self.remember(name, None)?;
                return Ok(0);
            }
            result => result?,
        }
        let item = root.join("item");
        let meta = wire.stat(&item, cancel)?;
        let size = meta.size.ok_or_else(mismatch)?;
        if !meta.is_file() || size > input.metadata()?.len() || wire.list(&root, cancel)?.len() != 1
        {
            return Err(mismatch());
        }
        let mut buffer = vec![0; CHUNK];
        let mut checked = 0;
        Receipt::stream(wire, &item, meta, cancel, |bytes| {
            input.read_exact(&mut buffer[..bytes.len()])?;
            if bytes != &buffer[..bytes.len()] {
                return Err(mismatch());
            }
            hash.update(bytes);
            checked += bytes.len() as u64;
            verify(checked, size);
            Ok(())
        })?;
        pending.entries.insert(
            item.clone(),
            Receipt {
                metadata: meta,
                digest: Some(hash.clone().finalize().into()),
            },
        );
        let copied = if wire.supports_copy_data() && size > 0 {
            let source = wire.open(&item, false, false, cancel)?;
            let result = (|| {
                if wire.fstat(&source, cancel)? != meta {
                    return Err(mismatch());
                }
                wire.copy_prefix(&source, handle, size, cancel)?;
                if wire.fstat(handle, cancel)?.size != Some(size) {
                    return Err(mismatch());
                }
                Ok(())
            })();
            let closed = wire.close(&source);
            result?;
            closed?;
            size
        } else {
            input.rewind()?;
            *hash = Sha256::new();
            0
        };
        // The previous item can be arbitrarily large. Authenticate it under
        // normal, cancellable transfer timeouts. Only the two removals belong
        // under the short best-effort cleanup deadline.
        pending.verify(wire, cancel, true)?;
        self.remember(name, None)?;
        let retired = wire.cleanup(|wire| {
            pending.entries[&root].verify(wire, &root, &CLEANUP, false)?;
            pending.entries[&item].verify(wire, &item, &CLEANUP, false)?;
            wire.discard(&item, false)?;
            pending.entries[&root].verify(wire, &root, &CLEANUP, false)?;
            wire.discard(&root, true)
        });
        if retired.is_err() {
            return Err(io::Error::other(crate::tr::sftp::cleanup_failed(
                &root.display(),
            )));
        }
        Ok(copied)
    }
}

// Read and validate all prior bytes before appending. The subsequent full
// remote and local verification passes also cover this prefix.
pub(super) fn download_prefix(
    wire: &mut Wire,
    handle: &[u8],
    out: &mut File,
    size: u64,
    hash: &mut Sha256,
    cancel: &AtomicBool,
    verify: &mut dyn FnMut(u64, u64),
) -> io::Result<u64> {
    let before = out.metadata()?;
    if before.len() > size || before.nlink() != 1 {
        return Err(mismatch());
    }
    let mut buffer = vec![0; CHUNK];
    let mut offset = 0;
    while offset < before.len() {
        let bytes = wire.read(handle, offset, cancel)?;
        let n = (before.len() - offset).min(bytes.len() as u64) as usize;
        out.read_exact(&mut buffer[..n])?;
        if n == 0 || bytes[..n] != buffer[..n] {
            return Err(mismatch());
        }
        hash.update(&bytes[..n]);
        offset += n as u64;
        verify(offset, before.len());
    }
    let after = out.metadata()?;
    if after.len() != offset || after.nlink() != 1 || before.modified()? != after.modified()? {
        return Err(mismatch());
    }
    Ok(offset)
}
