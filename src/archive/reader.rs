//! Narrow bindings to the system libarchive. No extraction callbacks
//! and no external programs. Only the selected container and built-in filter
//! are registered for each reader.
use super::{
    BLOCK, Format, MAX_ENTRIES, MAX_FILE, MAX_PATH, MAX_TOTAL, Member, check, check_expansion,
    invalid, safe_path,
};
use crate::platform::archive::Locale;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::fs::File;
use std::io;
use std::marker::PhantomData;
use std::os::fd::AsRawFd;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::ptr::{self, NonNull};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, UNIX_EPOCH};

type Handle = *mut c_void;

#[link(name = "archive")]
unsafe extern "C" {
    fn archive_read_new() -> Handle;
    fn archive_read_free(a: Handle) -> c_int;
    fn archive_read_support_format_zip_seekable(a: Handle) -> c_int;
    fn archive_read_support_format_tar(a: Handle) -> c_int;
    fn archive_read_support_format_7zip(a: Handle) -> c_int;
    fn archive_read_support_format_rar(a: Handle) -> c_int;
    fn archive_read_support_format_rar5(a: Handle) -> c_int;
    fn archive_read_add_passphrase(a: Handle, password: *const c_char) -> c_int;
    fn archive_read_support_filter_gzip(a: Handle) -> c_int;
    fn archive_read_support_filter_bzip2(a: Handle) -> c_int;
    fn archive_read_support_filter_xz(a: Handle) -> c_int;
    fn archive_read_set_format_option(
        a: Handle,
        module: *const c_char,
        key: *const c_char,
        value: *const c_char,
    ) -> c_int;
    fn archive_read_open_fd(a: Handle, fd: c_int, block: usize) -> c_int;
    fn archive_read_next_header(a: Handle, entry: *mut Handle) -> c_int;
    fn archive_read_data_skip(a: Handle) -> c_int;
    fn archive_read_data(a: Handle, buffer: *mut c_void, len: usize) -> isize;
    fn archive_error_string(a: Handle) -> *const c_char;
    fn archive_filter_bytes(a: Handle, filter: c_int) -> i64;
    fn archive_filter_count(a: Handle) -> c_int;
    fn archive_entry_filetype(e: Handle) -> libc::mode_t;
    fn archive_entry_perm(e: Handle) -> libc::mode_t;
    fn archive_entry_size_is_set(e: Handle) -> c_int;
    fn archive_entry_size(e: Handle) -> i64;
    fn archive_entry_mtime_is_set(e: Handle) -> c_int;
    fn archive_entry_mtime(e: Handle) -> libc::time_t;
    fn archive_entry_pathname_utf8(e: Handle) -> *const c_char;
    fn archive_entry_pathname(e: Handle) -> *const c_char;
    fn archive_entry_hardlink(e: Handle) -> *const c_char;
    fn archive_entry_symlink(e: Handle) -> *const c_char;
    fn archive_entry_is_encrypted(e: Handle) -> c_int;
    fn archive_entry_sparse_count(e: Handle) -> c_int;
}

pub(super) struct Reader<'a> {
    raw: NonNull<c_void>,
    _locale: Locale,
    _file: PhantomData<&'a File>,
    sequential: bool,
    unlocked: bool,
    pub(super) encrypted: bool,
    expected: Option<usize>,
    count: usize,
}

impl Drop for Reader<'_> {
    fn drop(&mut self) {
        // SAFETY: this reader owns the archive handle, not the borrowed fd.
        unsafe {
            archive_read_free(self.raw.as_ptr());
        }
    }
}

impl<'a> Reader<'a> {
    pub(super) fn new(file: &'a File, path: &Path, cancel: &AtomicBool) -> io::Result<Self> {
        Self::with_password(file, path, cancel, None)
    }

