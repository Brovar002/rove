use super::*;
use crate::{
    files::human_size,
    icons::Icon,
    kit::{Tone, button, glyph, key},
    theme::rgb,
    workflow_ui::{clean, dialog_path},
};
use std::ops::Range;

const BASE: u32 = 0x101419;
const PANEL: u32 = 0x151b21;
const HEAD: u32 = 0x1b252e;
const LINE: u32 = 0x303f4b;
const SOFT: u32 = 0x24313b;
const TEXT: u32 = 0xd6e0e8;
const MUTED: u32 = 0x8c9faa;
const ACCENT: u32 = 0x62b5df;
const CURSOR: u32 = 0xc3dce8;
const INK: u32 = 0x14212a;
const GREEN: u32 = 0x91cda1;
const GOLD: u32 = 0xe1ce98;
const RED: u32 = 0xf49e9a;
const ROW: f32 = 28.;

fn heading(name: String, detail: impl Into<SharedString>, active: bool) -> Div {
    div()
        .h(px(31.))
        .flex_none()
        .px_3()
        .flex()
        .gap_3()
        .items_center()
        .bg(rgb(HEAD))
        .border_b_1()
        .border_color(rgb(LINE))
        .child(
            div()
                .text_color(rgb(if active { ACCENT } else { TEXT }))
                .font_weight(FontWeight::MEDIUM)
                .child(name),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_right()
                .truncate()
                .text_color(rgb(MUTED))
                .child(detail.into()),
        )
}

fn pane(focus: bool) -> Div {
    div()
        .flex()
        .flex_col()
        .min_w_0()
        .overflow_hidden()
        .bg(rgb(PANEL))
        .border_1()
        .border_color(rgb(if focus { ACCENT } else { LINE }))
}

fn row(active: bool, current: bool) -> Div {
    let bright = active && current;
    div()
        .w_full()
        .h(px(ROW))
        .px_2()
        .flex()
        .items_center()
        .gap_2()
        .cursor_pointer()
        .bg(rgb(if bright {
            CURSOR
        } else if current {
            SOFT
        } else {
            PANEL
        }))
        .text_color(rgb(if bright { INK } else { TEXT }))
        .when(!current, |el| el.hover(|s| s.bg(rgb(HEAD))))
}

