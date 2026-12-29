//! Remote paths belong to an SFTP session. The underlying local path remains
//! the only path eligible for session restore, file watchers and local tools.
mod permissions;
pub(crate) mod profiles;
pub(crate) mod progress;
mod reconnect;
mod sites;
mod trash;
mod ui;
use crate::app::{Command, Rove};
use crate::archive::Extraction;
use crate::files::FileEntry;
use crate::input::{InputEvent, TextInput};
use crate::sftp::{Endpoint, Login, RenameSource, Sftp};
use gpui::{
    App, AppContext as _, ClipboardItem, Context, Entity, FocusHandle, KeyBinding, ScrollStrategy,
    Subscription, Timer, Window, actions,
};
use std::io;
use std::os::unix::ffi::OsStringExt;
use std::path::{Component, Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use std::time::Duration;

actions!(rove_remote, [RemoteAccept, RemoteDismiss]);
pub fn init(cx: &mut App) {
    sites::init(cx);
    cx.bind_keys([
        KeyBinding::new(
            "enter",
            RemoteAccept,
            Some("RoveRemote && !RoveTextInput && !RoveProtected"),
        ),
        KeyBinding::new("secondary-enter", RemoteAccept, Some("RoveProtected")),
        KeyBinding::new(
            "escape",
            RemoteDismiss,
            Some("RoveRemote && !RoveTextInput"),
        ),
        KeyBinding::new("secondary-w", RemoteDismiss, Some("RoveRemote")),
    ]);
}

const URL_PATH: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
    .remove(b'/')
    .remove(b'.')
    .remove(b'_')
    .remove(b'-')
    .remove(b'~');

fn parse_address(value: &str) -> Result<(Endpoint, PathBuf), String> {
    let value = value.trim();
    if value.starts_with("sftp://") && value.contains(['?', '#']) {
        return Err(crate::tr::remote::INVALID_PATH.get().into());
    }
    let raw = value.strip_prefix("sftp://").unwrap_or(value);
    if raw.is_empty() || raw.contains("://") || raw.chars().any(char::is_control) {
        return Err(crate::tr::remote::ADDRESS_REQUIRED.get().into());
    }
    let (authority, path) = raw
        .split_once('/')
        .map_or((raw, ""), |(a, _)| (a, &raw[a.len()..]));
    let (user, hostport) = authority.split_once('@').unwrap_or(("", authority));
    if user.contains(':')
        || authority.starts_with('@')
        || user.starts_with('-')
        || !user
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-+".contains(&b))
    {
        return Err(crate::tr::remote::PASSWORD_IN_ADDRESS.get().into());
    }
    let (host, port) = if let Some(bracket) = hostport.strip_prefix('[') {
        let (ipv6, rest) = bracket
            .split_once(']')
            .ok_or(crate::tr::remote::IPV6_MISSING_BRACKET.get())?;
        ipv6.parse::<std::net::Ipv6Addr>()
            .map_err(|_| crate::tr::remote::INVALID_IPV6_ADDRESS.get())?;
        (
            ipv6,
            if rest.is_empty() {
                None
            } else {
                Some(
                    rest.strip_prefix(':')
                        .ok_or(crate::tr::remote::IPV6_PORT_SYNTAX.get())?,
                )
            },
        )
    } else {
        let (host, port) = hostport
            .split_once(':')
            .map_or((hostport, None), |(host, port)| (host, Some(port)));
        if host.is_empty()
            || host.starts_with('-')
            || matches!(host, "." | "..")
            || !host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b))
        {
            return Err(crate::tr::remote::HOST_REQUIRED.get().into());
        }
        (host, port)
    };
    let port = match port {
        Some(port) => port
            .parse::<u16>()
            .ok()
            .filter(|p| *p > 0)
            .ok_or(crate::tr::remote::INVALID_PORT.get())?,
        None => 0,
    };
    let path = if path.is_empty() {
        PathBuf::from(".")
    } else {
        let bytes: Vec<_> = percent_encoding::percent_decode_str(path).collect();
        if bytes.iter().any(|b| b.is_ascii_control()) {
            return Err(crate::tr::remote::INVALID_PATH.get().into());
        }
        let path = PathBuf::from(std::ffi::OsString::from_vec(bytes));
        if path.components().any(|c| c == Component::ParentDir) {
            return Err(crate::tr::remote::PARENT_PATH_FORBIDDEN.get().into());
        }
        path
    };
    Ok((
        Endpoint {
            user: user.into(),
            host: host.into(),
            port,
        },
        path,
    ))
}

fn authority(endpoint: &Endpoint) -> String {
    let mut name = String::new();
    if !endpoint.user.is_empty() {
        name.push_str(&endpoint.user);
        name.push('@');
    }
    if endpoint.host.contains(':') {
        name.push_str(&format!("[{}]", endpoint.host));
    } else {
        name.push_str(&endpoint.host);
    }
    if endpoint.port != 0 {
        name.push_str(&format!(":{}", endpoint.port));
    }
    name
}

pub(crate) struct RemoteTab {
    pub(crate) login: Login,
    pub authority: String,
    pub directory: PathBuf,
    client: Sftp,
    back: Vec<PathBuf>,
    forward: Vec<PathBuf>,
    pub issue: Option<String>,
    refresh: Option<Arc<AtomicBool>>,
    // Keep an explicit reveal (e.g. after F2) across automatic list requests.
    pending_reveal: Option<PathBuf>,
    pub listing: bool,
    local_cursor: Option<PathBuf>,
}

impl Drop for RemoteTab {
    fn drop(&mut self) {
        if let Some(flag) = self.refresh.take() {
            flag.store(true, Ordering::Release);
        }
    }
}

