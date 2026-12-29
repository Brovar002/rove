//! One ordered write queue for local and SFTP operations. History never holds
//! live SFTP clients, task snapshots or passwords.
pub(crate) mod local;
mod remote;
pub(crate) mod saved;
mod store;
use crate::app::Tab;

/// Preserve the exact Unix name even when it cannot be converted to UTF-8.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(try_from = "Vec<u8>", into = "Vec<u8>")]
pub(super) struct Native(pub PathBuf);

impl From<Native> for Vec<u8> {
    fn from(path: Native) -> Self {
        use std::os::unix::ffi::OsStringExt;
        path.0.into_os_string().into_vec()
    }
}
impl TryFrom<Vec<u8>> for Native {
    type Error = &'static str;
    fn try_from(bytes: Vec<u8>) -> Result<Self, Self::Error> {
        use std::os::unix::ffi::OsStringExt;
        if bytes.is_empty() || bytes.len() > 16384 || bytes.contains(&0) {
            return Err("invalid path");
        }
        Ok(Self(std::ffi::OsString::from_vec(bytes).into()))
    }
}

use crate::everyday::QueuedOperation;
use crate::operations::{OperationKind, OperationSnapshot, Pause, volume};
use crate::sftp::{Sftp, sync};
use crate::tr;
use gpui::{FocusHandle, UniformListScrollHandle};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

const HISTORY_LIMIT: usize = 32;

#[derive(Clone, Debug)]
pub(crate) struct Source {
    pub id: Option<volume::Id>,
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub mode: Option<u32>,
    pub directory: bool,
}

#[derive(Clone)]
pub(crate) struct RemoteCopy {
    pub options: crate::transfer_options::Options,
    pub login: crate::sftp::Login,
    pub authority: String,
    pub upload: bool,
    pub sources: Vec<PathBuf>,
    pub stamps: Vec<Source>,
    pub local: PathBuf,
    pub remote: PathBuf,
    pub local_id: volume::Id,
}

impl RemoteCopy {
    pub(crate) fn prepare(
        local: &Tab,
        server: &Tab,
        upload: bool,
        sources: Vec<PathBuf>,
    ) -> Result<Self, &'static str> {
        let stale = tr::clipboard::VERIFICATION_FAILED.get();
        let remote = server.remote.as_ref().ok_or(stale)?;
        if local.remote.is_some()
            || local.archive.is_some()
            || sources.is_empty()
            || local.loading
            // A running download dirties the target listing with its staging
            // directory. Downloads verify the directory ID and refuse existing
            // names at execution. Only uploads depend on local source rows.
            || (upload && local.dirty)
            || remote.issue.is_some()
            || !remote.client().is_connected()
        {
            return Err(stale);
        }
        let source = if upload { local } else { server };
        let parent = if upload {
            &local.path
        } else {
            &remote.directory
        };
        // The local ordered lookup cannot search an SFTP listing. A marked
        // server row may also be different from the one under the cursor.
        let index_remote =
            !upload && (sources.len() > 1 || source.listed_entry(&sources[0]).is_none());
        let rows = (index_remote || sources.len() > 16).then(|| {
            source
                .entries
                .iter()
                .map(|entry| (entry.path.as_path(), entry))
                .collect::<HashMap<_, _>>()
        });
        let stamps = sources
            .iter()
            .map(|path| {
                let item = if let Some(rows) = &rows {
                    rows.get(path.as_path()).copied()
                } else {
                    source.listed_entry(path)
                }
                .ok_or(stale)?;
                if item.is_symlink
                    || item.path.parent() != Some(parent)
                    || (upload && item.identity.is_none())
                {
                    return Err(stale);
                }
                Ok(Source {
                    id: item.identity,
                    size: item.size,
                    modified: item.modified,
                    mode: item.mode.map(|mode| u32::from(mode.get())),
                    directory: item.is_dir,
                })
            })
            .collect::<Result<_, _>>()?;
        Ok(Self {
            authority: remote.authority.clone(),
            options: Default::default(),
            login: remote.login.clone(),
            upload,
            sources,
            stamps,
            local: local.path.clone(),
            remote: remote.directory.clone(),
            local_id: local.directory_id.ok_or(stale)?,
        })
    }
}

