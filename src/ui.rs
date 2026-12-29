mod chrome;
mod labels;
mod results;
pub(crate) use labels::RowLabels;
pub(crate) mod file_menu;
pub(crate) mod navigation;
use crate::app::*;
use crate::files;
use crate::icons::{Icon, icon};
use crate::theme::rgb;
use gpui::{prelude::*, *};
use std::path::Path;

const BASE: u32 = 0x101419;
const PANEL: u32 = 0x151b21;
const LINE: u32 = 0x303f4b;
const SOFT_LINE: u32 = 0x24313b;
const TEXT: u32 = 0xd6e0e8;
const MUTED: u32 = 0x8293a1;
const DIRECTORY: u32 = 0x9db7c7;
const ACCENT: u32 = 0x62b5df;
const FOCUS_BORDER: u32 = 0x1793d1;
const MARKED: u32 = 0xd8d6ba;
const CURSOR: u32 = 0xc3dce8;
const CURSOR_TEXT: u32 = 0x14212a;
const TITLE: f32 = 44.;
const EXT_WIDTH: f32 = 58.0;
const SIZE_WIDTH: f32 = 82.;
const DATE_WIDTH: f32 = 122.;

struct NameHint(SharedString);
impl Render for NameHint {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .max_w(px(560.))
            .px_2()
            .py_1()
            .rounded(px(4.))
            .border_1()
            .border_color(rgb(LINE))
            .bg(rgb(0x1d2831))
            .font_family(crate::platform::MONO_FONT)
            .text_size(px(12.))
            .text_color(rgb(TEXT))
            .whitespace_normal()
            .child(self.0.clone())
    }
}
struct Hint(&'static str);
impl Render for Hint {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .border_1()
            .border_color(rgb(LINE))
            .bg(rgb(0x1d2831))
            .font_family(crate::platform::MONO_FONT)
            .text_size(px(11.0))
            .text_color(rgb(TEXT))
            .child(self.0)
    }
}

fn button(id: impl Into<ElementId>, glyph: Icon, hint: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .size(px(26.0))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .rounded(px(2.))
        .hover(|style| style.bg(rgb(0x253441)))
        .tooltip(move |_, cx| cx.new(|_| Hint(hint)).into())
        .child(icon(glyph, rgb(MUTED).into()))
}

fn detail_cell(width: f32, text: impl Into<SharedString>, color: u32) -> Div {
    let text: SharedString = text.into();
    div()
        .w(px(width))
        .flex_none()
        .h_full()
        .px_2()
        .flex()
        .items_center()
        .justify_end()
        .text_size(px(11.5))
        .text_color(rgb(color))
        .overflow_hidden()
        .child(div().w_full().text_right().truncate().child(text))
}

fn split_path_label(path: &Path, active: bool) -> Div {
    // The tab names the server. Keep the final slash with the folder so that
    // clipping a long prefix cannot join two names into a different path.
    let mut parent = crate::workflow_ui::clean(path);
    let folder = parent.split_off(parent.rfind('/').unwrap_or(0));
    div()
        .min_w_0()
        .flex()
        .items_center()
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_color(rgb(MUTED))
                .child(parent),
        )
        .child(
            div()
                .max_w(px(190.0))
                .flex_none()
                .truncate()
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(if active { ACCENT } else { DIRECTORY }))
                .child(folder),
        )
}

