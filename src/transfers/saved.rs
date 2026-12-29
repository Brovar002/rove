//! Durable descriptions of F5/F6 jobs. Deserializing a description never
//! opens a source, contacts a server or enqueues a write.
use super::{
    Kind, Manager, Retry, Summary, Work, display, local::Local, remote::Remote, server_path,
    store::Store,
};
use crate::{
    app::Rove,
    operations::{OperationKind, OperationRequest, OperationSnapshot, volume},
    transfer_options::Options,
};
use async_channel::{Receiver, Sender};
use gpui::Context;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

const VERSION: u8 = 1;
type Key = u128;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    include: String,
    exclude: String,
    skip: bool,
    resume: bool,
}
impl Settings {
    fn new(options: &Options) -> Self {
        let (include, exclude) = options.patterns();
        Self {
            include: include.into(),
            exclude: exclude.into(),
            skip: options.skip_identical,
            resume: options.resume,
        }
    }
    fn options(&self, started: bool) -> io::Result<Options> {
        Options::new(
            &self.include,
            &self.exclude,
            self.skip || started,
            self.resume,
        )
        .map_err(|error| io::Error::other(error.message))
    }
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Job {
    Local(Local),
    Remote(Remote),
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    version: u8,
    order: u64,
    started: bool,
    settings: Settings,
    job: Job,
}

enum Seed {
    Local(
        OperationRequest,
        Option<volume::Id>,
        Option<Arc<Local>>,
        Settings,
    ),
    Remote(Remote, Settings),
}

impl Seed {
    fn new(work: &Work) -> io::Result<Option<Self>> {
        Ok(Some(match work {
            Work::Local(op) => {
                let request = &op.request;
                if op.cut.is_some()
                    || request.archive.is_some()
                    || !matches!(
                        request.kind,
                        OperationKind::Copy | OperationKind::PasteCopy | OperationKind::Move
                    )
                {
                    return Ok(None);
                }
                if request.sources.len() > 4096 {
                    return Err(io::ErrorKind::FileTooLarge.into());
                }
                let (expected, restored) = match &op.expected {
                    Some(volume::Expected::Listed(id)) => (Some(*id), None),
                    Some(volume::Expected::Restored(id, local)) => (Some(*id), Some(local.clone())),
                    _ => (None, None),
                };
                Self::Local(
                    request.clone(),
                    expected,
                    restored,
                    Settings::new(&op.options),
                )
            }
            Work::Transfer(_, copy) => {
                Self::Remote(Remote::capture(work)?, Settings::new(&copy.options))
            }
            Work::Relay(_, _, plan) => {
                Self::Remote(Remote::capture(work)?, Settings::new(&plan.options))
            }
            Work::Sync { .. } => {
                Self::Remote(Remote::capture(work)?, Settings::new(&Options::default()))
            }
        }))
    }
    fn capture(self, order: u64) -> io::Result<Entry> {
        let (job, settings) = match self {
            Seed::Local(request, expected, restored, settings) => {
                let local = match restored {
                    Some(local) => Arc::unwrap_or_clone(local),
                    None => Local::capture(&request, expected)?,
                };
                (Job::Local(local), settings)
            }
            Seed::Remote(remote, settings) => (Job::Remote(remote), settings),
        };
        Ok(Entry {
            version: VERSION,
            order,
            started: false,
            settings,
            job,
        })
    }
}

pub(crate) struct Guard {
    pub key: Key,
    expected: volume::Id,
    local: Arc<Local>,
}
impl Guard {
    pub(crate) fn check_options(&self, o: &Options) -> io::Result<()> {
        self.local.check_options(o)
    }

    pub(crate) fn expected(&self) -> volume::Expected {
        volume::Expected::Restored(self.expected, self.local.clone())
    }
}

pub(crate) enum Review {
    Local(OperationRequest, Guard, Options),
    Remote(Key, Retry),
}

#[derive(Clone)]
pub(crate) struct Saved {
    pub key: Key,
    pub summary: Summary,
    entry: Arc<Entry>,
    pub issue: Option<String>,
}

impl Saved {
    fn new(key: Key, entry: Arc<Entry>) -> io::Result<Self> {
        if entry.version != VERSION {
            return Err(io::ErrorKind::InvalidData.into());
        }
        entry.settings.options(false)?;
        let summary = match &entry.job {
            Job::Local(local) => {
                let (r, _) = local.request()?;
                Summary {
                    id: 0,
                    kind: Kind::Local(r.kind),
                    source: display(r.sources.first().ok_or(io::ErrorKind::InvalidData)?),
                    target: display(&r.destination),
                    count: r.sources.len(),
                    server: None,
                }
            }
            Job::Remote(remote) => describe_remote(remote.request()?)?,
        };
        Ok(Self {
            key,
            summary,
            entry,
            issue: None,
        })
    }

