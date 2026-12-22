use super::document::{Line, Tone};
use super::*;
use crate::files::{FileKind, classify};
use crate::icons::Icon;
use crate::kit::{self, Tone as ButtonTone, glyph};
use crate::theme::rgb;
const BASE: u32 = 0x101419;
const PANEL: u32 = 0x151b21;
const LINE: u32 = 0x303f4b;
const SOFT: u32 = 0x24313b;
const TEXT: u32 = 0xd6e0e8;
const MUTED: u32 = 0x8c9fad;
const BLUE: u32 = 0x69b7e3;
const GREEN: u32 = 0x9acfaa;
const GOLD: u32 = 0xe6bf82;
const RED: u32 = 0xe8a29e;
const DARK: u32 = 0x14212a;
const CURSOR: u32 = 0xc3dce8;
const RAIL: f32 = 284.;
const ROW: f32 = 21.;

fn command_button(
    id: &'static str,
    label: impl Into<SharedString>,
    key: &'static str,
    tone: ButtonTone,
) -> Stateful<Div> {
    kit::button(id, tone)
        .child(label.into())
        .when(!key.is_empty(), |v| v.child(kit::key(key)))
}

fn clean(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { '�' } else { c })
        .collect()
}
fn display(path: &Path) -> String {
    clean(&path.to_string_lossy())
}
fn short_id(id: &str) -> String {
    id.chars().take(8).collect()
}
fn center(title: impl Into<SharedString>, note: impl Into<SharedString>) -> AnyElement {
    div()
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .text_center()
        .gap_2()
        .px_4()
        .whitespace_normal()
        .child(
            div()
                .max_w(px(560.))
                .text_size(px(13.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(TEXT))
                .child(title.into()),
        )
        .child(
            div()
                .text_size(px(11.))
                .text_color(rgb(MUTED))
                .child(note.into()),
        )
        .into_any_element()
}
fn side_name(side: Side) -> &'static str {
    match side {
        Side::Ours => tr::git::OURS.get(),
        Side::Theirs => tr::git::THEIRS.get(),
        Side::Manual => tr::git::WORKTREE.get(),
    }
}
pub(super) fn line_row(line: &Line, split: bool) -> Div {
    let (fg, bg) = match line.tone {
        Tone::Added => (GREEN, 0x1d3228),
        Tone::Removed => (RED, 0x342223),
        Tone::Marker => (GOLD, 0x342d23),
        Tone::Header => (BLUE, 0x1e2b35),
        Tone::Plain => (0x9db7c7, BASE),
        Tone::Note => (MUTED, BASE),
    };
    // Keep the +/- prefix separate from the code. A split view is raw
    // file text and never carries an artificial patch prefix.
    let (marker, text) = match (split, line.tone, line.text.as_bytes().first()) {
        (false, Tone::Added, Some(b'+')) => ("+", &line.text[1..]),
        (false, Tone::Removed, Some(b'-')) => ("−", &line.text[1..]),
        (false, Tone::Plain, Some(b' ')) if line.old.is_some() && line.new.is_some() => {
            ("", &line.text[1..])
        }
        _ => ("", line.text.as_str()),
    };
    let number = |n: Option<usize>| {
        div()
            .w(px(46.))
            .pr_2()
            .flex_none()
            .text_right()
            .text_size(px(10.5))
            .text_color(rgb(if matches!(line.tone, Tone::Added | Tone::Removed) {
                fg
            } else {
                MUTED
            }))
            .child(n.map(|n| n.to_string()).unwrap_or_default())
    };
    div()
        .h(px(ROW))
        .min_w_0()
        .flex()
        .overflow_hidden()
        .items_center()
        .text_color(rgb(fg))
        .bg(rgb(bg))
        .border_l_2()
        .border_color(rgb(
            if matches!(line.tone, Tone::Added | Tone::Removed | Tone::Marker) {
                fg
            } else {
                bg
            },
        ))
        .when(!split, |v| {
            v.child(number(line.old)).child(number(line.new))
        })
        .when(split, |v| v.child(number(line.old.or(line.new))))
        .child(
            div()
                .border_l_1()
                .border_color(rgb(SOFT))
                .flex()
                .whitespace_nowrap()
                .child(
                    div()
                        .w(px(if split { 8. } else { 20. }))
                        .flex_none()
                        .text_center()
                        .child(marker),
                )
                .child(text.to_owned()),
        )
}
impl GitScreen {
    fn control(
        &self,
        id: &'static str,
        label: impl Into<SharedString>,
        key: &'static str,
        primary: bool,
        enabled: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let enabled = enabled && !self.writing && !self.loading;
        let tone = if !enabled {
            ButtonTone::Disabled
        } else if primary {
            ButtonTone::Active
        } else {
            ButtonTone::Quiet
        };
        let cap = match key {
            "cmd-enter" => hotkey!(primary, "↵"),
            "cmd-r" => hotkey!(primary, "R"),
            "cmd-s" => hotkey!(primary, "S"),
            "enter" => "↵",
            "space" => tr::git::SPACE.get(),
            _ => "",
        };
        command_button(id, label, cap, tone)
            .when(matches!(key, "left" | "right"), |b| {
                b.w(px(26.)).px(px(0.)).justify_center()
            })
            .when(enabled, |v| {
                v.on_click(cx.listener(move |this, _, _, cx| this.key(key, cx)))
            })
            .into_any_element()
    }
    fn header(&self, cx: &Context<Self>) -> Div {
        let repo = self.repo.as_ref();
        let root = repo.map_or(self.folder.as_path(), |r| r.root.as_path());
        let branch = repo.map(|r| clean(&r.branch)).unwrap_or_default();
        let name = root
            .file_name()
            .map(|n| clean(&n.to_string_lossy()))
            .unwrap_or_else(|| display(root));
        div()
            .h(px(46.))
            .flex_none()
            .pl(px(crate::platform::TITLEBAR_INSET))
            .pr_2()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .flex_none()
                    .text_size(px(14.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Git"),
            )
            .child(div().h(px(16.)).w(px(1.)).bg(rgb(LINE)).mx(px(4.)))
            .child(div().min_w_0().max_w(px(225.)).truncate().child(name))
            .when(repo.is_some(), |v| {
                v.child(
                    kit::button("git-branch", ButtonTone::Quiet)
                        .max_w(px(178.))
                        .text_color(rgb(BLUE))
                        .child(glyph(Icon::Git, BLUE))
                        .child(div().min_w_0().truncate().child(branch))
                        .on_click(cx.listener(|this, _, _, cx| this.key("4", cx))),
                )
            })
            .child(
                div()
                    .h_full()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .window_control_area(WindowControlArea::Drag)
                    .when_some(root.parent(), |v, parent| {
                        v.child(
                            div()
                                .min_w_0()
                                .text_size(px(11.))
                                .truncate()
                                .text_color(rgb(MUTED))
                                .child(clean(&kit::display_path(parent))),
                        )
                    }),
            )
            .when(repo.is_some(), |v| {
                v.child(self.control(
                    "git-commit",
                    tr::git::commit_count(&self.staged.len()),
                    "cmd-enter",
                    true,
                    self.can_commit(),
                    cx,
                ))
            })
            .child(self.control(
                "git-refresh",
                tr::common::REFRESH.get(),
                "cmd-r",
                false,
                true,
                cx,
            ))
            .child(
                command_button(
                    "git-exit",
                    tr::common::CLOSE.get(),
                    "Esc",
                    if self.writing {
                        ButtonTone::Disabled
                    } else {
                        ButtonTone::Quiet
                    },
                )
                .on_click(cx.listener(|view, _, _, cx| view.escape(cx))),
            )
    }

    fn tabs(&self, cx: &Context<Self>) -> Div {
        div()
            .h(px(39.))
            .flex_none()
            .border_y_1()
            .border_color(rgb(LINE))
            .bg(rgb(PANEL))
            .flex()
            .items_center()
            .pr_3()
            .children(MODES.iter().copied().enumerate().map(|(i, m)| {
                let active = self.mode == m;
                let count = self.count(m);
                div()
                    .id(("git-tab", i))
                    .px_3()
                    .h_full()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_2()
                    .text_size(px(11.5))
                    .cursor_pointer()
                    .when(active, |v| {
                        v.bg(rgb(0x1b2832)).border_b_2().border_color(rgb(BLUE))
                    })
                    .when(!active, |v| v.hover(|s| s.bg(rgb(0x1e2b35))))
                    .child(kit::key(["1", "2", "3", "4", "5"][i]))
                    .child(
                        div()
                            .text_color(rgb(if active { TEXT } else { 0x9db7c7 }))
                            .child(m.label()),
                    )
                    .when(
                        count > 0 && matches!(m, Mode::Changes | Mode::Index | Mode::Stash),
                        |v| {
                            v.child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(rgb(if active { BLUE } else { MUTED }))
                                    .child(count.to_string()),
                            )
                        },
                    )
                    .on_click(
                        cx.listener(move |view, _, _, cx| {
                            view.key(["1", "2", "3", "4", "5"][i], cx)
                        }),
                    )
            }))
            .child(div().flex_1())
            .child(self.control(
                "git-stash",
                tr::git::NEW_STASH.get(),
                "cmd-s",
                false,
                self.can_stash(),
                cx,
            ))
    }

