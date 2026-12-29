//! Interactive PTY-backed terminal view. Sessions are created only by an explicit open action.
mod backend;
mod paste;
mod ssh;
pub(crate) use ssh::{SshHost, TerminalTarget};

use crate::platform::{process, unix};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point as TerminalPoint, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::TermMode;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::vte::ansi::CursorShape as TerminalCursorShape;
use backend::{BACKGROUND, FOREGROUND, Session, Size as TerminalSize, color, lock};
use gpui::{prelude::*, *};
use portable_pty::CommandBuilder;
use std::ops::Range;
use std::time::Duration;

const FONT_SIZE: f32 = 12.0;
const LINE_HEIGHT: f32 = 18.0;

actions!(
    rove_terminal,
    [Copy, Paste, ScrollUp, ScrollDown, TerminalEnter]
);

fn terminal_enter_binding() -> KeyBinding {
    KeyBinding::new(
        "enter",
        TerminalEnter,
        Some("RoveTerminal && !RoveTerminalPaste"),
    )
}

pub fn init(cx: &mut App) {
    cx.bind_keys([
        terminal_enter_binding(),
        KeyBinding::new(crate::keymap::TERMINAL_COPY, Copy, Some("RoveTerminal")),
        KeyBinding::new(crate::keymap::TERMINAL_PASTE, Paste, Some("RoveTerminal")),
        KeyBinding::new("shift-pageup", ScrollUp, Some("RoveTerminal")),
        KeyBinding::new("shift-pagedown", ScrollDown, Some("RoveTerminal")),
    ]);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TerminalLaunch {
    Shell,
    Codex,
    Claude,
}

impl TerminalLaunch {
    pub fn label(self) -> &'static str {
        match self {
            Self::Shell => process::shell_name(),
            Self::Codex => "Codex",
            Self::Claude => "Claude",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TerminalExit {
    Code(u32),
    Signal,
    Unavailable,
}

impl TerminalExit {
    pub fn code(self) -> Option<u32> {
        match self {
            Self::Code(code) => Some(code),
            Self::Signal | Self::Unavailable => None,
        }
    }
}

#[derive(Clone, Debug)]
pub enum TerminalEvent {
    TitleChanged(String),
    Exited(TerminalExit),
    Error(String),
    CloseRequested,
    NewRequested,
    CycleRequested(isize),
}

pub struct TerminalView {
    pub focus_handle: FocusHandle,
    pub title: String,
    pub exit: Option<TerminalExit>,
    session: Session,
    remote: bool,
    paste_review: Option<paste::Review>,
    size: TerminalSize,
    bounds: Option<Bounds<Pixels>>,
    cell_width: Pixels,
    cursor_origin: Point<Pixels>,
    selecting: bool,
    mouse_reporting: bool,
    scroll_remainder: f32,
    preedit: String,
    preedit_selection: Range<usize>,
    _updates: Task<()>,
    _quit: Subscription,
}

impl EventEmitter<TerminalEvent> for TerminalView {}

impl TerminalView {
    pub(crate) fn open(
        target: &TerminalTarget,
        launch: TerminalLaunch,
        cx: &mut App,
    ) -> Result<Entity<Self>, String> {
        let remote = target.ssh.is_some();
        let mut command = if let Some(host) = &target.ssh {
            if launch != TerminalLaunch::Shell {
                return Err(crate::tr::workflow::TERMINAL_REQUIRES_LOCAL_FOLDER
                    .get()
                    .into());
            }
            host.command(&target.directory)?
        } else {
            let path = process::executable_path();
            let mut command = match launch {
                TerminalLaunch::Shell => process::terminal_shell(),
                TerminalLaunch::Codex => CommandBuilder::new(
                    unix::find_executable(&path, "codex")
                        .ok_or(crate::tr::common::CODEX_NOT_FOUND.get())?,
                ),
                TerminalLaunch::Claude => CommandBuilder::new(
                    unix::find_executable(&path, "claude")
                        .ok_or(crate::tr::terminal::CLAUDE_CLI_MISSING.get())?,
                ),
            };
            command.cwd(&target.directory);
            command.env("PATH", path);
            command
        };
        command.env("TERM", "xterm-256color");
        command.env("COLORTERM", "truecolor");
        command.env("TERM_PROGRAM", "Rove");
        command.env("TERM_PROGRAM_VERSION", env!("CARGO_PKG_VERSION"));
        let (session, notifications) = Session::spawn(command)?;
        let initial_title = target
            .ssh
            .as_ref()
            .map_or_else(|| launch.label().to_owned(), |host| host.authority.clone());
        Ok(cx.new(move |cx| {
            let fallback_title = initial_title.clone();
            let updates = cx.spawn(async move |entity, cx| {
                while notifications.recv().await.is_ok() {
                    let updated = entity.update(cx, |view: &mut TerminalView, cx| {
                        let changes = std::mem::take(&mut *lock(&view.session.updates));
                        // Remote OSC titles must never disguise a server as a local tab.
                        if !remote && let Some(title) = changes.title {
                            view.title = if title.is_empty() {
                                fallback_title.clone()
                            } else {
                                title
                            };
                            cx.emit(TerminalEvent::TitleChanged(view.title.clone()));
                        }
                        if let Some(exit) = changes.exited {
                            view.paste_review = None;
                            view.exit = Some(exit);
                            cx.emit(TerminalEvent::Exited(exit));
                        }
                        if let Some(error) = changes.error {
                            cx.emit(TerminalEvent::Error(error));
                        }
                        cx.notify();
                    });
                    if updated.is_err() {
                        break;
                    }
                    // Coalesce bursts while output is arriving. There is no timer while idle.
                    cx.background_executor()
                        .timer(Duration::from_millis(16))
                        .await;
                }
            });
            let quit = cx.on_app_quit(|view: &mut TerminalView, _| {
                view.session.stop();
                view.exit.get_or_insert(TerminalExit::Unavailable);
                async {}
            });
            Self {
                focus_handle: cx.focus_handle(),
                title: initial_title,
                exit: None,
                session,
                remote,
                paste_review: None,
                size: TerminalSize::default(),
                bounds: None,
                cell_width: px(7.25),
                cursor_origin: point(px(0.0), px(0.0)),
                selecting: false,
                mouse_reporting: false,
                scroll_remainder: 0.0,
                preedit: String::new(),
                preedit_selection: 0..0,
                _updates: updates,
                _quit: quit,
            }
        }))
    }

    pub fn send_line(&mut self, text: &str, cx: &mut Context<Self>) {
        let mut bytes = text.as_bytes().to_vec();
        bytes.push(b'\r');
        self.send(bytes, cx);
    }

    pub fn stop(&mut self, cx: &mut Context<Self>) {
        self.paste_review = None;
        self.session.stop();
        self.exit.get_or_insert(TerminalExit::Unavailable);
        cx.notify();
    }

    pub fn resize(&mut self, rows: u16, columns: u16, _: &mut Context<Self>) {
        self.resize_grid(rows, columns);
    }

    fn resize_grid(&mut self, rows: u16, columns: u16) {
        let size = TerminalSize {
            rows: rows.clamp(1, 500),
            columns: columns.clamp(2, 1_000),
        };
        if self.size != size {
            self.size = size;
            self.session.resize(size);
        }
    }

    fn send(&mut self, bytes: Vec<u8>, cx: &mut Context<Self>) {
        if bytes.is_empty() || self.exit.is_some() || self.paste_review.is_some() {
            return;
        }
        {
            let mut term = lock(&self.session.term);
            term.selection = None;
            term.scroll_display(Scroll::Bottom);
        }
        if !self.session.write(bytes) {
            cx.emit(TerminalEvent::Error(
                crate::tr::transport_fixes::INPUT_FULL.get().into(),
            ));
        }
        cx.notify();
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let modifiers = event.keystroke.modifiers;
        let action = if cfg!(target_os = "linux")
            && modifiers.control
            && modifiers.shift
            && !modifiers.platform
            && !modifiers.alt
        {
            match event.keystroke.key.as_str() {
                "n" => Some(TerminalEvent::NewRequested),
                "w" => Some(TerminalEvent::CloseRequested),
                _ => None,
            }
        } else if cfg!(target_os = "macos")
            && modifiers.platform
            && !modifiers.control
            && !modifiers.alt
            && !modifiers.shift
        {
            match event.keystroke.key.as_str() {
                "w" => Some(TerminalEvent::CloseRequested),
                "t" => Some(TerminalEvent::NewRequested),
                _ => None,
            }
        } else if modifiers.control
            && !modifiers.platform
            && !modifiers.alt
            && event.keystroke.key == "tab"
        {
            Some(TerminalEvent::CycleRequested(if modifiers.shift {
                -1
            } else {
                1
            }))
        } else {
            None
        };
        if let Some(action) = action {
            window.prevent_default();
            cx.stop_propagation();
            cx.emit(action);
            return;
        }
        let mode = *lock(&self.session.term).mode();
        if let Some(bytes) = encode_key(&event.keystroke, mode) {
            self.preedit.clear();
            self.send(bytes, cx);
            window.prevent_default();
            cx.stop_propagation();
        }
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = lock(&self.session.term).selection_to_string() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn scroll(&mut self, direction: Scroll, cx: &mut Context<Self>) {
        lock(&self.session.term).scroll_display(direction);
        cx.notify();
    }

    fn point_at(&self, position: Point<Pixels>) -> Option<(TerminalPoint, Side)> {
        let bounds = self.bounds?;
        let column = ((position.x - bounds.left()) / self.cell_width).max(0.0);
        let row = ((position.y - bounds.top()) / px(LINE_HEIGHT)).max(0.0) as usize;
        let term = lock(&self.session.term);
        let point = TerminalPoint::new(
            Line(row.min(term.screen_lines() - 1) as i32 - term.grid().display_offset() as i32),
            Column((column as usize).min(term.columns() - 1)),
        );
        Some((
            point,
            if column.fract() >= 0.5 {
                Side::Right
            } else {
                Side::Left
            },
        ))
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_handle.focus(window);
        window.prevent_default();
        cx.stop_propagation();
        let mode = *lock(&self.session.term).mode();
        self.mouse_reporting = mode.intersects(TermMode::MOUSE_MODE) && !event.modifiers.shift;
        if self.mouse_reporting {
            self.report_mouse(event.position, 0, false, event.modifiers);
            return;
        }
        if let Some((point, side)) = self.point_at(event.position) {
            let selection_type = match event.click_count {
                2 => SelectionType::Semantic,
                3.. => SelectionType::Lines,
                _ => SelectionType::Simple,
            };
            lock(&self.session.term).selection = Some(Selection::new(selection_type, point, side));
            self.selecting = true;
            cx.notify();
        }
    }

    fn mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.mouse_reporting {
            let mode = *lock(&self.session.term).mode();
            if mode.intersects(TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION) {
                self.report_mouse(event.position, 32, false, event.modifiers);
            }
        } else if self.selecting
            && let Some((point, side)) = self.point_at(event.position)
        {
            if let Some(selection) = &mut lock(&self.session.term).selection {
                selection.update(point, side);
            }
            cx.notify();
        }
    }

    fn mouse_up(&mut self, event: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.mouse_reporting {
            self.report_mouse(event.position, 0, true, event.modifiers);
        }
        self.mouse_reporting = false;
        self.selecting = false;
        cx.notify();
    }

    fn wheel(&mut self, event: &ScrollWheelEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.scroll_remainder += event.delta.pixel_delta(px(LINE_HEIGHT)).y / px(LINE_HEIGHT);
        let lines = self.scroll_remainder.trunc() as i32;
        self.scroll_remainder -= lines as f32;
        if lines == 0 {
            return;
        }
        let mode = *lock(&self.session.term).mode();
        if mode.intersects(TermMode::MOUSE_MODE) && !event.modifiers.shift {
            for _ in 0..lines.unsigned_abs().min(30) {
                self.report_mouse(
                    event.position,
                    if lines > 0 { 64 } else { 65 },
                    false,
                    event.modifiers,
                );
            }
        } else if mode.contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL)
            && !event.modifiers.shift
        {
            let sequence = if mode.contains(TermMode::APP_CURSOR) {
                "\u{1b}O"
            } else {
                "\u{1b}["
            };
            let key = if lines > 0 { 'A' } else { 'B' };
            self.session.write(
                format!("{sequence}{key}")
                    .repeat(lines.unsigned_abs().min(30) as usize)
                    .into_bytes(),
            );
        } else {
            self.scroll(Scroll::Delta(lines), cx);
        }
        cx.stop_propagation();
    }

    fn report_mouse(
        &self,
        position: Point<Pixels>,
        button: u8,
        released: bool,
        modifiers: Modifiers,
    ) {
        let Some((point, _)) = self.point_at(position) else {
            return;
        };
        let term = lock(&self.session.term);
        let column = point.column.0 + 1;
        let row = (point.line.0 + term.grid().display_offset() as i32) as usize + 1;
        let button = button
            + u8::from(modifiers.shift) * 4
            + u8::from(modifiers.alt) * 8
            + u8::from(modifiers.control) * 16;
        let data = if term.mode().contains(TermMode::SGR_MOUSE) {
            format!(
                "\u{1b}[<{button};{column};{row}{}",
                if released { 'm' } else { 'M' }
            )
            .into_bytes()
        } else if column < 224 && row < 224 {
            vec![
                27,
                b'[',
                b'M',
                32 + if released { 3 } else { button },
                32 + column as u8,
                32 + row as u8,
            ]
        } else {
            return;
        };
        drop(term);
        self.session.write(data);
    }
}

impl Focusable for TerminalView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for TerminalView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(review) = &self.paste_review {
            return self.render_paste_review(review, cx);
        }
        div()
            .id("terminal-view")
            .size_full()
            .overflow_hidden()
            .bg(crate::theme::rgb(BACKGROUND))
            .font_family(crate::platform::MONO_FONT)
            .text_size(px(FONT_SIZE))
            .line_height(px(LINE_HEIGHT))
            .text_color(crate::theme::rgb(FOREGROUND))
            .cursor(CursorStyle::IBeam)
            .key_context("RoveTerminal")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &TerminalEnter, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
                if this.focus_handle.is_focused(window) && this.paste_review.is_none() {
                    this.preedit.clear();
                    this.send(vec![b'\r'], cx);
                }
            }))
            .on_key_down(cx.listener(Self::key_down))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(|this, _: &ScrollUp, _, cx| this.scroll(Scroll::PageUp, cx)))
            .on_action(cx.listener(|this, _: &ScrollDown, _, cx| this.scroll(Scroll::PageDown, cx)))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
            .on_mouse_move(cx.listener(Self::mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::mouse_up))
            .on_scroll_wheel(cx.listener(Self::wheel))
            .child(TerminalElement { view: cx.entity() })
            .into_any_element()
    }
}

