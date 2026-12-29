//! Native, line-oriented F4 editor for bounded UTF-8 files.
mod buffer;
pub(crate) mod file;
mod find;
mod syntax;
mod tools;
mod view;
pub(crate) use file::MAX_BYTES;

use self::buffer::{Document, Selection, byte_index};
use crate::input::{InputEvent, TextInput};
use gpui::{prelude::*, *};
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use unicode_segmentation::UnicodeSegmentation;

const ROW: f32 = 22.;
const BASE: u32 = 0x101419;
const PANEL: u32 = 0x151b21;
const TEXT: u32 = 0xd6e0e8;
const MUTED: u32 = 0x8293a1;
const ACCENT: u32 = 0x62b5df;
const LINE: u32 = 0x303f4b;
const WARM: u32 = 0xd8d6ba;

#[derive(Clone, PartialEq, Action)]
#[action(namespace=rove_editor, no_json)]
struct EditorKey(&'static str);

pub fn init(cx: &mut App) {
    for key in [
        "escape",
        "cmd-w",
        "cmd-s",
        "f2",
        "cmd-f",
        "cmd-l",
        "cmd-alt-f",
        #[cfg(target_os = "linux")]
        "ctrl-h",
        "cmd-enter",
        "shift-enter",
        "shift-tab",
        "cmd-g",
        "cmd-shift-g",
        "cmd-d",
        "cmd-z",
        "cmd-shift-z",
        "cmd-y",
        "cmd-a",
        "cmd-x",
        "cmd-c",
        "cmd-v",
        #[cfg(target_os = "macos")]
        "ctrl-cmd-space",
        "left",
        "right",
        "up",
        "down",
        "shift-left",
        "shift-right",
        "shift-up",
        "shift-down",
        "alt-left",
        "alt-right",
        "alt-shift-left",
        "alt-shift-right",
        "cmd-left",
        "cmd-right",
        "cmd-up",
        "cmd-down",
        "cmd-shift-left",
        "cmd-shift-right",
        "cmd-shift-up",
        "cmd-shift-down",
        "pageup",
        "pagedown",
        "shift-pageup",
        "shift-pagedown",
        "home",
        "end",
        "shift-home",
        "shift-end",
        "enter",
        "tab",
        "backspace",
        "delete",
        "alt-backspace",
        "alt-delete",
        "cmd-backspace",
        "cmd-delete",
    ] {
        let context = match key {
            "cmd-w" | "cmd-s" | "f2" | "cmd-f" | "cmd-g" | "cmd-shift-g" | "cmd-alt-f"
            | "ctrl-h" | "cmd-l" | "tab" => "RoveEditor",
            "shift-tab" | "shift-enter" => "RoveEditor && RoveTextInput",
            "cmd-enter" => "RoveEditor && EditorReplace",
            _ => "RoveEditor && !RoveTextInput",
        };
        cx.bind_keys([KeyBinding::new(
            &crate::keymap::binding(key),
            EditorKey(key),
            Some(context),
        )]);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum EditorEvent {
    Close,
    Saved,
    Quit,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tool {
    Closed,
    Find,
    Replace,
    GoTo,
}

enum Position {
    Line(usize),
    Byte(u64),
}

struct ArchiveEdit {
    archive: crate::archive::Archive,
    member: PathBuf,
    _temp: crate::archive::Extraction,
}

pub struct FileEditor {
    zip: Option<ArchiveEdit>,
    zip_update: Option<crate::archive::transaction::Update>,
    pub focus_handle: FocusHandle,
    path: PathBuf,
    remote_uri: Option<String>,
    doc: Document,
    snapshot: Option<file::Snapshot>,
    loading: bool,
    saving: bool,
    error: Option<String>,
    just_saved: bool,
    confirm: Option<EditorEvent>,
    after_save: Option<EditorEvent>,
    top: usize,
    scroll_x: Pixels,
    wheel_offset: f32,
    viewport_rows: usize,
    layout: Option<view::Layout>,
    dragging: bool,
    follow: bool,
    find: Entity<TextInput>,
    replacement: Entity<TextInput>,
    location: Entity<TextInput>,
    _subscriptions: Vec<Subscription>,
    tool: Tool,
    tool_error: Option<&'static str>,
    restore_focus: bool,
    query: String,
    matches: Option<find::Matches>,
    sensitive: bool,
    replaced: Option<usize>,
    invalid_location: bool,
}
impl EventEmitter<EditorEvent> for FileEditor {}
impl Focusable for FileEditor {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl FileEditor {
    pub(crate) fn saved_document(&self) -> Option<(PathBuf, Arc<str>, bool)> {
        if self.remote_uri.is_some() || self.zip.is_some() {
            return None;
        }
        self.snapshot
            .as_ref()
            .map(|saved| (self.path.clone(), saved.text.clone(), saved.bom))
    }

    pub(crate) fn backup_notice(&self) -> Option<String> {
        let path = self.snapshot.as_ref()?.backup()?;
        Some(crate::tr::remote_edit::saved(&path.display()))
    }

    pub(crate) fn archive(
        index: crate::archive::Archive,
        member: PathBuf,
        temp: crate::archive::Extraction,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut editor = Self::new(temp.paths[0].clone(), cx);
        editor.zip = Some(ArchiveEdit {
            archive: index,
            member,
            _temp: temp,
        });
        editor
    }

    pub(crate) fn take_zip_update(&mut self) -> Option<crate::archive::transaction::Update> {
        self.zip_update.take()
    }

    pub fn new(path: PathBuf, cx: &mut Context<Self>) -> Self {
        Self::at(path, 1, cx)
    }
    pub fn at(path: PathBuf, line: usize, cx: &mut Context<Self>) -> Self {
        Self::open(path, Position::Line(line), None, cx)
    }
    pub fn at_byte(path: PathBuf, offset: u64, cx: &mut Context<Self>) -> Self {
        Self::open(path, Position::Byte(offset), None, cx)
    }
    pub(crate) fn remote(
        path: PathBuf,
        session: crate::sftp::Sftp,
        uri: String,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::open(path, Position::Line(1), Some((session, uri)), cx)
    }
    fn open(
        path: PathBuf,
        position: Position,
        remote: Option<(crate::sftp::Sftp, String)>,
        cx: &mut Context<Self>,
    ) -> Self {
        let (session, remote_uri) = remote.unzip();
        let find = cx.new(|cx| TextInput::new(crate::tr::editor::FIND_IN_TEXT.get(), cx));
        let replacement =
            cx.new(|cx| TextInput::new(crate::tr::editor_extra::REPLACE_WITH.get(), cx));
        let location = cx.new(|cx| TextInput::new(crate::tr::editor_extra::LOCATION.get(), cx));
        let subscriptions = vec![
            cx.subscribe(&find, |this: &mut Self, _, event, cx| {
                match event {
                    InputEvent::Changed(query) => {
                        this.query = query.clone();
                        this.matches = None;
                        this.find_match(false, true);
                    }
                    InputEvent::Submitted(_) => this.find_match(false, false),
                    InputEvent::Cancelled => this.hide_find(),
                }
                cx.notify();
            }),
            cx.subscribe(&replacement, |this: &mut Self, _, event, cx| {
                match event {
                    InputEvent::Submitted(value) => this.replace_matches(value, false),
                    InputEvent::Cancelled => this.hide_find(),
                    InputEvent::Changed(_) => {
                        this.replaced = None;
                        this.tool_error = None;
                    }
                }
                cx.notify();
            }),
            cx.subscribe(&location, |this: &mut Self, _, event, cx| {
                match event {
                    InputEvent::Submitted(value) => this.go_to(value),
                    InputEvent::Cancelled => this.hide_find(),
                    InputEvent::Changed(_) => this.invalid_location = false,
                }
                cx.notify();
            }),
        ];
        let file_path = path.clone();
        let task = cx.background_executor().spawn(async move {
            let snapshot = match session {
                Some(client) => file::load_remote(client, &file_path),
                None => file::load(&file_path),
            }
            .map_err(|error| error.to_string())?;
            let line = match position {
                Position::Line(n) => n,
                Position::Byte(_) => 1,
            };
            let mut document = Document::open(&snapshot.text, line).map_err(str::to_owned)?;
            if let Position::Byte(offset) = position {
                document.sel = Selection::at(document.file_position(offset, snapshot.bom));
            }
            document.syntax = syntax::Highlighter::new(&file_path);
            // Prime the parser on the same worker as the file read if a
            // search result opens deep inside a multiline comment/string.
            document
                .syntax
                .with_spans(&document, document.row(), |_| {});

            Ok::<_, String>((snapshot, document))
        });
        cx.spawn(async move |entity, cx| {
            let loaded = task.await;
            let _ = entity.update(cx, |this, cx| {
                this.loading = false;
                match loaded {
                    Ok((snapshot, doc)) => {
                        this.snapshot = Some(snapshot);
                        this.top = doc.row().saturating_sub(4);
                        this.doc = doc;
                    }
                    Err(error) => this.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
        Self {
            focus_handle: cx.focus_handle(),
            path,
            remote_uri,
            zip: None,
            zip_update: None,
            doc: Document::open("", 1).unwrap(),
            snapshot: None,
            loading: true,
            saving: false,
            error: None,
            just_saved: false,
            confirm: None,
            after_save: None,
            top: 0,
            scroll_x: px(0.),
            wheel_offset: 0.,
            viewport_rows: 20,
            layout: None,
            dragging: false,
            follow: true,
            find,
            replacement,
            location,
            _subscriptions: subscriptions,
            tool: Tool::Closed,
            restore_focus: false,
            query: String::new(),
            matches: None,
            sensitive: true,
            replaced: None,
            tool_error: None,
            invalid_location: false,
        }
    }
    fn editable(&self) -> bool {
        self.snapshot.is_some() && self.confirm.is_none() && !self.saving
    }
    fn dirty(&self) -> bool {
        self.snapshot
            .as_ref()
            .is_some_and(|s| s.text.as_ref() != self.doc.text)
    }
    pub fn request_close(&mut self, quit: bool, cx: &mut Context<Self>) {
        let action = if quit {
            EditorEvent::Quit
        } else {
            EditorEvent::Close
        };
        if self.saving {
            self.after_save = Some(action);
        } else if self.dirty() {
            self.hide_find();
            self.confirm = Some(action);
        } else {
            cx.emit(action);
        }
        cx.notify();
    }
    fn save(&mut self, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        let Some(snapshot) = self.snapshot.clone() else {
            return;
        };
        if !self.dirty() {
            if let Some(action) = self.confirm.take() {
                cx.emit(action);
            }
            return;
        }
        let text: Arc<str> = self.doc.text.as_str().into();
        let path = self.path.clone();
        self.saving = true;
        self.error = None;
        self.after_save = self.confirm.take();
        self.doc.marked = None;
        let zip = self
            .zip
            .as_ref()
            .map(|z| (z.archive.clone(), z.member.clone()));
        let task = cx.background_executor().spawn(async move {
            if let Some((archive, path)) = zip {
                let (next, bytes) = snapshot.with_text(text)?;
                let change = crate::archive::rewrite::Change::Edit { path, bytes };
                let update = crate::archive::transaction::apply(
                    &archive,
                    &change,
                    None,
                    &std::sync::atomic::AtomicBool::new(false),
                )?;
                Ok::<_, std::io::Error>((next, Some(update)))
            } else {
                file::save(&path, &snapshot, text).map(|next| (next, None))
            }
        });
        cx.spawn(async move |entity, cx| {
            let result = task.await;
            let _ = entity.update(cx, |this, cx| {
                this.saving = false;
                let after = this.after_save.take();
                match result {
                    Ok((snapshot, update)) => {
                        if let (Some(zip), Some(result)) = (&mut this.zip, update) {
                            if let Some(path) = result.archive.resolve_member(&zip.member) {
                                zip.member = path.to_owned();
                            }
                            zip.archive = result.archive.clone();
                            this.zip_update = Some(result);
                        }
                        this.snapshot = Some(snapshot);
                        this.just_saved = true;
                        cx.emit(EditorEvent::Saved);
                        if let Some(action) = after {
                            cx.emit(action);
                        }
                    }
                    Err(error) => this.error = Some(error.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
    fn discard(&mut self, cx: &mut Context<Self>) {
        if let Some(action) = self.confirm.take() {
            cx.emit(action);
        }
    }
    fn splice(
        &mut self,
        range: Range<usize>,
        text: &str,
        marked: bool,
        selection: Option<Range<usize>>,
        cx: &mut Context<Self>,
    ) {
        if !self.editable() {
            return;
        }
        let inserted = self.doc.normalize(text);
        let start = range.start;
        let end = start + inserted.len();
        let new_selection = selection.map_or_else(
            || Selection::at(end),
            |sel| Selection {
                anchor: start + byte_index(&inserted, sel.start),
                caret: start + byte_index(&inserted, sel.end),
            },
        );
        match self.doc.replace(range, inserted, new_selection) {
            Ok(()) => {
                self.changed();
                self.doc.marked = (marked && start < end).then_some(start..end);
                self.follow = true;
                self.just_saved = false;
                self.error = None;
            }
            Err(error) => self.error = Some(error.into()),
        }
        cx.notify();
    }
    fn insert(&mut self, text: &str, cx: &mut Context<Self>) {
        let range = self
            .doc
            .marked
            .clone()
            .unwrap_or_else(|| self.doc.sel.range());
        self.splice(range, text, false, None, cx);
    }
    fn key(&mut self, key: &EditorKey, window: &mut Window, cx: &mut Context<Self>) {
        let key = key.0;
        if self.confirm.is_some() {
            match key {
                "enter" | "cmd-s" | "f2" => self.save(cx),
                "cmd-d" => self.discard(cx),
                "escape" | "cmd-w" => {
                    self.confirm = None;
                    cx.notify();
                }
                _ => {}
            }
            return;
        }
        if key == "escape" && self.tool != Tool::Closed {
            self.hide_find();
            cx.notify();
            return;
        }
        if matches!(key, "escape" | "cmd-w") {
            self.request_close(false, cx);
            return;
        }
        if !self.editable() {
            return;
        }
        let shift = key.contains("shift-");
        let primary_word = cfg!(target_os = "linux")
            && key.starts_with("cmd-")
            && matches!(
                key.rsplit('-').next(),
                Some("left" | "right" | "backspace" | "delete")
            );
        let word = primary_word || key.starts_with("alt-");
        let cmd = key.starts_with("cmd-") && !primary_word;
        let selected = self.doc.sel.range();
        let line = self.doc.line(self.doc.row());
        self.follow = true;
        match key {
            "cmd-s" | "f2" => self.save(cx),
            "cmd-l" => self.open_location(window, cx),
            "cmd-alt-f" | "ctrl-h" => self.open_search(Tool::Replace, window, cx),
            "cmd-f" => self.open_find(window, cx),
            "cmd-enter" if self.tool == Tool::Replace => {
                let value = self.replacement.read(cx).text();
                self.replace_matches(&value, true);
            }
            "tab" | "shift-tab"
                if self.tool == Tool::Replace
                    && (self.find.read(cx).focus_handle.is_focused(window)
                        || self.replacement.read(cx).focus_handle.is_focused(window)) =>
            {
                let next = if self.find.read(cx).focus_handle.is_focused(window) {
                    &self.replacement
                } else {
                    &self.find
                };
                next.update(cx, TextInput::select_contents);
                next.read(cx).focus_handle.focus(window);
            }
            "tab" if self.tool != Tool::Closed && !self.focus_handle.is_focused(window) => {
                self.hide_find()
            }
            "shift-enter" if matches!(self.tool, Tool::Find | Tool::Replace) => {
                self.find_match(true, false)
            }
            "cmd-g" | "cmd-shift-g" => {
                if self.query.is_empty() {
                    self.open_find(window, cx)
                } else {
                    self.find_match(shift, false)
                }
            }
            "cmd-z" | "cmd-shift-z" | "cmd-y" => {
                self.doc.undo(key != "cmd-z");
                self.changed();
                self.just_saved = false;
                self.error = None;
            }
            "cmd-a" => {
                self.doc.sel = Selection {
                    anchor: 0,
                    caret: self.doc.text.len(),
                };
                self.doc.goal = None;
                self.doc.marked = None;
            }
            "cmd-c" | "cmd-x" => {
                if !selected.is_empty() {
                    cx.write_to_clipboard(ClipboardItem::new_string(
                        self.doc.text[selected].to_owned(),
                    ));
                    if key == "cmd-x" {
                        self.insert("", cx);
                    }
                }
            }
            "cmd-v" => {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    self.insert(&text, cx);
                }
            }
            "ctrl-cmd-space" => window.show_character_palette(),
            "enter" => self.insert("\n", cx),
            "tab" => self.insert("\t", cx),
            "backspace" | "delete" | "alt-backspace" | "alt-delete" | "cmd-backspace"
            | "cmd-delete" => {
                let range = if selected.is_empty() {
                    let forward = key.ends_with("delete");
                    let target = if cmd {
                        if forward { line.end } else { line.start }
                    } else {
                        self.doc.adjacent(forward, word)
                    };
                    selected.start.min(target)..selected.end.max(target)
                } else {
                    selected
                };
                self.splice(range, "", false, None, cx);
            }
            _ => {
                let movement = key.rsplit('-').next().unwrap_or_default();
                if cmd || !matches!(movement, "up" | "down" | "pageup" | "pagedown") {
                    self.doc.goal = None;
                }
                let pos = match movement {
                    "left" | "right" => {
                        let next = movement == "right";
                        if cmd {
                            if next { line.end } else { line.start }
                        } else if !shift && !word && !selected.is_empty() {
                            if next { selected.end } else { selected.start }
                        } else {
                            self.doc.adjacent(next, word)
                        }
                    }
                    "up" if cmd => 0,
                    "down" if cmd => self.doc.text.len(),
                    "home" => line.start,
                    "end" => line.end,
                    "up" => self.doc.cursor_vertical(-1),
                    "down" => self.doc.cursor_vertical(1),
                    "pageup" => self
                        .doc
                        .cursor_vertical(-(self.viewport_rows.saturating_sub(1) as isize)),
                    "pagedown" => self
                        .doc
                        .cursor_vertical(self.viewport_rows.saturating_sub(1) as isize),
                    _ => return,
                };
                self.doc.move_to(pos, shift);
            }
        }
        cx.notify();
    }
    fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.editable() {
            return;
        }
        let Some(layout) = &self.layout else { return };
        let Some(index) = layout.at(event.position, &self.doc) else {
            return;
        };
        self.focus_handle.focus(window);
        self.dragging = true;
        self.doc.goal = None;
        self.doc.move_to(index, event.modifiers.shift);
        let row = self.doc.row();
        let line = self.doc.line(row);
        if event.click_count >= 3 || event.position.x < layout.left {
            self.doc.sel = Selection {
                anchor: line.start,
                caret: if row + 1 < self.doc.rows() {
                    self.doc.line(row + 1).start
                } else {
                    line.end
                },
            };
        } else if event.click_count == 2
            && let Some((start, word)) = self.doc.text[line.clone()]
                .split_word_bound_indices()
                .find(|(i, w)| line.start + i + w.len() > index)
        {
            let start = line.start + start;
            self.doc.sel = Selection {
                anchor: start,
                caret: start + word.len(),
            };
        }
        self.follow = true;
        cx.notify();
    }
    fn mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.dragging
            && self.editable()
            && let Some(index) = self
                .layout
                .as_ref()
                .and_then(|layout| layout.at(event.position, &self.doc))
        {
            self.doc.move_to(index, true);
            self.follow = true;
            cx.notify();
        }
    }
    fn wheel(&mut self, event: &ScrollWheelEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.confirm.is_some() {
            return;
        }
        let delta = event.delta.pixel_delta(px(ROW));
        self.wheel_offset -= delta.y / px(ROW);
        let offset = self.wheel_offset.trunc() as isize;
        self.wheel_offset -= offset as f32;
        self.top = self
            .top
            .saturating_add_signed(offset)
            .min(self.doc.rows().saturating_sub(self.viewport_rows));
        self.scroll_x = (self.scroll_x - delta.x).max(px(0.));
        self.follow = false;
        cx.stop_propagation();
        cx.notify();
    }
}

impl EntityInputHandler for FileEditor {
    fn text_for_range(
        &mut self,
        r: Range<usize>,
        actual: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let bytes = self.doc.bytes_for_utf16(r);
        *actual = Some(self.doc.range_utf16(bytes.clone()));
        Some(self.doc.text[bytes].to_owned())
    }
    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        self.editable().then(|| UTF16Selection {
            range: self.doc.range_utf16(self.doc.sel.range()),
            reversed: self.doc.sel.caret < self.doc.sel.anchor,
        })
    }
    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.doc
            .marked
            .clone()
            .map(|range| self.doc.range_utf16(range))
    }
    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.doc.marked = None;
        cx.notify();
    }
    fn replace_text_in_range(
        &mut self,
        r: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = r
            .map(|r| self.doc.bytes_for_utf16(r))
            .or(self.doc.marked.clone())
            .unwrap_or_else(|| self.doc.sel.range());
        self.splice(range, text, false, None, cx);
    }
    fn replace_and_mark_text_in_range(
        &mut self,
        r: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = r
            .map(|r| self.doc.bytes_for_utf16(r))
            .or(self.doc.marked.clone())
            .unwrap_or_else(|| self.doc.sel.range());
        self.splice(range, text, true, selected, cx);
    }
    fn bounds_for_range(
        &mut self,
        r: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        self.layout
            .as_ref()?
            .bounds(&self.doc, self.doc.bytes_for_utf16(r))
    }
    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        let idx = self.layout.as_ref()?.at(point, &self.doc)?;
        Some(self.doc.text[..idx].encode_utf16().count())
    }
}
