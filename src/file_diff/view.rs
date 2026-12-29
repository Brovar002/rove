use super::{FileDiff, Model, Pending, Phase, ROW, text};
use crate::{
    files::human_size,
    icons::Icon,
    kit::{Tip, Tone, button, glyph, key},
    theme::rgb,
    tr,
    workflow_ui::paths,
};
use gpui::{prelude::*, *};
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

const BASE: u32 = 0x101419;
const PANEL: u32 = 0x151b21;
const LINE: u32 = 0x303f4b;
const SOFT: u32 = 0x24313b;
const TEXT: u32 = 0xd6e0e8;
const MUTED: u32 = 0x8293a1;
const DETAIL: u32 = 0x9db7c7;
const ACCENT: u32 = 0x62b5df;
const GOLD: u32 = 0xd8d6ba;
const GREEN: u32 = 0x89debf;
const RED: u32 = 0xf49e9a;

fn ending(line: &str) -> (&str, &'static str) {
    if let Some(text) = line.strip_suffix("\r\n") {
        (text, "CRLF")
    } else if let Some(text) = line.strip_suffix('\n') {
        (text, "LF")
    } else {
        (line, "∅")
    }
}

// Restrict work to the visible columns. Text decorations never contribute
// to the byte ranges used for a file write.
fn visible(line: &str, offset: usize, columns: usize) -> String {
    let mut rendered = String::new();
    let mut column = 0;
    let trailing = line.trim_end_matches(' ').len();
    for (i, cluster) in line.grapheme_indices(true) {
        let part = match cluster {
            "\t" => "→   ",
            " " if i >= trailing => "·",
            _ if cluster.chars().any(|c| {
                c.is_control() || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
            }) =>
            {
                "�"
            }
            _ => cluster,
        };
        let width = part.width().max(1);
        if column >= offset + columns {
            break;
        }
        if column + width > offset {
            if column < offset {
                rendered.push_str(&" ".repeat(column + width - offset));
            } else {
                rendered.push_str(part);
            }
        }
        column += width;
    }
    rendered
}

// Keep short lines left-aligned. For long lines, leave a little context
// before the first difference so that the selection is visible immediately.
fn first_edit_offset(a: &str, b: &str, columns: usize) -> usize {
    let common = a
        .graphemes(true)
        .zip(b.graphemes(true))
        .take_while(|(left, right)| left == right)
        .map(|(s, _)| if s == "\t" { 4 } else { s.width().max(1) })
        .sum::<usize>();
    if common + 4 < columns {
        0
    } else {
        common.saturating_sub(columns / 3)
    }
}

fn span(value: &str, other: &str) -> Range<usize> {
    let lo = value
        .graphemes(true)
        .zip(other.graphemes(true))
        .take_while(|(a, b)| a == b)
        .map(|(a, _)| a.len())
        .sum::<usize>();
    let suffix = value[lo..]
        .graphemes(true)
        .rev()
        .zip(other[lo..].graphemes(true).rev())
        .take_while(|(a, b)| a == b)
        .map(|(a, _)| a.len())
        .sum::<usize>();
    lo..value.len() - suffix
}

fn numbers(lines: &Range<usize>) -> String {
    match lines.len() {
        0 => "∅".into(),
        1 => (lines.start + 1).to_string(),
        _ => format!("{}–{}", lines.start + 1, lines.end),
    }
}

fn action(
    id: &'static str,
    caption: &'static str,
    shortcut: &'static str,
    enabled: bool,
) -> Stateful<Div> {
    button(
        id,
        if enabled {
            Tone::Standard
        } else {
            Tone::Disabled
        },
    )
    .child(caption)
    .child(key(shortcut))
}

impl FileDiff {
    fn columns(&self, window: &Window) -> usize {
        ((f32::from(window.viewport_size().width) * 0.5 - 98.) / 7.6).max(16.) as usize
    }
    pub(super) fn max_offset(&self, window: &Window) -> usize {
        self.model
            .as_ref()
            .map_or(0, |m| m.diff.columns.saturating_sub(self.columns(window)))
    }