fn encode_key(key: &Keystroke, mode: TermMode) -> Option<Vec<u8>> {
    let modifiers = key.modifiers;
    if modifiers.platform {
        return None;
    }
    let parameter = 1
        + u8::from(modifiers.shift)
        + 2 * u8::from(modifiers.alt)
        + 4 * u8::from(modifiers.control);
    let cursor = match key.key.as_str() {
        "up" => Some('A'),
        "down" => Some('B'),
        "right" => Some('C'),
        "left" => Some('D'),
        "home" => Some('H'),
        "end" => Some('F'),
        _ => None,
    };
    if let Some(code) = cursor {
        return Some(
            if parameter > 1 {
                format!("\u{1b}[1;{parameter}{code}")
            } else if mode.contains(TermMode::APP_CURSOR) {
                format!("\u{1b}O{code}")
            } else {
                format!("\u{1b}[{code}")
            }
            .into_bytes(),
        );
    }
    let function = match key.key.as_str() {
        "insert" => Some(2),
        "delete" => Some(3),
        "pageup" => Some(5),
        "pagedown" => Some(6),
        "f5" => Some(15),
        "f6" => Some(17),
        "f7" => Some(18),
        "f8" => Some(19),
        "f9" => Some(20),
        "f10" => Some(21),
        "f11" => Some(23),
        "f12" => Some(24),
        _ => None,
    };
    if let Some(code) = function {
        return Some(
            if parameter > 1 {
                format!("\u{1b}[{code};{parameter}~")
            } else {
                format!("\u{1b}[{code}~")
            }
            .into_bytes(),
        );
    }
    if matches!(key.key.as_str(), "f1" | "f2" | "f3" | "f4") {
        let code = (b'P' + key.key.as_bytes()[1] - b'1') as char;
        return Some(
            if parameter > 1 {
                format!("\u{1b}[1;{parameter}{code}")
            } else {
                format!("\u{1b}O{code}")
            }
            .into_bytes(),
        );
    }
    let mut data = match key.key.as_str() {
        "enter" => vec![b'\r'],
        "escape" => vec![27],
        "tab" if modifiers.shift => return Some(b"\x1b[Z".to_vec()),
        "tab" => vec![b'\t'],
        "backspace" => vec![127],
        "space" if modifiers.control => vec![0],
        _ if modifiers.control && key.key.len() == 1 => {
            let byte = key.key.as_bytes()[0].to_ascii_uppercase();
            match byte {
                b'@'..=b'_' => vec![byte & 31],
                b'2' => vec![0],
                b'6' => vec![30],
                b'-' => vec![31],
                b'?' => vec![127],
                _ => return None,
            }
        }
        "space" if modifiers.alt => vec![b' '],
        _ if modifiers.alt => key.key.as_bytes().to_vec(),
        _ => return None,
    };
    if modifiers.alt {
        data.insert(0, 27);
    }
    Some(data)
}

