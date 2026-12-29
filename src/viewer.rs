//! The F3 preview keeps one page and a bounded search window in memory.
//! File I/O, image decoding and full-document matching run off the UI thread.
mod codec;
mod pages;
mod scan;
mod view;

use self::{
    codec::Codec,
    pages::{Page, Stamp, View},
    scan::{Hit, Request, Running},
};
use crate::input::{InputEvent, TextInput};
use crate::tr::viewer_extra as tr;
use gpui::{prelude::*, *};
use std::fs::{File, Metadata, OpenOptions};
use std::io::{self, Cursor, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

const PAGE_BYTES: u64 = 64 * 1024;
const MAX_IMAGE_BYTES: u64 = 32 * 1024 * 1024;
const MAX_IMAGE_PIXELS: u64 = 16 * 1024 * 1024;
const ROW_HEIGHT: f32 = 22.;
const ACCENT: u32 = 0x62b5df;
const PIXEL_WIDTH: f32 = 7.3;

actions!(
    rove_viewer,
    [
        CloseViewer,
        PreviousPage,
        NextPage,
        FocusFind,
        NextMatch,
        PreviousMatch,
        ToggleHex,
        ScrollUp,
        ScrollDown,
        FirstLine,
        LastLine,
        ChooseEncoding,
        PreviousEncoding,
        NextEncoding,
        PickEncoding,
        JumpByte,
        ToggleFollow,
        EditFromView,
        FirstPage,
        LastPage,
        SwitchView
    ]
);

pub fn init(cx: &mut App) {
    let viewer = Some("RoveViewer");
    let body = Some("RoveViewer && !RoveTextInput");
    let options = Some("RoveViewer && RoveEncoding");
    cx.bind_keys([
        KeyBinding::new("escape", CloseViewer, viewer),
        KeyBinding::new("f3", CloseViewer, viewer),
        KeyBinding::new("f4", EditFromView, viewer),
        KeyBinding::new("f7", FocusFind, viewer),
        KeyBinding::new("f8", ChooseEncoding, viewer),
        KeyBinding::new("pageup", PreviousPage, viewer),
        KeyBinding::new("pagedown", NextPage, viewer),
        KeyBinding::new("secondary-f", FocusFind, viewer),
        KeyBinding::new("secondary-g", NextMatch, viewer),
        KeyBinding::new("secondary-shift-g", PreviousMatch, viewer),
        KeyBinding::new("shift-enter", PreviousMatch, viewer),
        KeyBinding::new("secondary-shift-h", ToggleHex, viewer),
        KeyBinding::new("secondary-l", JumpByte, viewer),
        KeyBinding::new("secondary-shift-l", ToggleFollow, viewer),
        KeyBinding::new("up", ScrollUp, body),
        KeyBinding::new("down", ScrollDown, body),
        KeyBinding::new("home", FirstLine, body),
        KeyBinding::new("end", LastLine, body),
        KeyBinding::new("secondary-home", FirstPage, body),
        KeyBinding::new("secondary-end", LastPage, body),
        KeyBinding::new("left", PreviousEncoding, options),
        KeyBinding::new("right", NextEncoding, options),
        KeyBinding::new("enter", PickEncoding, options),
        KeyBinding::new("tab", SwitchView, options),
    ]);
}

#[derive(Clone, Debug)]
pub enum ViewerEvent {
    Close,
    Edit(PathBuf, u64),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Auto,
    Text,
    Hex,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Bar {
    Hidden,
    Search,
    Jump,
    Encoding(usize),
}

pub struct FileViewer {
    pub focus_handle: FocusHandle,
    path: PathBuf,
    compact: bool,
    pub(crate) display_path: Option<String>,
    pub(crate) can_edit: bool,
    mode: Mode,
    codec: Option<Codec>,
    content: Option<ViewerContent>,
    error: Option<String>,
    loading: bool,
    generation: u64,
    offset: u64,
    scroll: UniformListScrollHandle,
    horizontal: ScrollHandle,
    reveal_column: bool,
    measured_width: f32,
    active_line: usize,
    anchor: Option<u64>,
    panel_match: Option<Hit>,
    input: Entity<TextInput>,
    bar: Bar,
    query: String,
    notice: Option<String>,
    hit: Option<Hit>,
    running: Option<Running>,
    follow: bool,
    waiting: bool,
    _subscription: Subscription,
}

impl EventEmitter<ViewerEvent> for FileViewer {}
impl Focusable for FileViewer {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

enum ViewerContent {
    Page(Page),
    Image(ImagePage),
}
struct ImagePage {
    image: Arc<RenderImage>,
    width: u32,
    height: u32,
    file_size: u64,
}

/// A preloaded first page. The preview worker owns the file descriptor and
/// finishes decoding before an archive extraction or PDF thumbnail can go away.
pub(crate) struct CompactPage(ViewerContent);

impl CompactPage {
    #[cfg(test)]
    pub(crate) fn pixels(&self) -> &[u8] {
        let ViewerContent::Image(img) = &self.0 else {
            panic!()
        };
        img.image.as_bytes(0).unwrap()
    }
    #[cfg(test)]
    pub(crate) fn has_mark(&self) -> bool {
        matches!(&self.0,ViewerContent::Page(page) if !page.marks.is_empty())
    }

    pub(crate) fn read(
        path: &Path,
        mut file: File,
        meta: &Metadata,
        hit: Option<std::ops::Range<u64>>,
        cancel: &AtomicBool,
    ) -> io::Result<Self> {
        if is_image_path(path) {
            return read_image(file, meta, false, Some(cancel))
                .map(|p| Self(ViewerContent::Image(p)));
        }
        // SVG source is still useful as text. Unknown binary photo formats
        // should not flash a hexadecimal dump while browsing an image folder.
        if hit.is_none()
            && crate::files::classify(path, false) == crate::files::FileKind::Image
            && !path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("svg"))
        {
            return Err(io::Error::other(
                crate::tr::quick_view::UNSUPPORTED_IMAGE.get(),
            ));
        }
        let offset = hit.as_ref().map_or(0, |h| h.start);
        let hit = hit.filter(|h| h.start < h.end).map(|h| Hit {
            start: h.start,
            end: h.end,
            wrapped: false,
        });
        let page = read_document(&mut file, meta, offset, Mode::Auto, None, hit)?;
        Ok(Self(ViewerContent::Page(page)))
    }

    pub(crate) fn document_image(file: File) -> io::Result<Self> {
        let meta = file.metadata()?;
        read_image(file, &meta, true, None).map(|p| Self(ViewerContent::Image(p)))
    }

    pub(crate) fn summary(&self) -> String {
        match &self.0 {
            ViewerContent::Image(img) => format!("{} × {}", img.width, img.height),
            ViewerContent::Page(page) if page.hex => crate::tr::viewer::HEX.get().to_owned(),
            ViewerContent::Page(page) if page.lossy => {
                crate::tr::viewer_extra::INVALID_ENCODING.get().to_owned()
            }
            ViewerContent::Page(page) => page.codec.name().to_owned(),
        }
    }

    pub(crate) fn into_viewer(self, path: PathBuf, cx: &mut Context<FileViewer>) -> FileViewer {
        let mut viewer = FileViewer::new(path, None, None, cx);
        viewer.compact = true;
        viewer.display(self.0);
        viewer
    }
}

impl FileViewer {
    pub fn open(path: PathBuf, cx: &mut Context<Self>) -> Self {
        Self::open_with_offset(path, None, None, cx)
    }
    pub fn open_at(path: PathBuf, offset: u64, cx: &mut Context<Self>) -> Self {
        Self::open_with_offset(path, Some(offset), None, cx)
    }

    /// The panel reports a range in the original file, before BOM removal
    /// and presentation of tabs. A zero-width anchor remains a plain jump.
    pub fn open_match(path: PathBuf, range: std::ops::Range<u64>, cx: &mut Context<Self>) -> Self {
        if range.start == range.end {
            return Self::open_at(path, range.start, cx);
        }
        let hit = Hit {
            start: range.start,
            end: range.end,
            wrapped: false,
        };
        Self::open_with_offset(path, Some(hit.start), Some(hit), cx)
    }

    fn open_with_offset(
        path: PathBuf,
        anchor: Option<u64>,
        panel_match: Option<Hit>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut viewer = Self::new(path, anchor, panel_match, cx);
        viewer.load_page(anchor.unwrap_or(0), cx);
        viewer
    }

    fn new(
        path: PathBuf,
        anchor: Option<u64>,
        panel_match: Option<Hit>,
        cx: &mut Context<Self>,
    ) -> Self {
        // GPUI can keep a dropped thumbnail in the GPU atlas. Release the
        // backing texture when a preview disappears, including on Esc.
        cx.on_release(|viewer, cx| {
            if let Some(ViewerContent::Image(image)) = viewer.content.take() {
                cx.defer(move |cx| cx.drop_image(image.image, None));
            }
        })
        .detach();
        let input = cx.new(|cx| TextInput::new(crate::tr::viewer::FIND_PLACEHOLDER.get(), cx));
        let subscription = cx.subscribe(&input, |this: &mut Self, _, event, cx| {
            match event {
                InputEvent::Changed(query) if this.bar == Bar::Search => {
                    this.query = query.clone();
                    this.reset_hit();
                    this.search(false, true, cx);
                }
                InputEvent::Submitted(_) if this.bar == Bar::Search => {
                    this.search(false, false, cx)
                }
                InputEvent::Submitted(value) if this.bar == Bar::Jump => this.jump(value, cx),
                InputEvent::Cancelled => this.close_bar(),
                _ => this.notice = None,
            }
            cx.notify();
        });
        Self {
            focus_handle: cx.focus_handle(),
            path,
            compact: false,
            display_path: None,
            can_edit: false,
            mode: if anchor.is_some() {
                Mode::Text
            } else {
                Mode::Auto
            },
            codec: None,
            content: None,
            error: None,
            loading: false,
            generation: 0,
            offset: 0,
            scroll: UniformListScrollHandle::new(),
            horizontal: ScrollHandle::new(),
            reveal_column: false,
            measured_width: 0.,
            active_line: 0,
            anchor,
            panel_match,
            input,
            bar: Bar::Hidden,
            query: String::new(),
            notice: None,
            hit: None,
            running: None,
            follow: false,
            waiting: false,
            _subscription: subscription,
        }
    }

    fn page(&self) -> Option<&Page> {
        match &self.content {
            Some(ViewerContent::Page(page)) => Some(page),
            _ => None,
        }
    }

    fn reset_hit(&mut self) {
        self.running = None;
        self.hit = None;
        self.notice = None;
        if let Some(ViewerContent::Page(page)) = &mut self.content {
            page.marks.clear();
        }
    }

    fn close_bar(&mut self) {
        self.bar = Bar::Hidden;
        self.running = None;
        self.notice = None;
    }

    fn stop_follow(&mut self) {
        if self.follow {
            self.generation += 1;
            self.follow = false;
            self.waiting = false;
        }
    }

    fn display(&mut self, content: ViewerContent) {
        self.error = None;
        self.loading = false;
        self.measured_width = 0.;
        self.reveal_column = false;
        self.offset = 0;
        self.active_line = 0;
        if let ViewerContent::Page(page) = &content {
            self.offset = page.nominal_offset;
            self.active_line = if self.follow {
                page.lines.len().saturating_sub(1)
            } else {
                page.requested_line
            };
            self.reveal_column = !page.marks.is_empty();
            self.scroll.scroll_to_item(
                self.active_line,
                if self.active_line == 0 {
                    ScrollStrategy::Top
                } else {
                    ScrollStrategy::Center
                },
            );
        }
        self.horizontal.set_offset(point(px(0.), px(0.)));
        self.content = Some(content);
    }

    fn load_page(&mut self, offset: u64, cx: &mut Context<Self>) {
        self.stop_follow();
        self.reset_hit();
        self.generation += 1;
        self.loading = true;
        self.error = None;
        let generation = self.generation;
        let path = self.path.clone();
        let mode = self.mode;
        let codec = self.codec;
        let offset = self
            .anchor
            .filter(|target| *target / PAGE_BYTES == offset / PAGE_BYTES)
            .unwrap_or(offset);
        let hit = self
            .panel_match
            .filter(|h| self.anchor == Some(h.start) && offset == h.start);
        let work = cx
            .background_executor()
            .spawn(async move { read_content(&path, offset, mode, codec, hit) });
        cx.spawn(async move |entity, cx| {
            let result = work.await;
            let _ = entity.update(cx, |viewer, cx| {
                if generation != viewer.generation {
                    return;
                }
                match result {
                    Ok(content) => viewer.display(content),
                    Err(error) => {
                        viewer.loading = false;
                        viewer.content = None;
                        viewer.error = Some(explain_error(&error));
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn change_page(&mut self, direction: i64, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        let Some(page) = self.page() else { return };
        let last = page.file_size.saturating_sub(1) / PAGE_BYTES * PAGE_BYTES;
        let offset = if direction < 0 {
            self.offset.saturating_sub(PAGE_BYTES)
        } else {
            self.offset.saturating_add(PAGE_BYTES).min(last)
        };
        if offset != self.offset {
            self.load_page(offset, cx);
        }
    }

    fn set_mode(&mut self, mode: Mode, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        self.close_bar();
        self.query.clear();
        self.mode = mode;
        self.panel_match = None;
        self.load_page(self.offset, cx);
    }

    fn toggle_hex(&mut self, cx: &mut Context<Self>) {
        self.set_mode(
            if self.page().is_some_and(|p| p.hex) {
                Mode::Text
            } else {
                Mode::Hex
            },
            cx,
        )
    }

    fn input_bar(&mut self, bar: Bar, window: &mut Window, cx: &mut Context<Self>) {
        if self.page().is_none() || self.loading {
            return;
        }
        self.stop_follow();
        self.close_bar();
        self.bar = bar;
        let hex = self.page().is_some_and(|p| p.hex);
        let (prompt, value) = if bar == Bar::Jump {
            (tr::JUMP_PROMPT.get(), String::new())
        } else {
            (
                if hex {
                    tr::HEX_PROMPT.get()
                } else {
                    crate::tr::viewer::FIND_PLACEHOLDER.get()
                },
                self.query.clone(),
            )
        };
        self.input.update(cx, |input, cx| {
            input.set_placeholder(prompt, cx);
            input.set_text(value, cx);
            input.select_contents(cx);
            input.focus_handle.focus(window);
        });
        cx.notify();
    }

    fn jump(&mut self, value: &str, cx: &mut Context<Self>) {
        let Some(page) = self.page() else { return };
        if let Some(offset) = parse_offset(value, page.file_size) {
            self.panel_match = None;
            self.anchor = Some(offset);
            self.close_bar();
            self.load_page(offset, cx);
        } else {
            self.notice = Some(tr::jump_range(&page.file_size.saturating_sub(1)));
            cx.notify();
        }
    }

    fn choose_encoding(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.loading || self.page().is_none() {
            return;
        }
        if matches!(self.bar, Bar::Encoding(_)) {
            self.step_encoding(1, cx);
            return;
        }
        self.stop_follow();
        self.close_bar();
        self.bar = Bar::Encoding(
            Codec::CHOICES
                .iter()
                .position(|&c| c == self.codec)
                .unwrap_or(0),
        );
        self.focus_handle.focus(window);
        cx.notify();
    }

    fn step_encoding(&mut self, delta: isize, cx: &mut Context<Self>) {
        if let Bar::Encoding(index) = self.bar {
            self.bar = Bar::Encoding(
                (index as isize + delta).rem_euclid(Codec::CHOICES.len() as isize) as usize,
            );
            cx.notify();
        }
    }

    fn use_encoding(&mut self, idx: usize, cx: &mut Context<Self>) {
        self.codec = Codec::CHOICES[idx];
        self.set_mode(
            if self.codec.is_some() {
                Mode::Text
            } else {
                Mode::Auto
            },
            cx,
        );
    }

    fn editable(&self) -> bool {
        self.can_edit
            && !self.compact
            && self.display_path.is_none()
            && !self.loading
            && !self.waiting
            && self.page().is_some_and(|page| {
                !page.hex
                    && !page.lossy
                    && page.codec == Codec::Utf8
                    && page.file_size <= crate::editor::MAX_BYTES as u64
            })
    }

    fn edit(&mut self, cx: &mut Context<Self>) {
        if !self.editable() {
            return;
        }
        let Some(page) = self.page() else { return };
        // Wheel scrolling can move the selected row out of view. Editing
        // then starts at the top visible line rather than a stale result.
        let handle = self.scroll.0.borrow();
        let scroll = &handle.base_handle;
        let first = (-f32::from(scroll.offset().y) / ROW_HEIGHT).max(0.) as usize;
        let count = (f32::from(scroll.bounds().size.height) / ROW_HEIGHT).ceil() as usize;
        let anchor = self.hit.map(|h| h.start).or(self.anchor);
        let position = page.edit_offset(self.active_line, first, count, anchor);
        cx.emit(ViewerEvent::Edit(self.path.clone(), position));
    }

    fn search(&mut self, backwards: bool, debounce: bool, cx: &mut Context<Self>) {
        self.running = None;
        self.notice = None;
        if self.query.is_empty() || self.loading || matches!(self.bar, Bar::Jump | Bar::Encoding(_))
        {
            return;
        }
        self.stop_follow();
        self.panel_match = None;
        let Some(page) = self.page() else { return };
        let edge = if backwards { page.end } else { page.start };
        let from = self
            .hit
            .map_or(edge, |h| if backwards { h.start } else { h.end });
        let request = Request {
            query: self.query.clone(),
            codec: (!page.hex).then_some(page.codec),
            backwards,
            from,
            expected: page.stamp,
        };
        let path = self.path.clone();
        let cancel = Arc::new(scan::Cancel::default());
        let ticket = cancel.clone();
        self.running = Some(Running {
            cancel: cancel.clone(),
            total: page.file_size,
        });
        cx.spawn(async move |entity, cx| {
            loop {
                Timer::after(Duration::from_millis(130)).await;
                if ticket.stopped.load(Ordering::Relaxed)
                    || entity.update(cx, |_, cx| cx.notify()).is_err()
                {
                    break;
                }
            }
        })
        .detach();
        cx.spawn(async move |entity, cx| {
            if debounce {
                Timer::after(Duration::from_millis(140)).await;
            }
            if cancel.stopped.load(Ordering::Relaxed) {
                return;
            }
            let flag = cancel.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    let Some(hit) = request.run(&path, &flag)? else {
                        return Ok(None);
                    };
                    let (file, meta) = open_regular(&path)?;
                    let stamp = Stamp::new(&meta);
                    if stamp != request.expected {
                        return Err(io::Error::other(tr::CHANGED.get()));
                    }
                    let view = View {
                        offset: hit.start,
                        hex: request.codec.is_none(),
                        tail: false,
                        codec: request.codec.unwrap_or(Codec::Utf8),
                        hit: Some(hit),
                    };
                    let page = view.read(&file, stamp)?;
                    if Stamp::new(&file.metadata()?) != stamp {
                        return Err(io::Error::other(tr::CHANGED.get()));
                    }
                    Ok(Some((hit, page)))
                })
                .await;
            let _ = entity.update(cx, |viewer, cx| {
                if cancel.stopped.load(Ordering::Relaxed) {
                    return;
                }
                viewer.running = None;
                match result {
                    Ok(Some((hit, page))) => {
                        viewer.anchor = Some(hit.start);
                        viewer.hit = Some(hit);
                        viewer.display(ViewerContent::Page(page));
                    }
                    Ok(None) => viewer.notice = Some(crate::tr::common::EMPTY_SEARCH.get().into()),
                    Err(error) => viewer.notice = Some(explain_error(&error)),
                }
                if viewer.notice.is_some() && viewer.bar == Bar::Hidden {
                    viewer.bar = Bar::Search;
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn can_follow(&self) -> bool {
        !self.compact && self.display_path.is_none() && self.page().is_some_and(|p| !p.hex)
    }

    fn toggle_follow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.follow {
            self.stop_follow();
            cx.notify();
            return;
        }
        if self.loading || !self.can_follow() {
            return;
        }
        self.close_bar();
        self.reset_hit();
        self.anchor = None;
        self.follow = true;
        self.generation += 1;
        self.focus_handle.focus(window);
        let generation = self.generation;
        let path = self.path.clone();
        let codec = self.codec;
        cx.spawn(async move |entity, cx| {
            let mut last = None;
            loop {
                if !entity
                    .update(cx, |viewer, _| {
                        viewer.follow && viewer.generation == generation
                    })
                    .unwrap_or(false)
                {
                    break;
                }
                let source = path.clone();
                let result = cx
                    .background_executor()
                    .spawn(async move { read_tail(&source, codec, last) })
                    .await;
                if !entity
                    .update(cx, |viewer, cx| {
                        if !viewer.follow || viewer.generation != generation {
                            return false;
                        }
                        match result {
                            Ok(Some(page)) => {
                                last = Some(page.stamp);
                                viewer.waiting = false;
                                viewer.display(ViewerContent::Page(page));
                                cx.notify();
                            }
                            Ok(None) => {}
                            Err(_) => {
                                last = None;
                                if !viewer.waiting {
                                    viewer.waiting = true;
                                    cx.notify();
                                }
                            }
                        }
                        true
                    })
                    .unwrap_or(false)
                {
                    break;
                }
                Timer::after(Duration::from_millis(650)).await;
            }
        })
        .detach();
        cx.notify();
    }

    fn scroll_lines(&mut self, delta: isize, cx: &mut Context<Self>) {
        self.stop_follow();
        if let Bar::Encoding(_) = self.bar {
            self.step_encoding(delta.signum(), cx);
        } else if let Some(page) = self.page() {
            self.active_line = (self.active_line as isize + delta)
                .clamp(0, page.lines.len().saturating_sub(1) as isize)
                as usize;
            self.anchor = None;
            self.reset_hit();
            self.scroll
                .scroll_to_item(self.active_line, ScrollStrategy::Center);
            cx.notify();
        }
    }
}

fn parse_offset(input: &str, length: u64) -> Option<u64> {
    let s = input.trim();
    let offset = if let Some(digits) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u64::from_str_radix(digits, 16).ok()?
    } else {
        s.parse::<u64>().ok()?
    };
    (offset <= length.saturating_sub(1)).then_some(offset)
}

fn read_tail(path: &Path, chosen: Option<Codec>, last: Option<Stamp>) -> io::Result<Option<Page>> {
    // Reopen by name so a rotated or truncated log replaces its stale tail.
    let (mut file, meta) = open_regular(path)?;
    let stamp = Stamp::new(&meta);
    if Some(stamp) == last {
        return Ok(None);
    }
    let mut prefix = [0; 3];
    let len = file.read(&mut prefix)?;
    let codec = chosen.unwrap_or_else(|| Codec::detect(&prefix[..len]));
    let view = View {
        offset: stamp.len.saturating_sub(1),
        hex: false,
        tail: true,
        codec,
        hit: None,
    };
    view.read(&file, stamp).map(Some)
}

fn read_content(
    path: &Path,
    offset: u64,
    mode: Mode,
    chosen: Option<Codec>,
    hit: Option<Hit>,
) -> io::Result<ViewerContent> {
    let (mut file, meta) = open_regular(path)?;
    if mode == Mode::Auto && is_image_path(path) {
        return read_image(file, &meta, false, None).map(ViewerContent::Image);
    }
    let page = read_document(&mut file, &meta, offset, mode, chosen, hit)?;
    if hit.is_some()
        && (Stamp::new(&file.metadata()?) != page.stamp
            || Stamp::new(&std::fs::metadata(path)?) != page.stamp)
    {
        return Err(io::Error::other(tr::CHANGED.get()));
    }
    Ok(ViewerContent::Page(page))
}

fn read_document(
    file: &mut File,
    meta: &Metadata,
    offset: u64,
    mode: Mode,
    chosen: Option<Codec>,
    hit: Option<Hit>,
) -> io::Result<Page> {
    let mut sample = [0; 4096];
    let count = file.read(&mut sample)?;
    let sample = &sample[..count];
    let codec = chosen.unwrap_or_else(|| Codec::detect(sample));
    let hex = mode == Mode::Hex
        || (mode == Mode::Auto && chosen.is_none() && codec == Codec::Utf8 && is_binary(sample));
    View {
        offset,
        hex,
        tail: false,
        codec,
        hit,
    }
    .read(file, Stamp::new(meta))
}

#[cfg(test)]
fn read_page(file: &mut File, size: u64, offset: u64, hex: bool) -> io::Result<Page> {
    let stamp = Stamp::new(&file.metadata()?);
    assert_eq!(size, stamp.len);
    View {
        offset,
        hex,
        tail: false,
        codec: Codec::Utf8,
        hit: None,
    }
    .read(file, stamp)
}

fn open_regular(path: &Path) -> io::Result<(File, Metadata)> {
    // O_NONBLOCK prevents a pathname replaced by a FIFO from hanging at open.
    // Inspect the opened descriptor, so a symlink race cannot bypass this check.
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            crate::tr::viewer::UNSUPPORTED_FILE_TYPE.get(),
        ));
    }
    Ok((file, metadata))
}

fn is_binary(bytes: &[u8]) -> bool {
    if bytes.contains(&0) {
        return true;
    }
    let controls = bytes
        .iter()
        .filter(|&&byte| byte < 0x20 && !matches!(byte, b'\n' | b'\r' | b'\t' | 0x0c | 0x08))
        .count();
    controls > bytes.len() / 100
}

fn is_image_path(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            matches!(
                extension.to_ascii_lowercase().as_str(),
                "png"
                    | "jpg"
                    | "jpeg"
                    | "jfif"
                    | "jpe"
                    | "gif"
                    | "webp"
                    | "bmp"
                    | "tif"
                    | "tiff"
                    | "ico"
            )
        })
}

fn read_image(
    file: File,
    metadata: &Metadata,
    paper: bool,
    cancel: Option<&AtomicBool>,
) -> io::Result<ImagePage> {
    let check = || -> io::Result<()> {
        if cancel.is_some_and(|token| token.load(Ordering::Acquire)) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        Ok(())
    };
    check()?;
    if metadata.len() > MAX_IMAGE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            crate::tr::viewer::EXTERNAL_PREVIEW_REQUIRED.get(),
        ));
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    let mut input = file.take(MAX_IMAGE_BYTES + 1);
    let mut chunk = [0; 64 * 1024];
    loop {
        check()?;
        let n = input.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..n]);
    }
    if bytes.len() as u64 > MAX_IMAGE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            crate::tr::viewer::IMAGE_SIZE_LIMIT.get(),
        ));
    }
    let format = image::guess_format(&bytes).map_err(image_error)?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(96 * 1024 * 1024);
    let (mut width, mut height, orientation) = {
        use image::ImageDecoder as _;
        let mut header = image::ImageReader::with_format(Cursor::new(&bytes), format);
        header.limits(limits.clone());
        let mut decoder = header.into_decoder().map_err(image_error)?;
        let (width, height) = decoder.dimensions();
        if width == 0
            || height == 0
            || width > 8192
            || height > 8192
            || u64::from(width) * u64::from(height) > MAX_IMAGE_PIXELS
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                crate::tr::viewer::IMAGE_DIMENSION_LIMIT.get(),
            ));
        }
        // A corrupt metadata block should not hide a decodable photograph.
        (width, height, decoder.orientation().ok())
    };
    let mut reader = image::ImageReader::with_format(Cursor::new(&bytes), format);
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    reader.limits(limits);
    check()?;
    let decoded = reader.decode().map_err(image_error)?;
    check()?;
    // Rotate only the bounded thumbnail, and never enlarge small images.
    let mut preview = if width.max(height) > 2048 {
        decoded.thumbnail(2048, 2048)
    } else {
        decoded
    };
    check()?;
    if let Some(orientation) = orientation {
        if orientation.to_exif() >= 5 {
            std::mem::swap(&mut width, &mut height);
        }
        preview.apply_orientation(orientation);
    }
    let mut preview = preview.into_rgba8();
    // GPUI's RenderImage stores BGRA pixels. Keeping only one bounded frame also
    // avoids a background animation timer for GIF and animated WebP files.
    for pixel in preview.pixels_mut() {
        if paper && pixel.0[3] != 255 {
            // Some PDF renderers leave the paper transparent.
            let alpha = u32::from(pixel.0[3]);
            for channel in &mut pixel.0[..3] {
                *channel = ((u32::from(*channel) * alpha + 255 * (255 - alpha) + 127) / 255) as u8;
            }
            pixel.0[3] = 255;
        }
        pixel.0.swap(0, 2);
    }
    check()?;
    let image = Arc::new(RenderImage::new(vec![image::Frame::new(preview)]));
    Ok(ImagePage {
        image,
        width,
        height,
        file_size: metadata.len(),
    })
}

fn image_error(error: image::ImageError) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        crate::tr::viewer::image_decode_failed(&error),
    )
}

fn explain_error(error: &io::Error) -> String {
    match error.kind() {
        io::ErrorKind::PermissionDenied => crate::tr::viewer::ACCESS_DENIED.get().into(),
        io::ErrorKind::NotFound => crate::tr::viewer::MISSING_FILE_OR_TARGET.get().into(),
        _ => error.to_string(),
    }
}

#[cfg(test)]
mod tests;
