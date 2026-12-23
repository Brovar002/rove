//! Bounded, asynchronous F3 viewer. Text and hex pages keep 64 KiB of file
//! content, and image decoding has separate input, dimension and memory limits.

use crate::input::{InputEvent, TextInput};
use crate::theme::rgb;
use gpui::{prelude::*, *};
use std::fmt::Write as _;
use std::fs::{File, Metadata, OpenOptions};
use std::io::{self, Cursor, Read, Seek, SeekFrom};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use unicode_width::UnicodeWidthStr;

const PAGE_BYTES: u64 = 64 * 1024;
const MAX_IMAGE_BYTES: u64 = 32 * 1024 * 1024;
const MAX_IMAGE_PIXELS: u64 = 16 * 1024 * 1024;
const ROW_HEIGHT: f32 = 22.0;
const BASE: u32 = 0x101419;
const PANEL: u32 = 0x151b21;
const LINE: u32 = 0x303f4b;
const TEXT: u32 = 0xd6e0e8;
const MUTED: u32 = 0x8293a1;
const ACCENT: u32 = 0x62b5df;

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
    ]
);

pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("escape", CloseViewer, Some("RoveViewer")),
        KeyBinding::new("f3", CloseViewer, Some("RoveViewer")),
        KeyBinding::new("pageup", PreviousPage, Some("RoveViewer")),
        KeyBinding::new("pagedown", NextPage, Some("RoveViewer")),
        KeyBinding::new("secondary-f", FocusFind, Some("RoveViewer")),
        KeyBinding::new("secondary-g", NextMatch, Some("RoveViewer")),
        KeyBinding::new("secondary-shift-g", PreviousMatch, Some("RoveViewer")),
        KeyBinding::new("secondary-shift-h", ToggleHex, Some("RoveViewer")),
        KeyBinding::new("up", ScrollUp, Some("RoveViewer && !RoveTextInput")),
        KeyBinding::new("down", ScrollDown, Some("RoveViewer && !RoveTextInput")),
        KeyBinding::new("home", FirstLine, Some("RoveViewer && !RoveTextInput")),
        KeyBinding::new("end", LastLine, Some("RoveViewer && !RoveTextInput")),
    ]);
}

#[derive(Clone, Debug)]
pub enum ViewerEvent {
    Close,
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Auto,
    Text,
    Hex,
}

pub struct FileViewer {
    pub focus_handle: FocusHandle,
    path: PathBuf,
    pub(crate) compact: bool,
    pub(crate) display_path: Option<String>,
    mode: Mode,
    content: Option<ViewerContent>,
    error: Option<String>,
    loading: bool,
    generation: u64,
    offset: u64,
    scroll: UniformListScrollHandle,
    active_line: usize,
    search_offset: Option<u64>,
    search: Entity<TextInput>,
    search_open: bool,
    query: String,
    matches: Vec<usize>,
    current_match: Option<usize>,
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

struct Page {
    lines: Vec<String>,
    requested_line: usize,
    columns: usize,
    start: u64,
    end: u64,
    nominal_offset: u64,
    file_size: u64,
    hex: bool,
    lossy: bool,
}

struct ImagePage {
    image: Arc<RenderImage>,
    width: u32,
    height: u32,
    file_size: u64,
}

impl FileViewer {
    pub fn open(path: PathBuf, cx: &mut Context<Self>) -> Self {
        Self::open_with_offset(path, None, cx)
    }

    pub fn open_at(path: PathBuf, offset: u64, cx: &mut Context<Self>) -> Self {
        Self::open_with_offset(path, Some(offset), cx)
    }

    fn open_with_offset(path: PathBuf, search_offset: Option<u64>, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| TextInput::new(crate::tr::viewer::FIND_PLACEHOLDER.get(), cx));
        let subscription = cx.subscribe(&search, |this: &mut Self, _, event, cx| {
            match event {
                InputEvent::Changed(query) => {
                    this.query = query.clone();
                    this.rebuild_matches();
                    this.reveal_match();
                }
                InputEvent::Submitted(_) => this.find_next(1),
                InputEvent::Cancelled => this.search_open = false,
            }
            cx.notify();
        });
        let mut viewer = Self {
            focus_handle: cx.focus_handle(),
            path,
            compact: false,
            display_path: None,
            mode: if search_offset.is_some() {
                Mode::Text
            } else {
                Mode::Auto
            },
            content: None,
            error: None,
            loading: false,
            generation: 0,
            offset: 0,
            scroll: UniformListScrollHandle::new(),
            active_line: 0,
            search_offset,
            search,
            search_open: false,
            query: String::new(),
            matches: Vec::new(),
            current_match: None,
            _subscription: subscription,
        };
        viewer.load_page(search_offset.unwrap_or(0), cx);
        viewer
    }

