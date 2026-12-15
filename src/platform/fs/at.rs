//! Single-component Unix operations relative to a held directory.
//! Callers decide which item they own and when it is safe to remove it.
use std::ffi::CStr;
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd};

pub(super) fn validate(name: &CStr) -> io::Result<()> {
    let bytes = name.to_bytes();
    if matches!(bytes, b"" | b"." | b"..") || bytes.contains(&b'/') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            crate::tr::operations::INVALID_ITEM_NAME.get(),
        ));
    }
    Ok(())
}

fn checked(result: libc::c_int) -> io::Result<()> {
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Reject symlinks and avoid blocking on a FIFO substituted for a file.
pub(crate) fn open_at(parent: &File, name: &CStr, flags: i32, mode: u32) -> io::Result<File> {
    validate(name)?;
    let flags = flags | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK;
    // SAFETY: parent and name stay live. The variadic mode is a promoted integer.
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            flags,
            mode as libc::c_uint,
        )
    };
    checked(fd)?;
    // SAFETY: successful openat returns a newly owned descriptor.
    Ok(unsafe { File::from_raw_fd(fd) })
}

pub(crate) fn mkdir_at(parent: &File, name: &CStr, mode: libc::mode_t) -> io::Result<()> {
    validate(name)?;
    // SAFETY: the name is a single NUL-terminated component under a live parent.
    checked(unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), mode) })
}

pub(crate) fn stat_at(parent: &File, name: &CStr) -> io::Result<libc::stat> {
    // Bulk rename asks for the identity of the pinned directory itself.
    if name != c"." {
        validate(name)?;
    }
    let mut stat = std::mem::MaybeUninit::uninit();
    // SAFETY: the buffers live through fstatat. Never follow the final link.
    checked(unsafe {
        libc::fstatat(
            parent.as_raw_fd(),
            name.as_ptr(),
            stat.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    })?;
    // SAFETY: fstatat filled the structure on success.
    Ok(unsafe { stat.assume_init() })
}

/// A dangling symlink occupies the name. An access error is never a miss.
pub(crate) fn lookup_at(parent: &File, name: &CStr) -> io::Result<Option<libc::stat>> {
    match stat_at(parent, name) {
        Ok(st) => Ok(Some(st)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Non-recursive. A directory containing recovery files must stay in place.
pub(crate) fn unlink_at(parent: &File, name: &CStr, directory: bool) -> io::Result<()> {
    validate(name)?;
    let flags = if directory { libc::AT_REMOVEDIR } else { 0 };
    // SAFETY: the parent and validated name remain live through unlinkat.
    checked(unsafe { libc::unlinkat(parent.as_raw_fd(), name.as_ptr(), flags) })
}

pub(crate) fn read_link_at(parent: &File, name: &CStr, buffer: &mut [u8]) -> io::Result<usize> {
    validate(name)?;
    // SAFETY: readlinkat writes at most buffer.len() bytes to the supplied slice.
    let count = unsafe {
        libc::readlinkat(
            parent.as_raw_fd(),
            name.as_ptr(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
        )
    };
    usize::try_from(count).map_err(|_| io::Error::last_os_error())
}

/// Reproduce the link itself when snapshotting. Its target is opaque data.
pub(crate) fn symlink_at(
    parent: &File,
    name: &CStr,
    target: &CStr,
    mode: libc::mode_t,
) -> io::Result<()> {
    validate(name)?;
    // SAFETY: both C strings and the parent remain live through symlinkat.
    checked(unsafe { libc::symlinkat(target.as_ptr(), parent.as_raw_fd(), name.as_ptr()) })?;
    crate::platform::backend::fs::set_symlink_mode(parent, name, mode)
}

/// Intentional replacement of a private record inside one directory.
/// Publishing user files uses rename_at with an explicit preservation policy.
pub(crate) fn replace_at(parent: &File, old: &CStr, new: &CStr) -> io::Result<()> {
    validate(old)?;
    validate(new)?;
    let fd = parent.as_raw_fd();
    // SAFETY: both validated names are relative to the same live directory.
    checked(unsafe { libc::renameat(fd, old.as_ptr(), fd, new.as_ptr()) })
}
