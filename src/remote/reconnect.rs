//! Reconnecting replaces the transport only after a successful listing.
//! A failed operation is never carried into the new session.
use super::{Action, Dialog, Login, RemoteTab, Rove, Sftp};
use crate::app::Tab;
use gpui::{Context, Window};
use std::path::PathBuf;

impl Dialog {
    pub(super) fn connection_lost(&self) -> bool {
        !matches!(self.action, Action::Connect)
            && self.client.as_ref().is_some_and(|c| !c.is_connected())
    }
}

impl RemoteTab {
    /// Returns true if the incoming listing belongs to the same location.
    pub(crate) fn install(
        tab: &mut Tab,
        client: Sftp,
        authority: String,
        login: Login,
        directory: PathBuf,
    ) -> bool {
        let local_cursor = tab
            .remote
            .as_ref()
            .map(|r| r.local_cursor.clone())
            .unwrap_or_else(|| tab.current_entry().map(|e| e.path.clone()));
        let mut next = Self {
            login,
            authority,
            directory,
            client,
            back: Vec::new(),
            forward: Vec::new(),
            issue: None,
            refresh: None,
            pending_reveal: None,
            listing: false,
            local_cursor,
        };
        let resume = tab.remote.as_mut().is_some_and(|old| {
            if old.authority != next.authority
                || old.login != next.login
                || old.directory != next.directory
            {
                return false;
            }
            next.back = std::mem::take(&mut old.back);
            next.forward = std::mem::take(&mut old.forward);
            true
        });
        // A path may now point to a different file. Never carry marked
        // targets into the next connection, even if the names still match.
        tab.set_all_marks(false);
        tab.archive = None;
        tab.results = None;
        tab.remote = Some(next);
        resume
    }
}

impl Rove {
    /// Open a prefilled form, including for an upload from the other pane.
    /// Only a separate, explicit Connect action can launch an SSH process.
    pub(super) fn review_reconnect(
        &mut self,
        pane: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tab = self.panes[pane].tab_mut();
        let Some(remote) = &tab.remote else {
            return;
        };
        let address = remote.uri(&remote.directory);
        RemoteTab::invalidate(tab, crate::tr::remote::CONNECTION_LOST.get().into());
        self.remote.dialog = None;
        self.activate(pane, window, cx);
        self.show_connect(&address, window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::{Job, profiles};
    use crate::sftp::tests::{Fixture, disconnect};
    use std::{fs, path::Path, sync::atomic::AtomicBool};

    #[test]
    fn lost_session_reopens_the_same_folder_without_repeating_a_write() {
        let fixture = Fixture::new();
        let first = fixture.session();
        let cancel = AtomicBool::new(false);
        let dir = fixture.0.join("remote/hello % world");
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("report.txt"), b"report").unwrap();
        let (directory, entries) = first.list(&dir, &cancel).unwrap();
        let host = "user@alias:2222".to_owned();
        let mut tab = Tab::new(1, fixture.0.join("local"));
        assert!(!RemoteTab::install(
            &mut tab,
            first.clone(),
            host.clone(),
            Login::Password,
            directory.clone()
        ));
        tab.filter = "report".into();
        tab.replace_entries(entries);
        tab.cursor = Some(0);
        tab.mark_row(0);
        let remote = tab.remote.as_mut().unwrap();
        remote.back.push(fixture.0.join("remote"));
        remote.forward.push(dir.join("nested"));
        let address = remote.uri(&remote.directory);
        assert_eq!(
            profiles::Fields::from_address(&address, String::new())
                .unwrap()
                .address()
                .unwrap(),
            address
        );
        let mut dialog = Dialog {
            login: Login::Password,
            client: Some(first.clone()),
            action: Action::Mkdir,
            directory: directory.clone(),
            context: remote.location(),
            error: None,
            pane: 0,
            tab_id: tab.id,
        };
        assert!(!dialog.connection_lost());
        disconnect(&first);
        assert!(
            dialog
                .clone()
                .execute("no-replay".into(), &Job::default())
                .is_err()
        );
        assert!(dialog.connection_lost());
        dialog.action = Action::Connect;
        assert!(!dialog.connection_lost());

        let replacement = fixture.session();
        fs::write(dir.join("report-2.txt"), b"more").unwrap();
        let (current, entries) = replacement.list(&directory, &cancel).unwrap();
        assert!(RemoteTab::install(
            &mut tab,
            replacement,
            host.clone(),
            Login::Password,
            current
        ));
        tab.replace_entries(entries);
        let remote = tab.remote.as_ref().unwrap();
        assert_eq!(remote.back, [fixture.0.join("remote")]);
        assert_eq!(remote.forward, [dir.join("nested")]);
        assert_eq!(tab.filter, "report");
        assert!(tab.selection.is_empty());
        assert_eq!(tab.current_entry().unwrap().path, dir.join("report.txt"));
        assert!(!dir.join("no-replay").exists());
        assert!(remote.client.is_connected());

        for (next_host, login, path) in [
            (host.clone(), Login::Keys, directory.clone()),
            ("elsewhere".to_owned(), Login::Keys, directory.clone()),
            (
                "elsewhere".to_owned(),
                Login::Keys,
                Path::new("/another").to_path_buf(),
            ),
        ] {
            assert!(!RemoteTab::install(
                &mut tab,
                fixture.session(),
                next_host,
                login,
                path
            ));
            let remote = tab.remote.as_ref().unwrap();
            assert!(remote.back.is_empty() && remote.forward.is_empty());
        }
    }
}