impl EntityInputHandler for TerminalView {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        actual: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let start = utf16_byte(&self.preedit, range.start);
        let end = utf16_byte(&self.preedit, range.end);
        *actual = Some(
            self.preedit[..start].encode_utf16().count()
                ..self.preedit[..end].encode_utf16().count(),
        );
        Some(self.preedit[start..end].to_owned())
    }
    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.preedit_selection.clone(),
            reversed: false,
        })
    }
    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        (!self.preedit.is_empty()).then(|| 0..self.preedit.encode_utf16().count())
    }
    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let text = std::mem::take(&mut self.preedit);
        self.preedit_selection = 0..0;
        self.send(text.into_bytes(), cx);
    }
    fn replace_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.preedit.clear();
        self.preedit_selection = 0..0;
        if text.contains(['\n', '\r', '\t']) {
            // Some platform input methods insert text directly instead of
            // dispatching the clipboard action.
            self.review_input(text, cx);
        } else {
            self.send(text.as_bytes().to_vec(), cx);
        }
    }
    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(range) = range {
            let start = utf16_byte(&self.preedit, range.start);
            let end = utf16_byte(&self.preedit, range.end);
            self.preedit.replace_range(start..end, text);
        } else {
            self.preedit = text.to_owned();
        }
        let end = self.preedit.encode_utf16().count();
        self.preedit_selection = selected.unwrap_or(end..end);
        cx.notify();
    }
    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        Some(Bounds::new(
            self.cursor_origin + point(self.cell_width * range.start as f32, px(0.0)),
            size(
                self.cell_width * (range.end.saturating_sub(range.start).max(1)) as f32,
                px(LINE_HEIGHT),
            ),
        ))
    }
    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.preedit_selection.end)
    }
}

