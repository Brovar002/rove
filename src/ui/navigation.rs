use super::*;
use crate::tr;
use std::path::PathBuf;

/// Keep exact paths for clicks even if a component needs lossy display.
fn crumbs(path: &Path, home: &Path) -> Vec<(PathBuf, String)> {
    let mut parts = Vec::new();
    for ancestor in path.ancestors().take(5) {
        let label = if ancestor == home {
            "~".to_owned()
        } else {
            ancestor
                .file_name()
                .map_or_else(|| "/".to_owned(), |n| n.to_string_lossy().into_owned())
        };
        parts.push((ancestor.to_owned(), label));
        if ancestor == home {
            break;
        }
    }
    parts.reverse();
    if parts.len() == 5 && parts[0].0 != home && parts[0].0.parent().is_some() {
        parts[0].1 = "…".into();
    }
    parts
}

/// Keep the distinguishing suffix visible, even with combining marks or emoji.
pub(crate) fn fit_name(text: &str, columns: usize) -> String {
    use unicode_segmentation::UnicodeSegmentation;
    use unicode_width::UnicodeWidthStr;
    if text.len() <= columns {
        return text.to_owned();
    }
    let columns = columns.max(1);
    let tail = (columns - 1) * 3 / 7;
    let mut head = columns - 1 - tail;
    // Printable ASCII is one column per byte. Keep the Unicode path for
    // grapheme clusters, control characters and double-width file names.
    if text.as_bytes().iter().all(|b| (b' '..=b'~').contains(b)) {
        return format!("{}…{}", &text[..head], &text[text.len() - tail..]);
    }
    if text.width() <= columns {
        return text.to_owned();
    }
    let mut lo = 0;
    for g in text.graphemes(true) {
        let Some(left) = head.checked_sub(g.width()) else {
            break;
        };
        head = left;
        lo += g.len();
    }
    let mut remaining = tail;
    let mut hi = text.len();
    for g in text.graphemes(true).rev() {
        let Some(left) = remaining.checked_sub(g.width()) else {
            break;
        };
        remaining = left;
        hi -= g.len();
    }
    format!("{}…{}", &text[..lo], &text[hi..])
}

/// st_mode strings always contain ten ASCII characters. Display the ordinary
/// permission triples in a readable form without implying an ACL check.
fn mode_hint(mode: &str) -> String {
    let Some(bits) = mode.as_bytes().get(1..10) else {
        return mode.to_owned();
    };
    let groups = [
        tr::panels::OWNER.get(),
        tr::panels::GROUP.get(),
        tr::panels::OTHERS.get(),
    ];
    let mut lines = vec![if mode.starts_with('l') {
        tr::panels::SYMLINK_PERMISSIONS.get().to_owned()
    } else {
        tr::panels::UNIX_PERMISSIONS.get().to_owned()
    }];
    for (group, flags) in groups.into_iter().zip(bits.as_chunks::<3>().0) {
        let mut words = Vec::new();
        if flags[0] == b'r' {
            words.push(tr::panels::READ.get());
        }
        if flags[1] == b'w' {
            words.push(tr::panels::WRITE.get());
        }
        if matches!(flags[2], b'x' | b's' | b't') {
            words.push(if mode.starts_with('d') {
                tr::panels::TRAVERSE.get()
            } else {
                tr::panels::EXECUTE.get()
            });
        }
        if words.is_empty() {
            words.push(tr::panels::NONE.get());
        }
        lines.push(format!("{group}   {}", words.join(", ")));
    }
    lines.join("\n")
}

impl Rove {
    pub(super) fn name_gutter(&self) -> f32 {
        if self.places.icons { 35. } else { 22. }
    }

