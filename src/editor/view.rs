use super::*;
use crate::{
    kit::{self, Tip, Tone},
    theme::rgb,
    tr::{common, editor_extra as labels},
};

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
        let (expanded, tabs) = expand_tabs(source);
        let line = doc.syntax.with_spans(doc, index, |spans| {
            if spans.is_empty() {
                return shape(expanded, TEXT, 13., window);
            }
            let runs = styled_runs(expanded.len(), &tabs, spans);
            window
                .text_system()
                .shape_line(expanded.into(), px(13.), &runs, None)
        });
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
        self.line.x_for_index(expanded_index(&self.tabs, local))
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

fn expand_tabs(source: &str) -> (String, Vec<(usize, usize)>) {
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
    (expanded, tabs)
}

/// GPUI styles and cursor geometry both refer to the displayed UTF-8 bytes.
fn expanded_index(tabs: &[(usize, usize)], offset: usize) -> usize {
    let i = tabs.partition_point(|(byte, _)| *byte < offset);
    if i == 0 {
        return offset;
    }
    let (byte, end) = tabs[i - 1];
    offset + end - (byte + 1)
}

fn run(len: usize, color: u32) -> TextRun {
    TextRun {
        len,
        font: font(crate::platform::MONO_FONT),
        color: rgb(color).into(),
        background_color: None,
        underline: None,
        strikethrough: None,
    }
}
fn styled_runs(len: usize, tabs: &[(usize, usize)], spans: &[syntax::Span]) -> Vec<TextRun> {
    let mut runs = Vec::with_capacity(2 * spans.len() + 1);
    let mut cursor = 0;
    for span in spans {
        let start = expanded_index(tabs, span.range.start);
        let end = expanded_index(tabs, span.range.end);
        if cursor < start {
            runs.push(run(start - cursor, TEXT));
        }
        runs.push(run(end - start, span.color()));
        cursor = end;
    }
    if cursor < len {
        runs.push(run(len - cursor, TEXT));
    }
    runs
}