pub(crate) enum Work {
    Local(QueuedOperation),
    Transfer(Sftp, Arc<RemoteCopy>),
    Relay(Sftp, Sftp, Arc<crate::sftp::relay::Plan>),
    Sync {
        plan: Arc<sync::Plan>,
        selected: Vec<bool>,
        authority: String,
        login: crate::sftp::Login,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Local(OperationKind),
    Upload,
    Download,
    Relay,
    Sync,
}

impl Kind {
    pub fn can_pause(self) -> bool {
        !matches!(
            self,
            Self::Local(OperationKind::CreateDirectory | OperationKind::PackArchive(_))
        )
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Local(OperationKind::Copy | OperationKind::PasteCopy) => tr::common::COPY.get(),
            Self::Local(OperationKind::Move) => tr::common::MOVE_ITEMS.get(),
            Self::Local(OperationKind::Trash) => tr::workflow::MOVE_TO_TRASH.get(),
            Self::Local(OperationKind::PackArchive(_)) => tr::archive_actions::TITLE.get(),
            Self::Local(OperationKind::CreateDirectory) => tr::common::NEW_FOLDER.get(),
            Self::Upload => tr::transfers::UPLOAD.get(),
            Self::Relay => tr::transfer_controls::RELAY.get(),
            Self::Download => tr::transfers::DOWNLOAD.get(),
            Self::Sync => tr::transfers::SYNC.get(),
        }
    }
}

#[derive(Clone)]
pub(crate) struct Summary {
    pub id: u64,
    pub kind: Kind,
    pub source: String,
    pub target: String,
    pub count: usize,
    pub server: Option<String>,
}

fn display(path: &Path) -> String {
    if path
        .to_str()
        .is_some_and(|s| !s.chars().any(char::is_control))
    {
        crate::kit::display_path(path)
    } else {
        format!("{path:?}")
    }
}

fn server_path(authority: &str, path: &Path) -> String {
    let path = path.to_string_lossy();
    format!("sftp://{authority}{}", path.escape_debug())
}

impl Work {
    fn peer(&self) -> Option<(&Sftp, &str, &Path)> {
        if let Self::Relay(_, to, plan) = self {
            Some((to, &plan.to, &plan.target))
        } else {
            None
        }
    }

    fn remote(&self) -> Option<(&Sftp, &Path)> {
        match self {
            Self::Relay(from, _, plan) => Some((from, &plan.source)),
            Self::Transfer(client, copy) => Some((client, &copy.remote)),
            Self::Sync { plan, .. } => Some((plan.session(), &plan.remote)),
            Self::Local(_) => None,
        }
    }

    fn summary(&self, id: u64) -> Summary {
        let (kind, source, target, count) = match self {
            Self::Local(op) => {
                let r = &op.request;
                let origin = if let Some(archive) = &r.archive {
                    display(archive.address())
                } else {
                    r.sources.first().map_or_else(String::new, |p| display(p))
                };
                (
                    Kind::Local(r.kind),
                    origin,
                    display(&r.destination),
                    r.sources.len().max(1),
                )
            }
            Self::Relay(_, _, plan) => (
                Kind::Relay,
                server_path(&plan.from, &plan.sources[0]),
                server_path(&plan.to, &plan.target),
                plan.sources.len(),
            ),
            Self::Transfer(_, r) => {
                let source = &r.sources[0];
                if r.upload {
                    (
                        Kind::Upload,
                        display(source),
                        server_path(&r.authority, &r.remote),
                        r.sources.len(),
                    )
                } else {
                    (
                        Kind::Download,
                        server_path(&r.authority, source),
                        display(&r.local),
                        r.sources.len(),
                    )
                }
            }
            Self::Sync {
                plan,
                selected,
                authority,
                ..
            } => {
                let local = display(&plan.local);
                let remote = server_path(authority, &plan.remote);
                let count = selected.iter().filter(|s| **s).count();
                if plan.upload {
                    (Kind::Sync, local, remote, count)
                } else {
                    (Kind::Sync, remote, local, count)
                }
            }
        };
        let server = match self {
            Self::Relay(_, _, plan) => Some(plan.from.clone()),
            Self::Transfer(_, copy) => Some(copy.authority.clone()),
            Self::Sync { authority, .. } => Some(authority.clone()),
            Self::Local(_) => None,
        };
        Summary {
            id,
            server,
            kind,
            source,
            target,
            count,
        }
    }
}

