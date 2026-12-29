//! A resumable payload is a private staged regular file, never the existing
//! destination. The source prefix is read again on every retry. A receipt
//! proves ownership, but cannot prove that the bytes are still correct.
use super::*;
use crate::platform::fs::{CopyMode, copy_file, open_at};
use crate::tr::{local_extra, operations as text};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, Write};
use std::os::unix::fs::OpenOptionsExt;

const BLOCK: usize = 256 * 1024;

#[cfg(test)]
thread_local! {
    pub(super) static PAUSE_BLOCK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn changed() -> io::Error {
    io::Error::other(local_extra::RESUME_INVALID.get())
}

fn read_file(path: &Path, expected: &Fingerprint) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)?;
    if !expected.is_file() || Fingerprint::from_metadata(&file.metadata()?) != *expected {
        return Err(io::Error::other(text::item_changed(&path.display())));
    }
    Ok(file)
}

fn compare(
    left: &mut File,
    right: &mut File,
    mut remaining: u64,
    shared: Option<&Shared>,
) -> io::Result<bool> {
    let mut a = vec![0; remaining.min(BLOCK as u64) as usize];
    let mut b = vec![0; a.len()];
    while remaining > 0 {
        if let Some(shared) = shared {
            shared.checkpoint();
            shared.check_cancelled()?;
        }
        let n = remaining.min(BLOCK as u64) as usize;
        left.read_exact(&mut a[..n])?;
        right.read_exact(&mut b[..n])?;
        if a[..n] != b[..n] {
            return Ok(false);
        }
        remaining -= n as u64;
    }
    Ok(true)
}

#[cfg(target_os = "macos")]
fn data_fork_only(file: &File) -> bool {
    use std::os::fd::AsRawFd;
    // SAFETY: fgetxattr reads only the length when given a null output and
    // zero size. Treat unknown or non-empty resource forks as a conflict.
    let len = unsafe {
        libc::fgetxattr(
            file.as_raw_fd(),
            c"com.apple.ResourceFork".as_ptr(),
            std::ptr::null_mut(),
            0,
            0,
            0,
        )
    };
    len == 0 || (len < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::ENOATTR))
}

pub(super) fn identical(source: &Source, path: &Path, shared: &Shared) -> io::Result<bool> {
    let stamp = &source.manifest[Path::new("")];
    let Some(target) = optional_fingerprint(path)? else {
        return Ok(false);
    };
    same_contents(&source.path, stamp, path, &target, Some(shared))
}

pub(super) fn same_contents(
    source: &Path,
    stamp: &Fingerprint,
    path: &Path,
    target: &Fingerprint,
    shared: Option<&Shared>,
) -> io::Result<bool> {
    if !stamp.is_file() || !target.is_file() || stamp.size != target.size {
        return Ok(false);
    }
    let mut input = read_file(source, stamp)?;
    let mut output = read_file(path, target)?;
    #[cfg(target_os = "macos")]
    if !data_fork_only(&input) || !data_fork_only(&output) {
        return Ok(false);
    }
    if let Some(shared) = shared {
        shared.lock().snapshot.detail = Some(local_extra::VERIFYING.get().to_owned());
    }
    let equal = compare(&mut input, &mut output, stamp.size, shared);
    if let Some(shared) = shared {
        shared.lock().snapshot.detail = None;
    }
    if fingerprint(source)? != *stamp || fingerprint(path)? != *target {
        return Err(io::Error::other(text::REPLACEMENT_CONFLICT.get()));
    }
    equal
}

fn private_file(file: &File, expected: volume::Id) -> io::Result<Fingerprint> {
    let meta = file.metadata()?;
    if !meta.is_file()
        || meta.uid() != unsafe { libc::geteuid() }
        || meta.nlink() != 1
        || (meta.dev(), meta.ino()) != expected
        || meta.mode() & 0o077 != 0
    {
        return Err(changed());
    }
    Ok(Fingerprint::from_metadata(&meta))
}