    fn load_page(&mut self, offset: u64, cx: &mut Context<Self>) {
        self.generation += 1;
        self.loading = true;
        self.error = None;
        let generation = self.generation;
        let path = self.path.clone();
        let mode = self.mode;
        // Keep the search anchor when returning to its page without reading
        // through preceding pages or counting every line in a large file.
        let offset = self
            .search_offset
            .filter(|target| *target / PAGE_BYTES == offset / PAGE_BYTES)
            .unwrap_or(offset);
        let task = cx
            .background_executor()
            .spawn(async move { read_content(&path, offset, mode) });
        cx.spawn(async move |entity, cx| {
            let result = task.await;
            let _ = entity.update(cx, |viewer, cx| {
                if viewer.generation != generation {
                    return;
                }
                viewer.loading = false;
                match result {
                    Ok(content) => {
                        viewer.offset = match &content {
                            ViewerContent::Page(page) => page.nominal_offset,
                            ViewerContent::Image(_) => 0,
                        };
                        viewer.content = Some(content);
                        viewer.active_line = 0;
                        viewer.scroll.scroll_to_item(0, ScrollStrategy::Top);
                        viewer.rebuild_matches();
                        viewer.reveal_match();
                    }
                    Err(error) => {
                        viewer.content = None;
                        viewer.error = Some(explain_error(&error));
                        viewer.matches.clear();
                        viewer.current_match = None;
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn page(&self) -> Option<&Page> {
        match &self.content {
            Some(ViewerContent::Page(page)) => Some(page),
            _ => None,
        }
    }

    fn change_page(&mut self, direction: i64, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        let Some(page) = self.page() else {
            return;
        };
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
        self.mode = mode;
        self.load_page(self.offset, cx);
    }

    fn toggle_hex(&mut self, cx: &mut Context<Self>) {
        let mode = if self.page().is_some_and(|page| page.hex) {
            Mode::Text
        } else {
            Mode::Hex
        };
        self.set_mode(mode, cx);
    }

    fn focus_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.page().is_some() {
            self.search_open = true;
            self.search.read(cx).focus_handle.focus(window);
            cx.notify();
        }
    }

    fn rebuild_matches(&mut self) {
        let query = self.query.to_lowercase();
        self.matches = match self.page() {
            Some(page) if !query.is_empty() => page
                .lines
                .iter()
                .enumerate()
                .filter(|(_, line)| line.to_lowercase().contains(&query))
                .map(|(index, _)| index)
                .collect(),
            Some(page)
                if !self.search_open
                    && self
                        .search_offset
                        .is_some_and(|offset| (page.start..page.end).contains(&offset)) =>
            {
                vec![page.requested_line]
            }
            _ => Vec::new(),
        };
        self.current_match = (!self.matches.is_empty()).then_some(0);
    }

    fn reveal_match(&mut self) {
        if let Some(line) = self
            .current_match
            .and_then(|index| self.matches.get(index))
            .copied()
        {
            self.active_line = line;
            self.scroll.scroll_to_item(line, ScrollStrategy::Center);
        }
    }

    fn find_next(&mut self, direction: isize) {
        if !self.matches.is_empty() {
            let index = (self.current_match.unwrap_or(0) as isize + direction)
                .rem_euclid(self.matches.len() as isize) as usize;
            self.current_match = Some(index);
            self.reveal_match();
        }
    }

    fn scroll_lines(&mut self, delta: isize, cx: &mut Context<Self>) {
        if let Some(page) = self.page() {
            self.active_line = (self.active_line as isize + delta)
                .clamp(0, page.lines.len().saturating_sub(1) as isize)
                as usize;
            self.scroll
                .scroll_to_item(self.active_line, ScrollStrategy::Center);
            cx.notify();
        }
    }

    fn header(&self, cx: &Context<Self>) -> impl IntoElement {
        let hex = self.page().is_some_and(|page| page.hex);
        let is_image = matches!(self.content, Some(ViewerContent::Image(_)));
        div()
            .h(px(64.))
            .flex_none()
            .pl(px(crate::platform::TITLEBAR_INSET))
            .pr_4()
            .flex()
            .items_center()
            .gap_3()
            .border_b_1()
            .border_color(rgb(LINE))
            .bg(rgb(PANEL))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div().text_size(px(13.)).truncate().child(
                            self.path
                                .file_name()
                                .unwrap_or(self.path.as_os_str())
                                .to_string_lossy()
                                .into_owned(),
                        ),
                    )
                    .child(
                        div()
                            .text_size(px(10.))
                            .text_color(rgb(MUTED))
                            .truncate()
                            .child(
                                self.display_path
                                    .clone()
                                    .unwrap_or_else(|| self.path.to_string_lossy().into_owned()),
                            ),
                    ),
            )
            .when(is_image_path(&self.path), |header| {
                header.child(
                    toolbar_button("viewer-image", crate::tr::viewer::IMAGE.get(), is_image)
                        .on_click(cx.listener(|viewer, _, _, cx| viewer.set_mode(Mode::Auto, cx))),
                )
            })
            .child(
                toolbar_button(
                    "viewer-text",
                    crate::tr::common::TEXT.get(),
                    !hex && !is_image,
                )
                .on_click(cx.listener(|viewer, _, _, cx| viewer.set_mode(Mode::Text, cx))),
            )
            .child(
                toolbar_button("viewer-hex", crate::tr::viewer::HEX.get(), hex)
                    .on_click(cx.listener(|viewer, _, _, cx| viewer.set_mode(Mode::Hex, cx))),
            )
            .child(
                toolbar_button(
                    "viewer-find",
                    crate::tr::common::FIND_HINT.get(),
                    self.search_open,
                )
                .on_click(cx.listener(|viewer, _, window, cx| viewer.focus_find(window, cx))),
            )
            .child(
                toolbar_button("viewer-close", crate::tr::common::CLOSE_HINT.get(), false)
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(ViewerEvent::Close))),
            )
    }

    fn searchbar(&self, cx: &Context<Self>) -> impl IntoElement {
        let status = if self.query.is_empty() {
            crate::tr::viewer::FIND_LABEL.get().into()
        } else if self.matches.is_empty() {
            crate::tr::common::EMPTY_SEARCH.get().into()
        } else {
            crate::tr::viewer::CurrentLine {
                line: &(self.current_match.unwrap_or(0) + 1),
                total: &self.matches.len(),
            }
            .render()
        };
        div()
            .h(px(46.))
            .flex_none()
            .px_4()
            .flex()
            .items_center()
            .gap_2()
            .border_b_1()
            .border_color(rgb(LINE))
            .child(div().w(px(360.)).child(self.search.clone()))
            .child(
                toolbar_button("viewer-match-previous", "↑", false).on_click(cx.listener(
                    |viewer, _, _, cx| {
                        viewer.find_next(-1);
                        cx.notify();
                    },
                )),
            )
            .child(
                toolbar_button("viewer-match-next", "↓", false).on_click(cx.listener(
                    |viewer, _, _, cx| {
                        viewer.find_next(1);
                        cx.notify();
                    },
                )),
            )
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(rgb(MUTED))
                    .child(status),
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
                let width =
                    (page.columns as f32 * 7.3 + if page.hex { 32. } else { 80. }).max(860.);
                div()
                    .id("viewer-horizontal")
                    .size_full()
                    .overflow_x_scroll()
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
        let matching = self.matches.binary_search(&index).is_ok();
        let current = self.current_match.and_then(|index| self.matches.get(index)) == Some(&index);
        div()
            .id(("viewer-line", index))
            .h(px(ROW_HEIGHT))
            .w_full()
            .flex()
            .items_center()
            .when(matching, |row| {
                row.bg(rgb(if current { 0x354858 } else { 0x24333e }))
            })
            .when(!page.hex, |row| {
                row.child(
                    div()
                        .w(px(64.))
                        .flex_none()
                        .pr_3()
                        .text_right()
                        .text_color(rgb(MUTED))
                        .child((index + 1).to_string()),
                )
            })
            .child(
                div()
                    .px_3()
                    .whitespace_nowrap()
                    .child(page.lines[index].clone()),
            )
            .on_click(cx.listener(move |viewer, _, window, cx| {
                viewer.active_line = index;
                viewer.focus_handle.focus(window);
                cx.notify();
            }))
    }

    fn footer(&self, cx: &Context<Self>) -> impl IntoElement {
        let (description, previous, next) = match &self.content {
            Some(ViewerContent::Page(page)) => {
                let page_number = page.nominal_offset / PAGE_BYTES + 1;
                let pages = page.file_size.div_ceil(PAGE_BYTES).max(1);
                let encoding = if page.hex {
                    crate::tr::viewer::HEX.get()
                } else if page.lossy {
                    crate::tr::viewer::LOSSY_UTF8.get()
                } else {
                    "UTF-8"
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
                    size: &image.file_size,
                    width: &image.width,
                }
                .render(),
                false,
                false,
            ),
            None => (String::new(), false, false),
        };
        div()
            .h(px(40.))
            .flex_none()
            .px_4()
            .flex()
            .items_center()
            .gap_2()
            .border_t_1()
            .border_color(rgb(LINE))
            .bg(rgb(PANEL))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(10.))
                    .text_color(rgb(MUTED))
                    .child(description),
            )
            .child(
                toolbar_button("viewer-page-previous", "← Page Up", false)
                    .when(!previous || self.loading, |button| button.opacity(0.35))
                    .on_click(cx.listener(|viewer, _, _, cx| viewer.change_page(-1, cx))),
            )
            .child(
                toolbar_button("viewer-page-next", "Page Down →", false)
                    .when(!next || self.loading, |button| button.opacity(0.35))
                    .on_click(cx.listener(|viewer, _, _, cx| viewer.change_page(1, cx))),
            )
    }
}