impl RemoteTab {
    pub(crate) fn client(&self) -> Sftp {
        self.client.clone()
    }

    pub(crate) fn ssh_host(&self) -> Result<crate::terminal::SshHost, String> {
        let (endpoint, _) = parse_address(&self.authority)?;
        Ok(crate::terminal::SshHost {
            authority: self.authority.clone(),
            endpoint,
            login: self.login.clone(),
        })
    }

    pub fn location(&self) -> String {
        format!("{}  {}", self.authority, self.directory.display())
    }
    pub fn has_back(&self) -> bool {
        !self.back.is_empty()
    }
    fn uri(&self, path: &Path) -> String {
        profiles::uri(&self.authority, path)
    }
}

#[derive(Clone, Copy)]
enum Navigation {
    Open,
    Back,
    Forward,
}

#[derive(Clone)]
enum Action {
    Connect,
    Navigate { path: PathBuf, mode: Navigation },
    Preview(PathBuf),
    Mkdir,
    Rename(RenameSource),
    Permissions(crate::sftp::permissions::Target),
    Trash(trash::Plan),
    Transfer(Arc<crate::transfers::RemoteCopy>),
    Relay(Arc<crate::sftp::relay::Plan>),
}

impl Action {
    fn writes(&self) -> bool {
        matches!(
            self,
            Self::Rename(_) | Self::Mkdir | Self::Permissions(_) | Self::Trash(_)
        )
    }

    fn conflicts(&self, remote: &RemoteTab, jobs: &crate::transfers::Manager) -> bool {
        !matches!(self, Self::Transfer(_) | Self::Relay(_) | Self::Connect)
            && (jobs.session_busy(&remote.client)
                || (self.writes() && jobs.write_conflict(&remote.authority, &remote.directory)))
    }

    fn input(&self) -> bool {
        matches!(self, Self::Connect | Self::Mkdir | Self::Rename(_))
    }
    fn title(&self) -> &'static str {
        match self {
            Self::Trash(plan) => plan.title(),
            Self::Connect => crate::tr::remote::CONNECT.get(),
            Self::Navigate { .. } => crate::tr::remote::READING_FOLDER.get(),
            Self::Preview(_) => crate::tr::remote::DOWNLOADING_PREVIEW.get(),
            Self::Mkdir => crate::tr::remote::NEW_FOLDER_TITLE.get(),
            Self::Rename(_) => crate::tr::remote::RENAME_TITLE.get(),
            Self::Permissions(_) => crate::tr::remote_permissions::TITLE.get(),
            Self::Relay(_) => crate::tr::common::COPY.get(),
            Self::Transfer(copy) if copy.upload => crate::tr::remote::UPLOAD_TITLE.get(),
            Self::Transfer(_) => crate::tr::remote::DOWNLOAD_TITLE.get(),
        }
    }
}

#[derive(Clone)]
struct Dialog {
    login: Login,
    pane: usize,
    tab_id: u64,
    action: Action,
    client: Option<Sftp>,
    context: String,
    directory: PathBuf,
    error: Option<String>,
}

#[derive(Default)]
struct Job {
    cancel: AtomicBool,
    bytes: AtomicU64,
}

pub(crate) struct RemoteState {
    pub(crate) restored: Option<u128>,
    dialog: Option<Dialog>,
    job: Option<Arc<Job>>,
    input: Entity<TextInput>,
    pub(crate) focus: FocusHandle,
    _input: Subscription,
    polling: bool,
    sites: sites::Sites,
    last_trash: Option<trash::Plan>,
}

enum Outcome {
    Connected(Sftp, String, PathBuf, Vec<FileEntry>),
    Listed(PathBuf, Vec<FileEntry>),
    Preview(Extraction, PathBuf),
    Changed(Option<PathBuf>),
    Unconfirmed,
    Trash(crate::sftp::trash::Report),
}

impl RemoteState {
    pub fn refresh_language(&self, cx: &mut Context<Rove>) {
        self.sites.update_language(cx);
        self.input.update(cx, |input, cx| {
            input.set_placeholder(crate::tr::remote::ADDRESS_OR_NAME.get(), cx)
        });
    }

    pub fn new(window: &mut Window, cx: &mut Context<Rove>) -> Self {
        let input = cx.new(|cx| TextInput::new(crate::tr::remote::ADDRESS_OR_NAME.get(), cx));
        let subscription =
            cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
                InputEvent::Changed(_) => {
                    if let Some(d) = &mut this.remote.dialog {
                        d.error = None;
                    }
                    cx.notify();
                }
                InputEvent::Submitted(_) if this.remote.editing_permissions() => {}
                InputEvent::Submitted(_) => this.run_remote(window, cx),
                InputEvent::Cancelled => this.dismiss_remote(window, cx),
            });
        Self {
            dialog: None,
            restored: None,
            job: None,
            input,
            focus: cx.focus_handle(),
            _input: subscription,
            polling: false,
            sites: sites::Sites::new(window, cx),
            last_trash: None,
        }
    }
    pub fn busy(&self) -> bool {
        self.job.is_some()
    }
    pub fn is_open(&self) -> bool {
        self.dialog.is_some()
    }
}

fn single_name(value: &str) -> Result<(), String> {
    if value.trim().is_empty()
        || matches!(value, "." | "..")
        || value.contains('/')
        || value.chars().any(char::is_control)
    {
        return Err(crate::tr::remote::INVALID_ITEM_NAME.get().into());
    }
    Ok(())
}

