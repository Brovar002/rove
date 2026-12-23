//! FreeDesktop Trash. Reserve metadata first, then move exactly one entry
//! without overwriting an existing file. Never fall back to permanent deletion.
use crate::platform::fs::{self as at, Rename};
use chrono::Local;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_encode};
use std::ffi::{CStr, CString, OsStr};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

const PATH: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'/')
    .remove(b'.')
    .remove(b'-')
    .remove(b'_')
    .remove(b'~');

fn uid() -> u32 {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() }
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        crate::tr::operations::INVALID_PATH.get(),
    )
}

fn directory(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
        .open(path)
}

fn private_directory(parent: &File, name: &CStr, create: bool) -> io::Result<File> {
    if create
        && let Err(error) = at::mkdir_at(parent, name, 0o700)
        && error.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(error);
    }
    let dir = at::open_at(parent, name, libc::O_RDONLY | libc::O_DIRECTORY, 0)?;
    let st = dir.metadata()?;
    if st.uid() != uid() || st.mode() & 0o022 != 0 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(dir)
}

struct Trash {
    path: PathBuf,
    files: File,
    info: File,
}

impl Trash {
    fn open(path: &Path, create: bool) -> io::Result<Self> {
        let parent = directory(path.parent().ok_or_else(invalid)?)?;
        let name = CString::new(path.file_name().ok_or_else(invalid)?.as_bytes())?;
        let root = private_directory(&parent, &name, create)?;
        if root.metadata()?.mode() & 0o077 != 0 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(Self {
            path: path.to_owned(),
            files: private_directory(&root, c"files", create)?,
            info: private_directory(&root, c"info", create)?,
        })
    }

    fn destination(source: &Path, data: &Path, device: u64) -> io::Result<(Self, PathBuf)> {
        if data.join("Trash").starts_with(source) {
            return Err(invalid());
        }
        fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(data)?;
        let data = data.canonicalize()?;
        if data.metadata()?.dev() == device {
            let path = data.join("Trash");
            if source.starts_with(&path) || path.starts_with(source) {
                return Err(invalid());
            }
            return Ok((Self::open(&path, true)?, source.to_owned()));
        }

        // Other volumes need their own Trash. Refuse an unavailable volume
        // directory instead of copying across devices and unlinking the source.
        let mut top = source.parent().ok_or_else(invalid)?;
        while let Some(parent) = top.parent() {
            if parent.metadata()?.dev() != device {
                break;
            }
            top = parent;
        }
        let shared = top.join(".Trash");
        let local = top.join(format!(".Trash-{}", uid()));
        if source.starts_with(&shared) || source.starts_with(&local) {
            return Err(invalid());
        }
        let relative = source.strip_prefix(top).map_err(|_| invalid())?.to_owned();
        if let Ok(dir) = directory(&shared)
            && dir.metadata()?.mode() & 0o1000 != 0
            && let Ok(trash) = Self::open(&shared.join(uid().to_string()), true)
        {
            return Ok((trash, relative));
        }
        Ok((Self::open(&local, true)?, relative))
    }

    fn receipt_is_current(&self, name: &CStr, file: &File) -> io::Result<bool> {
        let meta = file.metadata()?;
        let st = at::stat_at(&self.info, name)?;
        Ok((st.st_dev, st.st_ino) == (meta.dev(), meta.ino()))
    }

    fn intact(&self) -> bool {
        same_location(&self.path.join("files"), &self.files)
            && same_location(&self.path.join("info"), &self.info)
    }

    fn discard_info(&self, name: &CStr, file: &File) {
        if matches!(self.receipt_is_current(name, file), Ok(true)) {
            let _ = at::unlink_at(&self.info, name, false);
        }
    }
}

fn same_location(path: &Path, held: &File) -> bool {
    if let (Ok(original), Ok(current)) = (held.metadata(), fs::symlink_metadata(path)) {
        return current.is_dir()
            && (current.dev(), current.ino()) == (original.dev(), original.ino());
    }
    false
}

fn unchanged(before: &libc::stat, current: &libc::stat) -> bool {
    before.st_dev == current.st_dev
        && before.st_ino == current.st_ino
        && before.st_mode == current.st_mode
        && before.st_size == current.st_size
        && before.st_mtime == current.st_mtime
        && before.st_mtime_nsec == current.st_mtime_nsec
        && before.st_ctime == current.st_ctime
        && before.st_ctime_nsec == current.st_ctime_nsec
}

