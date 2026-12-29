//! UTF-8 documents stay byte-for-byte unchanged outside edited ranges.
//! Saving is staged on the same volume and verifies both sides of the swap.
use crate::platform::fs::{CopyMode, copy_file, exchange};
use crate::sftp::{RemoteDocument, Sftp};
use std::fs::{self, File, Metadata, OpenOptions, Permissions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub(crate) const MAX_BYTES: usize = 4 * 1024 * 1024;
const BOM: &[u8] = b"\xef\xbb\xbf";
fn conflict_message() -> &'static str {
    crate::tr::editor::EXTERNAL_CHANGES.get()
}
static NEXT: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, PartialEq, Eq)]
struct Identity(u64, u64);
fn identity(meta: &Metadata) -> Identity {
    Identity(meta.dev(), meta.ino())
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp {
    id: Identity,
    len: u64,
    mode: u32,
    modified: (i64, i64),
    links: u64,
    owner: (u32, u32),
}
impl From<&Metadata> for Stamp {
    fn from(meta: &Metadata) -> Self {
        Self {
            id: identity(meta),
            len: meta.len(),
            mode: meta.mode(),
            modified: (meta.mtime(), meta.mtime_nsec()),
            links: meta.nlink(),
            owner: (meta.uid(), meta.gid()),
        }
    }
}

#[derive(Clone)]
enum Origin {
    Local(Stamp),
    Remote(RemoteDocument),
}

#[derive(Clone)]
pub(crate) struct Snapshot {
    origin: Origin,
    pub text: std::sync::Arc<str>,
    pub bom: bool,
}

impl Snapshot {
    fn local_stamp(&self) -> Option<Stamp> {
        match self.origin {
            Origin::Local(stamp) => Some(stamp),
            Origin::Remote(_) => None,
        }
    }

    /// Read-only text is valid on either side of the diff. The regular
    /// editor still requires a writable document when opening a file.
    pub(crate) fn for_comparison(
        path: &Path,
        session: Option<Sftp>,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> io::Result<Self> {
        if let Some(session) = session {
            let (document, bytes) = RemoteDocument::for_comparison(session, path, cancel)?;
            decode(&bytes, Origin::Remote(document))
        } else {
            read_snapshot(&regular(path, false)?)
        }
    }

    pub(crate) fn local_identity(&self) -> Option<(u64, u64)> {
        self.local_stamp().map(|s| (s.id.0, s.id.1))
    }

    pub(crate) fn same_revision(&self, other: &Self) -> bool {
        self.text == other.text
            && self.bom == other.bom
            && match (&self.origin, &other.origin) {
                (Origin::Local(a), Origin::Local(b)) => a == b,
                (Origin::Remote(a), Origin::Remote(b)) => a.same_revision(b),
                _ => false,
            }
    }

    pub(crate) fn writable(&self) -> bool {
        match &self.origin {
            Origin::Local(stamp) => stamp.mode & 0o222 != 0 && stamp.mode & 0o7000 == 0,
            Origin::Remote(doc) => doc.writable(),
        }
    }

    pub(crate) fn save_comparison(
        &self,
        path: &Path,
        text: std::sync::Arc<str>,
    ) -> io::Result<Self> {
        if !self.writable() {
            return Err(io::Error::other(crate::tr::editor::READ_ONLY_FILE.get()));
        }
        save(path, self, text)
    }

    /// Build the exact member bytes for a ZIP save. Publish the returned
    /// document only after the archive update succeeds.
    pub(super) fn with_text(&self, text: std::sync::Arc<str>) -> io::Result<(Self, Vec<u8>)> {
        validate_text(&text, self.bom)?;
        let bytes = if self.bom {
            [BOM, text.as_bytes()].concat()
        } else {
            text.as_bytes().to_vec()
        };
        Ok((
            Self {
                text,
                ..self.clone()
            },
            bytes,
        ))
    }

    pub(crate) fn backup(&self) -> Option<&Path> {
        match &self.origin {
            Origin::Local(_) => None,
            Origin::Remote(doc) => doc.backup.as_deref(),
        }
    }
}

fn regular(path: &Path, write: bool) -> io::Result<File> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() {
        return Err(io::Error::other(
            crate::tr::editor::REGULAR_FILE_REQUIRED.get(),
        ));
    }
    let file = OpenOptions::new()
        .read(true)
        .write(write)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)?;
    let opened = file.metadata()?;
    if !opened.is_file() || identity(&opened) != identity(&meta) {
        return Err(io::Error::other(conflict_message()));
    }
    if opened.len() > MAX_BYTES as u64 {
        return Err(io::Error::other(crate::tr::editor::FILE_TOO_LARGE.get()));
    }
    if opened.nlink() != 1 {
        return Err(io::Error::other(crate::tr::editor::MULTIPLE_LINKS.get()));
    }
    Ok(file)
}

