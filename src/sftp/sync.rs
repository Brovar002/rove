//! Reviewed one-way folder updates between a local pane and one SFTP session.
//! The plan binds each selectable path to the exact content seen in the scan.
//! Destination-only entries never turn into deletes.
mod apply;
mod io_side;
#[cfg(test)]
mod tests;

use super::{CLEANUP, MAX_DEPTH, MAX_ENTRIES, Sftp, check, invalid, remote_path};
use crate::tr::{compare as messages, remote_sync as text};
use io_side::{Connection, Directory, Meta, Revision};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, atomic::AtomicBool};

const MAX_PATH_BYTES: usize = 32 * 1024 * 1024;
const LOCAL: usize = 0;
const REMOTE: usize = 1;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Node {
    File(u64),
    Directory,
    Link,
    Other,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Status {
    LocalOnly,
    RemoteOnly,
    Different,
    Same,
    Conflict,
    Skipped,
}

#[derive(Clone, Debug)]
pub(crate) struct Row {
    pub relative: PathBuf,
    pub local: Option<Node>,
    pub remote: Option<Node>,
    pub status: Status,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Phase {
    #[default]
    Transfer,
    Verify,
    Publish,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Progress {
    pub scanned: usize,
    pub applied: usize,
    pub bytes: u64,
    pub total: u64,
    pub phase: Phase,
    pub verified: u64,
    pub verify_total: u64,
}

#[derive(Clone, Debug)]
pub(crate) struct Snapshot {
    pub rows: Vec<Row>,
    index: Arc<Index>,
}

#[derive(Debug)]
struct Index {
    client: Sftp,
    roots: [PathBuf; 2],
    ids: [Meta; 2],
    entries: BTreeMap<PathBuf, [Option<Revision>; 2]>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Kind {
    Directory,
    Copy,
    Replace,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Item {
    pub path: PathBuf,
    pub kind: Kind,
    pub bytes: u64,
}

#[derive(Clone, Debug)]
pub(crate) struct Plan {
    pub local: PathBuf,
    pub remote: PathBuf,
    pub upload: bool,
    pub items: Vec<Item>,
    parents: Vec<Option<usize>>,
    index: Arc<Index>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Report {
    pub applied: usize,
    pub bytes: u64,
    pub backup: Option<PathBuf>,
}

fn limit() -> io::Error {
    invalid(crate::tr::sftp::TREE_LIMIT.get())
}

fn stale(path: &Path) -> io::Error {
    io::Error::other(messages::stale_path(&path.display()))
}

fn private(name: &OsStr) -> bool {
    let name = name.as_encoded_bytes();
    name.eq_ignore_ascii_case(b".git")
        || name
            .get(..6)
            .is_some_and(|s| s.eq_ignore_ascii_case(b".rove-"))
}

fn classify(pair: &[Option<Revision>; 2]) -> Status {
    use Node::*;
    let [a, b] = pair.map(|v| v.map(|file| file.meta.node));
    match (a, b) {
        (Some(Link | Other), _) | (_, Some(Link | Other)) => Status::Skipped,
        (Some(_), None) => Status::LocalOnly,
        (None, Some(_)) => Status::RemoteOnly,
        (Some(Directory), Some(Directory)) => Status::Same,
        (Some(File(_)), Some(File(_))) if pair[0].unwrap().digest == pair[1].unwrap().digest => {
            Status::Same
        }
        (Some(File(_)), Some(File(_))) => Status::Different,
        _ => Status::Conflict,
    }
}

impl Snapshot {
    pub(crate) fn scan(
        client: Sftp,
        local: PathBuf,
        remote: PathBuf,
        hidden: bool,
        cancel: &AtomicBool,
        mut update: impl FnMut(Progress),
    ) -> io::Result<Self> {
        check(cancel)?;
        for root in [&local, &remote] {
            remote_path(root)?;
            if root.iter().any(private) {
                return Err(invalid(text::PRIVATE_ROOT.get()));
            }
        }
        let connection = Connection {
            client: &client,
            cancel,
        };
        let left = Directory::open(&local, false, connection)?;
        let right = Directory::open(&remote, true, connection)?;
        let ids = [left.meta, right.meta];
        let mut scan = Scan {
            connection,
            hidden,
            update: &mut update,
            progress: Progress::default(),
            bytes_left: MAX_PATH_BYTES,
            entries_left: MAX_ENTRIES,
            entries: BTreeMap::new(),
        };
        scan.walk(Path::new(""), [Some(left), Some(right)], 0)?;
        check(cancel)?;
        let entries = scan.entries;
        let rows = entries
            .iter()
            .map(|(path, pair)| {
                let [local, remote] = pair.map(|v| v.map(|entry| entry.meta.node));
                Row {
                    relative: path.clone(),
                    local,
                    remote,
                    status: classify(pair),
                }
            })
            .collect();
        Ok(Self {
            rows,
            index: Arc::new(Index {
                client,
                roots: [local, remote],
                ids,
                entries,
            }),
        })
    }

    pub(crate) fn plan(&self, upload: bool) -> Plan {
        let mut items = Vec::new();
        let mut folders = BTreeMap::new();
        let mut parents = Vec::new();
        for (path, pair) in &self.index.entries {
            if let Some(item) = item_for(path, pair, upload) {
                parents.push(path.parent().and_then(|p| folders.get(p)).copied());
                if item.kind == Kind::Directory {
                    folders.insert(path.as_path(), items.len());
                }
                items.push(item);
            }
        }
        Plan {
            upload,
            local: self.index.roots[LOCAL].clone(),
            remote: self.index.roots[REMOTE].clone(),
            items,
            parents,
            index: self.index.clone(),
        }
    }
}

fn item_for(path: &Path, pair: &[Option<Revision>; 2], upload: bool) -> Option<Item> {
    let source = if upload { LOCAL } else { REMOTE };
    let (kind, bytes) = match (
        pair[source]?.meta.node,
        pair[1 - source].map(|r| r.meta.node),
    ) {
        (Node::Directory, None) => (Kind::Directory, 0),
        (Node::File(size), None) => (Kind::Copy, size),
        (Node::File(size), Some(Node::File(_))) if classify(pair) == Status::Different => {
            (Kind::Replace, size)
        }
        _ => return None,
    };
    Some(Item {
        path: path.to_owned(),
        kind,
        bytes,
    })
}

impl Plan {
    pub(crate) fn local_id(&self) -> crate::operations::volume::Id {
        // The local scan always pins a directory before constructing a plan.
        self.index.ids[LOCAL]
            .id
            .expect("local directory has an inode")
    }

    pub(crate) fn session(&self) -> &Sftp {
        &self.index.client
    }

    pub(crate) fn select_dependencies(&self, selected: &mut [bool]) {
        if selected.len() != self.items.len() {
            return;
        }
        for i in (0..selected.len()).rev() {
            if selected[i]
                && let Some(parent) = self.parents[i]
            {
                selected[parent] = true;
            }
        }
    }

    pub(crate) fn toggle(&self, selected: &mut [bool], index: usize) {
        if selected.len() != self.items.len() || index >= selected.len() {
            return;
        }
        let value = !selected[index];
        let prefix = &self.items[index].path;
        // The native component order keeps every subtree contiguous.
        for (item, flag) in self.items[index..].iter().zip(&mut selected[index..]) {
            if !item.path.starts_with(prefix) {
                break;
            }
            *flag = value;
        }
        self.select_dependencies(selected);
    }
}

struct Scan<'a> {
    connection: Connection<'a>,
    hidden: bool,
    update: &'a mut dyn FnMut(Progress),
    progress: Progress,
    bytes_left: usize,
    entries_left: usize,
    entries: BTreeMap<PathBuf, [Option<Revision>; 2]>,
}

impl Scan<'_> {
    fn walk(
        &mut self,
        parent: &Path,
        dirs: [Option<Directory>; 2],
        depth: usize,
    ) -> io::Result<()> {
        if depth > MAX_DEPTH {
            return Err(limit());
        }
        let cx = self.connection;
        let mut names = BTreeMap::new();
        for (i, directory) in dirs.iter().enumerate() {
            let Some(directory) = directory else { continue };
            directory.for_each_name(cx, |name, listing| {
                check(cx.cancel)?;
                if private(name) || (!self.hidden && name.as_encoded_bytes().starts_with(b".")) {
                    return Ok(());
                }
                if !name
                    .to_str()
                    .is_some_and(|s| !s.chars().any(char::is_control))
                {
                    return Err(invalid(text::UNSAFE_NAME.get()));
                }
                if !names.contains_key(name) {
                    self.entries_left = self.entries_left.checked_sub(1).ok_or_else(limit)?;
                    self.bytes_left = self
                        .bytes_left
                        .checked_sub(parent.as_os_str().len() + name.len() + 1)
                        .ok_or_else(limit)?;
                }
                let entry = if let Some(attrs) = listing {
                    Meta::remote(attrs, &directory.path.join(name))?
                } else {
                    directory
                        .lookup(name, cx)?
                        .ok_or_else(|| stale(&directory.path.join(name)))?
                };
                names.entry(name.to_owned()).or_insert([None; 2])[i] = Some(Revision::from(entry));
                Ok(())
            })?;
        }
        for (name, mut pair) in names {
            check(cx.cancel)?;
            let relative = parent.join(&name);
            if pair[LOCAL].is_none()
                && let Some(local) = &dirs[LOCAL]
                && local.lookup(&name, cx)?.is_some()
            {
                // A different spelling can alias an existing name on a folding volume.
                return Err(stale(&relative));
            }
            let status = classify(&pair);
            if !matches!(status, Status::Conflict | Status::Skipped) {
                let mut children = [None, None];
                for (i, entry) in pair.iter_mut().enumerate() {
                    let Some(rev) = entry else { continue };
                    let dir = dirs[i].as_ref().unwrap();
                    match rev.meta.node {
                        Node::File(_) => {
                            rev.digest = Some(dir.read(&name, rev.meta, cx, |data| {
                                self.progress.bytes =
                                    self.progress.bytes.saturating_add(data.len() as u64);
                                (self.update)(self.progress);
                                check(cx.cancel)
                            })?);
                        }
                        Node::Directory => children[i] = Some(dir.child(&name, rev.meta, cx)?),
                        _ => unreachable!(),
                    }
                }
                if children.iter().any(Option::is_some) {
                    self.walk(&relative, children, depth + 1)?;
                }
            }
            self.entries.insert(relative, pair);
            self.progress.scanned += 1;
            (self.update)(self.progress);
        }
        for directory in dirs.iter().flatten() {
            directory.check_stable(cx)?;
        }
        Ok(())
    }
}