impl Duplicates {
    fn header(&self, cx: &Context<Self>) -> Div {
        let review = self.review.is_some();
        let hidden = if self.hidden {
            Tone::Active
        } else {
            Tone::Quiet
        };
        div()
            .flex_none()
            .h(px(51.))
            .flex()
            .pl(px(crate::platform::TITLEBAR_INSET))
            .pr_3()
            .pb_2()
            .gap_2()
            .items_end()
            .child(
                div()
                    .h(px(28.))
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(glyph(Icon::Copy, ACCENT))
                    .child(
                        div()
                            .font_weight(FontWeight::MEDIUM)
                            .text_size(px(14.))
                            .child(tr::TITLE.get()),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .items_end()
                    .window_control_area(WindowControlArea::Drag)
                    .text_color(rgb(MUTED))
                    .child(dialog_path(
                        "duplicates-root",
                        &clean(&self.root),
                        &self.root,
                        48,
                    )),
            )
            .when(!self.running() && !review, |h| {
                h.child(
                    button("dup-hidden", hidden)
                        .child(common::HIDDEN_HINT.get())
                        .on_click(cx.listener(|view, _, _, cx| view.reload(true, cx))),
                )
                .child(
                    button("dup-refresh", Tone::Quiet)
                        .child(crate::tr::compare::REFRESH_HINT.get())
                        .on_click(cx.listener(|view, _, _, cx| view.reload(false, cx))),
                )
            })
            .child(
                button("dup-close", Tone::Quiet)
                    .child(if self.running() {
                        common::CANCEL_HINT.get()
                    } else if review {
                        common::BACK_HINT.get()
                    } else {
                        common::CLOSE_HINT.get()
                    })
                    .on_click(cx.listener(|view, _, _, cx| view.close(cx))),
            )
    }

    fn progress_text(&self) -> String {
        let p = self.progress;
        if self.token.load(Ordering::Acquire) {
            return tr::STOPPING.get().into();
        }
        let phase = match p.phase {
            Phase::Folders => tr::FOLDERS,
            Phase::Hashing => tr::HASHING,
            Phase::Comparing => tr::COMPARING,
            Phase::Verifying => tr::VERIFYING,
            Phase::Trashing => tr::BUSY,
        };
        if p.total == 0 {
            phase.get().to_owned()
        } else if p.total_bytes > 0 {
            format!(
                "{}   {} / {}   ·   {} / {}",
                phase.get(),
                p.done,
                p.total,
                human_size(p.bytes),
                human_size(p.total_bytes)
            )
        } else {
            format!("{}   {} / {}", phase.get(), p.done, p.total)
        }
    }

    fn status(&self) -> Div {
        let p = self.progress;
        div()
            .flex_none()
            .h(px(35.))
            .px_3()
            .flex()
            .items_center()
            .gap_4()
            .border_y_1()
            .border_color(rgb(LINE))
            .bg(rgb(PANEL))
            .when(!self.applying, |b| {
                b.child(div().text_color(rgb(MUTED)).child(tr::checked(&p.files)))
                    .when(p.skipped > 0, |b| {
                        b.child(div().text_color(rgb(GOLD)).child(tr::skipped(&p.skipped)))
                    })
                    .when(p.resource_forks > 0, |b| {
                        b.child(
                            div()
                                .text_color(rgb(GOLD))
                                .child(crate::tr::review::FORK_SKIPPED.get()),
                        )
                    })
                    .when(p.limited, |b| {
                        b.child(div().text_color(rgb(GOLD)).child(tr::LIMIT.get()))
                    })
            })
            .child(div().flex_1())
            .when(!self.running() && !self.groups.is_empty(), |b| {
                b.when(self.review.is_none(), |b| {
                    b.child(div().text_color(rgb(MUTED)).child(tr::potential(&format!(
                        "{}  ·  {}",
                        self.summary.copies,
                        human_size(self.summary.extra)
                    ))))
                })
                .child(
                    div()
                        .text_color(rgb(if self.summary.count == 0 { MUTED } else { GOLD }))
                        .child(
                            tr::Selection {
                                count: &self.summary.count,
                                size: &human_size(self.summary.bytes),
                            }
                            .render(),
                        ),
                )
            })
    }

    fn group_row(&self, i: usize, cx: &Context<Self>) -> Stateful<Div> {
        let set = &self.groups[i];
        let count = set.group.items.len();
        let keeper = &set.group.items[set.keeper].path;
        let name = clean(std::path::Path::new(keeper.file_name().unwrap_or_default()));
        let current = i == self.index;
        let muted = if current && self.groups_active {
            INK
        } else {
            MUTED
        };
        row(self.groups_active, current)
            .id(("duplicate-set", i))
            .border_l_2()
            .border_color(rgb(if set.marked.contains(&true) {
                GOLD
            } else if current && self.groups_active {
                CURSOR
            } else if current {
                SOFT
            } else {
                PANEL
            }))
            .child(
                div()
                    .w(px(23.))
                    .flex_none()
                    .text_color(rgb(muted))
                    .text_right()
                    .child((i + 1).to_string()),
            )
            .child(div().min_w_0().flex_1().truncate().child(name))
            .child(
                div()
                    .flex_none()
                    .text_color(rgb(muted))
                    .child(format!("×{count}")),
            )
            .child(
                div()
                    .w(px(76.))
                    .flex_none()
                    .text_right()
                    .child(human_size(set.group.extra())),
            )
            .on_click(cx.listener(move |v, e: &ClickEvent, _, cx| {
                v.select_group(i, cx);
                if e.click_count() == 2 {
                    v.focus_groups(false, cx);
                }
            }))
    }

    fn relative(&self, item: &Item) -> String {
        clean(item.path.strip_prefix(&self.root).unwrap_or(&item.path))
    }

    fn file_row(&self, index: usize, cx: &Context<Self>) -> Stateful<Div> {
        let group = self.index;
        let set = &self.groups[group];
        let current = index == set.cursor;
        let selected = current && !self.groups_active;
        let keep = index == set.keeper;
        let marked = set.marked[index];
        let file = &set.group.items[index];
        let (tag, color) = if keep {
            (tr::KEEP, GREEN)
        } else if marked {
            (tr::CONFIRM, GOLD)
        } else {
            (tr::COPY, MUTED)
        };
        row(!self.groups_active, current)
            .id(("duplicate-file", index))
            .child(
                div()
                    .id(("duplicate-tick", index))
                    .w(px(31.))
                    .flex_none()
                    .text_center()
                    .text_color(rgb(if selected { INK } else { color }))
                    .child(if marked {
                        "[×]"
                    } else if keep {
                        "◆"
                    } else {
                        "[ ]"
                    })
                    .on_click(cx.listener(move |v, _, _, cx| {
                        cx.stop_propagation();
                        if v.index == group
                            && let Some(s) = v.groups.get_mut(group)
                            && index < s.group.items.len()
                        {
                            s.cursor = index;
                            v.mark(false, cx);
                        }
                    })),
            )
            .child(dialog_path(
                ("duplicate-location", index),
                &self.relative(file),
                &file.path,
                49,
            ))
            .child(
                div()
                    .text_color(rgb(if selected { INK } else { color }))
                    .flex_none()
                    .text_size(px(11.))
                    .child(tag.get()),
            )
            .on_click(cx.listener(move |v, e: &ClickEvent, _, cx| {
                if v.index == group
                    && let Some(s) = v.groups.get_mut(group)
                    && index < s.group.items.len()
                {
                    s.cursor = index;
                    v.focus_groups(false, cx);
                    if e.click_count() == 2 {
                        v.open(true, cx);
                    }
                }
            }))
    }

    fn panels(&self, cx: &mut Context<Self>) -> Div {
        let selected = &self.groups[self.index];
        let groups = uniform_list(
            "duplicate-sets",
            self.groups.len(),
            cx.processor(|v, r: Range<usize>, _, cx| {
                r.map(|i| v.group_row(i, cx)).collect::<Vec<_>>()
            }),
        )
        .size_full()
        .track_scroll(self.group_scroll.clone());
        let files = uniform_list(
            "duplicate-files",
            selected.group.items.len(),
            cx.processor(|v, r: Range<usize>, _, cx| {
                r.map(|i| v.file_row(i, cx)).collect::<Vec<_>>()
            }),
        )
        .size_full()
        .track_scroll(self.file_scroll.clone());
        div()
            .size_full()
            .flex()
            .gap_2()
            .child(
                pane(self.groups_active)
                    .w(relative(0.36))
                    .child(heading(
                        tr::groups(&self.groups.len()),
                        tr::EXTRA.get(),
                        self.groups_active,
                    ))
                    .child(div().flex_1().min_h_0().child(groups)),
            )
            .child(
                pane(!self.groups_active)
                    .flex_1()
                    .child(heading(
                        tr::IDENTICAL.get().into(),
                        tr::per_file(&human_size(selected.group.size)),
                        !self.groups_active,
                    ))
                    .child(div().flex_1().min_h_0().child(files)),
            )
    }

    fn review_row(&self, index: usize, cx: &Context<Self>) -> Stateful<Div> {
        let review = self.review.as_ref().unwrap();
        let pair = &review.rows[index];
        let active = index == review.cursor;
        row(true, active)
            .id(("review-duplicate", index))
            .child(glyph(Icon::Trash, if active { INK } else { RED }))
            .child(dialog_path(
                ("review-remove", index),
                &self.relative(&pair.copy),
                &pair.copy.path,
                44,
            ))
            .child(
                div()
                    .flex_none()
                    .w(px(84.))
                    .text_right()
                    .child(human_size(pair.copy.stamp_size())),
            )
            .child(div().w(px(26.)).flex_none())
            .child(glyph(Icon::Check, if active { INK } else { GREEN }))
            .child(dialog_path(
                ("review-keep", index),
                &self.relative(&pair.keeper),
                &pair.keeper.path,
                44,
            ))
            .on_click(cx.listener(move |view, e: &ClickEvent, _, cx| {
                if let Some(review) = &mut view.review
                    && index < review.rows.len()
                {
                    review.cursor = index;
                    if e.click_count() == 2 {
                        view.open(true, cx);
                    }
                    cx.notify();
                }
            }))
    }

    fn body(&self, cx: &mut Context<Self>) -> AnyElement {
        if let Some(review) = &self.review {
            let list = uniform_list(
                "duplicate-review",
                review.rows.len(),
                cx.processor(|v, r: Range<usize>, _, cx| {
                    r.map(|i| v.review_row(i, cx)).collect::<Vec<_>>()
                }),
            )
            .size_full()
            .track_scroll(review.scroll.clone());
            return pane(true)
                .size_full()
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .px_3()
                        .gap_2()
                        .items_center()
                        .bg(rgb(HEAD))
                        .h(px(31.))
                        .child(div().flex_1().text_color(rgb(RED)).child(tr::CONFIRM.get()))
                        .child(div().w(px(146.)).flex_none())
                        .child(div().flex_1().text_color(rgb(GREEN)).child(tr::KEEP.get())),
                )
                .child(div().flex_1().min_h_0().child(list))
                .into_any_element();
        }
        if self.running() || self.groups.is_empty() {
            let message = if self.running() {
                self.progress_text()
            } else if self.token.load(Ordering::Acquire) {
                common::STOPPED.get().into()
            } else if self.message.as_ref().is_some_and(|(_, error)| *error) {
                tr::UNAVAILABLE.get().into()
            } else {
                tr::EMPTY.get().into()
            };
            return pane(false)
                .size_full()
                .items_center()
                .justify_center()
                .gap_1()
                .child(glyph(Icon::Copy, ACCENT))
                .child(message)
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(rgb(MUTED))
                        .child(tr::NOTE.get()),
                )
                .into_any_element();
        }
        self.panels(cx).into_any_element()
    }

    fn footer(&self, cx: &Context<Self>) -> Div {
        let review = self.review.is_some();
        let empty = self.groups.is_empty();
        let enabled = self.summary.count > 0;
        div()
            .flex_none()
            .flex()
            .flex_col()
            .when_some(self.message.clone(), |b, (message, error)| {
                b.child(
                    div()
                        .h(px(25.))
                        .px_3()
                        .text_color(rgb(if error { RED } else { GREEN }))
                        .truncate()
                        .child(message),
                )
            })
            .when_some(self.current(), |b, file| {
                b.child(
                    div()
                        .h(px(28.))
                        .px_3()
                        .flex()
                        .items_center()
                        .text_color(rgb(MUTED))
                        .child(dialog_path(
                            "duplicate-current",
                            &clean(&file.path),
                            &file.path,
                            112,
                        )),
                )
            })
            .when(review, |b| {
                b.child(
                    div()
                        .px_3()
                        .text_color(rgb(GOLD))
                        .child(tr::CONFIRMATION.get()),
                )
            })
            .when(!empty, |b| {
                b.child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .h(px(44.))
                        .border_t_1()
                        .border_color(rgb(LINE))
                        .px_2()
                        .gap_1()
                        .child(
                            button("dup-preview", Tone::Quiet)
                                .child(key("F3"))
                                .child(tr::PREVIEW.get())
                                .on_click(cx.listener(|v, _, _, cx| v.open(true, cx))),
                        )
                        .when(!review, |bar| {
                            bar.child(
                                button("dup-reveal", Tone::Quiet)
                                    .child(key("↵"))
                                    .child(tr::REVEAL.get())
                                    .on_click(cx.listener(|v, _, _, cx| v.open(false, cx))),
                            )
                            .child(
                                button("dup-switch", Tone::Quiet)
                                    .child(key("Tab"))
                                    .child(tr::SWITCH.get())
                                    .on_click(cx.listener(|v, _, _, cx| {
                                        v.focus_groups(!v.groups_active, cx)
                                    })),
                            )
                            .child(
                                button("dup-mark", Tone::Quiet)
                                    .child(key("Space"))
                                    .child(tr::MARK.get())
                                    .on_click(cx.listener(|v, _, _, cx| v.mark(false, cx))),
                            )
                            .child(
                                button("dup-keep", Tone::Quiet)
                                    .child(key("K"))
                                    .child(tr::PROTECT.get())
                                    .on_click(cx.listener(|v, _, _, cx| v.mark(true, cx))),
                            )
                        })
                        .child(div().flex_1())
                        .when(!review, |b| {
                            b.child(
                                button("dup-select", Tone::Standard)
                                    .child(if self.summary.count == self.summary.copies {
                                        tr::CLEAR.get()
                                    } else {
                                        tr::MARK_ALL.get()
                                    })
                                    .child(key(hotkey!(primary, "A")))
                                    .on_click(cx.listener(|v, _, _, cx| v.select_all(cx))),
                            )
                        })
                        .child(
                            button(
                                "dup-review",
                                if review {
                                    Tone::Danger
                                } else if enabled {
                                    Tone::Primary
                                } else {
                                    Tone::Disabled
                                },
                            )
                            .child(if review {
                                tr::CONFIRM.get()
                            } else {
                                tr::REVIEW.get()
                            })
                            .child(key(if review {
                                hotkey!(primary, "↵")
                            } else {
                                "F8"
                            }))
                            .on_click(cx.listener(move |v, _, _, cx| v.review(review, cx))),
                        ),
                )
            })
    }
}