    fn row_data(&self, i: usize) -> (String, u32, String, String) {
        let Some(repo) = &self.repo else {
            return Default::default();
        };
        if let Some(c) = self.change(i) {
            let tone = match c.code {
                'A' => GREEN,
                'M' => GOLD,
                'D' | 'U' => RED,
                _ => BLUE,
            };
            let file = c.path.file_name().unwrap_or_default();
            let parent = c
                .path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .map(display)
                .unwrap_or_default();
            (
                if c.conflict {
                    "!".into()
                } else {
                    c.code.to_string()
                },
                tone,
                clean(&file.to_string_lossy()),
                parent,
            )
        } else {
            match self.mode {
                Mode::History => {
                    let c = &self.commits[i];
                    (
                        short_id(&c.id),
                        BLUE,
                        clean(&c.title),
                        format!("{}  {}", c.date, clean(&c.author)),
                    )
                }
                Mode::Branches => {
                    let name = &repo.branches[i];
                    let active = name == &repo.branch;
                    (
                        if active { "✓" } else { "" }.into(),
                        GREEN,
                        clean(name),
                        if active {
                            tr::git::CURRENT_BRANCH.get().into()
                        } else {
                            String::new()
                        },
                    )
                }
                Mode::Stash => {
                    let s = &repo.stashes[i];
                    let (time, title) = s.label.split_once("  ").unwrap_or(("", &s.label));
                    (
                        format!("#{i}"),
                        GOLD,
                        clean(title),
                        format!("{time}  {}", short_id(&s.id)),
                    )
                }
                _ => Default::default(),
            }
        }
    }

