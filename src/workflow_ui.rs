//! File action dialogs. All filesystem work, including conflict metadata,
//! stays in the workers. Rendering uses only the draft and the latest snapshot.
pub(crate) mod controls;
pub(crate) mod paths;
mod progress;
mod sessions;
mod transfers;
use crate::{
    app::{NextArchiveFormat, PreviousArchiveFormat, Rove},
    archive::Format,
    files,
    icons::Icon,
    kit::{Tip, Tone, button, glyph, key},
    operations::{Conflict, ConflictChoice, OperationKind},
    theme::rgb,
    tr,
    ui::navigation::fit_name,
    workflow::OperationDraft,
};
use gpui::{prelude::*, *};
use std::path::Path;
use unicode_width::UnicodeWidthStr;

const SOURCE_HEIGHT: f32 = 28.;
const VISIBLE_SOURCES: usize = 5;
const BASE: u32 = 0x101419;
const PANEL: u32 = 0x151b21;
const LINE: u32 = 0x303f4b;
const SOFT: u32 = 0x24313b;
const TEXT: u32 = 0xd6e0e8;
const MUTED: u32 = 0x8293a1;
const DETAIL: u32 = 0x9db7c7;
const ACCENT: u32 = 0x62b5df;
const CURSOR: u32 = 0xc3dce8;
const GREEN: u32 = 0x83cdbb;
const GOLD: u32 = 0xd8d6ba;
const RED: u32 = 0xf49e9a;

fn operation_title(kind: OperationKind) -> (&'static str, Icon) {
    match kind {
        OperationKind::Copy | OperationKind::PasteCopy => (tr::common::COPY.get(), Icon::Copy),
        OperationKind::Move => (tr::common::MOVE_ITEMS.get(), Icon::Move),
        OperationKind::Trash => (tr::workflow::MOVE_TO_TRASH.get(), Icon::Trash),
        OperationKind::PackArchive(_) => (tr::archive_actions::TITLE.get(), Icon::Package),
        OperationKind::CreateDirectory => (tr::common::NEW_FOLDER.get(), Icon::FolderPlus),
    }
}

