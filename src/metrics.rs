//! Cached pane totals. A redraw or cursor movement should never scan the directory.
use crate::{app::Tab, files::FileEntry};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    pub dirs: usize,
    pub files: usize,
    pub bytes: u64,
    pub selected_bytes: u64,
    pub selected_files: usize,
}

fn file_bytes(entry: &FileEntry) -> u64 {
    if entry.is_dir { 0 } else { entry.size }
}

// Do not retain a giant empty hash table after deselection. Even a single
// sparse mark would make HashSet::iter walk the previous allocation.
const REUSABLE_MARKS: usize = 4096;

impl Tab {
    /// Filtering changes the visible totals but does not touch the marks.
    pub(crate) fn recount_visible(&mut self) {
        let mut dirs = 0usize;
        let mut bytes = 0u64;
        let mut add = |entry: &FileEntry| {
            dirs += usize::from(entry.is_dir);
            bytes = bytes.saturating_add(file_bytes(entry));
        };
        if self.visible.len() == self.entries.len() {
            // Read sequentially even when sorted by date or size.
            self.entries.iter().for_each(add);
        } else {
            for &i in &self.visible {
                add(&self.entries[i]);
            }
        }
        self.counts.dirs = dirs;
        self.counts.files = self.visible.len() - dirs;
        self.counts.bytes = bytes;
    }

    /// A refresh may have resized or renamed even a filtered-out item.
    #[cfg(test)]
    pub(crate) fn recount(&mut self) {
        self.recount_visible();
        self.recount_selected();
    }

    pub(crate) fn recount_selected(&mut self) {
        let mut counts = Counts {
            selected_bytes: 0,
            selected_files: 0,
            ..self.counts
        };
        if !self.selection.is_empty() {
            // A filtered-out mark still participates in file operations.
            let mut mark = |e: &FileEntry| {
                counts.selected_files += usize::from(!e.is_dir);
                counts.selected_bytes = counts.selected_bytes.saturating_add(file_bytes(e));
            };
            if self.sparse_selection() {
                self.selection
                    .iter()
                    .filter_map(|path| self.listed_entry(path))
                    .for_each(mark);
            } else {
                for entry in self.entries.iter() {
                    if self.selection.contains(&entry.path) {
                        mark(entry);
                    }
                }
            }
        }
        self.counts = counts;
    }

    fn reset_marks(&mut self, next_len: usize) {
        if self.selection.capacity() > REUSABLE_MARKS.max(next_len.saturating_mul(4)) {
            self.selection = Default::default();
        } else {
            self.selection.clear();
        }
        self.selection.reserve(next_len);
    }

    pub(crate) fn clear_selection(&mut self) {
        self.reset_marks(0);
        self.counts.selected_bytes = 0;
        self.counts.selected_files = 0;
    }

    pub(crate) fn mark_row(&mut self, row: usize) {
        let Some(&index) = self.visible.get(row) else {
            return;
        };
        let entry = &self.entries[index];
        if self.selection.insert(entry.path.clone()) {
            self.counts.selected_files += usize::from(!entry.is_dir);
            self.counts.selected_bytes =
                self.counts.selected_bytes.saturating_add(file_bytes(entry));
        }
    }

    pub(crate) fn toggle_row(&mut self, row: usize) {
        let Some(&index) = self.visible.get(row) else {
            return;
        };
        let entry = &self.entries[index];
        if !self.selection.remove(&entry.path) {
            self.mark_row(row);
        } else if self.selection.is_empty() {
            self.clear_selection();
        } else if self.counts.selected_bytes == u64::MAX {
            // Saturation lost information. Recover the exact remainder.
            self.recount_selected();
        } else {
            self.counts.selected_bytes -= file_bytes(entry);
            self.counts.selected_files -= usize::from(!entry.is_dir);
        }
    }