    fn row(&self, i: usize, cx: &Context<Self>) -> impl IntoElement + use<> {
        let (tag, tone, label, hint) = self.row_data(i);
        let active = i == self.cursor;
        let epoch = self.generation;
        let icon = if let Some(change) = self.change(i) {
            if change.conflict {
                Icon::Alert
            } else {
                match classify(&change.path, false) {
                    FileKind::Code => Icon::Code,
                    FileKind::Document => Icon::Text,
                    FileKind::Archive => Icon::Package,
                    FileKind::Image => Icon::Image,
                    FileKind::Audio | FileKind::Video => Icon::Media,
                    _ => Icon::File,
                }
            }
        } else {
            match self.mode {
                Mode::Branches => Icon::Git,
                Mode::History => Icon::Clock,
                _ => Icon::Package,
            }
        };
        let history = self.mode == Mode::History;
        let (tag, hint) = if history {
            (String::new(), format!("{tag}  {hint}"))
        } else {
            (tag, hint)
        };
        let focused = active && self.dialog.is_none();
        div()
            .id(("git-row", i))
            .w_full()
            .h(px(if self.mode == Mode::Branches {
                34.
            } else {
                44.
            }))
            .line_height(px(17.))
            .px_3()
            .flex()
            .gap_2()
            .items_center()
            .overflow_hidden()
            .cursor_pointer()
            .bg(rgb(if focused {
                CURSOR
            } else if active {
                0x1b2832
            } else {
                PANEL
            }))
            .text_color(rgb(if focused { DARK } else { TEXT }))
            .when(!active, |v| v.hover(|s| s.bg(rgb(SOFT))))
            .child(glyph(
                icon,
                if focused {
                    DARK
                } else if tag == "!" {
                    RED
                } else {
                    MUTED
                },
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .justify_center()
                    .child(div().truncate().child(label))
                    .when(!hint.is_empty(), |r| {
                        r.child(
                            div()
                                .truncate()
                                .text_size(px(10.5))
                                .text_color(rgb(if focused { DARK } else { MUTED }))
                                .child(hint),
                        )
                    }),
            )
            .when(!tag.is_empty(), |r| {
                r.child(
                    div()
                        .flex_none()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(if focused { DARK } else { tone }))
                        .child(tag),
                )
            })
            .on_click(cx.listener(move |view, _, _, cx| {
                if view.generation == epoch {
                    view.choose(i, cx);
                }
            }))
    }