    pub(super) fn with_password(
        file: &'a File,
        path: &Path,
        cancel: &AtomicBool,
        password: Option<&super::Password>,
    ) -> io::Result<Self> {
        let format = Format::from_path(path);
        let zip = format == Some(Format::Zip);
        let expected = if zip {
            Some(verify_zip(file, cancel, password.is_some())?)
        } else {
            None
        };
        let locale = Locale::enter()?;
        // SAFETY: all functions use a live archive_read_new handle. The reader
        // holds the open fd's borrow. Format option strings are static C strings.
        unsafe {
            let raw = NonNull::new(archive_read_new())
                .ok_or_else(|| io::Error::other(crate::tr::archive::OPEN_FAILED.get()))?;
            let mut reader = Self {
                raw,
                _locale: locale,
                _file: PhantomData,
                sequential: false,
                encrypted: false,
                unlocked: password.is_some(),
                expected,
                count: 0,
            };
            let a = raw.as_ptr();
            if let Some(key) = password {
                reader.ok(archive_read_add_passphrase(a, key.0.as_ptr().cast()))?;
            }
            if zip {
                if expected == Some(0) {
                    return Ok(reader);
                }
                reader.ok(archive_read_support_format_zip_seekable(a))?;
                // Show AppleDouble records as ordinary entries. Don't read resource
                // fork bodies or merge their metadata while indexing a ZIP.
                reader.ok(archive_read_set_format_option(
                    a,
                    c"zip".as_ptr(),
                    c"mac-ext".as_ptr(),
                    ptr::null(),
                ))?;
            } else if let Some(format) = format {
                reader.ok(archive_read_support_format_tar(a))?;
                let filter = match format {
                    Format::TarGz => archive_read_support_filter_gzip(a),
                    Format::TarXz => archive_read_support_filter_xz(a),
                    Format::TarBz2 => archive_read_support_filter_bzip2(a),
                    Format::Tar | Format::Zip => 0,
                };
                // ARCHIVE_WARN here can mean fallback to a subprocess. Fail closed.
                reader.ok(filter)?;
            } else if super::extension(path, "7z") {
                reader.ok(archive_read_support_format_7zip(a))?;
            } else if super::extension(path, "rar") {
                reader.ok(archive_read_support_format_rar(a))?;
                reader.ok(archive_read_support_format_rar5(a))?;
            } else {
                return Err(invalid(crate::tr::archive::UNSUPPORTED_FORMAT.get()));
            }
            reader.ok(archive_read_open_fd(a, file.as_raw_fd(), BLOCK))?;
            let filters = archive_filter_count(a);
            if filters > 2 {
                return Err(invalid(crate::tr::archive::COMPRESSION_DEPTH_LIMIT.get()));
            }
            reader.sequential = filters > 1;
            Ok(reader)
        }
    }

    fn ok(&self, status: c_int) -> io::Result<()> {
        if status == 0 {
            return Ok(());
        }
        // SAFETY: libarchive's error message is valid until the next API call.
        let message = unsafe {
            let error = archive_error_string(self.raw.as_ptr());
            if error.is_null() {
                crate::tr::archive::INVALID_FORMAT.get().into()
            } else {
                CStr::from_ptr(error)
                    .to_string_lossy()
                    .chars()
                    .take(240)
                    .collect::<String>()
            }
        };
        let lower = message.to_ascii_lowercase();
        if ["encrypt", "passphrase", "password"]
            .iter()
            .any(|key| lower.contains(key))
        {
            return Err(super::password_required(self.unlocked));
        }
        Err(invalid(crate::tr::archive::read_failed(&message)))
    }

    pub(super) fn next(&mut self, cancel: &AtomicBool) -> io::Result<Option<(PathBuf, Member)>> {
        check(cancel)?;
        if self.expected == Some(0) {
            return Ok(None);
        }
        let a = self.raw.as_ptr();
        let mut entry = ptr::null_mut();
        // SAFETY: next_header fills the temporary entry pointer valid up to the
        // next call. Copy its metadata and UTF-8 bytes before returning.
        unsafe {
            let result = archive_read_next_header(a, &mut entry);
            if self.sequential
                && archive_filter_bytes(a, 0) > (MAX_TOTAL + 128 * 1024 * 1024) as i64
            {
                return Err(invalid(crate::tr::archive::SIZE_LIMIT.get()));
            }
            if result == 1 {
                if self.expected.is_some_and(|count| self.count != count) {
                    return Err(invalid(crate::tr::archive::ZIP_COUNT_MISMATCH.get()));
                }
                return Ok(None);
            }
            self.ok(result)?;
            self.count += 1;
            if entry.is_null() || self.count > MAX_ENTRIES {
                return Err(invalid(crate::tr::archive::ENTRY_COUNT_LIMIT.get()));
            }
            self.encrypted = archive_entry_is_encrypted(entry) != 0;
            if self.encrypted && !self.unlocked {
                return Err(super::password_required(false));
            }
            let kind = archive_entry_filetype(entry);
            if !matches!(kind, libc::S_IFDIR | libc::S_IFREG)
                || !archive_entry_hardlink(entry).is_null()
                || !archive_entry_symlink(entry).is_null()
                || archive_entry_sparse_count(entry) != 0
            {
                return Err(invalid(crate::tr::archive::UNSUPPORTED_ENTRY_TYPE.get()));
            }
            let directory = kind == libc::S_IFDIR;
            let raw = archive_entry_pathname_utf8(entry);
            let raw = if raw.is_null() {
                archive_entry_pathname(entry)
            } else {
                raw
            };
            if raw.is_null() {
                return Err(invalid(crate::tr::archive::ENTRY_NAME_READ_FAILED.get()));
            }
            let name = CStr::from_ptr(raw)
                .to_str()
                .map_err(|_| invalid(crate::tr::archive::ENTRY_NAME_ENCODING.get()))?;
            let path = safe_path(name, directory)?;
            let size = archive_entry_size(entry);
            if (!directory && archive_entry_size_is_set(entry) == 0)
                || size < 0
                || (directory && size != 0)
            {
                return Err(invalid(crate::tr::archive::INVALID_ENTRY_SIZE.get()));
            }
            let modified = if archive_entry_mtime_is_set(entry) != 0 {
                let timestamp = archive_entry_mtime(entry);
                let delta = Duration::from_secs(timestamp.unsigned_abs());
                if timestamp < 0 {
                    UNIX_EPOCH.checked_sub(delta)
                } else {
                    UNIX_EPOCH.checked_add(delta)
                }
            } else {
                None
            };
            Ok(Some((
                path,
                Member {
                    directory,
                    size: size as u64,
                    modified,
                    executable: archive_entry_perm(entry) & 0o100 != 0,
                    explicit: true,
                },
            )))
        }
    }

