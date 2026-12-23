//! Preserve marks and the cursor across directory refreshes. The common
//! case needs only binary searches. If a watched name disappears, track
//! just its inode, without building an identity table for every file.
use super::{FileEntry, Tab};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

struct Candidate<'a> {
    old: &'a Path,
    new: Option<&'a Path>,
    ambiguous: bool,
}

impl Tab {
    pub(super) fn reconcile<'a>(
        &'a mut self,
        current: Option<&Path>,
        entries: &'a [FileEntry],
        ordered: bool,
    ) -> Option<PathBuf> {
        if self.selection.is_empty() && current.is_none() {
            return None;
        }
        let sparse = ordered && self.selection.len() <= entries.len() / 128;
        let present = (!sparse).then(|| {
            entries
                .iter()
                .map(|e| e.path.as_path())
                .collect::<HashSet<_>>()
        });
        let contains = |path: &Path| match &present {
            Some(set) => set.contains(path),
            None => Self::find_ordered(entries, path).is_some(),
        };
        let missing: HashSet<_> = current
            .into_iter()
            .chain(self.selection.iter().map(PathBuf::as_path))
            .filter(|path| !contains(path))
            .collect();
        if missing.is_empty() {
            return None;
        }
        let mut candidates = HashMap::new();
        let mut remember = |old: &'a FileEntry| {
            if let Some(id) = old.identity {
                candidates.insert(
                    id,
                    Candidate {
                        old: old.path.as_path(),
                        new: None,
                        ambiguous: false,
                    },
                );
            }
        };
        if self.ordered && missing.len() <= self.entries.len() / 128 {
            for path in &missing {
                if let Some(i) = Self::find_ordered(&self.entries, path) {
                    remember(&self.entries[i]);
                }
            }
        } else {
            for old in self.entries.iter() {
                if missing.contains(old.path.as_path()) {
                    remember(old);
                }
            }
        }
        let mut moved = HashMap::new();
        if !candidates.is_empty() {
            // Reject hard links on either side, and names occupied before
            // the refresh. Inode reuse alone is not proof of a rename.
            for old in self.entries.iter() {
                if let Some(id) = old.identity
                    && let Some(candidate) = candidates.get_mut(&id)
                    && old.path != candidate.old
                {
                    candidate.ambiguous = true;
                }
            }
            for new in entries {
                if let Some(id) = new.identity
                    && let Some(candidate) = candidates.get_mut(&id)
                    && candidate.new.replace(&new.path).is_some()
                {
                    candidate.ambiguous = true;
                }
            }
            let old_names = (!self.ordered).then(|| {
                self.entries
                    .iter()
                    .map(|e| e.path.as_path())
                    .collect::<HashSet<_>>()
            });
            for candidate in candidates.into_values() {
                if !candidate.ambiguous
                    && let Some(new) = candidate.new
                {
                    let occupied = match &old_names {
                        Some(names) => names.contains(new),
                        None => Self::find_ordered(&self.entries, new).is_some(),
                    };
                    if !occupied {
                        moved.insert(candidate.old, new);
                    }
                }
            }
        }
        let changes: Vec<_> = missing
            .into_iter()
            .map(|p| (p.to_path_buf(), moved.get(p).copied()))
            .collect();
        for (old, new) in changes {
            if self.selection.remove(&old)
                && let Some(new) = new
            {
                self.selection.insert(new.to_path_buf());
            }
        }
        current
            .and_then(|path| moved.get(path))
            .map(|path| path.to_path_buf())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::entry;

    fn listing() -> Vec<FileEntry> {
        (0..4096)
            .map(|i| FileEntry {
                identity: Some((1, i + 1)),
                ..entry(&format!("item-{i:04}"), false, i)
            })
            .collect()
    }
    #[test]
    fn sparse_rename_preserves_only_unique_items() {
        let mut tab = Tab::new(1, "/test".into());
        tab.install_entries(listing(), true);
        tab.cursor = Some(300);
        for i in [3, 100, 300] {
            tab.mark_row(i);
        }
        let mut next = listing();
        next[3].identity = Some((1, 101)); // A second name for the missing mark.
        next.retain(|item| item.name != "item-0100" && item.name != "item-0300");
        next.push(FileEntry {
            identity: Some((1, 101)),
            ..entry("x", false, 100)
        });
        next.push(FileEntry {
            identity: Some((1, 301)),
            ..entry("y", false, 300)
        });
        tab.install_entries(next, true);
        assert_eq!(tab.current_entry().unwrap().name, "y");
        assert!(tab.selection.contains(Path::new("/test/y")));
        assert!(!tab.selection.contains(Path::new("/test/x")));
        assert_eq!(tab.selection.len(), 2);
    }
    #[test]
    fn identical_read_after_rename_rechecks_filter() {
        let mut tab = Tab::new(1, "/test".into());
        tab.filter = "txt".into();
        tab.install_entries(vec![entry("file.txt", false, 10)], true);
        tab.invalidate_order();
        std::sync::Arc::make_mut(&mut tab.entries)[0] = entry("file.log", false, 10);
        tab.install_entries(vec![entry("file.log", false, 10)], true);
        assert!(tab.visible.is_empty());
    }
}