    fn rail(&self, cx: &mut Context<Self>) -> AnyElement {
        let count = self.count(self.mode);
        div()
            .w(px(RAIL))
            .flex_none()
            .h_full()
            .min_h_0()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(rgb(PANEL))
            .border_r_1()
            .border_color(rgb(LINE))
            .child(
                div()
                    .h(px(38.))
                    .text_size(px(11.))
                    .text_color(rgb(MUTED))
                    .px_3()
                    .flex_none()
                    .flex()
                    .justify_between()
                    .items_center()
                    .border_b_1()
                    .border_color(rgb(LINE))
                    .child(match self.mode {
                        Mode::Changes => tr::git::WORKING_TREE.get(),
                        Mode::Index => tr::git::INDEX_HEADING.get(),
                        Mode::History => tr::git::FILE_COMMITS.get(),
                        Mode::Branches => tr::git::LOCAL_BRANCHES.get(),
                        Mode::Stash => tr::git::SAVED_CHANGES.get(),
                    })
                    .child(if count > 0 {
                        format!("{} / {}", self.cursor + 1, count)
                    } else {
                        "—".into()
                    }),
            )
            .child(
                uniform_list(
                    "git-rows",
                    count,
                    cx.processor(|view, range: std::ops::Range<usize>, _, cx| {
                        range.map(|i| view.row(i, cx)).collect::<Vec<_>>()
                    }),
                )
                .flex_1()
                .min_h_0()
                .w_full()
                .track_scroll(self.list.clone()),
            )
            .into_any_element()
    }

    fn info(&self, cx: &Context<Self>) -> AnyElement {
        let s = self.repo.as_ref().unwrap();
        match self.mode {
            Mode::Changes if !self.staged.is_empty() => center(
                tr::git::NO_UNSTAGED_CHANGES.get(),
                tr::git::INSPECT_INDEX_HINT.get(),
            ),
            Mode::Changes => center(
                tr::git::WORKING_TREE_CLEAN.get(),
                tr::git::HISTORY_SHORTCUT_HINT.get(),
            ),
            Mode::Index => center(tr::git::NO_STAGED_CHANGES.get(), tr::git::STAGE_HINT.get()),
            Mode::History => center(
                tr::git::FILE_HISTORY.get(),
                if let Some(file) = &self.file {
                    tr::git::no_file_history(&(display(file.strip_prefix(&s.root).unwrap_or(file))))
                } else {
                    tr::git::HISTORY_SELECTION_HINT.get().into()
                },
            ),
            Mode::Stash => center(tr::git::NO_STASHES.get(), tr::git::SAVE_STASH_HINT.get()),
            Mode::Branches => {
                let Some(name) = s.branches.get(self.cursor) else {
                    return center(
                        tr::git::NO_LOCAL_BRANCHES.get(),
                        tr::git::FIRST_COMMIT_REQUIRED.get(),
                    );
                };
                let active = *name == s.branch;
                let dirty = !s.changes.is_empty();
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_3()
                    .px_4()
                    .child(glyph(Icon::Git, BLUE))
                    .when(!active, |v| {
                        v.child(
                            div()
                                .truncate()
                                .max_w(px(500.))
                                .text_color(rgb(MUTED))
                                .child(clean(&s.branch)),
                        )
                    })
                    .child(
                        div()
                            .text_size(px(15.))
                            .max_w(px(500.))
                            .text_color(rgb(BLUE))
                            .truncate()
                            .child(clean(name)),
                    )
                    .when(active, |v| {
                        v.child(
                            div()
                                .text_color(rgb(GREEN))
                                .child(tr::git::CURRENT_BRANCH.get()),
                        )
                    })
                    .when(!active && dirty, |v| {
                        v.child(
                            div()
                                .text_color(rgb(GOLD))
                                .child(tr::git::SWITCH_DIRTY_HINT.get()),
                        )
                    })
                    .when(!active, |v| {
                        v.child(self.control(
                            "git-switch",
                            tr::git::SWITCH_BRANCH.get(),
                            "enter",
                            true,
                            !dirty,
                            cx,
                        ))
                    })
                    .into_any_element()
            }
        }
    }
    fn docs(&self) -> Option<(&Document, Option<&Document>)> {
        match &self.preview {
            Preview::Diff(_, docs) => docs.get(self.scope).map(|d| (d, None)),
            Preview::Patch(doc) => Some((doc, None)),
            Preview::Conflict(_, both) if self.scope == 2 => Some((&both.worktree, None)),
            Preview::Conflict(_, both) => Some((&both.left, Some(&both.right))),
            _ => None,
        }
    }
    fn diff_row(&self, i: usize) -> AnyElement {
        let Some((doc, second)) = self.docs() else {
            return div().into_any_element();
        };
        if let Some(second) = second {
            div()
                .w_full()
                .flex()
                .h(px(ROW))
                .child(
                    line_row(&doc.rows[i], true)
                        .flex_1()
                        .when(self.scope == 1, |v| v.opacity(0.68)),
                )
                .child(
                    line_row(&second.rows[i], true)
                        .flex_1()
                        .border_l_1()
                        .border_color(rgb(LINE))
                        .when(self.scope == 0, |v| v.opacity(0.68)),
                )
                .into_any_element()
        } else {
            line_row(&doc.rows[i], false).w_full().into_any_element()
        }
    }

