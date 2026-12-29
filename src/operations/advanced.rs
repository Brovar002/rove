//! File-granular F5/F6 plans. A folder merge never authorizes replacing a
//! whole subtree. In particular a filtered move only consumes selected leaves.
use super::*;
use crate::platform::fs::{self as at, CopyMode, copy_file};
use crate::tr::{local_extra, operations as text};
use std::collections::HashSet;

pub(super) struct Settings {
    pub(super) skip_identical: bool,
    pub(super) resume: Option<recovery::ResumeIndex>,
}

fn stale() -> io::Error {
    io::Error::other(text::SOURCE_REPLACED.get())
}

pub(super) fn scan(
    path: &Path,
    root: &Fingerprint,
    shared: &Shared,
    options: &Options,
) -> io::Result<Manifest> {
    let mut result = Manifest::new();
    let mut pending = vec![PathBuf::new()];
    let mut retained = HashSet::new();
    let mut skipped = 0;
    while let Some(relative) = pending.pop() {
        shared.checkpoint();
        shared.check_cancelled()?;
        let current = manifest_path(path, &relative);
        let fp = fingerprint(&current)?;
        if relative.as_os_str().is_empty() && fp != *root {
            return Err(stale());
        }
        let name = if relative.as_os_str().is_empty() {
            Path::new(path.file_name().unwrap())
        } else {
            &relative
        };
        if fp.is_directory() {
            if options.excludes_dir(name) {
                skipped += 1;
                continue;
            }
            if current.canonicalize()? != current || fingerprint(&current)? != fp {
                return Err(stale());
            }
            for entry in fs::read_dir(&current)? {
                shared.check_cancelled()?;
                if result.len() + pending.len() >= journal::MAX_SNAPSHOT {
                    return Err(invalid(crate::tr::file_fixes::TOO_MANY.get()));
                }
                pending.push(relative.join(entry?.file_name()));
            }
        } else {
            if !options.includes(name) {
                skipped += 1;
                continue;
            }
            if !fp.is_file() && fp.mode & mode_bits(libc::S_IFMT) != mode_bits(libc::S_IFLNK) {
                return Err(invalid(text::unsupported_file_type(&current.display())));
            }
            if options.filtered() {
                for ancestor in relative.ancestors().skip(1) {
                    if !retained.insert(ancestor.to_owned()) {
                        break;
                    }
                }
            }
        }
        result.insert(relative, fp);
    }
    if options.filtered() {
        result.retain(|path, fp| !fp.is_directory() || retained.contains(path));
    }
    shared.lock().snapshot.skipped_items += skipped.max(usize::from(result.is_empty()));
    Ok(result)
}

pub(super) fn check_parents(source: &Source, folder: &volume::Destination) -> io::Result<()> {
    let parent = source.path.parent().ok_or_else(stale)?;
    if parent.canonicalize()? != parent {
        return Err(stale());
    }
    if folder.path.canonicalize()? != folder.path {
        return Err(io::Error::other(text::DESTINATION_REPLACED.get()));
    }
    Ok(())
}

pub(super) fn check_collision(target: &Path, source: &Source) -> io::Result<()> {
    if let Some(fp) = optional_fingerprint(target)?
        && (fp.is_directory() || source.manifest[Path::new("")].is_directory())
    {
        return Err(invalid(local_extra::merge_blocked(&target.display())));
    }
    Ok(())
}

fn id(fp: &Fingerprint) -> volume::Id {
    (fp.device, fp.inode)
}

// Keep the identity of both parents across pauses and conflict prompts. A
// pre-existing destination directory retains all of its own attributes.
struct Directory {
    from: PathBuf,
    expected: volume::Id,
    to: volume::Destination,
    created: Option<(volume::Id, SystemTime)>,
}

impl Directory {
    fn open(
        from: PathBuf,
        expected: &Fingerprint,
        parent: &volume::Destination,
        shared: &Shared,
    ) -> io::Result<Self> {
        let name = from.file_name().unwrap();
        let target = parent.path.join(name);
        let modified = fs::symlink_metadata(&from)?.modified()?;
        parent.check()?;
        let (fp, new) = match optional_fingerprint(&target)? {
            Some(fp) if fp.is_directory() => (fp, false),
            Some(_) => return Err(invalid(local_extra::merge_blocked(&target.display()))),
            None => {
                let pinned = parent.pin()?;
                let leaf = at::c_path(Path::new(name))?;
                at::mkdir_at(&pinned, &leaf, 0o700)?;
                let child = at::open_at(&pinned, &leaf, libc::O_RDONLY | libc::O_DIRECTORY, 0)?;
                let fp = Fingerprint::from_metadata(&child.metadata()?);
                parent.check()?;
                if !fp.is_directory() || !fp.same_object(&fingerprint(&target)?) {
                    return Err(io::Error::other(text::DESTINATION_REPLACED.get()));
                }
                shared.remember_directory(&target, id(&fp));
                (fp, true)
            }
        };
        let to =
            volume::Destination::open(&target, Some(volume::Expected::Listed(id(&fp))), shared)?;
        if to.path != target || to.path.starts_with(&from) || from.starts_with(&to.path) {
            return Err(io::Error::other(text::DESTINATION_REPLACED.get()));
        }
        Ok(Self {
            from,
            expected: id(expected),
            to,
            created: new.then_some((id(&fp), modified)),
        })
    }

