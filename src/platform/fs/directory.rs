//! Directory enumeration relative to a pinned handle, shared by agent
//! snapshots and SFTP uploads. The caller owns ordering, limits and cancellation.
use crate::platform::backend;
use std::ffi::{CStr, OsStr};
use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::ptr::NonNull;

struct Stream(NonNull<libc::DIR>);

impl Drop for Stream {
    fn drop(&mut self) {
        // SAFETY: fdopendir took ownership of the new descriptor exactly once.
        unsafe {
            libc::closedir(self.0.as_ptr());
        }
    }
}

pub(crate) fn for_each_name(
    directory: &File,
    mut visit: impl FnMut(&OsStr) -> io::Result<()>,
) -> io::Result<()> {
    for_each_entry(directory, |name, _| visit(name))
}

pub(crate) fn for_each_entry(
    directory: &File,
    mut visit: impl FnMut(&OsStr, bool) -> io::Result<()>,
) -> io::Result<()> {
    // Reopen "." instead of duplicating the descriptor. A duplicate would share
    // its stream offset and could make the next scan look empty.
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW;
    // SAFETY: the pinned directory and literal name are valid through openat.
    let fd = unsafe { libc::openat(directory.as_raw_fd(), c".".as_ptr(), flags) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: on success the stream owns the fresh directory fd.
    let Some(stream) = NonNull::new(unsafe { libc::fdopendir(fd) }) else {
        let error = io::Error::last_os_error();
        // SAFETY: on failure ownership stays with the caller.
        unsafe {
            libc::close(fd);
        }
        return Err(error);
    };
    let stream = Stream(stream);
    loop {
        backend::fs::clear_errno();
        // SAFETY: the stream is live and no other thread can advance it.
        let entry = unsafe { libc::readdir(stream.0.as_ptr()) };
        if entry.is_null() {
            let error = io::Error::last_os_error();
            return if error.raw_os_error() == Some(0) {
                Ok(())
            } else {
                Err(error)
            };
        }
        // SAFETY: the NUL-terminated name is borrowed only until the next read.
        let bytes = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) }.to_bytes();
        if !matches!(bytes, b"." | b"..") {
            // SAFETY: the stream cannot advance before the visitor returns.
            let is_dir = unsafe { (*entry).d_type == libc::DT_DIR };
            visit(OsStr::from_bytes(bytes), is_dir)?;
        }
    }
}
