use super::{FolderCompare, Kind, Node, Phase, RemoteView, Row, Stage, Status, Totals};
pub(super) use crate::workflow_ui::clean as path_text;
use crate::workflow_ui::paths;
use crate::{
    compare::{ACCENT, BASE, CURSOR, DARK, GOLD, GREEN, LINE, MUTED, PANEL, RED, ROW, SOFT, TEXT},
    files::human_size,
    icons::Icon,
    kit::{self, Tone},
    theme::rgb,
    tr::{common, compare as labels, shortcuts, sync_panel as text},
};
use gpui::{prelude::*, *};
use std::ops::Range;

const META: f32 = 108.;
const ACTION: f32 = 146.;
const MARK: f32 = 46.;

fn control(
    id: &'static str,
    key: &'static str,
    label: impl Into<SharedString>,
    tone: Tone,
    cx: &Context<FolderCompare>,
) -> Stateful<Div> {
    kit::button(id, tone)
        .child(label.into())
        .when(tone != Tone::Disabled, |el| {
            el.on_click(cx.listener(move |view, _, window, cx| {
                view.focus_handle.focus(window);
                view.remote_key(key, 0, cx);
            }))
        })
}

fn side_label(remote: &RemoteView, side: usize) -> &'static str {
    if side == remote.endpoint.index {
        "SFTP"
    } else {
        common::LOCAL.get()
    }
}

fn meta(node: Option<&Node>) -> String {
    match node {
        Some(Node::File(bytes)) => human_size(*bytes),
        Some(Node::Directory) => common::DIRECTORY_TAG.get().into(),
        Some(Node::Link) => labels::LINK.get().into(),
        Some(Node::Other) => "?".into(),
        None => "—".into(),
    }
}

fn summary(totals: &Totals) -> String {
    text::Selection {
        count: &totals.count,
        bytes: &human_size(totals.bytes),
        replace: &totals.replacements,
    }
    .render()
}

fn comparison_status(row: &Row, server: usize) -> (&'static str, u32) {
    match row.status {
        Status::LocalOnly | Status::RemoteOnly => {
            if matches!(row.status, Status::RemoteOnly) == (server == 0) {
                (labels::LEFT_ONLY.get(), ACCENT)
            } else {
                (labels::RIGHT_ONLY.get(), GREEN)
            }
        }
        Status::Different => (labels::STATUS_CHANGED.get(), GOLD),
        Status::Same => (labels::STATUS_SAME.get(), MUTED),
        Status::Conflict => (text::CONFLICT.get(), RED),
        Status::Skipped => (common::SKIP.get(), MUTED),
    }
}

fn summary_cell(value: impl Into<SharedString>) -> Div {
    div()
        .w(px(META))
        .flex_none()
        .pr_3()
        .text_right()
        .truncate()
        .child(value.into())
}

impl FolderCompare {
    fn remote_paths(&self, remote: &RemoteView) -> [String; 2] {
        std::array::from_fn(|side| {
            if side == remote.endpoint.index {
                format!(
                    "sftp://{}{}",
                    remote.endpoint.authority,
                    path_text(&self.roots[side])
                )
            } else {
                path_text(&self.roots[side])
            }
        })
    }