    fn check(&self) -> io::Result<()> {
        self.to.check()?;
        let source = fingerprint(&self.from)?;
        if !source.is_directory()
            || id(&source) != self.expected
            || self.from.canonicalize()? != self.from
        {
            return Err(stale());
        }
        Ok(())
    }

    fn finish(&self) -> io::Result<()> {
        if let Some((dest, modified)) = self.created {
            self.check()?;
            let src = recovery::pinned_directory(&self.from, self.expected)?;
            let dst = recovery::pinned_directory(&self.to.path, dest)?;
            copy_file(&src, &dst, CopyMode::Metadata)?;
            // F6 updates the source folder mtime as each child leaves.
            if src.metadata()?.modified()? != modified {
                dst.set_modified(modified)?;
            }
        }
        Ok(())
    }
}

pub(super) fn run(
    sources: Vec<Source>,
    folder: &volume::Destination,
    kind: OperationKind,
    shared: &Shared,
    trash: &TrashHandler,
    options: &Options,
) -> io::Result<()> {
    let count = sources.iter().map(|s| s.manifest.len()).sum::<usize>();
    check_action_count(kind, count)?;
    {
        let mut state = shared.lock();
        state.snapshot.completed_items = state.snapshot.skipped_items;
        state.snapshot.total_items = state.snapshot.skipped_items + count;
    }
    let mut settings = Settings {
        skip_identical: options.skip_identical,
        resume: options
            .resume
            .then(|| recovery::ResumeIndex::load(shared))
            .transpose()?,
    };
    let mut links = HashMap::<volume::Id, Fingerprint>::new();
    for source in sources {
        if !source.full_manifest {
            shared.checkpoint();
            shared.check_cancelled()?;
            shared.lock().snapshot.current_path = Some(source.path.clone());
            let moved = transfer(&source, folder, kind, shared, trash, Some(&mut settings))?;
            let mut state = shared.lock();
            state.snapshot.completed_items += 1;
            state.snapshot.published_items += usize::from(moved.is_some());
            continue;
        }
        let mut dirs = Vec::<Directory>::new();
        for (relative, mut expected) in source.manifest {
            shared.checkpoint();
            shared.check_cancelled()?;
            folder.check()?;
            let path = manifest_path(&source.path, &relative);
            shared.lock().snapshot.current_path = Some(path.clone());
            // BTreeMap sorts complete components. Once a path no longer lies
            // under the last directory, all that directory's children are done.
            while let Some(dir) = dirs.last() {
                if path.starts_with(&dir.from) {
                    break;
                }
                dirs.pop().unwrap().finish()?;
            }
            let parent = if let Some(dir) = dirs.last() {
                if path.parent() != Some(&dir.from) {
                    return Err(stale());
                }
                dir.check()?;
                &dir.to
            } else {
                if !relative.as_os_str().is_empty() {
                    return Err(stale());
                }
                folder
            };
            let identity = id(&expected);
            if let Some(after) = links.get(&identity)
                && expected.same_after_rename(after)
            {
                expected.changed = after.changed;
            }
            if fingerprint(&path)? != expected {
                return Err(stale());
            }
            if expected.is_directory() {
                let dir = Directory::open(path, &expected, parent, shared)?;
                if dir.created.is_some() {
                    shared.lock().snapshot.published_items += 1;
                }
                dirs.push(dir);
            } else {
                let (before, skips) = {
                    let state = shared.lock();
                    (state.snapshot.completed_bytes, state.snapshot.skipped_items)
                };
                let bytes = if expected.is_file() { expected.size } else { 0 };
                let item = Source {
                    path,
                    manifest: Manifest::from([(PathBuf::new(), expected)]),
                    bytes,
                    full_manifest: true,
                };
                let moved = transfer(&item, parent, kind, shared, trash, Some(&mut settings))?;
                if let Some(path) = moved
                    && let Ok(now) = fingerprint(&path)
                    && now.is_file()
                    && item.manifest[Path::new("")].same_after_rename(&now)
                {
                    links.insert(identity, now);
                }
                let mut state = shared.lock();
                if state.snapshot.skipped_items == skips {
                    state.snapshot.published_items += 1;
                }
                state.snapshot.completed_bytes = before.saturating_add(bytes);
            }
            shared.lock().snapshot.completed_items += 1;
        }
        while let Some(dir) = dirs.pop() {
            dir.finish()?;
        }
    }
    Ok(())
}
