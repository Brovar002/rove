use super::*;
use crate::terminal::TerminalLaunch;
use crate::workflow::TerminalTab;

fn session_location(tab: &TerminalTab, home: &Path) -> String {
    if let Some(host) = &tab.target.ssh {
        format!("{}  {}", host.authority, clean(&tab.target.directory))
    } else {
        caption(&tab.target.directory, home)
    }
}

const MIN_HEIGHT: f32 = 142.;
fn dock_height(preferred: f32, viewport: Pixels) -> f32 {
    preferred.clamp(MIN_HEIGHT, (f32::from(viewport) - 280.).max(MIN_HEIGHT))
}

fn icon_button(id: &'static str, image: Icon, hint: &'static str) -> Stateful<Div> {
    button(id, Tone::Quiet)
        .px_1()
        .w(px(28.))
        .child(glyph(image, DETAIL))
        .tooltip(move |_, cx| cx.new(|_| Tip(hint.into())).into())
}

impl Rove {
    pub(crate) fn expand_terminal(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.terminal_visible && !self.overlay_open() && !self.commands_open {
            self.terminal_resize = None;
            self.terminal_expanded = !self.terminal_expanded;
            self.select_terminal(self.active_terminal, w, cx);
        }
    }

    pub(crate) fn drag_terminal(
        &mut self,
        ev: &MouseMoveEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((origin, height)) = self.terminal_resize {
            if self.terminal_visible
                && !self.terminal_expanded
                && ev.pressed_button == Some(MouseButton::Left)
            {
                self.terminal_height = dock_height(
                    height + f32::from(origin - ev.position.y),
                    w.viewport_size().height,
                );
                cx.notify();
            } else {
                self.terminal_resize = None;
            }
        }
    }

