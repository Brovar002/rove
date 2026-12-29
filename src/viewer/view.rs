//! Keep controls in the frame. Only one transient row is present at a time.
use super::{
    ACCENT, Bar, ChooseEncoding, CloseViewer, Codec, EditFromView, FileViewer, FirstLine,
    FirstPage, FocusFind, JumpByte, LastLine, LastPage, Mode, NextEncoding, NextMatch, NextPage,
    PIXEL_WIDTH, PickEncoding, PreviousEncoding, PreviousMatch, PreviousPage, ROW_HEIGHT,
    ScrollDown, ScrollUp, SwitchView, ToggleFollow, ToggleHex, ViewerContent, ViewerEvent,
    is_image_path, tr,
};
use crate::theme::rgb;
use gpui::{prelude::*, *};
use std::sync::atomic::Ordering;

const BASE: u32 = 0x101419;
const PANEL: u32 = 0x151b21;
const LINE: u32 = 0x303f4b;
const TEXT: u32 = 0xd6e0e8;
const MUTED: u32 = 0x8293a1;
const GOLD: u32 = 0xd8d6ba;
const GREEN: u32 = 0x89debf;

fn toolbar_button(
    id: &'static str,
    label: impl Into<SharedString>,
    selected: bool,
) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(26.))
        .flex_none()
        .px_2()
        .flex()
        .gap_1()
        .items_center()
        .text_size(px(11.))
        .cursor_pointer()
        .border_b_2()
        .border_color(rgb(if selected { ACCENT } else { PANEL }))
        .bg(rgb(if selected { 0x18394b } else { PANEL }))
        .text_color(rgb(if selected { ACCENT } else { TEXT }))
        .hover(|style| style.bg(rgb(0x253441)))
        .child(label.into())
}

fn centered_message(message: &'static str) -> Div {
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .text_color(rgb(MUTED))
        .child(message)
}

