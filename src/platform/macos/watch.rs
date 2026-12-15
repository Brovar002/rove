//! Thin binding to the macOS FSEvents and CoreFoundation SDKs. Only a
//! private serial dispatch queue ever receives native callback buffers.
use crate::platform::watch::{Event, Observer};
use std::ffi::{CStr, CString, OsStr, c_char, c_void};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::ptr;
use std::sync::Arc;

const WATCH_ROOT: u32 = 0x04;
const FILE_EVENTS: u32 = 0x10;
const LOST: u32 = 0x01 | 0x02 | 0x04 | 0x08;
const HISTORY_DONE: u32 = 0x10;
const ROOT_CHANGED: u32 = 0x20;
const ROOT_LIFECYCLE: u32 = ROOT_CHANGED | 0x40 | 0x80 | 0x100 | 0x200 | 0x800;

fn event(path: &Path, flags: u32) -> Option<Event<'_>> {
    if flags & HISTORY_DONE != 0 {
        None
    } else if flags & LOST != 0 {
        Some(Event::Rescan)
    } else if flags & ROOT_CHANGED != 0 {
        Some(Event::RootChanged(path))
    } else if flags & ROOT_LIFECYCLE != 0 {
        Some(Event::Replaced(path))
    } else {
        Some(Event::Changed(path))
    }
}

type Ref = *mut c_void;
type ConstRef = *const c_void;

#[repr(C)]
struct Context {
    version: isize,
    info: Ref,
    retain: unsafe extern "C" fn(ConstRef) -> ConstRef,
    release: unsafe extern "C" fn(ConstRef),
    description: Option<unsafe extern "C" fn(ConstRef) -> ConstRef>,
}

#[repr(C)]
struct ArrayCallbacks {
    version: isize,
    callbacks: [ConstRef; 4],
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFTypeArrayCallBacks: ArrayCallbacks;
    fn CFStringCreateWithFileSystemRepresentation(
        allocator: ConstRef,
        bytes: *const c_char,
    ) -> ConstRef;
    fn CFArrayCreate(
        allocator: ConstRef,
        values: *const ConstRef,
        count: isize,
        callbacks: *const ArrayCallbacks,
    ) -> ConstRef;
    fn CFRelease(value: ConstRef);
}

#[link(name = "CoreServices", kind = "framework")]
unsafe extern "C" {
    fn FSEventStreamCreate(
        allocator: ConstRef,
        callback: unsafe extern "C" fn(ConstRef, Ref, usize, Ref, *const u32, *const u64),
        context: *mut Context,
        paths: ConstRef,
        since: u64,
        latency: f64,
        flags: u32,
    ) -> Ref;
    fn FSEventStreamSetDispatchQueue(stream: Ref, queue: Ref);
    fn FSEventStreamStart(stream: Ref) -> u8;
    fn FSEventStreamStop(stream: Ref);
    fn FSEventStreamInvalidate(stream: Ref);
    fn FSEventStreamRelease(stream: Ref);
}
unsafe extern "C" {
    fn dispatch_queue_create(label: *const c_char, attributes: Ref) -> Ref;
    fn dispatch_release(queue: Ref);
}

struct CF(ConstRef);
impl CF {
    fn owned(value: ConstRef) -> io::Result<Self> {
        if value.is_null() {
            Err(io::Error::other(
                crate::tr::watcher::PATH_SETUP_FAILED.get(),
            ))
        } else {
            Ok(Self(value))
        }
    }
}
impl Drop for CF {
    fn drop(&mut self) {
        unsafe {
            CFRelease(self.0);
        }
    }
}

unsafe extern "C" fn retain<T: Observer>(info: ConstRef) -> ConstRef {
    // FSEvents retains the callback once when copying Context. Further retains
    // are balanced by matching releases, including any pending delivery.
    unsafe {
        Arc::increment_strong_count(info.cast::<T>());
    }
    info
}
unsafe extern "C" fn release<T: Observer>(info: ConstRef) {
    unsafe {
        Arc::decrement_strong_count(info.cast::<T>());
    }
}

