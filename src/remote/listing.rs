//! An SFTP listing is usable only while it describes the displayed folder.
//! A lookup failure keeps the connection and navigation history for retry,
//! but invalidates every cursor, mark and cached row from the old listing.
use super::{FileEntry, RemoteTab};
use crate::app::Tab;
use gpui::ScrollStrategy;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, atomic::AtomicBool};

#[derive(PartialEq, Eq, Debug)]
pub(super) enum Refresh {
    Stale,
    Applied,
    Repeat(Option<PathBuf>),
}

impl RemoteTab {
    pub(super) fn begin_refresh(&mut self) -> Arc<AtomicBool> {
        let worker = Arc::new(AtomicBool::new(false));
        self.refresh = Some(worker.clone());
        self.listing = true;
        worker
    }

    fn settle(&mut self, issue: Option<String>) {
        self.issue = issue;
        self.listing = false;
        // Forget the request token without cancelling an in-flight packet
        // on a transport that the next request may be sharing.
        self.refresh = None;
        self.pending_reveal = None;
    }

    pub(super) fn invalidate(tab: &mut Tab, issue: String) {
        let Some(remote) = tab.remote.as_mut() else {
            return;
        };
        remote.settle(Some(issue.clone()));
        tab.revision += 1;
        tab.clear_listing();
        tab.scroll.scroll_to_item(0, ScrollStrategy::Top);
        tab.loading = false;
        tab.slow_read = false;
        tab.dirty = false;
        tab.error = Some(issue);
    }

    pub(super) fn apply_rows(
        tab: &mut Tab,
        mut entries: Vec<FileEntry>,
        reveal: Option<PathBuf>,
        show_hidden: bool,
    ) {
        let Some(remote) = tab.remote.as_mut() else {
            return;
        };
        remote.settle(None);
        tab.error = None;
        tab.dirty = false;
        tab.loading = false;
        if !show_hidden {
            entries.retain(|entry| !entry.name.starts_with('.'));
        }
        tab.replace_entries(entries);
        if let Some(reveal) = reveal
            && let Some(row) = tab
                .visible
                .iter()
                .position(|&i| tab.entries[i].path == reveal)
        {
            tab.cursor = Some(row);
            tab.scroll.scroll_to_item(row, ScrollStrategy::Center);
        }
    }

