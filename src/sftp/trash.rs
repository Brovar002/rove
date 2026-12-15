//! Server trash uses only SSH_FXP_RENAME. SFTP v3 cannot condition a rename
//! on an inode. Compare the listed attributes again around each request and
//! retain the recovery location if a response is lost.
use super::{
    FileEntry, RenameSource, Sftp, Wire, check, invalid, remote_entry, remote_path, stale, transfer,
};
use crate::tr::remote_trash as text;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, atomic::AtomicBool};

#[derive(Clone)]
pub(crate) struct Batch {
    pub(crate) parent: PathBuf,
    pub(crate) folder: PathBuf,
    items: Arc<[RenameSource]>,
    range: std::ops::Range<usize>,
}
pub(crate) struct Report {
    pub(crate) done: usize,
    pub(crate) error: Option<String>,
    pub(crate) receipt: Option<Batch>,
}

pub(super) fn reserved(path: &Path) -> bool {
    const PREFIX: &[u8] = b".rove-sftp-";
    path.components().any(|c| {
        c.as_os_str()
            .as_encoded_bytes()
            .get(..PREFIX.len())
            .is_some_and(|p| p.eq_ignore_ascii_case(PREFIX))
    })
}

pub(super) fn directory(
    wire: &mut Wire,
    path: &Path,
    private: bool,
    cancel: &AtomicBool,
) -> io::Result<()> {
    let attr = wire.stat(path, cancel)?;
    if !attr.is_dir() || wire.realpath(path, cancel)? != path {
        return Err(stale());
    }
    if private && !attr.mode.is_some_and(|mode| mode & 0o777 == 0o700) {
        return Err(invalid(text::PRIVATE_REQUIRED.get()));
    }
    Ok(())
}

