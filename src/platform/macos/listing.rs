//! Native Darwin directory iteration. Keep a single descriptor for the whole
//! walk and decode packed data as bytes, since 64-bit fields can be unaligned.
use crate::files::{FileEntry, FileKind, classify, populate_metadata};
use std::ffi::OsStr;
use std::fs::OpenOptions;
use std::io::{self, ErrorKind::InvalidData};
use std::num::NonZeroU16;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

// Darwin's sys/attr.h, sys/stat.h and sys/vnode.h respectively. These
// constants are missing from the pinned libc bindings.
const ATTR_CMN_ERROR: u32 = 0x2000_0000;
const SF_FIRMLINK: u32 = 0x0080_0000;
const VREG: u32 = 1;
const VDIR: u32 = 2;

const REQUIRED: u32 = libc::ATTR_CMN_NAME | libc::ATTR_CMN_RETURNED_ATTRS;
const COMMON: u32 = REQUIRED
    | libc::ATTR_CMN_DEVID
    | libc::ATTR_CMN_OBJTYPE
    | libc::ATTR_CMN_MODTIME
    | libc::ATTR_CMN_ACCESSMASK
    | libc::ATTR_CMN_FLAGS
    | libc::ATTR_CMN_FILEID;
const DIRECTORY: u32 = libc::ATTR_DIR_MOUNTSTATUS | libc::ATTR_DIR_DATALENGTH;

#[repr(align(8))]
struct Buffer([u8; 64 * 1024]);

pub(crate) fn read(
    path: &Path,
    show_hidden: bool,
    extra: Option<&OsStr>,
    cancel: &AtomicBool,
) -> io::Result<Vec<FileEntry>> {
    check_cancel(cancel)?;
    let dir = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NONBLOCK)
        .open(path)?;
    let mut attrs = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: COMMON | ATTR_CMN_ERROR,
        volattr: 0,
        dirattr: DIRECTORY,
        fileattr: libc::ATTR_FILE_DATALENGTH,
        forkattr: 0,
    };
    let mut buffer = Box::new(Buffer([0; 64 * 1024]));
    let mut entries = Vec::new();
    loop {
        check_cancel(cancel)?;
        // SAFETY: dir is open for reading. Both the initialized attribute
        // request and the aligned output buffer live through the syscall.
        let count = unsafe {
            libc::getattrlistbulk(
                dir.as_raw_fd(),
                std::ptr::from_mut(&mut attrs).cast(),
                buffer.0.as_mut_ptr().cast(),
                buffer.0.len(),
                0,
            )
        };
        match count {
            -1 => return Err(io::Error::last_os_error()),
            0 => return Ok(entries),
            _ => {}
        }
        let mut batch = &buffer.0[..];
        for _ in 0..count {
            check_cancel(cancel)?;
            let length = u32::from_ne_bytes(*batch.first_chunk().ok_or(InvalidData)?) as usize;
            let (record, rest) = batch.split_at_checked(length).ok_or(InvalidData)?;
            if let Some(entry) = decode(record, path, show_hidden, extra)? {
                entries.push(entry);
            }
            batch = rest;
        }
    }
}

fn check_cancel(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Relaxed) {
        return Err(io::ErrorKind::Interrupted.into());
    }
    Ok(())
}

struct Fields<'a>(&'a [u8]);

impl Fields<'_> {
    fn take<const N: usize>(&mut self) -> io::Result<[u8; N]> {
        let (first, rest) = self.0.split_first_chunk().ok_or(InvalidData)?;
        self.0 = rest;
        Ok(*first)
    }

    fn word(&mut self) -> io::Result<u32> {
        self.take().map(u32::from_ne_bytes)
    }
}