    fn header(&self, cx: &Context<Self>) -> Div {
        let change_count = self.model.as_ref().map_or(0, |m| m.diff.changes.len());
        let enabled = self.review.is_none() && !self.busy();
        div()
            .h(px(46.))
            .flex_none()
            .flex()
            .gap_2()
            .items_center()
            .pl(px(crate::platform::TITLEBAR_INSET))
            .pr_3()
            .bg(rgb(BASE))
            .child(glyph(Icon::Compare, ACCENT))
            .child(
                div()
                    .text_size(px(14.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(text::TITLE.get()),
            )
            .child(div().flex_1())
            .when(change_count > 0, |bar| {
                bar.child(
                    button("diff-prev", Tone::Quiet)
                        .child(glyph(Icon::ChevronUp, DETAIL))
                        .tooltip(|_, cx| cx.new(|_| Tip(text::PREVIOUS.get().into())).into())
                        .on_click(cx.listener(|this, _, _, cx| this.step(-1, cx))),
                )
                .child(div().text_color(rgb(ACCENT)).child(format!(
                    "{} {} / {}",
                    text::CHANGE.get(),
                    self.selected + 1,
                    change_count
                )))
                .child(
                    button("diff-next", Tone::Quiet)
                        .child(glyph(Icon::Down, DETAIL))
                        .tooltip(|_, cx| cx.new(|_| Tip(text::NEXT.get().into())).into())
                        .on_click(cx.listener(|this, _, _, cx| this.step(1, cx))),
                )
            })
            .child(div().flex_1())
            .when(
                self.model.as_ref().is_some_and(|m| m.undo.is_some())
                    && enabled
                    && self.issue.is_none(),
                |bar| {
                    bar.child(
                        action("diff-undo", text::UNDO.get(), hotkey!(primary, "Z"), true)
                            .on_click(cx.listener(|this, _, _, cx| this.undo(cx))),
                    )
                },
            )
            .child(
                button(
                    "diff-refresh",
                    if enabled && self.phase == Phase::Ready {
                        Tone::Quiet
                    } else {
                        Tone::Disabled
                    },
                )
                .child(glyph(Icon::Refresh, DETAIL))
                .child(tr::compare::REFRESH_HINT.get())
                .on_click(cx.listener(|this, _, _, cx| this.load(false, cx))),
            )
            .child(
                button(
                    "diff-close",
                    if self.busy() {
                        Tone::Disabled
                    } else {
                        Tone::Quiet
                    },
                )
                .child(tr::common::CLOSE_HINT.get())
                .on_click(cx.listener(|this, _, _, cx| this.request_close(cx))),
            )
    }

    fn files(&self, columns: usize) -> Div {
        div()
            .h(px(60.))
            .flex_none()
            .flex()
            .items_center()
            .border_y_1()
            .border_color(rgb(LINE))
            .bg(rgb(PANEL))
            .children(self.pair.iter().enumerate().map(|(i, f)| {
                let target = self.review.is_some_and(|c| c.target == i);
                let tone = if target {
                    GOLD
                } else if i == 0 {
                    RED
                } else {
                    GREEN
                };
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .justify_center()
                    .px_3()
                    .when(i == 1, |cell| cell.border_l_1().border_color(rgb(LINE)))
                    .when(target, |cell| cell.bg(rgb(0x1b2832)))
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .items_center()
                            .child(glyph(
                                if f.remote() { Icon::Server } else { Icon::File },
                                tone,
                            ))
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .truncate()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(f.name()),
                            )
                            .when_some(self.model.as_ref(), |row, m| {
                                let doc = &m.docs[i];
                                row.when(!doc.writable(), |row| {
                                    row.child(
                                        div().text_color(rgb(GOLD)).child(text::READ_ONLY.get()),
                                    )
                                })
                                .when(doc.bom, |row| row.child(key("BOM")))
                                .child(
                                    div().text_color(rgb(DETAIL)).text_size(px(11.)).child(
                                        format!(
                                            "{} {}  ·  {}",
                                            text::LINES.get(),
                                            m.diff.count(i),
                                            human_size(
                                                (doc.text.len() + usize::from(doc.bom) * 3) as u64
                                            )
                                        ),
                                    ),
                                )
                            }),
                    )
                    .child(
                        paths::label(("diff-path", i), f.label(), columns + 5)
                            .text_size(px(11.))
                            .text_color(rgb(DETAIL)),
                    )
            }))
    }

