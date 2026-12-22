//! Explicit connection profile editing. Selecting, saving and forgetting a
//! location are local operations. Only Connect submits a network request.
use super::{
    Action, InputEvent, RemoteState, Rove, TextInput,
    profiles::{self, Fields},
};
use crate::sftp::Login;
use crate::tr::{profiles as text, remote as messages};
use gpui::{prelude::*, *};

mod view;

actions!(
    rove_sites,
    [
        SaveSite,
        NewSite,
        NextSite,
        PreviousSite,
        NextField,
        PreviousField,
        KeyLogin,
        PasswordLogin,
        RemoveSite
    ]
);

pub(super) fn init(cx: &mut App) {
    let sites = Some("RoveSites");
    cx.bind_keys([
        KeyBinding::new("secondary-s", SaveSite, sites),
        KeyBinding::new("secondary-n", NewSite, sites),
        KeyBinding::new("down", NextSite, sites),
        KeyBinding::new("up", PreviousSite, sites),
        KeyBinding::new("tab", NextField, sites),
        KeyBinding::new("shift-tab", PreviousField, sites),
        KeyBinding::new("secondary-1", KeyLogin, sites),
        KeyBinding::new("secondary-2", PasswordLogin, sites),
        KeyBinding::new(crate::keymap::REMOVE, RemoveSite, sites),
    ]);
}

const HOST: usize = 0;
const PORT: usize = 1;
const USER: usize = 2;
const FOLDER: usize = 3;
const NAME: usize = 4;
const KEY: usize = 5;
const COUNT: usize = 6;

fn placeholders() -> [&'static str; COUNT] {
    [
        messages::ADDRESS_PLACEHOLDER.get(),
        text::PORT_HINT.get(),
        text::USER_HINT.get(),
        text::FOLDER_HINT.get(),
        text::NAME_HINT.get(),
        text::KEY_HINT.get(),
    ]
}

pub(super) struct Sites {
    inputs: [Entity<TextInput>; COUNT],
    _subscriptions: Vec<Subscription>,
    selected: Option<usize>,
    scroll: ScrollHandle,
    notice: Option<&'static str>,
    pub(super) removing: bool,
    password: bool,
}

impl RemoteState {
    pub(super) fn connecting(&self) -> bool {
        self.dialog
            .as_ref()
            .is_some_and(|d| matches!(d.action, Action::Connect))
    }
}

impl Sites {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Rove>) -> Self {
        let inputs = placeholders().map(|label| cx.new(|cx| TextInput::new(label, cx)));
        let mut subscriptions = Vec::new();
        for input in &inputs {
            let focus = input.read(cx).focus_handle.clone();
            subscriptions.push(cx.on_focus(&focus, window, |_, _, cx| cx.notify()));
            subscriptions.push(
                cx.subscribe_in(input, window, |this, _, event, window, cx| {
                    if !this.remote.connecting() || this.remote.busy() {
                        return;
                    }
                    match event {
                        InputEvent::Changed(_) => {
                            this.remote.sites.notice = None;
                            if let Some(dialog) = this.remote.dialog.as_mut() {
                                dialog.error = None;
                            }
                            cx.notify();
                        }
                        InputEvent::Submitted(_) => this.run_remote(window, cx),
                        InputEvent::Cancelled => this.dismiss_remote(window, cx),
                    }
                }),
            );
        }
        Self {
            inputs,
            _subscriptions: subscriptions,
            selected: None,
            scroll: ScrollHandle::new(),
            notice: None,
            removing: false,
            password: false,
        }
    }

    pub(super) fn update_language(&self, cx: &mut Context<Rove>) {
        for (field, label) in self.inputs.iter().zip(placeholders()) {
            field.update(cx, |field, cx| field.set_placeholder(label, cx));
        }
    }

    pub(super) fn fields(&self, cx: &App) -> Fields {
        let [host, port, user, folder, name, key] =
            self.inputs.each_ref().map(|f| f.read(cx).text());
        let login = if self.password {
            Login::Password
        } else if key.trim().is_empty() {
            Login::Keys
        } else {
            Login::Identity(key.trim().to_owned())
        };
        Fields {
            host,
            port,
            user,
            folder,
            name,
            login,
        }
    }

    fn focus(&self, index: usize, window: &mut Window, cx: &mut Context<Rove>) {
        self.inputs[index].update(cx, |field, cx| {
            field.focus_handle.focus(window);
            field.select_contents(cx);
        });
    }

    pub(super) fn focus_host(&self, window: &mut Window, cx: &mut Context<Rove>) {
        self.focus(HOST, window, cx);
    }

    fn fill(
        &mut self,
        fields: Fields,
        selected: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Rove>,
    ) {
        self.selected = selected;
        self.notice = None;
        self.removing = false;
        if let Some(index) = selected {
            self.scroll.scroll_to_item(index);
        }
        self.password = matches!(fields.login, Login::Password);
        let key = if let Login::Identity(key) = fields.login {
            key
        } else {
            String::new()
        };
        for (input, value) in self.inputs.iter().zip([
            fields.host,
            fields.port,
            fields.user,
            fields.folder,
            fields.name,
            key,
        ]) {
            input.update(cx, |f, cx| f.set_text(value, cx));
        }
        self.focus_host(window, cx);
    }
}