fn header(symbol: Icon, tone: u32, title: &'static str) -> Div {
    div()
        .h(px(46.))
        .bg(rgb(BASE))
        .flex_none()
        .flex()
        .items_center()
        .gap(px(10.))
        .px(px(20.))
        .border_b_1()
        .border_color(rgb(LINE))
        .child(glyph(symbol, tone))
        .child(
            div()
                .text_size(px(14.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(title),
        )
}

fn footer() -> Div {
    div()
        .h(px(60.))
        .flex_none()
        .px(px(18.))
        .flex()
        .items_center()
        .gap_2()
        .bg(rgb(BASE))
        .border_t_1()
        .border_color(rgb(SOFT))
}

// Do not let a newline, bidi override, or lossy UTF-8 conversion make two
// transfer targets look identical in the review.
pub(crate) fn clean(path: &Path) -> String {
    match path.to_str() {
        Some(name)
            if !name.chars().any(|c| {
                c.is_control()
                    || matches!(c, '\\' | '"' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            }) =>
        {
            name.to_owned()
        }
        _ => format!("{path:?}"),
    }
}

fn label(title: &'static str) -> Div {
    div()
        .flex_none()
        .text_color(rgb(MUTED))
        .text_size(px(11.))
        .child(title)
}

fn compact(id: impl Into<ElementId>, value: String, limit: usize) -> Stateful<Div> {
    let short = fit_name(&value, limit);
    div()
        .id(id)
        .flex_1()
        .min_w_0()
        .truncate()
        .when(short != value, |v| {
            v.tooltip(move |_, cx| cx.new(|_| Tip(value.clone().into())).into())
        })
        .child(short)
}

fn caption(path: &Path, home: &Path) -> String {
    if path
        .to_str()
        .is_some_and(|s| !s.chars().any(char::is_control))
    {
        files::compact_path(path, Some(home))
    } else {
        clean(path)
    }
}

/// Preserve the complete filename when it fits, shortening only its parent.
/// For a longer filename preserve its suffix and whole grapheme clusters.
pub(crate) fn fit_path(value: &str, columns: usize) -> String {
    if value.width() > columns
        && let Some((parent, name)) = value.rsplit_once('/')
        && !name.is_empty()
        && columns >= 8
    {
        let budget = columns.saturating_sub(name.width() + 1);
        if budget >= 3 {
            return format!("{}/{}", fit_name(parent, budget), name);
        }
        return format!("…/{}", fit_name(name, columns - 2));
    }
    fit_name(value, columns)
}

pub(crate) fn dialog_path(
    id: impl Into<ElementId>,
    value: &str,
    full: &Path,
    columns: usize,
) -> Stateful<Div> {
    let path = clean(full);
    div()
        .id(id)
        .min_w_0()
        .flex_1()
        .truncate()
        .child(fit_path(value, columns))
        .hoverable_tooltip(move |_, cx| paths::tooltip(&path, cx))
}

fn type_info(dir: bool, bytes: Option<u64>, peer: Option<u64>) -> String {
    if dir {
        return tr::common::FOLDER.get().into();
    }
    let Some(n) = bytes else {
        return tr::workflow::LINK.get().into();
    };
    let size = files::human_size(n);
    // A one-byte difference can disappear in a rounded size comparison.
    if peer.is_some_and(|m| n != m && files::human_size(m) == size) {
        format!("{n} B")
    } else {
        size
    }
}

fn timestamp(seconds: Option<i64>) -> String {
    seconds
        .and_then(|ts| chrono::DateTime::from_timestamp(ts, 0))
        .map_or_else(
            || "—".to_owned(),
            |d| {
                d.with_timezone(&chrono::Local)
                    .format("%d.%m.%Y %H:%M:%S")
                    .to_string()
            },
        )
}

fn conflict_side(c: &Conflict, incoming: bool, home: &Path) -> Div {
    let (path, is_dir, bytes, time, peer, heading, tint) = if incoming {
        (
            &c.source,
            c.source_is_dir,
            c.source_bytes,
            c.source_modified,
            Some(c.target_modified),
            tr::workflow::INCOMING.get(),
            ACCENT,
        )
    } else {
        (
            &c.target,
            c.target_is_dir,
            c.target_bytes,
            Some(c.target_modified),
            c.source_modified,
            tr::workflow::EXISTING.get(),
            DETAIL,
        )
    };
    let other_bytes = if incoming {
        c.target_bytes
    } else {
        c.source_bytes
    };
    let newer =
        bytes.is_some() && other_bytes.is_some() && matches!((time,peer),(Some(t),Some(p)) if t>p);
    let parent = path.parent().unwrap_or(path);
    div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .gap_1()
        .px_4()
        .py_3()
        .when(!incoming, |s| s.border_l_1().border_color(rgb(LINE)))
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .text_color(rgb(tint))
                        .font_weight(FontWeight::MEDIUM)
                        .child(heading),
                )
                .child(
                    div()
                        .text_color(rgb(TEXT))
                        .child(type_info(is_dir, bytes, other_bytes)),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(rgb(DETAIL))
                        .child(timestamp(time)),
                )
                .when(newer, |s| {
                    s.child(
                        div()
                            .text_size(px(10.5))
                            .text_color(rgb(GREEN))
                            .child(tr::workflow::NEWER.get()),
                    )
                }),
        )
        .child(
            div()
                .flex()
                .text_size(px(11.))
                .text_color(rgb(MUTED))
                .child(dialog_path(
                    ("parent-dir", usize::from(incoming)),
                    &caption(parent, home),
                    path,
                    38,
                )),
        )
}

fn conflict_choices(same: bool) -> &'static [ConflictChoice] {
    use ConflictChoice::*;
    if same {
        &[Skip, KeepBoth]
    } else {
        &[Replace, Skip, KeepBoth]
    }
}

fn next_choice(current: ConflictChoice, delta: isize, same: bool) -> ConflictChoice {
    let choices = conflict_choices(same);
    let pos = choices
        .iter()
        .position(|v| *v == current)
        .unwrap_or(choices.len() - 1) as isize;
    choices[(pos + delta).rem_euclid(choices.len() as isize) as usize]
}

impl Rove {
    pub(crate) fn cycle_conflict(&mut self, delta: isize, cx: &mut Context<Self>) {
        if let Some(c) = self
            .operation_snapshot
            .as_ref()
            .and_then(|s| s.conflict.as_ref())
        {
            self.conflict_choice = next_choice(self.conflict_choice, delta, c.same_item);
            cx.notify();
        }
    }