    pub(crate) fn mark_visible(&mut self) {
        self.reset_marks(self.visible.len());
        self.selection
            .extend(self.visible.iter().map(|&i| self.entries[i].path.clone()));
        self.counts.selected_bytes = self.counts.bytes;
        self.counts.selected_files = self.counts.files;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::FileKind;
    use std::path::Path;

    fn entry(name: &str, size: u64, is_dir: bool) -> FileEntry {
        FileEntry {
            path: Path::new("/test").join(name),
            name: name.into(),
            size,
            is_dir,
            identity: None,
            mode: None,
            modified: None,
            is_symlink: false,
            kind: if is_dir {
                FileKind::Directory
            } else {
                FileKind::Other
            },
        }
    }

    #[test]
    fn visible_rows_and_marked_paths_are_independent() {
        let mut tab = Tab::new(1, "/test".into());
        tab.replace_entries(vec![
            entry("b", 20, false),
            entry("folder", 4096, true),
            entry("a", 10, false),
        ]);
        assert_eq!(
            (tab.counts.dirs, tab.counts.files, tab.counts.bytes),
            (1, 2, 30)
        );
        tab.mark_row(0);
        tab.mark_row(1);
        tab.mark_row(1);
        assert_eq!((tab.selection.len(), tab.counts.selected_bytes), (2, 10));
        tab.visible = vec![0];
        tab.recount();
        assert_eq!(
            (tab.counts.dirs, tab.counts.files, tab.counts.bytes),
            (0, 1, 20)
        );
        assert_eq!(tab.counts.selected_bytes, 10);
        tab.mark_visible();
        assert_eq!((tab.selection.len(), tab.counts.selected_bytes), (1, 20));
        tab.toggle_row(0);
        assert_eq!(tab.counts.selected_bytes, 0);
        tab.toggle_row(0);
        tab.replace_entries(vec![entry("b", 37, false)]);
        assert_eq!(tab.counts.selected_bytes, 37);
        tab.clear_selection();
        assert_eq!(tab.counts.selected_bytes, 0);
        assert_eq!(tab.counts.bytes, 37);
    }

    #[test]
    fn changing_the_filter_keeps_all_marks_and_matches_a_full_recount() {
        let mut tab = Tab::new(1, "/test".into());
        tab.replace_entries(vec![
            entry("a", 10, false),
            entry("b", 20, false),
            entry("folder", 4096, true),
        ]);
        tab.mark_visible();
        for visible in [vec![2], vec![0, 2], vec![1], vec![], vec![2, 1, 0]] {
            tab.visible = visible;
            tab.recount_visible();
            let filtered = tab.counts;
            assert_eq!(filtered.selected_files, 2);
            assert_eq!(filtered.selected_bytes, 30);
            tab.recount();
            assert_eq!(tab.counts, filtered);
        }
    }

    #[test]
    fn sparse_marks_do_not_keep_an_oversized_table_after_clear_or_filter() {
        let mut tab = Tab::new(1, "/test".into());
        tab.replace_entries(vec![entry("file", 42, false)]);
        tab.selection.reserve(REUSABLE_MARKS * 2);
        tab.mark_row(0);
        tab.clear_selection();
        assert_eq!(tab.selection.capacity(), 0);
        tab.selection.reserve(REUSABLE_MARKS * 2);
        tab.mark_visible();
        assert!(tab.selection.capacity() <= REUSABLE_MARKS);
        assert_eq!(tab.selection.len(), 1);
        assert_eq!(tab.counts.selected_bytes, 42);
        tab.selection.reserve(REUSABLE_MARKS * 2);
        tab.toggle_row(0);
        assert_eq!(tab.selection.capacity(), 0);
        assert_eq!(tab.counts.selected_files, 0);
        assert_eq!(tab.counts.selected_bytes, 0);
    }

    #[test]
    fn folder_marks_differ_from_zero_byte_files() {
        let mut tab = Tab::new(1, "/test".into());
        tab.replace_entries(vec![entry("dir", 4096, true), entry("empty", 0, false)]);
        tab.mark_row(0);
        assert_eq!(tab.counts.selected_files, 0);
        tab.mark_row(1);
        tab.mark_row(1);
        assert_eq!(tab.counts.selected_files, 1);
        tab.toggle_row(1);
        assert_eq!(tab.counts.selected_files, 0);
        tab.mark_visible();
        assert_eq!(tab.counts.selected_files, 1);
        tab.clear_selection();
        assert_eq!(tab.counts.selected_files, 0);
    }

    #[test]
    fn removing_an_oversized_mark_restores_the_actual_total() {
        let mut tab = Tab::new(1, "/test".into());
        tab.replace_entries(vec![entry("a", u64::MAX, false), entry("b", 8, false)]);
        tab.mark_visible();
        assert_eq!(tab.counts.selected_bytes, u64::MAX);
        tab.toggle_row(0);
        assert_eq!(tab.counts.selected_bytes, 8);
    }
}
