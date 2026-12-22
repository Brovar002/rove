//! Observe visible folders and the names of their ancestors. Watching only
//! the leaf inode loses the subscription when a path is renamed or replaced.
use crate::platform::fs::c_path;
use crate::platform::watch::{Event, Observer};
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Read};
use std::net::Shutdown;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::thread::{self, JoinHandle};

type Watches = HashMap<i32, Vec<PathBuf>>;
const CONTENT: u32 = libc::IN_ATTRIB | libc::IN_MODIFY | libc::IN_CLOSE_WRITE;
const NAMES: u32 = libc::IN_CREATE | libc::IN_DELETE | libc::IN_MOVED_FROM | libc::IN_MOVED_TO;
const SELF: u32 = libc::IN_MOVE_SELF | libc::IN_DELETE_SELF;

pub(crate) struct Stream {
    stop: UnixStream,
    worker: Option<JoinHandle<()>>,
}

impl Stream {
    pub(crate) fn start<T: Observer>(observer: T) -> io::Result<Self> {
        // SAFETY: inotify_init1 has no pointer arguments and returns a fresh descriptor.
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the File is the sole owner of the valid inotify descriptor.
        let input = unsafe { File::from_raw_fd(fd) };
        let watches = subscribe(&input, observer.roots())?;
        let (stop, wake) = UnixStream::pair()?;
        let worker = thread::Builder::new()
            .name("rove-inotify".into())
            .spawn(move || {
                if listen(input, wake, watches, &observer).is_err() {
                    observer.notify(std::iter::once(Event::Rescan));
                }
            })?;
        Ok(Self {
            stop,
            worker: Some(worker),
        })
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        // Wake poll even in a completely idle directory. Closing the inotify
        // fd from a different thread wouldn't reliably interrupt it.
        let _ = self.stop.shutdown(Shutdown::Both);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn subscribe(input: &File, roots: &[PathBuf]) -> io::Result<Watches> {
    let mut watches = Watches::new();
    let mut active = HashSet::new();
    for root in roots {
        let ancestors: Vec<_> = root.ancestors().collect();
        let mut covered = false;
        for path in ancestors.into_iter().rev() {
            if active.contains(path) {
                covered = true;
                continue;
            }
            let name = c_path(path)?;
            let mut mask =
                NAMES | SELF | libc::IN_ONLYDIR | libc::IN_DONT_FOLLOW | libc::IN_MASK_ADD;
            if roots.iter().any(|root| root == path) {
                mask |= CONTENT;
            }
            // SAFETY: name is a live NUL-terminated path, input is an inotify fd.
            let wd = unsafe { libc::inotify_add_watch(input.as_raw_fd(), name.as_ptr(), mask) };
            if wd < 0 {
                let error = io::Error::last_os_error();
                match error.kind() {
                    io::ErrorKind::NotFound
                    | io::ErrorKind::NotADirectory
                    | io::ErrorKind::PermissionDenied => continue,
                    _ => return Err(error),
                }
            }
            // Bind mounts can expose the same inode through different names.
            active.insert(path);
            watches.entry(wd).or_default().push(path.to_owned());
            covered = true;
        }
        if !covered {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
    }
    Ok(watches)
}

fn listen(
    mut input: File,
    wake: UnixStream,
    watches: Watches,
    observer: &impl Observer,
) -> io::Result<()> {
    let pollfd = |fd| libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    let mut fds = [pollfd(input.as_raw_fd()), pollfd(wake.as_raw_fd())];
    let mut buffer = [0u8; 16 * 1024];
    loop {
        // SAFETY: both descriptors and the complete pollfd array outlive poll.
        if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, -1) } < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        if fds[1].revents != 0 {
            return Ok(());
        }
        if fds[0].revents & libc::POLLIN == 0 {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        match input.read(&mut buffer) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => dispatch(&buffer[..n], &watches, observer),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                ) => {}
            Err(error) => return Err(error),
        }
    }
}