fn utf16_byte(text: &str, offset: usize) -> usize {
    let mut units = 0;
    for (index, character) in text.char_indices() {
        if units + character.len_utf16() > offset {
            return index;
        }
        units += character.len_utf16();
    }
    text.len()
}

struct TerminalElement {
    view: Entity<TerminalView>,
}
struct TerminalPaint {
    backgrounds: Vec<PaintQuad>,
    glyphs: Vec<(ShapedLine, Point<Pixels>)>,
    cursor: Vec<PaintQuad>,
}

impl IntoElement for TerminalElement {
    type Element = Self;
    fn into_element(self) -> Self {
        self
    }
}

impl Element for TerminalElement {
    type RequestLayoutState = ();
    type PrepaintState = TerminalPaint;
    fn id(&self) -> Option<ElementId> {
        None
    }
    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }
    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.0).into();
        style.size.height = relative(1.0).into();
        (window.request_layout(style, [], cx), ())
    }
    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> TerminalPaint {
        let base_font = font(crate::platform::MONO_FONT);
        let font_id = window.text_system().resolve_font(&base_font);
        let cell_width = window
            .text_system()
            .advance(font_id, px(FONT_SIZE), 'M')
            .map(|advance| advance.width)
            .unwrap_or(px(7.25))
            .max(px(1.0));
        self.view.update(cx, |view, cx| {
            view.bounds = Some(bounds);
            view.cell_width = cell_width;
            view.resize(
                (bounds.size.height / px(LINE_HEIGHT)) as u16,
                (bounds.size.width / cell_width) as u16,
                cx,
            );
        });
        let view = self.view.read(cx);
        let focused = view.focus_handle.is_focused(window);
        let term = lock(&view.session.term);
        let content = term.renderable_content();
        let cursor = content.cursor;
        let cursor_row = cursor.point.line.0 + content.display_offset as i32;
        let cursor_origin = bounds.origin
            + point(
                cell_width * cursor.point.column.0 as f32,
                px(LINE_HEIGHT * cursor_row as f32),
            );
        let cursor_visible = cursor.shape != TerminalCursorShape::Hidden
            && cursor_row >= 0
            && cursor_row < term.screen_lines() as i32
            && view.exit.is_none();
        let base_color = crate::theme::value(BACKGROUND);
        let selection = content.selection;
        let mut painted = TerminalPaint {
            backgrounds: Vec::new(),
            glyphs: Vec::new(),
            cursor: Vec::new(),
        };
        for indexed in content.display_iter {
            let row = indexed.point.line.0 + content.display_offset as i32;
            if row < 0 || row >= term.screen_lines() as i32 {
                continue;
            }
            let cell = indexed.cell;
            let point = bounds.origin
                + gpui::point(
                    cell_width * indexed.point.column.0 as f32,
                    px(LINE_HEIGHT * row as f32),
                );
            let mut foreground = color(cell.fg, content.colors);
            let mut background = color(cell.bg, content.colors);
            if cell.flags.contains(Flags::INVERSE) {
                std::mem::swap(&mut foreground, &mut background);
            }
            if cell.flags.contains(Flags::DIM) {
                foreground = dim(foreground);
            }
            if selection.is_some_and(|selection| selection.contains(indexed.point)) {
                background = crate::theme::value(0x294451);
            }
            let on_cursor = cursor_visible && indexed.point == cursor.point;
            if on_cursor && focused && cursor.shape == TerminalCursorShape::Block {
                background = crate::theme::value(0xc3dce8);
                foreground = base_color;
            }
            if background != base_color {
                painted.backgrounds.push(fill(
                    Bounds::new(point, size(cell_width, px(LINE_HEIGHT))),
                    rgb(background),
                ));
            }
            if cell.flags.intersects(
                Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER | Flags::HIDDEN,
            ) || cell.c == ' ' && cell.zerowidth().is_none()
            {
                continue;
            }
            let mut text = cell.c.to_string();
            if let Some(combining) = cell.zerowidth() {
                text.extend(combining);
            }
            let mut cell_font = base_font.clone();
            if cell.flags.contains(Flags::BOLD) {
                cell_font.weight = FontWeight::BOLD;
            }
            if cell.flags.contains(Flags::ITALIC) {
                cell_font.style = FontStyle::Italic;
            }
            let run = TextRun {
                len: text.len(),
                font: cell_font,
                color: rgb(foreground).into(),
                background_color: None,
                underline: cell
                    .flags
                    .intersects(Flags::ALL_UNDERLINES)
                    .then_some(UnderlineStyle {
                        color: Some(rgb(foreground).into()),
                        thickness: px(1.0),
                        wavy: cell.flags.contains(Flags::UNDERCURL),
                    }),
                strikethrough: None,
            };
            let line = window
                .text_system()
                .shape_line(text.into(), px(FONT_SIZE), &[run], None);
            painted.glyphs.push((line, point));
        }
        if cursor_visible && (!focused || cursor.shape != TerminalCursorShape::Block) {
            let cursor_bounds = Bounds::new(cursor_origin, size(cell_width, px(LINE_HEIGHT)));
            match cursor.shape {
                TerminalCursorShape::Underline if focused => painted.cursor.push(fill(
                    Bounds::new(
                        cursor_origin + point(px(0.0), px(LINE_HEIGHT - 2.0)),
                        size(cell_width, px(2.0)),
                    ),
                    crate::theme::rgb(0x62b5df),
                )),
                TerminalCursorShape::Beam if focused => painted.cursor.push(fill(
                    Bounds::new(cursor_origin, size(px(2.0), px(LINE_HEIGHT))),
                    crate::theme::rgb(0x62b5df),
                )),
                _ => {
                    painted.cursor.extend([
                        fill(
                            Bounds::new(cursor_bounds.origin, size(cell_width, px(1.0))),
                            crate::theme::rgb(0x8293a1),
                        ),
                        fill(
                            Bounds::new(
                                cursor_origin + point(px(0.0), px(LINE_HEIGHT - 1.0)),
                                size(cell_width, px(1.0)),
                            ),
                            crate::theme::rgb(0x8293a1),
                        ),
                        fill(
                            Bounds::new(cursor_origin, size(px(1.0), px(LINE_HEIGHT))),
                            crate::theme::rgb(0x8293a1),
                        ),
                        fill(
                            Bounds::new(
                                cursor_origin + point(cell_width - px(1.0), px(0.0)),
                                size(px(1.0), px(LINE_HEIGHT)),
                            ),
                            crate::theme::rgb(0x8293a1),
                        ),
                    ]);
                }
            }
        }
        if !view.preedit.is_empty() {
            let run = TextRun {
                len: view.preedit.len(),
                font: base_font,
                color: crate::theme::rgb(FOREGROUND).into(),
                background_color: None,
                underline: Some(UnderlineStyle {
                    color: Some(crate::theme::rgb(0x62b5df).into()),
                    thickness: px(1.0),
                    wavy: false,
                }),
                strikethrough: None,
            };
            let line = window.text_system().shape_line(
                view.preedit.clone().into(),
                px(FONT_SIZE),
                &[run],
                None,
            );
            painted.backgrounds.push(fill(
                Bounds::new(cursor_origin, size(line.width, px(LINE_HEIGHT))),
                crate::theme::rgb(BACKGROUND),
            ));
            painted.glyphs.push((line, cursor_origin));
        }
        drop(term);
        self.view
            .update(cx, |view, _| view.cursor_origin = cursor_origin);
        painted
    }
    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        prepaint: &mut TerminalPaint,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus = self.view.read(cx).focus_handle.clone();
        window.handle_input(
            &focus,
            ElementInputHandler::new(bounds, self.view.clone()),
            cx,
        );
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            for background in prepaint.backgrounds.drain(..) {
                window.paint_quad(background);
            }
            for (line, origin) in &prepaint.glyphs {
                let _ = line.paint(*origin, px(LINE_HEIGHT), window, cx);
            }
            for cursor in prepaint.cursor.drain(..) {
                window.paint_quad(cursor);
            }
        });
    }
}