impl Dialog {
    fn execute(self, value: String, job: &Job) -> Result<Outcome, String> {
        let cancel = &job.cancel;
        if matches!(self.action, Action::Connect) {
            let (endpoint, path) = parse_address(&value)?;
            let client =
                Sftp::connect(&endpoint, &self.login, cancel).map_err(|e| e.to_string())?;
            let (directory, entries) = client.list(&path, cancel).map_err(|e| e.to_string())?;
            return Ok(Outcome::Connected(
                client,
                authority(&endpoint),
                directory,
                entries,
            ));
        }
        let client = self
            .client
            .ok_or(crate::tr::remote::CONNECTION_CLOSED.get())?;
        let result = move || -> io::Result<Outcome> {
            match self.action {
                Action::Connect => unreachable!(),
                Action::Trash(plan) => Ok(Outcome::Trash(plan.batch.run(
                    &client,
                    plan.restore,
                    cancel,
                ))),
                Action::Navigate { path, .. } => {
                    let (directory, entries) = client.list(&path, cancel)?;
                    Ok(Outcome::Listed(directory, entries))
                }
                Action::Preview(source) => {
                    let name = source
                        .file_name()
                        .ok_or_else(|| io::Error::other(crate::tr::remote::FILE_REQUIRED.get()))?
                        .to_owned();
                    let temp = Extraction::new()?;
                    client.download_preview(&source, temp.root(), cancel, |bytes| {
                        job.bytes.store(bytes, Ordering::Relaxed);
                    })?;
                    let preview = temp.root().join(name);
                    Ok(Outcome::Preview(temp, preview))
                }
                Action::Permissions(target) => {
                    target.apply(&client, &value, cancel)?;
                    Ok(Outcome::Changed(Some(target.path)))
                }
                Action::Mkdir | Action::Rename(_) => {
                    let new = self.directory.join(value);
                    if let Action::Rename(old) = self.action {
                        client.rename(&old, &new, cancel)?;
                    } else {
                        client.mkdir(&new, cancel)?;
                    }
                    Ok(Outcome::Changed(Some(new)))
                }
                Action::Transfer(_) | Action::Relay(_) => {
                    unreachable!("F5 transfers run on the file queue")
                }
            }
        };
        match result() {
            Err(error)
                if error
                    .get_ref()
                    .is_some_and(|e| e.is::<crate::sftp::Unconfirmed>()) =>
            {
                Ok(Outcome::Unconfirmed)
            }
            result => result.map_err(|error| error.to_string()),
        }
    }
}

impl Rove {
    pub fn show_connect(&mut self, initial: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.show_remote_dialog(self.active, Action::Connect, initial, window, cx);
    }

    fn show_remote_dialog(
        &mut self,
        pane: usize,
        action: Action,
        initial: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.remote.is_open() {
            return;
        }
        if matches!(action, Action::Connect)
            && self.keep_connection(pane, self.panes[pane].active_tab, cx)
        {
            return;
        }
        let tab = self.panes[pane].tab();
        let remote = tab.remote.as_ref();
        if !matches!(action, Action::Connect) && remote.is_some_and(|r| !r.client.is_connected()) {
            self.review_reconnect(pane, window, cx);
            return;
        }
        if let Some(r) = remote {
            if action.conflicts(r, &self.transfers) {
                self.status = Some(crate::tr::sftp::CONNECTION_BUSY.get().into());
                cx.notify();
                return;
            }
            if action.writes()
                && let Some(issue) = &r.issue
            {
                self.status = Some(issue.clone());
                self.refresh_remote(pane, cx);
                cx.notify();
                return;
            }
        }
        let context = remote.map(RemoteTab::location).unwrap_or_default();
        let directory = remote.map(|r| r.directory.clone()).unwrap_or_default();
        let typing = action.input() || matches!(action, Action::Permissions(_));
        let auto = matches!(action, Action::Navigate { .. } | Action::Preview(_));
        let login = remote
            .filter(|r| r.uri(&r.directory) == initial)
            .map(|r| r.login.clone())
            .unwrap_or_default();
        use crate::workflow_ui::controls::Controls;
        self.transfer_controls = match &action {
            Action::Transfer(copy) => Some(Controls::new(
                copy.options.clone(),
                copy.stamps.iter().all(|s| !s.directory),
                window,
                cx,
            )),
            Action::Relay(plan) => Some(Controls::new(plan.options.clone(), false, window, cx)),
            _ => None,
        };
        self.remote.restored = None;
        self.remote.dialog = Some(Dialog {
            login,
            pane,
            tab_id: tab.id,
            action,
            client: remote.map(|r| r.client.clone()),
            context,
            directory,
            error: None,
        });
        self.commands_open = false;
        let connecting = self.remote.connecting();
        self.remote.input.update(cx, |field, cx| {
            field.set_placeholder(
                if self.remote.editing_permissions() {
                    "000"
                } else {
                    crate::tr::remote::ADDRESS_OR_NAME.get()
                },
                cx,
            );
            field.set_text(if connecting { "" } else { initial }, cx);
            field.select_contents(cx);
        });
        if connecting {
            self.load_site(initial, window, cx);
        } else if typing {
            self.remote.input.read(cx).focus_handle.focus(window);
        } else {
            self.remote.focus.focus(window);
        }
        if auto {
            self.run_remote(window, cx);
        }
        cx.notify();
    }

    pub(crate) fn clear_transfer_error(&mut self) {
        if let Some(dialog) = self.remote.dialog.as_mut()
            && matches!(dialog.action, Action::Transfer(_) | Action::Relay(_))
        {
            dialog.error = None;
        }
    }

