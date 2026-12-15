//! Non-focusing Far-style preview. A short debounce avoids opening intermediate
//! files while the user holds an arrow key down.
use crate::app::Rove;
use crate::files::{self, FileEntry};
use crate::theme::rgb;
use crate::tr;
use crate::viewer::FileViewer;
use gpui::{prelude::*, *};
use std::path::Path;
use std::time::Duration;

#[derive(Default)]
pub(crate) struct Peek {
    pub on: bool,
    selected: Option<FileEntry>,
    content: Option<Content>,
    pending: Option<Task<()>>,
}
impl Peek {
    pub fn invalidate(&mut self) {
        self.pending = None;
        self.content = None;
        self.selected = None;
    }
}
enum Content {
    File(Entity<FileViewer>),
    Folder(Vec<(String, bool)>, bool),
    Error(String),
}
fn children(path: &Path, hidden: bool) -> std::io::Result<Content> {
    let mut list = Vec::new();
    let mut more = false;
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if !hidden && name.starts_with('.') {
            continue;
        }
        if list.len() == 128 {
            more = true;
            break;
        }
        list.push((name, entry.file_type()?.is_dir()));
    }
    list.sort_by_cached_key(|(name, dir)| (!dir, name.to_lowercase()));
    Ok(Content::Folder(list, more))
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
        if tab.archive.is_some() || tab.remote.is_some() || self.quitting {
            self.peek = Peek::default();
            return;
        }
        let current = tab.current_entry();
        if self.peek.selected.as_ref() == current {
            return;
        }
        self.peek.pending = None;
        self.peek.content = None;
        self.peek.selected = current.cloned();
        let Some(entry) = current.cloned() else {
            return;
        };
        if entry.is_symlink {
            self.peek.content = Some(Content::Error(tr::preview::SYMBOLIC_LINK.get().into()));
            return;
        }
        let hidden = self.show_hidden;
        self.peek.pending = Some(cx.spawn(async move |view, cx| {
            Timer::after(Duration::from_millis(65)).await;
            let info = if entry.is_dir {
                let path = entry.path.clone();
                Some(
                    cx.background_executor()
                        .spawn(async move { children(&path, hidden) })
                        .await
                        .unwrap_or_else(|e| Content::Error(e.to_string())),
                )
            } else {
                None
            };
            let _ = view.update(cx, |this, cx| {
                if this.peek.selected.as_ref() != Some(&entry) {
                    return;
                }
                this.peek.content = Some(info.unwrap_or_else(|| {
                    Content::File(cx.new(|cx| {
                        let mut viewer = FileViewer::open(entry.path, cx);
                        viewer.compact = true;
                        viewer
                    }))
                }));
                cx.notify()
            });
        }));
    }
    pub fn peek_panel(&self, cx: &Context<Self>) -> AnyElement {
        const BLUE: u32 = 0x65b3dc;
        const MUTED: u32 = 0x91a3b2;
        let selected = self.peek.selected.as_ref();
        let note = |text: String| {
            div()
                .size_full()
                .px_3()
                .flex()
                .justify_center()
                .items_center()
                .text_color(rgb(MUTED))
                .child(text)
                .into_any_element()
        };
        let body = match &self.peek.content {
            Some(Content::File(viewer)) => viewer.clone().into_any_element(),
            Some(Content::Error(e)) => note(e.clone()),
            Some(Content::Folder(items, _)) if items.is_empty() => {
                note(tr::preview::EMPTY_FOLDER.get().into())
            }
            Some(Content::Folder(items, more)) => div()
                .id("peek-children")
                .size_full()
                .overflow_y_scroll()
                .children(items.iter().map(|(name, dir)| {
                    div()
                        .px_3()
                        .h(px(24.))
                        .truncate()
                        .text_color(rgb(if *dir { 0x9dcadf } else { 0xd4e0ea }))
                        .child(if *dir {
                            format!("{name}/")
                        } else {
                            name.clone()
                        })
                }))
                .when(*more, |v| {
                    v.child(
                        div()
                            .px_3()
                            .text_color(rgb(MUTED))
                            .child(tr::preview::FOLDER_TRUNCATED.get()),
                    )
                })
                .into_any_element(),
            None if selected.is_none() => note(tr::common::SELECTION_REQUIRED.get().into()),
            None => note(tr::preview::LOADING.get().into()),
        };
        div()
            .id("peek")
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(rgb(0x101419))
            .border_1()
            .border_color(rgb(0x303f4b))
            .child(
                div()
                    .h(px(28.))
                    .flex_none()
                    .px_2()
                    .flex()
                    .items_center()
                    .justify_between()
                    .bg(rgb(0x141d25))
                    .border_b_1()
                    .border_color(rgb(0x303f4b))
                    .child(
                        div()
                            .text_color(rgb(BLUE))
                            .child(tr::preview::QUICK_VIEW.get()),
                    )
                    .child(
                        div()
                            .id("close-peek")
                            .px_1()
                            .text_size(px(11.))
                            .text_color(rgb(MUTED))
                            .hover(|s| s.text_color(rgb(0xffffff)))
                            .cursor_pointer()
                            .child("Ctrl Q  ×")
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_peek(cx))),
                    ),
            )
            .child(
                div()
                    .h(px(30.))
                    .flex_none()
                    .px_3()
                    .flex()
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(rgb(0x26323b))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .child(selected.map(|e| e.name.clone()).unwrap_or_default()),
                    )
                    .when_some(selected.filter(|e| !e.is_dir), |v, e| {
                        v.child(
                            div()
                                .flex_none()
                                .text_color(rgb(MUTED))
                                .child(files::human_size(e.size)),
                        )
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
                    .px_2()
                    .text_size(px(11.))
                    .text_color(rgb(MUTED))
                    .border_t_1()
                    .border_color(rgb(0x303f4b))
                    .child(tr::preview::NAVIGATION_KEYS.get()),
            )
            .into_any_element()
    }
}
