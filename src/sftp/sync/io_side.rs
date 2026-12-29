//! The local side uses one-component operations on held directories. SFTP v3
//! has no openat. Validate canonical parents and handle attributes around I/O.
//! Release the wire lock between requests, including during progress callbacks.
use super::{CLEANUP, Node, Sftp, check, stale, text};
use crate::platform::fs;
use crate::sftp::{CHUNK, Wire, remote_entry, wire::Attr};
use sha2::{Digest, Sha256};
use std::ffi::OsStr;
use std::fs::{File, Metadata, Permissions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::{MutexGuard, atomic::AtomicBool};

#[derive(Clone, Copy)]
pub(super) struct Connection<'a> {
    pub client: &'a Sftp,
    pub cancel: &'a AtomicBool,
}

impl<'a> Connection<'a> {
    fn lock(self) -> io::Result<MutexGuard<'a, Wire>> {
        self.client.lock(self.cancel)
    }
    pub fn cleanup(self) -> Self {
        Self {
            cancel: &CLEANUP,
            ..self
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Meta {
    pub node: Node,
    pub(super) id: Option<(u64, u64)>,
    owner: (u32, u32),
    mode: u32,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl Meta {
    fn new(mode: u32, size: u64, owner: (u32, u32), modified: (i64, i64)) -> Self {
        let node = match mode & 0o170000 {
            0o100000 => Node::File(size),
            0o040000 => Node::Directory,
            0o120000 => Node::Link,
            _ => Node::Other,
        };
        Self {
            node,
            id: None,
            owner,
            mode,
            modified,
            changed: (0, 0),
        }
    }

    fn from_metadata(m: &Metadata) -> Self {
        Self {
            id: Some((m.dev(), m.ino())),
            changed: (m.ctime(), m.ctime_nsec()),
            ..Self::new(
                m.mode(),
                m.len(),
                (m.uid(), m.gid()),
                (m.mtime(), m.mtime_nsec()),
            )
        }
    }

    fn local(m: libc::stat) -> Self {
        Self {
            id: Some((fs::device_number(m.st_dev), m.st_ino)),
            changed: (m.st_ctime, m.st_ctime_nsec),
            ..Self::new(
                fs::mode_bits(m.st_mode),
                m.st_size as u64,
                (m.st_uid, m.st_gid),
                (m.st_mtime, m.st_mtime_nsec),
            )
        }
    }

    pub(super) fn remote(m: Attr, path: &Path) -> io::Result<Self> {
        let mode = m.mode.ok_or_else(|| stale(path))?;
        let owner = m.owner.ok_or_else(|| stale(path))?;
        let modified = m.mtime.ok_or_else(|| stale(path))?;
        let size = if m.is_file() {
            m.size.ok_or_else(|| stale(path))?
        } else {
            0
        };
        Ok(Self::new(mode, size, owner, (i64::from(modified), 0)))
    }

    pub fn same_directory(self, other: Self) -> bool {
        self.node == Node::Directory
            && other.node == Node::Directory
            && self.id == other.id
            && self.mode == other.mode
            && self.owner == other.owner
    }

    fn after_move(mut self, other: Self) -> bool {
        // A rename updates st_ctime on the local filesystem.
        self.changed = other.changed;
        self == other
    }
}

type Hash = [u8; 32];

#[derive(Clone, Copy, Eq, PartialEq, Debug)]
pub(super) struct Revision {
    pub meta: Meta,
    pub digest: Option<Hash>,
}

impl From<Meta> for Revision {
    fn from(meta: Meta) -> Self {
        Self { meta, digest: None }
    }
}

const DIR: i32 = libc::O_RDONLY | libc::O_DIRECTORY;
pub(super) struct Directory {
    pub path: PathBuf,
    file: Option<File>,
    pub meta: Meta,
}

fn local_root(path: &Path) -> io::Result<File> {
    if !path.is_absolute() {
        return Err(stale(path));
    }
    let mut folder = File::open("/")?;
    for component in path.components() {
        match component {
            Component::RootDir => {}
            Component::Normal(name) => {
                folder = fs::open_at(&folder, &fs::c_path(Path::new(name))?, DIR, 0)?
            }
            _ => return Err(stale(path)),
        }
    }
    Ok(folder)
}

fn remote_dir(path: &Path, cx: Connection<'_>) -> io::Result<Meta> {
    let mut wire = cx.lock()?;
    let attr = wire.stat(path, cx.cancel)?;
    if !attr.is_dir() || wire.realpath(path, cx.cancel)? != path {
        return Err(stale(path));
    }
    Meta::remote(attr, path)
}

impl Directory {
    pub fn open(path: &Path, remote: bool, cx: Connection<'_>) -> io::Result<Self> {
        check(cx.cancel)?;
        if remote {
            let meta = remote_dir(path, cx)?;
            Ok(Self {
                path: path.to_owned(),
                file: None,
                meta,
            })
        } else {
            let file = local_root(path)?;
            let meta = Meta::from_metadata(&file.metadata()?);
            Ok(Self {
                path: path.to_owned(),
                file: Some(file),
                meta,
            })
        }
    }

    fn current(&self, cx: Connection<'_>) -> io::Result<Meta> {
        check(cx.cancel)?;
        if self.file.is_some() {
            Ok(Meta::from_metadata(&local_root(&self.path)?.metadata()?))
        } else {
            remote_dir(&self.path, cx)
        }
    }

    pub fn check_stable(&self, cx: Connection<'_>) -> io::Result<()> {
        if self.meta != self.current(cx)? {
            return Err(stale(&self.path));
        }
        Ok(())
    }

    pub fn verify(&self, cx: Connection<'_>) -> io::Result<()> {
        if !self.meta.same_directory(self.current(cx)?) {
            return Err(stale(&self.path));
        }
        Ok(())
    }

    pub fn child(&self, name: &OsStr, expected: Meta, cx: Connection<'_>) -> io::Result<Self> {
        check(cx.cancel)?;
        let path = self.path.join(name);
        let child = if let Some(parent) = &self.file {
            let file = fs::open_at(parent, &fs::c_path(Path::new(name))?, DIR, 0)?;
            Self {
                path,
                meta: Meta::from_metadata(&file.metadata()?),
                file: Some(file),
            }
        } else {
            remote_entry(&path)?;
            Self::open(&path, true, cx)?
        };
        if !expected.same_directory(child.meta) {
            return Err(stale(&child.path));
        }
        Ok(child)
    }

    pub fn for_each_name(
        &self,
        cx: Connection<'_>,
        mut visit: impl FnMut(&OsStr, Option<Attr>) -> io::Result<()>,
    ) -> io::Result<()> {
        if let Some(file) = &self.file {
            fs::for_each_name(file, |name| visit(name, None))
        } else {
            let entries = cx.lock()?.list(&self.path, cx.cancel)?;
            for (name, attrs) in entries {
                remote_entry(&self.path.join(&name))?;
                visit(&name, Some(attrs))?;
            }
            Ok(())
        }
    }

    pub fn lookup(&self, name: &OsStr, cx: Connection<'_>) -> io::Result<Option<Meta>> {
        check(cx.cancel)?;
        if let Some(parent) = &self.file {
            return Ok(fs::lookup_at(parent, &fs::c_path(Path::new(name))?)?.map(Meta::local));
        }
        let path = self.path.join(name);
        remote_entry(&path)?;
        match cx.lock()?.stat(&path, cx.cancel) {
            Ok(attr) => Ok(Some(Meta::remote(attr, &path)?)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub fn mkdir(&self, name: &OsStr, cx: Connection<'_>) -> io::Result<Meta> {
        self.verify(cx)?;
        let path = self.path.join(name);
        if let Some(parent) = &self.file {
            fs::mkdir_at(parent, &fs::c_path(Path::new(name))?, 0o700)?;
        } else {
            remote_entry(&path)?;
            cx.lock()?.mkdir(&path, cx.cancel)?;
        }
        let attr = self.lookup(name, cx)?.ok_or_else(|| stale(&path))?;
        if attr.node != Node::Directory || attr.mode & 0o777 != 0o700 {
            return Err(stale(&path));
        }
        Ok(attr)
    }

    pub fn rename(
        &self,
        name: &OsStr,
        to: &Self,
        new: &OsStr,
        swap: bool,
        cx: Connection<'_>,
    ) -> io::Result<()> {
        self.verify(cx)?;
        to.verify(cx)?;
        match (&self.file, &to.file) {
            (Some(src), Some(dst)) => {
                let mode = if swap {
                    fs::Rename::Exchange
                } else {
                    fs::Rename::Exclusive
                };
                fs::rename_at(
                    src,
                    &fs::c_path(Path::new(name))?,
                    dst,
                    &fs::c_path(Path::new(new))?,
                    mode,
                )
            }
            (None, None) if !swap => {
                let from = self.path.join(name);
                let target = to.path.join(new);
                remote_entry(&from)?;
                remote_entry(&target)?;
                cx.lock()?.rename(&from, &target, cx.cancel)
            }
            _ => Err(stale(&self.path)),
        }
    }

    pub fn discard(&self, name: &OsStr, expected: Revision, cx: Connection<'_>) -> io::Result<()> {
        self.verify(cx)?;
        let dir = expected.meta.node == Node::Directory;
        if dir {
            if !self
                .lookup(name, cx)?
                .is_some_and(|meta| meta.same_directory(expected.meta))
            {
                return Err(stale(&self.path.join(name)));
            }
        } else {
            self.verify_file(name, expected, true, cx)?;
        }
        if let Some(parent) = &self.file {
            fs::unlink_at(parent, &fs::c_path(Path::new(name))?, dir)
        } else {
            cx.lock()?.discard(&self.path.join(name), dir)
        }
    }

    pub fn verify_file(
        &self,
        name: &OsStr,
        expected: Revision,
        moved: bool,
        cx: Connection<'_>,
    ) -> io::Result<()> {
        self.verify_progress(name, expected, moved, cx, |_| {})
    }

    pub fn verify_progress(
        &self,
        name: &OsStr,
        expected: Revision,
        moved: bool,
        cx: Connection<'_>,
        mut advance: impl FnMut(u64),
    ) -> io::Result<()> {
        let path = self.path.join(name);
        let meta = self.lookup(name, cx)?.ok_or_else(|| stale(&path))?;
        let unchanged = if moved {
            expected.meta.after_move(meta)
        } else {
            expected.meta == meta
        };
        if !unchanged
            || expected.digest
                != Some(self.read(name, meta, cx, |data| {
                    advance(data.len() as u64);
                    check(cx.cancel)
                })?)
        {
            return Err(stale(&path));
        }
        Ok(())
    }

    fn handle(&self, name: &OsStr, create: bool, cx: Connection<'_>) -> io::Result<Handle> {
        if let Some(parent) = &self.file {
            let flags = if create {
                libc::O_WRONLY | libc::O_EXCL | libc::O_CREAT
            } else {
                libc::O_RDONLY
            };
            return Ok(Handle::Local(fs::open_at(
                parent,
                &fs::c_path(Path::new(name))?,
                flags,
                0o600,
            )?));
        }
        let path = self.path.join(name);
        remote_entry(&path)?;
        let mut wire = cx.lock()?;
        if !create && wire.realpath(&path, cx.cancel)? != path {
            return Err(stale(&path));
        }
        Ok(Handle::Remote(wire.open(&path, create, false, cx.cancel)?))
    }

    pub fn read(
        &self,
        name: &OsStr,
        expected: Meta,
        cx: Connection<'_>,
        mut consume: impl FnMut(&[u8]) -> io::Result<()>,
    ) -> io::Result<Hash> {
        let path = self.path.join(name);
        let Node::File(size) = expected.node else {
            return Err(stale(&path));
        };
        let mut handle = self.handle(name, false, cx)?;
        let result = (|| {
            if handle.meta(cx, &path)? != expected {
                return Err(stale(&path));
            }
            let mut digest = Sha256::new();
            let mut offset = 0;
            let mut buffer = match &handle {
                Handle::Local(_) => vec![0; CHUNK.min(size as usize)],
                Handle::Remote(_) => Vec::new(),
            };
            // Some virtual files report zero length but emit data. Reject
            // these instead of publishing an empty replacement.
            if size == 0 {
                let empty = match &mut handle {
                    Handle::Local(file) => file.read(&mut [0_u8])? == 0,
                    Handle::Remote(id) => cx.lock()?.read(id, 0, cx.cancel)?.is_empty(),
                };
                if !empty {
                    return Err(stale(&path));
                }
            }
            while offset < size {
                check(cx.cancel)?;
                let packet;
                let data = match &mut handle {
                    Handle::Local(file) => {
                        let n = file.read(&mut buffer)?;
                        &buffer[..n]
                    }
                    Handle::Remote(id) => {
                        packet = cx.lock()?.read(id, offset, cx.cancel)?;
                        &packet[..]
                    }
                };
                if data.is_empty() || data.len() as u64 > size - offset {
                    return Err(stale(&path));
                }
                digest.update(data);
                consume(data)?;
                offset += data.len() as u64;
            }
            if handle.meta(cx, &path)? != expected || self.lookup(name, cx)? != Some(expected) {
                return Err(stale(&path));
            }
            Ok(digest.finalize().into())
        })();
        let closed = handle.close(cx);
        let hash = result?;
        closed?;
        Ok(hash)
    }

    pub fn stage(
        &self,
        name: &OsStr,
        content: Content<'_>,
        cx: Connection<'_>,
        mut progress: impl FnMut(u64),
    ) -> io::Result<Revision> {
        self.verify(cx)?;
        let path = self.path.join(name);
        if content
            .old
            .is_some_and(|old| old.meta.mode & 0o7000 != 0 || old.meta.mode & 0o200 == 0)
        {
            return Err(io::Error::other(text::PROTECTED_FILE.get()));
        }
        let mode = content.old.map_or_else(
            || {
                if content.source.meta.mode & 0o100 != 0 {
                    0o700
                } else {
                    0o600
                }
            },
            |old| old.meta.mode & 0o777,
        );
        if content.parent.lookup(content.name, cx)? != Some(content.source.meta) {
            return Err(stale(&content.parent.path.join(content.name)));
        }
        let mut output = self.handle(name, true, cx)?;
        // Track the exact prefix acknowledged by the writer so cleanup can
        // discard only our own partial file after an ordinary cancellation.
        let mut sent = 0;
        let mut written = Sha256::new();
        let result = (|| {
            let initial = output.meta(cx, &path)?;
            if initial.node != Node::File(0)
                || content
                    .old
                    .is_some_and(|old| old.meta.owner != initial.owner)
            {
                return Err(io::Error::other(text::PROTECTED_FILE.get()));
            }
            let digest = content
                .parent
                .read(content.name, content.source.meta, cx, |data| {
                    match &mut output {
                        Handle::Local(file) => file.write_all(data)?,
                        Handle::Remote(id) => cx.lock()?.write(id, sent, data, cx.cancel)?,
                    }
                    sent += data.len() as u64;
                    written.update(data);
                    progress(data.len() as u64);
                    check(cx.cancel)
                })?;
            if Some(digest) != content.source.digest {
                return Err(stale(&content.parent.path.join(content.name)));
            }
            match &output {
                Handle::Local(file) => {
                    if let Some(old) = content.old {
                        let parent = content.original_parent.ok_or_else(|| stale(&path))?;
                        let Handle::Local(original) = parent.handle(content.name, false, cx)?
                        else {
                            return Err(stale(&path));
                        };
                        if Meta::from_metadata(&original.metadata()?) != old.meta {
                            return Err(stale(&path));
                        }
                        // Follow the local editor policy for xattrs and ACLs.
                        // Never import special mode bits or a different owner.
                        fs::copy_file(&original, file, fs::CopyMode::AttributesAndAcl)?;
                        if Meta::from_metadata(&original.metadata()?) != old.meta
                            || parent.lookup(content.name, cx)? != Some(old.meta)
                        {
                            return Err(stale(&path));
                        }
                    }
                    file.set_permissions(Permissions::from_mode(mode))?;
                    file.sync_all()?;
                }
                Handle::Remote(id) => cx.lock()?.finish_edit(id, mode, cx.cancel)?,
            }
            Ok(())
        })();
        let cleanup = cx.cleanup();
        let last = output.meta(cleanup, &path);
        let closed = output.close(cx);
        let hash = written.finalize().into();
        if let Err(error) = result {
            if let Ok(meta) = last
                && meta.node == Node::File(sent)
            {
                let _ = self.discard(
                    name,
                    Revision {
                        meta,
                        digest: Some(hash),
                    },
                    cleanup,
                );
            }
            return Err(error);
        }
        closed?;
        let meta = last?;
        if meta.node != Node::File(sent)
            || meta.mode & 0o7777 != mode
            || content.old.is_some_and(|old| old.meta.owner != meta.owner)
            || Some(hash) != content.source.digest
        {
            return Err(stale(&path));
        }
        Ok(Revision {
            meta,
            digest: Some(hash),
        })
    }
}

pub(super) struct Content<'a> {
    pub original_parent: Option<&'a Directory>,
    pub parent: &'a Directory,
    pub name: &'a OsStr,
    pub source: Revision,
    pub old: Option<Revision>,
}

enum Handle {
    Local(File),
    Remote(Vec<u8>),
}

impl Handle {
    fn meta(&self, cx: Connection<'_>, path: &Path) -> io::Result<Meta> {
        match self {
            Self::Local(file) => Ok(Meta::from_metadata(&file.metadata()?)),
            Self::Remote(id) => Meta::remote(cx.lock()?.fstat(id, cx.cancel)?, path),
        }
    }
    fn close(self, cx: Connection<'_>) -> io::Result<()> {
        if let Self::Remote(id) = self {
            cx.cleanup().lock()?.close(&id)?;
        }
        Ok(())
    }
}
