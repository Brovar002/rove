//! F12 keeps only the intent of a remote operation. Restoring it cannot
//! start a transport. The user reconnects both panes before the usual review.
use super::{Native, RemoteCopy, Retry, Source, Work};
use crate::{
    operations::volume,
    remote::profiles,
    sftp::{Login, relay},
    tr,
};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

#[cfg(test)]
mod tests;

const MAX_ROOTS: usize = 4096;

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Remote(Job);

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Job {
    Transfer {
        server: Site,
        local: Native,
        local_id: volume::Id,
        upload: bool,
        rows: Vec<Listing>,
    },
    Relay {
        from: Site,
        to: Site,
        rows: Vec<Listing>,
    },
    // Never persist the selected replacements or other sync decisions.
    Sync {
        server: Site,
        local: Native,
        local_id: volume::Id,
        upload: bool,
    },
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Site {
    authority: String,
    login: Login,
    folder: Native,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Listing {
    path: Native,
    id: Option<volume::Id>,
    mode: u32,
    size: u64,
    modified: Timestamp,
}

// serde's SystemTime format excludes local files from before 1970.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Timestamp {
    Before(Duration),
    Since(Duration),
}

fn changed() -> io::Error {
    io::Error::other(tr::relay_extra::CHANGED.get())
}

fn absolute(path: &Path) -> io::Result<()> {
    let bytes = path.as_os_str().as_encoded_bytes();
    if bytes.len() > 4096
        || bytes.contains(&0)
        || !path.is_absolute()
        || path.components().any(|c| matches!(c, Component::ParentDir))
        || path.components().collect::<PathBuf>().as_os_str() != path.as_os_str()
    {
        return Err(changed());
    }
    Ok(())
}

impl Site {
    fn new(authority: &str, login: &Login, folder: &Path) -> io::Result<Self> {
        let site = Self {
            authority: authority.into(),
            login: login.clone(),
            folder: Native(folder.to_owned()),
        };
        site.check()?;
        Ok(site)
    }

    fn check(&self) -> io::Result<()> {
        if !profiles::valid_authority(&self.authority) || self.login.validate().is_err() {
            return Err(changed());
        }
        absolute(&self.folder.0)
    }

    fn parts(&self) -> (String, Login, PathBuf) {
        (
            self.authority.clone(),
            self.login.clone(),
            self.folder.0.clone(),
        )
    }
}

impl Listing {
    fn capture(path: &Path, source: &Source) -> io::Result<Self> {
        let mode = source.mode.ok_or_else(changed)?;
        if source.directory != (mode & 0o170000 == 0o040000) {
            return Err(changed());
        }
        let modified = match source
            .modified
            .ok_or_else(changed)?
            .duration_since(UNIX_EPOCH)
        {
            Ok(delta) => Timestamp::Since(delta),
            Err(error) => Timestamp::Before(error.duration()),
        };
        Ok(Self {
            path: Native(path.to_owned()),
            id: source.id,
            mode,
            size: source.size,
            modified,
        })
    }

    fn remote_seconds(&self) -> io::Result<u32> {
        match self.modified {
            Timestamp::Since(t) if t.subsec_nanos() == 0 => {
                u32::try_from(t.as_secs()).map_err(|_| changed())
            }
            _ => Err(changed()),
        }
    }

    fn source(&self) -> io::Result<Source> {
        let modified = match self.modified {
            Timestamp::Since(delta) => UNIX_EPOCH.checked_add(delta),
            Timestamp::Before(delta) => UNIX_EPOCH.checked_sub(delta),
        }
        .ok_or_else(changed)?;
        Ok(Source {
            id: self.id,
            size: self.size,
            modified: Some(modified),
            mode: Some(self.mode),
            directory: self.mode & 0o170000 == 0o040000,
        })
    }
}

fn check_count(n: usize) -> io::Result<()> {
    if !(1..=MAX_ROOTS).contains(&n) {
        return Err(io::Error::other(tr::sftp::TREE_LIMIT.get()));
    }
    Ok(())
}

fn check_rows(rows: &[Listing], root: &Path, local: bool) -> io::Result<()> {
    check_count(rows.len())?;
    let mut seen = HashSet::with_capacity(rows.len());
    for row in rows {
        let path = &row.path.0;
        absolute(path)?;
        if path.parent() != Some(root)
            || !seen.insert(path)
            || row.id.is_some() != local
            || row.mode > u16::MAX as u32
            || !matches!(row.mode & 0o170000, 0o040000 | 0o100000)
        {
            return Err(changed());
        }
        if !local {
            row.remote_seconds()?;
        }
    }
    Ok(())
}

impl Remote {
    pub(super) fn capture(work: &Work) -> io::Result<Self> {
        Ok(Self(match work {
            Work::Local(_) => return Err(changed()),
            Work::Transfer(_, copy) => {
                check_count(copy.sources.len())?;
                if copy.sources.len() != copy.stamps.len() {
                    return Err(changed());
                }
                let rows = copy
                    .sources
                    .iter()
                    .zip(&copy.stamps)
                    .map(|(path, stamp)| Listing::capture(path, stamp))
                    .collect::<io::Result<Vec<_>>>()?;
                Job::Transfer {
                    server: Site::new(&copy.authority, &copy.login, &copy.remote)?,
                    local: Native(copy.local.clone()),
                    local_id: copy.local_id,
                    upload: copy.upload,
                    rows,
                }
            }
            Work::Relay(_, _, plan) => {
                check_count(plan.sources.len())?;
                let rows = plan
                    .listing()
                    .map(|(path, size, mode, mtime)| Listing {
                        path: Native(path.to_owned()),
                        id: None,
                        mode,
                        size,
                        modified: Timestamp::Since(Duration::from_secs(mtime.into())),
                    })
                    .collect::<Vec<_>>();
                if !rows.iter().map(|s| &s.path.0).eq(&plan.sources) {
                    return Err(changed());
                }
                Job::Relay {
                    from: Site::new(&plan.from, &plan.from_login, &plan.source)?,
                    to: Site::new(&plan.to, &plan.to_login, &plan.target)?,
                    rows,
                }
            }
            Work::Sync {
                plan,
                authority,
                login,
                ..
            } => Job::Sync {
                server: Site::new(authority, login, &plan.remote)?,
                local: Native(plan.local.clone()),
                local_id: plan.local_id(),
                upload: plan.upload,
            },
        }))
    }

    /// The UI can reconstruct a summary even while the server is offline or
    /// the local volume is absent. Treat every stored field as untrusted.
    pub(super) fn request(&self) -> io::Result<Retry> {
        Ok(match &self.0 {
            Job::Transfer {
                server,
                local,
                local_id,
                upload,
                rows,
            } => {
                server.check()?;
                absolute(&local.0)?;
                check_rows(
                    rows,
                    if *upload { &local.0 } else { &server.folder.0 },
                    *upload,
                )?;
                Retry::Transfer(Arc::new(RemoteCopy {
                    options: Default::default(),
                    login: server.login.clone(),
                    authority: server.authority.clone(),
                    upload: *upload,
                    sources: rows.iter().map(|row| row.path.0.clone()).collect(),
                    stamps: rows
                        .iter()
                        .map(Listing::source)
                        .collect::<io::Result<_>>()?,
                    local: local.0.clone(),
                    remote: server.folder.0.clone(),
                    local_id: *local_id,
                }))
            }
            Job::Relay { from, to, rows } => {
                from.check()?;
                to.check()?;
                check_rows(rows, &from.folder.0, false)?;
                let saved = rows
                    .iter()
                    .map(|row| {
                        Ok((
                            row.path.0.clone(),
                            row.size,
                            row.mode,
                            row.remote_seconds()?,
                        ))
                    })
                    .collect::<io::Result<_>>()?;
                Retry::Relay(Arc::new(relay::Plan::restore(
                    from.parts(),
                    to.parts(),
                    saved,
                )?))
            }
            Job::Sync {
                server,
                local,
                local_id,
                upload,
            } => {
                server.check()?;
                absolute(&local.0)?;
                Retry::Review {
                    authority: server.authority.clone(),
                    login: server.login.clone(),
                    local_id: *local_id,
                    local: local.0.clone(),
                    remote: server.folder.0.clone(),
                    upload: *upload,
                }
            }
        })
    }

    /// Local checks are performed on the worker. SFTP checks are repeated by
    /// the existing transfer engine, only after reconnect and confirmation.
    pub(super) fn review(&self, started: bool) -> io::Result<Retry> {
        let mut request = self.request()?;
        match &mut request {
            Retry::Transfer(copy) => {
                if volume::identity(&copy.local)? != copy.local_id {
                    return Err(changed());
                }
                if copy.upload {
                    for (path, stamp) in copy.sources.iter().zip(&copy.stamps) {
                        let meta = fs::symlink_metadata(path)?;
                        if stamp.id != Some((meta.dev(), meta.ino()))
                            || stamp.mode != Some(meta.mode())
                            || stamp.modified != meta.modified().ok()
                            || (!stamp.directory && stamp.size != meta.len())
                        {
                            return Err(changed());
                        }
                    }
                }
                Arc::make_mut(copy).options.skip_identical = started;
            }
            Retry::Relay(plan) => Arc::make_mut(plan).options.skip_identical = started,
            Retry::Review {
                local, local_id, ..
            } => {
                if volume::identity(local)? != *local_id {
                    return Err(changed());
                }
            }
            Retry::Local(..) => return Err(changed()),
        }
        Ok(request)
    }
}
