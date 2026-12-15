//! Debounce immediate child changes for both visible local panels.
use crate::platform::watch::{Event, Observer, Stream};
use async_channel::{Receiver, Sender, TrySendError};
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const SETTLE: Duration = Duration::from_millis(95);
const MAX_DELAY: Duration = Duration::from_millis(360);

pub(crate) struct DirectoryWatcher {
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    wake: Condvar,
}

#[derive(Default)]
struct State {
    paths: Vec<PathBuf>,
    generation: u64,
    batch: Option<Batch>,
    closing: bool,
}

struct Batch {
    first: Instant,
    last: Instant,
    mask: u8,
    rearm: bool,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }
    fn mark(&self, generation: u64, mask: u8, rearm: bool) {
        if mask == 0 {
            return;
        }
        let mut state = self.lock();
        if state.closing || generation != state.generation {
            return;
        }
        let now = Instant::now();
        let batch = state.batch.get_or_insert(Batch {
            first: now,
            last: now,
            mask: 0,
            rearm: false,
        });
        batch.last = now;
        batch.mask |= mask;
        batch.rearm |= rearm;
        self.wake.notify_one();
    }
}

impl DirectoryWatcher {
    pub(crate) fn new() -> io::Result<(Self, Receiver<Vec<PathBuf>>)> {
        let (sender, receiver) = async_channel::bounded(1);
        let shared = Arc::new(Shared::default());
        let control = shared.clone();
        let worker = thread::Builder::new()
            .name("rove-filesystem".into())
            .spawn(move || run(control, sender))?;
        Ok((
            Self {
                shared,
                worker: Some(worker),
            },
            receiver,
        ))
    }

    /// The caller supplies only the two visible, real local directories.
    /// No filesystem calls or stream teardown on the UI thread.
    pub(crate) fn update(&mut self, mut paths: Vec<PathBuf>) {
        paths.retain(|p| p.is_absolute());
        paths.sort_unstable();
        paths.dedup();
        paths.truncate(2);
        let mut state = self.shared.lock();
        if state.paths == paths {
            return;
        }
        state.paths = paths;
        state.generation = state.generation.wrapping_add(1);
        state.batch = None;
        self.shared.wake.notify_one();
    }
}

impl Drop for DirectoryWatcher {
    fn drop(&mut self) {
        self.shared.lock().closing = true;
        self.shared.wake.notify_one();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct Callback {
    shared: Weak<Shared>,
    generation: u64,
    roots: Vec<PathBuf>,
}
impl Observer for Callback {
    fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    fn notify<'a>(&self, events: impl Iterator<Item = Event<'a>>) {
        let mut mask = 0;
        let mut rearm = false;
        for event in events {
            let path = match event {
                Event::Changed(path) | Event::Replaced(path) | Event::RootChanged(path) => path,
                Event::Rescan => {
                    mask = u8::MAX;
                    rearm = true;
                    break;
                }
            };
            for (index, root) in self.roots.iter().enumerate() {
                if path == root
                    || (matches!(event, Event::RootChanged(_)) && root.starts_with(path))
                {
                    rearm |= !matches!(event, Event::Changed(_));
                    mask |= 1 << index;
                } else if path.parent() == Some(root.as_path()) {
                    mask |= 1 << index;
                }
            }
        }
        if let Some(shared) = self.shared.upgrade() {
            shared.mark(self.generation, mask, rearm);
        }
    }
}

enum Action {
    Replace(u64, Vec<PathBuf>),
    Flush(Batch),
    Exit,
}
fn wait(shared: &Shared, generation: u64) -> Action {
    let mut state = shared.lock();
    loop {
        if state.closing {
            return Action::Exit;
        }
        if generation != state.generation {
            return Action::Replace(state.generation, state.paths.clone());
        }
        if let Some(batch) = &state.batch {
            let deadline = (batch.first + MAX_DELAY).min(batch.last + SETTLE);
            let delay = deadline.saturating_duration_since(Instant::now());
            if delay.is_zero() {
                return Action::Flush(state.batch.take().unwrap());
            }
            state = shared
                .wake
                .wait_timeout(state, delay)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        } else {
            state = shared.wake.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }
}

fn resolve(paths: &[PathBuf]) -> Vec<PathBuf> {
    paths
        .iter()
        .map(|path| {
            path.canonicalize().unwrap_or_else(|_| {
                // If a volume or directory disappears, retain a path-based subscription
                // so recreating the same name can recover a panel without periodic polling.
                path.parent()
                    .and_then(|parent| parent.canonicalize().ok())
                    .zip(path.file_name())
                    .map_or_else(|| path.clone(), |(parent, name)| parent.join(name))
            })
        })
        .collect()
}

fn run(shared: Arc<Shared>, sender: Sender<Vec<PathBuf>>) {
    let mut stream = None;
    let mut generation = 0;
    let mut paths = Vec::new();
    loop {
        let (mask, replace) = match wait(&shared, generation) {
            Action::Exit => break,
            Action::Replace(next, requested) => {
                generation = next;
                paths = requested;
                // Bridge changes that raced the panel's initial directory read.
                (u8::MAX, true)
            }
            Action::Flush(batch) => (batch.mask, batch.rearm),
        };
        if replace {
            // Stop the previous generation outside the callback's mutex.
            drop(stream.take());
            if paths.is_empty() {
                continue;
            }
            let callback = Callback {
                shared: Arc::downgrade(&shared),
                generation,
                roots: resolve(&paths),
            };
            match Stream::start(callback) {
                Ok(started) => stream = Some(started),
                Err(error) => {
                    eprintln!("{}", crate::tr::watcher::watch_failed(&error))
                }
            }
        }
        let state = shared.lock();
        if generation != state.generation || state.closing {
            continue;
        }
        let changed: Vec<_> = paths
            .iter()
            .enumerate()
            .filter(|(index, _)| replace || mask & (1 << index) != 0)
            .map(|(_, path)| path.clone())
            .collect();
        if changed.is_empty() {
            continue;
        }
        match sender.try_send(changed) {
            Ok(()) => {}
            Err(TrySendError::Closed(_)) => break,
            Err(TrySendError::Full(_)) => {
                // The UI is busy. One union of both roots supersedes any
                // unread batch without losing an update on the other side.
                if sender.force_send(paths.clone()).is_err() {
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "watcher/tests.rs"]
mod tests;
