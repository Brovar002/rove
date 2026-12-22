use super::*;
use crate::{
    icons::Icon,
    kit::{Tip, Tone, button, glyph, key},
    remote::{RemoteAccept, RemoteDismiss},
    theme::rgb,
    tr::common,
};

const BASE: u32 = 0x101419;
const PANEL: u32 = 0x151b21;
const EDGE: u32 = 0x303f4b;
const SOFT: u32 = 0x9db7c7;
const DIM: u32 = 0x8293a1;
const TEXT: u32 = 0xd6e0e8;
const ACTIVE: u32 = 0x223542;
const LINK: u32 = 0x83cdbb;

fn label(name: &'static str) -> Div {
    div()
        .text_size(px(11.))
        .line_height(px(17.))
        .text_color(rgb(SOFT))
        .child(name)
}

impl Sites {
    fn field(&self, index: usize, name: &'static str, window: &Window, cx: &App) -> Div {
        let field = &self.inputs[index];
        let focus = field.read(cx).focus_handle.is_focused(window);
        div()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(3.))
            .child(label(name))
            .child(
                div()
                    .h(px(30.))
                    .border_1()
                    .border_color(rgb(if focus { LINK } else { EDGE }))
                    .bg(rgb(PANEL))
                    .px_1()
                    .flex()
                    .items_center()
                    .child(field.clone()),
            )
    }
}