fn shape(text: String, color: u32, size: f32, window: &mut Window) -> ShapedLine {
    let run = run(text.len(), color);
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
    hits: Vec<Range<usize>>,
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
        let hits = if matches!(editor.tool, Tool::Find | Tool::Replace)
            && let Some(matches) = &editor.matches
        {
            matches.visible(doc, first..first + rows.len())
        } else {
            Vec::new()
        };
        Self {
            hits,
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
                rgb(PANEL),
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
                        rgb(0x1b252e),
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
                let mut hits = self.hits.iter().peekable();
                for (i, row) in self.rows.iter().enumerate() {
                    while let Some(hit) = hits.next_if(|item| item.start < row.end) {
                        if *hit != selection {
                            let x = row.x(hit.start);
                            window.paint_quad(fill(
                                Bounds::new(
                                    point(start_x + x, row.y + px(ROW - 2.)),
                                    size((row.x(hit.end) - x).max(px(1.)), px(1.)),
                                ),
                                rgb(WARM),
                            ));
                        }
                    }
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
                            rgb(if focused { 0x254556 } else { 0x1c3746 }),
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
        .bg(rgb(if primary { 0x1c3746 } else { PANEL }))
        .text_color(rgb(if primary { ACCENT } else { TEXT }))
        .hover(|style| style.bg(rgb(0x253b4b)))
        .child(label)
}
impl FileEditor {
    fn tool_strip(&self, window: &Window, cx: &Context<Self>) -> AnyElement {
        let field = |view: &Entity<TextInput>| {
            let focused = view.read(cx).focus_handle.is_focused(window);
            div()
                .min_w_0()
                .flex_1()
                .max_w(px(360.))
                .border_1()
                .border_color(rgb(if focused { ACCENT } else { LINE }))
                .child(view.clone())
        };
        let row = div()
            .flex_none()
            .h(px(42.))
            .px_3()
            .flex()
            .gap_2()
            .items_center()
            .bg(rgb(BASE))
            .border_b_1()
            .border_color(rgb(LINE));
        let close = kit::button("editor-tool-close", Tone::Quiet)
            .child("Esc")
            .on_click(cx.listener(|editor, _, _, cx| {
                editor.hide_find();
                cx.notify();
            }));
        if self.tool == Tool::GoTo {
            return row
                .child(div().text_color(rgb(ACCENT)).child(labels::LOCATION.get()))
                .child(field(&self.location))
                .child(
                    kit::button("editor-jump", Tone::Primary)
                        .child(labels::GO_TO.get())
                        .child("↵")
                        .on_click(cx.listener(|editor, _, _, cx| {
                            let target = editor.location.read(cx).text();
                            editor.go_to(&target);
                            cx.notify();
                        })),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(rgb(if self.invalid_location {
                            0xf49e9a
                        } else {
                            MUTED
                        }))
                        .child(labels::bad_location(&self.doc.rows())),
                )
                .child(close)
                .into_any_element();
        }
        let matches = self
            .matches
            .as_ref()
            .filter(|m| m.revision == self.doc.revision);
        let count = matches.map_or(0, |m| m.count);
        let ordinal = matches
            .and_then(|m| m.selected(&self.doc))
            .map_or(0, |i| i + 1);
        let (hint, color) = if let Some(error) = self.tool_error {
            (error.to_string(), 0xf49e9a)
        } else if let Some(done) = self.replaced {
            (labels::replaced(&done), 0x89debf)
        } else if self.query.is_empty() {
            (String::new(), MUTED)
        } else if count == 0 {
            (common::NO_MATCHES.get().into(), WARM)
        } else {
            (format!("{ordinal}/{count}"), ACCENT)
        };
        row.child(field(&self.find))
            .child(
                kit::button(
                    "editor-case",
                    if self.sensitive {
                        Tone::Active
                    } else {
                        Tone::Standard
                    },
                )
                .child("Aa")
                .tooltip(|_, cx| cx.new(|_| Tip(labels::MATCH_CASE.get().into())).into())
                .on_click(cx.listener(|editor, _, _, cx| {
                    editor.sensitive = !editor.sensitive;
                    editor.matches = None;
                    editor.find_match(false, true);
                    cx.notify();
                })),
            )
            .child(
                kit::button("editor-prev", Tone::Standard)
                    .child("↑")
                    .tooltip(|_, cx| cx.new(|_| Tip(hotkey!(shift, "G").into())).into())
                    .on_click(cx.listener(|editor, _, _, cx| {
                        editor.find_match(true, false);
                        cx.notify();
                    })),
            )
            .child(
                kit::button("editor-next", Tone::Standard)
                    .child("↓")
                    .tooltip(|_, cx| cx.new(|_| Tip(hotkey!(primary, "G").into())).into())
                    .on_click(cx.listener(|editor, _, _, cx| {
                        editor.find_match(false, false);
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .w(px(118.))
                    .truncate()
                    .text_size(px(11.))
                    .text_color(rgb(color))
                    .child(hint.clone())
                    .id("editor-match-info")
                    .tooltip(move |_, cx| cx.new(|_| Tip(hint.clone().into())).into()),
            )
            .when(self.tool == Tool::Replace, |row| {
                let tone = if count > 0 {
                    Tone::Active
                } else {
                    Tone::Disabled
                };
                row.child(field(&self.replacement))
                    .child(
                        kit::button("editor-do-replace", tone)
                            .child(common::REPLACE.get())
                            .child("↵")
                            .on_click(cx.listener(|editor, _, _, cx| {
                                let value = editor.replacement.read(cx).text();
                                editor.replace_matches(&value, false);
                                cx.notify();
                            })),
                    )
                    .child(
                        kit::button("editor-replace-all", tone)
                            .child(labels::REPLACE_ALL.get())
                            .child(kit::key(hotkey!(primary, "↵")))
                            .on_click(cx.listener(|editor, _, _, cx| {
                                let value = editor.replacement.read(cx).text();
                                editor.replace_matches(&value, true);
                                cx.notify();
                            })),
                    )
            })
            .when(self.tool == Tool::Find, |row| row.child(div().flex_1()))
            .child(close)
            .into_any_element()
    }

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
        let path = self
            .zip
            .as_ref()
            .map(|z| format!("{}!/{}", z.archive.path().display(), z.member.display()))
            .or_else(|| self.remote_uri.clone())
            .unwrap_or_else(|| {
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
            .key_context(if self.tool == Tool::Replace {
                "RoveEditor EditorReplace"
            } else {
                "RoveEditor"
            })
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::key))
            .on_action(
                cx.listener(|editor, _: &crate::app::FocusPath, w, cx| editor.open_location(w, cx)),
            )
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
                                        if self.zip.is_some() {
                                            "F4  ZIP"
                                        } else if self.remote_uri.is_some() {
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
                                self.tool == Tool::Find,
                            )
                            .on_click(
                                cx.listener(|editor, _, window, cx| editor.open_find(window, cx)),
                            ),
                        )
                        .child(
                            kit::button(
                                "editor-replace",
                                if self.tool == Tool::Replace {
                                    Tone::Active
                                } else {
                                    Tone::Quiet
                                },
                            )
                            .child(common::REPLACE.get())
                            .child(kit::key(if cfg!(target_os = "linux") {
                                "Ctrl+H"
                            } else {
                                hotkey!(alt, "F")
                            }))
                            .on_click(cx.listener(
                                |editor, _, w, cx| editor.open_search(Tool::Replace, w, cx),
                            )),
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
            .when(self.tool != Tool::Closed, |element| {
                element.child(self.tool_strip(window, cx))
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
                    .child(crate::tr::workflow::UNDO.get())
                    .child(div().text_color(rgb(ACCENT)).child("Esc"))
                    .child(crate::tr::common::CLOSE.get())
                    .child(div().flex_1())
                    .when(self.snapshot.is_some(), |footer| {
                        footer
                            .child(div().text_color(rgb(ACCENT)).child(self.doc.syntax.name()))
                            .child(encoding)
                            .child(eol)
                            .child(
                                kit::button(
                                    "editor-goto",
                                    if self.tool == Tool::GoTo {
                                        Tone::Active
                                    } else {
                                        Tone::Quiet
                                    },
                                )
                                .child(
                                    crate::tr::editor::CursorPosition {
                                        column: &(self.doc.column() + 1),
                                        line: &(row + 1),
                                        lines: &self.doc.rows(),
                                    }
                                    .render(),
                                )
                                .child(kit::key(hotkey!(primary, "L")))
                                .tooltip(|_, cx| {
                                    cx.new(|_| Tip(labels::LOCATION.get().into())).into()
                                })
                                .on_click(
                                    cx.listener(|editor, _, w, cx| editor.open_location(w, cx)),
                                ),
                            )
                    }),
            )
            .when(self.confirm.is_some(), |element| {
                element.child(self.confirmation(cx))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::{expand_tabs, expanded_index, styled_runs};
    use crate::editor::{buffer::Document, syntax::Highlighter};
    use std::path::Path;
    #[test]
    fn syntax_runs_share_the_cursor_tab_map() {
        let text = "\tfn\tпривет() { \"\t🦀\"; }";
        let (expanded, tabs) = expand_tabs(text);
        assert_eq!(expanded, "    fn  привет() { \"    🦀\"; }");
        let mut doc = Document::open(text, 1).unwrap();
        doc.syntax = Highlighter::new(Path::new("source.rs"));
        assert_eq!(expanded_index(&tabs, 1), 4);
        assert_eq!(expanded_index(&tabs, 4), 8);
        assert_eq!(expanded_index(&tabs, text.len()), expanded.len());
        doc.syntax.with_spans(&doc, 0, |spans| {
            let runs = styled_runs(expanded.len(), &tabs, spans);
            assert_eq!(runs[0].len, 4);
            assert_eq!(runs[1].len, 2);
            let mut start = 0;
            for run in runs {
                start += run.len;
                assert!(expanded.is_char_boundary(start));
            }
            assert_eq!(start, expanded.len());
        });
    }
}
