//! F6 bridges two independently mutable namespaces. Check all names before
//! switching ZIPs, then use exclusive renames or system Trash for the other
//! side. Neither rollback nor Undo unlinks the user's only remaining copy.
use super::{Archive, Extraction, Stamp, changed, check, invalid, rewrite, source_file};
use crate::{
    operations::{
        SourceIds,
        journal::Stamp as Tree,
        volume::{self, Id},
    },
    platform::{fs as at, trash},
    tr::{zip_engine as words, zip_transfer as text},
};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

static COMMIT: AtomicBool = AtomicBool::new(false);

fn stale() -> io::Error {
    invalid(words::STALE_SOURCE.get())
}
fn kept(path: &Path) -> io::Error {
    io::Error::other(text::partial(&path.display()))
}

pub(crate) enum Transfer {
    Import {
        sources: Vec<PathBuf>,
        directory: PathBuf,
        ids: SourceIds,
    },
    Export {
        paths: Vec<PathBuf>,
        destination: PathBuf,
        id: Id,
    },
}

pub(crate) struct Prepared {
    ready: Stamp,
    work: Work,
}

enum Work {
    Import(Vec<Item>),
    Export {
        pending: Vec<(Item, Site)>,
        stage: Extraction,
    },
}

pub(crate) struct Undo {
    actions: Vec<Restore>,
}

enum Restore {
    Original { trash: Item, site: Site },
    Extracted(Item),
}

#[derive(Clone)]
struct Site {
    path: PathBuf,
    parent: Id,
}

impl Site {
    fn new(path: PathBuf) -> io::Result<Self> {
        if !path.is_absolute() || path.file_name().is_none() {
            return Err(stale());
        }
        let parent = volume::identity(path.parent().ok_or_else(stale)?)?;
        Ok(Self { path, parent })
    }
    fn pin(&self) -> io::Result<File> {
        let directory = self.path.parent().ok_or_else(stale)?;
        let held = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY | libc::O_NONBLOCK)
            .open(directory)?;
        let meta = held.metadata()?;
        if (meta.dev(), meta.ino()) != self.parent {
            return Err(stale());
        }
        Ok(held)
    }
    fn name(&self) -> io::Result<std::ffi::CString> {
        at::c_path(Path::new(self.path.file_name().ok_or_else(stale)?))
    }
    fn vacant(&self) -> io::Result<File> {
        let held = self.pin()?;
        if at::lookup_at(&held, &self.name()?)?.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                text::exists(&self.path.display()),
            ));
        }
        Ok(held)
    }
}

struct Item {
    site: Site,
    stamp: Tree,
}

impl Item {
    fn capture(path: &Path, cancel: &AtomicBool) -> io::Result<Self> {
        check(cancel)?;
        let site = Site::new(path.to_owned())?;
        let stamp = Tree::for_queue(path, true, cancel)?;
        if !stamp.valid_source(true) {
            return Err(stale());
        }
        Ok(Self { site, stamp })
    }

    fn verify(&self, cancel: &AtomicBool) -> io::Result<File> {
        check(cancel)?;
        let held = self.site.pin()?;
        if self.stamp != Tree::for_queue(&self.site.path, true, cancel)? {
            return Err(stale());
        }
        Ok(held)
    }

    fn relocated(&self, site: Site) -> io::Result<Self> {
        let moved = Self::capture(&site.path, &COMMIT).map_err(|_| kept(&site.path))?;
        if !self.stamp.matches_move(&site.path) || moved.stamp.identity() != self.stamp.identity() {
            return Err(kept(&site.path));
        }
        Ok(moved)
    }

    fn move_to(&self, site: Site) -> io::Result<Self> {
        let dest = site.vacant()?;
        let from = self.verify(&COMMIT)?;
        at::rename_at(
            &from,
            &self.site.name()?,
            &dest,
            &site.name()?,
            at::Rename::Exclusive,
        )?;
        self.relocated(site)
    }

    fn recycle(&self) -> io::Result<Self> {
        let path = &self.site.path;
        let trashed = trash::recycle_guarded(path, path, || self.verify(&COMMIT).map(|_| ()))?
            .ok_or_else(|| io::Error::other(text::TRASH_UNAVAILABLE.get()))?;
        let target = Site::new(trashed.clone()).map_err(|_| kept(&trashed))?;
        self.relocated(target)
    }
}

impl Transfer {
    // Bind both halves of F6 to the same selection. A move must never be
    // paired with an unrelated rewrite, even if its filenames already exist.
    pub(super) fn matches(&self, change: &rewrite::Change) -> bool {
        match (self, change) {
            (
                Self::Import {
                    directory, sources, ..
                },
                rewrite::Change::Add {
                    directory: into,
                    sources: local,
                },
            ) => directory == into && sources == local,
            (Self::Export { paths, .. }, rewrite::Change::Remove(entries)) => paths == entries,
            _ => false,
        }
    }

