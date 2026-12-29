//! Rebuild only a noninteractive transport, under the same session lock.
//! Retrying an operation is an explicit decision at its call site.
use super::{
    Arc, AtomicBool, Command, FileEntry, Path, PathBuf, Sftp, Wire, check, disconnected, io,
    remote_path,
};

pub(super) type Connector = Arc<dyn Fn() -> io::Result<Command> + Send + Sync>;

impl Sftp {
    pub(crate) fn can_reconnect(&self) -> bool {
        self.1.is_some()
    }

    pub(crate) fn reconnect(&self, dir: &Path, cancel: &AtomicBool) -> io::Result<()> {
        check(cancel)?;
        remote_path(dir)?;
        let mut current = self.exclusive(cancel)?;
        if current.alive() {
            return Ok(());
        }
        let connect = self.1.as_ref().ok_or_else(disconnected)?;
        let mut next = Wire::start(connect()?, cancel)?;
        if next.realpath(dir, cancel)? != dir || !next.stat(dir, cancel)?.is_dir() {
            return Err(io::Error::other(
                crate::tr::remote::SERVER_PATH_CHANGED.get(),
            ));
        }
        check(cancel)?;
        *current = next;
        Ok(())
    }

    pub(crate) fn refresh(
        &self,
        dir: &Path,
        cancel: &AtomicBool,
    ) -> io::Result<(PathBuf, Vec<FileEntry>)> {
        match self.list(dir, cancel) {
            Err(_) if self.can_reconnect() && !self.is_connected() => {
                self.reconnect(dir, cancel)?;
                self.list(dir, cancel)
            }
            result => result,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sftp::tests::{Fixture, disconnect, local_server};
    use std::{
        fs,
        os::unix::fs::symlink,
        sync::atomic::{AtomicUsize, Ordering},
    };

    #[test]
    fn refresh_reopens_a_lost_session_once_for_all_clones() {
        let fixture = Fixture::new();
        let mut session = fixture.session();
        let dir = fixture.0.join("remote");
        fs::write(dir.join("test"), b"contents").unwrap();
        let attempts = Arc::new(AtomicUsize::new(0));
        let count = attempts.clone();
        session.1 = Some(Arc::new(move || {
            count.fetch_add(1, Ordering::Relaxed);
            Ok(Command::new(local_server()))
        }));
        let other = session.clone();
        disconnect(&session);
        assert!(session.refresh(&dir, &AtomicBool::new(true)).is_err());
        assert_eq!(attempts.load(Ordering::Relaxed), 0);
        let go = AtomicBool::new(false);
        assert_eq!(session.refresh(&dir, &go).unwrap().1.len(), 1);
        assert!(other.same_session(&session) && other.is_connected());
        assert_eq!(other.refresh(&dir, &go).unwrap().1.len(), 1);
        assert_eq!(attempts.load(Ordering::Relaxed), 1);
        disconnect(&session);
        let alias = fixture.0.join("redirect");
        symlink(&dir, &alias).unwrap();
        assert!(other.refresh(&alias, &go).is_err());
        assert!(!session.is_connected());
        assert_eq!(attempts.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn interactive_sessions_do_not_reconnect_and_failures_do_not_loop() {
        let fixture = Fixture::new();
        let dir = fixture.0.join("remote");
        let mut session = fixture.session();
        let go = AtomicBool::new(false);
        disconnect(&session);
        assert!(!session.can_reconnect());
        assert!(session.refresh(&dir, &go).is_err());
        let attempts = Arc::new(AtomicUsize::new(0));
        let count = attempts.clone();
        session.1 = Some(Arc::new(move || {
            count.fetch_add(1, Ordering::Relaxed);
            Err(disconnected())
        }));
        assert!(session.refresh(&dir, &go).is_err());
        assert_eq!(attempts.load(Ordering::Relaxed), 1);
    }
}
