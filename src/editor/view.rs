use super::*;
use crate::theme::rgb;

struct Row {
    start: usize,
    end: usize,
    y: Pixels,
    line: ShapedLine,
    number: ShapedLine,
    tabs: Vec<(usize, usize)>,
}
impl Row {
    fn new(doc: &Document, index: usize, y: Pixels, window: &mut Window) -> Self {
        let range = doc.line(index);
        let source = &doc.text[range.clone()];
        let mut expanded = String::with_capacity(source.len());
        let mut tabs = Vec::new();
        let mut previous = 0;
        let mut column = 0;
        for (byte, _) in source.match_indices('\t') {
            let part = &source[previous..byte];
            column += buffer::columns(part);
            expanded.push_str(part);
            let spaces = 4 - column % 4;
            expanded.push_str(&" ".repeat(spaces));
            tabs.push((byte, expanded.len()));
            column += spaces;
            previous = byte + 1;
        }
        expanded.push_str(&source[previous..]);
        let line = shape(expanded, TEXT, 13., window);
        let number = shape(
            (index + 1).to_string(),
            if index == doc.row() { ACCENT } else { MUTED },
            11.,
            window,
        );
        Self {
            start: range.start,
            end: range.end,
            y,
            line,
            number,
            tabs,
        }
    }
    fn x(&self, offset: usize) -> Pixels {
        let local = offset.clamp(self.start, self.end) - self.start;
        let i = self.tabs.partition_point(|(byte, _)| *byte < local);
        let extra = if i == 0 {
            0
        } else {
            let (byte, end) = self.tabs[i - 1];
            end - (byte + 1)
        };
        self.line.x_for_index(local + extra)
    }
    fn offset(&self, x: Pixels) -> usize {
        if x <= px(0.) {
            return self.start;
        }
        if x >= self.line.width {
            return self.end;
        }
        let local = self.line.closest_index_for_x(x);
        let i = self.tabs.partition_point(|(_, end)| *end <= local);
        let extra = if i == 0 {
            0
        } else {
            let (byte, end) = self.tabs[i - 1];
            end - (byte + 1)
        };
        if let Some(&(byte, end)) = self.tabs.get(i)
            && local > byte + extra
        {
            return self.start
                + byte
                + usize::from((local - (byte + extra)) * 2 >= end - (byte + extra));
        }
        (self.start + local.saturating_sub(extra)).min(self.end)
    }
}