    fn document(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some((doc, second)) = self.docs() else {
            return self.info(cx);
        };
        if doc.rows.is_empty() {
            return center(tr::git::NO_TEXT_DIFF.get(), tr::git::EMPTY_DIFF_HINT.get());
        }
        let count = doc.rows.len();
        let width = (doc.width as f32 * 7.4 + 122.).max(300.);
        let width = if let Some(other) = second {
            width.max(other.width as f32 * 7.4 + 68.) * 2.
        } else {
            width
        };
        let warning = doc.warning().or_else(|| second.and_then(Document::warning));
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .overflow_hidden()
            .when_some(warning, |v, warning| {
                v.child(
                    div()
                        .px_3()
                        .text_size(px(11.))
                        .text_color(rgb(GOLD))
                        .child(warning),
                )
            })
            .child(
                div()
                    .id("git-horizontal")
                    .size_full()
                    .overflow_x_scroll()
                    .track_scroll(&self.horizontal)
                    .child(
                        uniform_list(
                            "git-lines",
                            count,
                            cx.processor(|view, range: std::ops::Range<usize>, _, _| {
                                range.map(|i| view.diff_row(i)).collect::<Vec<_>>()
                            }),
                        )
                        .w_full()
                        .min_w(px(width))
                        .h_full()
                        .track_scroll(self.lines.clone()),
                    ),
            )
            .into_any_element()
    }