fn decode(
    record: &[u8],
    root: &Path,
    show_hidden: bool,
    extra: Option<&OsStr>,
) -> io::Result<Option<FileEntry>> {
    let mut fields = Fields(record);
    let len = fields.word()? as usize;
    let common = fields.word()?;
    let volume = fields.word()?;
    let directory = fields.word()?;
    let file = fields.word()?;
    let fork = fields.word()?;
    if len != record.len() || common & REQUIRED != REQUIRED || volume != 0 || fork != 0 {
        return Err(InvalidData.into());
    }
    // ATTR_CMN_ERROR, if present, precedes the name reference. All other
    // requested common attributes follow the reference in bitmap order.
    let failed = common & ATTR_CMN_ERROR != 0 && fields.word()? != 0;
    let reference = fields.0;
    let offset = usize::try_from(i32::from_ne_bytes(fields.take()?)).map_err(|_| InvalidData)?;
    let name_len = fields.word()? as usize;
    if offset < size_of::<libc::attrreference_t>() {
        return Err(InvalidData.into());
    }
    let (fixed, variable) = reference.split_at_checked(offset).ok_or(InvalidData)?;
    let bytes = variable
        .get(..name_len)
        .and_then(|b| b.strip_suffix(&[0]))
        .ok_or(InvalidData)?;
    if bytes.is_empty() || bytes.contains(&0) || bytes.contains(&b'/') {
        return Err(InvalidData.into());
    }
    let name = OsStr::from_bytes(bytes);
    if matches!(bytes, b"." | b"..") || (!show_hidden && bytes[0] == b'.' && Some(name) != extra) {
        return Ok(None);
    }

    let mut path = PathBuf::with_capacity(root.as_os_str().len() + 1 + bytes.len());
    path.push(root);
    path.push(name);
    let mut item = FileEntry {
        path,
        name: name.to_string_lossy().into_owned(),
        identity: None,
        mode: None,
        kind: FileKind::Other,
        is_dir: false,
        is_symlink: false,
        size: 0,
        modified: None,
    };
    if failed
        || common & !ATTR_CMN_ERROR != COMMON
        || !metadata(
            &mut item,
            Fields(&fixed[size_of::<libc::attrreference_t>()..]),
            directory,
            file,
        )?
    {
        // This includes symlinks. As in the portable reader, keep the link's
        // identity and mode while displaying the target's size and timestamp.
        populate_metadata(&mut item);
    }
    Ok(Some(item))
}

fn metadata(
    item: &mut FileEntry,
    mut fields: Fields<'_>,
    directory: u32,
    file: u32,
) -> io::Result<bool> {
    let device = i32::from_ne_bytes(fields.take()?);
    let object_type = fields.word()?;
    let seconds = i64::from_ne_bytes(fields.take()?);
    let nanos = i64::from_ne_bytes(fields.take()?);
    let permissions = fields.word()? as u16 & !libc::S_IFMT;
    let flags = fields.word()?;
    let inode = u64::from_ne_bytes(fields.take()?);
    let kind = match object_type {
        VREG if file == libc::ATTR_FILE_DATALENGTH && directory == 0 => libc::S_IFREG,
        VDIR if directory == DIRECTORY && file == 0 => {
            // Mount points and firmlinks return the underlying directory's
            // attributes. A path-based stat resolves the mounted root.
            if fields.word()? != 0 || flags & SF_FIRMLINK != 0 {
                return Ok(false);
            }
            libc::S_IFDIR
        }
        _ => return Ok(false),
    };
    let length = i64::from_ne_bytes(fields.take()?);
    let Some(time) = timestamp(seconds, nanos) else {
        return Ok(false);
    };
    if length < 0 {
        return Ok(false);
    }
    item.identity = Some((crate::platform::fs::device_number(device), inode));
    item.mode = NonZeroU16::new(kind | permissions);
    item.is_dir = kind == libc::S_IFDIR;
    item.kind = classify(&item.path, item.is_dir);
    item.size = length as u64;
    item.modified = Some(time);
    Ok(true)
}