fn info_name(name: &OsStr) -> io::Result<CString> {
    let mut bytes = name.as_bytes().to_vec();
    bytes.extend_from_slice(b".trashinfo");
    Ok(CString::new(bytes)?)
}

/// Stamp both inodes. A copied or replaced metadata file belongs to somebody
/// else even if the desktop later gives a new item the same filename.
fn owner_marker(item: (u64, u64), info: &File) -> io::Result<String> {
    let st = info.metadata()?;
    Ok(format!(
        "X-Rove-Entry={}:{}:{}:{}",
        item.0,
        item.1,
        st.dev(),
        st.ino()
    ))
}

pub(crate) fn recycle(path: &Path, original: &Path) -> io::Result<Option<PathBuf>> {
    recycle_guarded(path, original, || Ok(()))
}

pub(crate) fn recycle_guarded(
    path: &Path,
    original: &Path,
    before_move: impl Fn() -> io::Result<()>,
) -> io::Result<Option<PathBuf>> {
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| crate::platform::paths::user_home().map(|home| home.join(".local/share")))
        .ok_or_else(invalid)?;
    recycle_checked(path, original, &data, before_move).map(Some)
}

#[cfg(test)]
fn recycle_in(path: &Path, data: &Path) -> io::Result<PathBuf> {
    recycle_checked(path, path, data, || Ok(()))
}

