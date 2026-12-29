use super::{Action, RemoteAccept, RemoteDismiss, Rove};
use crate::theme::rgb;
use crate::workflow_ui::{clean, paths};
use gpui::{prelude::*, *};
const BASE: u32 = 0x101419;
const PANEL: u32 = 0x151b21;
const MUTED: u32 = 0x8c9faa;
const LINE: u32 = 0x354854;
const LINK: u32 = 0x83cdbb;

fn button(id: &'static str, text: &'static str, primary: bool) -> Stateful<Div> {
    div()
        .id(id)
        .px_3()
        .h(px(28.))
        .flex_none()
        .flex()
        .items_center()
        .border_1()
        .border_color(rgb(if primary { LINK } else { LINE }))
        .text_color(rgb(if primary { 0x112725 } else { 0xc6d4df }))
        .bg(rgb(if primary { LINK } else { PANEL }))
        .cursor_pointer()
        .hover(move |el| el.bg(rgb(if primary { 0xabe3d2 } else { 0x263542 })))
        .child(text)
}

impl Rove {
    pub fn remote_bar(&self, cx: &Context<Self>) -> AnyElement {
        let Some(remote) = &self.panes[self.active].tab().remote else {
            return div().into_any_element();
        };
        // Polls and failed operations flag issues. Avoid probing the SSH
        // process on every frame of a healthy connection.
        let problem = remote.issue.is_some();
        let offline = problem && !remote.client.is_connected();
        let info = if offline {
            crate::tr::remote::RECONNECT_HINT.get().to_owned()
        } else if remote.listing {
            crate::tr::remote::REFRESHING_LIST.get().into()
        } else if problem && self.panes[self.active].tab().error.is_some() {
            // The detailed error is already in the pane. Keep navigation
            // discoverable when the directory itself has gone away.
            format!(
                "{}   ·   {}",
                crate::tr::panels::PARENT_FOLDER_HINT.get(),
                crate::tr::panels::REFRESH_HINT.get()
            )
        } else {
            remote
                .issue
                .clone()
                .unwrap_or_else(|| crate::tr::remote::REFRESH_INTERVAL.get().into())
        };
        div()
            .flex_none()
            .h(px(52.))
            .px_3()
            .flex()
            .items_center()
            .gap_3()
            .bg(rgb(PANEL))
            .border_t_1()
            .border_color(rgb(LINE))
            .child(div().text_color(rgb(LINK)).child("SFTP"))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(div().truncate().child(remote.location()))
                    .child(
                        div()
                            .truncate()
                            .text_size(px(11.))
                            .text_color(rgb(if problem { 0xdf9a98 } else { MUTED }))
                            .child(info),
                    ),
            )
            .child(
                button(
                    "sftp-profiles",
                    if offline {
                        crate::tr::profiles::RECONNECT.get()
                    } else {
                        crate::tr::profiles::PROFILE_BUTTON.get()
                    },
                    false,
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    this.execute(crate::app::Command::Connect, window, cx)
                })),
            )
            .child(
                button(
                    "sftp-disconnect",
                    crate::tr::remote::DISCONNECT.get(),
                    false,
                )
                .on_click(cx.listener(|this, _, window, cx| this.disconnect_remote(window, cx))),
            )
            .into_any_element()
    }

    pub fn remote_overlay(&self, window: &Window, cx: &Context<Self>) -> AnyElement {
        if self.remote.connecting() && !self.remote.busy() {
            return self.connection_manager(window, cx);
        }
        let Some(dialog) = &self.remote.dialog else {
            return div().into_any_element();
        };
        let busy = self.remote.busy();
        let reconnect = !busy && dialog.error.is_some() && dialog.connection_lost();
        let protected =
            !reconnect && matches!(dialog.action, Action::Trash(_) | Action::Permissions(_));
        let can_apply = reconnect
            || match &dialog.action {
                Action::Permissions(target) => {
                    super::permissions::can_apply(target, &self.remote.input.read(cx).text())
                }
                _ => true,
            };
        let (hint, confirm) = match &dialog.action {
            Action::Trash(plan) => ("", plan.confirm()),
            Action::Permissions(_) => ("", crate::tr::remote_permissions::APPLY.get()),
            Action::Connect => (
                crate::tr::remote::HOST_LABEL.get(),
                crate::tr::remote::CONNECT_HINT.get(),
            ),
            Action::Rename(_) => (
                crate::tr::common::NEW_NAME.get(),
                crate::tr::remote::RENAME.get(),
            ),
            Action::Mkdir => (
                crate::tr::common::FOLDER_NAME.get(),
                crate::tr::remote::CREATE.get(),
            ),
            Action::Relay(_) => ("", crate::tr::common::COPY.get()),
            Action::Transfer(copy) if copy.upload => ("", crate::tr::remote::UPLOAD.get()),
            Action::Transfer(_) => ("", crate::tr::remote::DOWNLOAD.get()),
            Action::Preview(_) | Action::Navigate { .. } => ("", crate::tr::remote::RETRY.get()),
        };
        let confirm = if reconnect {
            crate::tr::profiles::RECONNECT.get()
        } else {
            confirm
        };
        let mut content = div()
            .w(px(620.))
            .max_w_full()
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(LINE))
            .flex()
            .flex_col()
            .shadow_lg()
            .child(
                div()
                    .h(px(42.))
                    .px_4()
                    .flex()
                    .items_center()
                    .gap_3()
                    .bg(rgb(0x1b2b30))
                    .child(div().text_color(rgb(LINK)).child(
                        if matches!(dialog.action, Action::Relay(_)) {
                            crate::tr::transfer_controls::RELAY.get()
                        } else {
                            "SFTP"
                        },
                    ))
                    .child(
                        div()
                            .text_size(px(14.))
                            .font_weight(FontWeight::MEDIUM)
                            .child(dialog.action.title()),
                    ),
            )
            .child(
                div()
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .when(
                        !dialog.context.is_empty()
                            && !matches!(dialog.action, Action::Transfer(_) | Action::Relay(_)),
                        |el| {
                            el.child(
                                paths::label("server-location", dialog.context.clone(), 72)
                                    .text_color(rgb(LINK)),
                            )
                        },
                    )
                    .when_some(
                        match &dialog.action {
                            Action::Transfer(copy) => Some((
                                &copy.sources,
                                paths::transfer(
                                    &copy.local,
                                    &copy.remote,
                                    &copy.authority,
                                    copy.upload,
                                ),
                            )),
                            Action::Relay(plan) => Some((&plan.sources, paths::relay(plan))),
                            _ => None,
                        },
                        |el, (sources, route)| {
                            let limit =
                                if self.transfer_controls.as_ref().is_some_and(|c| c.expanded) {
                                    1
                                } else {
                                    4
                                };
                            el.child(route)
                                .child(
                                    div()
                                        .text_color(rgb(MUTED))
                                        .child(crate::tr::remote::selected(&sources.len())),
                                )
                                .child(
                                    div()
                                        .px_3()
                                        .py_2()
                                        .bg(rgb(BASE))
                                        .flex()
                                        .flex_col()
                                        .children(sources.iter().take(limit).enumerate().map(
                                            |(i, p)| {
                                                let name = std::path::Path::new(
                                                    p.file_name().unwrap_or_default(),
                                                );
                                                paths::label(("remote-source", i), clean(name), 68)
                                            },
                                        ))
                                        .when(sources.len() > limit, |row| {
                                            row.child(div().text_color(rgb(MUTED)).child(
                                                crate::tr::remote::more(&(sources.len() - limit)),
                                            ))
                                        }),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.))
                                        .text_color(rgb(MUTED))
                                        .whitespace_normal()
                                        .line_height(px(16.))
                                        .child(crate::tr::remote::KEEP_EXISTING_NOTICE.get())
                                        .when(matches!(dialog.action, Action::Relay(_)), |d| {
                                            d.child(crate::tr::transfer_controls::VIA.get())
                                        }),
                                )
                        },
                    )
                    .when_some(
                        self.transfer_controls.as_ref().filter(|_| !reconnect),
                        |el, c| el.child(c.view(false, window, cx)),
                    )
                    .map(|el| match &dialog.action {
                        Action::Trash(plan) => el.child(plan.details()),
                        Action::Permissions(target) => el.child(self.permission_grid(
                            target,
                            busy || dialog.error.is_some(),
                            cx,
                        )),
                        _ => el,
                    })
                    .when(dialog.action.input() && !reconnect, |el| {
                        el.child(div().text_color(rgb(MUTED)).child(hint)).child(
                            div()
                                .h(px(30.))
                                .border_1()
                                .border_color(rgb(if busy { LINE } else { LINK }))
                                .when(!busy, |row| row.child(self.remote.input.clone()))
                                .when(busy, |row| {
                                    row.px_2()
                                        .truncate()
                                        .child(self.remote.input.read(cx).text())
                                }),
                        )
                    })
                    .when(matches!(dialog.action, Action::Connect), |el| {
                        el.child(
                            div()
                                .text_size(px(11.))
                                .text_color(rgb(MUTED))
                                .child(crate::tr::remote::ADDRESS_PLACEHOLDER.get()),
                        )
                        .child(
                            div()
                                .text_size(px(11.))
                                .line_height(px(18.))
                                .text_color(rgb(0xb1c3cd))
                                .whitespace_normal()
                                .child(crate::tr::remote::CONNECTION_REQUIREMENTS.get()),
                        )
                    })
                    .when_some(dialog.error.clone(), |el, error| {
                        el.child(
                            div()
                                .whitespace_normal()
                                .max_h(px(100.))
                                .overflow_hidden()
                                .text_color(rgb(0xe9a395))
                                .child(error),
                        )
                    })
                    .when(reconnect, |el| {
                        el.child(
                            div()
                                .whitespace_normal()
                                .text_color(rgb(LINK))
                                .child(crate::tr::remote::RECONNECT_NOTICE.get()),
                        )
                    })
                    .when_some(self.remote.job.as_ref(), |el, job| {
                        let (status, fraction) = job.status();
                        el.child(div().text_color(rgb(LINK)).child(status))
                            .when_some(fraction, |el, fraction| {
                                el.child(
                                    div()
                                        .h(px(3.))
                                        .bg(rgb(LINE))
                                        .child(div().h_full().w(relative(fraction)).bg(rgb(LINK))),
                                )
                            })
                    }),
            );
        content = content.child(
            div()
                .flex()
                .items_center()
                .justify_end()
                .px_4()
                .pb_4()
                .gap_2()
                .child(
                    button(
                        "sftp-cancel",
                        if busy {
                            crate::tr::remote::STOP_HINT.get()
                        } else {
                            crate::tr::common::CANCEL_HINT.get()
                        },
                        false,
                    )
                    .on_click(cx.listener(|this, _, window, cx| this.dismiss_remote(window, cx))),
                )
                .when(!busy && !(protected && dialog.error.is_some()), |row| {
                    row.child(
                        button("sftp-apply", confirm, true)
                            .when(!can_apply, |el| el.opacity(0.45).cursor_default())
                            .when(can_apply, |el| {
                                el.on_click(
                                    cx.listener(|this, _, window, cx| this.run_remote(window, cx)),
                                )
                            }),
                    )
                }),
        );
        div()
            .id("remote-overlay")
            .absolute()
            .inset_0()
            .occlude()
            .bg(rgba(0x080e15b0))
            .flex()
            .items_center()
            .justify_center()
            .key_context(if protected {
                "RoveRemote RoveProtected"
            } else if self.transfer_controls.is_some() && !reconnect {
                "RoveRemote RoveOptions"
            } else {
                "RoveRemote"
            })
            .map(|overlay| crate::workflow_ui::controls::bind(overlay, cx))
            .track_focus(&self.remote.focus)
            .on_action(
                cx.listener(|this, _: &RemoteAccept, window, cx| this.run_remote(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &RemoteDismiss, window, cx| this.dismiss_remote(window, cx)),
            )
            .child(content)
            .into_any_element()
    }
}