    fn display_row(&self, index: usize, columns: usize, cx: &Context<Self>) -> Stateful<Div> {
        let model = self
            .model
            .as_ref()
            .expect("only visible diff rows are rendered");
        let row = model.diff.rows[index];
        let selected = if let Some(undo) = self.review.filter(|p| p.undo).and(model.undo.as_ref()) {
            (undo.row..undo.row + undo.written.len().max(1)).contains(&index)
        } else {
            row.change == Some(self.selected)
        };
        let lines: [_; 2] = std::array::from_fn(|i| {
            row.index[i].map(|n| ending(model.diff.line(&model.docs[i].text, i, n)))
        });
        let labels: [String; 2] = std::array::from_fn(|i| {
            lines[i].map_or_else(String::new, |(body, _)| {
                visible(body, self.offset, columns + 5)
            })
        });
        let show_end = matches!(lines,[Some((_,a)),Some((_,b))] if a!=b);
        div()
            .id(("diff-row", index))
            .h(px(ROW))
            .w_full()
            .flex()
            .items_center()
            .when_some(row.change, |bar, change| {
                bar.cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| this.select(change, false, cx)))
            })
            .children((0..2).map(|i| {
                let present = row.index[i].is_some();
                let changed = present && row.change.is_some();
                let tone = if i == 0 { RED } else { GREEN };
                let tint = match (changed, i, selected) {
                    (true, 0, true) => 0x40262d,
                    (true, 1, true) => 0x143933,
                    (true, 0, false) => 0x2a1e24,
                    (true, 1, false) => 0x152925,
                    (false, _, true) => 0x1b252e,
                    _ => BASE,
                };
                let highlight = if changed && lines[1 - i].is_some() {
                    let range = span(&labels[i], &labels[1 - i]);
                    (!range.is_empty()).then_some((
                        range,
                        HighlightStyle {
                            color: Some(rgb(TEXT).into()),
                            background_color: Some(
                                rgb(if i == 0 { 0x71383f } else { 0x245747 }).into(),
                            ),
                            ..Default::default()
                        },
                    ))
                } else {
                    None
                };
                div()
                    .h_full()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .flex()
                    .items_center()
                    .bg(rgb(tint))
                    .when(i == 1, |cell| cell.border_l_1().border_color(rgb(LINE)))
                    .child(div().w(px(2.)).h_full().bg(rgb(if selected {
                        ACCENT
                    } else if changed {
                        tone
                    } else {
                        tint
                    })))
                    .child(
                        div()
                            .w(px(53.))
                            .flex_none()
                            .pr_2()
                            .border_r_1()
                            .border_color(rgb(SOFT))
                            .text_size(px(11.))
                            .text_right()
                            .text_color(rgb(if changed { tone } else { MUTED }))
                            .child(
                                row.index[i]
                                    .map(|n| (n + 1).to_string())
                                    .unwrap_or_default(),
                            ),
                    )
                    .child(
                        div()
                            .w(px(23.))
                            .flex_none()
                            .text_center()
                            .text_color(rgb(tone))
                            .child(if !changed {
                                ""
                            } else if i == 0 {
                                "−"
                            } else {
                                "+"
                            }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_color(rgb(if changed { tone } else { TEXT }))
                            .child(StyledText::new(labels[i].clone()).with_highlights(highlight)),
                    )
                    .when_some(
                        lines[i].filter(|(_, end)| show_end || *end == "∅"),
                        |cell, (_, end)| {
                            cell.child(
                                div()
                                    .px_2()
                                    .text_size(px(10.))
                                    .text_color(rgb(GOLD))
                                    .child(end)
                                    .id(("diff-eol", index * 2 + i))
                                    .when(end == "∅", |d| {
                                        d.tooltip(|_, cx| {
                                            cx.new(|_| Tip(text::NO_NEWLINE.get().into())).into()
                                        })
                                    }),
                            )
                        },
                    )
            }))
    }

    fn center(&self, label: &'static str) -> AnyElement {
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .text_color(rgb(MUTED))
            .child(label)
            .into_any_element()
    }

    fn body(&self, columns: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(model) = &self.model else {
            return if self.phase == Phase::Reading {
                self.center(tr::compare::COMPARING_TEXT.get())
            } else {
                self.center(text::TITLE.get())
            };
        };
        if model.diff.rows.is_empty() {
            return self.center(text::EMPTY.get());
        }
        uniform_list(
            "paired-lines",
            model.diff.rows.len(),
            cx.processor(move |view, range: Range<usize>, _, cx| {
                let Some(data) = &view.model else {
                    return Vec::new();
                };
                range
                    .filter(|&n| n < data.diff.rows.len())
                    .map(|n| view.display_row(n, columns, cx))
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(self.scroll.clone())
        .size_full()
        .into_any_element()
    }

    fn banner(&self, model: &Model, pending: Pending, cx: &Context<Self>) -> Div {
        let to = pending.target;
        let side = if to == 0 {
            text::LEFT.get()
        } else {
            text::RIGHT.get()
        };
        let caption = if pending.undo {
            text::APPLY_UNDO.get()
        } else {
            let ranges = &model.diff.changes[pending.change].lines;
            if ranges[to].is_empty() {
                text::INSERT.get()
            } else if ranges[1 - to].is_empty() {
                text::DELETE.get()
            } else {
                text::REPLACE.get()
            }
        };
        div()
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .gap_2()
            .child(glyph(Icon::Edit, GOLD))
            .child(div().text_color(rgb(GOLD)).child(caption))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(format!("{}  ·  {side}", self.pair[to].name())),
            )
            .when_some(model.undo.as_ref().filter(|_| pending.undo), |el, undo| {
                el.child(div().text_color(rgb(DETAIL)).child(format!(
                    "{}  {} → {}",
                    text::LINES.get(),
                    numbers(&undo.written),
                    numbers(&undo.original),
                )))
            })
            .when(!pending.undo, |el| {
                let ranges = &model.diff.changes[pending.change].lines;
                el.child(div().text_color(rgb(DETAIL)).child(format!(
                    "{}  {} {} {}",
                    text::LINES.get(),
                    numbers(&ranges[0]),
                    if to == 0 { "←" } else { "→" },
                    numbers(&ranges[1])
                )))
            })
            .child(
                action("diff-cancel", text::GO_BACK.get(), "Esc", true).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.dismiss_review();
                        cx.notify();
                    },
                )),
            )
            .child(
                button("diff-apply", Tone::Primary)
                    .child(text::APPLY.get())
                    .child(hotkey!(primary, "↵"))
                    .on_click(cx.listener(|this, event: &ClickEvent, _, cx| {
                        if event.click_count() == 1 {
                            this.apply(cx);
                        }
                    })),
            )
    }

    fn footer(&self, w: &Window, cx: &Context<Self>) -> Div {
        let bar = div()
            .h(px(48.))
            .px_3()
            .flex_none()
            .flex()
            .items_center()
            .gap_3()
            .bg(rgb(PANEL))
            .border_t_1()
            .border_color(rgb(LINE));
        if let Some(issue) = &self.issue {
            let message = issue.clone();
            return bar.child(glyph(Icon::Alert, RED)).child(
                div()
                    .id("diff-error")
                    .flex_1()
                    .min_w_0()
                    .text_color(rgb(RED))
                    .truncate()
                    .child(message.clone())
                    .hoverable_tooltip(move |_, cx| {
                        cx.new(|_| Tip(message.as_str().to_owned().into())).into()
                    }),
            );
        }
        if self.busy() {
            return bar.child(div().text_color(rgb(ACCENT)).child(text::CHECKING.get()));
        }
        let Some(model) = &self.model else { return bar };
        if let Some(pending) = self.review {
            return bar.child(self.banner(model, pending, cx));
        }
        let changes = !model.diff.changes.is_empty();
        let direction = |to: usize| {
            let enabled = model.docs[to].writable();
            let (id, caption, shortcut) = if to == 0 {
                ("diff-left", text::TO_LEFT.get(), hotkey!(option, "←"))
            } else {
                ("diff-right", text::TO_RIGHT.get(), hotkey!(option, "→"))
            };
            action(id, caption, shortcut, enabled)
                .on_click(cx.listener(move |this, _, _, cx| this.propose(to, false, cx)))
        };
        bar.when(changes, |d| d.child(direction(0)))
            .when(!changes, |d| {
                d.child(glyph(Icon::Check, GREEN))
                    .child(div().text_color(rgb(GREEN)).child(
                        if model.docs[0].bom != model.docs[1].bom {
                            text::BOM_ONLY.get()
                        } else {
                            text::MATCH.get()
                        },
                    ))
            })
            .child(div().flex_1())
            .when(self.just_saved, |d| {
                d.child(div().text_color(rgb(GREEN)).child(text::CONFIRMED.get()))
            })
            .when_some(model.backup.as_ref(), |d, path| {
                let full = path.clone();
                d.child(
                    div()
                        .id("diff-backup")
                        .min_w_0()
                        .flex_1()
                        .truncate()
                        .text_size(px(11.))
                        .text_color(rgb(DETAIL))
                        .child(format!("{}  {path}", text::BACKUP.get()))
                        .hoverable_tooltip(move |_, cx| {
                            cx.new(|_| Tip(full.as_str().to_owned().into())).into()
                        }),
                )
            })
            .when(changes && !self.just_saved, |d| {
                d.child(key("↑ ↓"))
                    .child(div().text_color(rgb(DETAIL)).child(text::PICK.get()))
            })
            .when(self.max_offset(w) > 0, |d| {
                d.child(key("← →"))
                    .child(div().text_color(rgb(DETAIL)).child(text::PAN.get()))
            })
            .child(div().flex_1())
            .when(changes, |d| d.child(direction(1)))
    }
}