    pub(crate) fn covers(&self, source: &std::path::Path, target: &std::path::Path) -> bool {
        self.entry.settings.resume
            && matches!(&self.entry.job, Job::Local(local) if local.contains(source,target))
    }

    pub(crate) fn started(&self) -> bool {
        self.entry.started
    }

    pub(crate) fn description(&self) -> String {
        use crate::tr::transfer_controls as t;
        let s = &self.entry.settings;
        let mut parts = Vec::new();
        if !s.include.is_empty() {
            parts.push(format!("{} {}", t::INCLUDE.get(), s.include));
        }
        if !s.exclude.is_empty() {
            parts.push(format!("{} {}", t::EXCLUDE.get(), s.exclude));
        }
        if s.skip
            || (self.started()
                && !matches!(
                    self.summary.kind,
                    Kind::Sync | Kind::Local(OperationKind::PasteCopy)
                ))
        {
            parts.push(t::SKIP.get().to_owned());
        }
        if s.resume {
            parts.push(t::RESUME.get().to_owned());
        }
        parts.join("  ·  ")
    }

    // Returned values are requests for a review dialog, never live jobs.
    pub(crate) fn review(&self) -> io::Result<Review> {
        let started = self.started();
        let options = self.entry.settings.options(started)?;
        Ok(match &self.entry.job {
            Job::Local(local) => {
                let (request, expected, checked) = local.review(started)?;
                Review::Local(
                    request,
                    Guard {
                        key: self.key,
                        expected,
                        local: Arc::new(checked),
                    },
                    options,
                )
            }
            Job::Remote(remote) => {
                let mut retry = remote.review(started)?;
                match &mut retry {
                    Retry::Transfer(copy) => Arc::make_mut(copy).options = options,
                    Retry::Relay(plan) => Arc::make_mut(plan).options = options,
                    Retry::Review { .. } => {}
                    Retry::Local(..) => return Err(io::ErrorKind::InvalidData.into()),
                }
                Review::Remote(self.key, retry)
            }
        })
    }
}

fn describe_remote(retry: Retry) -> io::Result<Summary> {
    let (kind, source, target, server, count) = match retry {
        Retry::Transfer(copy) => {
            let first = copy.sources.first().ok_or(io::ErrorKind::InvalidData)?;
            if copy.upload {
                (
                    Kind::Upload,
                    display(first),
                    server_path(&copy.authority, &copy.remote),
                    copy.authority.clone(),
                    copy.sources.len(),
                )
            } else {
                (
                    Kind::Download,
                    server_path(&copy.authority, first),
                    display(&copy.local),
                    copy.authority.clone(),
                    copy.sources.len(),
                )
            }
        }
        Retry::Relay(plan) => (
            Kind::Relay,
            server_path(
                &plan.from,
                plan.sources.first().ok_or(io::ErrorKind::InvalidData)?,
            ),
            server_path(&plan.to, &plan.target),
            plan.from.clone(),
            plan.sources.len(),
        ),
        Retry::Review {
            authority,
            local,
            remote,
            upload,
            ..
        } => {
            let mut paths = [display(&local), server_path(&authority, &remote)];
            if !upload {
                paths.swap(0, 1);
            }
            let [from, to] = paths;
            (Kind::Sync, from, to, authority, 0)
        }
        Retry::Local(..) => return Err(io::ErrorKind::InvalidData.into()),
    };
    Ok(Summary {
        id: 0,
        kind,
        source,
        target,
        count,
        server: Some(server),
    })
}

// The writer owns every file lock. Its FIFO orders removal, reordering and
// shutdown with respect to the last snapshot, even during a fast quit.
enum Command {
    Save(Key, Box<Seed>),
    Start(u64, Key),
    Swap(Key, Key),
    Remove(Key),
    Finish(u64, Key, bool),
    Stop(Option<Key>, Sender<()>),
}

enum Event {
    Loaded(Vec<Saved>),
    Ready(u64),
    Retained(u64, Saved),
    Warning,
}

struct Writer {
    store: Store,
    entries: HashMap<Key, Arc<Entry>>,
    order: u64,
}

impl Writer {
    fn open(root: PathBuf, events: &Sender<Event>) -> io::Result<Self> {
        let mut store = Store::open(&root)?;
        let mut entries = HashMap::new();
        let mut saved = Vec::new();
        let mut warning = false;
        for (key, bytes) in store.load()? {
            let record = serde_json::from_slice::<Entry>(&bytes)
                .ok()
                .and_then(|entry| Saved::new(key, Arc::new(entry)).ok());
            if let Some(record) = record {
                entries.insert(key, record.entry.clone());
                saved.push(record);
            } else {
                warning = true;
            }
        }
        saved.sort_by_key(|r| (r.entry.order, r.key));
        let order = saved.last().map_or(0, |row| row.entry.order);
        let _ = events.try_send(Event::Loaded(saved));
        if warning {
            let _ = events.try_send(Event::Warning);
        }
        Ok(Self {
            store,
            entries,
            order,
        })
    }