fn dispatch(mut bytes: &[u8], watches: &Watches, observer: &impl Observer) {
    // At most two roots are visible. Collapse a whole kernel read to a single
    // notification for each one, even during a large copy or checkout.
    let mut changed = 0u8;
    let mut replaced = 0u8;
    let mut moved = 0u8;
    let roots = observer.roots();
    while !bytes.is_empty() {
        let Some((header, tail)) = bytes.split_at_checked(size_of::<libc::inotify_event>()) else {
            return observer.notify(std::iter::once(Event::Rescan));
        };
        // SAFETY: header has exactly the size of an inotify_event, whose fields
        // are integers. The start of a byte slice need not be suitably aligned.
        let event = unsafe {
            header
                .as_ptr()
                .cast::<libc::inotify_event>()
                .read_unaligned()
        };
        let Some((padded, rest)) = tail.split_at_checked(event.len as usize) else {
            return observer.notify(std::iter::once(Event::Rescan));
        };
        bytes = rest;
        if event.mask & libc::IN_Q_OVERFLOW != 0 {
            return observer.notify(std::iter::once(Event::Rescan));
        }
        let Some(paths) = watches.get(&event.wd) else {
            continue;
        };
        let name = OsStr::from_bytes(padded.split(|&byte| byte == 0).next().unwrap_or_default());
        for path in paths {
            for (index, root) in roots.iter().enumerate() {
                let bit = 1 << index;
                if root == path {
                    if event.mask & (SELF | libc::IN_IGNORED | libc::IN_UNMOUNT) != 0 {
                        replaced |= bit;
                    } else {
                        changed |= bit;
                    }
                } else if let Ok(relative) = root.strip_prefix(path)
                    && (event.mask & (SELF | libc::IN_IGNORED | libc::IN_UNMOUNT) != 0
                        || (event.mask & NAMES != 0 && relative.iter().next() == Some(name)))
                {
                    moved |= bit;
                }
            }
        }
    }
    if (changed | replaced | moved) != 0 {
        observer.notify(roots.iter().enumerate().filter_map(|(index, root)| {
            let bit = 1 << index;
            if moved & bit != 0 {
                Some(Event::RootChanged(root))
            } else if replaced & bit != 0 {
                Some(Event::Replaced(root))
            } else if changed & bit != 0 {
                Some(Event::Changed(root))
            } else {
                None
            }
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct Recorder {
        roots: Vec<PathBuf>,
        log: Mutex<Vec<(char, PathBuf)>>,
    }
    impl Observer for Recorder {
        fn roots(&self) -> &[PathBuf] {
            &self.roots
        }
        fn notify<'a>(&self, events: impl Iterator<Item = Event<'a>>) {
            let mut log = self.log.lock().unwrap();
            log.extend(events.map(|event| match event {
                Event::Changed(path) => ('c', path.to_owned()),
                Event::Replaced(path) => ('r', path.to_owned()),
                Event::RootChanged(path) => ('m', path.to_owned()),
                Event::Rescan => ('*', PathBuf::new()),
            }));
        }
    }

    fn record(watch: i32, mask: u32, name: &[u8]) -> Vec<u8> {
        let mut bytes = watch.to_ne_bytes().to_vec();
        bytes.extend(mask.to_ne_bytes());
        bytes.extend(0u32.to_ne_bytes());
        bytes.extend((name.len() as u32).to_ne_bytes());
        bytes.extend(name);
        bytes
    }

    #[test]
    fn watches_only_relevant_names_and_collapses_bursts() {
        let observer = Recorder {
            roots: vec!["/one/sub".into(), "/two".into()],
            log: Mutex::default(),
        };
        let watches = Watches::from([
            (1, vec!["/".into()]),
            (2, vec!["/one".into()]),
            (3, vec!["/one/sub".into()]),
            (4, vec!["/two".into()]),
        ]);
        dispatch(&record(1, libc::IN_CREATE, b"other\0"), &watches, &observer);
        dispatch(
            &record(2, libc::IN_MOVED_TO, b"sub-other\0"),
            &watches,
            &observer,
        );
        assert!(observer.log.lock().unwrap().is_empty());
        let mut batch = record(3, libc::IN_CREATE, b"new\0");
        batch.extend(record(3, libc::IN_MODIFY, b"new\0"));
        batch.extend(record(4, libc::IN_DELETE_SELF, b""));
        dispatch(&batch, &watches, &observer);
        dispatch(
            &record(1, libc::IN_MOVED_FROM, b"one\0"),
            &watches,
            &observer,
        );
        assert_eq!(
            *observer.log.lock().unwrap(),
            vec![
                ('c', PathBuf::from("/one/sub")),
                ('r', PathBuf::from("/two")),
                ('m', PathBuf::from("/one/sub")),
            ]
        );
    }

    #[test]
    fn overflow_and_truncated_batches_request_a_full_rescan() {
        let observer = Recorder {
            roots: vec!["/watch".into()],
            log: Mutex::default(),
        };
        let overflow = record(-1, libc::IN_Q_OVERFLOW, b"");
        let truncated = record(1, libc::IN_CREATE, b"file\0");
        for input in [
            &overflow[..],
            &overflow[..1],
            &truncated[..truncated.len() - 1],
        ] {
            dispatch(input, &Watches::new(), &observer);
            assert_eq!(
                observer.log.lock().unwrap().pop(),
                Some(('*', PathBuf::new()))
            );
        }
    }
}
