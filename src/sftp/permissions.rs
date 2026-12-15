//! Change one item's ordinary permissions. SFTP v3 has no inode or NOFOLLOW
//! flag, so check the listing, the path and the open handle before FSETSTAT.
//! Never fall back to a path-based SETSTAT when a server denies OPEN.
use super::{CLEANUP, FileEntry, Sftp, invalid, remote_entry, trash};
use crate::tr::{remote_permissions as text, remote_trash};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::UNIX_EPOCH;

#[derive(Clone)]
pub(crate) struct Target {
    pub(crate) path: PathBuf,
    listed_mode: u32,
    modified: u32,
    size: u64,
}

fn stale() -> io::Error {
    io::Error::other(remote_trash::STALE.get())
}

pub(crate) fn parse(value: &str) -> io::Result<u32> {
    let digits = value.as_bytes();
    if digits.len() != 3 || !digits.iter().all(|b| matches!(b, b'0'..=b'7')) {
        return Err(invalid(text::DIGITS.get()));
    }
    u32::from_str_radix(value, 8).map_err(|_| invalid(text::DIGITS.get()))
}

impl Target {
    pub(crate) fn prepare(parent: &Path, entry: &FileEntry) -> io::Result<Self> {
        remote_entry(&entry.path)?;
        if entry.path.parent() != Some(parent) || trash::reserved(&entry.path) {
            return Err(invalid(remote_trash::UNSAFE_FOLDER.get()));
        }
        let listed_mode = u32::from(entry.mode.ok_or_else(stale)?.get());
        let kind = listed_mode & 0o170000;
        if entry.is_symlink
            || !matches!(kind, 0o100000 | 0o040000)
            || entry.is_dir != (kind == 0o040000)
        {
            return Err(invalid(text::SELECT.get()));
        }
        if listed_mode & 0o7000 != 0 {
            return Err(invalid(text::SPECIAL.get()));
        }
        let modified = entry
            .modified
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .and_then(|d| u32::try_from(d.as_secs()).ok())
            .ok_or_else(stale)?;
        Ok(Self {
            path: entry.path.clone(),
            listed_mode,
            modified,
            size: entry.size,
        })
    }

    pub(crate) fn is_dir(&self) -> bool {
        self.listed_mode & 0o170000 == 0o040000
    }

    pub(crate) fn current(&self) -> u32 {
        self.listed_mode & 0o777
    }

    pub(crate) fn apply(&self, client: &Sftp, value: &str, cancel: &AtomicBool) -> io::Result<()> {
        let mode = parse(value)?;
        let mut wire = client.lock(cancel)?;
        let mut expected = wire.stat(&self.path, cancel)?;
        if expected.mode != Some(self.listed_mode)
            || expected.size != Some(self.size)
            || expected.mtime != Some(self.modified)
            || expected.owner.is_none()
            || wire.realpath(&self.path, cancel)? != self.path
        {
            return Err(stale());
        }
        if mode == self.current() {
            return Ok(());
        }
        let handle = wire.open(&self.path, false, false, cancel)?;
        let result = (|| {
            if wire.fstat(&handle, cancel)? != expected
                || wire.stat(&self.path, cancel)? != expected
            {
                return Err(stale());
            }
            // Once sent, the operation can take effect even if cancelled. Finish
            // verification under a short deadline and never retry silently.
            wire.set_mode(&handle, mode, cancel)
                .map_err(|e| io::Error::other(text::unconfirmed(&e)))?;
            expected.mode = Some(self.listed_mode & !0o777 | mode);
            wire.cleanup(|wire| {
                if wire.fstat(&handle, &CLEANUP)? != expected
                    || wire.stat(&self.path, &CLEANUP)? != expected
                {
                    return Err(stale());
                }
                Ok(())
            })
            .map_err(|e| io::Error::other(text::unconfirmed(&e)))
        })();
        let closed = wire.close(&handle);
        result.and(closed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sftp::tests::Fixture;
    use std::{
        fs,
        os::unix::fs::{PermissionsExt, symlink},
    };
    static GO: AtomicBool = AtomicBool::new(false);

    fn bits(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o7777
    }

    #[test]
    fn only_ordinary_octal_modes_are_accepted() {
        for input in [
            "", "77", "1777", "888", "7+1", " 77", "7 7", "0700", "7\n7", "rwx",
        ] {
            assert!(parse(input).is_err());
        }
        for mode in 0..=0o777 {
            assert_eq!(parse(&format!("{mode:03o}")).unwrap(), mode);
        }
    }

    #[test]
    fn changes_one_file_and_folder_without_touching_children() {
        let f = Fixture::new();
        let parent = f.0.join("remote");
        let s = f.session();
        let file = parent.join("file name");
        let folder = parent.join("folder");
        fs::write(&file, "unchanged").unwrap();
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("child"), "child").unwrap();
        let child_mode = bits(&folder.join("child"));
        for path in [&file, &folder] {
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        for entry in s.list(&parent, &GO).unwrap().1 {
            let item = Target::prepare(&parent, &entry).unwrap();
            item.apply(&s, if item.is_dir() { "750" } else { "640" }, &GO)
                .unwrap();
        }
        assert_eq!(bits(&file), 0o640);
        assert_eq!(bits(&folder), 0o750);
        assert_eq!(bits(&folder.join("child")), child_mode);
        assert_eq!(fs::read_to_string(file).unwrap(), "unchanged");
    }

    #[test]
    fn rejects_stale_metadata_links_private_folders_and_special_bits() {
        let f = Fixture::new();
        let s = f.session();
        let root = f.0.join("remote");
        let file = root.join("file");
        let other = f.0.join("outside");
        fs::write(&file, "inside").unwrap();
        fs::write(&other, "outside").unwrap();
        let other_bits = bits(&other);
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        let entry = s.list(&root, &GO).unwrap().1.pop().unwrap();
        let item = Target::prepare(&root, &entry).unwrap();
        assert!(item.apply(&s, "777", &AtomicBool::new(true)).is_err());
        assert_eq!(bits(&file), 0o600);
        fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).unwrap();
        assert!(item.apply(&s, "700", &GO).is_err());
        assert_eq!(bits(&file), 0o640);
        fs::remove_file(&file).unwrap();
        symlink(&other, &file).unwrap();
        assert!(item.apply(&s, "700", &GO).is_err());
        assert_eq!(bits(&other), other_bits);
        fs::create_dir(root.join(".rove-sftp-trash-test")).unwrap();
        for entry in s.list(&root, &GO).unwrap().1 {
            assert!(Target::prepare(&root, &entry).is_err());
        }
        let mut special = entry;
        special.mode = std::num::NonZeroU16::new(0o104600);
        assert!(Target::prepare(&root, &special).is_err());
    }
}