pub(crate) struct Pending {
    pub summary: Summary,
    pub work: Work,
}

impl Pending {
    pub fn cut(&self) -> Option<isize> {
        match &self.work {
            Work::Local(op) => op.cut,
            _ => None,
        }
    }
}

#[derive(Clone)]
pub(crate) enum Retry {
    Local(
        crate::operations::OperationRequest,
        volume::Id,
        crate::transfer_options::Options,
    ),
    Relay(Arc<crate::sftp::relay::Plan>),
    Transfer(Arc<RemoteCopy>),
    Review {
        login: crate::sftp::Login,
        local_id: volume::Id,
        authority: String,
        local: PathBuf,
        remote: PathBuf,
        upload: bool,
    },
}

impl Work {
    fn retry(&self) -> Option<Retry> {
        match self {
            Self::Local(op)
                if op.cut.is_none()
                    && op.request.sources.len() <= 4096
                    && op.request.archive.is_none()
                    && op.request.source_ids.is_some()
                    && ((op.request.kind == OperationKind::Move && op.options.resume)
                        || matches!(
                            op.request.kind,
                            OperationKind::Copy
                                | OperationKind::PasteCopy
                                | OperationKind::PackArchive(_)
                        )) =>
            {
                let Some(volume::Expected::Listed(id)) = op.expected.as_ref() else {
                    return None;
                };
                Some(Retry::Local(op.request.clone(), *id, op.options.clone()))
            }
            Self::Relay(_, _, r) if r.sources.len() <= 4096 => Some(Retry::Relay(r.clone())),
            Self::Transfer(_, r) if r.sources.len() <= 4096 => Some(Retry::Transfer(r.clone())),
            Self::Sync {
                plan,
                authority,
                login,
                ..
            } => Some(Retry::Review {
                login: login.clone(),
                local_id: plan.local_id(),
                authority: authority.clone(),
                local: plan.local.clone(),
                remote: plan.remote.clone(),
                upload: plan.upload,
            }),
            _ => None,
        }
    }
}

pub(crate) struct Record {
    pub summary: Summary,
    pub snapshot: OperationSnapshot,
    pub elapsed: Duration,
    pub retry: Option<Retry>,
}

pub(crate) struct Active {
    pub summary: Summary,
    // Keep the session alive only for the active job, never in history.
    remote: Option<(Sftp, PathBuf)>,
    peer: Option<(Sftp, String, PathBuf)>,
    retry: Option<Retry>,
    started: Instant,
    held: Duration,
    last_second: u64,
    paused: Option<Instant>,
}

impl Active {
    pub fn elapsed(&self) -> Duration {
        self.paused
            .unwrap_or_else(Instant::now)
            .duration_since(self.started)
            .saturating_sub(self.held)
    }

    pub fn update_clock(&mut self, snapshot: &OperationSnapshot) -> bool {
        let seconds = self.elapsed().as_secs();
        if snapshot.pause == Pause::Paused || snapshot.conflict.is_some() {
            self.paused.get_or_insert_with(Instant::now);
        } else if let Some(since) = self.paused.take() {
            self.held += since.elapsed();
        }
        let changed = self.last_second != seconds;
        self.last_second = seconds;
        changed
    }
}

#[derive(Default)]
pub(crate) struct Manager {
    pub saved: saved::Queue,
    next: u64,
    pub active: Option<Active>,
    pub recent: VecDeque<Record>,
    pub focus: Option<FocusHandle>,
    pub selected: Option<u64>,
    pub scroll: UniformListScrollHandle,
}

