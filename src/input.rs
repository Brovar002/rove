// Single-line input adapted from the Apache-2.0 licensed GPUI 0.2.2 input example.
// Copyright Zed Industries and contributors.
// https://github.com/zed-industries/zed/tree/main/crates/gpui
// Modifications add Rove events, styling, horizontal scrolling and IME range fixes.
// SPDX-License-Identifier: Apache-2.0

use crate::theme::rgb;
use std::ops::Range;

use gpui::{
    App, Bounds, ClipboardItem, ContentMask, Context, CursorStyle, ElementId, ElementInputHandler,
    Entity, EntityInputHandler, EventEmitter, FocusHandle, Focusable, GlobalElementId, KeyBinding,
    LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PaintQuad, Pixels, Point,
    ShapedLine, SharedString, Style, TextRun, UTF16Selection, UnderlineStyle, Window, actions, div,
    fill, point, prelude::*, px, relative, size,
};
use unicode_segmentation::UnicodeSegmentation;

actions!(
    rove_input,
    [
        Backspace,
        Delete,
        Left,
        Right,
        SelectLeft,
        SelectRight,
        SelectAll,
        Home,
        End,
        ShowCharacterPalette,
        Paste,
        Cut,
        Copy,
        Submit,
        Cancel,
        SelectHome,
        SelectEnd,
    ]
);