fn shape(text: String, color: u32, size: f32, window: &mut Window) -> ShapedLine {
    let run = TextRun {
        len: text.len(),
        font: font(crate::platform::MONO_FONT),
        color: rgb(color).into(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    window
        .text_system()
        .shape_line(text.into(), px(size), &[run], None)
}

pub(super) struct Layout {
    rect: Bounds<Pixels>,
    pub left: Pixels,
    rows: Vec<Row>,
    first: usize,
    visible: usize,
    horizontal: Pixels,
}
impl Layout {
    fn new(editor: &FileEditor, rect: Bounds<Pixels>, window: &mut Window) -> Self {
        let doc = &editor.doc;
        let visible = ((rect.size.height / px(ROW)).floor() as usize).max(1);
        let mut first = editor.top.min(doc.rows().saturating_sub(visible));
        let active = doc.row();
        if editor.follow {
            first = first.min(active).max((active + 1).saturating_sub(visible));
        }
        let left = rect.left() + px(40. + 7. * doc.rows().to_string().len().max(3) as f32);
        let rows: Vec<_> = (first..(first + visible + 1).min(doc.rows()))
            .map(|i| Row::new(doc, i, rect.top() + px(ROW * (i - first) as f32), window))
            .collect();
        let width = (rect.right() - left - px(16.)).max(px(4.));
        let widest = rows
            .iter()
            .map(|row| row.line.width)
            .max()
            .unwrap_or_default();
        let mut horizontal = editor.scroll_x.min((widest - width).max(px(0.)));
        if editor.follow
            && let Some(row) = active.checked_sub(first).and_then(|i| rows.get(i))
        {
            let x = row.x(doc.sel.caret);
            if x < horizontal {
                horizontal = (x - px(15.)).max(px(0.));
            } else if x > width + horizontal {
                horizontal = x - width;
            }
        }
        Self {
            rect,
            left,
            rows,
            first,
            visible,
            horizontal,
        }
    }
    pub fn at(&self, p: Point<Pixels>, doc: &Document) -> Option<usize> {
        let index = ((p.y - self.rect.top()) / px(ROW)).floor().max(0.) as usize;
        let row = self.rows.get(index).or_else(|| self.rows.last())?;
        let pos = row
            .offset(p.x - self.left + self.horizontal)
            .min(doc.text.len());
        Some(doc.text.floor_char_boundary(pos))
    }
    pub fn bounds(&self, doc: &Document, r: Range<usize>) -> Option<Bounds<Pixels>> {
        let row = self
            .rows
            .get(doc.row_at(r.start).checked_sub(self.first)?)?;
        let x = self.left - self.horizontal + row.x(r.start);
        Some(Bounds::new(
            point(x, row.y),
            size((row.x(r.end) - row.x(r.start)).max(px(1.)), px(ROW)),
        ))
    }
    fn paint(&self, doc: &Document, focused: bool, window: &mut Window, cx: &mut App) {
        let start_x = self.left - self.horizontal;
        let active = doc.row();
        let selection = doc.sel.range();
        let clip = Bounds::from_corners(
            point(self.left - px(6.), self.rect.top()),
            point(self.rect.right() - px(5.), self.rect.bottom()),
        );
        window.with_content_mask(Some(ContentMask { bounds: self.rect }), |window| {
            window.paint_quad(fill(
                Bounds::new(
                    self.rect.origin,
                    size(
                        self.left - self.rect.left() - px(13.),
                        self.rect.size.height,
                    ),
                ),
                rgb(0x12181e),
            ));
            window.paint_quad(fill(
                Bounds::new(
                    point(self.left - px(13.), self.rect.top()),
                    size(px(1.), self.rect.size.height),
                ),
                rgb(0x24313b),
            ));
            for (i, row) in self.rows.iter().enumerate() {
                if self.first + i == active {
                    window.paint_quad(fill(
                        Bounds::new(
                            point(self.rect.left(), row.y),
                            size(self.rect.size.width, px(ROW)),
                        ),
                        rgb(0x192630),
                    ));
                    window.paint_quad(fill(
                        Bounds::new(point(self.rect.left(), row.y), size(px(2.), px(ROW))),
                        rgb(ACCENT),
                    ));
                }
                let _ = row.number.paint(
                    point(self.left - px(24.) - row.number.width, row.y),
                    px(ROW),
                    window,
                    cx,
                );
            }
            window.with_content_mask(Some(ContentMask { bounds: clip }), |window| {
                for (i, row) in self.rows.iter().enumerate() {
                    if !selection.is_empty()
                        && selection.start <= row.end
                        && selection.end > row.start
                    {
                        let x = row.x(selection.start);
                        let end = row.x(selection.end)
                            + if selection.end > row.end {
                                px(8.)
                            } else {
                                px(0.)
                            };
                        window.paint_quad(fill(
                            Bounds::new(
                                point(start_x + x, row.y),
                                size((end - x).max(px(1.)), px(ROW)),
                            ),
                            rgb(if focused { 0x275674 } else { 0x334759 }),
                        ));
                    }
                    let _ = row.line.paint(point(start_x, row.y), px(ROW), window, cx);
                    if let Some(mark) = &doc.marked
                        && mark.start <= row.end
                        && mark.end > row.start
                    {
                        let x = row.x(mark.start);
                        window.paint_quad(fill(
                            Bounds::new(
                                point(start_x + x, row.y + px(ROW - 2.)),
                                size((row.x(mark.end) - x).max(px(1.)), px(1.)),
                            ),
                            rgb(ACCENT),
                        ));
                    }
                    if focused && i + self.first == active {
                        window.paint_quad(fill(
                            Bounds::new(
                                point(start_x + row.x(doc.sel.caret), row.y + px(2.)),
                                size(px(2.), px(ROW - 4.)),
                            ),
                            rgb(ACCENT),
                        ));
                    }
                }
            });
            if doc.rows() > self.visible {
                let fraction = self.visible as f32 / doc.rows() as f32;
                let height = (self.rect.size.height * fraction).max(px(16.));
                let progress = self.first as f32 / (doc.rows() - self.visible) as f32;
                let top = self.rect.top() + (self.rect.size.height - height) * progress;
                window.paint_quad(fill(
                    Bounds::new(point(self.rect.right() - px(4.), top), size(px(3.), height)),
                    rgb(0x496477),
                ));
            }
        });
    }
}
fn button(id: &'static str, label: &'static str, primary: bool) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(26.))
        .px_2()
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(11.))
        .cursor_pointer()
        .border_1()
        .border_color(rgb(if primary { 0x397b9a } else { LINE }))
        .bg(rgb(if primary { 0x1c3746 } else { 0x151b21 }))
        .text_color(rgb(if primary { 0x98d8f6 } else { TEXT }))
        .hover(|style| style.bg(rgb(0x253b4b)))
        .child(label)
}
impl FileEditor {
    fn body(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.snapshot.is_none() {
            return div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_3()
                .child(if self.loading {
                    crate::tr::common::READING_FILE.get().into()
                } else {
                    self.error.clone().unwrap_or_default()
                })
                .when(!self.loading, |element| {
                    element.child(
                        button(
                            "editor-error-close",
                            crate::tr::editor::RETURN_HINT.get(),
                            false,
                        )
                        .on_click(cx.listener(|editor, _, _, cx| editor.request_close(false, cx))),
                    )
                })
                .into_any_element();
        }
        let pre = cx.entity();
        let paint = cx.entity();
        div()
            .size_full()
            .overflow_hidden()
            .cursor(CursorStyle::IBeam)
            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
            .on_mouse_move(cx.listener(Self::mouse_move))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|editor, _, _, _| editor.dragging = false),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|editor, _, _, _| editor.dragging = false),
            )
            .on_scroll_wheel(cx.listener(Self::wheel))
            .child(
                canvas(
                    move |bounds, window, cx| Layout::new(pre.read(cx), bounds, window),
                    move |bounds, layout, window, cx| {
                        let focus = paint.read(cx).focus_handle.clone();
                        if paint.read(cx).editable() {
                            window.handle_input(
                                &focus,
                                ElementInputHandler::new(bounds, paint.clone()),
                                cx,
                            );
                        }
                        paint.update(cx, |editor, cx| {
                            layout.paint(
                                &editor.doc,
                                focus.is_focused(window) && editor.editable(),
                                window,
                                cx,
                            );
                            editor.top = layout.first;
                            editor.viewport_rows = layout.visible;
                            editor.scroll_x = layout.horizontal;
                            editor.follow = false;
                            editor.layout = Some(layout);
                        });
                    },
                )
                .size_full(),
            )
            .into_any_element()
    }
    fn confirmation(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgba(0x090d12aa))
            .occlude()
            .child(
                div()
                    .w(px(530.))
                    .flex()
                    .flex_col()
                    .bg(rgb(PANEL))
                    .border_1()
                    .border_color(rgb(0x397b9a))
                    .child(
                        div()
                            .h(px(34.))
                            .flex()
                            .items_center()
                            .px_3()
                            .bg(rgb(0x1c2d39))
                            .text_color(rgb(WARM))
                            .child(crate::tr::editor::UNSAVED_CHANGES.get()),
                    )
                    .child(div().p_4().child(if let Some(uri) = &self.remote_uri {
                        crate::tr::remote_edit::on_close(&crate::workflow_ui::fit_path(uri, 52))
                    } else {
                        crate::tr::editor::save_prompt(
                            &(self.path.file_name().unwrap_or_default().to_string_lossy()),
                        )
                    }))
                    .child(
                        div()
                            .px_3()
                            .pb_3()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                button("editor-cancel", crate::tr::common::BACK_HINT.get(), false)
                                    .on_click(cx.listener(|editor, _, _, cx| {
                                        editor.confirm = None;
                                        cx.notify();
                                    })),
                            )
                            .child(div().flex_1())
                            .child(
                                button(
                                    "editor-discard",
                                    crate::tr::editor::DISCARD_CHANGES.get(),
                                    false,
                                )
                                .on_click(cx.listener(|editor, _, _, cx| editor.discard(cx))),
                            )
                            .child(
                                button(
                                    "editor-save-close",
                                    crate::tr::editor::SAVE_HINT.get(),
                                    true,
                                )
                                .on_click(cx.listener(|editor, _, _, cx| editor.save(cx))),
                            ),
                    ),
            )
    }
}