impl Manager {
    pub(crate) fn admit(&mut self, key: Option<u128>, work: Work) -> Pending {
        let pending = self.add(work);
        self.saved.admit(pending.summary.id, key, &pending.work);
        pending
    }

    pub fn add(&mut self, work: Work) -> Pending {
        self.next += 1;
        Pending {
            summary: work.summary(self.next),
            work,
        }
    }

    pub fn begin(&mut self, pending: Pending) -> Work {
        self.active = Some(Active {
            summary: pending.summary,
            remote: pending
                .work
                .remote()
                .map(|(client, path)| (client.clone(), path.to_owned())),
            peer: pending.work.peer().map(|(client, authority, path)| {
                (client.clone(), authority.to_owned(), path.to_owned())
            }),
            retry: pending.work.retry(),
            started: Instant::now(),
            held: Duration::ZERO,
            paused: None,
            last_second: 0,
        });
        pending.work
    }

    pub fn finish(&mut self, snapshot: &OperationSnapshot) {
        let Some(active) = self.active.take() else {
            return;
        };
        let elapsed = active.elapsed();
        // An interrupted move or a partially published batch must never play again.
        let retry = active.retry.filter(|retry| {
            (snapshot.cancelled || !snapshot.errors.is_empty())
                && (matches!(retry, Retry::Review { .. })
                    || (!snapshot.can_undo && snapshot.published_items == 0))
        });
        self.recent.push_front(Record {
            summary: active.summary,
            snapshot: snapshot.clone(),
            elapsed,
            retry,
        });
        self.recent.truncate(HISTORY_LIMIT);
    }

    pub fn active_id(&self) -> Option<u64> {
        self.active.as_ref().map(|job| job.summary.id)
    }

    pub fn session_busy(&self, client: &Sftp) -> bool {
        self.active.as_ref().is_some_and(|job| {
            job.remote
                .as_ref()
                .is_some_and(|(active, _)| active.same_session(client))
                || job
                    .peer
                    .as_ref()
                    .is_some_and(|(active, _, _)| active.same_session(client))
        })
    }

    pub fn write_conflict(&self, authority: &str, directory: &Path) -> bool {
        let overlaps = |root: &Path| directory.starts_with(root) || root.starts_with(directory);
        self.active.as_ref().is_some_and(|job| {
            (job.summary.server.as_deref() == Some(authority)
                && job.remote.as_ref().is_some_and(|(_, root)| overlaps(root)))
                || job
                    .peer
                    .as_ref()
                    .is_some_and(|(_, host, root)| host == authority && overlaps(root))
        })
    }

    pub fn open(&self) -> bool {
        self.focus.is_some()
    }
}