    pub(crate) fn relay_sessions(
        &self,
        pane: usize,
        plan: &crate::sftp::relay::Plan,
    ) -> Option<(Sftp, Sftp)> {
        let source = self.panes[pane].tab().remote.as_ref()?;
        let target = self.panes[1 - pane].tab().remote.as_ref()?;
        (source.authority == plan.from
            && target.authority == plan.to
            && source.login == plan.from_login
            && target.login == plan.to_login
            && source.directory == plan.source
            && target.directory == plan.target
            && source.issue.is_none()
            && target.issue.is_none()
            && source.client.is_connected()
            && target.client.is_connected()
            && !source.client.same_session(&target.client))
        .then(|| (source.client(), target.client()))
    }

    fn enqueue_transfer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use crate::transfers::Work;
        let Some(dialog) = &self.remote.dialog else {
            return;
        };
        let Some(controls) = &mut self.transfer_controls else {
            return;
        };
        let pane = dialog.pane;
        let tab = self.panes[pane].tab();
        let other = self.panes[1 - pane].tab();
        let work = controls.read(window, cx).and_then(|options| {
            let stale = || crate::tr::relay_extra::CHANGED.get().to_owned();
            let remote = tab.remote.as_ref().ok_or_else(stale)?;
            if tab.id != dialog.tab_id
                || remote.issue.is_some()
                || !dialog
                    .client
                    .as_ref()
                    .is_some_and(|c| c.same_session(&remote.client))
            {
                return Err(stale());
            }
            match &dialog.action {
                Action::Transfer(original) => {
                    if !other.is_folder()
                        || other.path != original.local
                        || other.directory_id != Some(original.local_id)
                        || remote.directory != original.remote
                        || remote.login != original.login
                        || remote.authority != original.authority
                    {
                        return Err(stale());
                    }
                    Ok((Work::Transfer(remote.client(), original.clone()), options))
                }
                Action::Relay(original) => {
                    let (from, to) = self.relay_sessions(pane, original).ok_or_else(stale)?;
                    Ok((Work::Relay(from, to, original.clone()), options))
                }
                _ => Err(stale()),
            }
        });
        match work {
            Ok((mut work, options)) => {
                // Release the dialog's Arc first so large selections do not
                // clone every path and stamp when the user confirms.
                self.remote.dialog = None;
                match &mut work {
                    Work::Transfer(_, copy) => Arc::make_mut(copy).options = options,
                    Work::Relay(_, _, plan) => Arc::make_mut(plan).options = options,
                    _ => unreachable!(),
                }
                self.transfer_controls = None;
                self.focus.focus(window);
                let restored = self.remote.restored.take();
                self.enqueue_saved(restored, work, cx);
            }
            Err(error) => {
                if let Some(dialog) = self.remote.dialog.as_mut() {
                    dialog.error = Some(error);
                }
                cx.notify();
            }
        }
    }

    pub fn run_remote(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.remote.busy() || self.quitting {
            return;
        }
        if let Some(dialog) = &self.remote.dialog
            && dialog.connection_lost()
        {
            self.review_reconnect(dialog.pane, window, cx);
            return;
        }
        let value = if self.remote.connecting() {
            if self.remote.sites.removing {
                return;
            }
            match self.remote.sites.fields(cx).address() {
                Ok(address) => address,
                Err(message) => {
                    self.site_error(message, cx);
                    return;
                }
            }
        } else {
            self.remote.input.read(cx).text()
        };
        let Some(dialog) = self.remote.dialog.as_mut() else {
            return;
        };
        // The queue may have started a different job while the user was
        // choosing a name or reviewing a remote write.
        if let Some(remote) = &self.panes[dialog.pane].tab().remote
            && dialog.action.conflicts(remote, &self.transfers)
        {
            self.status = Some(crate::tr::sftp::CONNECTION_BUSY.get().into());
            cx.notify();
            return;
        }
        if let Action::Permissions(target) = &dialog.action
            && (dialog.error.is_some() || !permissions::can_apply(target, &value))
        {
            return;
        }
        if matches!(dialog.action, Action::Trash(_)) && dialog.error.is_some() {
            return;
        }
        let validation = match dialog.action {
            Action::Mkdir | Action::Rename(_) => single_name(&value),
            Action::Connect => parse_address(&value).map(|_| ()),
            _ => Ok(()),
        };
        if let Err(message) = validation {
            dialog.error = Some(message);
            cx.notify();
            return;
        }
        dialog.error = None;
        if matches!(dialog.action, Action::Connect) {
            dialog.login = self.remote.sites.fields(cx).login;
            self.remote
                .input
                .update(cx, |field, cx| field.set_text(&value, cx));
        }
        if matches!(&dialog.action, Action::Transfer(_) | Action::Relay(_)) {
            self.enqueue_transfer(window, cx);
            return;
        }
        let show_progress = matches!(dialog.action, Action::Preview(_));
        let work = dialog.clone();
        let job = Arc::new(Job::default());
        let running = job.clone();
        self.remote.job = Some(job.clone());
        self.remote.focus.focus(window);
        let task = cx
            .background_executor()
            .spawn(async move { work.execute(value, &running) });
        if show_progress {
            job.observe_progress(cx);
        }
        cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.remote.job = None;
                let Some(mut dialog) = this.remote.dialog.take() else {
                    return;
                };
                if this.quitting {
                    return;
                }
                let pane = dialog.pane;
                this.focus.focus(window);
                if this.panes[pane].tab().id != dialog.tab_id {
                    cx.notify();
                    return;
                }
                let cancelled = job.cancel.load(Ordering::Acquire);
                let lost = dialog.connection_lost();
                if lost && let Some(remote) = &mut this.panes[pane].tab_mut().remote {
                    remote.issue = Some(crate::tr::remote::CONNECTION_LOST.get().into());
                }
                match result {
                    Ok(Outcome::Connected(client, authority, directory, entries)) if !cancelled => {
                        let tab = this.panes[pane].tab_mut();
                        let resume =
                            RemoteTab::install(tab, client, authority, dialog.login, directory);
                        this.replace_remote_rows(pane, entries, None, !resume, cx);
                        this.start_remote_polling(window, cx);
                        this.status = Some(
                            if resume {
                                crate::tr::remote::RECONNECTED.get()
                            } else {
                                crate::tr::remote::CONNECTED.get()
                            }
                            .into(),
                        );
                        this.ai_visible = false;
                        this.terminal_visible = false;
                        this.shell_visible = false;
                    }
                    Ok(Outcome::Listed(path, entries)) if !cancelled => {
                        let Action::Navigate { mode, .. } = dialog.action else {
                            return;
                        };
                        if let Some(remote) = &mut this.panes[pane].tab_mut().remote {
                            let old = std::mem::replace(&mut remote.directory, path);
                            let reveal = (old.parent() == Some(remote.directory.as_path()))
                                .then(|| old.clone());
                            if remote.directory != old {
                                match mode {
                                    Navigation::Open => {
                                        remote.back.push(old);
                                        remote.forward.clear();
                                    }
                                    Navigation::Back => {
                                        remote.back.pop();
                                        remote.forward.push(old);
                                    }
                                    Navigation::Forward => {
                                        remote.forward.pop();
                                        remote.back.push(old);
                                    }
                                }
                            }
                            this.replace_remote_rows(pane, entries, reveal, true, cx);
                            this.status = None;
                        }
                    }
                    Ok(Outcome::Preview(temp, path)) if !cancelled => {
                        let Action::Preview(source) = &dialog.action else {
                            return;
                        };
                        let label = this.panes[pane]
                            .tab()
                            .remote
                            .as_ref()
                            .map(|r| format!("{}  {}", r.authority, source.display()));
                        this.tools.preview = Some(temp);
                        this.preview_path(path, None, window, cx);
                        if let Some(viewer) = &this.viewer {
                            viewer.update(cx, |v, cx| {
                                v.display_path = label;
                                cx.notify();
                            });
                        }
                    }
                    Ok(Outcome::Trash(report)) => {
                        this.finish_server_trash(dialog, report, window, cx)
                    }
                    Ok(Outcome::Unconfirmed) => {
                        // Never let Escape turn a lost acknowledgement into a
                        // definite cancellation. Drop the form and invalidate
                        // listings started before the uncertain write.
                        let warning = crate::tr::transport_fixes::UNCONFIRMED.get();
                        this.status = Some(warning.into());
                        let authority = this.panes[pane]
                            .tab()
                            .remote
                            .as_ref()
                            .map(|r| r.authority.clone());
                        for side in 0..2 {
                            if let Some(r) = &mut this.panes[side].tab_mut().remote
                                && Some(&r.authority) == authority.as_ref()
                                && r.directory == dialog.directory
                            {
                                r.issue = Some(warning.into());
                                r.listing = false;
                                r.refresh = None;
                                this.refresh_remote(side, cx);
                            }
                        }
                    }
                    Ok(Outcome::Changed(reveal)) => {
                        this.status = Some(crate::tr::remote::done(&dialog.action.title()));
                        if let Some(tab) = &mut this.panes[pane].tab_mut().remote {
                            tab.issue = None;
                        }
                        this.refresh_remote_at(pane, reveal, cx);
                    }
                    // A cancelled chmod can still leave an unconfirmed write.
                    Err(error) if !cancelled || matches!(dialog.action, Action::Permissions(_)) => {
                        if matches!(dialog.action, Action::Permissions(_) | Action::Rename(_)) {
                            this.refresh_remote(pane, cx);
                        }
                        dialog.error = Some(error);
                        if matches!(dialog.action, Action::Connect) {
                            this.remote.sites.focus_host(window, cx);
                        } else if dialog.action.input() && !lost {
                            this.remote.input.read(cx).focus_handle.focus(window);
                        } else {
                            this.remote.focus.focus(window);
                        }
                        this.remote.dialog = Some(dialog);
                    }
                    _ => {
                        this.status = Some(crate::tr::remote::CANCELLED.get().into());
                        if matches!(dialog.action, Action::Rename(_) | Action::Mkdir) {
                            this.reload(0, cx);
                            this.reload(1, cx);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub fn dismiss_remote(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.cancel_site_removal(window, cx) {
            return;
        }
        if let Some(job) = &self.remote.job {
            job.cancel.store(true, Ordering::Release);
        } else {
            self.remote.dialog = None;
            self.transfer_controls = None;
            self.focus.focus(window);
        }
        cx.notify();
    }

    pub fn stop_remote(&mut self) {
        if let Some(job) = &self.remote.job {
            job.cancel.store(true, Ordering::Release);
        }
        for pane in &mut self.panes {
            for tab in &mut pane.tabs {
                tab.remote = None;
            }
        }
    }

    pub fn disconnect_remote(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.active;
        if self.keep_connection(pane, self.panes[pane].active_tab, cx) {
            return;
        }
        let tab = self.panes[pane].tab_mut();
        if let Some(remote) = tab.remote.take() {
            let path = tab.path.clone();
            let reveal = remote.local_cursor.clone();
            self.navigate_at(pane, path, false, reveal, cx);
            self.focus.focus(window);
            self.status = Some(crate::tr::remote::DISCONNECTED.get().into());
        } else {
            self.status = Some(crate::tr::remote::NOT_CONNECTED.get().into());
        }
        cx.notify();
    }

    fn replace_remote_rows(
        &mut self,
        pane: usize,
        mut entries: Vec<FileEntry>,
        reveal: Option<PathBuf>,
        reset: bool,
        cx: &mut Context<Self>,
    ) {
        let side = &mut self.panes[pane];
        if reset {
            side.editing_path = false;
            side.filter_visible = false;
            side.filter_input
                .update(cx, |field, cx| field.set_text("", cx));
        }
        let tab = side.tab_mut();
        if reset {
            tab.revision += 1;
            tab.entries = Default::default();
            tab.counts = Default::default();
            tab.visible.clear();
            tab.clear_selection();
            tab.cursor = None;
            tab.filter.clear();
            tab.scroll.scroll_to_item(0, ScrollStrategy::Top);
        }
        if let Some(remote) = &mut tab.remote {
            remote.issue = None;
            remote.listing = false;
            remote.refresh = None;
            remote.pending_reveal = None;
        }
        tab.error = None;
        tab.dirty = false;
        tab.loading = false;
        if !self.show_hidden {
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
        cx.notify();
    }

    pub fn refresh_remote(&mut self, pane: usize, cx: &mut Context<Self>) {
        self.refresh_remote_at(pane, None, cx);
    }

    fn refresh_remote_at(&mut self, pane: usize, reveal: Option<PathBuf>, cx: &mut Context<Self>) {
        if self.quitting || self.remote.busy() {
            return;
        }
        let tab = self.panes[pane].tab_mut();
        let Some(remote) = &mut tab.remote else {
            return;
        };
        if self.transfers.session_busy(&remote.client) {
            return;
        }
        if remote.listing {
            if reveal.is_some() {
                remote.pending_reveal = reveal;
            }
            tab.dirty = true;
            return;
        }
        if !remote.client.is_connected() && !remote.client.can_reconnect() {
            remote.issue = Some(crate::tr::remote::CONNECTION_LOST.get().into());
            cx.notify();
            return;
        }
        let dir = remote.directory.clone();
        let client = remote.client.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        remote.refresh = Some(cancel.clone());
        remote.listing = true;
        let id = tab.id;
        let worker = cancel.clone();
        let task = cx
            .background_executor()
            .spawn(async move { client.refresh(&dir, &worker) });
        cx.spawn(async move |view, cx| {
            let result = task.await;
            let _ = view.update(cx, |this, cx| {
                let Some(pane) = this.panes.iter().position(|p| p.tab().id == id) else {
                    if let Some(old) = this
                        .panes
                        .iter_mut()
                        .flat_map(|p| &mut p.tabs)
                        .find(|tab| tab.id == id)
                        && let Some(remote) = &mut old.remote
                        && remote
                            .refresh
                            .as_ref()
                            .is_some_and(|c| Arc::ptr_eq(c, &cancel))
                    {
                        remote.listing = false;
                        remote.refresh = None;
                    }
                    return;
                };
                let tab = this.panes[pane].tab_mut();
                let repeat = tab.dirty;
                let Some(remote) = &mut tab.remote else {
                    return;
                };
                if !remote
                    .refresh
                    .as_ref()
                    .is_some_and(|c| Arc::ptr_eq(c, &cancel))
                {
                    return;
                }
                remote.listing = false;
                remote.refresh = None;
                let pending = remote.pending_reveal.take();
                tab.dirty = false;
                match result {
                    Ok((dir, entries)) if dir == remote.directory => {
                        this.replace_remote_rows(pane, entries, reveal, false, cx)
                    }
                    Ok(_) => {
                        remote.issue = Some(crate::tr::remote::SERVER_PATH_CHANGED.get().into())
                    }
                    Err(error) => remote.issue = Some(error.to_string()),
                }
                if repeat
                    && this.panes[pane]
                        .tab()
                        .remote
                        .as_ref()
                        .is_some_and(|r| r.issue.is_none())
                {
                    this.refresh_remote_at(pane, pending, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn start_remote_polling(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.remote.polling {
            return;
        }
        self.remote.polling = true;
        cx.spawn_in(window, async move |view, cx| {
            loop {
                Timer::after(Duration::from_secs(10)).await;
                if !view
                    .update_in(cx, |this, window, cx| {
                        if this.quitting
                            || !this
                                .panes
                                .iter()
                                .flat_map(|p| &p.tabs)
                                .any(|t| t.remote.is_some())
                        {
                            this.remote.polling = false;
                            return false;
                        }
                        if window.is_window_active() && !this.overlay_open() && !this.commands_open
                        {
                            for i in 0..2 {
                                if this.panes[i]
                                    .tab()
                                    .remote
                                    .as_ref()
                                    .is_some_and(|r| !r.listing && r.issue.is_none())
                                {
                                    this.refresh_remote(i, cx);
                                }
                            }
                        }
                        true
                    })
                    .unwrap_or(false)
                {
                    break;
                }
            }
        })
        .detach();
    }

    pub fn submit_remote_path(
        &mut self,
        pane: usize,
        value: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if value.starts_with("sftp://") {
            self.panes[pane].editing_path = false;
            self.active = pane;
            self.show_connect(value, window, cx);
            return true;
        }
        let Some(remote) = self.panes[pane].tab().remote.as_ref() else {
            return false;
        };
        let path = remote.directory.join(value);
        self.panes[pane].editing_path = false;
        self.show_remote_dialog(
            pane,
            Action::Navigate {
                path,
                mode: Navigation::Open,
            },
            "",
            window,
            cx,
        );
        true
    }

    pub(crate) fn review_relay(
        &mut self,
        pane: usize,
        plan: Arc<crate::sftp::relay::Plan>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_remote_dialog(pane, Action::Relay(plan), "", window, cx);
    }

    pub(crate) fn review_transfer(
        &mut self,
        pane: usize,
        copy: Arc<crate::transfers::RemoteCopy>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_remote_dialog(pane, Action::Transfer(copy), "", window, cx);
    }

    fn edit_remote(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let tab = self.panes[self.active].tab();
        let Some(remote) = tab.remote.as_ref() else {
            return;
        };
        let Some(entry) = tab.current_entry().filter(|e| !e.is_dir && !e.is_symlink) else {
            self.status = Some(crate::tr::editor::REGULAR_FILE_REQUIRED.get().into());
            return;
        };
        let path = entry.path.clone();
        let uri = remote.uri(&path);
        let session = remote.client.clone();
        let editor = cx.new(|cx| crate::editor::FileEditor::remote(path, session, uri, cx));
        self.show_editor(editor, window, cx);
    }

    pub fn handle_remote_command(
        &mut self,
        command: Command,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let pane = self.active;
        let other = 1 - pane;
        let tab = self.panes[pane].tab();
        let other_tab = self.panes[other].tab();
        let incoming = tab.remote.is_some();
        let outgoing = other_tab.remote.is_some();
        if matches!(command, Command::Copy | Command::Move) && (incoming || outgoing) {
            if tab.archive.is_some() || other_tab.archive.is_some() {
                self.status = Some(crate::tr::remote::LOCAL_PANEL_REQUIRED.get().into());
            } else if matches!(command, Command::Move) {
                self.status = Some(crate::tr::remote::TRANSFER_REQUIRES_COPY.get().into());
            } else {
                let sources = self.selected_paths();
                if sources.is_empty() {
                    self.status = Some(crate::tr::remote::SELECTION_REQUIRED.get().into());
                    return true;
                }
                for side in [pane, other] {
                    if let Some(remote) = &self.panes[side].tab().remote
                        && !remote.client.is_connected()
                    {
                        self.review_reconnect(side, window, cx);
                        return true;
                    }
                }
                if incoming && outgoing {
                    match crate::sftp::relay::Plan::prepare(tab, other_tab, sources) {
                        Ok(plan) => self.review_relay(pane, Arc::new(plan), window, cx),
                        Err(error) => {
                            self.status = Some(error.into());
                            cx.notify();
                        }
                    }
                    return true;
                }
                let remote_pane = if incoming { pane } else { other };
                let local = self.panes[1 - remote_pane].tab();
                let server = self.panes[remote_pane].tab();
                match crate::transfers::RemoteCopy::prepare(local, server, outgoing, sources) {
                    Ok(copy) => self.show_remote_dialog(
                        remote_pane,
                        Action::Transfer(Arc::new(copy)),
                        "",
                        window,
                        cx,
                    ),
                    Err(message) => {
                        self.status = Some(message.into());
                        cx.notify();
                    }
                }
            }
            return true;
        }
        let Some(remote) = &tab.remote else {
            return false;
        };
        if matches!(
            command,
            Command::Refresh
                | Command::Edit
                | Command::Trash
                | Command::Undo
                | Command::Permissions
                | Command::Rename
        ) && !remote.client.is_connected()
        {
            if matches!(command, Command::Refresh)
                && remote.client.can_reconnect()
                && remote.issue.is_none()
            {
                self.refresh_remote(pane, cx);
                return true;
            }
            self.review_reconnect(pane, window, cx);
            return true;
        }
        let navigate = |path: PathBuf, mode| Action::Navigate { path, mode };
        let action = match command {
            Command::Edit => {
                if self.transfers.session_busy(&remote.client)
                    || self
                        .transfers
                        .write_conflict(&remote.authority, &remote.directory)
                {
                    self.status = Some(crate::tr::sftp::CONNECTION_BUSY.get().into());
                    return true;
                }
                if let Some(issue) = &remote.issue {
                    self.status = Some(issue.clone());
                    self.refresh_remote(pane, cx);
                    return true;
                }
                self.edit_remote(window, cx);
                return true;
            }
            Command::Open | Command::Preview => {
                if let Some(entry) = tab.current_entry() {
                    if entry.is_symlink {
                        self.status = Some(crate::tr::remote::SYMLINK_OPEN_DISABLED.get().into());
                        return true;
                    }
                    if entry.is_dir {
                        Some(navigate(entry.path.clone(), Navigation::Open))
                    } else if entry.size > crate::sftp::MAX_PREVIEW_BYTES {
                        self.status = Some(crate::tr::remote::PREVIEW_TOO_LARGE.get().into());
                        None
                    } else {
                        Some(Action::Preview(entry.path.clone()))
                    }
                } else if matches!(command, Command::Open) {
                    if let Some(parent) = remote.directory.parent() {
                        Some(navigate(parent.to_owned(), Navigation::Open))
                    } else {
                        self.disconnect_remote(window, cx);
                        return true;
                    }
                } else {
                    None
                }
            }
            Command::Parent => {
                if let Some(parent) = remote.directory.parent() {
                    Some(navigate(parent.to_owned(), Navigation::Open))
                } else {
                    self.disconnect_remote(window, cx);
                    return true;
                }
            }
            Command::Back => remote
                .back
                .last()
                .cloned()
                .map(|p| navigate(p, Navigation::Back)),
            Command::Forward => remote
                .forward
                .last()
                .cloned()
                .map(|p| navigate(p, Navigation::Forward)),
            Command::Trash | Command::Undo => {
                self.show_server_trash(matches!(command, Command::Undo), window, cx);
                return true;
            }
            Command::Permissions => {
                self.show_server_permissions(window, cx);
                return true;
            }
            Command::CreateDirectory => Some(Action::Mkdir),
            Command::Rename => {
                if remote.issue.is_some() || tab.dirty || remote.listing {
                    self.status = Some(crate::tr::remote_trash::STALE.get().into());
                    return true;
                }
                if let Some(entry) = tab.current_entry() {
                    let Some(name) = entry
                        .path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .filter(|n| !n.chars().any(char::is_control))
                    else {
                        self.status = Some(crate::tr::remote::NAME_NOT_EDITABLE.get().into());
                        return true;
                    };
                    let name = name.to_owned();
                    let action = match RenameSource::prepare(&remote.directory, entry) {
                        Ok(source) => Action::Rename(source),
                        Err(error) => {
                            self.status = Some(error.to_string());
                            return true;
                        }
                    };
                    self.show_remote_dialog(pane, action, &name, window, cx);
                } else {
                    self.status = Some(crate::tr::remote::RENAME_TARGET_REQUIRED.get().into());
                }
                return true;
            }
            Command::CopyPath => {
                let path = tab
                    .current_entry()
                    .map_or(&remote.directory, |entry| &entry.path);
                cx.write_to_clipboard(ClipboardItem::new_string(remote.uri(path)));
                self.status = Some(crate::tr::remote::ADDRESS_COPIED.get().into());
                return true;
            }
            Command::Connect | Command::Star => {
                let address = remote.uri(&remote.directory);
                self.show_connect(&address, window, cx);
                return true;
            }
            Command::CloseTab if self.panes[pane].tabs.len() == 1 => {
                self.disconnect_remote(window, cx);
                return true;
            }
            Command::Refresh
            | Command::ToggleHidden
            | Command::NewTab
            | Command::CloseTab
            | Command::SwapPanes
            | Command::FocusPath
            | Command::FocusFilter
            | Command::Disconnect
            | Command::Compare
            | Command::Sync
            | Command::Transfers
            | Command::Terminal => return false,
            _ => {
                self.status = Some(crate::tr::remote::SUPPORTED_ACTIONS.get().into());
                return true;
            }
        };
        if let Some(action) = action {
            self.show_remote_dialog(pane, action, "", window, cx);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::{authority, parse_address, single_name};
    use std::path::Path;
    #[test]
    fn marked_downloads_queue_during_staging_and_verify_the_destination_before_writing() {
        use super::{Login, RemoteTab};
        use crate::app::Tab;
        use crate::operations::volume;
        use crate::sftp::tests::Fixture;
        use crate::transfers::RemoteCopy;
        use std::{fs, sync::atomic::AtomicBool};

        let fixture = Fixture::new();
        let remote = fixture.0.join("remote");
        let files = ["a", "b", "c"].map(|name| remote.join(name));
        for file in &files {
            fs::write(file, b"data").unwrap();
        }
        let cancel = AtomicBool::new(false);
        let client = fixture.session();
        let (directory, entries) = client.list(&remote, &cancel).unwrap();
        let mut server = Tab::new(1, fixture.0.join("dest"));
        RemoteTab::install(
            &mut server,
            client.clone(),
            "dev@build".into(),
            Login::Keys,
            directory,
        );
        server.replace_entries(entries);
        server.cursor = None;
        let mut local = Tab::new(2, fixture.0.join("local"));
        local.directory_id = Some(volume::identity(&local.path).unwrap());
        // No listing refresh while the preceding job owns the queue.
        local.dirty = true;
        let first = RemoteCopy::prepare(&local, &server, false, files[..2].to_vec()).unwrap();
        let last = RemoteCopy::prepare(&local, &server, false, files[2..].to_vec()).unwrap();
        assert!(RemoteCopy::prepare(&local, &server, false, vec![remote.join("missing")]).is_err());
        let run =
            |copy| client.queued_transfer(copy, &cancel, &AtomicBool::new(false), |_, _, _, _| {});
        run(&first).unwrap();
        for name in ["a", "b"] {
            assert_eq!(fs::read(local.path.join(name)).unwrap(), b"data");
        }
        let original = fixture.0.join("original");
        fs::rename(&local.path, &original).unwrap();
        fs::create_dir(&local.path).unwrap();
        assert!(run(&last).is_err());
        assert!(!local.path.join("c").exists());
        assert!(!original.join("c").exists());
    }

    #[test]
    fn addresses_keep_ssh_alias_defaults_and_handle_ipv6_and_escaped_paths() {
        let (endpoint, path) = parse_address("prod-01").unwrap();
        assert_eq!(authority(&endpoint), "prod-01");
        assert_eq!(path, Path::new("."));
        let (endpoint, path) = parse_address("sftp://anna@[::1]:2201/Мои%20файлы").unwrap();
        assert_eq!(authority(&endpoint), "anna@[::1]:2201");
        assert_eq!(path, Path::new("/Мои файлы"));
    }
    #[test]
    fn rejects_passwords_options_and_traversal_before_launch() {
        for value in [
            "sftp://",
            "-oProxyCommand=x",
            "user:password@host",
            "user@a@b",
            "user@host:0",
            "a:65536",
            "host/../escape",
            "a/%2e%2e/b",
            "https://example.test",
            "[bad-ip]",
        ] {
            assert!(parse_address(value).is_err(), "{value}");
        }
        for name in ["", "..", ".", "dir/file", "../escape", "/absolute"] {
            assert!(single_name(name).is_err());
        }
        assert!(single_name("отчёт 01.pdf").is_ok());
    }
}
