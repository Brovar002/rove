use std::collections::VecDeque;
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

const HISTORY_BYTES: usize = 8 * 1024 * 1024;
const HISTORY_EDITS: usize = 1024;
const MAX_LINE_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(super) struct Selection {
    pub anchor: usize,
    pub caret: usize,
}
impl Selection {
    pub fn at(index: usize) -> Self {
        Self {
            anchor: index,
            caret: index,
        }
    }
    pub fn range(self) -> Range<usize> {
        self.anchor.min(self.caret)..self.anchor.max(self.caret)
    }
}

struct Edit {
    start: usize,
    removed: String,
    inserted: String,
    before: Selection,
    after: Selection,
}
impl Edit {
    fn size(&self) -> usize {
        self.removed.len() + self.inserted.len()
    }
}

#[derive(Default)]
pub(super) struct Document {
    pub text: String,
    pub sel: Selection,
    pub marked: Option<Range<usize>>,
    pub newline: &'static str,
    pub goal: Option<usize>,
    pub revision: u64,
    pub syntax: super::syntax::Highlighter,
    starts: Vec<usize>,
    undo: VecDeque<Edit>,
    redo: Vec<Edit>,
    history_bytes: usize,
}

pub(super) fn byte_index(text: &str, utf16: usize) -> usize {
    let mut consumed = 0;
    for (index, ch) in text.char_indices() {
        if consumed >= utf16 {
            return index;
        }
        consumed += ch.len_utf16();
    }
    text.len()
}

pub(super) fn columns(text: &str) -> usize {
    text.graphemes(true)
        .fold(0, |column, s| column + width(s, column))
}
fn width(grapheme: &str, column: usize) -> usize {
    if grapheme == "\t" {
        4 - column % 4
    } else {
        grapheme.width()
    }
}
fn byte_at_column(text: &str, goal: usize) -> usize {
    let mut col = 0;
    for (index, grapheme) in text.grapheme_indices(true) {
        let w = width(grapheme, col);
        if col + w > goal {
            return index;
        }
        col += w;
    }
    text.len()
}

pub(super) fn oversized_line(text: &str) -> bool {
    text.split_inclusive('\n').any(|line| {
        line.strip_suffix("\r\n")
            .or_else(|| line.strip_suffix('\n'))
            .unwrap_or(line)
            .len()
            > MAX_LINE_BYTES
    })
}