unsafe extern "C" fn receive<T: Observer>(
    _: ConstRef,
    info: Ref,
    count: usize,
    paths: Ref,
    flags: *const u32,
    _: *const u64,
) {
    if count == 0 || paths.is_null() || info.is_null() || flags.is_null() {
        return;
    }
    // No UseCFTypes flag: FSEvents supplies count borrowed, NUL-terminated
    // filesystem paths and flags valid for the duration of this callback.
    let callback = unsafe { &*info.cast::<T>() };
    let paths = unsafe { std::slice::from_raw_parts(paths.cast::<*const c_char>(), count) };
    let flags = unsafe { std::slice::from_raw_parts(flags, count) };
    callback.notify(paths.iter().zip(flags).filter_map(|(&path, &flags)| {
        if path.is_null() {
            return None;
        }
        let bytes = unsafe { CStr::from_ptr(path) }.to_bytes();
        event(Path::new(OsStr::from_bytes(bytes)), flags)
    }));
}

pub(crate) struct Stream {
    stream: Ref,
    queue: Ref,
    started: bool,
}
impl Stream {
    pub(crate) fn start<T: Observer>(observer: T) -> io::Result<Self> {
        let callback = Arc::new(observer);
        let strings = callback
            .roots()
            .iter()
            .map(|root| {
                let path = CString::new(root.as_os_str().as_bytes())?;
                CF::owned(unsafe {
                    CFStringCreateWithFileSystemRepresentation(ptr::null(), path.as_ptr())
                })
            })
            .collect::<io::Result<Vec<_>>>()?;
        let values: Vec<_> = strings.iter().map(|string| string.0).collect();
        let paths = CF::owned(unsafe {
            CFArrayCreate(
                ptr::null(),
                values.as_ptr(),
                values.len() as isize,
                &raw const kCFTypeArrayCallBacks,
            )
        })?;
        let mut context = Context {
            version: 0,
            info: Arc::as_ptr(&callback).cast_mut().cast(),
            retain: retain::<T>,
            release: release::<T>,
            description: None,
        };
        // u64::MAX denotes kFSEventStreamEventIdSinceNow, never replay the
        // volume's journal. The 100ms native latency batches file-level events.
        let queue = unsafe { dispatch_queue_create(c"dev.rove.panels".as_ptr(), ptr::null_mut()) };
        if queue.is_null() {
            return Err(io::Error::other(
                crate::tr::watcher::QUEUE_CREATION_FAILED.get(),
            ));
        }
        let stream = unsafe {
            FSEventStreamCreate(
                ptr::null(),
                receive::<T>,
                &mut context,
                paths.0,
                u64::MAX,
                0.10,
                WATCH_ROOT | FILE_EVENTS,
            )
        };
        if stream.is_null() {
            unsafe {
                dispatch_release(queue);
            }
            return Err(io::Error::other(
                crate::tr::watcher::STREAM_CREATION_FAILED.get(),
            ));
        }
        let mut subscription = Self {
            stream,
            queue,
            started: false,
        };
        // Invalidate is legal only once a stream is scheduled. Stop is legal
        // only after a successful Start.
        unsafe {
            FSEventStreamSetDispatchQueue(stream, queue);
            subscription.started = FSEventStreamStart(stream) != 0;
        }
        if !subscription.started {
            return Err(io::Error::other(
                crate::tr::watcher::SERVICE_UNAVAILABLE.get(),
            ));
        }
        Ok(subscription)
    }
}
impl Drop for Stream {
    fn drop(&mut self) {
        unsafe {
            if self.started {
                FSEventStreamStop(self.stream);
            }
            FSEventStreamInvalidate(self.stream);
            FSEventStreamRelease(self.stream);
            dispatch_release(self.queue);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_flags_are_translated_before_dispatch() {
        let path = Path::new("/demo");
        assert_eq!(event(path, HISTORY_DONE), None);
        assert_eq!(event(path, LOST | ROOT_CHANGED), Some(Event::Rescan));
        assert_eq!(event(path, ROOT_CHANGED), Some(Event::RootChanged(path)));
        for flags in [0x40, 0x80, 0x100, 0x200, 0x800] {
            assert_eq!(event(path, flags), Some(Event::Replaced(path)));
        }
        assert_eq!(event(path, 0x1000), Some(Event::Changed(path)));
    }
}