impl Render for FileEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.restore_focus {
            self.restore_focus = false;
            self.focus_handle.focus(window);
        }
        let dirty = self.dirty();
        let status = if self.saving {
            crate::tr::editor::SAVING.get()
        } else if dirty {
            crate::tr::editor::MODIFIED.get()
        } else if self.just_saved {
            crate::tr::editor::SAVED.get()
        } else {
            ""
        };
        let path = self.remote_uri.clone().unwrap_or_else(|| {
            self.path
                .parent()
                .unwrap_or(self.path.as_path())
                .display()
                .to_string()
        });
        let name = self
            .path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let row = self.doc.row();
        let encoding = if self.snapshot.as_ref().is_some_and(|s| s.bom) {
            "UTF-8 BOM"
        } else {
            "UTF-8"
        };
        let eol = if self.doc.newline == "\r\n" {
            "CRLF"
        } else {
            "LF"
        };
        div()
            .id("rove-editor")
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(rgb(BASE))
            .text_color(rgb(TEXT))
            .font_family(crate::platform::MONO_FONT)
            .text_size(px(12.))
            .line_height(px(ROW))
            .key_context("RoveEditor")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::key))
            .on_action(
                cx.listener(|editor, _: &crate::app::FocusFilter, window, cx| {
                    editor.open_find(window, cx);
                }),
            )
            .child(
                div()
                    .h(px(60.))
                    .flex_none()
                    .pl(px(crate::platform::TITLEBAR_INSET))
                    .pr_3()
                    .pb_2()
                    .flex()
                    .items_end()
                    .gap_3()
                    .border_b_1()
                    .border_color(rgb(LINE))
                    .bg(rgb(PANEL))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .window_control_area(WindowControlArea::Drag)
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(div().text_color(rgb(ACCENT)).child(
                                        if self.remote_uri.is_some() {
                                            "F4  SFTP"
                                        } else {
                                            "F4"
                                        },
                                    ))
                                    .child(div().truncate().text_size(px(13.)).child(name)),
                            )
                            .child(
                                div()
                                    .text_size(px(10.))
                                    .line_height(px(15.))
                                    .truncate()
                                    .text_color(rgb(MUTED))
                                    .child(path),
                            ),
                    )
                    .child(
                        div()
                            .text_color(rgb(if dirty { WARM } else { MUTED }))
                            .child(status),
                    )
                    .when(self.snapshot.is_some(), |head| {
                        head.child(
                            button(
                                "editor-find",
                                crate::tr::common::FIND_HINT.get(),
                                self.searching,
                            )
                            .on_click(
                                cx.listener(|editor, _, window, cx| editor.open_find(window, cx)),
                            ),
                        )
                        .child(
                            button("editor-save", crate::tr::editor::SAVE_SHORTCUT.get(), dirty)
                                .when(!dirty, |button| button.opacity(0.5))
                                .on_click(cx.listener(|editor, _, _, cx| editor.save(cx))),
                        )
                    })
                    .child(
                        button("editor-close", crate::tr::common::CLOSE_HINT.get(), false)
                            .on_click(
                                cx.listener(|editor, _, _, cx| editor.request_close(false, cx)),
                            ),
                    ),
            )
            .when(self.searching, |element| {
                element.child(
                    div()
                        .flex_none()
                        .h(px(40.))
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_3()
                        .border_b_1()
                        .border_color(rgb(LINE))
                        .child(div().w(px(360.)).child(self.find.clone()))
                        .child(
                            button(
                                "editor-prev",
                                hotkey!("↑  ⇧⌘", "↑  Ctrl+Shift+", "G"),
                                false,
                            )
                            .on_click(cx.listener(
                                |editor, _, _, cx| {
                                    editor.find_match(true, false);
                                    cx.notify();
                                },
                            )),
                        )
                        .child(
                            button("editor-next", hotkey!("↓  ⌘", "↓  Ctrl+", "G"), false)
                                .on_click(cx.listener(|editor, _, _, cx| {
                                    editor.find_match(false, false);
                                    cx.notify();
                                })),
                        )
                        .when(!self.query.is_empty() && !self.found, |element| {
                            element.child(
                                div()
                                    .text_color(rgb(WARM))
                                    .child(crate::tr::common::NO_MATCHES.get()),
                            )
                        })
                        .child(div().flex_1())
                        .child(
                            button(
                                "editor-hide-find",
                                crate::tr::editor::CLOSE_SEARCH.get(),
                                false,
                            )
                            .on_click(cx.listener(
                                |editor, _, _, cx| {
                                    editor.hide_find();
                                    cx.notify();
                                },
                            )),
                        ),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(self.body(cx)),
            )
            .when(self.just_saved && self.error.is_none(), |element| {
                element.when_some(self.backup_notice(), |v, notice| {
                    v.child(
                        div()
                            .id("remote-backup")
                            .px_3()
                            .py_1()
                            .text_size(px(11.))
                            .text_color(rgb(MUTED))
                            .overflow_x_scroll()
                            .whitespace_nowrap()
                            .child(notice),
                    )
                })
            })
            .when(self.snapshot.is_some() && self.error.is_some(), |element| {
                element.child(
                    div()
                        .px_3()
                        .py_1()
                        .bg(rgb(0x302021))
                        .id("editor-save-error")
                        .max_h(px(100.))
                        .overflow_y_scroll()
                        .whitespace_normal()
                        .text_color(rgb(0xefaaa4))
                        .child(self.error.clone().unwrap_or_default()),
                )
            })
            .child(
                div()
                    .h(px(30.))
                    .flex_none()
                    .px_3()
                    .flex()
                    .items_center()
                    .gap_3()
                    .bg(rgb(PANEL))
                    .border_t_1()
                    .border_color(rgb(LINE))
                    .text_size(px(11.))
                    .text_color(rgb(MUTED))
                    .child(div().text_color(rgb(ACCENT)).child("F2"))
                    .child(crate::tr::editor::SAVE.get())
                    .child(div().text_color(rgb(ACCENT)).child(hotkey!(primary, "Z")))
                    .child(crate::tr::common::CANCEL.get())
                    .child(div().text_color(rgb(ACCENT)).child("Esc"))
                    .child(crate::tr::common::CLOSE.get())
                    .child(div().flex_1())
                    .when(self.snapshot.is_some(), |footer| {
                        footer.child(encoding).child(eol).child(
                            div().text_color(rgb(TEXT)).child(
                                crate::tr::editor::CursorPosition {
                                    column: &(self.doc.column() + 1),
                                    line: &(row + 1),
                                    lines: &self.doc.rows(),
                                }
                                .render(),
                            ),
                        )
                    }),
            )
            .when(self.confirm.is_some(), |element| {
                element.child(self.confirmation(cx))
            })
    }
}