impl Rove {
    pub(super) fn site_error(&mut self, error: String, cx: &mut Context<Self>) {
        if let Some(dialog) = self.remote.dialog.as_mut() {
            dialog.error = Some(error);
        }
        self.remote.sites.notice = None;
        cx.notify();
    }

    pub(super) fn load_site(&mut self, initial: &str, window: &mut Window, cx: &mut Context<Self>) {
        let selected = self.places.sftp_profiles.iter().position(|p| {
            p.address == initial
                && self
                    .remote
                    .dialog
                    .as_ref()
                    .is_some_and(|d| d.login == p.login)
        });
        self.fill_site(selected, initial, window, cx);
    }

    fn fill_site(
        &mut self,
        index: Option<usize>,
        initial: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.remote.busy() {
            return;
        }
        let profile = index.and_then(|i| self.places.sftp_profiles.get(i));
        let fields = if let Some(p) = profile {
            Fields::from_address(&p.address, p.name.clone())
        } else if initial.is_empty() {
            Ok(Fields::default())
        } else {
            Fields::from_address(initial, String::new())
        };
        let login = profile.map(|p| p.login.clone()).unwrap_or_else(|| {
            if initial.is_empty() {
                Login::Keys
            } else {
                self.remote
                    .dialog
                    .as_ref()
                    .map(|d| d.login.clone())
                    .unwrap_or_default()
            }
        });
        if let Some(d) = self.remote.dialog.as_mut() {
            d.error = None;
        }
        let fields = fields.map(|mut f| {
            f.login = login;
            f
        });
        match fields {
            Ok(fields) => self.remote.sites.fill(fields, index, window, cx),
            Err(error) => {
                self.remote.sites.fill(Fields::default(), None, window, cx);
                self.site_error(error, cx);
            }
        }
        cx.notify();
    }

    fn move_site(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let n = self.places.sftp_profiles.len();
        if self.remote.busy() || self.remote.sites.removing || n == 0 {
            return;
        }
        let pos = self
            .remote
            .sites
            .selected
            .map_or(if delta > 0 { 0 } else { n - 1 }, |i| {
                (i as isize + delta).rem_euclid(n as isize) as usize
            });
        self.fill_site(Some(pos), "", window, cx);
    }

    fn move_field(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let sites = &self.remote.sites;
        if self.remote.busy() || sites.removing {
            return;
        }
        let current = sites
            .inputs
            .iter()
            .position(|f| f.read(cx).focus_handle.is_focused(window));
        let count = if sites.password { COUNT - 1 } else { COUNT };
        let pos = current.map_or(0, |i| {
            (i as isize + delta).rem_euclid(count as isize) as usize
        });
        sites.focus(pos, window, cx);
        cx.notify();
    }

    fn save_site(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.remote.connecting() || self.remote.busy() || self.remote.sites.removing {
            return;
        }
        let result = self.remote.sites.fields(cx).profile().and_then(|p| {
            profiles::put(
                &mut self.places.sftp_profiles,
                self.remote.sites.selected,
                p,
            )
        });
        match result {
            Err(error) => self.site_error(error, cx),
            Ok(index) => {
                self.fill_site(Some(index), "", window, cx);
                self.remote.sites.notice = Some(text::UPDATED.get());
                self.remember_session(window);
                cx.notify();
            }
        }
    }

    fn ask_remove_site(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.remote.busy() || self.remote.sites.selected.is_none() {
            return;
        }
        self.remote.sites.removing = true;
        self.remote.focus.focus(window);
        cx.notify();
    }

    fn confirm_remove_site(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.remote.busy() || !self.remote.sites.removing {
            return;
        }
        if let Some(i) = self.remote.sites.selected
            && i < self.places.sftp_profiles.len()
        {
            self.places.sftp_profiles.remove(i);
            self.fill_site(None, "", window, cx);
            self.remote.sites.notice = Some(text::REMOVED.get());
            self.remember_session(window);
            cx.notify();
        }
    }

    pub(super) fn cancel_site_removal(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.remote.connecting() && self.remote.sites.removing {
            self.remote.sites.removing = false;
            self.remote.sites.focus_host(window, cx);
            cx.notify();
            true
        } else {
            false
        }
    }
}
