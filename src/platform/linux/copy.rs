//! Single-entry copies on Linux. All writable files are new, private staging
//! items. The caller owns traversal, publication and cleanup after cancellation.
use crate::platform::fs::CopyMode;
use rustix::fs::{self as sys, AtFlags, CWD, Timespec, Timestamps, XattrFlags};
use rustix::io::Errno;
use std::fs::{self, File, Metadata, OpenOptions, Permissions};
use std::io::{self, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt, symlink};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Copy)]
pub(crate) enum Mode {
    NewEntry,
    DirectoryMetadata,
}

pub(crate) fn prepare_for_removal(_path: &Path) {
    // We never copy immutable or append-only inode flags. The shared cleanup
    // code restores traversal permissions on its own private directories.
}

fn check_cancelled(cancelled: &AtomicBool) -> io::Result<()> {
    if cancelled.load(Ordering::Acquire) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            crate::tr::common::OPERATION_CANCELLED.get(),
        ));
    }
    Ok(())
}

fn changed() -> io::Error {
    io::Error::other(crate::tr::operations::COPY_SOURCE_CHANGED.get())
}

fn timestamps(meta: &Metadata) -> Timestamps {
    Timestamps {
        last_access: Timespec {
            tv_sec: meta.atime(),
            tv_nsec: meta.atime_nsec(),
        },
        last_modification: Timespec {
            tv_sec: meta.mtime(),
            tv_nsec: meta.mtime_nsec(),
        },
    }
}

fn attribute_names(file: &File) -> io::Result<Vec<u8>> {
    let len = match sys::flistxattr_query(file) {
        Ok(0) | Err(Errno::NOTSUP) => return Ok(Vec::new()),
        Ok(len) => len,
        Err(error) => return Err(error.into()),
    };
    let mut list = vec![0; len];
    let actual = sys::flistxattr(file, &mut list)?;
    list.truncate(actual);
    Ok(list)
}

fn is_acl(name: &[u8]) -> bool {
    matches!(
        name,
        b"system.posix_acl_access" | b"system.posix_acl_default"
    )
}

fn copy_attributes(from: &File, to: &File) -> io::Result<()> {
    let names = attribute_names(from)?;
    // Remove ACLs inherited from the staging directory when the source has
    // none. A later chmod could otherwise enable grants hidden by the mask.
    let target_names = attribute_names(to)?;
    for attr in target_names.split(|&byte| byte == 0) {
        if is_acl(attr) && !names.split(|&byte| byte == 0).any(|name| name == attr) {
            sys::fremovexattr(to, attr)?;
        }
    }

    // Only the kernel should assign security labels and file capabilities.
    // Abort the transfer if the destination cannot preserve a user attribute.
    for attr in names.split(|&byte| byte == 0) {
        if attr.starts_with(b"user.") || is_acl(attr) {
            let len = sys::fgetxattr_query(from, attr)?;
            let mut value = vec![0; len.max(1)];
            let count = sys::fgetxattr(from, attr, &mut value)?;
            sys::fsetxattr(to, attr, &value[..count], XattrFlags::empty())?;
        }
    }
    Ok(())
}

fn copy_metadata(from: &File, to: &File, meta: &Metadata) -> io::Result<()> {
    copy_attributes(from, to)?;
    // A copy has a new owner. Do not transfer setuid or setgid privileges.
    to.set_permissions(Permissions::from_mode(meta.mode() & 0o1777))?;
    sys::futimens(to, &timestamps(meta))?;
    Ok(())
}

const BLOCK: u64 = 1024 * 1024;

fn copy_contents(
    mut from: &File,
    mut to: &File,
    meta: &Metadata,
    cancelled: &AtomicBool,
    mut report: impl FnMut(u64),
) -> io::Result<()> {
    let dest = to.metadata()?;
    if !meta.is_file()
        || !dest.is_file()
        || dest.len() != 0
        || (meta.dev(), meta.ino()) == (dest.dev(), dest.ino())
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut done = 0;
    while done < meta.len() {
        check_cancelled(cancelled)?;
        // Let std use kernel-assisted copies when available. Bound each call
        // so cancellation and progress also work on large files.
        let chunk = BLOCK.min(meta.len() - done);
        if io::copy(&mut from.take(chunk), &mut to)? != chunk {
            return Err(changed());
        }
        done += chunk;
        report(done);
    }
    check_cancelled(cancelled)?;
    // The source may have grown, or be a virtual file with a synthetic size.
    if from.read(&mut [0_u8])? != 0 {
        return Err(changed());
    }
    copy_metadata(from, to, meta)
}

pub(crate) fn copy_file(from: &File, to: &File, mode: CopyMode) -> io::Result<()> {
    match mode {
        CopyMode::ContentsAndMetadata => {
            copy_contents(from, to, &from.metadata()?, &AtomicBool::new(false), |_| {})
        }
        CopyMode::Metadata => copy_metadata(from, to, &from.metadata()?),
        CopyMode::AttributesAndAcl => copy_attributes(from, to),
    }
}