    fn conflict_dialog(&self, c: &Conflict, cx: &Context<Self>) -> Div {
        let name = clean(Path::new(c.target.file_name().unwrap_or_default()));
        let conflict_id = c.id;
        let warn = if c.same_item {
            tr::workflow::SAME_ITEM_CONFLICT.get()
        } else if c.target_is_dir {
            tr::workflow::REPLACE_FOLDER_WARNING.get()
        } else {
            tr::workflow::REPLACE_FILE_HINT.get()
        };
        div()
            .flex()
            .flex_col()
            .child(header(Icon::Alert, GOLD, tr::workflow::NAME_CONFLICT.get()))
            .child(
                div()
                    .px_5()
                    .py_4()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .items_center()
                            .text_color(rgb(TEXT))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(glyph(
                                if c.target_is_dir {
                                    Icon::Folder
                                } else {
                                    Icon::File
                                },
                                ACCENT,
                            ))
                            .child(dialog_path("collision-name", &name, &c.target, 76)),
                    )
                    .child(
                        div()
                            .bg(rgb(BASE))
                            .border_1()
                            .border_color(rgb(LINE))
                            .rounded(px(2.))
                            .flex()
                            .child(conflict_side(c, true, &self.home))
                            .child(conflict_side(c, false, &self.home)),
                    )
                    .child(
                        div()
                            .whitespace_normal()
                            .line_height(px(18.))
                            .text_size(px(11.5))
                            .text_color(rgb(DETAIL))
                            .child(warn),
                    ),
            )
            .child(
                footer()
                    .child(
                        button("cancel-conflict", Tone::Quiet)
                            .child(tr::common::CANCEL_BUTTON.get())
                            .child(key("Esc"))
                            .on_click(cx.listener(|this, _, w, cx| {
                                this.resolve_conflict(ConflictChoice::Cancel, w, cx)
                            })),
                    )
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(key("←"))
                            .child(key("→")),
                    )
                    .children(conflict_choices(c.same_item).iter().copied().map(|choice| {
                        let selected = self.conflict_choice == choice;
                        let (id, caption) = match choice {
                            ConflictChoice::KeepBoth => {
                                ("keep-conflict", tr::workflow::KEEP_BOTH.get())
                            }
                            ConflictChoice::Replace => {
                                ("replace-conflict", tr::common::REPLACE.get())
                            }
                            ConflictChoice::Skip => ("skip-conflict", tr::common::SKIP.get()),
                            ConflictChoice::Cancel => unreachable!(),
                        };
                        let danger = choice == ConflictChoice::Replace;
                        let tone = if danger {
                            Tone::Danger
                        } else if selected {
                            Tone::Primary
                        } else {
                            Tone::Standard
                        };
                        button(id, tone)
                            .min_w(px(if choice == ConflictChoice::KeepBoth {
                                141.
                            } else {
                                119.
                            }))
                            .when(selected && danger, |v| v.border_color(rgb(RED)))
                            .child(caption)
                            .when(selected, |s| s.child("↵"))
                            .on_click(cx.listener(move |this, event: &ClickEvent, w, cx| {
                                // A second click must not answer the next conflict in a batch.
                                if event.click_count() == 1
                                    && this
                                        .operation_snapshot
                                        .as_ref()
                                        .and_then(|s| s.conflict.as_ref())
                                        .is_some_and(|shown| shown.id == conflict_id)
                                {
                                    this.resolve_conflict(choice, w, cx);
                                }
                            }))
                    })),
            )
    }

    pub(crate) fn page_sources(&self, direction: isize, cx: &mut Context<Self>) {
        let visible = self.visible_sources();
        if let Some(draft) = &self.operation_draft
            && draft.sources.len() > visible
            && !self.has_conflict()
        {
            let first = {
                let scroll = draft.scroll.0.borrow();
                scroll
                    .deferred_scroll_to_item
                    .as_ref()
                    .map(|pos| pos.item_index)
                    .unwrap_or_else(|| {
                        (-f32::from(scroll.base_handle.offset().y) / SOURCE_HEIGHT).round() as usize
                    })
            };
            let next = first
                .saturating_add_signed(direction * visible as isize)
                .min(draft.sources.len() - visible);
            draft
                .scroll
                .scroll_to_item_strict(next, ScrollStrategy::Top);
            cx.notify();
        }
    }

    fn source_row(&self, draft: &OperationDraft, i: usize) -> Option<Div> {
        let path = draft.sources.get(i)?;
        let display = if draft.parent.is_some() {
            path.file_name()
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| path.clone())
        } else if let Some(archive) = &draft.archive {
            Path::new(archive.path().file_name().unwrap_or_default()).join(path)
        } else {
            path.clone()
        };
        let archive_path = draft.archive.as_ref().map(|a| a.path().join(path));
        let full = archive_path.as_deref().unwrap_or(path);
        let tab = self.panes[self.active].tab();
        let entry = tab.listed_entry(path);
        let (kind, tint) = entry
            .map(crate::icons::file_icon)
            .unwrap_or((Icon::ChevronRight, MUTED));
        Some(
            div()
                .w_full()
                .h(px(SOURCE_HEIGHT))
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .child(glyph(kind, tint))
                .child(dialog_path(
                    ("operation-source", i),
                    &caption(&display, &self.home),
                    full,
                    if entry.is_some() { 65 } else { 75 },
                ))
                .when_some(entry, |line, e| {
                    line.child(
                        div()
                            .flex_none()
                            .text_color(rgb(MUTED))
                            .text_size(px(11.))
                            .child(if e.is_dir {
                                tr::common::FOLDER.get().into()
                            } else {
                                files::human_size(e.size)
                            }),
                    )
                }),
        )
    }

    fn visible_sources(&self) -> usize {
        if self.transfer_controls.as_ref().is_some_and(|c| c.expanded) {
            2
        } else if self.transfer_controls.is_some() {
            4
        } else {
            VISIBLE_SOURCES
        }
    }
    fn operation_dialog(&self, draft: &OperationDraft, window: &Window, cx: &Context<Self>) -> Div {
        let (title, symbol) = if draft.archive.is_some() {
            (tr::workflow::EXTRACT_FROM_ARCHIVE.get(), Icon::Package)
        } else {
            operation_title(draft.kind)
        };
        let trash = draft.kind == OperationKind::Trash;
        let mkdir = draft.kind == OperationKind::CreateDirectory;
        let pack = matches!(draft.kind, OperationKind::PackArchive(_));
        let queued = self.operation_job.is_some();
        let confirm = if queued {
            tr::workflow::ADD_TO_QUEUE.get()
        } else if mkdir || pack {
            tr::workflow::CREATE.get()
        } else if draft.archive.is_some() {
            tr::common::EXTRACT.get()
        } else {
            title
        };
        let count = draft.sources.len();
        let dest_label = if mkdir {
            tr::common::FOLDER_NAME.get()
        } else if pack {
            tr::workflow::ARCHIVE_NAME.get()
        } else {
            tr::workflow::DESTINATION_FOLDER.get()
        };
        let root = draft
            .archive
            .as_ref()
            .map(|a| a.path())
            .unwrap_or(&draft.base);
        let last = if pack || mkdir { Some(root) } else { None };
        let mut body = div()
            .px_5()
            .py_4()
            .flex()
            .flex_col()
            .gap_3()
            .when(count != 0, |v| {
                v.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .flex()
                                .gap_2()
                                .items_center()
                                .child(label(if draft.archive.is_some() {
                                    tr::workflow::ARCHIVE_CONTENTS.get()
                                } else {
                                    tr::common::SOURCE.get()
                                }))
                                .when_some(draft.parent.as_deref(), |v, parent| {
                                    let path = draft
                                        .archive
                                        .as_ref()
                                        .map(|a| a.path().join(parent))
                                        .unwrap_or_else(|| parent.to_owned());
                                    v.child(
                                        dialog_path(
                                            "sources-folder",
                                            &caption(&path, &self.home),
                                            &path,
                                            56,
                                        )
                                        .text_color(rgb(DETAIL))
                                        .text_size(px(11.)),
                                    )
                                })
                                .when(count > self.visible_sources(), |v| {
                                    v.when(draft.parent.is_none(), |s| s.child(div().flex_1()))
                                        .child(key("PgUp"))
                                        .child(key("PgDn"))
                                }),
                        )
                        .child(
                            div()
                                .id("operation-sources")
                                .bg(rgb(BASE))
                                .rounded(px(2.))
                                .border_1()
                                .border_color(rgb(LINE))
                                .h(px(
                                    2. + SOURCE_HEIGHT * count.min(self.visible_sources()) as f32
                                ))
                                .overflow_hidden()
                                .child(
                                    uniform_list(
                                        "draft-sources",
                                        count,
                                        cx.processor(
                                            |this, range: std::ops::Range<usize>, _, _| {
                                                let Some(draft) = &this.operation_draft else {
                                                    return Vec::new();
                                                };
                                                range
                                                    .filter_map(|i| this.source_row(draft, i))
                                                    .collect::<Vec<_>>()
                                            },
                                        ),
                                    )
                                    .track_scroll(draft.scroll.clone())
                                    .h_full(),
                                ),
                        ),
                )
            })
            .when_some(last, |v, folder| {
                v.child(
                    div()
                        .flex()
                        .gap_2()
                        .items_center()
                        .child(glyph(Icon::Folder, ACCENT))
                        .child(dialog_path(
                            "output-folder",
                            &caption(folder, &self.home),
                            folder,
                            77,
                        )),
                )
            });
        if let OperationKind::PackArchive(selected) = draft.kind {
            body = body.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(label(tr::archive_actions::FORMAT.get()))
                    .children(Format::ALL.into_iter().map(|format| {
                        button(
                            format.label(),
                            if format == selected {
                                Tone::Active
                            } else {
                                Tone::Quiet
                            },
                        )
                        .child(format.label())
                        .on_click(cx.listener(
                            move |this, _, window, cx| this.set_archive_format(format, window, cx),
                        ))
                    }))
                    .child(div().flex_1())
                    .child(label(tr::archive_actions::CYCLE.get()))
                    .child(key("Tab")),
            );
        }
        if trash {
            body = body.child(
                div()
                    .whitespace_normal()
                    .text_color(rgb(DETAIL))
                    .child(tr::workflow::TRASH_CONFIRMATION.get()),
            );
        } else {
            let input = self.operation_input.read(cx).text();
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .items_center()
                            .child(glyph(
                                if draft.restored.is_some() {
                                    Icon::Folder
                                } else {
                                    Icon::Edit
                                },
                                MUTED,
                            ))
                            .child(label(dest_label)),
                    )
                    .child(
                        div()
                            .p(px(3.))
                            .rounded(px(2.))
                            .border_1()
                            .border_color(rgb(
                                if self.operation_error.is_some()
                                    && self
                                        .transfer_controls
                                        .as_ref()
                                        .is_none_or(|c| c.invalid.is_none())
                                {
                                    RED
                                } else if !self
                                    .operation_input
                                    .read(cx)
                                    .focus_handle
                                    .is_focused(window)
                                {
                                    LINE
                                } else {
                                    ACCENT
                                },
                            ))
                            .id("operation-destination")
                            .when(input.width() > 76, |field| {
                                field.hoverable_tooltip(move |_, cx| paths::tooltip(&input, cx))
                            })
                            .map(|field| {
                                if draft.restored.is_some() {
                                    field.child(
                                        div()
                                            .px_2()
                                            .py_1()
                                            .text_color(rgb(TEXT))
                                            .truncate()
                                            .child(self.operation_input.read(cx).text()),
                                    )
                                } else {
                                    field.child(self.operation_input.clone())
                                }
                            }),
                    ),
            );
        }
        if let Some(controls) = &self.transfer_controls {
            body = body.child(controls.view(draft.kind == OperationKind::Move, window, cx));
        }
        let heading = header(symbol, if trash { RED } else { ACCENT }, title)
            .when(draft.restored.is_some(), |row| {
                row.child(label(tr::saved_queue::WAS_SAVED.get()))
            })
            .child(div().flex_1())
            .when(count > 1, |v| {
                v.child(
                    div()
                        .text_size(px(11.5))
                        .text_color(rgb(DETAIL))
                        .child(tr::workflow::selected(&count)),
                )
            });
        div()
            .flex()
            .flex_col()
            .child(heading)
            .child(body.when_some(self.operation_error.clone(), |d, error| {
                d.child(
                    div()
                        .id("operation-invalid")
                        .max_h(px(64.))
                        .overflow_y_scroll()
                        .whitespace_normal()
                        .line_height(px(18.))
                        .text_color(rgb(RED))
                        .child(error),
                )
            }))
            .child(
                footer()
                    .when(queued, |bar| {
                        bar.child(glyph(Icon::Clock, GOLD))
                            .child(label(tr::workflow::QUEUE_HINT.get()))
                    })
                    .child(div().flex_1())
                    .child(
                        button("cancel-operation-dialog", Tone::Quiet)
                            .child(tr::common::CANCEL_BUTTON.get())
                            .child(key("Esc"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.dismiss_operation(window, cx)
                            })),
                    )
                    .child(
                        button(
                            "confirm-operation-dialog",
                            if trash { Tone::Danger } else { Tone::Primary },
                        )
                        .px_4()
                        .child(confirm)
                        .child("↵")
                        .on_click(
                            cx.listener(|this, _, window, cx| this.confirm_operation(window, cx)),
                        ),
                    ),
            )
    }

    fn cycle_format(&mut self, reverse: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(OperationKind::PackArchive(format)) =
            self.operation_draft.as_ref().map(|d| d.kind)
        {
            self.set_archive_format(format.next(reverse), window, cx);
        }
    }

    pub fn operation_overlay(&self, window: &Window, cx: &Context<Self>) -> AnyElement {
        let conflict = self
            .operation_snapshot
            .as_ref()
            .and_then(|s| s.conflict.as_ref());
        let content = if let Some(c) = conflict {
            self.conflict_dialog(c, cx)
        } else if let Some(draft) = &self.operation_draft {
            self.operation_dialog(draft, window, cx)
        } else {
            return div().into_any_element();
        };
        div()
            .id("operation-overlay")
            .absolute()
            .inset_0()
            .occlude()
            .bg(rgba(0x060b12b8))
            .flex()
            .items_center()
            .justify_center()
            .key_context(if conflict.is_some() {
                "RoveModal RoveConflict"
            } else if self
                .operation_draft
                .as_ref()
                .is_some_and(|d| matches!(d.kind, OperationKind::PackArchive(_)))
            {
                "RoveModal RoveOperation RovePack"
            } else if self.transfer_controls.is_some() {
                "RoveModal RoveOperation RoveOptions"
            } else {
                "RoveModal RoveOperation"
            })
            .on_action(
                cx.listener(|this, _: &NextArchiveFormat, w, cx| this.cycle_format(false, w, cx)),
            )
            .on_action(
                cx.listener(|this, _: &PreviousArchiveFormat, w, cx| {
                    this.cycle_format(true, w, cx)
                }),
            )
            .map(|overlay| controls::bind(overlay, cx))
            .track_focus(&self.dialog_focus)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .w(px(662.))
                    .rounded(px(2.))
                    .overflow_hidden()
                    .bg(rgb(PANEL))
                    .text_color(rgb(TEXT))
                    .border_1()
                    .border_color(rgb(0x476479))
                    .shadow_lg()
                    .child(content),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{ConflictChoice, fit_path, next_choice, type_info};
    use unicode_width::UnicodeWidthStr;

    #[test]
    fn path_shortening_keeps_filenames_and_whole_graphemes() {
        let path = format!("/work/{}/output.txt", "資料".repeat(34));
        let short = fit_path(&path, 30);
        assert!(
            short.starts_with("/work/") && short.ends_with("/output.txt") && short.width() <= 30
        );
        let value = format!("/work/{}.md", "e\u{301}".repeat(64));
        let short = fit_path(&value, 19);
        assert!(short.starts_with("…/e\u{301}") && short.ends_with(".md") && short.width() <= 19);
        assert_eq!(fit_path("~/short", 16), "~/short");
    }

    #[test]
    fn conflict_sizes_show_differences_hidden_by_rounding() {
        assert_eq!(type_info(false, Some(1234), Some(1235)), "1234 B");
        assert_eq!(type_info(false, Some(1234), Some(1234)), "1.2 KB");
    }

    #[test]
    fn conflict_selection_wraps_and_never_replaces_the_source() {
        use ConflictChoice::*;
        assert_eq!(next_choice(KeepBoth, -1, false), Skip);
        assert_eq!(next_choice(Skip, -1, false), Replace);
        assert_eq!(next_choice(Replace, -1, false), KeepBoth);
        for n in [-1, 1] {
            assert_eq!(next_choice(KeepBoth, n, true), Skip);
            assert_eq!(next_choice(Skip, n, true), KeepBoth);
        }
    }
}