    fn preview_header(&self, cx: &Context<Self>) -> AnyElement {
        let file = match self.mode {
            Mode::Stash => self
                .repo
                .as_ref()
                .and_then(|s| s.stashes.get(self.cursor))
                .map(|s| clean(&s.label))
                .unwrap_or_default(),
            Mode::Branches => tr::git::LOCAL_BRANCHES.get().into(),
            _ => self
                .file
                .as_deref()
                .filter(|_| self.mode == Mode::History || self.change(self.cursor).is_some())
                .map(|p| {
                    display(
                        self.repo
                            .as_ref()
                            .and_then(|s| p.strip_prefix(&s.root).ok())
                            .unwrap_or(p),
                    )
                })
                .unwrap_or_default(),
        };
        let stats = self
            .docs()
            .filter(|(_, r)| r.is_none())
            .map(|(d, _)| (d.additions, d.removals))
            .filter(|(a, r)| a + r > 0);
        let scope = self.scope;
        div()
            .flex_none()
            .min_h(px(38.))
            .px_2()
            .flex()
            .gap_2()
            .items_center()
            .text_size(px(11.))
            .border_b_1()
            .border_color(rgb(LINE))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.))
                    .child(file),
            )
            .when_some(stats, |v, (added, removed)| {
                v.child(
                    div()
                        .flex_none()
                        .text_color(rgb(GREEN))
                        .child(format!("+{added}")),
                )
                .child(
                    div()
                        .flex_none()
                        .text_color(rgb(RED))
                        .child(format!("−{removed}")),
                )
            })
            .when_some(
                match &self.preview {
                    Preview::Diff(d, _) if d.hunks.len() > 1 => Some(d.hunks.len()),
                    _ => None,
                },
                |v, len| {
                    let title = if scope == 0 {
                        tr::git::whole_file(&len)
                    } else {
                        tr::git::Hunk {
                            len: &len,
                            scope: &scope,
                        }
                        .render()
                    };
                    v.child(self.control("git-prev-hunk", "←", "left", false, scope > 0, cx))
                        .child(
                            div()
                                .id("git-hunk")
                                .flex_none()
                                .h(px(26.))
                                .px_1()
                                .rounded(px(4.))
                                .flex()
                                .items_center()
                                .hover(|s| s.bg(rgb(SOFT)))
                                .text_color(rgb(if scope == 0 { MUTED } else { BLUE }))
                                .cursor_pointer()
                                .tooltip(|_, cx| {
                                    cx.new(|_| kit::Tip(tr::git::SHOW_WHOLE_FILE.get().into()))
                                        .into()
                                })
                                .child(title)
                                .on_click(cx.listener(|v, _, _, cx| v.set_scope(0, cx))),
                        )
                        .child(self.control("git-next-hunk", "→", "right", false, scope < len, cx))
                },
            )
            .when(matches!(self.preview, Preview::Diff(..)), |v| {
                let label = match (self.mode, scope) {
                    (Mode::Index, 0) => tr::git::UNSTAGE_FILE.get(),
                    (Mode::Index, _) => tr::git::UNSTAGE_HUNK.get(),
                    (_, 0) => tr::git::STAGE_FILE.get(),
                    (_, _) => tr::git::STAGE_HUNK.get(),
                };
                v.child(self.control("git-toggle", label, "space", true, true, cx))
            })
            .when(matches!(self.preview, Preview::Conflict(..)), |v| {
                v.child(self.control(
                    "git-resolve",
                    tr::git::RESOLVE_BUTTON.get(),
                    "enter",
                    true,
                    true,
                    cx,
                ))
            })
            .when(
                self.mode == Mode::Stash && matches!(self.preview, Preview::Patch(..)),
                |v| {
                    v.child(self.control(
                        "git-apply-stash",
                        tr::git::APPLY_STASH_BUTTON.get(),
                        "enter",
                        true,
                        true,
                        cx,
                    ))
                },
            )
            .into_any_element()
    }

    fn detail(&self, cx: &mut Context<Self>) -> AnyElement {
        let body = match &self.preview {
            _ if self.loading => center(tr::git::REFRESHING.get(), ""),
            Preview::Loading => center(tr::git::LOADING.get(), ""),
            Preview::Problem(error) => center(clean(error), tr::git::RETRY_HINT.get()),
            _ => self.document(cx),
        };
        div()
            .flex_1()
            .h_full()
            .min_w_0()
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(self.preview_header(cx))
            .when(matches!(self.preview, Preview::Conflict(..)), |v| {
                v.child(
                    div()
                        .flex_none()
                        .h(px(38.))
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_3()
                        .bg(rgb(PANEL))
                        .children(
                            [Side::Ours, Side::Theirs, Side::Manual]
                                .into_iter()
                                .enumerate()
                                .map(|(i, side)| {
                                    let id = ["git-ours", "git-theirs", "git-manual"][i];
                                    kit::button(
                                        id,
                                        if i == self.scope {
                                            ButtonTone::Active
                                        } else {
                                            ButtonTone::Quiet
                                        },
                                    )
                                    .child(side_name(side))
                                    .on_click(cx.listener(move |v, _, _, cx| v.set_scope(i, cx)))
                                }),
                        )
                        .child(
                            div()
                                .flex_1()
                                .text_right()
                                .text_size(px(11.))
                                .text_color(rgb(GOLD))
                                .child(tr::git::WHOLE_FILE_CHOICE.get()),
                        ),
                )
                .when(self.scope != 2, |v| {
                    v.child(
                        div()
                            .h(px(25.))
                            .flex_none()
                            .flex()
                            .text_size(px(11.))
                            .child(
                                div()
                                    .flex_1()
                                    .px_3()
                                    .bg(rgb(0x342223))
                                    .text_color(rgb(RED))
                                    .child(side_name(Side::Ours)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .px_3()
                                    .bg(rgb(0x1d3228))
                                    .text_color(rgb(GREEN))
                                    .child(side_name(Side::Theirs)),
                            ),
                    )
                })
            })
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .flex()
                    .overflow_hidden()
                    .child(body),
            )
            .into_any_element()
    }

    fn footer(&self) -> AnyElement {
        let bar = div()
            .min_h(px(33.))
            .flex_none()
            .px_3()
            .flex()
            .gap_3()
            .items_center()
            .border_t_1()
            .border_color(rgb(LINE))
            .bg(rgb(PANEL))
            .text_size(px(11.))
            .text_color(rgb(MUTED));
        if self.writing {
            return bar
                .text_color(rgb(GOLD))
                .child(tr::git::APPLYING.get())
                .into_any_element();
        }
        if let Some((message, error)) = &self.message {
            let tone = if *error { RED } else { GREEN };
            return bar
                .child(glyph(if *error { Icon::Alert } else { Icon::Check }, tone))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .whitespace_normal()
                        .max_h(px(65.))
                        .overflow_hidden()
                        .text_color(rgb(tone))
                        .child(clean(message)),
                )
                .into_any_element();
        }
        let hint = |key: &str, action: &'static str| {
            div()
                .flex_none()
                .flex()
                .gap_1()
                .items_center()
                .child(kit::key(key))
                .child(action)
        };
        let mut bar = bar.child(hint("↑↓", tr::git::SELECT.get()));
        if self.docs().is_some() {
            bar = bar.child(hint("PgUp PgDn", tr::git::SCROLL.get()));
        }
        let mut bar = bar.child(div().flex_1());
        match &self.preview {
            Preview::Diff(d, _) => {
                if d.hunks.len() > 1 {
                    bar = bar.child(hint("← →", tr::git::FILE_OR_HUNK.get()));
                }
                bar.child(hint("↵", tr::git::REVEAL_FILE.get()))
            }
            Preview::Conflict(..) => bar.child(hint("← →", tr::git::CHOOSE_SIDE.get())),
            Preview::Patch(_) if self.mode == Mode::History => {
                bar.child(hint("↵", tr::git::REVEAL_FILE.get()))
            }
            Preview::Patch(_) if self.mode == Mode::Stash => {
                bar.child(tr::git::STASH_RETAINED_HINT.get())
            }
            _ => bar.child(tr::git::LOCAL_GIT_ONLY.get()),
        }
        .into_any_element()
    }

    fn modal(&self, dialog: Dialog, cx: &Context<Self>) -> AnyElement {
        let s = self.repo.as_ref().unwrap();
        let branch = clean(&s.branch);
        let (title, context, notice, accept) = match dialog {
            Dialog::Commit => (
                if s.merging {
                    tr::git::COMPLETE_MERGE.get()
                } else {
                    tr::git::LOCAL_COMMIT.get()
                },
                tr::git::StagedFiles {
                    branch: &branch,
                    count: &self.staged.len(),
                }
                .render(),
                tr::git::COMMIT_NOTICE.get(),
                tr::git::COMMIT.get(),
            ),
            Dialog::Save => (
                tr::git::SAVE_STASH.get(),
                format!("{branch}   ·   {}", display(&s.root)),
                tr::git::SAVE_STASH_NOTICE.get(),
                tr::git::SAVE_STASH_BUTTON.get(),
            ),
            Dialog::Apply => (
                tr::git::APPLY_STASH.get(),
                clean(&s.stashes[self.cursor].label),
                tr::git::APPLY_STASH_NOTICE.get(),
                tr::git::APPLY.get(),
            ),
            Dialog::Switch => (
                tr::git::SWITCH_BRANCH_TITLE.get(),
                format!("{branch}   →   {}", clean(&s.branches[self.cursor])),
                tr::git::SWITCH_BRANCH_NOTICE.get(),
                tr::git::SWITCH.get(),
            ),
            Dialog::Resolve(side) => (
                tr::git::RESOLVE_CONFLICT.get(),
                format!(
                    "{}   ·   {}",
                    side_name(side),
                    display(&self.change(self.cursor).unwrap().path)
                ),
                if side == Side::Manual {
                    tr::git::RESOLVE_MANUAL_NOTICE.get()
                } else {
                    tr::git::RESOLVE_REPLACE_NOTICE.get()
                },
                tr::git::RESOLVE.get(),
            ),
        };
        div()
            .id("git-dialog")
            .absolute()
            .inset_0()
            .occlude()
            .bg(rgba(0x060b12ab))
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .w(px(556.))
                    .rounded(px(7.))
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .bg(rgb(PANEL))
                    .p_4()
                    .gap_3()
                    .shadow_lg()
                    .border_1()
                    .border_color(rgb(0x476479))
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .items_center()
                            .text_size(px(14.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(glyph(Icon::Git, BLUE))
                            .child(title),
                    )
                    .child(
                        div()
                            .id("git-dialog-context")
                            .whitespace_normal()
                            .max_h(px(68.))
                            .overflow_y_scroll()
                            .text_color(rgb(BLUE))
                            .child(context),
                    )
                    .when(dialog == Dialog::Commit, |v| {
                        v.child(
                            div()
                                .bg(rgb(BASE))
                                .py_1()
                                .rounded(px(4.))
                                .px_2()
                                .flex()
                                .flex_col()
                                .children(self.staged.iter().take(6).map(|&ix| {
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            div()
                                                .flex_none()
                                                .text_color(rgb(MUTED))
                                                .child(s.changes[ix].code.to_string()),
                                        )
                                        .child(
                                            div()
                                                .min_w_0()
                                                .truncate()
                                                .child(display(&s.changes[ix].path)),
                                        )
                                }))
                                .when(self.staged.len() > 6, |v| {
                                    v.child(
                                        div()
                                            .text_color(rgb(MUTED))
                                            .child(format!("+ {}", self.staged.len() - 6)),
                                    )
                                }),
                        )
                    })
                    .child(
                        div()
                            .whitespace_normal()
                            .text_color(rgb(MUTED))
                            .text_size(px(11.))
                            .child(notice),
                    )
                    .when(dialog.input(), |v| {
                        v.child(
                            div()
                                .h(px(34.))
                                .rounded(px(4.))
                                .px_2()
                                .flex()
                                .flex_col()
                                .justify_center()
                                .border_1()
                                .border_color(rgb(BLUE))
                                .bg(rgb(BASE))
                                .child(self.field.clone()),
                        )
                    })
                    .when_some(self.message.as_ref(), |v, (msg, _)| {
                        v.child(div().text_color(rgb(RED)).child(msg.clone()))
                    })
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .border_t_1()
                            .border_color(rgb(LINE))
                            .pt_3()
                            .justify_end()
                            .child(
                                command_button(
                                    "git-abort",
                                    tr::common::CANCEL_BUTTON.get(),
                                    "Esc",
                                    ButtonTone::Quiet,
                                )
                                .on_click(cx.listener(|v, _, _, cx| v.escape(cx))),
                            )
                            .child(
                                kit::button("git-confirm", ButtonTone::Primary)
                                    .child(accept)
                                    .child("↵")
                                    .on_click(cx.listener(|v, _, _, cx| v.confirm(cx))),
                            ),
                    ),
            )
            .into_any_element()
    }
}