impl Render for FileViewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.search_open && self.search.read(cx).focus_handle.is_focused(window) {
            self.focus_handle.focus(window);
        }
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
            .key_context("RoveViewer")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|_, _: &crate::app::Preview, _, cx| cx.emit(ViewerEvent::Close)))
            .on_action(
                cx.listener(|viewer, _: &crate::app::FocusFilter, window, cx| {
                    viewer.focus_find(window, cx)
                }),
            )
            .on_action(cx.listener(|view, _: &CloseViewer, window, cx| {
                if view.search_open {
                    view.search_open = false;
                    view.focus_handle.focus(window);
                    cx.notify();
                } else {
                    cx.emit(ViewerEvent::Close);
                }
            }))
            .on_action(cx.listener(|viewer, _: &PreviousPage, _, cx| viewer.change_page(-1, cx)))
            .on_action(cx.listener(|viewer, _: &NextPage, _, cx| viewer.change_page(1, cx)))
            .on_action(
                cx.listener(|viewer, _: &FocusFind, window, cx| viewer.focus_find(window, cx)),
            )
            .on_action(cx.listener(|viewer, _: &ToggleHex, _, cx| viewer.toggle_hex(cx)))
            .on_action(cx.listener(|viewer, _: &NextMatch, _, cx| {
                viewer.find_next(1);
                cx.notify();
            }))
            .on_action(cx.listener(|viewer, _: &PreviousMatch, _, cx| {
                viewer.find_next(-1);
                cx.notify();
            }))
            .on_action(cx.listener(|viewer, _: &ScrollUp, _, cx| viewer.scroll_lines(-1, cx)))
            .on_action(cx.listener(|viewer, _: &ScrollDown, _, cx| viewer.scroll_lines(1, cx)))
            .on_action(
                cx.listener(|viewer, _: &FirstLine, _, cx| viewer.scroll_lines(isize::MIN / 2, cx)),
            )
            .on_action(
                cx.listener(|viewer, _: &LastLine, _, cx| viewer.scroll_lines(isize::MAX / 2, cx)),
            )
            .when(!self.compact, |v| v.child(self.header(cx)))
            .when(self.search_open && self.page().is_some(), |view| {
                view.child(self.searchbar(cx))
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

fn toolbar_button(id: &'static str, label: &'static str, selected: bool) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(28.))
        .flex_none()
        .px_2()
        .flex()
        .items_center()
        .text_size(px(11.))
        .cursor_pointer()
        .border_1()
        .border_color(rgb(if selected { ACCENT } else { LINE }))
        .text_color(rgb(if selected { ACCENT } else { TEXT }))
        .hover(|style| style.bg(rgb(0x253441)))
        .child(label)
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

fn read_content(path: &Path, offset: u64, mode: Mode) -> io::Result<ViewerContent> {
    let (mut file, metadata) = open_regular(path)?;
    if mode == Mode::Auto && is_image_path(path) {
        return read_image(file, &metadata).map(ViewerContent::Image);
    }
    let mut sample = [0; 4096];
    let sample_size = file.read(&mut sample)?;
    let hex = mode == Mode::Hex || (mode == Mode::Auto && is_binary(&sample[..sample_size]));
    read_page(&mut file, metadata.len(), offset, hex).map(ViewerContent::Page)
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

fn read_page(file: &mut File, file_size: u64, offset: u64, hex: bool) -> io::Result<Page> {
    let last = file_size.saturating_sub(1) / PAGE_BYTES * PAGE_BYTES;
    let nominal_offset = (offset / PAGE_BYTES * PAGE_BYTES).min(last);
    let read_start = if hex {
        nominal_offset
    } else {
        nominal_offset.saturating_sub(3)
    };
    file.seek(SeekFrom::Start(read_start))?;
    let mut bytes = Vec::new();
    file.take(PAGE_BYTES + 6).read_to_end(&mut bytes)?;
    let mut start = (nominal_offset - read_start) as usize;
    let mut end = (start + PAGE_BYTES as usize).min(bytes.len());
    if !hex {
        start = align_utf8_boundary(&bytes, start.min(bytes.len()));
        end = align_utf8_boundary(&bytes, end);
    }
    let data = &bytes[start..end];
    let target = offset
        .saturating_sub(read_start + start as u64)
        .min(data.len() as u64) as usize;
    let requested_line = if hex {
        target / 16
    } else {
        data[..target].iter().filter(|byte| **byte == b'\n').count()
    };
    let lossy = !hex && std::str::from_utf8(data).is_err();
    let lines = if hex {
        data.chunks(16)
            .enumerate()
            .map(|(index, bytes)| {
                let mut line = format!("{:016x}  ", read_start + start as u64 + index as u64 * 16);
                for byte in bytes {
                    let _ = write!(line, "{byte:02x} ");
                }
                for _ in bytes.len()..16 {
                    line.push_str("   ");
                }
                line.push_str(" │");
                for byte in bytes {
                    line.push(if (0x20..=0x7e).contains(byte) {
                        *byte as char
                    } else {
                        '.'
                    });
                }
                line.push('│');
                line
            })
            .collect::<Vec<_>>()
    } else {
        String::from_utf8_lossy(data)
            .split('\n')
            .map(|line| line.trim_end_matches('\r').replace('\t', "    "))
            .collect::<Vec<_>>()
    };
    let columns = lines.iter().map(|line| line.width()).max().unwrap_or(0);
    Ok(Page {
        lines,
        requested_line,
        columns,
        start: read_start + start as u64,
        end: read_start + end as u64,
        nominal_offset,
        file_size,
        hex,
        lossy,
    })
}

/// Move a boundary forward only when it actually splits a valid UTF-8 scalar.
/// Neighbouring pages apply the same rule, preserving each character once.
fn align_utf8_boundary(bytes: &[u8], boundary: usize) -> usize {
    for start in boundary.saturating_sub(3)..boundary {
        let length = match bytes[start] {
            0xc2..=0xdf => 2,
            0xe0..=0xef => 3,
            0xf0..=0xf4 => 4,
            _ => continue,
        };
        let end = start + length;
        if end > boundary && end <= bytes.len() && std::str::from_utf8(&bytes[start..end]).is_ok() {
            return end;
        }
    }
    boundary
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
                "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "tif" | "tiff" | "ico"
            )
        })
}