impl Batch {
    pub(crate) fn prepare<'a>(
        parent: &Path,
        entries: impl Iterator<Item = &'a FileEntry>,
    ) -> io::Result<Self> {
        remote_path(parent)?;
        if reserved(parent) {
            return Err(invalid(text::UNSAFE_FOLDER.get()));
        }
        let folder = parent.join(transfer::temporary_name("trash-"));
        let mut items = Vec::new();
        for entry in entries {
            if reserved(&entry.path) {
                return Err(invalid(text::UNSAFE_FOLDER.get()));
            }
            let item = RenameSource::prepare(parent, entry)?;
            let name = entry.path.file_name().unwrap();
            remote_entry(&folder.join(name))?;
            if !name
                .to_str()
                .is_some_and(|s| !s.chars().any(char::is_control))
            {
                return Err(invalid(crate::tr::remote::NAME_NOT_EDITABLE.get()));
            }
            items.push(item);
        }
        if items.is_empty() {
            return Err(invalid(crate::tr::remote::SELECTION_REQUIRED.get()));
        }
        Ok(Self {
            parent: parent.to_owned(),
            folder,
            range: 0..items.len(),
            items: items.into(),
        })
    }

    pub(crate) fn paths(&self) -> impl ExactSizeIterator<Item = &Path> {
        self.items[self.range.clone()]
            .iter()
            .map(|item| item.path.as_path())
    }

    pub(crate) fn run(&self, client: &Sftp, restore: bool, cancel: &AtomicBool) -> Report {
        let mut done = 0;
        let mut uncertain = false;
        let result = (|| -> io::Result<()> {
            let mut wire = client.lock(cancel)?;
            directory(&mut wire, &self.parent, false, cancel)?;
            if restore {
                directory(&mut wire, &self.folder, true, cancel)?;
            }
            let items = &self.items[self.range.clone()];
            // Check every item before moving the first one. Keep all attributes
            // supplied by the server to detect changes during this batch.
            let mut observed = Vec::with_capacity(items.len());
            for item in items {
                check(cancel)?;
                observed.push(if restore {
                    wire.check_absent(&item.path, cancel)?;
                    item.verify(
                        &mut wire,
                        &self.folder.join(item.path.file_name().unwrap()),
                        cancel,
                    )?
                } else {
                    item.verify(&mut wire, &item.path, cancel)?
                });
            }
            if !restore {
                wire.mkdir(&self.folder, cancel)?;
            }
            for (item, expected) in items.iter().zip(observed) {
                check(cancel)?;
                directory(&mut wire, &self.parent, false, cancel)?;
                directory(&mut wire, &self.folder, true, cancel)?;
                let held = self.folder.join(item.path.file_name().unwrap());
                let (from, to) = if restore {
                    (&held, &item.path)
                } else {
                    (&item.path, &held)
                };
                if item.verify(&mut wire, from, cancel)? != expected {
                    return Err(stale());
                }
                uncertain = true;
                wire.rename(from, to, cancel)?;
                done += 1;
                uncertain = false;
                if item.verify(&mut wire, to, cancel)? != expected {
                    return Err(stale());
                }
            }
            Ok(())
        })();
        let mut remaining = self.clone();
        if restore {
            remaining.range.start += done;
        } else {
            remaining.range.end = done + usize::from(uncertain);
        }
        Report {
            done,
            error: result.err().map(|e| e.to_string()),
            receipt: (!remaining.range.is_empty()).then_some(remaining),
        }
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

    #[test]
    fn moves_groups_with_links_and_restores_only_if_all_names_are_free() {
        let f = Fixture::new();
        let client = f.session();
        let parent = f.0.join("remote");
        fs::write(parent.join("plain"), "original").unwrap();
        fs::create_dir(parent.join("資料")).unwrap();
        fs::write(parent.join("資料/entry"), "inside").unwrap();
        fs::write(f.0.join("outside"), "keep").unwrap();
        symlink("../outside", parent.join("link")).unwrap();
        let (root, entries) = client.list(&parent, &GO).unwrap();
        let batch = Batch::prepare(&root, entries.iter()).unwrap();
        let report = batch.run(&client, false, &GO);
        assert!(report.error.is_none(), "{:?}", report.error);
        assert_eq!(report.done, 3);
        let receipt = report.receipt.unwrap();
        assert_eq!(
            fs::metadata(&receipt.folder).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert!(receipt.folder.join("link").is_symlink());
        assert_eq!(fs::read(f.0.join("outside")).unwrap(), b"keep");
        fs::write(parent.join("plain"), "occupied").unwrap();
        let blocked = receipt.run(&client, true, &GO);
        assert!(blocked.error.is_some());
        assert_eq!(blocked.done, 0);
        assert!(receipt.folder.join("資料/entry").is_file());
        assert_eq!(fs::read(parent.join("plain")).unwrap(), b"occupied");
        fs::rename(parent.join("plain"), f.0.join("occupied")).unwrap();
        let restored = blocked.receipt.unwrap().run(&client, true, &GO);
        assert!(restored.error.is_none(), "{:?}", restored.error);
        assert_eq!(restored.done, 3);
        assert!(restored.receipt.is_none());
        assert_eq!(fs::read(parent.join("plain")).unwrap(), b"original");
        assert!(parent.join("link").is_symlink());
        assert_eq!(fs::read(parent.join("資料/entry")).unwrap(), b"inside");
    }

    #[test]
    fn stale_selection_cancellation_and_nested_trash_do_not_move_anything() {
        let f = Fixture::new();
        let c = f.session();
        let parent = f.0.join("remote");
        fs::write(parent.join("a"), b"1").unwrap();
        fs::write(parent.join("b"), b"2").unwrap();
        let (root, list) = c.list(&parent, &GO).unwrap();
        let batch = Batch::prepare(&root, list.iter()).unwrap();
        assert!(batch.run(&c, false, &AtomicBool::new(true)).error.is_some());
        fs::write(parent.join("b"), b"replacement").unwrap();
        let report = batch.run(&c, false, &GO);
        assert!(report.error.is_some());
        assert_eq!(report.done, 0);
        assert!(!batch.folder.exists());
        assert!(parent.join("a").exists());
        fs::create_dir(&batch.folder).unwrap();
        fs::write(batch.folder.join("item"), "untouched").unwrap();
        let (folder, inside) = c.list(&batch.folder, &GO).unwrap();
        assert!(Batch::prepare(&folder, inside.iter()).is_err());
        let (_, items) = c.list(&parent, &GO).unwrap();
        assert!(Batch::prepare(&root, items.iter()).is_err());
    }

    #[test]
    fn reconnect_can_restore_but_changed_held_items_are_protected() {
        let f = Fixture::new();
        let parent = f.0.join("remote");
        fs::write(parent.join("item"), "before").unwrap();
        let receipt = {
            let client = f.session();
            let (root, entries) = client.list(&parent, &GO).unwrap();
            Batch::prepare(&root, entries.iter())
                .unwrap()
                .run(&client, false, &GO)
                .receipt
                .unwrap()
        };
        let held = receipt.folder.join("item");
        fs::write(&held, "later replacement").unwrap();
        let reconnect = f.session();
        let result = receipt.run(&reconnect, true, &GO);
        assert!(result.error.is_some());
        assert_eq!(result.receipt.unwrap().folder, receipt.folder);
        assert_eq!(fs::read(held).unwrap(), b"later replacement");
        assert!(!parent.join("item").exists());
    }
}