    pub(super) fn skip(&mut self, cancel: &AtomicBool, buffer: &mut [u8]) -> io::Result<()> {
        if self.sequential {
            // Compressed tar must decompress through every preceding member.
            // Check for cancellation between chunks without retaining any body.
            loop {
                check(cancel)?;
                if self.read(buffer)? == 0 {
                    return Ok(());
                }
            }
        }
        // SAFETY: called after an accepted header on a live handle. ZIP and
        // uncompressed tar can seek over bodies without inflating them.
        self.ok(unsafe { archive_read_data_skip(self.raw.as_ptr()) })
    }

    pub(super) fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        // SAFETY: the caller supplies a writable, non-aliased slice.
        let count = unsafe {
            archive_read_data(self.raw.as_ptr(), buffer.as_mut_ptr().cast(), buffer.len())
        };
        if count < 0 {
            self.ok(-1)?;
        }
        Ok(count as usize)
    }
}

fn le16(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(bytes[at..at + 2].try_into().unwrap())
}
fn le32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}

// Bound central-directory allocation before libarchive opens a seekable ZIP.
// Check raw names here too, before a NUL could be truncated by C-string APIs.
fn verify_zip(file: &File, cancel: &AtomicBool, unlocked: bool) -> io::Result<usize> {
    let len = file.metadata()?.len();
    let mut tail = vec![0; len.min(65535 + 22) as usize];
    let tail_offset = len - tail.len() as u64;
    file.read_exact_at(&mut tail, tail_offset)?;
    let invalid_zip = || invalid(crate::tr::archive::INVALID_ZIP_DIRECTORY.get());
    let end = tail
        .windows(22)
        .enumerate()
        .rev()
        .find(|(i, bytes)| {
            bytes.starts_with(b"PK\x05\x06") && i + 22 + le16(bytes, 20) as usize == tail.len()
        })
        .map(|(i, _)| i)
        .ok_or_else(invalid_zip)?;
    let eocd = &tail[end..];
    let records = le16(eocd, 10) as usize;
    let size = le32(eocd, 12) as usize;
    let offset = le32(eocd, 16) as u64;
    if le32(eocd, 4) != 0
        || le16(eocd, 8) as usize != records
        || records > MAX_ENTRIES
        || (records == 0 && offset != 0)
        || size > 32 * 1024 * 1024
        || offset + size as u64 != len - eocd.len() as u64
    {
        return Err(invalid_zip());
    }
    let mut directory = vec![0; size];
    file.read_exact_at(&mut directory, offset)?;
    let mut bytes = directory.as_slice();
    let mut local = [0; 30 + MAX_PATH];
    for _ in 0..records {
        check(cancel)?;
        if bytes.len() < 46 || !bytes.starts_with(b"PK\x01\x02") {
            return Err(invalid_zip());
        }
        let packed = le32(bytes, 20) as u64;
        let unpacked = le32(bytes, 24) as u64;
        if unpacked > MAX_FILE {
            return Err(invalid(crate::tr::archive::ENTRY_SIZE_LIMIT.get()));
        }
        check_expansion(unpacked, packed)?;
        if le16(bytes, 8) & 1 != 0 && !unlocked {
            return Err(super::password_required(false));
        }
        let mode = (le32(bytes, 38) >> 16) as libc::mode_t & libc::S_IFMT;
        if !matches!(mode, 0 | libc::S_IFDIR | libc::S_IFREG) {
            return Err(invalid(crate::tr::archive::UNSUPPORTED_ZIP_ENTRY.get()));
        }
        let name_end = 46 + le16(bytes, 28) as usize;
        let name = bytes.get(46..name_end).ok_or_else(invalid_zip)?;
        let name = std::str::from_utf8(name)
            .map_err(|_| invalid(crate::tr::archive::ZIP_NAME_ENCODING.get()))?;
        safe_path(name, name.ends_with('/'))?;
        // A ZIP stores the name twice. Reject divergent local headers before
        // extraction, including embedded NULs not exposed by libarchive.
        let start = u64::from(le32(bytes, 42));
        let local = &mut local[..30 + name.len()];
        file.read_exact_at(local, start)?;
        if !local.starts_with(b"PK\x03\x04")
            || le16(local, 26) as usize != name.len()
            || &local[30..] != name.as_bytes()
            || (le16(local, 6) ^ le16(bytes, 8)) & 1 != 0
            || start + local.len() as u64 + u64::from(le16(local, 28)) + packed > offset
        {
            return Err(invalid_zip());
        }
        let next = name_end + le16(bytes, 30) as usize + le16(bytes, 32) as usize;
        bytes = bytes.get(next..).ok_or_else(invalid_zip)?;
    }
    if !bytes.is_empty() {
        return Err(invalid_zip());
    }
    Ok(records)
}
