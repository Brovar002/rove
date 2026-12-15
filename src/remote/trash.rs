use super::{Action, Dialog, Rove, URL_PATH};
use crate::sftp::trash::{Batch, Report};
use crate::{kit, theme::rgb, tr::remote_trash as text};
use gpui::{prelude::*, *};
use std::os::unix::ffi::OsStrExt;

#[derive(Clone)]
pub(super) struct Plan {
    authority: String,
    pub(super) batch: Batch,
    pub(super) restore: bool,
}

impl Plan {
    pub(super) fn title(&self) -> &'static str {
        if self.restore {
            text::RESTORE
        } else {
            text::TRASH
        }
        .get()
    }
    pub(super) fn confirm(&self) -> &'static str {
        if self.restore {
            text::RESTORE_HINT
        } else {
            text::MOVE_HINT
        }
        .get()
    }
    fn location(&self) -> String {
        format!(
            "sftp://{}{}",
            self.authority,
            percent_encoding::percent_encode(self.batch.folder.as_os_str().as_bytes(), URL_PATH)
        )
    }

    pub(super) fn details(&self) -> Div {
        let uri = self.location();
        let paths = self.batch.paths();
        let count = paths.len();
        let batch = self.batch.clone();
        let tooltip = uri.clone();
        let note = if self.restore {
            text::RESTORE_NOTE
        } else {
            text::MOVE_NOTE
        };
        let parent = self.batch.parent.display().to_string();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .whitespace_normal()
                    .text_color(rgb(0xb1c3cd))
                    .child(note.get()),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .child(crate::tr::remote::selected(&count))
                    .child(div().flex_1().min_w_0().truncate().child(parent)),
            )
            .child(
                uniform_list("trash-paths", count, move |range, _, _| {
                    batch
                        .paths()
                        .skip(range.start)
                        .take(range.len())
                        .map(|p| {
                            let name = p.file_name().unwrap().to_string_lossy().into_owned();
                            div().h(px(22.)).px_2().truncate().child(name)
                        })
                        .collect::<Vec<_>>()
                })
                .h(px(22. * count.min(4) as f32))
                .bg(rgb(0x101419)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(text::LOCATION.get())
                    .child(
                        div()
                            .id("trash-location")
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(rgb(0x83cdbb))
                            .child(crate::ui::navigation::fit_name(
                                &self.batch.folder.display().to_string(),
                                36,
                            ))
                            .tooltip(move |_, cx| {
                                cx.new(|_| kit::Tip(tooltip.clone().into())).into()
                            }),
                    )
                    .child(
                        kit::button("trash-copy", kit::Tone::Standard)
                            .child(text::COPY_PATH.get())
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(uri.clone()))
                            }),
                    ),
            )
    }
}

impl Rove {
    pub(super) fn show_server_trash(
        &mut self,
        restore: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pane = self.active;
        let tab = self.panes[pane].tab();
        let Some(remote) = tab.remote.as_ref() else {
            return;
        };
        let plan = if restore {
            let Some(saved) = self
                .remote
                .last_trash
                .as_ref()
                .filter(|p| p.authority == remote.authority)
            else {
                self.status = Some(text::NO_HISTORY.get().into());
                return;
            };
            saved.clone()
        } else {
            if remote.issue.is_some() || remote.listing {
                self.status = Some(text::REFRESH.get().into());
                return;
            }
            let batch = if tab.selection.is_empty() {
                Batch::prepare(&remote.directory, tab.current_entry().into_iter())
            } else {
                Batch::prepare(
                    &remote.directory,
                    tab.entries
                        .iter()
                        .filter(|e| tab.selection.contains(&e.path)),
                )
            };
            let batch = match batch {
                Ok(batch) if batch.paths().len() == tab.selection.len().max(1) => batch,
                Ok(_) => {
                    self.status = Some(text::STALE.get().into());
                    return;
                }
                Err(e) => {
                    self.status = Some(e.to_string());
                    return;
                }
            };
            Plan {
                authority: remote.authority.clone(),
                batch,
                restore: false,
            }
        };
        self.show_remote_dialog(pane, Action::Trash(plan), "", window, cx);
    }

    pub(super) fn finish_server_trash(
        &mut self,
        mut dialog: Dialog,
        report: Report,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Action::Trash(plan) = &dialog.action else {
            return;
        };
        if let Some(batch) = report.receipt {
            self.remote.last_trash = Some(Plan {
                authority: plan.authority.clone(),
                batch,
                restore: true,
            });
        } else if plan.restore {
            self.remote.last_trash = None;
        }
        let pane = dialog.pane;
        if let Some(error) = report.error {
            dialog.error = Some(
                text::Interrupted {
                    count: &report.done,
                    error: &error,
                }
                .render(),
            );
            self.remote.focus.focus(window);
            self.remote.dialog = Some(dialog);
        } else {
            self.status = Some(if plan.restore {
                text::restored(&plan.batch.parent.display())
            } else {
                text::moved(&plan.batch.folder.display())
            });
        }
        self.refresh_remote(pane, cx);
    }
}