fn read_snapshot(file: &File) -> io::Result<Snapshot> {
    let stamp = Stamp::from(&file.metadata()?);
    if stamp.len > MAX_BYTES as u64 {
        return Err(io::Error::other(conflict_message()));
    }
    let mut bytes = Vec::with_capacity(stamp.len as usize);
    file.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > MAX_BYTES
        || bytes.len() as u64 != stamp.len
        || Stamp::from(&file.metadata()?) != stamp
    {
        return Err(io::Error::other(conflict_message()));
    }
    decode(&bytes, Origin::Local(stamp))
}

fn decode(bytes: &[u8], origin: Origin) -> io::Result<Snapshot> {
    let bom = bytes.starts_with(BOM);
    let data = bytes.strip_prefix(BOM).unwrap_or(bytes);
    if data.contains(&0) {
        return Err(io::Error::other(crate::tr::editor::BINARY_FILE.get()));
    }
    let text = std::str::from_utf8(data)
        .map_err(|_| io::Error::other(crate::tr::editor::INVALID_ENCODING.get()))?;
    Ok(Snapshot {
        origin,
        text: text.into(),
        bom,
    })
}
pub(super) fn load_remote(session: Sftp, path: &Path) -> io::Result<Snapshot> {
    let (doc, bytes) =
        RemoteDocument::load(session, path, &std::sync::atomic::AtomicBool::new(false))?;
    decode(&bytes, Origin::Remote(doc))
}

pub(super) fn load(path: &Path) -> io::Result<Snapshot> {
    let file = regular(path, false)?;
    let snapshot = read_snapshot(&file)?;
    if snapshot
        .local_stamp()
        .is_none_or(|stamp| stamp.mode & 0o222 == 0)
    {
        return Err(io::Error::other(crate::tr::editor::READ_ONLY_FILE.get()));
    }
    Ok(snapshot)
}

struct Stage {
    path: PathBuf,
    owned: Option<Identity>,
}
impl Stage {
    fn remove_if_owned(&self) {
        if let Some(id) = self.owned
            && fs::symlink_metadata(&self.path).is_ok_and(|meta| identity(&meta) == id)
        {
            let _ = fs::remove_file(&self.path);
        }
    }
}
impl Drop for Stage {
    fn drop(&mut self) {
        self.remove_if_owned();
    }
}

fn preserve_owner(file: &File, owner: (u32, u32)) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    let actual = file.metadata()?;
    let denied = || {
        io::Error::new(
            io::ErrorKind::PermissionDenied,
            crate::tr::review::OWNER.get(),
        )
    };
    if actual.uid() != owner.0 {
        return Err(denied());
    }
    if actual.gid() != owner.1 {
        // SAFETY: the live descriptor belongs to our staging file. Leave
        // the owner unchanged and request only the original group.
        if unsafe { libc::fchown(file.as_raw_fd(), !0, owner.1) } != 0 {
            return Err(denied());
        }
    }
    Ok(())
}

fn validate_text(text: &str, bom: bool) -> io::Result<()> {
    if super::buffer::oversized_line(text) {
        return Err(io::Error::other(crate::tr::editor::LINE_TOO_LONG.get()));
    }
    if text.len() + if bom { BOM.len() } else { 0 } > MAX_BYTES || text.as_bytes().contains(&0) {
        return Err(io::Error::other(
            crate::tr::editor::INVALID_FILE_CONTENT.get(),
        ));
    }
    Ok(())
}