    pub(super) fn finish_refresh(
        tab: &mut Tab,
        token: &Arc<AtomicBool>,
        result: io::Result<(PathBuf, Vec<FileEntry>)>,
        reveal: Option<PathBuf>,
        show_hidden: bool,
    ) -> Refresh {
        let Some(remote) = tab.remote.as_mut() else {
            return Refresh::Stale;
        };
        if !remote
            .refresh
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, token))
        {
            return Refresh::Stale;
        }
        match result {
            Ok((dir, entries)) if dir == remote.directory => {
                let repeat = tab.dirty;
                let pending = remote.pending_reveal.take();
                Self::apply_rows(tab, entries, reveal, show_hidden);
                if repeat {
                    return Refresh::Repeat(pending);
                }
            }
            Ok(_) => Self::invalidate(tab, crate::tr::remote::SERVER_PATH_CHANGED.get().into()),
            Err(error) => Self::invalidate(tab, error.to_string()),
        }
        Refresh::Applied
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sftp::{
        Login, Sftp,
        tests::{Fixture, disconnect},
    };
    use crate::tr::{remote, sftp};
    use std::{
        fs,
        os::unix::fs::{PermissionsExt, symlink},
        path::Path,
    };

    fn panel() -> (Fixture, Tab, Sftp, PathBuf) {
        let fixture = Fixture::new();
        let server = fixture.session();
        let dir = fixture.0.join("remote").join("work");
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("file.txt"), b"before").unwrap();
        let (path, rows) = server.list(&dir, &AtomicBool::new(false)).unwrap();
        let mut tab = Tab::new(1, fixture.0.join("local"));
        RemoteTab::install(
            &mut tab,
            server.clone(),
            "fixture.invalid".into(),
            Login::Password,
            path,
        );
        tab.remote
            .as_mut()
            .unwrap()
            .back
            .push(fixture.0.join("remote"));
        tab.filter = "file".to_owned();
        RemoteTab::apply_rows(&mut tab, rows, None, false);
        tab.cursor = Some(0);
        tab.mark_row(0);
        assert!(tab.current_entry().is_some() && tab.selection.len() == 1);
        assert_eq!(tab.counts.selected_bytes, 6);
        (fixture, tab, server, dir)
    }

    fn assert_invalid(tab: &Tab, dir: &Path) {
        let remote = tab.remote.as_ref().unwrap();
        assert_eq!(remote.directory, dir);
        assert_eq!(remote.back.last().unwrap(), dir.parent().unwrap());
        assert_eq!(tab.filter, "file");
        assert!(!tab.dirty && !tab.loading && !tab.projecting());
        assert!(tab.error.is_some() && tab.error == remote.issue);
        assert!(!remote.listing && remote.refresh.is_none() && remote.pending_reveal.is_none());
        assert!(tab.entries.is_empty() && tab.visible.is_empty());
        assert!(tab.selection.is_empty() && tab.cursor.is_none());
        assert!(tab.current_entry().is_none() && tab.listed_entry(&dir.join("file.txt")).is_none());
        assert_eq!(tab.counts, crate::metrics::Counts::default());
    }

    fn refresh(tab: &mut Tab, server: &Sftp, dir: &Path) -> Refresh {
        let token = tab.remote.as_mut().unwrap().begin_refresh();
        let result = server.refresh(dir, &token);
        RemoteTab::finish_refresh(tab, &token, result, None, false)
    }

    #[test]
    fn deleted_current_folder_drops_rows_and_marks_but_parent_still_works() {
        let (_f, mut tab, server, dir) = panel();
        let old_rev = tab.revision;
        fs::remove_file(dir.join("file.txt")).unwrap();
        fs::remove_dir(&dir).unwrap();
        tab.remote.as_mut().unwrap().pending_reveal = Some(dir.join("file.txt"));
        tab.dirty = true;
        assert_eq!(refresh(&mut tab, &server, &dir), Refresh::Applied);
        assert_invalid(&tab, &dir);
        assert!(tab.revision > old_rev);
        assert_eq!(tab.error.as_deref(), Some(sftp::REMOTE_PATH_MISSING.get()));
        assert!(server.is_connected());
        let parent = tab.remote.as_ref().unwrap().directory.parent().unwrap();
        let (restored, rows) = server.list(parent, &AtomicBool::new(false)).unwrap();
        assert_eq!(restored, parent);
        assert!(rows.is_empty());
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("file.txt"), b"different").unwrap();
        assert_eq!(refresh(&mut tab, &server, &dir), Refresh::Applied);
        assert!(tab.error.is_none() && tab.remote.as_ref().unwrap().issue.is_none());
        assert!(tab.selection.is_empty());
        assert_eq!(tab.entries.len(), 1);
        assert_eq!(tab.counts.bytes, 9);
    }

    #[test]
    fn path_redirect_does_not_display_rows_from_either_directory() {
        let (f, mut tab, server, dir) = panel();
        fs::rename(&dir, f.0.join("moved")).unwrap();
        fs::write(f.0.join("dest/file-other"), b"unrelated").unwrap();
        symlink(f.0.join("dest"), &dir).unwrap();
        assert_eq!(refresh(&mut tab, &server, &dir), Refresh::Applied);
        assert_invalid(&tab, &dir);
        assert_eq!(
            tab.error.as_deref(),
            Some(remote::SERVER_PATH_CHANGED.get())
        );
    }

    #[test]
    fn unreadable_directory_is_distinct_from_an_empty_directory() {
        let (_f, mut tab, server, dir) = panel();
        let token = tab.remote.as_mut().unwrap().begin_refresh();
        let saved = fs::metadata(&dir).unwrap().permissions();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o000)).unwrap();
        let readable = fs::read_dir(&dir).is_ok();
        let denied = server.refresh(&dir, &token);
        fs::set_permissions(&dir, saved).unwrap();
        // Only a privileged test process can legitimately bypass mode 000.
        let error = match denied {
            Err(error) => error,
            Ok(_) if readable => {
                io::Error::new(io::ErrorKind::PermissionDenied, sftp::ACCESS_DENIED.get())
            }
            Ok(_) => panic!("SFTP returned entries for an unreadable directory"),
        };
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        RemoteTab::finish_refresh(&mut tab, &token, Err(error), None, false);
        assert_invalid(&tab, &dir);
        fs::remove_file(dir.join("file.txt")).unwrap();
        assert_eq!(refresh(&mut tab, &server, &dir), Refresh::Applied);
        assert!(tab.error.is_none() && tab.remote.as_ref().unwrap().issue.is_none());
        assert!(tab.entries.is_empty() && tab.selection.is_empty());
    }

    #[test]
    fn transport_loss_keeps_the_endpoint_for_manual_reconnect() {
        let (f, mut tab, server, dir) = panel();
        disconnect(&server);
        assert_eq!(refresh(&mut tab, &server, &dir), Refresh::Applied);
        assert_invalid(&tab, &dir);
        let remote = tab.remote.as_ref().unwrap();
        assert_eq!(remote.login, Login::Password);
        assert_eq!(remote.authority, "fixture.invalid");
        let replacement = f.session();
        let (path, rows) = replacement.list(&dir, &AtomicBool::new(false)).unwrap();
        assert!(RemoteTab::install(
            &mut tab,
            replacement,
            "fixture.invalid".into(),
            Login::Password,
            path
        ));
        RemoteTab::apply_rows(&mut tab, rows, None, false);
        assert!(tab.error.is_none() && tab.selection.is_empty());
        assert_eq!(tab.visible.len(), 1);
    }

    #[test]
    fn late_success_cannot_restore_an_invalid_listing_and_late_error_cannot_erase_a_retry() {
        let (_f, mut tab, server, dir) = panel();
        let previous = tab.remote.as_mut().unwrap().begin_refresh();
        let stale = server.refresh(&dir, &previous);
        RemoteTab::invalidate(&mut tab, remote::CONNECTION_LOST.get().into());
        assert_eq!(
            RemoteTab::finish_refresh(&mut tab, &previous, stale, None, false),
            Refresh::Stale
        );
        assert_invalid(&tab, &dir);
        let current = tab.remote.as_mut().unwrap().begin_refresh();
        let path = dir.join("file.txt");
        tab.remote.as_mut().unwrap().pending_reveal = Some(path.clone());
        tab.dirty = true;
        let error = Err(io::Error::from(io::ErrorKind::NotFound));
        assert_eq!(
            RemoteTab::finish_refresh(&mut tab, &previous, error, None, false),
            Refresh::Stale
        );
        assert!(tab.remote.as_ref().unwrap().listing && tab.dirty);
        assert_eq!(
            RemoteTab::finish_refresh(
                &mut tab,
                &current,
                server.refresh(&dir, &current),
                None,
                false
            ),
            Refresh::Repeat(Some(path))
        );
        assert!(tab.error.is_none() && tab.visible.len() == 1);
    }
}
