//! Remote text editing uses the already-open connection and no local temporary
//! files. SFTP v3 cannot atomically compare-and-swap. Move the original into a
//! private backup directory, then publish only into a vacant name. Both moves
//! use standard non-overwriting RENAME, never posix-rename.
use super::{CHUNK, CLEANUP, Sftp, Wire, invalid, remote_entry, transfer, wire::Attr};
use crate::{
    editor::MAX_BYTES,
    tr::{editor, remote_edit as msg},
};
use sha2::{Digest, Sha256};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

#[derive(Clone, Debug)]
pub(crate) struct RemoteDocument {
    session: Sftp,
    path: PathBuf,
    version: Revision,
    pub(crate) backup: Option<PathBuf>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Revision {
    attr: Attr,
    // SFTP v3 mtimes only have second precision. Equal size/time does not
    // imply that the server still holds the text we originally displayed.
    digest: [u8; 32],
}

fn conflict() -> io::Error {
    io::Error::other(msg::CONFLICT.get())
}

fn regular(wire: &mut Wire, path: &Path, cancel: &AtomicBool) -> io::Result<Attr> {
    inspect(wire, path, cancel, true)
}

fn inspect(wire: &mut Wire, path: &Path, cancel: &AtomicBool, editing: bool) -> io::Result<Attr> {
    remote_entry(path)?;
    let attr = wire.stat(path, cancel)?;
    if !attr.is_file() || wire.realpath(path, cancel)? != path {
        return Err(invalid(editor::REGULAR_FILE_REQUIRED.get()));
    }
    let (Some(size), Some(mode), Some(_), Some(_)) = (attr.size, attr.mode, attr.mtime, attr.owner)
    else {
        return Err(invalid(msg::UNSAFE_FILE.get()));
    };
    if size > MAX_BYTES as u64 {
        return Err(invalid(editor::FILE_TOO_LARGE.get()));
    }
    if editing && mode & 0o7000 != 0 {
        return Err(invalid(msg::UNSAFE_MODE.get()));
    }
    if editing && mode & 0o200 == 0 {
        return Err(invalid(editor::READ_ONLY_FILE.get()));
    }
    Ok(attr)
}

fn read(wire: &mut Wire, path: &Path, cancel: &AtomicBool) -> io::Result<(Revision, Vec<u8>)> {
    read_version(wire, path, cancel, true)
}

fn read_version(
    wire: &mut Wire,
    path: &Path,
    cancel: &AtomicBool,
    editing: bool,
) -> io::Result<(Revision, Vec<u8>)> {
    let before = inspect(wire, path, cancel, editing)?;
    let size = before.size.ok_or_else(conflict)? as usize;
    let handle = wire.open(path, false, false, cancel)?;
    let result = (|| {
        if wire.fstat(&handle, cancel)? != before {
            return Err(conflict());
        }
        let mut bytes = Vec::with_capacity(size);
        while bytes.len() < size {
            let chunk = wire.read(&handle, bytes.len() as u64, cancel)?;
            if chunk.is_empty() || chunk.len() > size - bytes.len() {
                return Err(conflict());
            }
            bytes.extend_from_slice(&chunk);
        }
        if wire.fstat(&handle, cancel)? != before || wire.stat(path, cancel)? != before {
            return Err(conflict());
        }
        Ok(bytes)
    })();
    let closed = wire.close(&handle);
    let bytes = result?;
    closed?;
    Ok((
        Revision {
            attr: before,
            digest: Sha256::digest(&bytes).into(),
        },
        bytes,
    ))
}

fn verify(wire: &mut Wire, path: &Path, version: &Revision) -> io::Result<()> {
    if read(wire, path, &CLEANUP)?.0 != *version {
        return Err(conflict());
    }
    Ok(())
}

struct Stage {
    directory: PathBuf,
    upload: PathBuf,
    backup: PathBuf,
}

impl Stage {
    fn create(wire: &mut Wire, path: &Path) -> io::Result<Self> {
        let directory = path
            .parent()
            .ok_or_else(conflict)?
            .join(transfer::temporary_name("edit-"));
        let upload = directory.join("new");
        let backup = directory.join("original");
        remote_entry(&upload)?;
        remote_entry(&backup)?;
        wire.mkdir(&directory, &CLEANUP)?;
        Ok(Self {
            directory,
            upload,
            backup,
        })
    }

