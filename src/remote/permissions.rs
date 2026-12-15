use super::{Action, RemoteState, Rove};
use crate::{
    sftp::permissions::{Target, parse},
    theme::rgb,
    tr::{panels, remote_permissions as text, remote_trash},
};
use gpui::{prelude::*, *};

pub(super) fn can_apply(target: &Target, value: &str) -> bool {
    parse(value).is_ok_and(|mode| mode != target.current())
}

impl RemoteState {
    pub(super) fn editing_permissions(&self) -> bool {
        self.dialog
            .as_ref()
            .is_some_and(|d| matches!(d.action, Action::Permissions(_)))
    }
}

impl Rove {
    pub(super) fn show_server_permissions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let tab = self.panes[self.active].tab();
        let Some(remote) = &tab.remote else { return };
        if tab.dirty || remote.listing || remote.issue.is_some() {
            self.status = Some(remote_trash::STALE.get().into());
            return;
        }
        let entry = match tab.selection.len() {
            0 => tab.current_entry(),
            1 => tab.entries.iter().find(|e| tab.selection.contains(&e.path)),
            _ => None,
        };
        let Some(entry) = entry else {
            self.status = Some(text::SELECT.get().into());
            return;
        };
        match Target::prepare(&remote.directory, entry) {
            Ok(target) => {
                let mode = format!("{:03o}", target.current());
                self.show_remote_dialog(
                    self.active,
                    Action::Permissions(target),
                    &mode,
                    window,
                    cx,
                );
            }
            Err(error) => self.status = Some(error.to_string()),
        }
    }

    pub(super) fn permission_grid(&self, target: &Target, locked: bool, cx: &Context<Self>) -> Div {
        let input = self.remote.input.read(cx).text();
        let proposed = parse(&input).ok();
        let current = target.current();
        let name = target.path.file_name().unwrap_or_default();
        let label = match name.to_str() {
            Some(s) if !s.chars().any(char::is_control) => s.to_owned(),
            _ => format!("{name:?}"),
        };
        let mut grid = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .bg(rgb(0x101419))
                    .px_2()
                    .py_1()
                    .truncate()
                    .child(label),
            )
            .child(
                div()
                    .whitespace_normal()
                    .text_color(rgb(0xb1c3cd))
                    .child(text::NOTE.get()),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(text::current(&format_args!("{current:03o}")))
                    .child("→")
                    .child(
                        div()
                            .w(px(78.))
                            .h(px(30.))
                            .border_1()
                            .border_color(rgb(if proposed.is_none() {
                                0xe9a395
                            } else {
                                0x83cdbb
                            }))
                            .when(!locked, |el| el.child(self.remote.input.clone()))
                            .when(locked, |el| el.px_2().child(input)),
                    ),
            );
        let columns = [
            panels::READ,
            panels::WRITE,
            if target.is_dir() {
                panels::TRAVERSE
            } else {
                panels::EXECUTE
            },
        ];
        for (row, group) in [panels::OWNER, panels::GROUP, panels::OTHERS]
            .into_iter()
            .enumerate()
        {
            let mut cells = div().flex().items_center().gap_2().child(
                div()
                    .w(px(106.))
                    .text_color(rgb(0xb1c3cd))
                    .child(group.get()),
            );
            for (col, label) in columns.into_iter().enumerate() {
                let id = row * 3 + col;
                let bit = 0o400 >> id;
                let checked = proposed.is_some_and(|n| n & bit != 0);
                cells = cells.child(
                    div()
                        .id(("sftp-bit", id))
                        .flex_1()
                        .flex()
                        .items_center()
                        .h(px(28.))
                        .gap_2()
                        .px_2()
                        .border_1()
                        .border_color(rgb(if checked { 0x45897d } else { 0x354854 }))
                        .bg(rgb(if checked { 0x1b3836 } else { 0x101419 }))
                        .text_color(rgb(if checked { 0x9fe0d0 } else { 0x8c9faa }))
                        .child(if checked { "✓" } else { "·" })
                        .child(label.get())
                        .when(!locked && proposed.is_some(), |el| {
                            el.cursor_pointer()
                                .hover(|el| el.border_color(rgb(0x83cdbb)))
                                .on_mouse_down(MouseButton::Left, |_, w, _| w.prevent_default())
                                .on_click(cx.listener(move |this, _, w, cx| {
                                    if this.remote.busy() {
                                        return;
                                    }
                                    this.remote.input.update(cx, |input, cx| {
                                        if let Ok(mode) = parse(&input.text()) {
                                            input.set_text(format!("{:03o}", mode ^ bit), cx);
                                            input.select_contents(cx);
                                            input.focus_handle.focus(w);
                                        }
                                    });
                                    cx.notify();
                                }))
                        }),
                );
            }
            grid = grid.child(cells);
        }
        let owner_access = if target.is_dir() { 0o500 } else { 0o400 };
        let warning = match proposed {
            None => Some(text::DIGITS),
            Some(m) if current & !m & owner_access != 0 => Some(text::OWNER_WARNING),
            Some(m) if !current & m & 0o002 != 0 => Some(text::WRITABLE),
            _ => None,
        };
        grid.when_some(warning, |el, msg| {
            el.child(
                div()
                    .text_color(rgb(0xe9b985))
                    .whitespace_normal()
                    .child(msg.get()),
            )
        })
    }
}