impl Rove {
    fn site_list(&self, cx: &Context<Self>) -> Div {
        let sites = &self.remote.sites;
        let profiles = &self.places.sftp_profiles;
        div()
            .w(px(227.))
            .flex_none()
            .flex()
            .flex_col()
            .bg(rgb(BASE))
            .border_r_1()
            .border_color(rgb(EDGE))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_3()
                    .h(px(34.))
                    .child(label(text::SAVED_LIST.get()))
                    .child(label_count(profiles.len())),
            )
            .child(
                div()
                    .id("site-list")
                    .min_h_0()
                    .flex_1()
                    .overflow_y_scroll()
                    .track_scroll(&sites.scroll)
                    .when(profiles.is_empty(), |el| {
                        el.child(
                            div()
                                .px_3()
                                .py_2()
                                .line_height(px(18.))
                                .text_size(px(11.5))
                                .text_color(rgb(DIM))
                                .whitespace_normal()
                                .child(text::EMPTY.get()),
                        )
                    })
                    .children(profiles.iter().enumerate().map(|(i, profile)| {
                        let selected = Some(i) == sites.selected;
                        let address = profile.address.trim_start_matches("sftp://");
                        let full = profile.address.clone();
                        div()
                            .id(("sftp-site", i))
                            .px_3()
                            .h(px(48.))
                            .flex()
                            .flex_col()
                            .justify_center()
                            .cursor_pointer()
                            .border_l_2()
                            .border_color(rgb(if selected { LINK } else { BASE }))
                            .when(selected, |s| s.bg(rgb(ACTIVE)))
                            .when(!selected, |s| s.hover(|s| s.bg(rgb(PANEL))))
                            .child(
                                div()
                                    .truncate()
                                    .line_height(px(19.))
                                    .text_color(rgb(if selected { LINK } else { TEXT }))
                                    .child(profile.name.clone()),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .line_height(px(17.))
                                    .text_size(px(10.5))
                                    .text_color(rgb(DIM))
                                    .child(address.to_owned()),
                            )
                            .tooltip(move |_, cx| cx.new(|_| Tip(full.clone().into())).into())
                            .on_click(
                                cx.listener(move |this, _, w, cx| {
                                    this.fill_site(Some(i), "", w, cx)
                                }),
                            )
                    })),
            )
            .child(
                div()
                    .px_2()
                    .py_2()
                    .border_t_1()
                    .border_color(rgb(EDGE))
                    .child(
                        button("sftp-new", Tone::Quiet)
                            .w_full()
                            .child(glyph(Icon::Plus, LINK))
                            .child(text::NEW.get())
                            .child(key(hotkey!(primary, "N")))
                            .on_click(
                                cx.listener(|this, _, w, cx| this.fill_site(None, "", w, cx)),
                            ),
                    ),
            )
    }

    fn set_login(&mut self, password: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.remote.busy() || self.remote.sites.removing {
            return;
        }
        self.remote.sites.password = password;
        self.remote.sites.notice = None;
        if let Some(dialog) = self.remote.dialog.as_mut() {
            dialog.error = None;
        }
        self.remote
            .sites
            .focus(if password { USER } else { KEY }, window, cx);
        cx.notify();
    }

    fn site_fields(&self, window: &Window, cx: &Context<Self>) -> Div {
        let sites = &self.remote.sites;
        let err = self.remote.dialog.as_ref().and_then(|d| d.error.clone());
        let method = |password: bool, title: &'static str| {
            let active = sites.password == password;
            button(
                ("sftp-login", usize::from(password)),
                if active { Tone::Active } else { Tone::Standard },
            )
            .flex_1()
            .when(active, |b| b.child(glyph(Icon::Check, LINK)))
            .child(title)
            .child(key(if password {
                hotkey!(primary, "2")
            } else {
                hotkey!(primary, "1")
            }))
            .on_click(cx.listener(move |this, _, w, cx| this.set_login(password, w, cx)))
        };
        div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .p_4()
            .gap_2()
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        sites
                            .field(HOST, messages::HOST_LABEL.get(), window, cx)
                            .flex_1(),
                    )
                    .child(sites.field(PORT, text::PORT.get(), window, cx).w(px(83.))),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(sites.field(USER, text::USER.get(), window, cx).flex_1())
                    .child(sites.field(FOLDER, text::FOLDER.get(), window, cx).flex_1()),
            )
            .child(sites.field(NAME, text::NAME.get(), window, cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(label(text::AUTH.get()).w(px(122.)))
                    .child(method(false, text::KEYS.get()))
                    .child(method(true, text::PASSWORD.get())),
            )
            .map(|form| {
                if sites.password {
                    form.child(
                        div()
                            .h(px(50.))
                            .flex()
                            .flex_col()
                            .justify_center()
                            .child(label(text::PASSWORD_METHOD.get()).text_color(rgb(LINK)))
                            .child(label(text::PASSWORD_NOTE.get()).whitespace_normal()),
                    )
                } else {
                    form.child(sites.field(KEY, text::KEY_FILE.get(), window, cx))
                }
            })
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .items_center()
                    .text_size(px(11.))
                    .line_height(px(16.))
                    .whitespace_normal()
                    .map(|line| {
                        if let Some(error) = err {
                            line.text_color(rgb(0xf49e9a)).child(error)
                        } else if let Some(notice) = sites.notice {
                            line.text_color(rgb(LINK)).child(notice)
                        } else {
                            line.text_color(rgb(DIM))
                                .child(messages::CONNECTION_REQUIREMENTS.get())
                        }
                    }),
            )
    }

    fn site_buttons(&self, cx: &Context<Self>) -> Div {
        div()
            .flex()
            .items_center()
            .gap_2()
            .h(px(50.))
            .px_3()
            .border_t_1()
            .border_color(rgb(EDGE))
            .when(self.remote.sites.selected.is_some(), |row| {
                row.child(
                    button("sftp-remove", Tone::Quiet)
                        .child(glyph(Icon::Trash, 0xe29a91))
                        .child(text::REMOVE.get())
                        .on_click(cx.listener(|this, _, w, cx| this.ask_remove_site(w, cx))),
                )
            })
            .child(div().flex_1())
            .child(
                button("sftp-cancel", Tone::Quiet)
                    .child(common::CANCEL.get())
                    .child(key("Esc"))
                    .on_click(cx.listener(|this, _, w, cx| this.dismiss_remote(w, cx))),
            )
            .child(
                button("sftp-save", Tone::Standard)
                    .child(text::KEEP.get())
                    .child(key(hotkey!(primary, "S")))
                    .on_click(cx.listener(|this, _, w, cx| this.save_site(w, cx))),
            )
            .child(
                button("sftp-apply", Tone::Primary)
                    .child(messages::CONNECT_HINT.get())
                    .on_click(cx.listener(|this, _, w, cx| this.run_remote(w, cx))),
            )
    }

    fn remove_question(&self, name: &str, cx: &Context<Self>) -> Div {
        div()
            .p_4()
            .flex()
            .flex_col()
            .gap_4()
            .child(div().whitespace_normal().child(text::confirm_remove(&name)))
            .child(
                div()
                    .flex()
                    .justify_end()
                    .items_center()
                    .gap_2()
                    .child(
                        button("sftp-keep", Tone::Standard)
                            .child(common::CANCEL.get())
                            .child(key("Esc"))
                            .on_click(cx.listener(|this, _, w, cx| {
                                this.cancel_site_removal(w, cx);
                            })),
                    )
                    .child(
                        button("sftp-forget", Tone::Danger)
                            .child(text::REMOVE.get())
                            .child(key("↵"))
                            .on_click(
                                cx.listener(|this, _, w, cx| this.confirm_remove_site(w, cx)),
                            ),
                    ),
            )
    }

    pub(in crate::remote) fn connection_manager(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let selected = self
            .remote
            .sites
            .selected
            .and_then(|i| self.places.sftp_profiles.get(i));
        let confirm = selected.filter(|_| self.remote.sites.removing);
        let dialog = div()
            .flex()
            .flex_col()
            .w(px(if confirm.is_some() { 484. } else { 762. }))
            .border_1()
            .border_color(rgb(EDGE))
            .bg(rgb(PANEL))
            .text_color(rgb(TEXT))
            .shadow_lg()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .h(px(42.))
                    .px_3()
                    .bg(rgb(0x1b2b30))
                    .child(glyph(Icon::Server, LINK))
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_size(px(14.))
                            .child(text::TITLE.get()),
                    )
                    .child(div().flex_1())
                    .when(confirm.is_none(), |el| {
                        el.child(label(text::LIST_HINT.get()))
                    }),
            )
            .map(|v| {
                if let Some(p) = confirm {
                    v.child(self.remove_question(&p.name, cx))
                } else {
                    v.child(
                        div()
                            .flex()
                            .h(px(338.))
                            .child(self.site_list(cx))
                            .child(self.site_fields(window, cx)),
                    )
                    .child(self.site_buttons(cx))
                }
            });
        div()
            .absolute()
            .inset_0()
            .occlude()
            .bg(rgba(0x080e15b0))
            .flex()
            .items_center()
            .justify_center()
            .key_context("RoveRemote RoveSites")
            .track_focus(&self.remote.focus)
            .on_action(cx.listener(|this, _: &KeyLogin, w, cx| this.set_login(false, w, cx)))
            .on_action(cx.listener(|this, _: &PasswordLogin, w, cx| this.set_login(true, w, cx)))
            .on_action(cx.listener(|this, _: &RemoteDismiss, w, cx| this.dismiss_remote(w, cx)))
            .on_action(cx.listener(|this, _: &RemoteAccept, w, cx| {
                if this.remote.sites.removing {
                    this.confirm_remove_site(w, cx)
                } else {
                    this.run_remote(w, cx)
                }
            }))
            .on_action(cx.listener(|this, _: &SaveSite, w, cx| this.save_site(w, cx)))
            .on_action(cx.listener(|this, _: &NewSite, w, cx| this.fill_site(None, "", w, cx)))
            .on_action(cx.listener(|this, _: &NextSite, w, cx| this.move_site(1, w, cx)))
            .on_action(cx.listener(|this, _: &PreviousSite, w, cx| this.move_site(-1, w, cx)))
            .on_action(cx.listener(|this, _: &NextField, w, cx| this.move_field(1, w, cx)))
            .on_action(cx.listener(|this, _: &PreviousField, w, cx| this.move_field(-1, w, cx)))
            .on_action(cx.listener(|this, _: &RemoveSite, w, cx| this.ask_remove_site(w, cx)))
            .child(dialog)
            .into_any_element()
    }
}

fn label_count(n: usize) -> Div {
    div()
        .text_color(rgb(DIM))
        .text_size(px(11.))
        .child(n.to_string())
}