    fn put(&mut self, key: Key, entry: Entry) -> io::Result<()> {
        self.store.put(key, &serde_json::to_vec(&entry)?)?;
        self.entries.insert(key, Arc::new(entry));
        Ok(())
    }

    fn save(&mut self, key: Key, seed: Seed) -> io::Result<()> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_micros() as u64;
        self.order = now.max(self.order.saturating_add(1));
        self.put(key, seed.capture(self.order)?)
    }

    fn start(&mut self, key: Key) -> io::Result<()> {
        let Some(entry) = self.entries.get(&key) else {
            return Ok(());
        };
        if entry.started {
            return Ok(());
        }
        let mut entry = (**entry).clone();
        entry.started = true;
        self.put(key, entry)
    }

    fn swap(&mut self, a: Key, b: Key) -> io::Result<()> {
        let (Some(left), Some(right)) = (self.entries.get(&a), self.entries.get(&b)) else {
            return Ok(());
        };
        let (mut left, mut right) = ((**left).clone(), (**right).clone());
        std::mem::swap(&mut left.order, &mut right.order);
        self.put(a, left)?;
        self.put(b, right)
    }

    fn remove(&mut self, key: Key) -> io::Result<()> {
        if self.entries.contains_key(&key) {
            self.store.remove(key)?;
            self.entries.remove(&key);
        }
        Ok(())
    }

    fn handle(&mut self, cmd: Command, events: &Sender<Event>) -> io::Result<()> {
        match cmd {
            Command::Save(key, seed) => self.save(key, *seed),
            Command::Start(_, key) => self.start(key),
            Command::Swap(a, b) => self.swap(a, b),
            Command::Remove(key) => self.remove(key),
            Command::Finish(id, key, keep) => {
                if keep && let Some(entry) = self.entries.get(&key) {
                    let _ = events.try_send(Event::Retained(id, Saved::new(key, entry.clone())?));
                    Ok(())
                } else {
                    self.remove(key)
                }
            }
            Command::Stop(..) => unreachable!(),
        }
    }

    fn run(root: PathBuf, rx: Receiver<Command>, events: Sender<Event>) {
        let mut writer = Self::open(root, &events).ok();
        if writer.is_none() {
            let _ = events.try_send(Event::Warning);
        }
        while let Ok(cmd) = rx.recv_blocking() {
            if let Command::Stop(completed, done) = cmd {
                if let Some(key) = completed
                    && let Some(w) = &mut writer
                {
                    let _ = w.remove(key);
                }
                drop(writer);
                let _ = done.try_send(());
                return;
            }
            let start = if let Command::Start(id, _) = &cmd {
                Some(*id)
            } else {
                None
            };
            if let Some(w) = &mut writer
                && w.handle(cmd, &events).is_err()
            {
                let _ = events.try_send(Event::Warning);
            }
            // Disk errors never disable normal copying.
            if let Some(id) = start {
                let _ = events.try_send(Event::Ready(id));
            }
        }
    }
}

#[derive(Default)]
pub(crate) struct Queue {
    tx: Option<Sender<Command>>,
    live: HashMap<u64, Key>,
    reviewed: std::collections::HashSet<u64>,
    preparing: Option<u64>,
    ready: Option<u64>,
    pub rows: Vec<Saved>,
    pub checking: Option<u64>,
    pub warning: bool,
}

pub(crate) struct Shutdown(Option<Sender<Command>>, Option<Key>);
impl Shutdown {
    pub(crate) async fn flush(self, snapshot: Option<OperationSnapshot>) {
        if let Some(tx) = self.0 {
            let completed = self.1.filter(|_| {
                snapshot.is_some_and(|s| s.finished && !s.cancelled && s.errors.is_empty())
            });
            let (done, wait) = async_channel::bounded(1);
            if tx.try_send(Command::Stop(completed, done)).is_ok() {
                let _ = wait.recv().await;
            }
        }
    }
}

