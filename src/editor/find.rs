//! Single-line literal search. Store just one offset per group of matches
//! so searching a 4 MiB document for a single space stays bounded.
use super::buffer::{Document, Selection};
use crate::tr::{editor, editor_extra};
use regex::RegexBuilder;
use std::ops::Range;

const STRIDE: usize = 256;

enum Pattern {
    Exact(String),
    Folded(regex::Regex),
}

impl Pattern {
    fn ranges<'a>(
        &'a self,
        text: &'a str,
        from: usize,
    ) -> Box<dyn Iterator<Item = Range<usize>> + 'a> {
        let suffix = &text[from..];
        match self {
            Self::Exact(needle) => Box::new(
                suffix
                    .match_indices(needle)
                    .map(move |(i, s)| from + i..from + i + s.len()),
            ),
            Self::Folded(pattern) => Box::new(
                pattern
                    .find_iter(suffix)
                    .map(move |m| from + m.start()..from + m.end()),
            ),
        }
    }
}

pub(super) struct Matches {
    pattern: Pattern,
    pub revision: u64,
    pub count: usize,
    anchors: Vec<usize>,
}

impl Matches {
    pub fn new(doc: &Document, query: &str, sensitive: bool) -> Result<Option<Self>, &'static str> {
        if query.is_empty() {
            return Ok(None);
        }
        let pattern = if sensitive {
            Pattern::Exact(query.to_owned())
        } else {
            // The input is literal in both modes. Keep both sides in source
            // byte offsets: case conversion can change the number of bytes.
            if query.len() > 64 * 1024 {
                return Err(editor_extra::SHORTER_QUERY.get());
            }
            let regex = RegexBuilder::new(&regex::escape(query))
                .case_insensitive(true)
                .build()
                .map_err(|_| editor_extra::SHORTER_QUERY.get())?;
            Pattern::Folded(regex)
        };
        let mut anchors = Vec::new();
        let mut count = 0usize;
        for r in pattern.ranges(&doc.text, 0) {
            if count.is_multiple_of(STRIDE) {
                anchors.push(r.start);
            }
            count += 1;
        }
        Ok(Some(Self {
            pattern,
            count,
            revision: doc.revision,
            anchors,
        }))
    }
    fn at(&self, text: &str, index: usize) -> Option<Range<usize>> {
        let start = *self.anchors.get(index / STRIDE)?;
        self.pattern.ranges(text, start).nth(index % STRIDE)
    }
    // Return the first match starting at or beyond this offset.
    fn lower_bound(&self, text: &str, offset: usize) -> usize {
        let index = self
            .anchors
            .partition_point(|&at| at <= offset)
            .saturating_sub(1);
        let Some(&start) = self.anchors.get(index) else {
            return 0;
        };
        index * STRIDE
            + self
                .pattern
                .ranges(text, start)
                .take_while(|r| r.start < offset)
                .count()
    }
    /// Only scan complete visible lines. The query field cannot contain a
    /// newline, so no match can straddle these boundaries. Limit paint work
    /// independently of the exact document-wide count and navigation.
    pub fn visible(&self, doc: &Document, rows: Range<usize>) -> Vec<Range<usize>> {
        if self.revision != doc.revision || self.count == 0 || rows.is_empty() {
            return Vec::new();
        }
        let first = doc.line(rows.start).start;
        let end = doc.line(rows.end - 1).end;
        self.pattern
            .ranges(&doc.text[..end], first)
            .take(256)
            .collect()
    }
    pub fn selected(&self, doc: &Document) -> Option<usize> {
        if self.revision != doc.revision || doc.sel.anchor == doc.sel.caret {
            return None;
        }
        let selected = doc.sel.range();
        let n = self.lower_bound(&doc.text, selected.start);
        self.at(&doc.text, n).filter(|r| *r == selected).map(|_| n)
    }
    pub fn select(&self, doc: &mut Document, back: bool, include_current: bool) {
        if self.count == 0 || self.revision != doc.revision {
            return;
        }
        let selected = doc.sel.range();
        let offset = if back || include_current {
            selected.start
        } else {
            selected.end
        };
        let next = self.lower_bound(&doc.text, offset);
        let n = if back {
            next.checked_sub(1).unwrap_or(self.count - 1)
        } else {
            next % self.count
        };
        if let Some(r) = self.at(&doc.text, n) {
            doc.sel = Selection {
                anchor: r.start,
                caret: r.end,
            };
            doc.goal = None;
            doc.marked = None;
        }
    }
    pub fn replace(
        &self,
        doc: &mut Document,
        value: &str,
        all: bool,
    ) -> Result<usize, &'static str> {
        if self.count == 0 || self.revision != doc.revision {
            return Ok(0);
        }
        if !all {
            // The user may have moved the cursor or selected unrelated
            // text. Only a selected, current match can be replaced.
            if self.selected(doc).is_none() {
                self.select(doc, false, true);
                return Ok(0);
            }
            let r = doc.sel.range();
            let after = Selection::at(r.start + value.len());
            doc.replace(r, value.to_owned(), after)?;
            return Ok(1);
        }
        // Build one contiguous edit, preserving untouched byte ranges and
        // using the same size, line and undo limits as normal typing.
        let mut inserted = String::new();
        let first = self.anchors[0];
        let mut last = first;
        for r in self.pattern.ranges(&doc.text, first) {
            let gap = &doc.text[last..r.start];
            if first + inserted.len() + gap.len() + value.len() > super::file::MAX_BYTES {
                return Err(editor::TEXT_TOO_LARGE.get());
            }
            inserted.push_str(gap);
            inserted.push_str(value);
            last = r.end;
        }
        doc.replace(first..last, inserted, Selection::at(first + value.len()))?;
        Ok(self.count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn matches(doc: &Document, needle: &str, sensitive: bool) -> Matches {
        Matches::new(doc, needle, sensitive).unwrap().unwrap()
    }
    #[test]
    fn viewport_highlights_are_bounded_and_do_not_change_navigation() {
        let mut doc = Document::open(&format!("Ω\r\n{}\r\nω", "ω".repeat(512)), 1).unwrap();
        let list = matches(&doc, "ω", false);
        assert_eq!(list.count, 514);
        assert_eq!(list.visible(&doc, 1..2).len(), 256);
        assert_eq!(list.visible(&doc, 2..3), [doc.line(2)]);
        list.select(&mut doc, true, false);
        assert_eq!(list.selected(&doc), Some(513));
        doc.replace(0..2, "x".into(), Selection::at(1)).unwrap();
        assert!(list.visible(&doc, 0..3).is_empty());
    }
    #[test]
    fn search_wraps_both_ways_and_scales_to_dense_hits() {
        let mut doc = Document::open(&"a.".repeat(2049), 1).unwrap();
        let list = matches(&doc, ".", false);
        assert_eq!(list.anchors.len(), 9);
        list.select(&mut doc, true, false);
        assert_eq!(list.selected(&doc), Some(2048));
        list.select(&mut doc, false, false);
        assert_eq!(list.selected(&doc), Some(0));
        doc.move_to(511, false);
        list.select(&mut doc, false, true);
        assert_eq!(list.selected(&doc), Some(255));
        list.select(&mut doc, false, false);
        assert_eq!(list.selected(&doc), Some(256));
    }
    #[test]
    fn unicode_matching_keeps_byte_offsets_and_literal_replacements() {
        let mut doc = Document::open("K k K я Я [$]\n", 1).unwrap();
        assert_eq!(matches(&doc, "я", true).count, 1);
        assert_eq!(matches(&doc, "Я", false).count, 2);
        let list = matches(&doc, "k", false);
        assert_eq!(list.count, 3);
        list.select(&mut doc, true, false);
        assert_eq!(&doc.text[doc.sel.range()], "K");
        assert_eq!(list.replace(&mut doc, "$1", false).unwrap(), 1);
        assert_eq!(doc.text, "K k $1 я Я [$]\n");
        assert_eq!(list.replace(&mut doc, "bad", true).unwrap(), 0);
        assert_eq!(matches(&doc, "[$]", false).count, 1);
    }
    #[test]
    fn replace_all_is_a_single_undoable_edit_without_normalizing_line_endings() {
        let text = "марка\r\n🧭 марка\nмарка\r\n";
        let mut doc = Document::open(text, 2).unwrap();
        let list = matches(&doc, "марка", true);
        list.select(&mut doc, false, true);
        let initial = doc.sel;
        assert_eq!(list.replace(&mut doc, "марка!", true).unwrap(), 3);
        assert_eq!(doc.text, "марка!\r\n🧭 марка!\nмарка!\r\n");
        assert_eq!(doc.rows(), 4);
        doc.undo(false);
        assert_eq!(doc.text, text);
        assert_eq!(doc.sel, initial);
        doc.undo(true);
        assert_eq!(doc.text, "марка!\r\n🧭 марка!\nмарка!\r\n");
        assert_eq!(
            matches(&doc, "марка!", true)
                .replace(&mut doc, "", true)
                .unwrap(),
            3
        );
        assert_eq!(doc.text, "\r\n🧭 \n\r\n");
    }
    #[test]
    fn empty_query_and_unrelated_selection_never_replace_text() {
        let mut doc = Document::open("abcd ab", 1).unwrap();
        assert!(Matches::new(&doc, "", false).unwrap().is_none());
        doc.sel = Selection {
            anchor: 1,
            caret: 3,
        };
        let list = matches(&doc, "ab", true);
        assert_eq!(list.replace(&mut doc, "!", false).unwrap(), 0);
        assert_eq!(doc.text, "abcd ab");
        assert_eq!(doc.sel.range(), 5..7);
    }
    #[test]
    fn replace_all_refuses_expansion_before_changing_a_byte_or_history() {
        let mut doc = Document::open("xx", 1).unwrap();
        let list = matches(&doc, "x", true);
        let initial = doc.sel;
        for (replacement, expected) in [
            ("a".repeat(32769), editor::LINE_TOO_LONG.get()),
            (
                "a".repeat(super::super::file::MAX_BYTES / 2 + 1),
                editor::TEXT_TOO_LARGE.get(),
            ),
            ("\0".into(), editor::NULL_IN_TEXT.get()),
        ] {
            assert_eq!(list.replace(&mut doc, &replacement, true), Err(expected));
            doc.undo(false);
            assert_eq!(doc.sel, initial);
            assert_eq!(doc.text, "xx");
            assert_eq!(doc.revision, 0);
        }
    }
}