    pub(super) fn breadcrumbs(&self, pane: usize, cx: &Context<Self>) -> Div {
        let tab = self.panes[pane].tab();
        let parts = crumbs(&tab.path, &self.home);
        let last = parts.len().saturating_sub(1);
        let mut row = div()
            .flex()
            .items_center()
            .min_w_0()
            .flex_1()
            .overflow_hidden();
        let mut root = false;
        for (i, (path, label)) in parts.into_iter().enumerate() {
            if i > 0 && !root {
                row = row.child(
                    div()
                        .flex_none()
                        .text_color(rgb(MUTED))
                        .opacity(0.7)
                        .child("/"),
                );
            }
            root = label == "/";
            if i == last {
                row = row.child(
                    div()
                        .min_w_0()
                        .max_w(px(174.))
                        .px(px(3.))
                        .truncate()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(if pane == self.active { CURSOR } else { TEXT }))
                        .child(label),
                );
            } else {
                row = row.child(
                    div()
                        .id(("crumb", pane * 8 + i))
                        .min_w(px(13.))
                        .max_w(px(100.))
                        .px(px(3.))
                        .truncate()
                        .cursor_pointer()
                        .text_color(rgb(MUTED))
                        .hover(|s| s.text_color(rgb(TEXT)).underline())
                        .child(label)
                        .on_click(cx.listener(move |this, _, w, cx| {
                            cx.stop_propagation();
                            this.activate(pane, w, cx);
                            this.navigate(pane, path.clone(), true, cx);
                        })),
                );
            }
        }
        row
    }

    pub(super) fn pane_summary(&self, pane: usize, panel_width: f32, cx: &Context<Self>) -> Div {
        let tab = self.panes[pane].tab();
        let selected = tab.selection.len();
        let counts = tab.counts;
        let filtered = !tab.filter.is_empty();
        let bar = div()
            .h(px(28.))
            .flex_none()
            .px(px(10.))
            .flex()
            .gap(px(9.))
            .items_center()
            .border_t_1()
            .border_color(rgb(LINE))
            .bg(rgb(0x1b252e))
            .text_size(px(11.))
            .text_color(rgb(MUTED));
        if self.active == pane
            && let Some(message) = &self.status
        {
            return bar
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(rgb(TEXT))
                        .child(message.clone()),
                )
                .child(
                    div()
                        .id("status-clear")
                        .cursor_pointer()
                        .text_color(rgb(DIRECTORY))
                        .px_1()
                        .child("×")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.status = None;
                            cx.notify();
                        })),
                );
        }
        if tab.loading && tab.entries.is_empty() {
            return bar.child(tr::panels::READING.get());
        }
        let total = if selected > 0 {
            counts.selected_bytes
        } else {
            counts.bytes
        };
        let tone = if selected > 0 {
            MARKED
        } else if filtered {
            ACCENT
        } else {
            DIRECTORY
        };
        let has_files = if selected > 0 {
            counts.selected_files > 0
        } else {
            counts.files > 0
        };
        let formatted = if has_files {
            files::human_size(total)
        } else {
            String::new()
        };
        let mut left = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(10.))
            .text_color(rgb(tone));
        let characters = if selected > 0 || filtered {
            let info = if selected > 0 {
                tr::panels::SelectedCount {
                    selected: &selected,
                    total: &tab.entries.len(),
                }
                .render()
            } else {
                tr::panels::VisibleCount {
                    shown: &tab.visible.len(),
                    total: &tab.entries.len(),
                }
                .render()
            };
            let width = info.chars().count() + 3;
            left = left
                .child(icon(
                    if filtered && selected == 0 {
                        Icon::Filter
                    } else {
                        Icon::Check
                    },
                    rgb(tone).into(),
                ))
                .child(info);
            width
        } else if self.places.icons {
            let dirs = counts.dirs.to_string();
            let files = counts.files.to_string();
            let width = dirs.len() + files.len() + 9;
            let block = |glyph: Icon, value: String, tip: &'static str, color| {
                div()
                    .id((tip, pane))
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .child(icon(glyph, rgb(color).into()))
                    .child(value)
                    .tooltip(move |_, cx| cx.new(|_| Hint(tip)).into())
            };
            let dir_tone = if self.active == pane { ACCENT } else { MUTED };
            left = left
                .child(block(
                    Icon::Folder,
                    dirs,
                    tr::panels::FOLDERS.get(),
                    dir_tone,
                ))
                .child(block(Icon::File, files, tr::panels::FILES.get(), MUTED));
            width
        } else {
            let info = tr::panels::ItemCounts {
                files: &counts.files,
                folders: &counts.dirs,
            }
            .render();
            let width = info.chars().count();
            left = left.child(info);
            width
        };
        let readonly = tab.archive.as_ref().is_some_and(|view| !view.writable());
        let rights = tab
            .current_entry()
            .filter(|_| tab.results.is_none())
            .and_then(|e| e.permissions());
        let count = characters + formatted.chars().count();
        let free = panel_width - 64. - (count as f32 * 6.7) - if readonly { 82. } else { 0. };
        let rights = rights.filter(|_| free >= 165.);
        let name_limit = ((free - if rights.is_some() { 90. } else { 0. }) / 6.7) as usize;
        let rule = || div().w(px(1.)).h(px(12.)).flex_none().bg(rgb(LINE));
        bar.child(left)
            .when(has_files, |v| {
                v.child(rule()).child(
                    div()
                        .id(("file-size", pane))
                        .flex_none()
                        .text_color(rgb(if selected > 0 { MARKED } else { MUTED }))
                        .tooltip(|_, cx| cx.new(|_| Hint(tr::panels::SIZE_TOTAL_HINT.get())).into())
                        .child(formatted),
                )
            })
            .when(readonly, |s| {
                s.child(
                    div()
                        .flex_none()
                        .text_color(rgb(0xd3b2d8))
                        .child(tr::panels::READ_ONLY.get()),
                )
            })
            .child(
                div().flex_1().text_right().min_w_0().truncate().child(
                    tab.current_entry()
                        .filter(|_| name_limit > 5)
                        .map(|e| {
                            if tab.results.is_some() {
                                let path = e.path.strip_prefix(&tab.path).unwrap_or(&e.path);
                                fit_name(&crate::workflow_ui::clean(path), name_limit)
                            } else {
                                fit_name(&e.name, name_limit)
                            }
                        })
                        .unwrap_or_default(),
                ),
            )
            .when_some(rights, |s, mode| {
                let label = mode.clone();
                s.child(rule()).child(
                    div()
                        .id(("permissions", pane))
                        .flex_none()
                        .text_color(rgb(if self.active == pane {
                            DIRECTORY
                        } else {
                            MUTED
                        }))
                        .hover(|style| style.text_color(rgb(TEXT)))
                        .tooltip(move |_, cx| {
                            cx.new(|_| crate::kit::Tip(mode_hint(&label).into())).into()
                        })
                        .child(mode),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::{crumbs, fit_name, mode_hint};
    use std::path::Path;
    #[test]
    fn permission_tooltip_explains_special_modes() {
        let modes = mode_hint("drwxr-x--T");
        assert!(modes.contains(crate::tr::panels::TRAVERSE.get()));
        assert!(modes.ends_with(crate::tr::panels::NONE.get()));
        assert!(mode_hint("-rws------").contains(crate::tr::panels::EXECUTE.get()));
    }
    #[test]
    fn preserves_both_ends_and_whole_graphemes() {
        assert_eq!(fit_name("folder", 7), "folder");
        assert_eq!(fit_name("example", 0), "…");
        assert_eq!(fit_name("example", 1), "…");
        assert_eq!(fit_name("short", 5), "short");
        assert_eq!(fit_name("file-with-suffix", 6), "fil…ix");
        assert_eq!(fit_name("filename123", 8), "file…123");
        assert_eq!(fit_name("ab👩‍💻efghij", 8), "ab👩‍💻…hij");
        assert_eq!(fit_name("e\u{301}longname", 4), "e\u{301}l…e");
    }
    #[test]
    fn exact_breadcrumb_targets_and_home_boundary() {
        let home = Path::new("/Users/test");
        let p = home.join("one/two");
        let c = crumbs(&p, home);
        assert_eq!(c[0], (home.to_owned(), "~".to_owned()));
        assert_eq!(c[1].0, home.join("one"));
        assert_eq!(crumbs(Path::new("/"), home)[0].1, "/");
        let c = crumbs(&p.join("a/b/c/d/e"), home);
        assert_eq!(c.len(), 5);
        assert_eq!(c[0], (p.join("a"), "…".into()));
        let mut ancestor = home.join("one/two/a/b/c/d/e");
        for (target, _) in c.iter().rev() {
            assert_eq!(target, &ancestor);
            ancestor.pop();
        }
    }
}