impl Queue {
    fn open(root: PathBuf) -> io::Result<(Self, Receiver<Event>)> {
        let (commands, rx) = async_channel::unbounded();
        let (events, out) = async_channel::unbounded();
        std::thread::Builder::new()
            .name("rove-transfer-log".into())
            .spawn(move || Writer::run(root, rx, events))?;
        Ok((
            Self {
                tx: Some(commands),
                ..Default::default()
            },
            out,
        ))
    }
    fn send(&mut self, cmd: Command) -> bool {
        if let Some(tx) = &self.tx
            && tx.try_send(cmd).is_ok()
        {
            return true;
        }
        self.warning = true;
        false
    }

    pub(crate) fn shutdown(&mut self, id: Option<u64>) -> Shutdown {
        Shutdown(
            self.tx.take(),
            id.and_then(|id| self.live.get(&id).copied()),
        )
    }

    pub(super) fn admit(&mut self, id: u64, replacing: Option<Key>, work: &Work) {
        let seed = match Seed::new(work) {
            Ok(Some(seed)) => seed,
            Ok(None) => return,
            Err(_) => {
                self.warning = true;
                return;
            }
        };
        let key = replacing.unwrap_or_else(crate::platform::fs::temporary_nonce);
        if self.send(Command::Save(key, Box::new(seed))) {
            self.rows.retain(|row| row.key != key);
            self.live.insert(id, key);
            if replacing.is_some() {
                self.reviewed.insert(id);
            }
        }
    }

    /// The UI can keep navigating and cancelling while snapshot I/O runs.
    pub(crate) fn ready(&mut self, id: u64) -> bool {
        let Some(&key) = self.live.get(&id) else {
            return true;
        };
        if self.ready == Some(id) {
            self.ready = None;
            return true;
        }
        if self.preparing.is_some() {
            return false;
        }
        if self.send(Command::Start(id, key)) {
            self.preparing = Some(id);
            false
        } else {
            true
        }
    }

    pub(crate) fn finish(&mut self, id: u64, s: &OperationSnapshot, quitting: bool) {
        if let Some(key) = self.live.remove(&id) {
            let failed = s.cancelled || !s.errors.is_empty();
            let reviewed = self.reviewed.remove(&id);
            let keep = failed && (quitting || s.detail.is_some() || (reviewed && !s.cancelled));
            if self.tx.is_some() {
                self.send(Command::Finish(id, key, keep));
            }
        }
    }

    pub(crate) fn remove(&mut self, id: u64) {
        self.reviewed.remove(&id);
        if let Some(key) = self.live.remove(&id) {
            self.send(Command::Remove(key));
        } else if let Some(row) = self.rows.iter().find(|r| r.summary.id == id) {
            let key = row.key;
            self.rows.retain(|r| r.key != key);
            self.send(Command::Remove(key));
        }
    }

    pub(crate) fn swap(&mut self, a: u64, b: u64) {
        if let (Some(&a), Some(&b)) = (self.live.get(&a), self.live.get(&b)) {
            self.send(Command::Swap(a, b));
        }
    }

    pub(crate) fn reorder(&mut self, i: usize, j: usize) {
        let (a, b) = (self.rows[i].key, self.rows[j].key);
        self.rows.swap(i, j);
        self.send(Command::Swap(a, b));
    }
}

impl Manager {
    fn hold(&mut self, mut row: Saved) {
        self.next += 1;
        row.summary.id = self.next;
        self.saved.rows.push(row);
    }
    fn event(&mut self, event: Event) -> bool {
        match event {
            Event::Loaded(rows) => {
                for row in rows {
                    self.hold(row);
                }
            }
            Event::Ready(id) => {
                self.saved.preparing = None;
                self.saved.ready = Some(id);
                return true;
            }
            Event::Retained(id, row) => {
                self.recent.retain(|r| r.summary.id != id);
                self.hold(row);
            }
            Event::Warning => self.saved.warning = true,
        }
        false
    }
}

impl Rove {
    pub(crate) fn load_saved_transfers(&mut self, cx: &mut Context<Self>) {
        let root = crate::platform::paths::state_directory().join("transfers");
        let Ok((queue, events)) = Queue::open(root) else {
            self.transfers.saved.warning = true;
            return;
        };
        self.transfers.saved = queue;
        cx.spawn(async move |entity, cx| {
            while let Ok(event) = events.recv().await {
                if entity
                    .update(cx, |this, cx| {
                        if this.transfers.event(event) {
                            this.start_next_operation(cx);
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }
}

#[cfg(test)]
mod restart;
#[cfg(test)]
mod tests;
