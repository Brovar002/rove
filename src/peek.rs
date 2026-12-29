//! Ctrl+Q keeps keyboard ownership with the source pane. Every preview has
//! a selection token, including when a cursor returns to the same file.
mod load;
mod pdf;
#[cfg(test)]
mod tests;

use crate::{
    app::{Command, Rove},
    files::{self, FileEntry},
    icons::{Icon, file_icon},
    kit::{glyph, key},
    theme::rgb,
    tr::{self, quick_view as text},
    viewer::FileViewer,
};
use gpui::{prelude::*, *};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

const BASE: u32 = 0x101419;
const PANEL: u32 = 0x151b21;
const LINE: u32 = 0x303f4b;
const SOFT: u32 = 0x24313b;
const TEXT: u32 = 0xd6e0e8;
const MUTED: u32 = 0x8293a1;
const DETAIL: u32 = 0x9db7c7;
const ACCENT: u32 = 0x62b5df;

#[derive(Default)]
pub(crate) struct Peek {
    pub on: bool,
    owner: Option<(u64, u64, bool)>,
    selected: Option<FileEntry>,
    content: Option<Content>,
    pending: Option<Pending>,
}

// Do not queue blocking image decoders, PDF processes or archive scans on
// the shared executor. Only the newest selection waits, on the UI executor.
static HEAVY_PREVIEW: AtomicBool = AtomicBool::new(false);
struct Permit<'a>(&'a AtomicBool);
impl<'a> Permit<'a> {
    fn acquire(slot: &'a AtomicBool) -> Option<Self> {
        slot.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .ok()
            .map(|_| Self(slot))
    }
}
impl Drop for Permit<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

struct Pending {
    cancel: Arc<AtomicBool>,
    _task: Task<()>,
}
impl Drop for Pending {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

impl Peek {
    pub fn invalidate(&mut self) {
        self.pending = None;
        self.content = None;
        self.selected = None;
        self.owner = None;
    }
    fn matches(&self, owner: (u64, u64, bool), entry: Option<&FileEntry>) -> bool {
        self.owner == Some(owner) && self.selected.as_ref() == entry
    }
}

enum Content {
    File(Entity<FileViewer>, String),
    Listing(load::Listing),
    Error(String),
}

impl Content {
    fn description(&self) -> String {
        match self {
            Self::File(_, caption) => caption.clone(),
            Self::Listing(list) if list.more => tr::preview::FOLDER_TRUNCATED.get().to_owned(),
            Self::Listing(list) => text::items(&list.rows.len()),
            Self::Error(_) => String::new(),
        }
    }
}

impl Rove {
    pub fn toggle_peek(&mut self, cx: &mut Context<Self>) {
        self.peek = Peek {
            on: !self.peek.on,
            ..Default::default()
        };
        cx.notify();
    }