    fn session_strip(&self, focused: bool, cx: &Context<Self>) -> Div {
        div()
            .flex()
            .flex_none()
            .h(px(35.))
            .px_2()
            .bg(rgb(BASE))
            .gap_1()
            .items_center()
            .border_b_1()
            .border_color(rgb(LINE))
            .child(
                div()
                    .id("terminal-tabs")
                    .h_full()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .overflow_x_scroll()
                    .track_scroll(&self.terminal_scroll)
                    .children(self.terminals.iter().enumerate().map(|(index, tab)| {
                        let view = tab.view.read(cx);
                        let current = self.active_terminal == index;
                        let exited = view.exit.is_some();
                        let exit_code = view.exit.and_then(crate::terminal::TerminalExit::code);
                        let close_hint = if exited {
                            tr::common::CLOSE_TAB.get()
                        } else {
                            tr::workflow::CLOSE_SESSION_HINT.get()
                        };
                        let path = session_location(tab, &self.home);
                        let ssh = tab.target.ssh.as_ref();
                        let label = if let Some(host) = ssh {
                            format!(
                                "{}  {}",
                                tr::ssh::LABEL.get(),
                                fit_name(&host.authority, 22)
                            )
                        } else if view.title.is_empty()
                            || tab.label == crate::platform::process::shell_name()
                        {
                            let directory = &tab.target.directory;
                            let subtitle = directory
                                .file_name()
                                .unwrap_or(directory.as_os_str())
                                .to_string_lossy();
                            format!(
                                "{}  {}",
                                crate::platform::process::shell_name(),
                                fit_name(&subtitle, 16)
                            )
                        } else {
                            fit_name(&tab.label, 25)
                        };
                        let status = if exited {
                            exit_code.map_or_else(
                                || tr::workflow::ENDED.get().to_owned(),
                                |code| tr::workflow::exit_code(&code),
                            )
                        } else {
                            String::new()
                        };
                        div()
                            .id(("terminal-tab", index))
                            .h_full()
                            .flex_none()
                            .max_w(px(310.))
                            .px_2()
                            .flex()
                            .items_center()
                            .gap_2()
                            .border_t_2()
                            .border_color(rgb(if current && focused {
                                CURSOR
                            } else if current {
                                MUTED
                            } else {
                                BASE
                            }))
                            .bg(rgb(if current { 0x1b2832 } else { BASE }))
                            .text_color(rgb(if current { TEXT } else { MUTED }))
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(0x253441)))
                            .when(self.terminals.len() > 1, |s| {
                                s.child(
                                    div()
                                        .text_size(px(10.5))
                                        .text_color(rgb(MUTED))
                                        .child((index + 1).to_string()),
                                )
                            })
                            .child(glyph(
                                if ssh.is_some() {
                                    Icon::Server
                                } else {
                                    Icon::Terminal
                                },
                                if ssh.is_some() && !exited {
                                    GREEN
                                } else if current && focused {
                                    ACCENT
                                } else {
                                    MUTED
                                },
                            ))
                            .child(
                                div()
                                    .id(("terminal-title", index))
                                    .text_size(px(11.5))
                                    .min_w_0()
                                    .truncate()
                                    .child(label)
                                    .tooltip(move |_, cx| {
                                        cx.new(|_| Tip(path.clone().into())).into()
                                    }),
                            )
                            .when(exited, |v| {
                                v.child(
                                    div()
                                        .flex_none()
                                        .text_size(px(10.5))
                                        .text_color(rgb(if exit_code == Some(0) {
                                            GREEN
                                        } else {
                                            RED
                                        }))
                                        .child(status),
                                )
                            })
                            .child(
                                div()
                                    .id(("close-terminal-tab", index))
                                    .h(px(22.))
                                    .w(px(22.))
                                    .rounded(px(3.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .hover(|s| s.bg(rgb(0x48282c)))
                                    .child(glyph(Icon::Close, DETAIL))
                                    .tooltip(move |_, cx| cx.new(|_| Tip(close_hint.into())).into())
                                    .on_click(cx.listener(move |this, _, w, cx| {
                                        cx.stop_propagation();
                                        this.close_terminal(index, w, cx);
                                    })),
                            )
                            .on_click(
                                cx.listener(move |this, _, w, cx| {
                                    this.select_terminal(index, w, cx)
                                }),
                            )
                    })),
            )
            .child(
                icon_button(
                    "new-terminal-session",
                    Icon::Plus,
                    if self.panes[self.active].tab().remote.is_some() {
                        tr::ssh::NEW_HINT.get()
                    } else {
                        tr::workflow::NEW_SESSION_HINT.get()
                    },
                )
                .on_click(
                    cx.listener(|this, _, w, cx| this.open_terminal(TerminalLaunch::Shell, w, cx)),
                ),
            )
            .when(!self.terminal_expanded, |v| {
                v.child(
                    icon_button(
                        "terminal-shrink",
                        Icon::Down,
                        tr::workflow::REDUCE_HEIGHT.get(),
                    )
                    .on_click(
                        cx.listener(|this, _, w, cx| this.adjust_terminal_height(-72., w, cx)),
                    ),
                )
                .child(
                    icon_button(
                        "terminal-grow",
                        Icon::ChevronUp,
                        tr::workflow::INCREASE_HEIGHT.get(),
                    )
                    .on_click(
                        cx.listener(|this, _, w, cx| this.adjust_terminal_height(72., w, cx)),
                    ),
                )
            })
            .child(
                icon_button(
                    "terminal-expand",
                    if self.terminal_expanded {
                        Icon::Collapse
                    } else {
                        Icon::Expand
                    },
                    if self.terminal_expanded {
                        tr::workflow::RESTORE_PANES_HINT.get()
                    } else {
                        tr::workflow::EXPAND_HINT.get()
                    },
                )
                .on_click(cx.listener(|this, _, w, cx| this.expand_terminal(w, cx))),
            )
            .when(!self.terminal_expanded, |s| {
                s.child(
                    button("hide-terminal-panel", Tone::Quiet)
                        .child(tr::workflow::HIDE.get())
                        .child(key(hotkey!(shift, "T")))
                        .tooltip(|_, cx| {
                            cx.new(|_| Tip(tr::workflow::HIDE_TERMINAL_HINT.get().into()))
                                .into()
                        })
                        .on_click(cx.listener(|this, _, w, cx| this.hide_terminal(w, cx))),
                )
            })
    }

    fn adjust_terminal_height(&mut self, by: f32, w: &mut Window, cx: &mut Context<Self>) {
        let max = w.viewport_size().height;
        self.terminal_height = dock_height(dock_height(self.terminal_height, max) + by, max);
        cx.notify();
    }