pub(super) fn save(
    path: &Path,
    expected: &Snapshot,
    text: std::sync::Arc<str>,
) -> io::Result<Snapshot> {
    validate_text(&text, expected.bom)?;
    let previous = match &expected.origin {
        Origin::Local(stamp) => *stamp,
        Origin::Remote(doc) => {
            // Keep the connection and remote path paired with the loaded
            // revision. A remote save must never fall back to a local path.
            let next = if expected.bom {
                doc.save(&[BOM, text.as_bytes()].concat())?
            } else {
                doc.save(text.as_bytes())?
            };
            return Ok(Snapshot {
                origin: Origin::Remote(next),
                text,
                bom: expected.bom,
            });
        }
    };
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other(crate::tr::editor::FOLDER_UNKNOWN.get()))?;
    let original = regular(path, true)?;
    let check = read_snapshot(&original)?;
    if check.local_stamp() != Some(previous)
        || check.text != expected.text
        || check.bom != expected.bom
    {
        return Err(io::Error::other(conflict_message()));
    }
    let temporary = parent.join(format!(
        ".rove-save-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)?;
    let output_id = identity(&output.metadata()?);
    let mut stage = Stage {
        path: temporary,
        owned: Some(output_id),
    };
    preserve_owner(&output, previous.owner)?;
    if expected.bom {
        output.write_all(BOM)?;
    }
    output.write_all(text.as_bytes())?;
    // Edited content gets a fresh timestamp. Do not copy privileged mode bits.
    copy_file(&original, &output, CopyMode::AttributesAndAcl)?;
    output.set_permissions(Permissions::from_mode(previous.mode & 0o777))?;
    output.sync_all()?;
    let stamp = Stamp::from(&output.metadata()?);
    if stamp.owner != previous.owner
        || Stamp::from(&fs::symlink_metadata(path)?) != previous
        || identity(&fs::symlink_metadata(&stage.path)?) != output_id
    {
        return Err(io::Error::other(conflict_message()));
    }
    exchange(&stage.path, path)?;
    stage.owned = None;
    // A concurrent replacement between our last check and rename must not be discarded.
    let displaced = regular(&stage.path, false).and_then(|file| read_snapshot(&file));
    if displaced.is_ok_and(|old| {
        old.local_stamp() == Some(previous) && old.text == expected.text && old.bom == expected.bom
    }) {
        stage.owned = Some(previous.id);
        return Ok(Snapshot {
            origin: Origin::Local(stamp),
            text,
            bom: expected.bom,
        });
    }
    if fs::symlink_metadata(path).is_ok_and(|meta| identity(&meta) == output_id)
        && exchange(&stage.path, path).is_ok()
    {
        stage.owned = Some(output_id);
        return Err(io::Error::other(conflict_message()));
    }
    Err(io::Error::other(crate::tr::editor::save_conflict(
        &stage.path.display(),
    )))
}

#[cfg(test)]
mod tests {
    use super::{MAX_BYTES, NEXT, load, preserve_owner, save};
    use std::{
        fs,
        os::unix::fs::{PermissionsExt, symlink},
        path::PathBuf,
        sync::atomic::Ordering,
    };
    use std::{fs::File, io, os::unix::fs::MetadataExt};
    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "rove-editor-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    #[test]
    fn saving_only_accepts_reopenable_line_lengths() {
        let f = Fixture::new();
        let path = f.0.join("crlf");
        fs::write(&path, "old").unwrap();
        let old = load(&path).unwrap();
        assert!(save(&path, &old, format!("{}\r\n", "x".repeat(65537)).into()).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"old");
        let text = format!("{}\r\n", "x".repeat(65536));
        save(&path, &old, text.clone().into()).unwrap();
        assert_eq!(load(&path).unwrap().text.as_ref(), text);
    }

    #[test]
    fn staging_cannot_silently_change_owner() {
        let fixture = Fixture::new();
        let file = File::create(fixture.0.join("stage")).unwrap();
        let m = file.metadata().unwrap();
        preserve_owner(&file, (m.uid(), m.gid())).unwrap();
        assert_eq!(
            preserve_owner(&file, (m.uid() ^ 1, m.gid()))
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
    }
    #[test]
    fn saves_utf8_bom_mixed_line_endings_and_mode_and_allows_next_save() {
        let root = Fixture::new();
        let path = root.0.join("notes");
        fs::write(&path, "\u{feff}тест\r\nline\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o751)).unwrap();
        let original = load(&path).unwrap();
        let next = save(&path, &original, "новый\r\nline\n".into()).unwrap();
        save(&path, &next, "новый\r\nline\n再见".into()).unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "\u{feff}новый\r\nline\n再见"
        );
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o751
        );
        assert_eq!(fs::read_dir(&root.0).unwrap().count(), 1);
    }
    #[test]
    fn stale_editor_cannot_replace_external_edits_or_link_targets() {
        let root = Fixture::new();
        let path = root.0.join("notes");
        fs::write(&path, "old").unwrap();
        let original = load(&path).unwrap();
        fs::write(&path, "new").unwrap();
        assert!(save(&path, &original, "mine".into()).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "new");
        let target = root.0.join("moved");
        fs::rename(&path, &target).unwrap();
        symlink(&target, &path).unwrap();
        assert!(load(&path).is_err());
        assert!(save(&path, &original, "mine".into()).is_err());
        assert_eq!(fs::read_to_string(&target).unwrap(), "new");
    }
    #[test]
    fn sftp_editor_roundtrips_bom_line_endings_modes_and_consecutive_backups() {
        let f = crate::sftp::tests::Fixture::new();
        let client = f.session();
        let path = f.0.join("remote/file #1.txt");
        let text = "\u{feff}one\r\ntwo\n三\n";
        fs::write(&path, text).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o751)).unwrap();
        let first = super::load_remote(client.clone(), &path).unwrap();
        assert!(first.bom);
        assert_eq!(&*first.text, "one\r\ntwo\n三\n");
        let next = save(&path, &first, "one\r\ntwo\n四\n".into()).unwrap();
        let saved = next.backup().unwrap();
        assert_eq!(fs::read_to_string(saved).unwrap(), text);
        assert_eq!(
            fs::metadata(saved.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        let final_doc = save(&path, &next, "one\r\ntwo\n五\n".into()).unwrap();
        assert_ne!(saved, final_doc.backup().unwrap());
        assert_eq!(fs::read_to_string(saved).unwrap(), text);
        assert_eq!(
            fs::read_to_string(final_doc.backup().unwrap()).unwrap(),
            "\u{feff}one\r\ntwo\n四\n"
        );
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "\u{feff}one\r\ntwo\n五\n"
        );
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o751
        );
        assert!(client.is_connected());
    }

    #[test]
    fn sftp_editor_refuses_binary_special_and_oversized_files() {
        let f = crate::sftp::tests::Fixture::new();
        let client = f.session();
        let path = f.0.join("remote/invalid");
        let reject = || assert!(super::load_remote(client.clone(), &path).is_err());
        for bytes in [b"abc\0def".as_slice(), b"\xff\xfd".as_slice()] {
            fs::write(&path, bytes).unwrap();
            reject();
        }
        fs::File::create(&path)
            .unwrap()
            .set_len(MAX_BYTES as u64 + 1)
            .unwrap();
        reject();
        fs::write(&path, b"read only").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o444)).unwrap();
        reject();
        fs::remove_file(&path).unwrap();
        symlink("other", &path).unwrap();
        reject();
        assert!(client.is_connected());
    }

    #[test]
    fn sftp_editor_detects_same_size_same_time_and_permission_only_changes() {
        let f = crate::sftp::tests::Fixture::new();
        let path = f.0.join("remote/document");
        fs::write(&path, "old").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        let client = f.session();
        let old = super::load_remote(client.clone(), &path).unwrap();
        let time = fs::metadata(&path).unwrap().modified().unwrap();
        fs::write(&path, "new").unwrap();
        fs::File::open(&path).unwrap().set_modified(time).unwrap();
        assert!(save(&path, &old, "mine".into()).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"new");
        let new = super::load_remote(client.clone(), &path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(save(&path, &new, "mine".into()).is_err());
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let target = f.0.join("remote/target");
        fs::rename(&path, &target).unwrap();
        symlink(&target, &path).unwrap();
        assert!(save(&path, &new, "mine".into()).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"new");
        assert_eq!(fs::read_dir(f.0.join("remote")).unwrap().count(), 2);
    }

    #[test]
    fn rejects_binary_and_oversized_input() {
        let root = Fixture::new();
        let path = root.0.join("invalid");
        for bytes in [b"abc\0def".as_slice(), b"\xff\xfd".as_slice()] {
            fs::write(&path, bytes).unwrap();
            assert!(load(&path).is_err());
        }
        fs::File::create(&path)
            .unwrap()
            .set_len(MAX_BYTES as u64 + 1)
            .unwrap();
        assert!(load(&path).is_err());
    }
}