impl Rove {
    fn tabs(&self, pane: usize, cx: &Context<Self>) -> impl IntoElement {
        let state = &self.panes[pane];
        let active = self.active == pane;
        div()
            .h(px(29.))
            .flex_none()
            .flex()
            .items_center()
            .bg(rgb(BASE))
            .border_b_1()
            .border_color(rgb(SOFT_LINE))
            .child(
                div()
                    .id(("tabs", pane))
                    .h_full()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .overflow_x_scroll()
                    .track_scroll(&state.tab_scroll)
                    .children(state.tabs.iter().enumerate().map(|(index, tab)| {
                        let selected = index == state.active_tab;
                        let focused = active && selected;
                        let label = navigation::fit_name(
                            &tab.title(),
                            if tab.results.is_some() {
                                24
                            } else if state.tabs.len() > 1 {
                                16
                            } else {
                                22
                            },
                        );
                        let location = if let Some(panel) = &tab.results {
                            format!(
                                "{} · {}",
                                panel.label(),
                                crate::workflow_ui::clean(&tab.path)
                            )
                        } else if let Some(remote) = &tab.remote {
                            remote.location()
                        } else if let Some(view) = &tab.archive {
                            view.label()
                        } else {
                            files::compact_path(&tab.path, Some(&self.home))
                        };
                        let slot = index + 1;
                        let tip = if index < TAB_KEYS.len() {
                            format!("{location}   {}{slot}", hotkey!(primary, ""))
                        } else {
                            location
                        };
                        div()
                            .id(("tab", tab.id))
                            .flex_none()
                            .h_full()
                            .flex()
                            .items_center()
                            .pr(px(10.))
                            .gap(px(8.))
                            .border_r_1()
                            .border_color(rgb(SOFT_LINE))
                            .bg(rgb(if focused {
                                0x18394b
                            } else if selected {
                                0x1b252e
                            } else {
                                BASE
                            }))
                            .text_size(px(11.5))
                            .text_color(rgb(if selected { TEXT } else { MUTED }))
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(0x253441)).text_color(rgb(TEXT)))
                            .child(
                                div()
                                    .min_w(px(25.))
                                    .px(px(4.))
                                    .h_full()
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .bg(rgb(if focused {
                                        CURSOR
                                    } else if selected {
                                        LINE
                                    } else {
                                        BASE
                                    }))
                                    .text_color(rgb(if focused {
                                        CURSOR_TEXT
                                    } else if selected {
                                        TEXT
                                    } else {
                                        MUTED
                                    }))
                                    .child(slot.to_string()),
                            )
                            .when(self.places.icons && !tab.is_folder(), |s| {
                                s.child(icon(
                                    if tab.results.is_some() {
                                        Icon::Search
                                    } else if tab.remote.is_some() {
                                        Icon::Server
                                    } else {
                                        Icon::Package
                                    },
                                    rgb(if focused { CURSOR } else { DIRECTORY }).into(),
                                ))
                            })
                            .child(
                                div()
                                    .id(("tab-name", tab.id))
                                    .truncate()
                                    .max_w(px(if tab.results.is_some() { 190. } else { 164. }))
                                    .min_w(px(24.))
                                    .when(selected, |s| s.font_weight(FontWeight::SEMIBOLD))
                                    .child(label)
                                    .tooltip(move |_, cx| {
                                        cx.new(|_| crate::kit::Tip(tip.clone().into())).into()
                                    }),
                            )
                            .when(state.tabs.len() > 1, |el| {
                                el.child(
                                    div()
                                        .id(("close-tab", tab.id))
                                        .w(px(15.))
                                        .h(px(24.))
                                        .flex_none()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_color(rgb(MUTED))
                                        .hover(|s| s.text_color(rgb(TEXT)))
                                        .child("×")
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation()
                                        })
                                        .on_click(cx.listener(move |this, _, w, cx| {
                                            cx.stop_propagation();
                                            this.close_tab(pane, index, w, cx);
                                        })),
                                )
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, w, cx| {
                                    w.prevent_default();
                                    cx.stop_propagation();
                                    if this.panes[pane].active_tab == index {
                                        this.activate(pane, w, cx);
                                    } else {
                                        this.switch_tab(pane, index, w, cx);
                                    }
                                }),
                            )
                    })),
            )
            .child(
                button(
                    ("new-tab", pane),
                    Icon::Plus,
                    crate::tr::panels::NEW_TAB_HINT.get(),
                )
                .on_click(cx.listener(move |this, _, w, cx| {
                    this.activate(pane, w, cx);
                    this.execute(Command::NewTab, w, cx);
                })),
            )
    }

    fn pathbar(&self, pane: usize, cx: &Context<Self>) -> impl IntoElement {
        let state = &self.panes[pane];
        let tab = state.tab();
        div()
            .h(px(34.))
            .px(px(4.))
            .flex_none()
            .flex()
            .items_center()
            .border_b_1()
            .border_color(rgb(SOFT_LINE))
            .child(
                button(
                    ("back", pane),
                    Icon::ChevronLeft,
                    crate::tr::panels::BACK.get(),
                )
                .when(
                    tab.remote.as_ref().map_or(
                        tab.history_position == 0 && tab.archive.is_none() && tab.results.is_none(),
                        |remote| !remote.has_back(),
                    ),
                    |style| style.opacity(0.35),
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.activate(pane, window, cx);
                    this.execute(Command::Back, window, cx);
                })),
            )
            .child(
                button(
                    ("parent", pane),
                    Icon::ChevronUp,
                    if tab.results.is_some() {
                        crate::tr::results_panel::CLOSE.get()
                    } else {
                        crate::tr::panels::PARENT_FOLDER_HINT.get()
                    },
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.activate(pane, window, cx);
                    this.execute(Command::Parent, window, cx);
                })),
            )
            .child(div().flex_1().min_w_0().child(if state.editing_path {
                div()
                    .h(px(28.0))
                    .border_b_1()
                    .border_color(rgb(FOCUS_BORDER))
                    .child(state.path_input.clone())
                    .into_any_element()
            } else {
                div()
                    .id(("path", pane))
                    .h(px(28.0))
                    .px_2()
                    .flex()
                    .items_center()
                    .cursor(CursorStyle::IBeam)
                    .text_color(rgb(if self.active == pane { TEXT } else { MUTED }))
                    .hover(|style| style.bg(rgb(0x1c2a35)))
                    .when_some(tab.archive.as_ref(), |row, view| {
                        row.gap_2()
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(rgb(0xd3b2d8))
                                    .flex_none()
                                    .child("▤"),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(rgb(0xd3b2d8))
                                    .child(view.label()),
                            )
                    })
                    .when_some(tab.remote.as_ref(), |row, remote| {
                        row.gap_2()
                            .child(
                                div()
                                    .text_size(px(10.))
                                    .text_color(rgb(0x83cdbb))
                                    .child("SFTP"),
                            )
                            .child(split_path_label(&remote.directory, self.active == pane))
                    })
                    .when_some(tab.results.as_ref(), |row, panel| {
                        row.cursor_pointer()
                            .child(results::heading(panel, &tab.path, &self.home))
                    })
                    .when(tab.is_folder(), |row| row.child(self.breadcrumbs(pane, cx)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.active = pane;
                        let action = if this.panes[pane].tab().results.is_some() {
                            Command::Search
                        } else {
                            Command::FocusPath
                        };
                        this.execute(action, window, cx);
                    }))
                    .into_any_element()
            }))
            .child(
                div()
                    .id(("show-filter", pane))
                    .size(px(26.0))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .text_color(rgb(if tab.filter.is_empty() { MUTED } else { ACCENT }))
                    .hover(|style| style.bg(rgb(0x253441)))
                    .tooltip(|_, cx| {
                        cx.new(|_| Hint(crate::tr::panels::FILTER_HINT.get()))
                            .into()
                    })
                    .child(icon(
                        Icon::Filter,
                        rgb(if tab.filter.is_empty() { MUTED } else { ACCENT }).into(),
                    ))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.active = pane;
                        this.execute(Command::FocusFilter, window, cx);
                    })),
            )
            .when(tab.is_folder(), |row| {
                let marked = self.places.favorites.iter().any(|b| b.0 == tab.path);
                row.child(
                    div()
                        .id(("places", pane))
                        .h_full()
                        .flex()
                        .items_center()
                        .px_1()
                        .text_size(px(15.))
                        .text_color(rgb(if marked { MARKED } else { MUTED }))
                        .cursor_pointer()
                        .hover(|s| s.text_color(rgb(MARKED)))
                        .tooltip(|_, cx| {
                            cx.new(|_| Hint(crate::tr::panels::FAVORITES_HINT.get()))
                                .into()
                        })
                        .child(if marked { "★" } else { "☆" })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.activate(pane, window, cx);
                            this.execute(Command::Places, window, cx);
                        })),
                )
            })
            .child(
                button(
                    ("refresh", pane),
                    Icon::Refresh,
                    if tab.results.is_some() {
                        crate::tr::results_panel::REFRESH.get()
                    } else {
                        crate::tr::panels::REFRESH_HINT.get()
                    },
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.activate(pane, window, cx);
                    this.execute(Command::Refresh, window, cx);
                })),
            )
    }

    fn columns(&self, pane: usize, cx: &Context<Self>) -> impl IntoElement {
        let tab = self.panes[pane].tab();
        let label = |title: &str, sort: Sort| {
            if tab.sort == sort {
                format!("{} {}", title, if tab.descending { "↓" } else { "↑" })
            } else {
                title.to_owned()
            }
        };
        div()
            .h(px(25.))
            .bg(rgb(0x1b252e))
            .flex_none()
            .flex()
            .items_center()
            .border_b_1()
            .border_color(rgb(SOFT_LINE))
            .text_size(px(11.0))
            .text_color(rgb(MUTED))
            .child(
                div()
                    .id(("sort-name", pane))
                    .tooltip(|_, cx| {
                        cx.new(|_| Hint(crate::tr::panels::SORT_BY_NAME_HINT.get()))
                            .into()
                    })
                    .h_full()
                    .flex_1()
                    .min_w_0()
                    .pl(px(self.name_gutter()))
                    .text_color(rgb(if tab.sort == Sort::Name {
                        DIRECTORY
                    } else {
                        MUTED
                    }))
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .hover(|style| style.text_color(rgb(TEXT)))
                    .child(label(crate::tr::common::NAME.get(), Sort::Name))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.set_sort(pane, Sort::Name, window, cx)
                    })),
            )
            .child(
                detail_cell(
                    EXT_WIDTH,
                    label(crate::tr::panels::EXTENSION.get(), Sort::Extension),
                    if tab.sort == Sort::Extension {
                        DIRECTORY
                    } else {
                        MUTED
                    },
                )
                .id(("sort-ext", pane))
                .cursor_pointer()
                .tooltip(|_, cx| {
                    cx.new(|_| Hint(crate::tr::panels::SORT_BY_EXTENSION_HINT.get()))
                        .into()
                })
                .hover(|style| style.text_color(rgb(TEXT)))
                .on_click(
                    cx.listener(move |this, _, w, cx| this.set_sort(pane, Sort::Extension, w, cx)),
                ),
            )
            .child(
                detail_cell(
                    SIZE_WIDTH,
                    label(crate::tr::panels::SIZE.get(), Sort::Size),
                    if tab.sort == Sort::Size {
                        DIRECTORY
                    } else {
                        MUTED
                    },
                )
                .id(("sort-size", pane))
                .tooltip(|_, cx| {
                    cx.new(|_| Hint(crate::tr::panels::SORT_BY_SIZE_HINT.get()))
                        .into()
                })
                .cursor_pointer()
                .hover(|style| style.text_color(rgb(TEXT)))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.set_sort(pane, Sort::Size, window, cx)
                })),
            )
            .when(tab.results.is_some(), |bar| {
                bar.child(detail_cell(
                    results::WIDTH,
                    crate::tr::results_panel::FOLDER.get(),
                    MUTED,
                ))
            })
            .when(tab.results.is_none(), |bar| {
                bar.child(
                    detail_cell(
                        DATE_WIDTH,
                        label(crate::tr::panels::MODIFIED.get(), Sort::Modified),
                        if tab.sort == Sort::Modified {
                            DIRECTORY
                        } else {
                            MUTED
                        },
                    )
                    .id(("sort-date", pane))
                    .tooltip(|_, cx| {
                        cx.new(|_| Hint(crate::tr::panels::SORT_BY_DATE_HINT.get()))
                            .into()
                    })
                    .cursor_pointer()
                    .hover(|style| style.text_color(rgb(TEXT)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.set_sort(pane, Sort::Modified, window, cx)
                    })),
                )
            })
    }

    fn parent_row(&self, pane: usize, cx: &Context<Self>) -> impl IntoElement {
        let focused = self.panes[pane].tab().cursor.is_none();
        let active = self.active == pane;
        let color = if focused && active {
            CURSOR_TEXT
        } else {
            DIRECTORY
        };
        div()
            .id(("parent-row", pane))
            .h(px(self.places.density.height()))
            .line_height(px(self.places.density.height()))
            .flex_none()
            .w_full()
            .flex()
            .items_center()
            .bg(rgb(if focused && active {
                CURSOR
            } else if focused {
                0x1b2832
            } else {
                PANEL
            }))
            .text_color(rgb(color))
            .font_weight(FontWeight::MEDIUM)
            .cursor_default()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .flex_none()
                            .w(px(self.name_gutter()))
                            .flex()
                            .items_center()
                            .justify_center()
                            .when(self.places.icons, |d| {
                                d.child(icon(Icon::Parent, rgb(color).into()))
                            }),
                    )
                    .child(if self.panes[pane].tab().results.is_some() {
                        crate::tr::results_panel::CLOSE.get()
                    } else if self.panes[pane]
                        .tab()
                        .archive
                        .as_ref()
                        .is_some_and(|view| view.directory.as_os_str().is_empty())
                    {
                        crate::tr::panels::ARCHIVE_PARENT_ROW.get()
                    } else {
                        ".."
                    }),
            )
            .child(detail_cell(EXT_WIDTH, String::new(), color))
            .child(detail_cell(
                SIZE_WIDTH,
                crate::tr::common::PARENT_TAG.get(),
                color,
            ))
            .child(detail_cell(
                if self.panes[pane].tab().results.is_some() {
                    results::WIDTH
                } else {
                    DATE_WIDTH
                },
                String::new(),
                color,
            ))
            .map(|el| self.drag_parent(el, pane, cx))
            .map(|el| self.with_file_menu(el, pane, file_menu::Hit::Parent, cx))
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.activate(pane, window, cx);
                this.panes[pane].tab_mut().cursor = None;
                if event.click_count() == 2 {
                    this.execute(Command::Parent, window, cx);
                }
                cx.notify();
            }))
    }

    fn file_row(
        &mut self,
        pane: usize,
        row: usize,
        panel_width: f32,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let tab = self.panes[pane].tab();
        let entry = &tab.entries[tab.visible[row]];
        let cursor = tab.cursor == Some(row);
        let active_cursor = cursor && self.active == pane;
        let marked = tab.selection.contains(&entry.path);
        let cut = tab.remote.is_none() && self.file_clipboard.is_cut(&entry.path);
        let color = if active_cursor {
            CURSOR_TEXT
        } else if marked {
            MARKED
        } else if entry.is_dir {
            if self.active == pane {
                CURSOR
            } else {
                0x9db7c7
            }
        } else {
            match entry.kind {
                files::FileKind::Archive => 0xc3abc5,
                files::FileKind::Image | files::FileKind::Audio | files::FileKind::Video => {
                    0x96b7bf
                }
                _ => TEXT,
            }
        };
        let details_color = if active_cursor {
            CURSOR_TEXT
        } else if marked {
            MARKED
        } else {
            MUTED
        };
        let badge = if tab.is_folder() {
            tab.git.badge(&entry.path)
        } else {
            None
        };
        let name_width = panel_width
            - self.name_gutter()
            - EXT_WIDTH
            - SIZE_WIDTH
            - if tab.results.is_some() {
                results::WIDTH
            } else {
                DATE_WIDTH
            }
            - 10.
            - if badge.is_some() { 21. } else { 0. };
        let labels = self.row_labels.get(
            pane,
            row,
            entry,
            (name_width / 7.35) as usize,
            self.places.icons,
        );
        div()
            .id(("file", row * 2 + pane))
            .w_full()
            .h(px(self.places.density.height()))
            .line_height(px(self.places.density.height()))
            .flex()
            .items_center()
            .overflow_hidden()
            .bg(rgb(if active_cursor {
                CURSOR
            } else if cursor {
                0x1b2832
            } else {
                PANEL
            }))
            .text_color(rgb(color))
            .cursor_default()
            .when(cursor || entry.is_dir, |style| {
                style.font_weight(FontWeight::MEDIUM)
            })
            .when(marked && !cursor, |s| s.bg(rgb(0x342d23)))
            .when(!cursor, |element| {
                element.hover(|style| style.bg(rgb(0x1c2a35)))
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .items_center()
                    .overflow_hidden()
                    .child(
                        div()
                            .w(px(self.name_gutter()))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .when(cut || marked || self.places.icons, |el| {
                                let (glyph, tint) = if marked {
                                    (Icon::Check, MARKED)
                                } else if cut {
                                    (Icon::Link, MUTED)
                                } else {
                                    crate::icons::file_icon(entry)
                                };
                                el.child(icon(
                                    glyph,
                                    rgb(if active_cursor { CURSOR_TEXT } else { tint }).into(),
                                ))
                            }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .pr_2()
                            .truncate()
                            .when(cut, |el| el.opacity(0.6))
                            .id(("name", row))
                            .when_some(labels.hint, |v, full_name| {
                                v.tooltip(move |_, cx| {
                                    cx.new(|_| NameHint(full_name.clone())).into()
                                })
                            })
                            .child(labels.name),
                    )
                    .when_some(badge, |row, (code, tone)| {
                        row.child(
                            div()
                                .flex_none()
                                .w(px(21.))
                                .text_center()
                                .text_color(rgb(if active_cursor { CURSOR_TEXT } else { tone }))
                                .child(code),
                        )
                    }),
            )
            .child(detail_cell(EXT_WIDTH, labels.extension, details_color))
            .child(detail_cell(
                SIZE_WIDTH,
                labels.size,
                if entry.is_dir && !active_cursor && !marked {
                    DIRECTORY
                } else {
                    details_color
                },
            ))
            .when(tab.results.is_some(), |item| {
                item.child(results::origin(pane, row, tab, &entry.path, details_color))
            })
            .when(tab.results.is_none(), |item| {
                item.child(detail_cell(DATE_WIDTH, labels.date, details_color))
            })
            .map(|el| self.drag_row(el, pane, row, cx))
            .map(|el| self.with_file_menu(el, pane, file_menu::Hit::Row(row), cx))
            .on_click(cx.listener(move |this, event, window, cx| {
                cx.stop_propagation();
                this.select_entry(pane, row, event, window, cx);
            }))
    }

    fn pane_or_peek(&self, pane: usize, panel_width: f32, cx: &mut Context<Self>) -> AnyElement {
        if self.peek.on && self.active != pane && self.viewer.is_none() {
            return self.peek_panel(cx);
        }
        self.pane(pane, panel_width, cx).into_any_element()
    }

    fn pane(&self, pane: usize, panel_width: f32, cx: &mut Context<Self>) -> impl IntoElement {
        let state = &self.panes[pane];
        let tab = state.tab();
        let body = if let Some(error) = &tab.error {
            div()
                .p_4()
                .flex()
                .flex_col()
                .gap_2()
                .text_color(rgb(0xc8a995))
                .child(crate::tr::panels::READ_FOLDER_FAILED.get())
                .child(div().text_color(rgb(MUTED)).child(error.clone()))
                .child(
                    div()
                        .id(("retry", pane))
                        .text_color(rgb(CURSOR))
                        .cursor_pointer()
                        .child(crate::tr::panels::RETRY.get())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.retry_listing(pane, window, cx);
                        })),
                )
                .into_any_element()
        } else if tab.visible.is_empty() {
            div()
                .px_6()
                .py_3()
                .text_color(rgb(MUTED))
                .child(
                    if tab.loading && tab.slow_read && tab.remote.is_none() && tab.archive.is_none()
                    {
                        crate::tr::panels::AWAITING_FOLDER_ACCESS.get()
                    } else if tab.loading || tab.projecting() {
                        crate::tr::panels::READING_FOLDER.get()
                    } else if tab.results.is_some() && tab.filter.is_empty() {
                        crate::tr::results_panel::EMPTY.get()
                    } else if tab.filter.is_empty() {
                        crate::tr::panels::EMPTY_FOLDER.get()
                    } else {
                        crate::tr::common::NO_MATCHES.get()
                    },
                )
                .into_any_element()
        } else {
            uniform_list(
                ("files", pane),
                tab.visible.len(),
                cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                    range
                        .map(|row| this.file_row(pane, row, panel_width, cx))
                        .collect::<Vec<_>>()
                }),
            )
            .h_full()
            .track_scroll(tab.scroll.clone())
            .into_any_element()
        };
        div()
            .id(("panel", pane))
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(rgb(PANEL))
            .rounded(px(2.))
            .border_1()
            .border_color(rgb(if self.active == pane {
                FOCUS_BORDER
            } else {
                LINE
            }))
            .map(|el| self.drag_panel(el, pane, cx))
            .child(self.tabs(pane, cx))
            .child(self.pathbar(pane, cx))
            .when_some(
                self.rename.as_ref().filter(|draft| draft.pane == pane),
                |panel, draft| {
                    panel.child(
                        div()
                            .key_context("RoveRename")
                            .flex_none()
                            .flex()
                            .flex_col()
                            .border_b_1()
                            .border_color(rgb(FOCUS_BORDER))
                            .bg(rgb(0x192a36))
                            .child(
                                div()
                                    .h(px(36.))
                                    .flex()
                                    .items_center()
                                    .px_2()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_color(rgb(ACCENT))
                                            .text_size(px(11.))
                                            .child(crate::tr::common::NAME.get()),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .border_1()
                                            .border_color(rgb(ACCENT))
                                            .child(self.rename_input.clone()),
                                    )
                                    .child(
                                        div()
                                            .id("rename-apply")
                                            .px_2()
                                            .h(px(24.))
                                            .text_color(rgb(CURSOR_TEXT))
                                            .bg(rgb(CURSOR))
                                            .cursor_pointer()
                                            .hover(|s| s.bg(rgb(ACCENT)))
                                            .child(if draft.saving {
                                                "…"
                                            } else {
                                                crate::tr::panels::DONE.get()
                                            })
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, window, cx| {
                                                    window.prevent_default();
                                                    let value = this.rename_input.read(cx).text();
                                                    this.rename_selected(value, window, cx);
                                                }),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .id("rename-cancel")
                                            .px_1()
                                            .text_color(rgb(DIRECTORY))
                                            .cursor_pointer()
                                            .hover(|s| s.text_color(rgb(TEXT)))
                                            .child("Esc")
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, window, cx| {
                                                    window.prevent_default();
                                                    this.dismiss_rename(window, cx);
                                                }),
                                            ),
                                    ),
                            )
                            .when_some(draft.error.clone(), |el, error| {
                                el.child(
                                    div()
                                        .px_2()
                                        .text_size(px(11.))
                                        .text_color(rgb(0xe4aa96))
                                        .whitespace_normal()
                                        .child(error),
                                )
                            }),
                    )
                },
            )
            .when(!tab.filter.is_empty() || state.filter_visible, |panel| {
                panel.child(
                    div()
                        .h(px(28.0))
                        .flex_none()
                        .flex()
                        .items_center()
                        .pl_2()
                        .border_b_1()
                        .border_color(rgb(SOFT_LINE))
                        .text_color(rgb(MUTED))
                        .child("/")
                        .child(div().flex_1().min_w_0().child(state.filter_input.clone())),
                )
            })
            .child(self.columns(pane, cx))
            .child(self.parent_row(pane, cx))
            .child(
                div()
                    .id(("panel-body", pane))
                    .map(|el| self.with_file_menu(el, pane, file_menu::Hit::Background, cx))
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(body)
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.activate(pane, window, cx)),
                    ),
            )
            .child(self.pane_summary(pane, panel_width, cx))
    }

    fn shell_panel(&self, cx: &Context<Self>) -> impl IntoElement {
        div()
            .h(px(160.0))
            .flex_none()
            .flex()
            .flex_col()
            .bg(rgb(0x0d1217))
            .border_t_1()
            .border_color(rgb(LINE))
            .child(
                div()
                    .h(px(28.0))
                    .flex_none()
                    .px_3()
                    .flex()
                    .items_center()
                    .gap_3()
                    .border_b_1()
                    .border_color(rgb(SOFT_LINE))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(rgb(DIRECTORY))
                            .child(self.shell_label.clone()),
                    )
                    .child(
                        div()
                            .id("shell-output-control")
                            .px_2()
                            .cursor_pointer()
                            .text_color(rgb(CURSOR))
                            .hover(|style| style.bg(rgb(0x253441)))
                            .child(if self.shell_running {
                                crate::tr::common::STOP.get()
                            } else {
                                crate::tr::panels::CLOSE.get()
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.shell_running {
                                    this.cancel_shell(cx);
                                } else {
                                    this.hide_shell(cx);
                                }
                            })),
                    ),
            )
            .child(
                div()
                    .id("shell-output")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_3()
                    .py_2()
                    .line_height(px(18.0))
                    .child(div().whitespace_normal().child(self.shell_output.clone())),
            )
    }

    fn command_palette(&self, height: Pixels, cx: &Context<Self>) -> impl IntoElement {
        let commands: Vec<_> = self.palette_commands().collect();
        div()
            .id("command-overlay")
            .absolute()
            .inset_0()
            .bg(rgba(0x080e1599))
            .flex()
            .justify_center()
            .items_start()
            .pt(px(86.0))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| this.escape(window, cx)),
            )
            .child(
                div()
                    .id("command-dialog")
                    .key_context("RoveCommandPalette")
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                        // Only the function key assigned to the palette may
                        // act on a file-list shortcut while entering a query.
                        if !event.is_held
                            && let Some(slot) = crate::shortcuts::KEY_NAMES
                                .iter()
                                .position(|key| key.eq_ignore_ascii_case(&event.keystroke.key))
                            && this.places.shortcuts.get(slot)
                                == crate::shortcuts::Shortcut::Commands
                        {
                            cx.stop_propagation();
                            this.show_commands(window, cx);
                        }
                    }))
                    .w(px(540.0))
                    .max_h(height - px(145.0))
                    .h_auto()
                    .flex()
                    .flex_col()
                    .rounded(px(2.))
                    .border_1()
                    .border_color(rgb(0x4a6070))
                    .bg(rgb(PANEL))
                    .shadow_lg()
                    .overflow_hidden()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .h(px(38.0))
                            .flex_none()
                            .px_3()
                            .flex()
                            .items_center()
                            .gap_2()
                            .border_b_1()
                            .border_color(rgb(LINE))
                            .child(div().text_color(rgb(ACCENT)).child(">"))
                            .child(div().flex_1().min_w_0().child(self.command_input.clone()))
                            .child(
                                div()
                                    .id("close-palette")
                                    .text_color(rgb(MUTED))
                                    .cursor_pointer()
                                    .child("Esc")
                                    .on_click(
                                        cx.listener(|this, _, window, cx| this.escape(window, cx)),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .id("command-list")
                            .min_h_0()
                            .overflow_y_scroll()
                            .track_scroll(&self.command_scroll)
                            .flex()
                            .flex_col()
                            .when(commands.is_empty(), |element| {
                                element.child(
                                    div()
                                        .px_3()
                                        .py_3()
                                        .text_color(rgb(MUTED))
                                        .child(crate::tr::panels::NO_MATCHING_COMMAND.get()),
                                )
                            })
                            .children(commands.into_iter().enumerate().map(
                                |(index, (command, label, shortcut))| {
                                    let focused = index == self.command_index;
                                    div()
                                        .id(("command", index))
                                        .h(px(COMMAND_HEIGHT))
                                        .flex_none()
                                        .px_3()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .cursor_pointer()
                                        .bg(rgb(if focused { CURSOR } else { PANEL }))
                                        .text_color(rgb(if focused { CURSOR_TEXT } else { TEXT }))
                                        .when(!focused, |element| {
                                            element.hover(|style| style.bg(rgb(0x253441)))
                                        })
                                        .child(label)
                                        .child(
                                            div()
                                                .text_color(rgb(if focused {
                                                    CURSOR_TEXT
                                                } else {
                                                    MUTED
                                                }))
                                                .child(shortcut),
                                        )
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.execute(command, window, cx);
                                        }))
                                },
                            )),
                    )
                    .child(
                        div()
                            .h(px(28.0))
                            .flex_none()
                            .px_3()
                            .flex()
                            .items_center()
                            .border_t_1()
                            .border_color(rgb(LINE))
                            .text_size(px(11.0))
                            .text_color(rgb(MUTED))
                            .child(crate::tr::panels::COMMAND_PALETTE_KEYS.get()),
                    ),
            )
    }
}

