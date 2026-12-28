//! Search tabs reuse the panel grid. The final column locates the hit and
//! the bottom command row shows actions that make sense for the query.
use super::*;
use crate::{app::results::Results, tr::results_panel as text};

pub(super) const WIDTH: f32 = 152.;

fn location(root: &Path, path: &Path, line: Option<usize>) -> String {
    let parent = path.parent().unwrap_or(root);
    let rel = parent.strip_prefix(root).unwrap_or(parent);
    let folder = if rel.as_os_str().is_empty() {
        ".".to_string()
    } else {
        crate::workflow_ui::clean(rel)
    };
    short_location(&folder, line)
}

// Drop whole leading components first. A middle ellipsis could hide the
// only difference between crates/search/src/lib.rs and crates/store/src/lib.rs.
fn short_location(folder: &str, line: Option<usize>) -> String {
    use unicode_width::UnicodeWidthStr;
    let suffix = line.map(|n| format!(":{n}")).unwrap_or_default();
    let budget = 18usize.saturating_sub(suffix.len()).max(1);
    if folder.width() <= budget {
        return format!("{folder}{suffix}");
    }
    let mut rest = folder;
    while let Some((_, tail)) = rest.split_once('/') {
        if tail.width() + 2 <= budget {
            return format!("…/{tail}{suffix}");
        }
        if !tail.contains('/') {
            break;
        }
        rest = tail;
    }
    let clipped = if rest != folder && budget > 3 {
        format!("…/{}", navigation::fit_name(rest, budget - 2))
    } else {
        navigation::fit_name(folder, budget)
    };
    format!("{clipped}{suffix}")
}

pub(super) fn origin(pane: usize, row: usize, tab: &Tab, path: &Path, color: u32) -> Stateful<Div> {
    let line = tab
        .results
        .as_ref()
        .and_then(|s| s.position(path))
        .map(|(line, _)| line);
    let label = location(&tab.path, path, line);
    let full = crate::workflow_ui::clean(path);
    let tip = match line {
        Some(n) => format!("{full}:{n}"),
        None => full,
    };
    detail_cell(WIDTH, label, color)
        .id(("hit-origin", row * 2 + pane))
        .tooltip(move |_, cx| cx.new(|_| NameHint(tip.clone().into())).into())
}

pub(super) fn heading(panel: &Results, root: &Path, home: &Path) -> Div {
    let scope = files::compact_path(root, Some(home));
    div()
        .w_full()
        .min_w_0()
        .flex()
        .gap_2()
        .items_center()
        .child(icon(Icon::Search, rgb(ACCENT).into()))
        .child(
            div()
                .min_w_0()
                .flex_1()
                .truncate()
                .child(crate::workflow_ui::fit_path(
                    &scope,
                    if panel.partial { 32 } else { 39 },
                )),
        )
        .when(panel.partial, |row| {
            row.child(
                div()
                    .flex_none()
                    .text_color(rgb(MARKED))
                    .child(text::PARTIAL.get()),
            )
        })
}

impl Rove {
    pub(super) fn result_actions(&self, panel: &Results, cx: &Context<Self>) -> Div {
        let tab = self.panes[self.active].tab();
        let stats = &panel.stats;
        let progress = if tab.loading {
            crate::tr::search::SEARCHING.get().to_owned()
        } else if tab.dirty {
            crate::tr::file_menu::STALE.get().to_owned()
        } else if stats.limit {
            crate::tr::common::LIMIT_REACHED.get().to_owned()
        } else {
            text::Summary {
                checked: &stats.checked,
                skipped: &(stats.inaccessible + stats.skipped),
            }
            .render()
        };
        let action = |id: &'static str, cmd: Command, key: &'static str, label: &'static str| {
            div()
                .id(id)
                .flex_none()
                .h_full()
                .flex()
                .items_center()
                .gap_2()
                .px_2()
                .cursor_pointer()
                .hover(|s| s.bg(rgb(0x253441)))
                .child(div().text_color(rgb(ACCENT)).child(key))
                .child(div().text_color(rgb(TEXT)).child(label))
                .on_click(cx.listener(move |this, _, w, cx| this.execute(cmd, w, cx)))
        };
        let info = stats.first_error.clone().unwrap_or_else(|| panel.label());
        div()
            .flex_none()
            .h(px(36.))
            .flex()
            .items_center()
            .px_2()
            .gap_2()
            .overflow_hidden()
            .border_t_1()
            .border_color(rgb(LINE))
            .bg(rgb(PANEL))
            .text_size(px(11.5))
            .when(tab.current_entry().is_some(), |bar| {
                bar.child(action(
                    "result-reveal",
                    Command::Open,
                    "↵",
                    if tab.current_entry().is_some_and(|e| e.is_dir) {
                        crate::tr::panels::OPEN.get()
                    } else {
                        text::OPEN_FOLDER.get()
                    },
                ))
            })
            .child(action(
                "result-refine",
                Command::Search,
                hotkey!(option, "F7"),
                text::REFINE.get(),
            ))
            .child(action(
                "result-refresh",
                Command::Refresh,
                hotkey!(primary, "R"),
                text::REFRESH.get(),
            ))
            .child(
                div()
                    .id("result-progress")
                    .min_w_0()
                    .flex_1()
                    .text_right()
                    .truncate()
                    .text_color(rgb(if panel.partial { MARKED } else { MUTED }))
                    .child(progress)
                    .tooltip(move |_, cx| cx.new(|_| NameHint(info.clone().into())).into()),
            )
            .child(action(
                "result-close",
                Command::Parent,
                "⌫",
                text::CLOSE.get(),
            ))
    }
}

#[cfg(test)]
mod tests {
    use super::{location, short_location};
    use std::path::Path;

    #[test]
    fn short_locations_prioritize_distinguishing_folders_and_line_numbers() {
        use unicode_width::UnicodeWidthStr;
        assert_eq!(
            short_location("crates/search/src", Some(14)),
            "…/search/src:14"
        );
        assert_eq!(
            short_location("crates/store/src", Some(14)),
            "…/store/src:14"
        );
        let u = short_location("исходники/очень-длинный-каталог/папка", Some(24561));
        assert!(u.width() <= 18 && u.ends_with("/папка:24561"));
    }
    #[test]
    fn columns_disambiguate_duplicate_names_and_keep_match_lines() {
        let root = Path::new("/folder");
        assert_eq!(
            location(root, Path::new("/folder/a/task.rs"), Some(33)),
            "a:33"
        );
        assert_eq!(
            location(root, Path::new("/folder/b/task.rs"), Some(2)),
            "b:2"
        );
        assert_eq!(location(root, Path::new("/folder/readme"), None), ".");
        assert!(!location(root, Path::new("/folder/a\nb/item"), None).contains('\n'));
    }
}
