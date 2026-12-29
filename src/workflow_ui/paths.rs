//! Locations shown before a transfer. Formatting here never changes a path on disk.
use super::{GREEN, MUTED, TEXT, Tip, clean, fit_path, rgb, tr};
use gpui::{prelude::*, *};
use std::path::Path;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

struct PathTip(Tip);

impl Render for PathTip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.0
            .panel()
            .id("full-path")
            .max_h(px(300.))
            .overflow_y_scroll()
    }
}

// Prefer breaks between components. A single filename can exceed the width
// of the entire dialog, including when written without any spaces.
fn wrap(value: &str, columns: usize) -> String {
    let mut result = String::with_capacity(value.len());
    let mut used = 0;
    for part in value.split_inclusive('/') {
        let width = part.width();
        if width <= columns && used + width > columns {
            result.push('\n');
            used = 0;
        }
        for cluster in part.graphemes(true) {
            let width = cluster.width();
            if used > 0 && used + width > columns {
                result.push('\n');
                used = 0;
            }
            result.push_str(cluster);
            used += width;
        }
    }
    result
}

pub(super) fn tooltip(value: &str, cx: &mut App) -> AnyView {
    cx.new(|_| PathTip(Tip(wrap(value, 72).into()))).into()
}

pub(crate) fn label(id: impl Into<ElementId>, path: String, columns: usize) -> Stateful<Div> {
    div()
        .id(id)
        // The parent is a column. Give the label its full width and let
        // fit_path preserve the suffix instead of applying a second ellipsis.
        .w_full()
        .min_w_0()
        .whitespace_nowrap()
        .overflow_hidden()
        .child(fit_path(&path, columns))
        .hoverable_tooltip(move |_, cx| tooltip(&path, cx))
}

// A 620px dialog leaves 500px for the path. Fit two lines without pushing
// the buttons offscreen. The complete location remains available on hover.
fn preview(value: &str) -> String {
    let text = wrap(value, 60);
    let mut lines = text.lines();
    let first = lines.next().unwrap_or_default();
    let last = lines.next_back().unwrap_or_default();
    if lines.next().is_none() {
        return text;
    }
    format!("{first}\n…{last}")
}

fn locations(local: &Path, remote: &Path, authority: &str, upload: bool) -> [String; 2] {
    let mut paths = [clean(local), format!("sftp://{authority}{}", clean(remote))];
    if !upload {
        paths.swap(0, 1);
    }
    paths
}

pub(crate) fn transfer(local: &Path, remote: &Path, authority: &str, upload: bool) -> Div {
    pair(
        locations(local, remote, authority, upload),
        Some(usize::from(upload)),
    )
}

pub(crate) fn relay(plan: &crate::sftp::relay::Plan) -> Div {
    pair(
        [
            format!("sftp://{}{}", plan.from, clean(&plan.source)),
            format!("sftp://{}{}", plan.to, clean(&plan.target)),
        ],
        None,
    )
}

fn pair(paths: [String; 2], server: Option<usize>) -> Div {
    let captions = [tr::compare::FROM.get(), tr::common::TO.get()];
    div()
        .flex()
        .flex_col()
        .gap_1()
        .children(paths.into_iter().enumerate().map(|(i, value)| {
            div()
                .flex()
                .items_start()
                .gap_2()
                .line_height(px(19.))
                .child(
                    div()
                        .w(px(76.))
                        .flex_none()
                        .text_color(rgb(MUTED))
                        .child(captions[i]),
                )
                .child(
                    div()
                        .id(("transfer-path", i))
                        .flex_1()
                        .min_w_0()
                        .whitespace_normal()
                        .text_color(rgb(if server.is_none_or(|index| index == i) {
                            GREEN
                        } else {
                            TEXT
                        }))
                        .child(preview(&value))
                        .hoverable_tooltip(move |_, cx| tooltip(&value, cx)),
                )
        }))
}

#[cfg(test)]
mod tests {
    use super::{locations, preview, wrap};
    use std::path::Path;
    use unicode_width::UnicodeWidthStr;

    #[test]
    fn upload_and_download_reverse_the_same_unmodified_locations() {
        let local = Path::new(
            "/Users/person/Desktop/Projects/sample/target/checks/rove-pi-abcdefgh/download",
        );
        let remote = Path::new("/srv/releases/наш проект");
        let server = "dev@[::1]:2201";
        let upload = locations(local, remote, server, true);
        let download = locations(local, remote, server, false);
        assert_eq!(upload[1], "sftp://dev@[::1]:2201/srv/releases/наш проект");
        assert_eq!(upload, [download[1].clone(), download[0].clone()]);
        let text = preview(&upload[0]);
        assert_eq!(text.lines().count(), 2);
        assert!(text.ends_with("/download") || text.ends_with("\ndownload"));
        assert_eq!(text.replace('\n', ""), local.to_string_lossy());
    }

    #[test]
    fn deep_paths_keep_the_host_and_destination_with_a_lossless_full_view() {
        let value = format!(
            "sftp://team@server:2022/{}/release-v2",
            "long-folder/".repeat(90)
        );
        let short = preview(&value);
        assert!(short.starts_with("sftp://team@server:2022/"));
        assert!(short.contains('…') && short.ends_with("release-v2"));
        assert_eq!(short.lines().count(), 2);
        assert_eq!(wrap(&value, 72).replace('\n', ""), value);
    }

    #[test]
    fn unbroken_paths_wrap_on_graphemes_without_losing_combining_marks() {
        let value = format!("/work/{}.txt", "e\u{301}資料".repeat(90));
        let full = wrap(&value, 72);
        assert!(
            full.lines()
                .all(|line| line.width() <= 72 && !line.starts_with('\u{301}'))
        );
        assert_eq!(full.replace('\n', ""), value);
        assert!(preview(&value).ends_with(".txt"));
        assert_eq!(preview("/home/me"), "/home/me");
    }
}
