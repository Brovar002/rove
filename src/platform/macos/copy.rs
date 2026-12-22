//! Single-entry macOS copy operations. The caller owns traversal, staging,
//! publication and rollback. Progress is an absolute byte count for one file.
use crate::platform::fs::c_path;
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Copy)]
pub(crate) enum Mode {
    /// Copy a file or symlink exclusively, preserving its metadata.
    NewEntry,
    /// Apply attributes to a directory after its children have been copied.
    DirectoryMetadata,
}

// Keep link cleanup on the link itself. This Darwin API was only exposed
// in the Rust libc bindings after the version required by GPUI on Linux.
unsafe extern "C" {
    fn lchflags(path: *const libc::c_char, flags: libc::c_uint) -> libc::c_int;
}

/// Clear copied immutable flags on an owned staging item before cleanup.
/// lchflags acts on a symlink itself, keeping its target untouched.
pub(crate) fn prepare_for_removal(path: &Path) {
    if let Ok(path) = c_path(path) {
        // SAFETY: the C string outlives the synchronous call.
        unsafe { lchflags(path.as_ptr(), 0) };
    }
}

struct Progress<'a> {
    cancelled: &'a AtomicBool,
    report: &'a mut dyn FnMut(u64),
    error: Option<io::Error>,
    panic: Option<Box<dyn std::any::Any + Send>>,
}