impl Document {
    pub fn open(text: &str, line: usize) -> Result<Self, &'static str> {
        if oversized_line(text) {
            return Err(crate::tr::editor::LONG_LINE_HINT.get());
        }
        let mut doc = Self {
            text: text.to_owned(),
            newline: if text
                .split_once('\n')
                .is_some_and(|(first, _)| first.ends_with('\r'))
            {
                "\r\n"
            } else {
                "\n"
            },
            ..Self::default()
        };
        doc.reindex();
        doc.sel = Selection::at(doc.starts[line.saturating_sub(1).min(doc.rows() - 1)]);
        Ok(doc)
    }
    fn reindex(&mut self) {
        self.starts.clear();
        self.starts.push(0);
        self.starts
            .extend(self.text.match_indices('\n').map(|(index, _)| index + 1));
    }

    // Entries describe positions immediately after newlines. Keep all entries
    // outside this edit and adjust the suffix without scanning the whole file.
    fn apply_text(&mut self, range: Range<usize>, value: &str) {
        self.syntax.invalidate(self.row_at(range.start));
        self.revision = self.revision.wrapping_add(1);
        let first = self.starts.partition_point(|start| *start <= range.start);
        let last = self.starts.partition_point(|start| *start <= range.end);
        if value.len() != range.len() {
            for start in &mut self.starts[last..] {
                *start = *start - range.len() + value.len();
            }
        }
        self.starts.splice(
            first..last,
            value.match_indices('\n').map(|(i, _)| range.start + i + 1),
        );
        self.text.replace_range(range, value);
    }
    pub fn rows(&self) -> usize {
        self.starts.len()
    }
    pub fn row_at(&self, index: usize) -> usize {
        self.starts
            .partition_point(|&start| start <= index)
            .saturating_sub(1)
    }
    pub fn row(&self) -> usize {
        self.row_at(self.sel.caret)
    }
    pub fn line(&self, row: usize) -> Range<usize> {
        let start = self.starts[row];
        let end = if let Some(&next) = self.starts.get(row + 1) {
            let mut end = next - 1;
            if end > start && self.text.as_bytes()[end - 1] == b'\r' {
                end -= 1;
            }
            end
        } else {
            self.text.len()
        };
        start..end
    }
    pub fn column(&self) -> usize {
        let line = self.line(self.row());
        columns(&self.text[line.start..self.sel.caret.min(line.end)])
    }
    /// One-based visual columns agree with the footer, including tabs and wide glyphs.
    pub fn location(&self, value: &str) -> Option<usize> {
        fn positive(s: &str) -> Option<usize> {
            let s = s.trim();
            s.bytes().all(|b| b.is_ascii_digit()).then_some(())?;
            s.parse::<usize>().ok()?.checked_sub(1)
        }
        let (row, col) = value.split_once(':').unwrap_or((value, "1"));
        let row = positive(row)?;
        if row >= self.rows() {
            return None;
        }
        let line = self.line(row);
        Some(line.start + byte_at_column(&self.text[line], positive(col)?))
    }

    /// The viewer and search report raw file offsets. The BOM is not part
    /// of the editor document. Never land inside CRLF or a grapheme cluster.
    pub fn file_position(&self, offset: u64, bom: bool) -> usize {
        let at = usize::try_from(offset.saturating_sub(if bom { 3 } else { 0 }))
            .unwrap_or(usize::MAX)
            .min(self.text.len());
        let line = self.line(self.row_at(at));
        if at >= line.end {
            return line.end;
        }
        let column = self.text[line.clone()]
            .grapheme_indices(true)
            .take_while(|(i, _)| line.start + i <= at)
            .last()
            .map_or(0, |(i, _)| i);
        line.start + column
    }

    pub fn cursor_vertical(&mut self, delta: isize) -> usize {
        let col = self.goal.unwrap_or_else(|| self.column());
        self.goal = Some(col);
        let row = self.row().saturating_add_signed(delta).min(self.rows() - 1);
        let line = self.line(row);
        line.start + byte_at_column(&self.text[line], col)
    }
    pub fn adjacent(&self, forward: bool, word: bool) -> usize {
        let caret = self.sel.caret;
        if forward {
            let suffix = &self.text[caret..];
            if word {
                suffix
                    .unicode_word_indices()
                    .next()
                    .map_or(self.text.len(), |(i, w)| caret + i + w.len())
            } else {
                caret + suffix.graphemes(true).next().map_or(0, str::len)
            }
        } else {
            let prefix = &self.text[..caret];
            if word {
                prefix
                    .unicode_word_indices()
                    .next_back()
                    .map_or(0, |(i, _)| i)
            } else {
                prefix
                    .grapheme_indices(true)
                    .next_back()
                    .map_or(0, |(i, _)| i)
            }
        }
    }
    pub fn move_to(&mut self, index: usize, extend: bool) {
        self.marked = None;
        if !extend {
            self.sel.anchor = index;
        }
        self.sel.caret = index;
    }
    pub fn range_utf16(&self, range: Range<usize>) -> Range<usize> {
        let start = self.text[..range.start].encode_utf16().count();
        start..start + self.text[range].encode_utf16().count()
    }
    pub fn bytes_for_utf16(&self, range: Range<usize>) -> Range<usize> {
        let start = byte_index(&self.text, range.start);
        let end = byte_index(&self.text, range.end).max(start);
        start..end
    }
    pub fn replace(
        &mut self,
        range: Range<usize>,
        inserted: String,
        after: Selection,
    ) -> Result<(), &'static str> {
        if self.text.len() - range.len() + inserted.len() > super::file::MAX_BYTES {
            return Err(crate::tr::editor::TEXT_TOO_LARGE.get());
        }
        if inserted.as_bytes().contains(&0) {
            return Err(crate::tr::editor::NULL_IN_TEXT.get());
        }
        let left = self.line(self.row_at(range.start)).start;
        let right = self
            .starts
            .get(self.row_at(range.end) + 1)
            .copied()
            .unwrap_or(self.text.len());
        if range.start - left + inserted.len() + right - range.end > MAX_LINE_BYTES {
            let replacement = format!(
                "{}{}{}",
                &self.text[left..range.start],
                inserted,
                &self.text[range.end..right]
            );
            if oversized_line(&replacement) {
                return Err(crate::tr::editor::LINE_TOO_LONG.get());
            }
        }
        self.marked = None;
        self.goal = None;
        if self.text[range.clone()] == inserted {
            self.sel = after;
            return Ok(());
        }
        let edit = Edit {
            start: range.start,
            removed: self.text[range.clone()].to_owned(),
            inserted,
            before: self.sel,
            after,
        };
        self.apply_text(range, &edit.inserted);
        self.sel = after;
        self.redo.clear();
        self.history_bytes += edit.size();
        self.undo.push_back(edit);
        while self.history_bytes > HISTORY_BYTES || self.undo.len() > HISTORY_EDITS {
            if let Some(discard) = self.undo.pop_front() {
                self.history_bytes -= discard.size();
            } else {
                break;
            }
        }
        Ok(())
    }
    pub fn undo(&mut self, redo: bool) {
        if redo {
            if let Some(edit) = self.redo.pop() {
                self.apply_text(edit.start..edit.start + edit.removed.len(), &edit.inserted);
                self.sel = edit.after;
                self.history_bytes += edit.size();
                self.undo.push_back(edit);
            }
        } else if let Some(edit) = self.undo.pop_back() {
            self.apply_text(edit.start..edit.start + edit.inserted.len(), &edit.removed);
            self.sel = edit.before;
            self.history_bytes -= edit.size();
            self.redo.push(edit);
        }
        self.goal = None;
        self.marked = None;
    }
    pub fn normalize(&self, text: &str) -> String {
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        if self.newline == "\n" {
            text
        } else {
            text.replace('\n', self.newline)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Document, Selection};
    #[test]
    fn line_offsets_survive_replacements_at_boundaries_and_last_newline() {
        let mut doc = Document::open("α\r\n\nend\n", 1).unwrap();
        for (range, replacement) in [
            (4..5, "abc\n"),
            (0..4, ""),
            (3..3, "\n\n"),
            (4..10, "中\n"),
            (8..8, "👋"),
        ] {
            doc.replace(
                range.clone(),
                replacement.into(),
                Selection::at(range.start + replacement.len()),
            )
            .unwrap();
            let check = |doc: &Document| {
                let expected = Document::open(&doc.text, 1).unwrap();
                assert_eq!(doc.starts, expected.starts);
            };
            check(&doc);
            doc.undo(false);
            check(&doc);
            doc.undo(true);
            check(&doc);
        }
    }

    #[test]
    fn undo_redo_restore_multiline_selection_and_unicode() {
        let mut doc = Document::open("я🦀\r\nстрока\r\n", 2).unwrap();
        assert_eq!(doc.sel.caret, "я🦀\r\n".len());
        doc.sel.anchor = 0;
        let selected = doc.sel;
        let replacement = doc.normalize("a\nb\n");
        doc.replace(
            selected.range(),
            replacement.clone(),
            Selection::at(replacement.len()),
        )
        .unwrap();
        assert_eq!(doc.text, "a\r\nb\r\nстрока\r\n");
        doc.undo(false);
        assert_eq!(doc.sel, selected);
        assert_eq!(doc.text, "я🦀\r\nстрока\r\n");
        doc.undo(true);
        assert_eq!(doc.rows(), 4);
        assert_eq!(doc.range_utf16(0..6), 0..6);
    }
    #[test]
    fn goto_visual_columns_validates_coordinates() {
        let doc = Document::open("α\r\n\t日e\u{301}\n", 1).unwrap();
        let base = doc.line(1).start;
        for (input, position) in [
            ("1", 0),
            ("2", base),
            ("2:2", base),
            (" 2 : 5 ", base + 1),
            ("2:6", base + 1),
            ("2:7", base + 4),
            ("2:999", doc.line(1).end),
            ("3", doc.text.len()),
        ] {
            assert_eq!(doc.location(input), Some(position), "{input}");
        }
        for bad in [
            "0",
            "-1",
            "1:0",
            "4",
            "2:1:0",
            "foo",
            "",
            "2:",
            "1x",
            "99:9999999999999999999999",
        ] {
            assert_eq!(doc.location(bad), None, "{bad}");
        }
    }

    #[test]
    fn raw_offsets_respect_unicode_bom_and_crlf() {
        let doc = Document::open("αe\u{301}\r\n🦀!", 1).unwrap();
        for (byte, expected) in [
            (0, 0),
            (1, 0),
            (2, 2),
            (3, 2),
            (4, 2),
            (5, 5),
            (6, 5),
            (7, 7),
            (9, 7),
            (11, 11),
            (12, 12),
        ] {
            assert_eq!(doc.file_position(byte, false), expected);
            assert_eq!(doc.file_position(byte + 3, true), expected);
        }
        assert_eq!(doc.file_position(2, true), 0);
        assert_eq!(doc.file_position(u64::MAX, true), doc.text.len());
    }

    #[test]
    fn cluster_navigation_ime_and_vertical_columns() {
        let mut doc = Document::open("🦀е\u{301}\r\nx\n\tq", 1).unwrap();
        assert_eq!(doc.bytes_for_utf16(0..2), 0.."🦀".len());
        doc.sel = Selection::at(doc.line(0).end);
        assert_eq!(doc.adjacent(false, false), "🦀".len());
        let next = doc.adjacent(true, false);
        assert_eq!(next, doc.line(1).start);
        doc.sel = Selection::at(doc.text.len());
        let idx = doc.cursor_vertical(-1);
        doc.move_to(idx, false);
        assert_eq!(idx, doc.line(1).end);
        let idx = doc.cursor_vertical(1);
        assert_eq!(idx, doc.text.len());
    }
}

#[test]
fn edits_at_line_limit_reopen_for_lf_and_crlf() {
    for ending in ["\r\n", "\n", ""] {
        let n = MAX_LINE_BYTES - 1;
        let mut doc = Document::open(&format!("{}{ending}", "x".repeat(n)), 1).unwrap();
        doc.replace(n..n, "y".into(), Selection::at(n + 1)).unwrap();
        assert!(Document::open(&doc.text, 1).is_ok());
        assert!(doc.replace(n..n, "z".into(), Selection::at(n + 1)).is_err());
    }
    assert!(oversized_line(&format!("{}\r", "a".repeat(MAX_LINE_BYTES))));
}