fn read_image(file: File, metadata: &Metadata) -> io::Result<ImagePage> {
    if metadata.len() > MAX_IMAGE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            crate::tr::viewer::EXTERNAL_PREVIEW_REQUIRED.get(),
        ));
    }
    let mut bytes = Vec::new();
    file.take(MAX_IMAGE_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_IMAGE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            crate::tr::viewer::IMAGE_SIZE_LIMIT.get(),
        ));
    }
    let format = image::guess_format(&bytes).map_err(image_error)?;
    let (width, height) = image::ImageReader::with_format(Cursor::new(&bytes), format)
        .into_dimensions()
        .map_err(image_error)?;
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
    let mut reader = image::ImageReader::with_format(Cursor::new(&bytes), format);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(96 * 1024 * 1024);
    reader.limits(limits);
    let decoded = reader.decode().map_err(image_error)?;
    let mut preview = decoded.thumbnail(2048, 2048).to_rgba8();
    // GPUI's RenderImage stores BGRA pixels. Keeping only one bounded frame also
    // avoids a background animation timer for GIF and animated WebP files.
    for pixel in preview.pixels_mut() {
        pixel.0.swap(0, 2);
    }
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
mod tests {
    use super::{PAGE_BYTES, is_binary, open_regular, read_page};
    use std::fs::{self, File};
    use std::io::{self, Seek, SeekFrom, Write};
    use std::os::unix::fs::symlink;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_FIXTURE: AtomicU64 = AtomicU64::new(0);
    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let id = NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed);
            let path =
                std::env::temp_dir().join(format!("rove-viewer-{}-{id}", std::process::id()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn binary_detection_keeps_unicode_and_plain_text_readable() {
        assert!(!is_binary("Привет 🦀\n\ttext".as_bytes()));
        assert!(!is_binary(b""));
        assert!(is_binary(b"a\0b"));
        assert!(is_binary(&[1, 2, 3, 4, 5]));
        assert!(!is_binary(&[0xff, 0xfd, b'a']));
    }

    #[test]
    fn sparse_large_file_pages_preserve_split_utf8_characters() {
        let fixture = Fixture::new();
        let path = fixture.0.join("large.txt");
        let mut file = File::create(&path).unwrap();
        file.set_len(5 * 1024 * 1024 * 1024).unwrap();
        file.seek(SeekFrom::Start(PAGE_BYTES - 1)).unwrap();
        file.write_all("🦀END".as_bytes()).unwrap();
        let (mut file, metadata) = open_regular(&path).unwrap();
        let first = read_page(&mut file, metadata.len(), 0, false).unwrap();
        let second = read_page(&mut file, metadata.len(), PAGE_BYTES, false).unwrap();
        assert_eq!(first.end, PAGE_BYTES + 3);
        assert_eq!(second.start, first.end);
        assert!(first.lines.last().unwrap().ends_with('🦀'));
        assert!(second.lines[0].starts_with("END"));
        assert!(!first.lossy && !second.lossy);
        assert!(first.end - first.start <= PAGE_BYTES + 3);
        let end = read_page(&mut file, metadata.len(), metadata.len() - 1, true).unwrap();
        assert_eq!(end.end, metadata.len());
        assert_eq!(end.lines.len(), PAGE_BYTES as usize / 16);
    }

    #[test]
    fn search_offsets_reveal_the_matching_row_inside_a_later_page() {
        let fixture = Fixture::new();
        let path = fixture.0.join("search.txt");
        let mut bytes = vec![b'a'; PAGE_BYTES as usize - 1];
        bytes.extend_from_slice("🦀END\n\nРаз\r\nДва\t".as_bytes());
        let target = bytes.len() as u64;
        bytes.extend_from_slice("Три\n".as_bytes());
        fs::write(&path, bytes).unwrap();
        let (mut file, metadata) = open_regular(&path).unwrap();
        let page = read_page(&mut file, metadata.len(), target, false).unwrap();
        assert_eq!(page.nominal_offset, PAGE_BYTES);
        assert_eq!(page.requested_line, 3);
        assert_eq!(page.lines[page.requested_line], "Два    Три");
    }

    #[test]
    fn rejects_special_files_and_handles_regular_symlinks() {
        let fixture = Fixture::new();
        let file = fixture.0.join("regular.txt");
        fs::write(&file, "hello").unwrap();
        let link = fixture.0.join("link");
        symlink(&file, &link).unwrap();
        assert!(open_regular(&link).is_ok());
        assert!(open_regular(&fixture.0).is_err());
        let fifo = fixture.0.join("pipe");
        let name = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: name is NUL-terminated and belongs to this isolated fixture.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        assert_eq!(
            open_regular(&fifo).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }
}
