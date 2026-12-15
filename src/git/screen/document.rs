//! Bound rendered content independently of Git's own output limits. Original
//! bytes used by stage/unstage are never reconstructed from these lines.
use crate::git::engine::Conflict;
use crate::tr;
use similar::{DiffTag, TextDiff};
use std::time::Duration;
use unicode_width::UnicodeWidthStr;

const MAX_LINES: usize = 65_536;
const MAX_COLUMNS: usize = 2048;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Tone {
    Plain,
    Added,
    Removed,
    Header,
    Note,
    Marker,
}
pub(super) struct Line {
    pub text: String,
    pub tone: Tone,
    pub old: Option<usize>,
    pub new: Option<usize>,
}

pub(super) struct Document {
    pub rows: Vec<Line>,
    pub width: usize,
    pub clipped: bool,
    pub additions: usize,
    pub removals: usize,
}
fn visible(text: &str) -> String {
    text.trim_end_matches(['\n', '\r'])
        .chars()
        .map(|c| {
            if c.is_control() && c != '\t' {
                '�'
            } else {
                c
            }
        })
        .collect::<String>()
        .replace('\t', "    ")
}
fn start(s: &str, sign: char) -> Option<usize> {
    s.strip_prefix(sign)?.split(',').next()?.parse().ok()
}
fn numbers(line: &str) -> Option<(usize, usize)> {
    let mut parts = line.strip_prefix("@@ ")?.split_ascii_whitespace();
    Some((start(parts.next()?, '-')?, start(parts.next()?, '+')?))
}
fn marker(line: &str) -> bool {
    ["<<<<<<<", "=======", ">>>>>>>", "|||||||"]
        .iter()
        .any(|token| line.starts_with(token))
}
impl Document {
    fn new() -> Self {
        Self {
            rows: vec![],
            width: 0,
            clipped: false,
            additions: 0,
            removals: 0,
        }
    }
    fn push(&mut self, text: &str, tone: Tone, old: Option<usize>, new: Option<usize>) {
        let mut text = visible(text);
        if text.len() > MAX_COLUMNS {
            self.clipped = true;
            text.truncate(text.floor_char_boundary(MAX_COLUMNS));
            text.push('…');
        }
        self.width = self.width.max(text.width());
        self.rows.push(Line {
            text,
            tone,
            old,
            new,
        });
    }
    pub fn patch(text: &str) -> Self {
        Self::bounded_patch(text, MAX_LINES)
    }
    pub(super) fn bounded_patch(text: &str, max_rows: usize) -> Self {
        let mut doc = Self::new();
        let mut pos = None;
        // The title already identifies a single file. Keep names when a stash
        // spans several files and keep metadata-only changes such as chmod.
        let one_file = text
            .lines()
            .filter(|l| l.starts_with("diff --git "))
            .take(2)
            .count()
            == 1
            && text.contains("\n@@ ");
        for line in text.lines() {
            if one_file
                && pos.is_none()
                && ["diff --git ", "index ", "--- ", "+++ "]
                    .iter()
                    .any(|prefix| line.starts_with(prefix))
            {
                continue;
            }
            if pos.is_none() && line.starts_with("index ") {
                continue;
            }
            if doc.rows.len() >= max_rows {
                doc.clipped = true;
                break;
            }
            if line.starts_with("@@") {
                pos = numbers(line);
                doc.push(line, Tone::Header, None, None);
                continue;
            }
            if line.starts_with("diff --git") {
                pos = None;
            }
            match (line.as_bytes().first(), pos.as_mut()) {
                (Some(b'+'), Some((_, n))) => {
                    doc.push(line, Tone::Added, None, Some(*n));
                    *n = n.saturating_add(1);
                    doc.additions += 1;
                }
                (Some(b'-'), Some((o, _))) => {
                    doc.push(line, Tone::Removed, Some(*o), None);
                    *o = o.saturating_add(1);
                    doc.removals += 1;
                }
                (Some(b' '), Some((o, n))) => {
                    doc.push(line, Tone::Plain, Some(*o), Some(*n));
                    *o = o.saturating_add(1);
                    *n = n.saturating_add(1);
                }
                _ => doc.push(line, Tone::Note, None, None),
            }
        }
        doc
    }
    fn worktree(text: &str) -> Self {
        let mut doc = Self::new();
        for (i, line) in text.lines().enumerate() {
            if i >= MAX_LINES {
                doc.clipped = true;
                break;
            }
            doc.push(
                line,
                if marker(line) {
                    Tone::Marker
                } else {
                    Tone::Plain
                },
                None,
                Some(i + 1),
            );
        }
        doc
    }
    pub fn warning(&self) -> Option<&'static str> {
        self.clipped.then_some(tr::git::PREVIEW_SHORTENED.get())
    }
}
pub(super) struct Comparison {
    pub left: Document,
    pub right: Document,
    pub worktree: Document,
}
impl Comparison {
    pub fn new(conflict: &Conflict) -> Self {
        let (left, right) = align(&conflict.ours, &conflict.theirs);
        Self {
            left,
            right,
            worktree: Document::worktree(&conflict.worktree),
        }
    }
}

fn align(ours: &str, theirs: &str) -> (Document, Document) {
    let mut left = Document::new();
    let mut right = Document::new();
    let diff = TextDiff::configure()
        .timeout(Duration::from_millis(100))
        .diff_lines(ours, theirs);
    for op in diff.ops() {
        let old = op.old_range();
        let new = op.new_range();
        let changed = op.tag() != DiffTag::Equal;
        for i in 0..old.len().max(new.len()) {
            if left.rows.len() >= MAX_LINES {
                left.clipped = true;
                right.clipped = true;
                return (left, right);
            }
            let old_ix = (i < old.len()).then_some(i + old.start);
            let new_ix = (i < new.len()).then_some(i + new.start);
            left.push(
                old_ix.map_or("", |index| diff.old_slices()[index]),
                if changed && old_ix.is_some() {
                    Tone::Removed
                } else {
                    Tone::Plain
                },
                old_ix.map(|i| i + 1),
                None,
            );
            right.push(
                new_ix.map_or("", |index| diff.new_slices()[index]),
                if changed && new_ix.is_some() {
                    Tone::Added
                } else {
                    Tone::Plain
                },
                None,
                new_ix.map(|i| i + 1),
            );
        }
    }
    (left, right)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn line_numbers_follow_context_and_multiple_hunks() {
        let doc = Document::patch(
            "diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -1,2 +1,2 @@ fn a\n foo\n--- old text\n+++ new text\n@@ -10 +15 @@\n a",
        );
        assert_eq!((doc.additions, doc.removals), (1, 1));
        assert_eq!(doc.rows[2].old, Some(2));
        assert_eq!(doc.rows[3].new, Some(2));
        assert_eq!(doc.rows[5].old, Some(10));
        assert_eq!(doc.rows[5].new, Some(15));
    }
    #[test]
    fn conflict_reader_keeps_both_columns_in_step() {
        let (l, r) = align("start\nend\n", "start\nновая строка\nend\n");
        assert_eq!(l.rows.len(), r.rows.len());
        assert_eq!(l.rows[1].old, None);
        assert_eq!(r.rows[1].tone, Tone::Added);
        assert_eq!(l.rows[2].old, Some(2));
        assert_eq!(r.rows[2].new, Some(3));
        assert!(Document::worktree(&"я".repeat(9000)).warning().is_some());
    }
}