pub(super) fn copy(
    index: &mut recovery::ResumeIndex,
    source: &Source,
    target: &Target,
    kind: OperationKind,
    shared: &Shared,
    folder: &volume::Destination,
) -> io::Result<Stage> {
    let stamp = &source.manifest[Path::new("")];
    let mut input = read_file(&source.path, stamp)?;
    let moving = kind == OperationKind::Move;
    let (mut stage, prior) = match index.take(source, target, moving)? {
        Some((stage, identity)) => (stage, Some(identity)),
        None => (Stage::new(&folder.path)?, None),
    };
    folder.check_stage(&stage)?;
    let dir =
        recovery::pinned_directory(&stage.path, (stage.identity.device, stage.identity.inode))?;
    let flags = if prior.is_some() {
        libc::O_RDWR
    } else {
        libc::O_RDWR | libc::O_CREAT | libc::O_EXCL
    };
    let mut output = open_at(&dir, c"incoming", flags, 0o600)?;
    let meta = output.metadata()?;
    let id = prior.unwrap_or((meta.dev(), meta.ino()));
    let initial = private_file(&output, id)?;
    let payload = stage.payload();
    if initial.size > stamp.size || fingerprint(&payload)? != initial {
        return Err(changed());
    }
    if prior.is_none() {
        stage.pending = Some(payload.clone());
        stage.owned.insert(payload.clone(), initial.clone());
        stage.track(
            &target.path,
            recovery::Kind::Resume(Box::new(recovery::PartialCopy {
                source: source.path.clone(),
                stamp: stamp.clone(),
                moving,
                replaced: target.replace.clone(),
                incoming: id,
            })),
        )?;
        stage.preserve = true;
    }
    let offset = shared.lock().snapshot.completed_bytes;
    let result = (|| -> io::Result<()> {
        if initial.size > 0 {
            shared.lock().snapshot.detail = Some(local_extra::VERIFYING.get().to_owned());
            if !compare(&mut input, &mut output, initial.size, Some(shared))?
                || private_file(&output, id)? != initial
            {
                return Err(changed());
            }
        }
        let mut done = initial.size;
        let mut bytes = vec![0; (stamp.size - done).min(BLOCK as u64) as usize];
        shared.lock().snapshot.detail = None;
        while done < stamp.size {
            shared.checkpoint();
            shared.check_cancelled()?;
            let n = (stamp.size - done).min(bytes.len() as u64) as usize;
            input.read_exact(&mut bytes[..n])?;
            if private_file(&output, id)?.size != done {
                return Err(changed());
            }
            output.write_all(&bytes[..n])?;
            done += n as u64;
            shared.lock().snapshot.completed_bytes = offset.saturating_add(done);
            #[cfg(test)]
            {
                recovery::test_crash_point("resumable_block");
                if PAUSE_BLOCK.take() {
                    shared.pause.store(true, Ordering::Release);
                }
            }
        }
        output.sync_data()?;
        let before = private_file(&output, id)?;
        input.rewind()?;
        output.rewind()?;
        shared.lock().snapshot.detail = Some(local_extra::VERIFYING.get().to_owned());
        if before.size != stamp.size
            || !compare(&mut input, &mut output, stamp.size, Some(shared))?
            || private_file(&output, id)? != before
            || fingerprint(&payload)? != before
        {
            return Err(changed());
        }
        ensure_source_unchanged(source, shared)?;
        folder.check_stage(&stage)?;
        Ok(())
    })();
    if let Err(error) = result {
        shared.lock().snapshot.detail = Some(local_extra::resume_saved(&payload.display()));
        // Leave the receipt on disk and release the lock for another worker.
        drop(stage.ticket.take());
        return Err(error);
    }
    shared.lock().snapshot.detail = None;
    // After metadata application the file is no longer a private, writable
    // prefix. Cleanup on subsequent errors follows ordinary staging rules.
    stage.preserve = false;
    stage.owned.insert(payload.clone(), fingerprint(&payload)?);
    copy_file(&input, &output, CopyMode::Metadata)?;
    let saved = Fingerprint::from_metadata(&output.metadata()?);
    if saved.size != stamp.size
        || fingerprint(&payload)? != saved
        || fingerprint(&source.path)? != *stamp
    {
        return Err(changed());
    }
    stage.owned.insert(payload, saved);
    Ok(stage)
}