unsafe extern "C" fn copy_progress(
    what: libc::c_int,
    stage: libc::c_int,
    state: libc::copyfile_state_t,
    _: *const libc::c_char,
    _: *const libc::c_char,
    context: *mut libc::c_void,
) -> libc::c_int {
    // SAFETY: copyfile calls this synchronously with the unique Progress
    // pointer installed by run(). No other thread accesses this state.
    let progress = unsafe { &mut *context.cast::<Progress<'_>>() };
    if stage == libc::COPYFILE_ERR {
        progress.error = Some(io::Error::last_os_error());
        return libc::COPYFILE_QUIT;
    }
    if progress.panic.is_some() || progress.cancelled.load(Ordering::Acquire) {
        return libc::COPYFILE_QUIT;
    }
    if what == libc::COPYFILE_COPY_DATA && stage == libc::COPYFILE_PROGRESS {
        let mut copied: libc::off_t = 0;
        // SAFETY: the live state supplies COPYFILE_STATE_COPIED as off_t.
        let result = unsafe {
            libc::copyfile_state_get(
                state,
                libc::COPYFILE_STATE_COPIED as u32,
                (&mut copied as *mut libc::off_t).cast(),
            )
        };
        // A reporter failure must never unwind across Apple's callback.
        if result == 0
            && let Err(payload) = catch_unwind(AssertUnwindSafe(|| {
                (progress.report)(copied.max(0) as u64);
            }))
        {
            progress.panic = Some(payload);
            return libc::COPYFILE_QUIT;
        }
    }
    libc::COPYFILE_CONTINUE
}

struct CopyState(libc::copyfile_state_t);

impl Drop for CopyState {
    fn drop(&mut self) {
        // SAFETY: a CopyState always owns one non-null allocation.
        unsafe { libc::copyfile_state_free(self.0) };
    }
}

pub(crate) fn run(
    from: &Path,
    to: &Path,
    mode: Mode,
    cancelled: &AtomicBool,
    mut report: impl FnMut(u64),
) -> io::Result<()> {
    let from = c_path(from)?;
    let to = c_path(to)?;
    let mut progress = Progress {
        cancelled,
        report: &mut report,
        error: None,
        panic: None,
    };
    // SAFETY: no preconditions. Check for null before taking ownership.
    let allocated = unsafe { libc::copyfile_state_alloc() };
    if allocated.is_null() {
        return Err(io::Error::other(
            crate::tr::operations::COPY_INIT_FAILED.get(),
        ));
    }
    let state = CopyState(allocated);
    // macOS copyfile.h defines this selector, but libc does not expose it.
    const PRESERVE_SUID: u32 = 16;
    let preserve_mode: u32 = 1;
    let block_size: u32 = 1024 * 1024;
    // SAFETY: the callback matches copyfile_callback_t. The state and
    // context remain on this stack for the entire synchronous copy.
    let settings = unsafe {
        [
            libc::copyfile_state_set(
                state.0,
                libc::COPYFILE_STATE_STATUS_CB as u32,
                copy_progress as *const () as *const libc::c_void,
            ),
            libc::copyfile_state_set(
                state.0,
                libc::COPYFILE_STATE_STATUS_CTX as u32,
                (&mut progress as *mut Progress<'_>).cast(),
            ),
            libc::copyfile_state_set(
                state.0,
                PRESERVE_SUID,
                (&preserve_mode as *const u32).cast(),
            ),
            libc::copyfile_state_set(
                state.0,
                libc::COPYFILE_STATE_BSIZE as u32,
                (&block_size as *const u32).cast(),
            ),
        ]
    };
    if settings.iter().any(|result| *result < 0) {
        return Err(io::Error::last_os_error());
    }
    let mut flags = libc::COPYFILE_METADATA | libc::COPYFILE_NOFOLLOW;
    if matches!(mode, Mode::NewEntry) {
        flags |= libc::COPYFILE_DATA | libc::COPYFILE_EXCL;
    }
    // SAFETY: both paths are NUL-terminated and the state is valid until return.
    let result = unsafe { libc::copyfile(from.as_ptr(), to.as_ptr(), state.0, flags) };
    let error = io::Error::last_os_error();
    drop(state);
    if let Some(payload) = progress.panic {
        resume_unwind(payload);
    }
    if result < 0 {
        Err(progress.error.unwrap_or(error))
    } else {
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    const ATTRIBUTE: &std::ffi::CStr = c"com.rove.test";
    const VALUE: &[u8] = b"preserved";

    /// The tree-copy integration test uses ordinary files in a private fixture.
    pub(crate) fn set_attribute(path: &Path) {
        let file = c_path(path).unwrap();
        // SAFETY: all strings and the byte slice outlive setxattr.
        let result = unsafe {
            libc::setxattr(
                file.as_ptr(),
                ATTRIBUTE.as_ptr(),
                VALUE.as_ptr().cast(),
                VALUE.len(),
                0,
                0,
            )
        };
        assert_eq!(result, 0);
    }

    pub(crate) fn assert_attribute(path: &Path) {
        let file = c_path(path).unwrap();
        let mut bytes = [0_u8; VALUE.len()];
        // SAFETY: bytes is a writable buffer of the supplied length.
        let count = unsafe {
            libc::getxattr(
                file.as_ptr(),
                ATTRIBUTE.as_ptr(),
                bytes.as_mut_ptr().cast(),
                bytes.len(),
                0,
                0,
            )
        };
        assert_eq!(count, VALUE.len() as isize);
        assert_eq!(bytes, VALUE);
    }

    #[test]
    fn cancelled_callback_quits_before_reading_progress() {
        let mut progress = Progress {
            cancelled: &AtomicBool::new(true),
            report: &mut |_| panic!("unexpected progress"),
            error: None,
            panic: None,
        };
        // SAFETY: check the returned state before use.
        let state = unsafe { libc::copyfile_state_alloc() };
        assert!(!state.is_null());
        let state = CopyState(state);
        // SAFETY: identical state and context ABI to run().
        let callback = unsafe {
            copy_progress(
                libc::COPYFILE_COPY_DATA,
                libc::COPYFILE_PROGRESS,
                state.0,
                std::ptr::null(),
                std::ptr::null(),
                (&mut progress as *mut Progress<'_>).cast(),
            )
        };
        assert_eq!(callback, libc::COPYFILE_QUIT);
        assert!(progress.error.is_none());
        assert!(progress.panic.is_none());
    }
}
