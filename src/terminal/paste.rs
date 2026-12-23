//! Review clipboard input in the destination terminal before sending line
//! breaks. Keep one immutable snapshot so the confirmation cannot send a
//! later clipboard value, and never submit part of a bracketed paste.
use super::{
    BACKGROUND, FOREGROUND, LINE_HEIGHT, Paste, TerminalEvent, TerminalView, backend, lock,
};
use crate::kit::{Tone, button, key};
use crate::theme::rgb;
use crate::tr::{common, transport_fixes as text};
use alacritty_terminal::term::TermMode;
use gpui::{prelude::*, *};
use std::ops::Range;

const OPEN: &str = "\x1b[200~";
const CLOSE: &str = "\x1b[201~";

fn normalize(value: &str) -> Result<String, &'static str> {
    if value.len() > backend::INPUT_LIMIT - OPEN.len() - CLOSE.len() {
        return Err(text::PASTE_LIMIT.get());
    }
    if value.chars().any(|c| {
        (c.is_control() && !matches!(c, '\r' | '\n' | '\t'))
            || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    }) {
        return Err(text::PASTE_CONTROL.get());
    }
    Ok(value.replace("\r\n", "\n").replace('\r', "\n"))
}

fn encoded(value: &str, bracketed: bool) -> Vec<u8> {
    if bracketed {
        format!("{OPEN}{value}{CLOSE}").into_bytes()
    } else {
        value.replace('\n', "\r").into_bytes()
    }
}

pub(super) struct Review {
    value: String,
    // At most one offset per byte. Render only visible rows, even for a
    // clipboard full of newlines or one very long command.
    ends: Vec<u32>,
    scroll: UniformListScrollHandle,
}

impl Review {
    fn new(value: String, columns: usize) -> Option<Self> {
        if !value.contains(['\n', '\t']) {
            return None;
        }
        let mut ends = Vec::new();
        let mut count = 0;
        for (start, c) in value.char_indices() {
            count += 1;
            if c == '\n' || count >= columns {
                ends.push((start + c.len_utf8()) as u32);
                count = 0;
            }
        }
        if count > 0 {
            ends.push(value.len() as u32);
        }
        Some(Self {
            value,
            ends,
            scroll: UniformListScrollHandle::new(),
        })
    }

    fn navigate(&self, key: &str, page: usize) {
        let start = {
            let scroll = self.scroll.0.borrow();
            scroll
                .deferred_scroll_to_item
                .as_ref()
                .map(|pos| pos.item_index)
                .unwrap_or_else(|| {
                    (-f32::from(scroll.base_handle.offset().y) / LINE_HEIGHT).round() as usize
                })
        };
        let last = self.ends.len().saturating_sub(1);
        let next = match key {
            "home" => 0,
            "end" => last,
            "up" => start.saturating_sub(1),
            "down" => start + 1,
            "pageup" => start.saturating_sub(page),
            "pagedown" => start + page,
            _ => return,
        };
        self.scroll
            .scroll_to_item_strict(next.min(last), ScrollStrategy::Top);
    }

    fn row(&self, index: usize) -> String {
        let start = if index == 0 { 0 } else { self.ends[index - 1] };
        let end = self.ends[index];
        self.value[start as usize..end as usize]
            .replace('\n', "↵")
            .replace('\t', "⇥")
    }
}

