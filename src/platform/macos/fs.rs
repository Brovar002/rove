use crate::platform::fs::{CopyMode, Rename};
use objc2_foundation::NSString;
use std::ffi::CStr;
use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;

pub(in crate::platform) fn rename(
    from: Option<&File>,
    old: &CStr,
    to: Option<&File>,
    new: &CStr,
    mode: Rename,
) -> io::Result<()> {
    let flags = match mode {
        Rename::Exclusive => libc::RENAME_EXCL,
        Rename::Exchange => libc::RENAME_SWAP,
    };
    // SAFETY: existing descriptors and both NUL-terminated paths stay alive
    // through this call. AT_FDCWD is used only for the path-based interface.
    let result = unsafe {
        libc::renameatx_np(
            from.map_or(libc::AT_FDCWD, AsRawFd::as_raw_fd),
            old.as_ptr(),
            to.map_or(libc::AT_FDCWD, AsRawFd::as_raw_fd),
            new.as_ptr(),
            flags,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

pub(crate) fn copy_file(from: &File, to: &File, mode: CopyMode) -> io::Result<()> {
    let flags = match mode {
        CopyMode::ContentsAndMetadata => libc::COPYFILE_DATA | libc::COPYFILE_METADATA,
        CopyMode::Metadata => libc::COPYFILE_METADATA,
        CopyMode::AttributesAndAcl => libc::COPYFILE_XATTR | libc::COPYFILE_ACL,
    };
    // SAFETY: both files stay open during the synchronous copy. No callback
    // or caller-managed state is needed for these descriptor-based copies.
    let result = unsafe {
        libc::fcopyfile(
            from.as_raw_fd(),
            to.as_raw_fd(),
            std::ptr::null_mut(),
            flags,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

pub(crate) fn birth_time(
    _parent: &File,
    _name: &CStr,
    stat: &libc::stat,
) -> io::Result<(i64, i64)> {
    Ok((stat.st_birthtime, stat.st_birthtime_nsec))
}

pub(crate) fn case_sensitive(directory: &File) -> bool {
    // SAFETY: the directory is open. Unknown volumes use conservative matching.
    unsafe { libc::fpathconf(directory.as_raw_fd(), libc::_PC_CASE_SENSITIVE) == 1 }
}

pub(crate) fn normalized_name(name: &str) -> String {
    if name.is_ascii() {
        name.to_owned()
    } else {
        NSString::from_str(name)
            .decomposedStringWithCanonicalMapping()
            .to_string()
    }
}

/// Reserve case and canonical aliases even on a case-sensitive source volume.
pub(crate) fn archive_key(name: &str) -> String {
    if name.is_ascii() {
        return name.to_ascii_lowercase();
    }
    NSString::from_str(name)
        .decomposedStringWithCanonicalMapping()
        .uppercaseString()
        .lowercaseString()
        .to_string()
}

pub(crate) fn temporary_nonce() -> u128 {
    let mut nonce = 0_u128;
    // SAFETY: the buffer is a writable 16-byte integer.
    unsafe { libc::arc4random_buf((&mut nonce as *mut u128).cast(), 16) };
    nonce
}

pub(in crate::platform) fn clear_errno() {
    // SAFETY: Darwin's errno pointer belongs to the calling thread.
    unsafe { *libc::__error() = 0 };
}

pub(in crate::platform) fn set_symlink_mode(
    parent: &File,
    name: &CStr,
    mode: libc::mode_t,
) -> io::Result<()> {
    // SAFETY: the name is a validated component. Apply permissions to the
    // link itself without traversing it, even for an external target.
    if unsafe {
        libc::fchmodat(
            parent.as_raw_fd(),
            name.as_ptr(),
            mode,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