#[derive(Clone, PartialEq, gpui::Action)]
#[action(namespace=rove_input, no_json)]
struct WordMotion(&'static str);

fn word_edge(text: &str, caret: usize, forward: bool) -> usize {
    if forward {
        text[caret..]
            .unicode_word_indices()
            .next()
            .map_or(text.len(), |(i, s)| caret + i + s.len())
    } else {
        text[..caret]
            .unicode_word_indices()
            .next_back()
            .map_or(0, |(i, _)| i)
    }
}

pub struct TextInput {
    pub focus_handle: FocusHandle,
    content: SharedString,
    password: bool,
    placeholder: SharedString,
    selected_range: Range<usize>,
    selection_reversed: bool,
    marked_range: Option<Range<usize>>,
    last_layout: Option<ShapedLine>,
    last_bounds: Option<Bounds<Pixels>>,
    is_selecting: bool,
    scroll_offset: Pixels,
}

#[derive(Clone, Debug)]
pub enum InputEvent {
    Changed(String),
    Submitted(String),
    Cancelled,
}

impl EventEmitter<InputEvent> for TextInput {}

impl TextInput {
    pub fn new(placeholder: impl Into<SharedString>, cx: &mut Context<Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            content: "".into(),
            password: false,
            placeholder: placeholder.into(),
            selected_range: 0..0,
            selection_reversed: false,
            marked_range: None,
            last_layout: None,
            last_bounds: None,
            is_selecting: false,
            scroll_offset: px(0.),
        }
    }

    pub(crate) fn password(placeholder: &'static str, cx: &mut Context<Self>) -> Self {
        Self {
            password: true,
            ..Self::new(placeholder, cx)
        }
    }

    fn visual(&self, byte: usize) -> usize {
        if self.password {
            self.offset_to_utf16(byte) * '•'.len_utf8()
        } else {
            byte
        }
    }

    fn underlying(&self, visible: usize) -> usize {
        if self.password {
            utf16_to_byte(&self.content, visible / '•'.len_utf8())
        } else {
            visible
        }
    }

    fn event_value(&self) -> String {
        if self.password {
            String::new()
        } else {
            self.text()
        }
    }

    pub fn set_placeholder(&mut self, value: &'static str, cx: &mut Context<Self>) {
        self.placeholder = value.into();
        cx.notify();
    }

    pub fn text(&self) -> String {
        self.content.to_string()
    }

    /// Set a value without emitting Changed, so observers can reset their own input.
    pub fn set_text(&mut self, value: impl Into<String>, cx: &mut Context<Self>) {
        let value = single_line(&value.into());
        self.selected_range = value.len()..value.len();
        self.content = value.into();
        self.selection_reversed = false;
        self.marked_range = None;
        self.last_layout = None;
        self.last_bounds = None;
        self.scroll_offset = px(0.);
        cx.notify();
    }

    /// Keep a file's final extension intact when typing a replacement name.
    pub fn select_name(&mut self, stem_bytes: usize, cx: &mut Context<Self>) {
        if self.content.is_char_boundary(stem_bytes) {
            self.selected_range = 0..stem_bytes;
            self.selection_reversed = false;
            cx.notify();
        }
    }

    fn submit(&mut self, _: &Submit, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(InputEvent::Submitted(self.event_value()));
    }

    fn cancel(&mut self, _: &Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(InputEvent::Cancelled);
    }

    fn select_home(&mut self, _: &SelectHome, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(0, cx);
    }

    fn select_end(&mut self, _: &SelectEnd, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.content.len(), cx);
    }

    fn left(&mut self, _: &Left, _: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.move_to(self.previous_boundary(self.cursor_offset()), cx);
        } else {
            self.move_to(self.selected_range.start, cx)
        }
    }

    fn right(&mut self, _: &Right, _: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.move_to(self.next_boundary(self.selected_range.end), cx);
        } else {
            self.move_to(self.selected_range.end, cx)
        }
    }

    fn select_left(&mut self, _: &SelectLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.previous_boundary(self.cursor_offset()), cx);
    }

    fn select_right(&mut self, _: &SelectRight, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.next_boundary(self.cursor_offset()), cx);
    }

    fn select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        self.select_contents(cx);
    }

    pub(crate) fn select_contents(&mut self, cx: &mut Context<Self>) {
        self.move_to(0, cx);
        self.select_to(self.content.len(), cx)
    }

    fn home(&mut self, _: &Home, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, cx);
    }

    fn end(&mut self, _: &End, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.content.len(), cx);
    }

    fn word_motion(&mut self, action: &WordMotion, window: &mut Window, cx: &mut Context<Self>) {
        let forward = action.0.ends_with("right") || action.0.ends_with("delete");
        let target = word_edge(&self.content, self.cursor_offset(), forward);
        if matches!(action.0, "ctrl-backspace" | "ctrl-delete") {
            if self.selected_range.is_empty() {
                self.select_to(target, cx);
            }
            self.replace_text_in_range(None, "", window, cx);
        } else if action.0.contains("shift") {
            self.select_to(target, cx);
        } else {
            self.move_to(target, cx);
        }
    }

    fn backspace(&mut self, _: &Backspace, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.select_to(self.previous_boundary(self.cursor_offset()), cx)
        }
        self.replace_text_in_range(None, "", window, cx)
    }

    fn delete(&mut self, _: &Delete, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.select_to(self.next_boundary(self.cursor_offset()), cx)
        }
        self.replace_text_in_range(None, "", window, cx)
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle);
        self.is_selecting = true;
        if event.click_count >= 2 {
            self.select_all(&SelectAll, window, cx);
            return;
        }

        if event.modifiers.shift {
            self.select_to(self.index_for_mouse_position(event.position), cx);
        } else {
            self.move_to(self.index_for_mouse_position(event.position), cx)
        }
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _window: &mut Window, _: &mut Context<Self>) {
        self.is_selecting = false;
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.is_selecting {
            self.select_to(self.index_for_mouse_position(event.position), cx);
        }
    }

    fn show_character_palette(
        &mut self,
        _: &ShowCharacterPalette,
        window: &mut Window,
        _: &mut Context<Self>,
    ) {
        window.show_character_palette();
    }

    fn paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.replace_text_in_range(None, &text.replace("\n", " "), window, cx);
        }
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if self.password {
            return;
        }
        if !self.selected_range.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(
                self.content[self.selected_range.clone()].to_string(),
            ));
        } else if cfg!(target_os = "linux") {
            // With no selection Ctrl+C can reach the running shell command.
            cx.propagate();
        }
    }
    fn cut(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
        if self.password {
            return;
        }
        if !self.selected_range.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(
                self.content[self.selected_range.clone()].to_string(),
            ));
            self.replace_text_in_range(None, "", window, cx)
        }
    }

    fn move_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        self.selected_range = offset..offset;
        self.selection_reversed = false;
        cx.notify()
    }

    fn cursor_offset(&self) -> usize {
        if self.selection_reversed {
            self.selected_range.start
        } else {
            self.selected_range.end
        }
    }

    fn index_for_mouse_position(&self, position: Point<Pixels>) -> usize {
        if self.content.is_empty() {
            return 0;
        }

        let (Some(bounds), Some(line)) = (self.last_bounds.as_ref(), self.last_layout.as_ref())
        else {
            return 0;
        };
        if position.y < bounds.top() {
            return 0;
        }
        if position.y > bounds.bottom() {
            return self.content.len();
        }
        self.underlying(line.closest_index_for_x(position.x - bounds.left() + self.scroll_offset))
    }

    fn select_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        if self.selection_reversed {
            self.selected_range.start = offset
        } else {
            self.selected_range.end = offset
        };
        if self.selected_range.end < self.selected_range.start {
            self.selection_reversed = !self.selection_reversed;
            self.selected_range = self.selected_range.end..self.selected_range.start;
        }
        cx.notify()
    }

    fn offset_from_utf16(&self, offset: usize) -> usize {
        utf16_to_byte(&self.content, offset)
    }

    fn offset_to_utf16(&self, offset: usize) -> usize {
        let mut utf16_offset = 0;
        let mut utf8_count = 0;

        for ch in self.content.chars() {
            if utf8_count >= offset {
                break;
            }
            utf8_count += ch.len_utf8();
            utf16_offset += ch.len_utf16();
        }

        utf16_offset
    }

    fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_to_utf16(range.start)..self.offset_to_utf16(range.end)
    }

    fn range_from_utf16(&self, range_utf16: &Range<usize>) -> Range<usize> {
        self.offset_from_utf16(range_utf16.start)..self.offset_from_utf16(range_utf16.end)
    }

    fn previous_boundary(&self, offset: usize) -> usize {
        self.content
            .grapheme_indices(true)
            .rev()
            .find_map(|(idx, _)| (idx < offset).then_some(idx))
            .unwrap_or(0)
    }

    fn next_boundary(&self, offset: usize) -> usize {
        self.content
            .grapheme_indices(true)
            .find_map(|(idx, _)| (idx > offset).then_some(idx))
            .unwrap_or(self.content.len())
    }
}