fn timestamp(seconds: i64, nanos: i64) -> Option<SystemTime> {
    if !(0..1_000_000_000).contains(&nanos) {
        return None;
    }
    let span = Duration::from_secs(seconds.unsigned_abs());
    let base = if seconds < 0 {
        UNIX_EPOCH.checked_sub(span)?
    } else {
        UNIX_EPOCH.checked_add(span)?
    };
    base.checked_add(Duration::from_nanos(nanos as u64))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::os::unix::net::UnixListener;

    struct Directory(PathBuf);
    impl Directory {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "rove-list-{:016x}",
                crate::platform::fs::temporary_nonce() as u64
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Directory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn native_listing_matches_individual_stats_for_files_folders_and_links() {
        let dir = Directory::new();
        let root = &dir.0;
        fs::create_dir(root.join("folder")).unwrap();
        fs::write(root.join("folder/child"), "nested").unwrap();
        let file = root.join("Лучшее фото.JPEG");
        fs::write(&file, b"ordinary bytes").unwrap();
        fs::write(file.join("..namedfork/rsrc"), b"extra bytes").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o751)).unwrap();
        fs::hard_link(&file, root.join("same-inode.txt")).unwrap();
        fs::write(root.join(".reveal"), "yes").unwrap();
        fs::write(root.join(".other"), "no").unwrap();
        symlink("folder", root.join("directory-link")).unwrap();
        symlink("same-inode.txt", root.join("regular-link")).unwrap();
        symlink("missing", root.join("broken-link")).unwrap();
        // Long custom TMPDIRs can exceed Darwin's 104-byte sun_path.
        let socket = root.join("socket");
        let _socket = (socket.as_os_str().len() < 104).then(|| UnixListener::bind(socket).unwrap());

        for (hidden, extra) in [
            (true, None),
            (false, None),
            (false, Some(OsStr::new(".reveal"))),
        ] {
            let mut actual = read(root, hidden, extra, &AtomicBool::new(false)).unwrap();
            actual.sort_unstable_by(|a, b| a.path.cmp(&b.path));
            let mut expected = Vec::new();
            for entry in fs::read_dir(root).unwrap() {
                let entry = entry.unwrap();
                let filename = entry.file_name();
                if !hidden
                    && filename.as_bytes().starts_with(b".")
                    && Some(filename.as_os_str()) != extra
                {
                    continue;
                }
                let mut item = FileEntry {
                    name: filename.to_string_lossy().into_owned(),
                    path: entry.path(),
                    mode: None,
                    identity: None,
                    is_dir: entry.file_type().unwrap().is_dir(),
                    modified: None,
                    size: 0,
                    is_symlink: false,
                    kind: FileKind::Other,
                };
                populate_metadata(&mut item);
                expected.push(item);
            }
            expected.sort_unstable_by(|a, b| a.path.cmp(&b.path));
            assert_eq!(actual, expected);
        }
    }

    #[test]
    fn across_batches_each_name_appears_exactly_once_and_cancellation_stops_reading() {
        let dir = Directory::new();
        for index in 0..1100 {
            fs::File::create_new(dir.0.join(format!("{index:04}-test.txt"))).unwrap();
        }
        let cancel = AtomicBool::new(false);
        let mut entries = read(&dir.0, true, None, &cancel).unwrap();
        entries.sort_unstable_by(|a, b| a.name.cmp(&b.name));
        assert_eq!(entries.len(), 1100);
        for (i, item) in entries.iter().enumerate() {
            assert_eq!(item.name, format!("{i:04}-test.txt"));
        }
        cancel.store(true, Ordering::Relaxed);
        assert_eq!(
            read(&dir.0, true, None, &cancel).unwrap_err().kind(),
            io::ErrorKind::Interrupted
        );
    }

    #[test]
    fn missing_fields_preserve_raw_names_and_malformed_references_fail() {
        let dir = Directory::new();
        let mut record = Vec::new();
        for value in [36, REQUIRED, 0, 0, 0, 0, 8, 2] {
            record.extend(value.to_ne_bytes());
        }
        record.extend_from_slice(&[0xff, 0, 0, 0]);
        let result = decode(&record, &dir.0, true, None).unwrap().unwrap();
        assert_eq!(result.path.file_name().unwrap().as_bytes(), &[0xff]);
        assert_eq!(result.name, "�");
        assert!(result.identity.is_none());
        for (index, value) in [
            (24, 0u32),
            (24, u32::MAX),
            (28, 0),
            (28, 99),
            (4, 0),
            (0, 0),
        ] {
            let mut corrupt = record.clone();
            corrupt[index..index + 4].copy_from_slice(&value.to_ne_bytes());
            assert!(decode(&corrupt, &dir.0, true, None).is_err());
        }
        for bytes in [b"/\0", b"\0\0", b"ab"] {
            record[32..34].copy_from_slice(bytes);
            assert!(decode(&record, &dir.0, true, None).is_err());
        }
        for end in 0..record.len() {
            assert!(decode(&record[..end], &dir.0, true, None).is_err());
        }
        assert_eq!(
            timestamp(-1, 500_000_000),
            UNIX_EPOCH.checked_sub(Duration::from_millis(500))
        );
        assert_eq!(timestamp(1, 1_000_000_000), None);
    }
}
