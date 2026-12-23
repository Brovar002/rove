//! Atomic publication and descriptor-based copies. There is deliberately no
//! "check then rename" fallback. Callers rely on failure leaving both items intact.
use super::backend;
use std::ffi::{CStr, CString};
use std::fs::File;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

pub(crate) use backend::fs::{
    archive_key, birth_time, case_sensitive, copy_file, normalized_name, temporary_nonce,
};
mod at;
mod directory;
pub(crate) use at::{
    lookup_at, mkdir_at, open_at, read_link_at, replace_at, stat_at, symlink_at, unlink_at,
};
#[cfg(test)]
mod tests;
#[cfg(target_os = "linux")]
pub(crate) use directory::for_each_entry;
pub(crate) use directory::for_each_name;

// Match std::os::unix::fs::MetadataExt for descriptor-relative stat results.
// Darwin uses a signed dev_t and a narrower mode_t than Linux.
pub(crate) fn device_number(device: libc::dev_t) -> u64 {
    #[cfg(target_os = "macos")]
    {
        device as u64
    }
    #[cfg(target_os = "linux")]
    {
        device
    }
}

pub(crate) fn mode_bits(mode: libc::mode_t) -> u32 {
    #[cfg(target_os = "macos")]
    {
        u32::from(mode)
    }
    #[cfg(target_os = "linux")]
    {
        mode
    }
}

/// The caller selects the copy policy. An editor writes new contents and
/// timestamps, whereas snapshots must preserve existing data and metadata.
#[derive(Clone, Copy)]
pub(crate) enum CopyMode {
    ContentsAndMetadata,
    Metadata,
    AttributesAndAcl,
}

#[derive(Clone, Copy)]
pub(crate) enum Rename {
    /// Fail if another process claimed the destination.
    Exclusive,
    /// Swap two existing entries in one operation, retaining the previous one.
    Exchange,
}

pub(crate) fn c_path(path: &Path) -> io::Result<CString> {
    CString::new(path.as_os_str().as_bytes()).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            crate::tr::operations::NULL_BYTE_IN_PATH.get(),
        )
    })
}

pub(crate) fn rename_exclusive(from: &Path, to: &Path) -> io::Result<()> {
    backend::fs::rename(None, &c_path(from)?, None, &c_path(to)?, Rename::Exclusive)
}

pub(crate) fn exchange(first: &Path, second: &Path) -> io::Result<()> {
    backend::fs::rename(
        None,
        &c_path(first)?,
        None,
        &c_path(second)?,
        Rename::Exchange,
    )
}

/// Keep both directory descriptors pinned through the operation. Neither
/// absolute paths nor traversal may override a caller's selected directories.
pub(crate) fn rename_at(
    from: &File,
    old: &CStr,
    to: &File,
    new: &CStr,
    mode: Rename,
) -> io::Result<()> {
    at::validate(old)?;
    at::validate(new)?;
    backend::fs::rename(Some(from), old, Some(to), new, mode)
}