impl EntityInputHandler for TextInput {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.range_from_utf16(&range_utf16);
        actual_range.replace(self.range_to_utf16(&range));
        if self.password {
            return None;
        }
        Some(self.content[range].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.range_to_utf16(&self.selected_range),
            reversed: self.selection_reversed,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.marked_range
            .as_ref()
            .map(|range| self.range_to_utf16(range))
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.marked_range = None;
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|range_utf16| self.range_from_utf16(range_utf16))
            .or(self.marked_range.clone())
            .unwrap_or(self.selected_range.clone());

        let inserted = single_line(new_text);
        self.content = format!(
            "{}{}{}",
            &self.content[..range.start],
            inserted,
            &self.content[range.end..]
        )
        .into();
        let cursor = range.start + inserted.len();
        self.selected_range = cursor..cursor;
        self.selection_reversed = false;
        self.marked_range = None;
        cx.emit(InputEvent::Changed(self.event_value()));
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|range_utf16| self.range_from_utf16(range_utf16))
            .or(self.marked_range.clone())
            .unwrap_or(self.selected_range.clone());

        let inserted = single_line(new_text);
        let end = range.start + inserted.len();
        self.content = format!(
            "{}{}{}",
            &self.content[..range.start],
            inserted,
            &self.content[range.end..]
        )
        .into();
        self.marked_range = (!inserted.is_empty()).then_some(range.start..end);
        self.selected_range = match new_selected_range_utf16 {
            Some(selected) => {
                let start = utf16_to_byte(&inserted, selected.start);
                let end = utf16_to_byte(&inserted, selected.end);
                range.start + start..range.start + end
            }
            None => end..end,
        };
        self.selection_reversed = false;
        cx.emit(InputEvent::Changed(self.event_value()));
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let last_layout = self.last_layout.as_ref()?;
        let range = self.range_from_utf16(&range_utf16);
        Some(Bounds::from_corners(
            point(
                bounds.left() + last_layout.x_for_index(self.visual(range.start))
                    - self.scroll_offset,
                bounds.top(),
            ),
            point(
                bounds.left() + last_layout.x_for_index(self.visual(range.end))
                    - self.scroll_offset,
                bounds.bottom(),
            ),
        ))
    }

    fn character_index_for_point(
        &mut self,
        point: gpui::Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        if self.content.is_empty() {
            return Some(0);
        }
        let bounds = self.last_bounds?;
        let last_layout = self.last_layout.as_ref()?;
        let utf8_index =
            last_layout.closest_index_for_x(point.x - bounds.left() + self.scroll_offset);
        Some(self.offset_to_utf16(self.underlying(utf8_index)))
    }
}