impl Render for FileDiff {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let columns = self.columns(w);
        if std::mem::take(&mut self.follow_change) {
            self.offset = 0;
            if let Some(m) = &self.model
                && let Some(change) = m.diff.changes.get(self.selected)
                && let [Some(a), Some(b)] = m.diff.rows[change.start].index
            {
                self.offset = first_edit_offset(
                    ending(m.diff.line(&m.docs[0].text, 0, a)).0,
                    ending(m.diff.line(&m.docs[1].text, 1, b)).0,
                    columns,
                );
            }
        }
        self.offset = self.offset.min(self.max_offset(w));
        div()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(rgb(BASE))
            .font_family(crate::platform::MONO_FONT)
            .text_size(px(12.))
            .line_height(px(ROW))
            .text_color(rgb(TEXT))
            .key_context("RoveFileDiff")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::key))
            .on_action(cx.listener(|this, _: &crate::app::Refresh, _, cx| this.load(false, cx)))
            .on_action(cx.listener(|this, _: &crate::app::CloseTab, _, cx| this.request_close(cx)))
            .child(self.header(cx))
            .child(self.files(columns))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(self.body(columns, cx)),
            )
            .child(self.footer(w, cx))
    }
}

#[cfg(test)]
mod tests {
    use super::{ending, first_edit_offset, span, visible};

