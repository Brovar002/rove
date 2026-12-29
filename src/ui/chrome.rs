use super::*;
use crate::{icons::mark, tr};

fn tool(id: &'static str, glyph: Icon, hint: &'static str, color: u32) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(30.))
        .min_w(px(31.))
        .px(px(6.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .gap(px(6.))
        .rounded(px(2.))
        .cursor_pointer()
        .text_color(rgb(if color == MUTED { DIRECTORY } else { color }))
        .hover(|s| s.bg(rgb(0x253441)).text_color(rgb(TEXT)))
        .tooltip(move |_, cx| cx.new(|_| Hint(hint)).into())
        .child(icon(glyph, rgb(color).into()))
}
fn separator() -> Div {
    div()
        .flex_none()
        .w(px(1.))
        .h(px(16.))
        .mx(px(7.))
        .bg(rgb(LINE))
}
fn drag_space() -> Div {
    div()
        .h_full()
        .min_w(px(8.))
        .flex_1()
        .window_control_area(WindowControlArea::Drag)
}
impl Rove {
    pub(super) fn titlebar(&self, width: Pixels, cx: &Context<Self>) -> impl IntoElement {
        let board = self.ai_visible && self.ai_expanded;
        let full_terminal = self.terminal_visible && self.terminal_expanded;
        let wide = width >= px(1120.);
        let tab = self.panes[self.active].tab();
        let remote = tab.remote.is_some();
        let local = tab.is_folder();
        let busy = self.ai.waiting() > 0 || self.ai.busy_count() > 0;
        div()
            .h(px(TITLE))
            .pl(px(crate::platform::TITLEBAR_INSET))
            .pr(px(10.))
            .flex_none()
            .flex()
            .items_center()
            .bg(rgb(BASE))
            .text_size(px(12.))
            .child(
                div()
                    .h_full()
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .window_control_area(WindowControlArea::Drag)
                    .child(mark())
                    .child(
                        div()
                            .font_weight(FontWeight::BOLD)
                            .text_size(px(16.))
                            .child("rove"),
                    ),
            )
            .when(board, |v| {
                v.child(drag_space())
                    .child(
                        div()
                            .min_w_0()
                            .max_w(px(470.))
                            .truncate()
                            .text_color(rgb(MUTED))
                            .child(files::compact_path(&tab.path, Some(&self.home))),
                    )
                    .child(separator())
                    .child(
                        tool(
                            "back-to-files",
                            Icon::ChevronLeft,
                            tr::panels::AGENTS_BACK_HINT.get(),
                            ACCENT,
                        )
                        .child(tr::panels::FILES.get())
                        .child(div().text_size(px(11.)).text_color(rgb(MUTED)).child("Esc"))
                        .on_click(cx.listener(|this, _, w, cx| {
                            this.ai_event(&crate::ai_panel::AiPanelEvent::Close, w, cx)
                        })),
                    )
            })
            .when(full_terminal && !board, |v| {
                v.child(separator())
                    .child(crate::tr::common::TERMINAL.get())
                    .child(drag_space())
                    .child(
                        tool(
                            "terminal-back",
                            Icon::ChevronLeft,
                            tr::panels::TERMINAL_BACK_HINT.get(),
                            ACCENT,
                        )
                        .child(tr::panels::RETURN_TO_FILES.get())
                        .child(crate::kit::key(hotkey!(shift, "T")))
                        .on_click(cx.listener(|this, _, w, cx| this.toggle_terminal(w, cx))),
                    )
            })
            .when(!board && !full_terminal, |v| {
                v.child(separator())
                    .child(
                        tool(
                            "sftp",
                            Icon::Server,
                            tr::panels::CONNECT_SFTP_HINT.get(),
                            if remote { 0x83cdbb } else { MUTED },
                        )
                        .when(remote || wide, |s| s.child("SFTP"))
                        .on_click(
                            cx.listener(move |this, _, w, cx| {
                                this.execute(Command::Connect, w, cx)
                            }),
                        ),
                    )
                    .child(
                        tool(
                            "compare-folders",
                            Icon::Compare,
                            tr::panels::COMPARE_FOLDERS_HINT.get(),
                            MUTED,
                        )
                        .on_click(
                            cx.listener(|this, _, w, cx| this.execute(Command::Compare, w, cx)),
                        ),
                    )
                    .when(local || tab.results.is_some(), |v| {
                        v.child(
                            tool(
                                "file-search",
                                Icon::Search,
                                tr::panels::SEARCH_HINT.get(),
                                MUTED,
                            )
                            .on_click(
                                cx.listener(|this, _, w, cx| this.execute(Command::Search, w, cx)),
                            ),
                        )
                    })
                    .child(
                        tool(
                            "hidden-toggle",
                            if self.show_hidden {
                                Icon::Eye
                            } else {
                                Icon::EyeOff
                            },
                            tr::panels::TOGGLE_HIDDEN_FILES_HINT.get(),
                            if self.show_hidden { ACCENT } else { MUTED },
                        )
                        .on_click(
                            cx.listener(|this, _, w, cx| {
                                this.execute(Command::ToggleHidden, w, cx)
                            }),
                        ),
                    )
                    .child(drag_space())
                    .child(
                        div()
                            .id("quick-jump")
                            .h(px(27.))
                            .w(px(if wide { 276. } else { 214. }))
                            .px(px(9.))
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .rounded(px(2.))
                            .bg(rgb(PANEL))
                            .border_l_2()
                            .border_color(rgb(0x355365))
                            .cursor_pointer()
                            .text_color(rgb(MUTED))
                            .hover(|s| s.border_color(rgb(0x476479)).text_color(rgb(TEXT)))
                            .tooltip(move |_, cx| {
                                cx.new(|_| {
                                    Hint(if local {
                                        tr::panels::QUICK_OPEN_HINT.get()
                                    } else {
                                        tr::panels::COMMANDS_HINT.get()
                                    })
                                })
                                .into()
                            })
                            .child(icon(Icon::Quick, rgb(ACCENT).into()))
                            .child(div().flex_1().child(if local {
                                tr::common::QUICK_OPEN.get()
                            } else {
                                tr::common::COMMANDS.get()
                            }))
                            .child(div().text_size(px(11.)).text_color(rgb(DIRECTORY)).child(
                                if local {
                                    hotkey!(primary, "P")
                                } else {
                                    hotkey!(primary, "K")
                                },
                            ))
                            .on_click(cx.listener(move |this, _, w, cx| {
                                if local {
                                    this.execute(Command::Jump, w, cx)
                                } else {
                                    this.show_commands(w, cx)
                                }
                            })),
                    )
                    .child(drag_space())
                    .when(tab.results.is_none() || self.terminal_visible, |bar| {
                        bar.child(
                            tool(
                                "open-terminal",
                                Icon::Terminal,
                                if remote {
                                    tr::ssh::OPEN_HINT.get()
                                } else {
                                    tr::panels::TERMINAL_HINT.get()
                                },
                                if self.terminal_visible {
                                    ACCENT
                                } else {
                                    DIRECTORY
                                },
                            )
                            .when(wide || remote, |s| {
                                s.child(if remote {
                                    tr::ssh::LABEL.get()
                                } else {
                                    tr::common::TERMINAL.get()
                                })
                            })
                            .on_click(cx.listener(|this, _, w, cx| this.toggle_terminal(w, cx))),
                        )
                    })
                    .when(local, |v| {
                        v.child(
                            tool("open-git", Icon::Git, tr::panels::GIT_HINT.get(), DIRECTORY)
                                .child("Git")
                                .on_click(
                                    cx.listener(|this, _, w, cx| this.execute(Command::Git, w, cx)),
                                ),
                        )
                        .child(
                            tool(
                                "open-agents",
                                Icon::Agents,
                                tr::panels::AGENTS_HINT.get(),
                                if self.ai.waiting() > 0 {
                                    MARKED
                                } else if busy || self.ai_visible {
                                    ACCENT
                                } else {
                                    DIRECTORY
                                },
                            )
                            .child(self.ai.button_label())
                            .on_click(
                                cx.listener(|this, _, w, cx| this.execute(Command::Codex, w, cx)),
                            ),
                        )
                    })
                    .child(separator())
                    .child(
                        tool(
                            "show-commands",
                            Icon::Command,
                            tr::panels::COMMAND_PALETTE_HINT.get(),
                            DIRECTORY,
                        )
                        .when(wide, |s| {
                            s.child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(rgb(MUTED))
                                    .child(hotkey!(primary, "K")),
                            )
                        })
                        .on_click(cx.listener(|this, _, w, cx| this.show_commands(w, cx))),
                    )
                    .child(
                        tool(
                            "show-transfers",
                            Icon::Clock,
                            if self.transfers.saved.rows.is_empty() {
                                tr::transfers::OPEN_HINT.get()
                            } else {
                                tr::saved_queue::BADGE.get()
                            },
                            if self.transfers.saved.warning {
                                MARKED
                            } else if self.operation_job.is_some()
                                || !self.transfers.saved.rows.is_empty()
                            {
                                ACCENT
                            } else {
                                MUTED
                            },
                        )
                        .when(!self.transfers.saved.rows.is_empty(), |v| {
                            v.child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(rgb(ACCENT))
                                    .child(self.transfers.saved.rows.len().to_string()),
                            )
                        })
                        .when(self.transfers.saved.warning, |v| {
                            v.child(div().text_color(rgb(MARKED)).child("!"))
                        })
                        .on_click(
                            cx.listener(|this, _, w, cx| this.execute(Command::Transfers, w, cx)),
                        ),
                    )
                    .child(
                        tool(
                            "settings",
                            Icon::Settings,
                            tr::panels::SETTINGS_HINT.get(),
                            MUTED,
                        )
                        .on_click(
                            cx.listener(|this, _, w, cx| this.execute(Command::Settings, w, cx)),
                        ),
                    )
            })
    }

    pub(super) fn command_line(&self, window: &Window, cx: &Context<Self>) -> impl IntoElement {
        let focused = self.shell_input.read(cx).focus_handle.is_focused(window);
        let tab = self.panes[self.active].tab();
        let branch = tab.git.branch();
        let path = files::compact_path(&tab.path, Some(&self.home));
        let compact = window.viewport_size().width < px(1060.);
        let max_cols = match (focused, compact) {
            (true, _) => 25,
            (false, true) => 33,
            _ => 46,
        };
        let shown = navigation::fit_name(&path, max_cols);
        let mode = if self.shell_running {
            MARKED
        } else if focused {
            CURSOR
        } else {
            ACCENT
        };
        let path_bg = 0x18394b;
        let branch_bg = 0x183731;
        div()
            .h(px(35.))
            .px(px(8.))
            .flex_none()
            .flex()
            .items_center()
            .bg(rgb(PANEL))
            .border_t_1()
            .border_color(rgb(if focused { FOCUS_BORDER } else { LINE }))
            .child(
                div()
                    .id("shell-prompt")
                    .h(px(25.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .text_size(px(11.5))
                    .cursor(CursorStyle::IBeam)
                    .child(
                        div()
                            .px(px(7.))
                            .h_full()
                            .flex()
                            .items_center()
                            .bg(rgb(mode))
                            .child(icon(Icon::Shell, rgb(CURSOR_TEXT).into())),
                    )
                    .child(crate::kit::wedge(mode, path_bg))
                    .child(
                        div()
                            .h_full()
                            .px(px(9.))
                            .flex()
                            .items_center()
                            .bg(rgb(path_bg))
                            .text_color(rgb(CURSOR))
                            .font_weight(FontWeight::MEDIUM)
                            .child(shown),
                    )
                    .child(crate::kit::wedge(
                        path_bg,
                        if branch.is_some() { branch_bg } else { PANEL },
                    ))
                    .tooltip(move |_, cx| {
                        cx.new(|_| {
                            crate::kit::Tip(format!("{path}   {}", hotkey!(control, "O")).into())
                        })
                        .into()
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, w, cx| {
                            w.prevent_default();
                            this.focus_shell(w, cx)
                        }),
                    ),
            )
            .when_some(branch, |v, name| {
                let tip = tr::panels::git_branch_hint(&name);
                v.child(
                    div()
                        .id("prompt-branch")
                        .h(px(25.))
                        .flex()
                        .items_center()
                        .flex_none()
                        .cursor_pointer()
                        .text_color(rgb(0x89debf))
                        .text_size(px(11.5))
                        .hover(|s| s.text_color(rgb(TEXT)))
                        .tooltip(move |_, cx| {
                            cx.new(|_| crate::kit::Tip(tip.clone().into())).into()
                        })
                        .child(
                            div()
                                .h_full()
                                .px(px(8.))
                                .gap(px(5.))
                                .flex()
                                .items_center()
                                .bg(rgb(branch_bg))
                                .child(icon(Icon::Git, rgb(0x89debf).into()))
                                .child(navigation::fit_name(
                                    name,
                                    if compact || focused { 15 } else { 25 },
                                )),
                        )
                        .child(crate::kit::wedge(branch_bg, PANEL))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, w, cx| {
                                w.prevent_default();
                                cx.stop_propagation();
                                this.execute(Command::Git, w, cx)
                            }),
                        ),
                )
            })
            .child(
                div()
                    .pl(px(4.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .child(icon(
                        Icon::Arrow,
                        rgb(if self.shell_running { MARKED } else { ACCENT }).into(),
                    )),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .key_context("RoveShell")
                    .child(self.shell_input.clone()),
            )
            .child(
                div()
                    .id("focus-shell")
                    .flex_none()
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .text_color(rgb(MUTED))
                    .text_size(px(11.))
                    .hover(|s| s.text_color(rgb(TEXT)))
                    .child(crate::platform::process::shell_name())
                    .when(!focused, |el| el.child(hotkey!("  ⌃", "  Ctrl+", "O")))
                    .on_click(cx.listener(|this, _, w, cx| this.focus_shell(w, cx))),
            )
            .child(separator())
            .child(
                div()
                    .id("run-interactive-command")
                    .text_size(px(11.))
                    .text_color(rgb(MUTED))
                    .px_2()
                    .cursor_pointer()
                    .hover(|s| s.text_color(rgb(TEXT)))
                    .tooltip(|_, cx| {
                        cx.new(|_| Hint(tr::panels::RUN_IN_TERMINAL_HINT.get()))
                            .into()
                    })
                    .child(hotkey!(option, "↵"))
                    .on_click(cx.listener(|this, _, w, cx| this.run_in_terminal(w, cx))),
            )
            .child(
                div()
                    .id("run-shell")
                    .px_2()
                    .text_color(rgb(if self.shell_running { MARKED } else { ACCENT }))
                    .cursor_pointer()
                    .child(if self.shell_running {
                        tr::panels::RUNNING.get()
                    } else {
                        "↵"
                    })
                    .on_click(cx.listener(|this, _, w, cx| {
                        if !this.shell_running {
                            this.run_shell(w, cx)
                        }
                    })),
            )
    }

    pub(super) fn function_bar(&self, width: Pixels, cx: &Context<Self>) -> impl IntoElement {
        let helpers = width >= px(1160.);
        div()
            .h(px(29.))
            .flex_none()
            .flex()
            .items_center()
            .bg(rgb(BASE))
            .px(px(5.))
            .border_t_1()
            .border_color(rgb(SOFT_LINE))
            .text_size(px(11.5))
            .text_color(rgb(DIRECTORY))
            .children(
                crate::shortcuts::KEY_NAMES
                    .iter()
                    .copied()
                    .enumerate()
                    .map(|(i, key)| {
                        let action = self.places.shortcuts.get(i);
                        let label = action.panel_label(self);
                        function_key(key, label.unwrap_or_else(|| action.label()))
                            .tooltip(move |_, cx| cx.new(|_| Hint(action.description())).into())
                            .when(label.is_none(), |v| v.opacity(0.35).cursor_default())
                            .when(label.is_some(), |v| {
                                v.on_click(
                                    cx.listener(move |this, _, w, cx| action.invoke(this, w, cx)),
                                )
                            })
                    }),
            )
            .when(helpers, |v| {
                v.child(separator())
                    .child(function_key("Tab", tr::panels::PANE.get()).on_click(
                        cx.listener(|this, _, w, cx| this.activate(1 - this.active, w, cx)),
                    ))
                    .child(
                        function_key("Space", tr::panels::SELECT.get())
                            .on_click(cx.listener(|this, _, w, cx| this.toggle_selected(w, cx))),
                    )
            })
    }
}

fn function_key(key: &'static str, label: &'static str) -> Stateful<Div> {
    let extra = matches!(key, "Tab" | "Space");
    div()
        .id(key)
        .h(px(24.))
        .min_w_0()
        .flex_1()
        .flex()
        .items_center()
        .justify_center()
        .gap(px(6.))
        .cursor_pointer()
        .hover(|s| s.bg(rgb(0x253441)).text_color(rgb(TEXT)))
        .child(
            div()
                .flex_none()
                .h_full()
                .flex()
                .items_center()
                .text_size(px(11.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(if extra { MUTED } else { ACCENT }))
                .child(key),
        )
        .child(div().min_w_0().truncate().child(label))
}