struct TextElement {
    input: Entity<TextInput>,
}

struct PrepaintState {
    line: Option<ShapedLine>,
    cursor: Option<PaintQuad>,
    selection: Option<PaintQuad>,
    scroll_offset: Pixels,
}

impl IntoElement for TextElement {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for TextElement {
    type RequestLayoutState = ();
    type PrepaintState = PrepaintState;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = window.line_height().into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let input = self.input.read(cx);
        let content = if input.password {
            SharedString::from("•".repeat(input.content.encode_utf16().count()))
        } else {
            input.content.clone()
        };
        let visual = |range: &Range<usize>| input.visual(range.start)..input.visual(range.end);
        let selected_range = visual(&input.selected_range);
        let cursor = input.visual(input.cursor_offset());
        let style = window.text_style();

        let (display_text, text_color) = if content.is_empty() {
            (input.placeholder.clone(), rgb(0x8293a1).into())
        } else {
            (content, style.color)
        };

        let run = TextRun {
            len: display_text.len(),
            font: style.font(),
            color: text_color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let runs = if let Some(marked_range) = input.marked_range.as_ref().map(visual) {
            vec![
                TextRun {
                    len: marked_range.start,
                    ..run.clone()
                },
                TextRun {
                    len: marked_range.end - marked_range.start,
                    underline: Some(UnderlineStyle {
                        color: Some(run.color),
                        thickness: px(1.0),
                        wavy: false,
                    }),
                    ..run.clone()
                },
                TextRun {
                    len: display_text.len() - marked_range.end,
                    ..run
                },
            ]
            .into_iter()
            .filter(|run| run.len > 0)
            .collect()
        } else {
            vec![run]
        };

        let font_size = style.font_size.to_pixels(window.rem_size());
        let line = window
            .text_system()
            .shape_line(display_text, font_size, &runs, None);

        let cursor_pos = line.x_for_index(cursor);
        let visible_width = (bounds.size.width - px(3.)).max(px(0.));
        let mut scroll_offset = input.scroll_offset;
        if cursor_pos < scroll_offset {
            scroll_offset = cursor_pos;
        } else if cursor_pos > scroll_offset + visible_width {
            scroll_offset = cursor_pos - visible_width;
        }
        let content_width = line.x_for_index(input.visual(input.content.len()));
        scroll_offset = scroll_offset.min((content_width - visible_width).max(px(0.)));
        let text_left = bounds.left() - scroll_offset;
        let (selection, cursor) = if selected_range.is_empty() {
            (
                None,
                Some(fill(
                    Bounds::new(
                        point(text_left + cursor_pos, bounds.top()),
                        size(px(2.), bounds.bottom() - bounds.top()),
                    ),
                    rgb(0x62b5df),
                )),
            )
        } else {
            (
                Some(fill(
                    Bounds::from_corners(
                        point(
                            text_left + line.x_for_index(selected_range.start),
                            bounds.top(),
                        ),
                        point(
                            text_left + line.x_for_index(selected_range.end),
                            bounds.bottom(),
                        ),
                    ),
                    rgb(0x254556),
                )),
                None,
            )
        };
        PrepaintState {
            line: Some(line),
            cursor,
            selection,
            scroll_offset,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus_handle = self.input.read(cx).focus_handle.clone();
        window.handle_input(
            &focus_handle,
            ElementInputHandler::new(bounds, self.input.clone()),
            cx,
        );
        let line = prepaint
            .line
            .take()
            .expect("text was shaped during prepaint");
        let origin = point(bounds.left() - prepaint.scroll_offset, bounds.top());
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            if focus_handle.is_focused(window)
                && let Some(selection) = prepaint.selection.take()
            {
                window.paint_quad(selection);
            }
            let _ = line.paint(origin, window.line_height(), window, cx);
            if focus_handle.is_focused(window)
                && let Some(cursor) = prepaint.cursor.take()
            {
                window.paint_quad(cursor);
            }
        });
        self.input.update(cx, |input, _cx| {
            input.last_layout = Some(line);
            input.last_bounds = Some(bounds);
            input.scroll_offset = prepaint.scroll_offset;
        });
    }
}