    fn upload(&self, wire: &mut Wire, attr: Attr, content: &[u8]) -> io::Result<Revision> {
        let folder = wire.stat(&self.directory, &CLEANUP)?;
        if !folder.is_dir()
            || folder.owner != attr.owner
            || folder.mode.is_none_or(|m| m & 0o077 != 0)
            || wire.realpath(&self.directory, &CLEANUP)? != self.directory
        {
            return Err(invalid(msg::METADATA.get()));
        }
        let handle = wire.open(&self.upload, true, false, &CLEANUP)?;
        let result = (|| {
            let created = wire.fstat(&handle, &CLEANUP)?;
            if !created.is_file() || created.owner != attr.owner || created.size != Some(0) {
                return Err(invalid(msg::METADATA.get()));
            }
            for (i, chunk) in content.chunks(CHUNK).enumerate() {
                wire.write(&handle, (i * CHUNK) as u64, chunk, &CLEANUP)?;
            }
            wire.finish_edit(&handle, attr.mode.ok_or_else(conflict)? & 0o777, &CLEANUP)
        })();
        let closed = wire.close(&handle);
        result?;
        closed?;
        let (staged, bytes) = read(wire, &self.upload, &CLEANUP)?;
        if staged.attr.owner != attr.owner || staged.attr.mode != attr.mode {
            return Err(invalid(msg::METADATA.get()));
        }
        if content != bytes {
            return Err(conflict());
        }
        Ok(staged)
    }

    fn publish(
        &self,
        wire: &mut Wire,
        document: &RemoteDocument,
        staged: &Revision,
    ) -> io::Result<()> {
        // Perform both full reads while the original is still visible.
        // OpenSSH posix-rename cannot condition replacement on our snapshot.
        verify(wire, &self.upload, staged)?;
        verify(wire, &document.path, &document.version)?;
        wire.rename(&document.path, &self.backup, &CLEANUP)?;
        self.install(wire, document, staged)
    }

    fn install(
        &self,
        wire: &mut Wire,
        document: &RemoteDocument,
        staged: &Revision,
    ) -> io::Result<()> {
        // Recheck the file actually moved. A competing writer can replace a
        // path between our validation and the first rename. Roll back only
        // into a vacant path and never delete a competing file.
        let result = wire.rename_checked(&self.upload, &document.path, &CLEANUP, |wire| {
            if regular(wire, &self.backup, &CLEANUP)? != document.version.attr
                || regular(wire, &self.upload, &CLEANUP)? != staged.attr
            {
                return Err(conflict());
            }
            Ok(())
        });
        if let Err(error) = result {
            if wire.stat(&self.backup, &CLEANUP).is_ok_and(|a| a.is_file())
                && wire
                    .realpath(&self.backup, &CLEANUP)
                    .is_ok_and(|p| p == self.backup)
            {
                let _ = wire.rename(&self.backup, &document.path, &CLEANUP);
            }
            return Err(error);
        }
        // A missing acknowledgement or post-save mismatch leaves the editor
        // dirty. The original remains available even after successful saves.
        verify(wire, &self.backup, &document.version)?;
        verify(wire, &document.path, staged)
    }

    fn unverified(&self, error: io::Error) -> io::Error {
        io::Error::new(
            error.kind(),
            msg::SaveUnverified {
                error: &error,
                directory: &self.directory.display(),
            }
            .render(),
        )
    }
}

impl RemoteDocument {
    pub(crate) fn load(
        session: Sftp,
        path: &Path,
        cancel: &AtomicBool,
    ) -> io::Result<(Self, Vec<u8>)> {
        Self::open(session, path, cancel, true)
    }

    pub(crate) fn for_comparison(
        session: Sftp,
        path: &Path,
        cancel: &AtomicBool,
    ) -> io::Result<(Self, Vec<u8>)> {
        Self::open(session, path, cancel, false)
    }

    pub(crate) fn writable(&self) -> bool {
        self.version
            .attr
            .mode
            .is_some_and(|mode| mode & 0o7000 == 0 && mode & 0o200 != 0)
    }

    pub(crate) fn same_revision(&self, other: &Self) -> bool {
        self.session.same_session(&other.session)
            && self.path == other.path
            && self.version == other.version
    }

    fn open(
        session: Sftp,
        path: &Path,
        cancel: &AtomicBool,
        editing: bool,
    ) -> io::Result<(Self, Vec<u8>)> {
        let (version, bytes) = read_version(&mut *session.lock(cancel)?, path, cancel, editing)?;
        Ok((
            Self {
                session,
                path: path.to_owned(),
                version,
                backup: None,
            },
            bytes,
        ))
    }