impl Render for GitScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.focus_pending {
            self.focus_pending = false;
            if self.dialog.is_some_and(Dialog::input) {
                self.field.read(cx).focus_handle.focus(window);
            } else {
                self.focus_handle.focus(window);
            }
        }
        let content = if self.repo.is_some() {
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .child(self.tabs(cx))
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .flex()
                        .child(self.rail(cx))
                        .child(self.detail(cx)),
                )
                .child(self.footer())
                .into_any_element()
        } else {
            let empty = if let Preview::Problem(msg) = &self.preview {
                center(clean(msg), tr::git::OPEN_REPOSITORY_HINT.get())
            } else {
                center(tr::git::READING_REPOSITORY.get(), display(&self.folder))
            };
            div().flex_1().min_h_0().child(empty).into_any_element()
        };
        div()
            .id("git-view")
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(rgb(BASE))
            .font_family(crate::platform::MONO_FONT)
            .text_size(px(12.))
            .line_height(px(ROW))
            .text_color(rgb(TEXT))
            .key_context("RoveGit")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|s, key: &GitKey, _, cx| s.key(key.0, cx)))
            .on_action(cx.listener(|s, _: &crate::app::Open, _, cx| s.key("enter", cx)))
            .on_action(cx.listener(|s, _: &crate::app::CloseTab, _, cx| s.escape(cx)))
            .on_action(cx.listener(|s, _: &crate::app::Refresh, _, cx| s.key("cmd-r", cx)))
            .child(self.header(cx))
            .child(content)
            .when_some(self.dialog, |v, d| v.child(self.modal(d, cx)))
    }
}