impl Render for Duplicates {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let page = ((f32::from(window.viewport_size().height) - 200.) / ROW).max(1.) as isize;
        div()
            .id("rove-duplicates")
            .key_context("RoveDuplicates")
            .track_focus(&self.focus_handle)
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(rgb(BASE))
            .font_family(crate::platform::MONO_FONT)
            .text_size(px(12.))
            .line_height(px(ROW))
            .text_color(rgb(TEXT))
            .on_action(cx.listener(|v, _: &Close, _, cx| v.close(cx)))
            .on_action(cx.listener(|v, _: &Stop, _, cx| {
                if v.running() {
                    v.close(cx)
                }
            }))
            .on_action(cx.listener(|v, _: &Up, _, cx| v.navigate(-1, cx)))
            .on_action(cx.listener(|v, _: &Down, _, cx| v.navigate(1, cx)))
            .on_action(cx.listener(move |v, _: &PageUp, _, cx| v.navigate(-page, cx)))
            .on_action(cx.listener(move |v, _: &PageDown, _, cx| v.navigate(page, cx)))
            .on_action(cx.listener(|v, _: &First, _, cx| v.navigate(isize::MIN, cx)))
            .on_action(cx.listener(|v, _: &Last, _, cx| v.navigate(isize::MAX, cx)))
            .on_action(cx.listener(|v, _: &Switch, _, cx| v.focus_groups(!v.groups_active, cx)))
            .on_action(cx.listener(|v, _: &Groups, _, cx| v.focus_groups(true, cx)))
            .on_action(cx.listener(|v, _: &Files, _, cx| v.focus_groups(false, cx)))
            .on_action(cx.listener(|v, _: &Mark, _, cx| v.mark(false, cx)))
            .on_action(cx.listener(|v, _: &Keep, _, cx| v.mark(true, cx)))
            .on_action(cx.listener(|v, _: &Select, _, cx| v.select_all(cx)))
            .on_action(cx.listener(|v, _: &Review, _, cx| v.review(false, cx)))
            .on_action(cx.listener(|v, _: &Apply, _, cx| {
                if v.review.is_some() {
                    v.review(true, cx)
                }
            }))
            .on_action(cx.listener(|v, _: &Open, _, cx| v.open(false, cx)))
            .on_action(cx.listener(|v, _: &Preview, _, cx| v.open(true, cx)))
            .on_action(cx.listener(|v, _: &Refresh, _, cx| v.reload(false, cx)))
            .on_action(cx.listener(|v, _: &Hidden, _, cx| v.reload(true, cx)))
            .on_action(cx.listener(|v, _: &crate::app::Preview, _, cx| v.open(true, cx)))
            .on_action(cx.listener(|v, _: &crate::app::TrashFiles, _, cx| v.review(false, cx)))
            .on_action(cx.listener(|v, _: &crate::app::Refresh, _, cx| v.reload(false, cx)))
            .child(self.header(cx))
            .child(self.status())
            .child(div().flex_1().min_h_0().p_2().child(self.body(cx)))
            .child(self.footer(cx))
    }
}