impl crate::app::Rove {
    pub(crate) fn keep_connection(
        &mut self,
        pane: usize,
        index: usize,
        cx: &mut gpui::Context<Self>,
    ) -> bool {
        let Some(remote) = self.panes[pane]
            .tabs
            .get(index)
            .and_then(|tab| tab.remote.as_ref())
        else {
            return false;
        };
        let client = remote.client();
        if self.transfers.session_busy(&client)
            || self.operation_queue.iter().any(|op| {
                op.work
                    .peer()
                    .is_some_and(|(queued, _, _)| queued.same_session(&client))
                    || op
                        .work
                        .remote()
                        .is_some_and(|(queued, _)| queued.same_session(&client))
            })
        {
            self.status = Some(tr::transfers::KEEP_CONNECTION.get().into());
            cx.notify();
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::operations::OperationRequest;

    fn local(kind: OperationKind) -> Work {
        let path = PathBuf::from("/example/file");
        Work::Local(QueuedOperation {
            options: Default::default(),
            request: OperationRequest {
                source_ids: Some(Arc::new(HashMap::from([(path.clone(), (1, 2))]))),
                kind,
                archive: None,
                sources: vec![path],
                destination: PathBuf::from("/target"),
            },
            cut: None,
            expected: Some(volume::Expected::Listed((2, 3))),
        })
    }

    #[test]
    fn only_the_occupied_session_blocks_reads_but_overlapping_writes_conflict() {
        let f = crate::sftp::tests::Fixture::new();
        let client = f.session();
        let other = f.session();
        let mut manager = Manager::default();
        let local = manager.add(local(OperationKind::Copy));
        manager.begin(local);
        assert!(!manager.session_busy(&client));
        manager.finish(&OperationSnapshot::start_error());
        let copy = Arc::new(RemoteCopy {
            options: Default::default(),
            login: Default::default(),
            authority: "host".into(),
            upload: true,
            sources: vec!["/src/file".into()],
            stamps: Vec::new(),
            local: "/src".into(),
            remote: "/work/files".into(),
            local_id: (1, 2),
        });
        let queued = manager.add(Work::Transfer(client.clone(), copy));
        assert!(queued.work.remote().unwrap().0.same_session(&client));
        assert!(!queued.work.remote().unwrap().0.same_session(&other));
        manager.begin(queued);
        assert!(manager.session_busy(&client));
        assert!(!manager.session_busy(&other));
        assert!(manager.write_conflict("host", Path::new("/work")));
        assert!(manager.write_conflict("host", Path::new("/work/files/sub")));
        assert!(!manager.write_conflict("host", Path::new("/work/files2")));
        assert!(!manager.write_conflict("different", Path::new("/work")));
        manager.finish(&OperationSnapshot::start_error());
        assert!(!manager.session_busy(&client));
    }

    #[test]
    fn history_is_bounded_and_only_unpublished_copies_can_retry() {
        let mut manager = Manager::default();
        for index in 0..HISTORY_LIMIT + 3 {
            let kind = match index % 3 {
                0 => OperationKind::Copy,
                1 => OperationKind::Trash,
                _ => OperationKind::Move,
            };
            let pending = manager.add(local(kind));
            let id = pending.summary.id;
            assert_eq!(id, index as u64 + 1);
            manager.begin(pending);
            assert_eq!(manager.active_id(), Some(id));
            let mut s = OperationSnapshot::start_error();
            s.errors.push("fixture".to_owned());
            s.published_items = index % 2;
            manager.finish(&s);
            assert!(manager.active_id().is_none());
            let newest = &manager.recent[0];
            assert_eq!(newest.summary.id, id);
            assert_eq!(
                newest.retry.is_some(),
                kind == OperationKind::Copy && s.published_items == 0
            );
        }
        assert_eq!(manager.recent.len(), HISTORY_LIMIT);
        assert_eq!(manager.recent.back().unwrap().summary.id, 4);
    }

    #[test]
    fn history_preserves_masks_but_never_repeats_a_partially_published_move() {
        for kind in [OperationKind::Copy, OperationKind::Move] {
            for (published, undo) in [(0, false), (0, true), (1, false)] {
                let mut manager = Manager::default();
                let Work::Local(mut op) = local(kind) else {
                    unreachable!()
                };
                op.options =
                    crate::transfer_options::Options::new("*.rs", "target/", true, true).unwrap();
                let pending = manager.add(Work::Local(op));
                manager.begin(pending);
                let mut snapshot = OperationSnapshot::start_error();
                snapshot.cancelled = true;
                snapshot.published_items = published;
                snapshot.can_undo = undo;
                manager.finish(&snapshot);
                let retry = manager.recent.front().unwrap().retry.as_ref();
                if published > 0 || undo {
                    assert!(retry.is_none());
                } else {
                    let Some(Retry::Local(request, id, options)) = retry else {
                        panic!("missing retry")
                    };
                    assert_eq!(*id, (2, 3));
                    assert_eq!(request.kind, kind);
                    assert_eq!(options.patterns(), ("*.rs", "target/"));
                    assert!(options.resume && options.skip_identical);
                }
            }
        }
    }

    #[test]
    fn retry_never_replays_a_paste_cut_or_an_unverified_source() {
        let Work::Local(mut op) = local(OperationKind::PasteCopy) else {
            unreachable!()
        };
        op.cut = Some(17);
        let mut work = Work::Local(op);
        assert!(work.retry().is_none());
        let Work::Local(op) = &mut work else {
            unreachable!()
        };
        op.cut = None;
        op.request.source_ids = None;
        assert!(work.retry().is_none());
    }
}