    fn remote_header(&self, remote: &RemoteView, columns: usize, cx: &Context<Self>) -> Div {
        let planning = remote.stage != Stage::Compare;
        let endpoint = |side: usize, path: String| {
            let from = remote.source == side;
            let caption = if planning {
                if from {
                    labels::FROM.get()
                } else {
                    common::TO.get()
                }
            } else {
                side_label(remote, side)
            };
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .px_3()
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(rgb(if planning && from { ACCENT } else { MUTED }))
                        .child(caption),
                )
                .child(paths::label(("sftp-root", side), path, columns))
        };
        let direction = |source: usize| {
            let action = if source == remote.endpoint.index {
                shortcuts::DOWNLOAD.get()
            } else {
                shortcuts::UPLOAD.get()
            };
            let tone = if remote.source == source {
                Tone::Active
            } else {
                Tone::Standard
            };
            if source == 0 {
                control("sftp-right", "right", format!("{action} →"), tone, cx)
            } else {
                control("sftp-left", "left", format!("← {action}"), tone, cx)
            }
        };
        let [left, right] = self.remote_paths(remote);
        div()
            .flex_none()
            .flex()
            .flex_col()
            .child(
                div()
                    .h(px(50.))
                    .pl(px(crate::platform::TITLEBAR_INSET))
                    .pr_3()
                    .pb_2()
                    .flex()
                    .gap_2()
                    .items_end()
                    .child(
                        div()
                            .h(px(28.))
                            .flex()
                            .gap_2()
                            .items_center()
                            .text_size(px(14.))
                            .font_weight(FontWeight::MEDIUM)
                            .child(kit::glyph(Icon::Compare, ACCENT))
                            .child(if planning {
                                text::REMOTE_PLAN.get()
                            } else {
                                text::REMOTE_COMPARE.get()
                            }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .h_full()
                            .window_control_area(WindowControlArea::Drag),
                    )
                    .when(self.phase == Phase::Running, |el| {
                        el.child(control(
                            "sftp-stop",
                            "ctrl-c",
                            labels::STOP_HINT.get(),
                            Tone::Standard,
                            cx,
                        ))
                    })
                    .child(control(
                        "sftp-hidden",
                        "alt-h",
                        common::HIDDEN_HINT.get(),
                        if self.hidden {
                            Tone::Active
                        } else {
                            Tone::Quiet
                        },
                        cx,
                    ))
                    .child(control(
                        "sftp-rescan",
                        "cmd-r",
                        labels::REFRESH_HINT.get(),
                        Tone::Quiet,
                        cx,
                    ))
                    .child(control(
                        "sftp-close",
                        "cmd-w",
                        if planning {
                            common::CLOSE.get()
                        } else {
                            common::CLOSE_HINT.get()
                        },
                        Tone::Quiet,
                        cx,
                    )),
            )
            .child(
                div()
                    .h(px(62.))
                    .flex()
                    .items_center()
                    .gap_1()
                    .border_y_1()
                    .border_color(rgb(LINE))
                    .bg(rgb(PANEL))
                    .child(endpoint(0, left))
                    .when(planning, |row| row.child(direction(1)).child(direction(0)))
                    .when(!planning, |row| {
                        row.child(
                            div()
                                .px_3()
                                .text_size(px(16.))
                                .text_color(rgb(ACCENT))
                                .child("↔"),
                        )
                    })
                    .child(endpoint(1, right)),
            )
    }