impl FileViewer {
    fn header(&self, cx: &Context<Self>) -> impl IntoElement {
        let hex = self.page().is_some_and(|page| page.hex);
        let image = matches!(self.content, Some(ViewerContent::Image(_)));
        let name = self
            .path
            .file_name()
            .unwrap_or(self.path.as_os_str())
            .to_string_lossy()
            .into_owned();
        div()
            .h(px(54.))
            .flex_none()
            .pl(px(crate::platform::TITLEBAR_INSET))
            .pr_3()
            .flex()
            .items_center()
            .gap_1()
            .border_b_1()
            .border_color(rgb(LINE))
            .bg(rgb(PANEL))
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(rgb(ACCENT))
                    .pr_2()
                    .child("F3"),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .pr_2()
                    .child(div().text_size(px(13.)).truncate().child(name))
                    .child(
                        div()
                            .text_size(px(10.))
                            .text_color(rgb(MUTED))
                            .truncate()
                            .child(
                                self.display_path
                                    .clone()
                                    .unwrap_or_else(|| crate::workflow_ui::clean(&self.path)),
                            ),
                    ),
            )
            .when(is_image_path(&self.path), |bar| {
                bar.child(
                    toolbar_button("viewer-image", crate::tr::viewer::IMAGE.get(), image)
                        .on_click(cx.listener(|viewer, _, _, cx| viewer.set_mode(Mode::Auto, cx))),
                )
            })
            .child(
                toolbar_button("viewer-text", crate::tr::common::TEXT.get(), !hex && !image)
                    .on_click(cx.listener(|viewer, _, _, cx| viewer.set_mode(Mode::Text, cx))),
            )
            .child(
                toolbar_button("viewer-hex", crate::tr::viewer::HEX.get(), hex)
                    .on_click(cx.listener(|viewer, _, _, cx| viewer.set_mode(Mode::Hex, cx))),
            )
            .when(self.page().is_some(), |bar| {
                bar.child(
                    toolbar_button(
                        "viewer-codec",
                        format!("F8  {}", tr::ENCODING.get()),
                        matches!(self.bar, Bar::Encoding(_)),
                    )
                    .on_click(
                        cx.listener(|viewer, _, window, cx| viewer.choose_encoding(window, cx)),
                    ),
                )
                .child(
                    toolbar_button(
                        "viewer-find",
                        crate::tr::common::FIND_HINT.get(),
                        self.bar == Bar::Search,
                    )
                    .on_click(cx.listener(|viewer, _, window, cx| {
                        viewer.input_bar(Bar::Search, window, cx)
                    })),
                )
            })
            .when(self.can_follow(), |bar| {
                bar.child(
                    toolbar_button(
                        "viewer-live",
                        if self.follow {
                            tr::FOLLOWING.get()
                        } else {
                            tr::FOLLOW.get()
                        },
                        self.follow,
                    )
                    .child(
                        div()
                            .text_color(rgb(if self.follow { GREEN } else { MUTED }))
                            .child(hotkey!(shift, "L")),
                    )
                    .on_click(
                        cx.listener(|viewer, _, window, cx| viewer.toggle_follow(window, cx)),
                    ),
                )
            })
            .child(
                toolbar_button("viewer-close", crate::tr::common::CLOSE_HINT.get(), false)
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(ViewerEvent::Close))),
            )
    }

    fn searchbar(&self, cx: &Context<Self>) -> impl IntoElement {
        let row = div()
            .h(px(39.))
            .flex_none()
            .px_3()
            .flex()
            .items_center()
            .gap_2()
            .bg(rgb(PANEL))
            .border_b_1()
            .border_color(rgb(LINE));
        if let Bar::Encoding(selected) = self.bar {
            return row
                .child(
                    div()
                        .text_color(rgb(MUTED))
                        .text_size(px(11.))
                        .child(tr::ENCODING.get()),
                )
                .children(Codec::CHOICES.iter().enumerate().map(|(index, codec)| {
                    div()
                        .id(("viewer-codec-choice", index))
                        .px_2()
                        .h(px(25.))
                        .flex()
                        .items_center()
                        .cursor_pointer()
                        .text_size(px(11.))
                        .text_color(rgb(if index == selected { 0x14212a } else { TEXT }))
                        .when(index == selected, |v| v.bg(rgb(ACCENT)))
                        .when(index != selected, |v| v.hover(|s| s.bg(rgb(0x253441))))
                        .child(codec.map_or_else(|| tr::AUTO.get(), Codec::name))
                        .on_click(cx.listener(move |v, _, _, cx| v.use_encoding(index, cx)))
                }))
                .child(div().flex_1())
                .child(
                    div()
                        .text_size(px(10.))
                        .text_color(rgb(MUTED))
                        .child(tr::CHOOSE_HINT.get()),
                );
        }
        let jump = self.bar == Bar::Jump;
        let status = if let Some(reason) = &self.notice {
            reason.clone()
        } else if jump {
            String::new()
        } else if let Some(job) = &self.running {
            let done = job.cancel.scanned.load(Ordering::Relaxed);
            tr::searching(&(done.saturating_mul(100) / job.total.max(1)).min(100))
        } else if let Some(hit) = self.hit {
            let mut label = tr::hit_byte(&hit.start);
            if hit.wrapped {
                label.push_str("  ·  ");
                label.push_str(tr::WRAP.get());
            }
            label
        } else {
            crate::tr::viewer::FIND_LABEL.get().to_owned()
        };
        row.child(
            div()
                .text_size(px(11.))
                .text_color(rgb(ACCENT))
                .child(if jump { tr::JUMP.get() } else { "／" }),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .max_w(px(400.))
                .child(self.input.clone()),
        )
        .when(!jump, |v| {
            v.child(
                toolbar_button("viewer-match-previous", "↑", false)
                    .on_click(cx.listener(|v, _, _, cx| v.search(true, false, cx))),
            )
            .child(
                toolbar_button("viewer-match-next", "↓", false)
                    .on_click(cx.listener(|v, _, _, cx| v.search(false, false, cx))),
            )
        })
        .child(
            div()
                .min_w_0()
                .flex_1()
                .truncate()
                .text_size(px(11.))
                .text_color(rgb(if self.notice.is_some() { GOLD } else { MUTED }))
                .child(status),
        )
        .child(
            div()
                .text_color(rgb(MUTED))
                .text_size(px(10.))
                .child(if jump { "Enter" } else { "⇧Enter   Enter" }),
        )
        .child(
            toolbar_button("viewer-dismiss", "Esc", false).on_click(cx.listener(
                |v, _, window, cx| {
                    v.close_bar();
                    v.focus_handle.focus(window);
                    cx.notify();
                },
            )),
        )
    }
    fn body(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.loading {
            return centered_message(crate::tr::common::READING_FILE.get()).into_any_element();
        }
        if let Some(error) = &self.error {
            return div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_3()
                .px_8()
                .child(
                    div()
                        .text_color(rgb(TEXT))
                        .child(crate::tr::viewer::OPEN_FAILED.get()),
                )
                .child(
                    div()
                        .max_w(px(680.))
                        .text_size(px(12.))
                        .text_color(rgb(MUTED))
                        .child(error.clone()),
                )
                .child(
                    toolbar_button("viewer-retry", crate::tr::common::RETRY.get(), false).on_click(
                        cx.listener(|viewer, _, _, cx| viewer.load_page(viewer.offset, cx)),
                    ),
                )
                .into_any_element();
        }
        match &self.content {
            Some(ViewerContent::Image(image)) => div()
                .size_full()
                .p_4()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    img(image.image.clone())
                        .size_full()
                        .object_fit(ObjectFit::Contain),
                )
                .into_any_element(),
            Some(ViewerContent::Page(page)) if page.file_size == 0 => {
                centered_message(crate::tr::viewer::EMPTY_FILE.get()).into_any_element()
            }
            Some(ViewerContent::Page(page)) => {
                let width = (page.columns as f32 * PIXEL_WIDTH + if page.hex { 32. } else { 80. })
                    .max(860.)
                    .max(self.measured_width);
                div()
                    .id("viewer-horizontal")
                    .size_full()
                    .overflow_x_scroll()
                    .track_scroll(&self.horizontal)
                    .child(
                        uniform_list(
                            "viewer-lines",
                            page.lines.len(),
                            cx.processor(|viewer, range: std::ops::Range<usize>, _, cx| {
                                range
                                    .map(|index| viewer.line(index, cx))
                                    .collect::<Vec<_>>()
                            }),
                        )
                        .h_full()
                        .w(px(width))
                        .track_scroll(self.scroll.clone()),
                    )
                    .into_any_element()
            }
            None => centered_message(crate::tr::viewer::FILE_UNAVAILABLE.get()).into_any_element(),
        }
    }

    fn line(&self, index: usize, cx: &Context<Self>) -> impl IntoElement + use<> {
        let page = self.page().expect("only a text or hex page renders rows");
        let text = page.lines[index].clone();
        let style = HighlightStyle {
            color: Some(rgb(0x14212a).into()),
            background_color: Some(rgb(GOLD).into()),
            ..Default::default()
        };
        let from = page.marks.partition_point(|(row, _)| *row < index);
        let marks = page.marks[from..]
            .iter()
            .take_while(|(row, _)| *row == index)
            .map(|(_, span)| (span.clone(), style));
        let current = index == self.active_line;
        div()
            .id(("viewer-line", index))
            .h(px(ROW_HEIGHT))
            .w_full()
            .flex()
            .items_center()
            .when(current && !self.compact, |v| v.bg(rgb(0x1b252e)))
            .when(!page.hex, |row| {
                row.child(
                    div()
                        .w(px(64.))
                        .flex_none()
                        .pr_3()
                        .text_right()
                        .text_size(px(11.))
                        .text_color(rgb(if current { ACCENT } else { MUTED }))
                        .border_r_1()
                        .border_color(rgb(LINE))
                        .child(if page.nominal_offset == 0 {
                            (index + 1).to_string()
                        } else {
                            format!("+{}", index + 1)
                        }),
                )
            })
            .child(
                div()
                    .px_3()
                    .whitespace_nowrap()
                    .child(StyledText::new(text).with_highlights(marks)),
            )
            .when(!self.compact, |row| {
                row.on_click(cx.listener(move |viewer, _, window, cx| {
                    viewer.stop_follow();
                    viewer.anchor = None;
                    viewer.reset_hit();
                    viewer.active_line = index;
                    viewer.focus_handle.focus(window);
                    cx.notify();
                }))
            })
    }

    fn footer(&self, cx: &Context<Self>) -> impl IntoElement {
        let (description, previous, next) = match &self.content {
            Some(ViewerContent::Page(page)) => {
                let page_number = page.nominal_offset / super::PAGE_BYTES + 1;
                let pages = page.file_size.div_ceil(super::PAGE_BYTES).max(1);
                let encoding = if page.hex {
                    crate::tr::viewer::HEX.get().to_owned()
                } else if page.lossy && page.codec == Codec::Utf8 {
                    crate::tr::viewer::LOSSY_UTF8.get().to_owned()
                } else if page.lossy {
                    format!("{} · {}", page.codec.name(), tr::INVALID_ENCODING.get())
                } else {
                    page.codec.name().to_owned()
                };
                (
                    crate::tr::viewer::PagePosition {
                        encoding: &encoding,
                        end: &page.end,
                        page_number: &page_number,
                        pages: &pages,
                        size: &page.file_size,
                        start: &page.start,
                    }
                    .render(),
                    page_number > 1,
                    page_number < pages,
                )
            }
            Some(ViewerContent::Image(image)) => (
                crate::tr::viewer::ImageDimensions {
                    height: &image.height,
                    width: &image.width,
                    size: &image.file_size,
                }
                .render(),
                false,
                false,
            ),
            None => (String::new(), false, false),
        };
        div()
            .h(px(36.))
            .flex_none()
            .px_3()
            .flex()
            .items_center()
            .gap_1()
            .border_t_1()
            .border_color(rgb(LINE))
            .bg(rgb(PANEL))
            .when(self.follow, |v| {
                v.child(
                    div()
                        .text_size(px(11.))
                        .pr_2()
                        .text_color(rgb(if self.waiting { GOLD } else { GREEN }))
                        .child(if self.waiting {
                            tr::WAITING.get()
                        } else {
                            tr::FOLLOWING.get()
                        }),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(10.))
                    .text_color(rgb(MUTED))
                    .child(description),
            )
            .when(self.editable(), |v| {
                v.child(
                    toolbar_button("viewer-edit", tr::EDIT.get(), false)
                        .on_click(cx.listener(|viewer, _, _, cx| viewer.edit(cx))),
                )
            })
            .when(self.page().is_some(), |v| {
                v.child(
                    toolbar_button("viewer-jump", tr::JUMP.get(), self.bar == Bar::Jump)
                        .child(div().text_color(rgb(MUTED)).child(hotkey!(primary, "L")))
                        .on_click(cx.listener(|viewer, _, window, cx| {
                            viewer.input_bar(Bar::Jump, window, cx)
                        })),
                )
            })
            .when(previous || next, |v| {
                v.child(
                    toolbar_button("viewer-page-previous", "← Page Up", false)
                        .when(!previous || self.loading, |b| b.opacity(0.35))
                        .on_click(cx.listener(|v, _, _, cx| v.change_page(-1, cx))),
                )
                .child(
                    toolbar_button("viewer-page-next", "Page Down →", false)
                        .when(!next || self.loading, |b| b.opacity(0.35))
                        .on_click(cx.listener(|v, _, _, cx| v.change_page(1, cx))),
                )
            })
    }
}