impl Render for TextInput {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .key_context("RoveTextInput")
            .track_focus(&self.focus_handle(cx))
            .cursor(CursorStyle::IBeam)
            .on_action(cx.listener(Self::submit))
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::select_home))
            .on_action(cx.listener(Self::select_end))
            .on_action(cx.listener(Self::word_motion))
            .on_action(cx.listener(Self::backspace))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::left))
            .on_action(cx.listener(Self::right))
            .on_action(cx.listener(Self::select_left))
            .on_action(cx.listener(Self::select_right))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::home))
            .on_action(cx.listener(Self::end))
            .on_action(cx.listener(Self::show_character_palette))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(Self::copy))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .w_full()
            .min_w_0()
            .h(px(26.))
            .px(px(6.))
            .py(px(3.))
            .overflow_hidden()
            .bg(rgb(0x151b21))
            .text_color(rgb(0xd6e0e8))
            .font_family(crate::platform::MONO_FONT)
            .line_height(px(20.))
            .text_size(px(12.))
            .child(TextElement { input: cx.entity() })
    }
}

impl Focusable for TextInput {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// Register key bindings once while creating the application.
pub fn init(cx: &mut App) {
    #[cfg(target_os = "linux")]
    for key in [
        "ctrl-left",
        "ctrl-right",
        "ctrl-shift-left",
        "ctrl-shift-right",
        "ctrl-backspace",
        "ctrl-delete",
    ] {
        cx.bind_keys([KeyBinding::new(key, WordMotion(key), Some("RoveTextInput"))]);
    }
    cx.bind_keys([
        KeyBinding::new("backspace", Backspace, Some("RoveTextInput")),
        KeyBinding::new("delete", Delete, Some("RoveTextInput")),
        KeyBinding::new("left", Left, Some("RoveTextInput")),
        KeyBinding::new("right", Right, Some("RoveTextInput")),
        KeyBinding::new("shift-left", SelectLeft, Some("RoveTextInput")),
        KeyBinding::new("shift-right", SelectRight, Some("RoveTextInput")),
        KeyBinding::new("secondary-a", SelectAll, Some("RoveTextInput")),
        KeyBinding::new("secondary-v", Paste, Some("RoveTextInput")),
        KeyBinding::new("secondary-c", Copy, Some("RoveTextInput")),
        KeyBinding::new("secondary-x", Cut, Some("RoveTextInput")),
        KeyBinding::new("home", Home, Some("RoveTextInput")),
        KeyBinding::new("end", End, Some("RoveTextInput")),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-left", Home, Some("RoveTextInput")),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-right", End, Some("RoveTextInput")),
        KeyBinding::new("shift-home", SelectHome, Some("RoveTextInput")),
        KeyBinding::new("shift-end", SelectEnd, Some("RoveTextInput")),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-shift-left", SelectHome, Some("RoveTextInput")),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-shift-right", SelectEnd, Some("RoveTextInput")),
        KeyBinding::new("enter", Submit, Some("RoveTextInput")),
        KeyBinding::new("escape", Cancel, Some("RoveTextInput")),
        #[cfg(target_os = "macos")]
        KeyBinding::new(
            "ctrl-cmd-space",
            ShowCharacterPalette,
            Some("RoveTextInput"),
        ),
    ]);
}

fn single_line(text: &str) -> String {
    text.replace(['\r', '\n', '\t'], " ")
}

fn utf16_to_byte(text: &str, offset: usize) -> usize {
    let mut consumed = 0;
    for (index, character) in text.char_indices() {
        if consumed >= offset {
            return index;
        }
        consumed += character.len_utf16();
    }
    text.len()
}

#[cfg(test)]
mod tests {
    use super::{single_line, utf16_to_byte};

    #[test]
    fn ime_offsets_handle_cyrillic_and_surrogate_pairs() {
        let text = "я🦀文";
        assert_eq!(utf16_to_byte(text, 0), 0);
        assert_eq!(utf16_to_byte(text, 1), "я".len());
        assert_eq!(utf16_to_byte(text, 3), "я🦀".len());
        assert_eq!(utf16_to_byte(text, 4), text.len());
        assert_eq!(utf16_to_byte(text, 100), text.len());
    }

    #[test]
    fn pasted_text_stays_on_one_line() {
        assert_eq!(single_line("one\ntwo\tтри"), "one two три");
    }
}

#[test]
fn word_shortcuts_preserve_utf8_boundaries_in_paths() {
    let path = "/home/проект/запись";
    assert_eq!(&path[word_edge(path, path.len(), false)..], "запись");
    assert_eq!(
        &path[..word_edge(path, "/home/".len(), true)],
        "/home/проект"
    );
}