    fn remote_row(&self, index: usize, cx: &Context<Self>) -> Stateful<Div> {
        let remote = self.remote.as_ref().unwrap();
        let table = remote.table.as_ref().unwrap();
        let row_id = self.visible[index];
        let row = &table.rows[row_id];
        let planning = remote.stage != Stage::Compare;
        let direction = &table.by_source[remote.source];
        let item = direction.item_for_row[row_id].filter(|_| planning);
        let marked = item.is_some_and(|id| direction.marks[id]);
        let current = self.cursor == index;
        let (action, tone) = if let Some(id) = item {
            match direction.plan.items[id].kind {
                Kind::Directory => (labels::NEW_FOLDER.get(), ACCENT),
                Kind::Copy => (common::COPY.get(), GREEN),
                Kind::Replace => (common::REPLACE.get(), GOLD),
            }
        } else if planning && !matches!(row.status, Status::Skipped | Status::Conflict) {
            (text::KEEP.get(), MUTED)
        } else {
            comparison_status(row, remote.endpoint.index)
        };
        let mut path = path_text(&row.relative);
        if row.status != Status::Conflict
            && (matches!(row.local, Some(Node::Directory))
                || matches!(row.remote, Some(Node::Directory)))
        {
            path.push('/');
        }
        let sizes = |side: usize| {
            summary_cell(meta(if side == remote.endpoint.index {
                row.remote.as_ref()
            } else {
                row.local.as_ref()
            }))
            .text_size(px(11.))
            .text_color(rgb(if current { DARK } else { MUTED }))
        };
        let scan = self.cancel.clone();
        let source = remote.source;
        div()
            .id(("sftp-sync-op", index))
            .h(px(ROW))
            .w_full()
            .flex()
            .items_center()
            .cursor_pointer()
            .bg(rgb(if current { CURSOR } else { PANEL }))
            .text_color(rgb(if current {
                DARK
            } else if planning && !marked {
                MUTED
            } else {
                TEXT
            }))
            .when(!current, |el| el.hover(|s| s.bg(rgb(SOFT))))
            .child(
                div()
                    .w(px(MARK))
                    .flex_none()
                    .text_center()
                    .text_color(rgb(if current {
                        DARK
                    } else if marked {
                        ACCENT
                    } else {
                        MUTED
                    }))
                    .child(if marked {
                        "[×]"
                    } else if item.is_some() {
                        "[ ]"
                    } else {
                        ""
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .pr_2()
                    .truncate()
                    .child(path.clone()),
            )
            .tooltip(move |_, cx| cx.new(|_| kit::Tip(path.clone().into())).into())
            .child(sizes(0))
            .child(
                div()
                    .w(px(ACTION))
                    .flex_none()
                    .text_center()
                    .text_color(rgb(if current { DARK } else { tone }))
                    .child(action),
            )
            .child(sizes(1))
            .on_click(cx.listener(move |view, event: &ClickEvent, window, cx| {
                view.focus_handle.focus(window);
                // A stale paint cannot toggle a row after a rescan or a direction change.
                if std::sync::Arc::ptr_eq(&scan, &view.cancel)
                    && view.visible.get(index) == Some(&row_id)
                    && view.remote.as_ref().is_some_and(|v| {
                        v.source == source
                            && matches!(v.stage, Stage::Compare | Stage::Plan)
                            && (v.stage == Stage::Plan) == planning
                    })
                {
                    view.cursor = index;
                    if item.is_some() && event.click_count() == 1 {
                        view.remote_key("space", 0, cx);
                    }
                    cx.notify();
                }
            }))
    }

    fn remote_body(&self, remote: &RemoteView, cx: &mut Context<Self>) -> AnyElement {
        if self.visible.is_empty() {
            let description = match self.phase {
                Phase::Running => labels::PathsCompared {
                    paths: &self.progress.entries,
                    size: &human_size(self.progress.bytes),
                    status: &labels::COMPARING.get(),
                }
                .render(),
                Phase::Stopped => labels::COMPARISON_STOPPED.get().into(),
                Phase::Failed => self
                    .error
                    .clone()
                    .unwrap_or_else(|| labels::COMPARISON_INCOMPLETE.get().into()),
                Phase::Finished if remote.table.as_ref().is_none_or(|t| t.rows.is_empty()) => {
                    labels::EMPTY_FOLDERS.get().into()
                }
                Phase::Finished => labels::FOLDERS_MATCH.get().into(),
            };
            return div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .text_color(rgb(if self.phase == Phase::Failed {
                    RED
                } else {
                    MUTED
                }))
                .px_4()
                .gap_3()
                .child(
                    div()
                        .max_w_full()
                        .truncate()
                        .child(description.replace(char::is_control, " ")),
                )
                .when(matches!(self.phase, Phase::Failed | Phase::Stopped), |el| {
                    el.child(control(
                        "sftp-rescan-error",
                        "cmd-r",
                        labels::REFRESH_HINT.get(),
                        Tone::Standard,
                        cx,
                    ))
                })
                .into_any_element();
        }
        uniform_list(
            "sftp-sync-table",
            self.visible.len(),
            cx.processor(|view, range: Range<usize>, _, cx| {
                range
                    .map(|index| view.remote_row(index, cx))
                    .collect::<Vec<_>>()
            }),
        )
        .size_full()
        .track_scroll(self.scroll.clone())
        .into_any_element()
    }

    fn remote_summary(&self, remote: &RemoteView, cx: &Context<Self>) -> Div {
        let planning = remote.stage != Stage::Compare;
        let table = remote.table.as_ref();
        let selection = remote.selection();
        let total = if planning {
            selection.map(|s| summary(&s.totals)).unwrap_or_default()
        } else {
            table
                .map(|t| {
                    text::CompareTotals {
                        changed: &(t.rows.len() - t.same),
                        same: &t.same,
                    }
                    .render()
                })
                .unwrap_or_default()
        };
        div()
            .h(px(42.))
            .px_3()
            .flex_none()
            .flex()
            .items_center()
            .gap_2()
            .text_size(px(11.))
            .when(planning, |el| {
                el.child(
                    div()
                        .text_color(rgb(MUTED))
                        .child(text::DIRECTION_HINT.get()),
                )
            })
            .when(!planning, |el| {
                el.child(control(
                    "sftp-changes",
                    "1",
                    text::SHOW_CHANGES.get(),
                    if remote.all {
                        Tone::Quiet
                    } else {
                        Tone::Active
                    },
                    cx,
                ))
                .child(control(
                    "sftp-all",
                    "0",
                    text::SHOW_ALL.get(),
                    if remote.all {
                        Tone::Active
                    } else {
                        Tone::Quiet
                    },
                    cx,
                ))
            })
            .child(div().flex_1())
            .child(div().text_color(rgb(ACCENT)).child(total))
            .when_some(table.filter(|t| t.conflicts > 0), |el, t| {
                el.child(
                    div()
                        .text_color(rgb(RED))
                        .child(text::conflicts(&t.conflicts)),
                )
            })
            .when_some(table.filter(|t| t.skipped > 0), |el, t| {
                el.child(
                    div()
                        .text_color(rgb(MUTED))
                        .child(labels::skipped(&t.skipped)),
                )
            })
    }

    fn remote_footer(&self, remote: &RemoteView, cx: &Context<Self>) -> Div {
        let planning = remote.stage != Stage::Compare;
        let row = self.visible.get(self.cursor).and_then(|i| remote.row(*i));
        let can_preview = row.is_some_and(|r| matches!(r.local, Some(Node::File(_))));
        let selection = remote.selection();
        let active = selection.is_some_and(|s| s.totals.count > 0);
        let can_mark = selection.is_some_and(|s| !s.marks.is_empty());
        let all_marked =
            selection.is_some_and(|s| s.totals.count == s.marks.len() && !s.marks.is_empty());
        let detail = match row {
            Some(_) if planning && !can_mark => labels::EMPTY_DIRECTION.get().to_owned(),
            Some(row) if !planning => path_text(&row.relative),
            _ if planning => text::CHANGE_POLICY.get().into(),
            _ => String::new(),
        };
        div()
            .flex_none()
            .flex()
            .flex_col()
            .child(
                div()
                    .px_3()
                    .h(px(28.))
                    .min_w_0()
                    .text_size(px(11.))
                    .text_color(rgb(MUTED))
                    .truncate()
                    .child(detail),
            )
            .child(
                div()
                    .h(px(44.))
                    .flex_none()
                    .px_3()
                    .flex()
                    .gap_2()
                    .items_center()
                    .border_t_1()
                    .border_color(rgb(LINE))
                    .when(planning, |bar| {
                        bar.child(control(
                            "sftp-back",
                            "escape",
                            labels::BACK_TO_COMPARISON.get(),
                            Tone::Quiet,
                            cx,
                        ))
                        .child(control(
                            "sftp-check-all",
                            "cmd-a",
                            if all_marked {
                                labels::DESELECT_ALL.get()
                            } else {
                                labels::SELECT_ALL.get()
                            },
                            if can_mark {
                                Tone::Standard
                            } else {
                                Tone::Disabled
                            },
                            cx,
                        ))
                    })
                    .when(!planning, |bar| {
                        bar.child(control(
                            "sftp-preview",
                            "f3",
                            text::LOCAL_PREVIEW.get(),
                            if can_preview {
                                Tone::Standard
                            } else {
                                Tone::Disabled
                            },
                            cx,
                        ))
                    })
                    .child(div().flex_1())
                    .when(planning, |bar| {
                        bar.child(
                            div()
                                .text_size(px(11.))
                                .text_color(rgb(MUTED))
                                .child(labels::SELECTION_KEYS.get()),
                        )
                        .child(control(
                            "sftp-review",
                            "cmd-enter",
                            text::REVIEW.get(),
                            if active {
                                Tone::Primary
                            } else {
                                Tone::Disabled
                            },
                            cx,
                        ))
                    })
                    .when(!planning, |bar| {
                        bar.child(control(
                            "sftp-plan",
                            "cmd-shift-y",
                            labels::SYNC_HINT.get(),
                            Tone::Primary,
                            cx,
                        ))
                    }),
            )
    }

    fn remote_confirm(&self, remote: &RemoteView, cx: &Context<Self>) -> Div {
        let selection = remote.selection().unwrap();
        let upload = selection.plan.upload;
        let replace = selection.totals.replacements > 0;
        div()
            .absolute()
            .inset_0()
            .occlude()
            .bg(rgba(0x080e15b0))
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .w(px(620.))
                    .max_w_full()
                    .flex()
                    .flex_col()
                    .shadow_lg()
                    .border_1()
                    .border_color(rgb(LINE))
                    .bg(rgb(PANEL))
                    .child(
                        div()
                            .px_4()
                            .h(px(43.))
                            .flex()
                            .gap_2()
                            .items_center()
                            .bg(rgb(DARK))
                            .text_color(rgb(ACCENT))
                            .child(kit::glyph(Icon::Server, ACCENT))
                            .child(
                                div()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_size(px(14.))
                                    .child(if upload {
                                        text::CONFIRM_UPLOAD.get()
                                    } else {
                                        text::CONFIRM_DOWNLOAD.get()
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .p_4()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(paths::transfer(
                                &selection.plan.local,
                                &selection.plan.remote,
                                &remote.endpoint.authority,
                                upload,
                            ))
                            .child(
                                div()
                                    .mt_2()
                                    .text_color(rgb(if replace { GOLD } else { ACCENT }))
                                    .child(summary(&selection.totals)),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .line_height(px(17.))
                                    .text_color(rgb(MUTED))
                                    .child(if replace {
                                        text::BACKUP_NOTICE.get()
                                    } else {
                                        text::KEEP_NOTICE.get()
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .px_4()
                            .h(px(50.))
                            .border_t_1()
                            .border_color(rgb(LINE))
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap_2()
                            .child(control(
                                "sftp-cancel",
                                "escape",
                                common::CANCEL_HINT.get(),
                                Tone::Quiet,
                                cx,
                            ))
                            .child(control(
                                "sftp-enqueue",
                                "enter",
                                text::ENQUEUE.get(),
                                Tone::Primary,
                                cx,
                            )),
                    ),
            )
    }

    pub(in crate::compare) fn render_remote(
        &self,
        columns: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let remote = self.remote.as_ref().unwrap();
        let planning = remote.stage != Stage::Compare;
        div()
            .id("rove-sftp-compare")
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(rgb(BASE))
            .font_family(crate::platform::MONO_FONT)
            .text_size(px(12.))
            .line_height(px(ROW))
            .text_color(rgb(TEXT))
            .key_context("RoveCompare")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::key))
            .on_action(
                cx.listener(|view, _: &crate::app::Refresh, _, cx| view.remote_key("cmd-r", 0, cx)),
            )
            .on_action(
                cx.listener(|view, _: &crate::app::CloseTab, _, cx| {
                    view.remote_key("cmd-w", 0, cx)
                }),
            )
            .on_action(
                cx.listener(|view, _: &crate::app::Open, _, cx| view.remote_key("enter", 0, cx)),
            )
            .on_action(
                cx.listener(|view, _: &crate::app::Preview, _, cx| view.remote_key("f3", 0, cx)),
            )
            .on_action(cx.listener(|view, _: &crate::app::ToggleHidden, _, cx| {
                view.remote_key("alt-h", 0, cx)
            }))
            .on_action(cx.listener(|view, _: &crate::app::SyncFolders, _, cx| {
                view.remote_key("cmd-shift-y", 0, cx)
            }))
            .child(self.remote_header(remote, columns, cx))
            .child(self.remote_summary(remote, cx))
            .child(
                div()
                    .mx(px(6.))
                    .flex_1()
                    .min_h_0()
                    .border_1()
                    .border_color(rgb(LINE))
                    .bg(rgb(PANEL))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .h(px(29.))
                            .flex_none()
                            .flex()
                            .items_center()
                            .border_b_1()
                            .border_color(rgb(SOFT))
                            .text_size(px(11.))
                            .text_color(rgb(MUTED))
                            .child(
                                div()
                                    .w(px(MARK))
                                    .flex_none()
                                    .text_center()
                                    .child(if planning { "✓" } else { "" }),
                            )
                            .child(div().flex_1().min_w_0().child(common::PATH.get()))
                            .child(summary_cell(side_label(remote, 0)))
                            .child(div().w(px(ACTION)).flex_none().text_center().child(
                                if planning {
                                    labels::ACTION.get()
                                } else {
                                    labels::STATUS.get()
                                },
                            ))
                            .child(summary_cell(side_label(remote, 1))),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .overflow_hidden()
                            .child(self.remote_body(remote, cx)),
                    ),
            )
            .child(self.remote_footer(remote, cx))
            .when(remote.stage == Stage::Confirm, |view| {
                view.child(self.remote_confirm(remote, cx))
            })
            .into_any_element()
    }
}