    pub(crate) fn prepare(
        self,
        archive: &Archive,
        ready: &Archive,
        cancel: &AtomicBool,
    ) -> io::Result<Prepared> {
        check(cancel)?;
        if !archive.writable() || !ready.writable() {
            return Err(invalid(words::UNSUPPORTED.get()));
        }
        let work = match self {
            Self::Import {
                sources,
                directory,
                ids,
            } => {
                let mut originals = Vec::new();
                // Pin identity and recursive fingerprints on both sides of
                // the byte comparison. A new descendant must stay local.
                for path in &sources {
                    let item = Item::capture(path, cancel)?;
                    if ids.get(path) != Some(&item.stamp.identity()) {
                        return Err(stale());
                    }
                    originals.push(item);
                }
                rewrite::verify_added(ready, &directory, &sources, cancel)?;
                for item in &originals {
                    item.verify(cancel)?;
                }
                Work::Import(originals)
            }
            Self::Export {
                paths,
                destination,
                id,
            } => {
                let dir = destination.canonicalize()?;
                if volume::identity(&dir)? != id {
                    return Err(stale());
                }
                let prefix = paths.first().and_then(|p| p.parent()).ok_or_else(stale)?;
                let mut targets = Vec::new();
                for path in &paths {
                    check(cancel)?;
                    if path.parent() != Some(prefix) || ready.index.members.contains_key(path) {
                        return Err(stale());
                    }
                    let site = Site {
                        path: dir.join(path.file_name().ok_or_else(stale)?),
                        parent: id,
                    };
                    site.vacant()?;
                    targets.push(site);
                }
                // Place each stage on the destination volume. It remains
                // private until the caller has retained the original ZIP.
                let stage = archive.materialize_in(&paths, &dir, cancel)?;
                if stage.paths.len() != targets.len() {
                    return Err(stale());
                }
                let mut pending = Vec::new();
                for (path, target) in stage.paths.iter().zip(targets) {
                    pending.push((Item::capture(path, cancel)?, target));
                }
                rewrite::verify_added(archive, prefix, &stage.paths, cancel)?;
                Work::Export { pending, stage }
            }
        };
        archive.verify(&source_file(archive.path())?)?;
        ready.verify(&source_file(ready.path())?)?;
        Ok(Prepared {
            work,
            ready: ready.stamp.clone(),
        })
    }
}

impl Prepared {
    // After publication, finish or roll back the entire side operation.
    // The caller handles the ZIP exchange on any error returned here.
    pub(super) fn finish(self, published: &Archive, protect: impl FnOnce()) -> io::Result<Undo> {
        self.finish_with(published, protect, Item::recycle)
    }

    fn finish_with(
        self,
        published: &Archive,
        protect: impl FnOnce(),
        recycle: impl Fn(&Item) -> io::Result<Item>,
    ) -> io::Result<Undo> {
        let installed = source_file(published.path())?;
        let stamp = &published.stamp;
        if (stamp.dev, stamp.inode, stamp.modified, stamp.len)
            != (
                self.ready.dev,
                self.ready.inode,
                self.ready.modified,
                self.ready.len,
            )
        {
            return Err(changed());
        }
        published.verify(&installed)?;
        let mut undo = Undo {
            actions: Vec::new(),
        };
        let result = (|| {
            match self.work {
                Work::Import(sources) => {
                    for item in &sources {
                        item.verify(&COMMIT)?;
                    }
                    protect();
                    for item in sources {
                        published.verify(&installed)?;
                        let trash = recycle(&item)?;
                        undo.actions.push(Restore::Original {
                            trash,
                            site: item.site,
                        });
                    }
                }
                Work::Export { pending, stage } => {
                    for (item, target) in &pending {
                        item.verify(&COMMIT)?;
                        target.vacant()?;
                    }
                    protect();
                    for (item, target) in pending {
                        published.verify(&installed)?;
                        undo.actions.push(Restore::Extracted(item.move_to(target)?));
                    }
                    drop(stage);
                }
            }
            published.verify(&installed)
        })();
        if let Err(error) = result {
            undo.apply_with(&COMMIT, || {}, recycle)?;
            return Err(error);
        }
        Ok(undo)
    }
}

impl Undo {
    pub(super) fn apply(&mut self, cancel: &AtomicBool, protect: impl FnOnce()) -> io::Result<()> {
        self.apply_with(cancel, protect, Item::recycle)
    }

    fn apply_with(
        &mut self,
        cancel: &AtomicBool,
        protect: impl FnOnce(),
        recycle: impl Fn(&Item) -> io::Result<Item>,
    ) -> io::Result<()> {
        for action in &self.actions {
            match action {
                Restore::Original { trash, site } => {
                    trash.verify(cancel)?;
                    site.vacant()?;
                }
                Restore::Extracted(item) => {
                    item.verify(cancel)?;
                }
            }
        }
        // Once one name moves, finish the whole commit. A late cancellation
        // must not strand half a selection between Trash, disk and the ZIP.
        check(cancel)?;
        protect();
        while let Some(action) = self.actions.last() {
            match action {
                Restore::Original { trash, site } => {
                    trash.move_to(site.clone())?;
                    #[cfg(target_os = "linux")]
                    trash::forget(&trash.site.path, trash.stamp.identity());
                }
                Restore::Extracted(item) => {
                    // A later failure exchanging the ZIP still leaves the
                    // exported data recoverable in the user's system Trash.
                    recycle(item)?;
                }
            }
            self.actions.pop();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