    pub(crate) fn save(&self, content: &[u8]) -> io::Result<Self> {
        if content.len() > MAX_BYTES {
            return Err(invalid(editor::FILE_TOO_LARGE.get()));
        }
        let mut wire = self.session.lock(&CLEANUP)?;
        verify(&mut wire, &self.path, &self.version)?;
        let stage = Stage::create(&mut wire, &self.path)?;
        let staged = stage
            .upload(&mut wire, self.version.attr, content)
            .and_then(|revision| {
                stage.publish(&mut wire, self, &revision)?;
                Ok(revision)
            })
            .map_err(|error| stage.unverified(error))?;
        Ok(Self {
            version: staged,
            backup: Some(stage.backup),
            ..self.clone()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sftp::tests::Fixture;
    use std::fs;

    #[test]
    fn sftp_edit_publish_failure_rolls_back_without_clobbering_a_competing_writer() {
        for competing in [false, true] {
            let f = Fixture::new();
            let path = f.0.join("remote/item");
            fs::write(&path, "old").unwrap();
            let client = f.session();
            let (doc, _) = RemoteDocument::load(client.clone(), &path, &CLEANUP).unwrap();
            let mut wire = client.lock(&CLEANUP).unwrap();
            let stage = Stage::create(&mut wire, &path).unwrap();
            let staged = stage
                .upload(&mut wire, doc.version.attr, b"edited")
                .unwrap();
            wire.rename(&path, &stage.backup, &CLEANUP).unwrap();
            if competing {
                fs::write(&path, "later").unwrap();
            } else {
                fs::remove_file(&stage.upload).unwrap();
            }
            assert!(stage.install(&mut wire, &doc, &staged).is_err());
            if competing {
                assert_eq!(fs::read(&path).unwrap(), b"later");
                assert_eq!(fs::read(&stage.backup).unwrap(), b"old");
                assert_eq!(fs::read(&stage.upload).unwrap(), b"edited");
            } else {
                assert_eq!(fs::read(&path).unwrap(), b"old");
            }
        }
    }

    #[test]
    fn sftp_edit_tampered_staging_rolls_back_even_when_metadata_matches() {
        let f = Fixture::new();
        let path = f.0.join("remote/item");
        fs::write(&path, "original").unwrap();
        let client = f.session();
        let (doc, _) = RemoteDocument::load(client.clone(), &path, &CLEANUP).unwrap();
        let mut wire = client.lock(&CLEANUP).unwrap();
        let stage = Stage::create(&mut wire, &path).unwrap();
        let staged = stage.upload(&mut wire, doc.version.attr, b"mine").unwrap();
        let mtime = fs::metadata(&stage.upload).unwrap().modified().unwrap();
        fs::write(&stage.upload, b"race").unwrap();
        fs::File::open(&stage.upload)
            .unwrap()
            .set_modified(mtime)
            .unwrap();
        assert_eq!(wire.stat(&stage.upload, &CLEANUP).unwrap(), staged.attr);
        assert!(stage.publish(&mut wire, &doc, &staged).is_err());
        assert_eq!(fs::read(path).unwrap(), b"original");
        assert_eq!(fs::read(stage.upload).unwrap(), b"race");
    }

    #[test]
    fn sftp_edit_disconnect_after_backup_keeps_both_versions_and_reports_path() {
        let f = Fixture::new();
        let path = f.0.join("remote/item");
        let old = vec![b'a'; CHUNK * 2 + 15];
        let edited = vec![b'b'; CHUNK * 2 + 17];
        fs::write(&path, &old).unwrap();
        let client = f.session();
        let (doc, _) = RemoteDocument::load(client.clone(), &path, &CLEANUP).unwrap();
        let mut wire = client.lock(&CLEANUP).unwrap();
        let stage = Stage::create(&mut wire, &path).unwrap();
        let staged = stage.upload(&mut wire, doc.version.attr, &edited).unwrap();
        wire.rename(&path, &stage.backup, &CLEANUP).unwrap();
        wire.stop();
        let error = stage.install(&mut wire, &doc, &staged).unwrap_err();
        assert!(
            stage
                .unverified(error)
                .to_string()
                .contains(stage.directory.to_str().unwrap())
        );
        assert_eq!(fs::read(&stage.backup).unwrap(), old);
        assert_eq!(fs::read(&stage.upload).unwrap(), edited);
        drop(wire);
        assert!(!client.is_connected());
        assert!(doc.save(b"retry").is_err());
        assert!(!path.exists());
    }

    #[test]
    fn saving_never_reads_file_content_between_non_overwriting_renames() {
        let f = Fixture::new();
        let path = f.0.join("remote/sample");
        let before = vec![b'a'; CHUNK * 20];
        let after = vec![b'b'; CHUNK * 20];
        fs::write(&path, &before).unwrap();
        let session = f.session();
        let (doc, _) = RemoteDocument::load(session.clone(), &path, &CLEANUP).unwrap();
        let saved = doc.save(&after).unwrap();
        let wire = session.lock(&CLEANUP).unwrap();
        assert_eq!(wire.reads_at_rename.len(), 2);
        assert!(wire.reads_at_rename[0] > 0);
        assert_eq!(wire.reads_at_rename[0], wire.reads_at_rename[1]);
        assert_eq!(fs::read(path).unwrap(), after);
        assert_eq!(fs::read(saved.backup.unwrap()).unwrap(), before);
    }
}