impl Render for Rove {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.observe_benchmark_frame(window, cx);
        self.row_labels.begin_frame(std::time::Instant::now());
        let panel_width = (f32::from(window.viewport_size().width) - 24.) / 2. - 2.;
        self.observe_panels(cx);
        self.update_peek(cx);
        self.file_clipboard.refresh();
        let conflict = self
            .operation_snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.conflict.is_some());
        if conflict {
            self.file_menu = None;
        }
        if conflict && !self.dialog_focus.is_focused(window) {
            self.remember_terminal_focus(window, cx);
            self.dialog_focus.focus(window);
        } else if !conflict
            && self.operation_draft.is_none()
            && self.tools.zip.is_none()
            && self.dialog_focus.is_focused(window)
        {
            if let Some(dialog) = &self.automation.dialog {
                dialog.focus.focus(window);
            } else {
                self.restore_list_focus(window, cx);
            }
        }
        let board = self.ai_visible && self.ai_expanded;
        let full_terminal = self.terminal_visible && self.terminal_expanded;
        let width = window.viewport_size().width;
        // ScrollHandle learns its viewport and scroll axis during prepaint.
        // On startup and after a resize reveal the active tabs on the next frame.
        if !board && self.tab_layout_width != Some(width) {
            self.tab_layout_width = Some(width);
            if self.panes.iter().any(|pane| pane.active_tab > 0) {
                cx.on_next_frame(window, |this, _, cx| {
                    for pane in &this.panes {
                        pane.tab_scroll.scroll_to_item(pane.active_tab);
                    }
                    cx.notify();
                });
            }
        }
        if board
            && !self.overlay_open()
            && !self.commands_open
            && (self.focus.is_focused(window) || window.focused(cx).is_none())
        {
            self.ai_panel.read(cx).focus_handle.focus(window);
        }
        self.remember_session(window);
        div()
            .id("rove")
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .font_family(crate::platform::MONO_FONT)
            .text_size(px(12.0))
            .line_height(px(22.))
            .text_color(rgb(TEXT))
            .bg(rgb(BASE))
            .key_context(if self.transfers.open() {
                "RoveTransfers"
            } else if self.file_menu.is_some() {
                "RovePopup"
            } else if self.commands_open {
                "RovePaletteShell"
            } else if board {
                "RoveBoard"
            } else {
                "Rove"
            })
            .on_action(cx.listener(|this, _: &ShowTransfers, window, cx| {
                this.execute(Command::Transfers, window, cx)
            }))
            .on_action(cx.listener(|this, _: &UserCommands, window, cx| {
                this.execute(Command::UserCommands, window, cx)
            }))
            .on_action(cx.listener(|this, _: &RecordMacro, window, cx| {
                this.execute(Command::RecordMacro, window, cx)
            }))
            .on_action(cx.listener(|this, _: &PlayMacro, window, cx| {
                this.execute(Command::PlayMacro, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ShowFileMenu, window, cx| {
                if this.focus.is_focused(window) {
                    this.show_file_menu(this.active, file_menu::Hit::Keyboard, None, window, cx);
                }
            }))
            .on_drag_move(crate::drag::handoff)
            .on_action(cx.listener(|this, _: &QuickJump, window, cx| {
                this.execute(Command::Jump, window, cx)
            }))
            .on_action(cx.listener(|this, _: &SidePreview, window, cx| {
                this.execute(Command::SideView, window, cx)
            }))
            .on_action(cx.listener(|this, _: &UndoFiles, window, cx| {
                this.execute(Command::Undo, window, cx)
            }))
            .on_action(cx.listener(|this, _: &StarFolder, window, cx| {
                this.execute(Command::Star, window, cx)
            }))
            .on_action(cx.listener(|this, _: &OpenPlaces, window, cx| {
                this.execute(Command::Places, window, cx)
            }))
            .on_action(cx.listener(|this, _: &StoreWorkspace, window, cx| {
                this.execute(Command::SaveWorkspace, window, cx)
            }))
            .on_action(cx.listener(|this, action: &FileTabSlot, w, cx| {
                if !this.overlay_open()
                    && !this.commands_open
                    && this.panes[this.active].active_tab != action.0
                {
                    this.switch_tab(this.active, action.0, w, cx);
                }
            }))
            .on_action(cx.listener(|this, action: &FunctionKey, window, cx| {
                this.places.shortcuts.get(action.0).invoke(this, window, cx)
            }))
            .on_action(cx.listener(|this, _: &OpenSettings, window, cx| {
                this.execute(Command::Settings, window, cx)
            }))
            .on_action(cx.listener(|this, _: &SyncFolders, window, cx| {
                this.execute(Command::Sync, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ConnectSftp, window, cx| {
                this.execute(Command::Connect, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ServerPermissions, window, cx| {
                this.execute(Command::Permissions, window, cx)
            }))
            .on_action(cx.listener(|this, _: &DisconnectSftp, window, cx| {
                this.execute(Command::Disconnect, window, cx)
            }))
            .on_action(cx.listener(|this, _: &FindDuplicates, window, cx| {
                this.execute(Command::Duplicates, window, cx)
            }))
            .on_action(cx.listener(|this, _: &OrganizeFiles, window, cx| {
                this.execute(Command::Organize, window, cx)
            }))
            .on_action(cx.listener(|this, _: &RenameMany, window, cx| {
                this.execute(Command::BulkRename, window, cx)
            }))
            .on_action(cx.listener(|this, _: &CompareFiles, window, cx| {
                this.execute(Command::CompareFiles, window, cx)
            }))
            .on_action(cx.listener(|this, _: &CompareFolders, window, cx| {
                this.execute(Command::Compare, window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &PackZip, window, cx| {
                    this.execute(Command::Pack, window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &OpenArchive, window, cx| {
                this.execute(Command::BrowseArchive, window, cx)
            }))
            .on_action(cx.listener(|this, _: &RenameFile, window, cx| {
                this.execute(Command::Rename, window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &EditFile, window, cx| {
                    this.execute(Command::Edit, window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &FindFiles, window, cx| {
                this.execute(Command::Search, window, cx)
            }))
            .on_action(cx.listener(|this, _: &CopyToClipboard, window, cx| {
                if cfg!(target_os = "linux") && this.shell_running {
                    this.cancel_shell(cx);
                } else {
                    this.execute(Command::CopySelection, window, cx)
                }
            }))
            .on_action(cx.listener(|this, _: &CutToClipboard, window, cx| {
                this.execute(Command::CutSelection, window, cx)
            }))
            .on_action(cx.listener(|this, _: &PasteFromClipboard, window, cx| {
                this.execute(Command::Paste, window, cx)
            }))
            .on_action(cx.listener(|this, _: &SortExtension, window, cx| {
                this.set_sort(this.active, Sort::Extension, window, cx)
            }))
            .on_action(cx.listener(|this, _: &SortName, window, cx| {
                this.set_sort(this.active, Sort::Name, window, cx)
            }))
            .on_action(cx.listener(|this, _: &SortSize, window, cx| {
                this.set_sort(this.active, Sort::Size, window, cx)
            }))
            .on_action(cx.listener(|this, _: &SortModified, window, cx| {
                this.set_sort(this.active, Sort::Modified, window, cx)
            }))
            .on_action(cx.listener(|this, _: &Quit, window, cx| {
                cx.stop_propagation();
                this.request_quit(window, cx);
            }))
            .on_action(
                cx.listener(|this, _: &RunInTerminal, window, cx| this.run_in_terminal(window, cx)),
            )
            .on_action(cx.listener(|this, _: &CopyFiles, window, cx| {
                this.execute(Command::Copy, window, cx)
            }))
            .on_action(cx.listener(|this, _: &MoveFiles, window, cx| {
                this.execute(Command::Move, window, cx)
            }))
            .on_action(cx.listener(|this, _: &NewDirectory, window, cx| {
                this.execute(Command::CreateDirectory, window, cx)
            }))
            .on_action(cx.listener(|this, _: &TrashFiles, window, cx| {
                this.execute(Command::Trash, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ConflictPrev, _, cx| this.cycle_conflict(-1, cx)))
            .on_action(cx.listener(|this, _: &ConflictNext, _, cx| this.cycle_conflict(1, cx)))
            .on_action(
                cx.listener(|this, _: &ExpandTerminal, window, cx| {
                    this.expand_terminal(window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &SourcesUp, _, cx| this.page_sources(-1, cx)))
            .on_action(cx.listener(|this, _: &SourcesDown, _, cx| this.page_sources(1, cx)))
            .on_action(cx.listener(|this, _: &ConfirmOperation, window, cx| {
                this.confirm_operation(window, cx)
            }))
            .on_action(cx.listener(|this, _: &CancelOperation, window, cx| {
                this.dismiss_operation(window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &OpenTerminal, window, cx| this.toggle_terminal(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &OpenGit, window, cx| this.execute(Command::Git, window, cx)),
            )
            .on_action(cx.listener(|this, _: &OpenCodex, window, cx| {
                this.execute(Command::Codex, window, cx)
            }))
            .on_action(cx.listener(|this, _: &OpenCodexTerminal, window, cx| {
                this.execute(Command::CodexTerminal, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ClaudeTask, window, cx| {
                this.execute(Command::ClaudeTask, window, cx)
            }))
            .on_action(cx.listener(|this, _: &OpenClaude, window, cx| {
                this.execute(Command::Claude, window, cx)
            }))
            .on_action(cx.listener(|this, _: &CloseTerminal, window, cx| {
                this.close_terminal(this.active_terminal, window, cx)
            }))
            .on_action(cx.listener(|this, _: &NextTerminal, window, cx| {
                if !this.terminals.is_empty() {
                    this.select_terminal(
                        (this.active_terminal + 1) % this.terminals.len(),
                        window,
                        cx,
                    );
                }
            }))
            .on_action(cx.listener(|this, _: &Open, window, cx| {
                // Menu actions can bypass key contexts. They must never
                // open a selected row on behalf of another input surface.
                if this.focus.is_focused(window) && !this.commands_open && !this.overlay_open() {
                    this.execute(Command::Open, window, cx);
                }
            }))
            .on_action(
                cx.listener(|this, _: &Parent, window, cx| {
                    this.execute(Command::Parent, window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &Back, window, cx| this.execute(Command::Back, window, cx)),
            )
            .on_action(cx.listener(|this, _: &Forward, window, cx| {
                this.execute(Command::Forward, window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &NewTab, window, cx| {
                    this.execute(Command::NewTab, window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &CloseTab, window, cx| {
                this.execute(Command::CloseTab, window, cx)
            }))
            .on_action(cx.listener(|this, _: &FocusPath, window, cx| {
                this.execute(Command::FocusPath, window, cx)
            }))
            .on_action(cx.listener(|this, _: &FocusFilter, window, cx| {
                this.execute(Command::FocusFilter, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleHidden, window, cx| {
                this.execute(Command::ToggleHidden, window, cx)
            }))
            .on_action(cx.listener(|this, _: &Refresh, window, cx| {
                this.execute(Command::Refresh, window, cx)
            }))
            .on_action(cx.listener(|this, _: &CopyPath, window, cx| {
                this.execute(Command::CopyPath, window, cx)
            }))
            .on_action(cx.listener(|this, _: &Preview, window, cx| {
                this.execute(Command::Preview, window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &ShowCommands, window, cx| this.show_commands(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &PreviousCommandPage, _, cx| this.page_commands(-1, cx)),
            )
            .on_action(cx.listener(|this, _: &NextCommandPage, _, cx| this.page_commands(1, cx)))
            .on_action(cx.listener(|this, _: &NextCommand, _, cx| this.move_command(1, cx)))
            .on_action(cx.listener(|this, _: &PreviousCommand, _, cx| this.move_command(-1, cx)))
            .on_action(cx.listener(|this, _: &Escape, window, cx| this.escape(window, cx)))
            .on_action(cx.listener(|this, _: &NextPane, window, cx| {
                this.panel_step(automation::Step::OtherPane, window, cx)
            }))
            .on_action(cx.listener(|this, _: &NextTab, window, cx| this.cycle_tab(1, window, cx)))
            .on_action(
                cx.listener(|this, _: &PreviousTab, window, cx| this.cycle_tab(-1, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &NextEntry, window, cx| this.move_cursor(1, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &PreviousEntry, window, cx| this.move_cursor(-1, window, cx)),
            )
            .on_action(cx.listener(|this, _: &FirstEntry, window, cx| {
                this.move_cursor(isize::MIN, window, cx)
            }))
            .on_action(cx.listener(|this, _: &LastEntry, window, cx| {
                this.move_cursor(isize::MAX, window, cx)
            }))
            .on_action(cx.listener(|this, _: &FocusShell, window, cx| this.focus_shell(window, cx)))
            .on_action(cx.listener(|this, _: &CancelShell, window, cx| {
                if cfg!(target_os = "macos")
                    || this.shell_input.read(cx).focus_handle.is_focused(window)
                {
                    this.cancel_shell(cx);
                }
            }))
            .on_action(
                cx.listener(|this, _: &SelectEntry, window, cx| this.toggle_selected(window, cx)),
            )
            .on_action(cx.listener(Self::navigate_files))
            .on_action(cx.listener(|this, _: &SelectAll, window, cx| {
                this.panel_step(automation::Step::SelectAll, window, cx)
            }))
            .on_mouse_move(cx.listener(|this, ev, w, cx| this.drag_terminal(ev, w, cx)))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.terminal_resize = None),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.terminal_resize = None),
            )
            .child(self.titlebar(window.viewport_size().width, cx))
            .when(self.automation.active(), |v| v.child(self.macro_strip(cx)))
            .when(full_terminal && !board, |manager| {
                manager
                    .child(self.terminal_panel(window, cx))
                    .when(self.operation_snapshot.is_some(), |v| {
                        v.child(self.operation_progress(cx))
                    })
            })
            .when(!board && !full_terminal, |manager| {
                manager
                    .child(
                        // GPUI focuses a tracked container on mouse down.
                        // Only the file area should claim file-list input.
                        div()
                            .track_focus(&self.focus)
                            .key_context("RoveFiles")
                            .flex_1()
                            .min_h_0()
                            .flex()
                            .px(px(8.))
                            .pt(px(2.))
                            .pb(px(7.))
                            .gap(px(8.))
                            .child(self.pane_or_peek(0, panel_width, cx))
                            .child(self.pane_or_peek(1, panel_width, cx)),
                    )
                    .when(self.shell_visible, |element| {
                        element.child(self.shell_panel(cx))
                    })
                    .when(self.terminal_visible, |element| {
                        element.child(self.terminal_panel(window, cx))
                    })
                    .when(self.ai_visible && !self.ai_expanded, |element| {
                        let height = f32::from(window.viewport_size().height);
                        element.child(
                            div()
                                .h(px((height * 0.47).clamp(250.0, 420.0)))
                                .flex_shrink_0()
                                .border_t_1()
                                .border_color(rgb(LINE))
                                .child(self.ai_panel.clone()),
                        )
                    })
                    .when(self.operation_snapshot.is_some(), |element| {
                        element.child(self.operation_progress(cx))
                    })
                    .when(self.show_recovery_strip(), |view| {
                        view.child(self.recovery_strip(cx))
                    })
                    .when(
                        self.panes[self.active]
                            .tab()
                            .remote
                            .as_ref()
                            .is_some_and(|tab| !self.terminal_visible || tab.issue.is_some()),
                        |view| view.child(self.remote_bar(cx)),
                    )
                    .when_some(
                        self.panes[self.active]
                            .tab()
                            .results
                            .as_ref()
                            .filter(|_| !self.terminal_visible && !self.ai_visible),
                        |view, panel| view.child(self.result_actions(panel, cx)),
                    )
                    .when(
                        self.panes[self.active].tab().is_folder()
                            && !self.terminal_visible
                            && !self.ai_visible
                            && self.panes[self.active].tab().remote.is_none(),
                        |view| view.child(self.command_line(window, cx)),
                    )
                    .when_some(
                        self.panes[self.active].tab().archive.as_ref(),
                        |el, view| {
                            el.child(
                                div()
                                    .flex_none()
                                    .h(px(36.))
                                    .px_3()
                                    .flex()
                                    .gap_3()
                                    .items_center()
                                    .border_t_1()
                                    .border_color(rgb(LINE))
                                    .bg(rgb(PANEL))
                                    .child(
                                        div()
                                            .text_color(rgb(0xd3b2d8))
                                            .child(crate::tr::common::ARCHIVE.get()),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_color(rgb(DIRECTORY))
                                            .child(view.label()),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.))
                                            .text_color(rgb(MUTED))
                                            .child(view.hint()),
                                    )
                                    .child(
                                        div()
                                            .id("leave-archive")
                                            .cursor_pointer()
                                            .px_2()
                                            .text_color(rgb(ACCENT))
                                            .hover(|s| s.bg(rgb(0x243542)))
                                            .child(crate::tr::panels::LEAVE_ARCHIVE.get())
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.leave_archive(cx);
                                                this.focus.focus(window);
                                            })),
                                    ),
                            )
                        },
                    )
                    .when(self.places.function_bar && !self.terminal_visible, |v| {
                        v.child(self.function_bar(window.viewport_size().width, cx))
                    })
            })
            .when(board, |view| {
                view.child(
                    div()
                        .absolute()
                        .top(px(TITLE))
                        .bottom_0()
                        .left_0()
                        .right_0()
                        .occlude()
                        .bg(rgb(BASE))
                        .child(self.ai_panel.clone()),
                )
            })
            .when(self.launcher.is_some(), |view| {
                view.child(self.jump_overlay(window.viewport_size().height, cx))
            })
            .when(self.commands_open, |element| {
                element.child(self.command_palette(window.viewport_size().height, cx))
            })
            .when_some(self.git_screen.clone(), |view, screen| {
                view.child(
                    div()
                        .absolute()
                        .inset_0()
                        .occlude()
                        .bg(rgb(BASE))
                        .child(screen),
                )
            })
            .when_some(self.tools.duplicates.clone(), |view, duplicates| {
                view.child(
                    div()
                        .absolute()
                        .inset_0()
                        .occlude()
                        .bg(rgb(BASE))
                        .child(duplicates),
                )
            })
            .when_some(self.tools.organizer.clone(), |view, organizer| {
                view.child(
                    div()
                        .absolute()
                        .inset_0()
                        .occlude()
                        .bg(rgb(BASE))
                        .child(organizer),
                )
            })
            .when_some(self.tools.bulk.clone(), |view, bulk| {
                view.child(
                    div()
                        .absolute()
                        .inset_0()
                        .occlude()
                        .bg(rgb(BASE))
                        .child(bulk),
                )
            })
            .when_some(self.tools.file_diff.clone(), |view, diff| {
                view.child(
                    div()
                        .absolute()
                        .inset_0()
                        .occlude()
                        .bg(rgb(BASE))
                        .child(diff),
                )
            })
            .when_some(self.tools.compare.clone(), |view, compare| {
                view.child(
                    div()
                        .absolute()
                        .inset_0()
                        .occlude()
                        .bg(rgb(BASE))
                        .child(compare),
                )
            })
            .when_some(self.tools.zip.as_ref(), |view, dialog| {
                view.child(self.zip_overlay(dialog, cx))
            })
            .when_some(self.tools.worker.as_ref(), |view, (label, _)| {
                view.child(
                    div()
                        .absolute()
                        .inset_0()
                        .occlude()
                        .bg(rgba(0x080e1560))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            div()
                                .flex()
                                .gap_5()
                                .items_center()
                                .px_4()
                                .py_2()
                                .bg(rgb(PANEL))
                                .border_1()
                                .border_color(rgb(FOCUS_BORDER))
                                .child(*label)
                                .child(
                                    div()
                                        .id("cancel-read-archive")
                                        .cursor_pointer()
                                        .text_color(rgb(ACCENT))
                                        .child(crate::tr::common::CANCEL_HINT.get())
                                        .on_click(cx.listener(|this, _, _, _| this.tools.cancel())),
                                ),
                        ),
                )
            })
            .when_some(self.search.clone(), |element, search| {
                element.child(
                    div()
                        .absolute()
                        .inset_0()
                        .occlude()
                        .bg(rgb(BASE))
                        .child(search),
                )
            })
            .when_some(self.editor.clone(), |element, editor| {
                element.child(
                    div()
                        .absolute()
                        .inset_0()
                        .occlude()
                        .bg(rgb(BASE))
                        .child(editor),
                )
            })
            .when_some(self.viewer.clone(), |element, viewer| {
                element.child(div().absolute().inset_0().bg(rgb(PANEL)).child(viewer))
            })
            .when(self.remote.is_open(), |view| {
                view.child(self.remote_overlay(window, cx))
            })
            .when(self.automation.dialog.is_some(), |v| {
                v.child(self.user_commands_dialog(window, cx))
            })
            .when(self.preferences.is_some(), |el| {
                el.child(self.preferences_dialog(cx))
            })
            .when(self.file_menu.is_some(), |view| {
                view.child(self.file_menu_overlay(cx))
            })
            .when(self.recovery.is_open(), |view| {
                view.child(self.recovery_dialog(cx))
            })
            .when(self.transfers.open(), |element| {
                element.child(self.transfer_panel(window, cx))
            })
            .when(self.operation_draft.is_some() || conflict, |element| {
                element.child(self.operation_overlay(window, cx))
            })
    }
}