impl TerminalView {
    pub(super) fn paste(&mut self, _: &Paste, _: &mut Window, cx: &mut Context<Self>) {
        if self.exit.is_some() || self.paste_review.is_some() {
            return;
        }
        let Some(value) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            return;
        };
        self.review_input(&value, cx);
    }

    pub(super) fn review_input(&mut self, value: &str, cx: &mut Context<Self>) {
        if self.exit.is_some() || self.paste_review.is_some() {
            return;
        }
        match normalize(value) {
            Ok(value) if value.contains(['\n', '\t']) => {
                let columns = (self.size.columns as usize / 2).clamp(16, 100);
                self.paste_review = Review::new(value, columns);
                self.preedit.clear();
                self.preedit_selection = 0..0;
                cx.notify();
            }
            Ok(value) if !value.is_empty() => self.send_paste(&value, cx),
            Ok(_) => {}
            Err(error) => cx.emit(TerminalEvent::Error(error.into())),
        }
    }

    fn send_paste(&mut self, value: &str, cx: &mut Context<Self>) {
        let bracketed = lock(&self.session.term)
            .mode()
            .contains(TermMode::BRACKETED_PASTE);
        self.send(encoded(value, bracketed), cx);
    }

    fn finish_paste(&mut self, confirmed: bool, cx: &mut Context<Self>) {
        if let Some(review) = self.paste_review.take()
            && confirmed
        {
            self.send_paste(&review.value, cx);
        }
        cx.notify();
    }

    pub(super) fn render_paste_review(
        &self,
        review: &Review,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let title = if self.remote {
            text::paste_ssh(&self.title)
        } else {
            text::PASTE_LOCAL.get().to_owned()
        };
        div()
            .id("terminal-paste-review")
            .track_focus(&self.focus_handle)
            .key_context("RoveTerminal RoveTerminalPaste")
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .px_3()
            .py_2()
            .gap_1()
            .font_family(crate::platform::MONO_FONT)
            .text_size(px(12.))
            .line_height(px(LINE_HEIGHT))
            .bg(rgb(BACKGROUND))
            .text_color(rgb(FOREGROUND))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let press = &event.keystroke;
                if press.key == "escape" {
                    this.finish_paste(false, cx);
                } else if press.key == "enter" && crate::keymap::primary(&press.modifiers) {
                    this.finish_paste(true, cx);
                } else if let Some(review) = &this.paste_review {
                    review.navigate(
                        &press.key,
                        usize::from(this.size.rows.saturating_sub(5).max(1)),
                    );
                    cx.notify();
                }
                window.prevent_default();
                cx.stop_propagation();
            }))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(rgb(0x83cdbb))
                            .child(title),
                    )
                    .child(
                        button("paste-cancel", Tone::Standard)
                            .child(common::CANCEL.get())
                            .child(key("Esc"))
                            .on_click(cx.listener(|this, _, _, cx| this.finish_paste(false, cx))),
                    )
                    .child(
                        button("paste-send", Tone::Primary)
                            .child(text::PASTE_CONFIRM.get())
                            .child(key(hotkey!(primary, "Enter")))
                            .on_click(cx.listener(|this, _, _, cx| this.finish_paste(true, cx))),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .text_color(rgb(0xe4bd7d))
                    .child(text::PASTE_WARNING.get()),
            )
            .child(
                uniform_list(
                    "terminal-paste-lines",
                    review.ends.len(),
                    cx.processor(|this, range: Range<usize>, _, _| {
                        let Some(review) = &this.paste_review else {
                            return Vec::new();
                        };
                        range
                            .map(|index| {
                                div()
                                    .h(px(LINE_HEIGHT))
                                    .px_2()
                                    .whitespace_nowrap()
                                    .child(review.row(index))
                            })
                            .collect()
                    }),
                )
                .track_scroll(review.scroll.clone())
                .flex_1()
                .min_h_0()
                .w_full()
                .bg(rgb(0x101419)),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{CLOSE, OPEN, Review, backend, encoded, normalize};

    #[test]
    fn line_endings_including_single_trailing_return_require_a_review() {
        for value in ["one\n", "one\r", "one\r\n"] {
            let review = Review::new(normalize(value).unwrap(), 80).unwrap();
            assert_eq!(review.row(0), "one↵");
            assert_eq!(encoded(&review.value, false), b"one\r");
            assert_eq!(encoded(&review.value, true), b"\x1b[200~one\n\x1b[201~");
        }
        assert!(Review::new(normalize("single").unwrap(), 80).is_none());
        let review = Review::new(normalize("αβγ\tδ\n\nε").unwrap(), 2).unwrap();
        let visible = (0..review.ends.len())
            .map(|i| review.row(i))
            .collect::<String>();
        assert_eq!(visible, "αβγ⇥δ↵↵ε");
    }

    #[test]
    fn oversized_and_control_sequences_cannot_enter_the_terminal() {
        for input in ["\x1b[201~", "\0", "\x03", "\u{202e}"] {
            assert!(normalize(input).is_err());
        }
        assert!(normalize(&"x".repeat(backend::INPUT_LIMIT)).is_err());
        let text = "x".repeat(backend::INPUT_LIMIT - OPEN.len() - CLOSE.len());
        assert_eq!(
            encoded(&normalize(&text).unwrap(), true).len(),
            backend::INPUT_LIMIT
        );
    }
}
