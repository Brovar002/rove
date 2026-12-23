//! A visit remembers a path under the cursor, never a row number. Sorting
//! and new files can change row numbers while the user visits another folder.
use super::{Path, PathBuf, Tab};

pub(super) struct Visit {
    pub(super) path: PathBuf,
    cursor: Option<PathBuf>,
}

impl Visit {
    pub(super) fn new(path: PathBuf) -> Self {
        Self { path, cursor: None }
    }
}

impl Tab {
    fn save_position(&mut self) {
        if self.archive.is_none() && self.remote.is_none() && !self.loading && self.error.is_none()
        {
            self.history[self.history_position].cursor = self
                .current_entry()
                .or_else(|| self.pending_anchor.and_then(|i| self.entries.get(i)))
                .map(|e| e.path.clone());
        }
    }

    pub(super) fn record_visit(&mut self, path: &Path) -> Option<PathBuf> {
        self.save_position();
        if path != self.path {
            self.history.truncate(self.history_position + 1);
            // Going up via "..", Backspace or a breadcrumb should reveal
            // the folder we just left, including jumps over several levels.
            let cursor = self
                .path
                .strip_prefix(path)
                .ok()
                .and_then(|tail| tail.iter().next())
                .map(|child| path.join(child));
            self.history.push(Visit {
                path: path.to_owned(),
                cursor,
            });
            self.history_position += 1;
        }
        self.saved_cursor()
    }

    pub(super) fn saved_cursor(&self) -> Option<PathBuf> {
        self.history[self.history_position].cursor.clone()
    }

    pub(super) fn visit_relative(&mut self, delta: isize) -> Option<PathBuf> {
        let next = self.history_position.checked_add_signed(delta)?;
        let path = self.history.get(next)?.path.clone();
        self.save_position();
        self.history_position = next;
        Some(path)
    }

    pub(crate) fn remap_history(&mut self, remap: impl Fn(&mut PathBuf)) {
        for visit in &mut self.history {
            remap(&mut visit.path);
            if let Some(cursor) = &mut visit.cursor {
                remap(cursor);
            }
        }
    }

    pub(super) fn row_for_path(&self, path: &Path) -> Option<usize> {
        if !self.ordered {
            return self
                .visible
                .iter()
                .position(|&i| self.entries[i].path == path);
        }
        let index = Self::find_ordered(&self.entries, path)?;
        if self.visible.get(index) == Some(&index) {
            Some(index)
        } else {
            self.visible.iter().position(|&i| i == index)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Sort;

    #[test]
    fn upward_navigation_selects_the_first_child_and_history_branches() {
        let mut tab = Tab::new(1, "/work/a/b/c".into());
        assert_eq!(
            tab.record_visit(Path::new("/work/a")),
            Some("/work/a/b".into())
        );
        tab.path = "/work/a".into();
        assert_eq!(tab.record_visit(Path::new("/work")), Some("/work/a".into()));
        tab.path = tab.visit_relative(-1).unwrap();
        assert_eq!(tab.path, Path::new("/work/a"));
        tab.record_visit(Path::new("/other"));
        assert_eq!(tab.visit_relative(1), None);
        assert!(tab.visit_relative(-4).is_none());
    }

    #[test]
    fn back_finds_the_same_name_after_sorting_and_renaming() {
        let mut tab = Tab::new(1, "/test".into());
        let files = vec![
            super::super::tests::entry("alpha", false, 4),
            super::super::tests::entry("beta", false, 1),
        ];
        tab.install_entries(files, true);
        tab.cursor = Some(1);
        tab.record_visit(Path::new("/other"));
        tab.path = "/other".into();
        tab.clear_listing();
        tab.remap_history(|path| {
            if path == Path::new("/test/beta") {
                *path = "/test/blue".into();
            }
        });
        tab.path = tab.visit_relative(-1).unwrap();
        tab.sort = Sort::Size;
        tab.install_entries(
            vec![
                super::super::tests::entry("alpha", false, 4),
                super::super::tests::entry("blue", false, 1),
            ],
            true,
        );
        assert_eq!(tab.row_for_path(&tab.saved_cursor().unwrap()), Some(0));
        assert_eq!(tab.row_for_path(Path::new("/test/gone")), None);
        assert_eq!(tab.visit_relative(1), Some("/other".into()));
    }
}