impl Render for FileViewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !matches!(self.bar, Bar::Search | Bar::Jump)
            && self.input.read(cx).focus_handle.is_focused(window)
        {
            self.focus_handle.focus(window);
        }
        // Long, tab-expanded and mixed-script lines can drift hundreds of
        // pixels from a character-count estimate. Shape the hit row once.
        if std::mem::take(&mut self.reveal_column)
            && let Some(page) = self.page()
            && let Some((row, span)) = page.marks.first()
            && !page.hex
        {
            let text = &page.lines[*row];
            let run = TextRun {
                len: text.len(),
                font: font(crate::platform::MONO_FONT),
                color: rgb(TEXT).into(),
                underline: None,
                strikethrough: None,
                background_color: None,
            };
            let shaped =
                window
                    .text_system()
                    .shape_line(text.clone().into(), px(12.), &[run], None);
            let start = f32::from(shaped.x_for_index(span.start));
            let x = (start - 150.).max(0.);
            self.horizontal.set_offset(point(-px(x), px(0.)));
            self.measured_width = f32::from(shaped.width) + 96.;
        }
        let context = if matches!(self.bar, Bar::Encoding(_)) {
            "RoveViewer RoveEncoding"
        } else {
            "RoveViewer"
        };
        div()
            .id("file-viewer")
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(BASE))
            .font_family(crate::platform::MONO_FONT)
            .text_size(px(12.))
            .line_height(px(ROW_HEIGHT))
            .text_color(rgb(TEXT))
            .when(!self.compact, |v| {
                v.key_context(context).track_focus(&self.focus_handle)
            })
            .on_action(cx.listener(|_, _: &crate::app::Preview, _, cx| cx.emit(ViewerEvent::Close)))
            .on_action(cx.listener(|v, _: &crate::app::EditFile, _, cx| v.edit(cx)))
            .on_action(cx.listener(|v, _: &EditFromView, _, cx| v.edit(cx)))
            .on_action(
                cx.listener(|v, _: &crate::app::FocusFilter, w, cx| {
                    v.input_bar(Bar::Search, w, cx)
                }),
            )
            .on_action(
                cx.listener(|v, _: &crate::app::FocusPath, w, cx| v.input_bar(Bar::Jump, w, cx)),
            )
            .on_action(cx.listener(|v, _: &CloseViewer, w, cx| {
                if v.bar != Bar::Hidden {
                    v.close_bar();
                    v.focus_handle.focus(w);
                    cx.notify();
                } else {
                    cx.emit(ViewerEvent::Close);
                }
            }))
            .on_action(cx.listener(|v, _: &PreviousPage, _, cx| v.change_page(-1, cx)))
            .on_action(cx.listener(|v, _: &NextPage, _, cx| v.change_page(1, cx)))
            .on_action(cx.listener(|v, _: &FirstPage, _, cx| v.load_page(0, cx)))
            .on_action(cx.listener(|v, _: &LastPage, _, cx| v.load_page(u64::MAX, cx)))
            .on_action(cx.listener(|v, _: &FocusFind, w, cx| v.input_bar(Bar::Search, w, cx)))
            .on_action(cx.listener(|v, _: &JumpByte, w, cx| v.input_bar(Bar::Jump, w, cx)))
            .on_action(cx.listener(|v, _: &ToggleFollow, w, cx| v.toggle_follow(w, cx)))
            .on_action(cx.listener(|v, _: &ToggleHex, _, cx| v.toggle_hex(cx)))
            .on_action(cx.listener(|v, _: &NextMatch, _, cx| v.search(false, false, cx)))
            .on_action(cx.listener(|v, _: &PreviousMatch, _, cx| v.search(true, false, cx)))
            .on_action(cx.listener(|v, _: &ScrollUp, _, cx| v.scroll_lines(-1, cx)))
            .on_action(cx.listener(|v, _: &ScrollDown, _, cx| v.scroll_lines(1, cx)))
            .on_action(cx.listener(|v, _: &FirstLine, _, cx| v.scroll_lines(isize::MIN / 2, cx)))
            .on_action(cx.listener(|v, _: &LastLine, _, cx| v.scroll_lines(isize::MAX / 2, cx)))
            .on_action(cx.listener(|v, _: &ChooseEncoding, w, cx| v.choose_encoding(w, cx)))
            .on_action(cx.listener(|v, _: &PreviousEncoding, _, cx| v.step_encoding(-1, cx)))
            .on_action(cx.listener(|v, _: &NextEncoding, _, cx| v.step_encoding(1, cx)))
            .on_action(cx.listener(|v, _: &SwitchView, _, cx| v.step_encoding(1, cx)))
            .on_action(cx.listener(|v, _: &PickEncoding, _, cx| {
                if let Bar::Encoding(idx) = v.bar {
                    v.use_encoding(idx, cx);
                }
            }))
            .on_scroll_wheel(cx.listener(|v, _, _, cx| {
                if v.follow {
                    v.stop_follow();
                    cx.notify();
                }
            }))
            .when(!self.compact, |v| v.child(self.header(cx)))
            .when(self.bar != Bar::Hidden && self.page().is_some(), |v| {
                v.child(self.searchbar(cx))
            })
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .overflow_hidden()
                    .child(self.body(cx)),
            )
            .when(!self.compact, |v| v.child(self.footer(cx)))
    }
}