    pub fn update_peek(&mut self, cx: &mut Context<Self>) {
        if !self.peek.on {
            return;
        }
        let tab = self.panes[self.active].tab();
        if tab.remote.is_some() || self.quitting {
            self.peek = Peek::default();
            return;
        }
        // A full-screen viewer or editor can otherwise decode the same large
        // image twice and keep the hidden thumbnail in the GPU atlas.
        if self.viewer.is_some() || self.editor.is_some() || (self.ai_visible && self.ai_expanded) {
            self.peek.invalidate();
            return;
        }
        let hidden = self.show_hidden;
        let owner = (tab.id, tab.revision, hidden);
        let current = tab.current_entry().filter(|_| tab.error.is_none());
        if self.peek.matches(owner, current) {
            return;
        }
        self.peek.invalidate();
        self.peek.owner = Some(owner);
        self.peek.selected = current.cloned();
        let Some(entry) = current.cloned() else {
            return;
        };
        if entry.is_symlink {
            self.peek.content = Some(Content::Error(tr::preview::SYMBOLIC_LINK.get().into()));
            return;
        }
        let archive = tab.archive.as_ref().map(|view| view.index.clone());
        let hit = tab
            .results
            .as_ref()
            .and_then(|result| result.position(&entry.path))
            .map(|(_, range)| range);
        let cancel = Arc::new(AtomicBool::new(false));
        let token = cancel.clone();
        let task = cx.spawn(async move |view, cx| {
            Timer::after(Duration::from_millis(85)).await;
            let permit = if load::expensive(&entry, archive.is_some()) {
                loop {
                    if token.load(Ordering::Acquire) {
                        return;
                    }
                    if let Some(permit) = Permit::acquire(&HEAVY_PREVIEW) {
                        break Some(permit);
                    }
                    Timer::after(Duration::from_millis(16)).await;
                }
            } else {
                None
            };
            let source = entry.clone();
            let worker = token.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    let _permit = permit;
                    load::read(&source, archive.as_ref(), hidden, hit, &worker)
                })
                .await;
            let _ = view.update(cx, |this, cx| {
                if !this.peek.matches(owner, Some(&entry))
                    || token.load(Ordering::Acquire)
                    || !this
                        .peek
                        .pending
                        .as_ref()
                        .is_some_and(|job| Arc::ptr_eq(&job.cancel, &token))
                {
                    return;
                }
                this.peek.content = Some(match result {
                    Ok(load::Preview::Page(page, pdf)) => {
                        let caption = if pdf {
                            text::FIRST_PAGE.get().to_owned()
                        } else {
                            page.summary()
                        };
                        Content::File(cx.new(|cx| page.into_viewer(entry.path, cx)), caption)
                    }
                    Ok(load::Preview::Listing(list)) => Content::Listing(list),
                    Err(error) => Content::Error(error.to_string()),
                });
                cx.notify();
            });
        });
        self.peek.pending = Some(Pending {
            cancel,
            _task: task,
        });
    }

    pub fn peek_panel(&self, cx: &Context<Self>) -> AnyElement {
        let selected = self.peek.selected.as_ref();
        let note = |label: String| {
            div()
                .size_full()
                .p_4()
                .flex()
                .justify_center()
                .items_center()
                .whitespace_normal()
                .text_color(rgb(MUTED))
                .child(label)
                .into_any_element()
        };
        let body = match &self.peek.content {
            Some(Content::File(viewer, _)) => viewer.clone().into_any_element(),
            Some(Content::Error(error)) => note(error.clone()),
            Some(Content::Listing(list)) if list.rows.is_empty() => note(
                if list.packed {
                    text::EMPTY.get()
                } else {
                    tr::preview::EMPTY_FOLDER.get()
                }
                .into(),
            ),
            Some(Content::Listing(list)) => div()
                .id("peek-children")
                .size_full()
                .overflow_y_scroll()
                .bg(rgb(PANEL))
                .children(list.rows.iter().map(|item| {
                    let (icon, tint) = file_icon(item);
                    div()
                        .px_3()
                        .h(px(self.places.density.height()))
                        .flex()
                        .items_center()
                        .gap_2()
                        .hover(|row| row.bg(rgb(SOFT)))
                        .child(glyph(icon, tint))
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .truncate()
                                .text_color(rgb(if item.is_dir { ACCENT } else { TEXT }))
                                .child(item.name.clone()),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_size(px(11.))
                                .text_color(rgb(MUTED))
                                .child(if item.is_dir {
                                    "/".into()
                                } else if item.is_symlink {
                                    "↗".into()
                                } else {
                                    files::human_size(item.size)
                                }),
                        )
                }))
                .into_any_element(),
            None if selected.is_none() => note(tr::common::SELECTION_REQUIRED.get().into()),
            None => note(tr::preview::LOADING.get().into()),
        };
        let packed = matches!(&self.peek.content,Some(Content::Listing(list)) if list.packed);
        let description = self
            .peek
            .content
            .as_ref()
            .map_or_else(String::new, Content::description);
        div()
            .id("peek")
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(rgb(BASE))
            .border_1()
            .border_color(rgb(LINE))
            .child(
                div()
                    .h(px(30.))
                    .flex_none()
                    .px_2()
                    .flex()
                    .items_center()
                    .gap_2()
                    .bg(rgb(PANEL))
                    .border_b_1()
                    .border_color(rgb(LINE))
                    .child(glyph(Icon::Eye, ACCENT))
                    .child(div().text_color(rgb(ACCENT)).child(if packed {
                        text::ARCHIVE.get()
                    } else {
                        tr::preview::QUICK_VIEW.get()
                    }))
                    .child(div().flex_1())
                    .child(
                        div()
                            .id("close-peek")
                            .h(px(24.))
                            .px_1()
                            .flex()
                            .items_center()
                            .gap_2()
                            .hover(|s| s.bg(rgb(SOFT)))
                            .cursor_pointer()
                            .child(key(self
                                .places
                                .shortcuts
                                .hint(Command::SideView, hotkey!(control, "Q"))))
                            .child(glyph(Icon::Close, DETAIL))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.toggle_peek(cx);
                                this.focus.focus(window);
                            })),
                    ),
            )
            .child(
                div()
                    .h(px(32.))
                    .flex_none()
                    .px_3()
                    .flex()
                    .items_center()
                    .gap_2()
                    .border_b_1()
                    .border_color(rgb(SOFT))
                    .when_some(selected, |row, item| {
                        let (icon, tint) = file_icon(item);
                        row.child(glyph(icon, tint))
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .truncate()
                                    .text_color(rgb(TEXT))
                                    .child(item.name.clone()),
                            )
                            .when(!item.is_dir, |v| {
                                v.child(
                                    div()
                                        .flex_none()
                                        .text_size(px(11.))
                                        .text_color(rgb(DETAIL))
                                        .child(files::human_size(item.size)),
                                )
                            })
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .overflow_hidden()
                    .child(body),
            )
            .child(
                div()
                    .h(px(26.))
                    .flex_none()
                    .px_3()
                    .flex()
                    .items_center()
                    .gap_3()
                    .bg(rgb(PANEL))
                    .border_t_1()
                    .border_color(rgb(LINE))
                    .text_size(px(11.))
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .truncate()
                            .text_color(rgb(DETAIL))
                            .child(description),
                    )
                    .when(packed, |v| {
                        v.child(
                            div()
                                .text_color(rgb(ACCENT))
                                .child(text::OPEN_ARCHIVE.get()),
                        )
                    })
                    .child(
                        div()
                            .text_color(rgb(MUTED))
                            .child(tr::preview::NAVIGATION_KEYS.get()),
                    ),
            )
            .into_any_element()
    }
}

/// Keep validation and deallocation outside the measured interval.
#[cfg(test)]
pub(crate) fn benchmark_read(entry: &FileEntry) -> impl FnOnce() {
    let preview = load::read(entry, None, false, None, &AtomicBool::new(false)).unwrap();
    let kind = entry.kind;
    move || match preview {
        load::Preview::Listing(list) => {
            assert_eq!(kind, files::FileKind::Archive);
            assert!(list.more && list.packed);
            assert_eq!(list.rows.len(), 128);
        }
        load::Preview::Page(page, pdf) => {
            assert!(!pdf);
            match kind {
                files::FileKind::Image => assert!(!page.pixels().is_empty()),
                files::FileKind::Archive => panic!("expected a listing"),
                _ => assert!(!page.summary().is_empty()),
            }
        }
    }
}