    #[test]
    fn a_long_shared_prefix_reveals_the_first_edit_with_context() {
        let prefix = "界\t".repeat(12);
        let a = format!("{prefix}a");
        let b = format!("{prefix}b");
        let offset = first_edit_offset(&a, &b, 30);
        assert_eq!(offset, 62);
        assert!(visible(&a, offset, 30).ends_with('a'));
        assert!(visible(&b, offset, 30).ends_with('b'));
        assert_eq!(first_edit_offset("left", "right", 30), 0);
    }

    #[test]
    fn inline_highlights_respect_whole_graphemes_and_unequal_lengths() {
        for (a, b, expect) in [
            ("aкошка!", "aсобака!", "кош"),
            ("x👩‍💻y", "x👩‍🚀y", "👩‍💻"),
            ("a\u{301}", "a", "a\u{301}"),
            ("a", "ab", ""),
        ] {
            assert_eq!(&a[span(a, b)], expect);
        }
    }

    #[test]
    fn line_endings_tabs_control_characters_and_wide_cells_are_explicit() {
        assert_eq!(ending("file\r\n"), ("file", "CRLF"));
        assert_eq!(ending("file\n"), ("file", "LF"));
        assert_eq!(ending("file"), ("file", "∅"));
        assert_eq!(visible("a\tb \u{202e} ", 0, 30), "a→   b �·");
        assert_eq!(visible("界ab", 1, 3), " ab");
        assert_eq!(visible("abc", 55, 4), "");
    }
}