fn recycle_checked(
    path: &Path,
    logical: &Path,
    data: &Path,
    after_sync: impl Fn() -> io::Result<()>,
) -> io::Result<PathBuf> {
    if !path.is_absolute() || !logical.is_absolute() {
        return Err(invalid());
    }
    let leaf = path.file_name().ok_or_else(invalid)?;
    let parent = path.parent().ok_or_else(invalid)?.canonicalize()?;
    let source = parent.join(leaf);
    let held = directory(&parent)?;
    let name = CString::new(leaf.as_bytes())?;
    let before = at::stat_at(&held, &name)?;
    let identity = (before.st_dev, before.st_ino);
    if held.metadata()?.dev() != before.st_dev {
        return Err(invalid());
    }
    // A replacement or Undo can move an item from a short-lived staging
    // folder. Never resolve the final component of the original path: it
    // could already refer to the new version, including a symlink.
    let original_parent = logical.parent().ok_or_else(invalid)?.canonicalize()?;
    if logical.file_name() != Some(leaf)
        || !parent.starts_with(&original_parent)
        || original_parent.metadata()?.dev() != before.st_dev
    {
        return Err(invalid());
    }
    let (trash, original) = Trash::destination(&original_parent.join(leaf), data, before.st_dev)?;
    let escaped = percent_encode(original.as_os_str().as_bytes(), PATH);
    let timestamp = Local::now().format("%Y-%m-%dT%H:%M:%S").to_string();

    for attempt in 0..32 {
        // Preserve the original byte spelling when it fits alongside the
        // .trashinfo suffix. A nonce avoids any need to truncate UTF-8.
        let target = if attempt == 0 && name.as_bytes().len() <= 245 {
            name.clone()
        } else {
            CString::new(format!("rove-{:032x}", at::temporary_nonce()))?
        };
        let leaf = OsStr::from_bytes(target.to_bytes());
        let meta = info_name(leaf)?;
        let mut info = match at::open_at(
            &trash.info,
            &meta,
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
            0o600,
        ) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        };
        let result = (|| {
            let marker = owner_marker(identity, &info)?;
            writeln!(
                info,
                "[Trash Info]\nPath={escaped}\nDeletionDate={timestamp}\n{marker}"
            )?;
            info.sync_all()?;
            trash.info.sync_all()?;
            after_sync()?;
            // Both fsync calls can be slow. A writer may have updated the
            // original inode while a Trash manager replaced the receipt.
            if !same_location(&parent, &held)
                || !trash.intact()
                || !trash.receipt_is_current(&meta, &info)?
                || !unchanged(&before, &at::stat_at(&held, &name)?)
            {
                return Err(io::Error::other(crate::tr::operations::item_changed(
                    &source.display(),
                )));
            }
            at::rename_at(&held, &name, &trash.files, &target, Rename::Exclusive)
        })();
        if let Err(error) = result {
            trash.discard_info(&meta, &info);
            if error.kind() == io::ErrorKind::AlreadyExists {
                continue;
            }
            return Err(error);
        }
        // The rename committed. Preserve every recovery file on subsequent
        // errors and never claim that a different inode is safe to undo.
        let destination = trash.path.join("files").join(leaf);
        if !trash.intact()
            || !at::stat_at(&trash.files, &target)
                .is_ok_and(|st| (st.st_dev, st.st_ino) == identity)
            || !matches!(trash.receipt_is_current(&meta, &info), Ok(true))
        {
            return Err(io::Error::other(crate::tr::operations::recovery_path(
                &destination.display(),
            )));
        }
        return Ok(destination);
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

/// Called only after the entire inverse operation commits. A rollback must
/// leave the sidecar intact. Cleanup failure never invalidates a restored file.
pub(crate) fn forget(path: &Path, item: (u64, u64)) {
    let _ = forget_info(path, item);
}

fn forget_info(path: &Path, item: (u64, u64)) -> io::Result<()> {
    let files = path
        .parent()
        .filter(|p| p.ends_with("files"))
        .ok_or_else(invalid)?;
    let trash = Trash::open(files.parent().ok_or_else(invalid)?, false)?;
    let name = path.file_name().ok_or_else(invalid)?;
    let entry = CString::new(name.as_bytes())?;
    if at::lookup_at(&trash.files, &entry)?.is_some() {
        return Ok(());
    }
    let meta = info_name(name)?;
    let file = at::open_at(&trash.info, &meta, libc::O_RDONLY, 0)?;
    let st = file.metadata()?;
    if !st.is_file() || st.uid() != uid() || st.len() > 16384 {
        return Ok(());
    }
    let mut content = String::new();
    (&file).take(16385).read_to_string(&mut content)?;
    let owner = owner_marker(item, &file)?;
    if content.lines().last() == Some(owner.as_str()) {
        trash.discard_info(&meta, &file);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    use std::os::unix::fs::symlink;

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let path =
                std::env::temp_dir().join(format!("rove-trash-{:032x}", at::temporary_nonce()));
            fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
            Self(path.canonicalize().unwrap())
        }
        fn data(&self) -> PathBuf {
            self.0.join("data")
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn staged_replacements_and_undo_keep_desktop_restore_locations() {
        for staging in [".rove-operation-1-2-3/previous", ".rove-operation-1-2-3"] {
            let f = Fixture::new();
            let original = f.0.join("item #1");
            symlink("new-target", &original).unwrap();
            let stage = f.0.join(staging);
            fs::create_dir_all(&stage).unwrap();
            let held = stage.join("item #1");
            fs::write(&held, b"saved").unwrap();
            let saved = recycle_checked(&held, &original, &f.data(), || Ok(())).unwrap();
            fs::remove_dir(&stage).unwrap();
            let receipt =
                fs::read_to_string(f.data().join("Trash/info/item #1.trashinfo")).unwrap();
            let expected = percent_encode(original.as_os_str().as_bytes(), PATH);
            assert!(receipt.contains(&format!("\nPath={expected}\n")));
            assert!(!receipt.contains(".rove-operation-"));
            assert!(at::rename_exclusive(&saved, &original).is_err());
            assert_eq!(fs::read_link(&original).unwrap(), Path::new("new-target"));
            assert_eq!(fs::read(saved).unwrap(), b"saved");
        }
    }

    #[test]
    fn trash_records_bytes_and_removes_only_its_own_receipt_after_undo() {
        let f = Fixture::new();
        let name = OsString::from_vec(b"test #\xff\n%".to_vec());
        let source = f.0.join(&name);
        fs::write(&source, b"original").unwrap();
        let st = source.metadata().unwrap();
        let id = (st.dev(), st.ino());
        let recycled = recycle_in(&source, &f.data()).unwrap();
        let mut info = name;
        info.push(".trashinfo");
        let receipt = f.data().join("Trash/info").join(info);
        let text = fs::read_to_string(&receipt).unwrap();
        assert!(text.starts_with("[Trash Info]\nPath=/"));
        assert!(text.contains("test%20%23%FF%0A%25\nDeletionDate="));
        assert_eq!(fs::read(&recycled).unwrap(), b"original");
        forget(&recycled, id);
        assert!(receipt.exists());
        fs::write(&source, b"replacement").unwrap();
        let second = recycle_in(&source, &f.data()).unwrap();
        assert_ne!(second, recycled);
        assert_eq!(fs::read(&second).unwrap(), b"replacement");
        at::rename_exclusive(&recycled, &source).unwrap();
        forget(&recycled, (0, 0));
        assert!(receipt.exists());
        forget(&recycled, id);
        assert!(!receipt.exists());
        assert_eq!(fs::read(&source).unwrap(), b"original");
    }

    #[test]
    fn links_stay_links_and_foreign_receipts_survive() {
        let f = Fixture::new();
        let source = f.0.join("link");
        symlink("absent", &source).unwrap();
        let recycled = recycle_in(&source, &f.data()).unwrap();
        assert_eq!(fs::read_link(&recycled).unwrap(), Path::new("absent"));
        at::rename_exclusive(&recycled, &source).unwrap();
        let st = fs::symlink_metadata(&source).unwrap();
        let receipt = f.data().join("Trash/info/link.trashinfo");
        let copy = f.0.join("new");
        fs::copy(&receipt, &copy).unwrap();
        fs::rename(copy, &receipt).unwrap();
        forget(&recycled, (st.dev(), st.ino()));
        assert!(receipt.exists());
    }

    #[test]
    fn cancelled_duplicate_cleanup_discards_receipt_and_leaves_the_copy() {
        let f = Fixture::new();
        let source = f.0.join("last-copy");
        let keep = f.0.join("keeper");
        fs::write(&source, b"contents").unwrap();
        fs::copy(&source, &keep).unwrap();
        let receipt = f.data().join("Trash/info/last-copy.trashinfo");
        let result = recycle_checked(&source, &source, &f.data(), || {
            assert!(receipt.is_file());
            fs::remove_file(&keep)?;
            fs::metadata(&keep).map(|_| ())
        });
        assert!(result.is_err());
        assert_eq!(fs::read(source).unwrap(), b"contents");
        assert!(!receipt.exists());
        assert!(!f.data().join("Trash/files/last-copy").exists());
    }

    #[test]
    fn refuses_in_place_edits_between_receipt_and_move() {
        let f = Fixture::new();
        let source = f.0.join("edit");
        fs::write(&source, b"old").unwrap();
        let inode = source.metadata().unwrap().ino();
        let result = recycle_checked(&source, &source, &f.data(), || {
            fs::write(&source, b"edited")
        });
        assert!(result.is_err());
        assert_eq!(source.metadata().unwrap().ino(), inode);
        assert_eq!(fs::read(&source).unwrap(), b"edited");
        assert!(!f.data().join("Trash/info/edit.trashinfo").exists());
        assert!(!f.data().join("Trash/files/edit").exists());
    }

    #[test]
    fn refuses_a_replaced_receipt_without_deleting_it() {
        let f = Fixture::new();
        let source = f.0.join("item");
        let replacement = f.0.join("foreign");
        let receipt = f.data().join("Trash/info/item.trashinfo");
        fs::write(&source, b"source").unwrap();
        fs::write(&replacement, b"other").unwrap();
        let result = recycle_checked(&source, &source, &f.data(), || {
            fs::rename(&replacement, &receipt)
        });
        assert!(result.is_err());
        assert_eq!(fs::read(&source).unwrap(), b"source");
        assert_eq!(fs::read(&receipt).unwrap(), b"other");
        assert!(!f.data().join("Trash/files/item").exists());
    }

    #[test]
    fn refuses_a_replaced_files_directory() {
        let f = Fixture::new();
        let source = f.0.join("item");
        let files = f.data().join("Trash/files");
        let old = f.0.join("old");
        fs::write(&source, "a").unwrap();
        let result = recycle_checked(&source, &source, &f.data(), || {
            fs::rename(&files, &old)?;
            fs::create_dir(&files)
        });
        assert!(result.is_err());
        assert_eq!(fs::read(&source).unwrap(), b"a");
        assert!(!old.join("item").exists());
        assert!(!files.join("item").exists());
    }

    #[test]
    fn refuses_redirected_trash_and_never_replaces_unindexed_files() {
        let f = Fixture::new();
        let source = f.0.join("test");
        fs::write(&source, "a").unwrap();
        fs::create_dir(f.data()).unwrap();
        symlink(&f.0, f.data().join("Trash")).unwrap();
        assert!(recycle_in(&source, &f.data()).is_err());
        assert_eq!(fs::read(&source).unwrap(), b"a");
        fs::remove_file(f.data().join("Trash")).unwrap();
        let trash = Trash::open(&f.data().join("Trash"), true).unwrap();
        let occupied = trash.path.join("files/test");
        fs::write(&occupied, "b").unwrap();
        let backup = recycle_in(&source, &f.data()).unwrap();
        assert_eq!(fs::read(&occupied).unwrap(), b"b");
        assert_eq!(fs::read(&backup).unwrap(), b"a");
        assert!(!trash.path.join("info/test.trashinfo").exists());
    }
}