fn open(path: &Path, directory: bool) -> io::Result<File> {
    let flags = libc::O_NOFOLLOW | libc::O_NONBLOCK | if directory { libc::O_DIRECTORY } else { 0 };
    OpenOptions::new().read(true).custom_flags(flags).open(path)
}

pub(crate) fn run(
    from: &Path,
    to: &Path,
    mode: Mode,
    cancelled: &AtomicBool,
    report: impl FnMut(u64),
) -> io::Result<()> {
    check_cancelled(cancelled)?;
    if matches!(mode, Mode::DirectoryMetadata) {
        let source = open(from, true)?;
        return copy_metadata(&source, &open(to, true)?, &source.metadata()?);
    }

    let before = fs::symlink_metadata(from)?;
    if before.is_symlink() {
        let target = fs::read_link(from)?;
        symlink(target, to)?;
        sys::utimensat(CWD, to, &timestamps(&before), AtFlags::SYMLINK_NOFOLLOW)?;
        return Ok(());
    }
    if !before.is_file() {
        return Err(io::ErrorKind::Unsupported.into());
    }

    let source = open(from, false)?;
    let meta = source.metadata()?;
    if !meta.is_file() || (before.dev(), before.ino()) != (meta.dev(), meta.ino()) {
        return Err(changed());
    }
    let dest = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(to)?;
    copy_contents(&source, &dest, &meta, cancelled, report)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::os::unix::fs::DirBuilderExt;
    use std::path::PathBuf;

    const ATTRIBUTE: &[u8] = b"user.rove.test";
    const VALUE: &[u8] = b"preserved";

    pub(crate) fn set_attribute(path: &Path) {
        let file = File::open(path).unwrap();
        sys::fsetxattr(file, ATTRIBUTE, VALUE, XattrFlags::empty()).unwrap();
    }

    pub(crate) fn assert_attribute(path: &Path) {
        let file = File::open(path).unwrap();
        let mut bytes = [0; VALUE.len()];
        assert_eq!(
            sys::fgetxattr(file, ATTRIBUTE, &mut bytes).unwrap(),
            VALUE.len()
        );
        assert_eq!(bytes, VALUE);
    }

    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "rove-linux-copy-{:032x}",
                super::super::fs::temporary_nonce()
            ));
            fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn new_entries_keep_user_metadata_without_granting_privileged_modes() {
        let dir = Fixture::new();
        let from = dir.0.join("original");
        let copy = dir.0.join("new");
        let edit = dir.0.join("edited");
        fs::write(&from, b"before").unwrap();
        set_attribute(&from);
        fs::set_permissions(&from, Permissions::from_mode(0o6750)).unwrap();
        run(
            &from,
            &copy,
            Mode::NewEntry,
            &AtomicBool::new(false),
            |_| {},
        )
        .unwrap();
        assert_eq!(fs::metadata(&copy).unwrap().mode() & 0o7777, 0o750);
        assert_attribute(&copy);

        fs::write(&edit, b"after").unwrap();
        let out = OpenOptions::new().write(true).open(&edit).unwrap();
        out.set_permissions(Permissions::from_mode(0o600)).unwrap();
        copy_file(
            &File::open(&from).unwrap(),
            &out,
            CopyMode::AttributesAndAcl,
        )
        .unwrap();
        assert_eq!(fs::read(&edit).unwrap(), b"after");
        assert_eq!(out.metadata().unwrap().mode() & 0o7777, 0o600);
        assert_attribute(&edit);
    }

    #[test]
    fn cancellation_stops_before_the_next_block() {
        let dir = Fixture::new();
        let from = dir.0.join("from");
        let to = dir.0.join("to");
        File::create_new(&from).unwrap().set_len(2 * BLOCK).unwrap();
        let cancelled = AtomicBool::new(false);
        let result = run(&from, &to, Mode::NewEntry, &cancelled, |done| {
            assert_eq!(done, BLOCK);
            cancelled.store(true, Ordering::Release);
        });
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
        assert_eq!(fs::metadata(from).unwrap().len(), 2 * BLOCK);
        assert_eq!(fs::metadata(to).unwrap().len(), BLOCK);
    }

    #[test]
    fn copying_never_replaces_a_link_or_writes_through_it() {
        let dir = Fixture::new();
        let from = dir.0.join("from");
        let link = dir.0.join("link");
        let victim = dir.0.join("victim");
        fs::write(&from, b"new").unwrap();
        fs::write(&victim, b"keep").unwrap();
        symlink(&victim, &link).unwrap();
        let cancel = AtomicBool::new(false);
        let result = run(&from, &link, Mode::NewEntry, &cancel, |_| {});
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&victim).unwrap(), b"keep");

        let source = dir.0.join("source");
        fs::create_dir(&source).unwrap();
        let other = dir.0.join("other");
        symlink(&source, &other).unwrap();
        assert!(run(&source, &other, Mode::DirectoryMetadata, &cancel, |_| {}).is_err());
    }
}