    pub(crate) fn terminal_panel(&self, w: &Window, cx: &Context<Self>) -> AnyElement {
        let focused = self.terminal_has_focus(w, cx);
        let height = dock_height(self.terminal_height, w.viewport_size().height);
        let expanded = self.terminal_expanded;
        let mut panel = div()
            .flex()
            .flex_col()
            .bg(rgb(PANEL))
            .overflow_hidden()
            .when(expanded, |p| {
                p.flex_1().min_h_0().border_t_1().border_color(rgb(LINE))
            })
            .when(!expanded, |p| {
                p.h(px(height)).flex_none().child(
                    div()
                        .id("terminal-resize")
                        .h(px(7.))
                        .bg(rgb(BASE))
                        .flex_none()
                        .flex()
                        .justify_center()
                        .items_center()
                        .cursor(CursorStyle::ResizeUpDown)
                        .hover(|s| s.bg(rgb(0x1b2832)))
                        .child(
                            div()
                                .w(px(58.))
                                .h(px(2.))
                                .rounded(px(2.))
                                .bg(rgb(if focused { ACCENT } else { 0x476479 })),
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, event: &MouseDownEvent, w, cx| {
                                w.prevent_default();
                                cx.stop_propagation();
                                this.terminal_resize = Some((event.position.y, height));
                            }),
                        ),
                )
            })
            .child(self.session_strip(focused, cx));
        if let Some(tab) = self.terminals.get(self.active_terminal) {
            let path = session_location(tab, &self.home);
            let session_id = tab.view.entity_id();
            let session = tab.view.read(cx);
            let remote = tab.target.ssh.is_some();
            let retry = remote && session.exit.is_some();
            let status: SharedString = match (remote, session.exit) {
                (true, Some(exit)) => exit.ssh_status().into(),
                (true, None) => tr::ssh::LABEL.get().into(),
                (false, Some(_)) => tr::workflow::SESSION_ENDED.get().into(),
                (false, None) => tr::workflow::STARTED_IN.get().into(),
            };
            panel = panel
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .overflow_hidden()
                        .px(px(12.))
                        .py(px(6.))
                        .child(tab.view.clone()),
                )
                .child(
                    div()
                        .h(px(26.))
                        .flex_none()
                        .px_3()
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_size(px(11.))
                        .text_color(rgb(MUTED))
                        .bg(rgb(BASE))
                        .border_t_1()
                        .border_color(rgb(SOFT))
                        .child(
                            div()
                                .flex_none()
                                .when(remote, |v| {
                                    let warning =
                                        session.exit.is_some_and(|exit| exit.code() != Some(0));
                                    v.text_color(rgb(if warning { GOLD } else { GREEN }))
                                })
                                .child(status),
                        )
                        .child(compact("terminal-cwd", path, 48))
                        .when(retry, |v| {
                            v.child(
                                button("ssh-reconnect", Tone::Quiet)
                                    .child(glyph(Icon::Refresh, ACCENT))
                                    .child(tr::ssh::RECONNECT.get())
                                    .on_click(cx.listener(move |this, _, w, cx| {
                                        this.reconnect_terminal(session_id, w, cx)
                                    })),
                            )
                        })
                        .when(!retry, |v| {
                            v.child(key(hotkey!(alt, "↵")))
                                .child(if expanded {
                                    tr::workflow::RESTORE_PANES.get()
                                } else {
                                    tr::workflow::EXPAND.get()
                                })
                                .when(self.terminals.len() > 1, |s| {
                                    s.child(key(hotkey!(control, "Tab")))
                                        .child(tr::workflow::SWITCH.get())
                                })
                                .child(key(if cfg!(target_os = "linux") {
                                    "Ctrl+Shift+N"
                                } else {
                                    "⌘T"
                                }))
                                .child(tr::common::NEW_ACTION.get())
                        })
                        .child(key(hotkey!("⌘", "Ctrl+Shift+", "W")))
                        .child(tr::common::CLOSE.get()),
                );
        }
        panel.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{MIN_HEIGHT, dock_height, px};
    #[test]
    fn bounded_terminal_reserves_space_for_panels() {
        assert_eq!(dock_height(10., px(560.)), MIN_HEIGHT);
        assert_eq!(dock_height(5000., px(560.)), 280.);
        assert_eq!(dock_height(360., px(900.)), 360.);
    }
}