fn dim(color: u32) -> u32 {
    let red = ((color >> 16) & 255) * 2 / 3;
    let green = ((color >> 8) & 255) * 2 / 3;
    let blue = (color & 255) * 2 / 3;
    (red << 16) | (green << 8) | blue
}

#[cfg(test)]
mod tests {
    use super::{encode_key, utf16_byte};
    use alacritty_terminal::term::TermMode;
    use gpui::{Keystroke, Modifiers};

    fn key(value: &str, control: bool, alt: bool, shift: bool) -> Keystroke {
        Keystroke {
            key: value.into(),
            key_char: None,
            modifiers: Modifiers {
                control,
                alt,
                shift,
                ..Modifiers::default()
            },
        }
    }

    #[test]
    fn enter_has_exactly_one_owner_and_never_approves_a_multiline_paste() {
        use gpui::{KeyContext, Keymap};
        let mut map = Keymap::default();
        map.add_bindings([
            crate::app::file_enter_binding(),
            super::terminal_enter_binding(),
        ]);
        let enter = key("enter", false, false, false);
        for (stack, files, terminal) in [
            (vec!["Rove", "RoveFiles"], true, false),
            (vec!["Rove", "RoveFiles", "RoveTextInput"], false, false),
            (vec!["Rove", "RoveTerminal"], false, true),
            (vec!["Rove", "RoveTerminal RoveTerminalPaste"], false, false),
            (vec!["Rove", "RoveModal"], false, false),
            (vec!["RoveTransfers"], false, false),
            (vec!["Rove"], false, false),
        ] {
            let contexts: Vec<_> = stack
                .iter()
                .map(|s| KeyContext::parse(s).unwrap())
                .collect();
            let (bindings, pending) =
                map.bindings_for_input(std::slice::from_ref(&enter), &contexts);
            assert!(!pending);
            assert_eq!(bindings.len(), usize::from(files || terminal), "{stack:?}");
            if let Some(binding) = bindings.first() {
                assert_eq!(binding.action().as_any().is::<crate::app::Open>(), files);
                assert_eq!(
                    binding.action().as_any().is::<super::TerminalEnter>(),
                    terminal
                );
            }
        }
        assert_eq!(encode_key(&enter, TermMode::NONE).unwrap(), b"\r");
    }

    #[test]
    fn keys_follow_application_cursor_and_modifier_modes() {
        assert_eq!(
            encode_key(&key("up", false, false, false), TermMode::NONE).unwrap(),
            b"\x1b[A"
        );
        assert_eq!(
            encode_key(&key("up", false, false, false), TermMode::APP_CURSOR).unwrap(),
            b"\x1bOA"
        );
        assert_eq!(
            encode_key(&key("left", true, false, false), TermMode::NONE).unwrap(),
            b"\x1b[1;5D"
        );
        assert_eq!(
            encode_key(&key("c", true, false, false), TermMode::NONE).unwrap(),
            b"\x03"
        );
        assert_eq!(
            encode_key(&key("b", false, true, false), TermMode::NONE).unwrap(),
            b"\x1bb"
        );
        assert_eq!(
            encode_key(&key("tab", false, false, true), TermMode::NONE).unwrap(),
            b"\x1b[Z"
        );
        assert!(encode_key(&key("ж", false, false, false), TermMode::NONE).is_none());
    }

    #[test]
    fn composition_offsets_preserve_surrogate_pairs() {
        let text = "a😀界";
        assert_eq!(utf16_byte(text, 1), 1);
        assert_eq!(utf16_byte(text, 2), 1);
        assert_eq!(utf16_byte(text, 3), 5);
        assert_eq!(utf16_byte(text, 4), text.len());
    }
}
