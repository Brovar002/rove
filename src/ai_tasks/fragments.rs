//! Partial choices are keyed by native relative paths. Reopening a preview
//! can never promote a partial selection to a whole file silently.
use super::*;
use crate::ai_panel::AiHunk;

impl Task {
    pub(super) fn clear_preview(&mut self) {
        self.preview_generation += 1;
        self.state.hunks.clear();
        self.state.hunk_loading = false;
        self.state.selected_change = None;
        self.state.selected_diff.clear();
    }

    pub(super) fn discard_review(&mut self) {
        if self.review.take().is_some() {
            self.record.review_origin = ReviewOrigin::Unverified;
        }
        self.clear_preview();
        self.partial.clear();
        self.state.changes.clear();
        self.record.changes = 0;
    }

    pub(super) fn update_changes(&mut self, next: Option<&Review>) {
        let mut rows = change_rows(next, self.review.as_ref(), &self.state.changes);
        let old: BTreeMap<_, _> = self
            .review
            .iter()
            .flat_map(|r| &r.changes)
            .map(|c| (&c.path, c))
            .collect();
        let mut choices = BTreeMap::new();
        for (c, row) in next.iter().flat_map(|r| &r.changes).zip(&mut rows) {
            if self.record.review_only
                || (self.record.review_origin == ReviewOrigin::Unverified && self.review.is_none())
            {
                row.selected = false;
                continue;
            }
            if let Some(selected) = self.partial.get(&c.path) {
                if old
                    .get(&c.path)
                    .is_some_and(|o| o.before == c.before && o.after == c.after)
                {
                    row.selected = true;
                    row.partial = true;
                    choices.insert(c.path.clone(), selected.clone());
                } else {
                    row.selected = false;
                }
            }
        }
        self.partial = choices;
        self.state.changes = rows;
        self.clear_preview();
    }

    pub(super) fn show_parts(&mut self, key: &str, hunks: Vec<ai_workspace::Hunk>) {
        let Some(i) = key.parse::<usize>().ok() else {
            return;
        };
        let Some(change) = self.review.as_ref().and_then(|r| r.changes.get(i)) else {
            return;
        };
        let Some(row) = self.state.changes.get_mut(i) else {
            return;
        };
        let partial = self.partial.get(&change.path);
        if partial.is_some_and(|indexes| indexes.iter().any(|n| *n >= hunks.len())) {
            self.partial.remove(&change.path);
            row.selected = false;
            row.partial = false;
            self.state.error = Some(tr::tasks::STALE_HUNK_SELECTION.get().into());
            return;
        }
        self.state.hunks = hunks
            .into_iter()
            .enumerate()
            .map(|(index, h)| AiHunk {
                title: h.title,
                diff: h.diff,
                selected: partial.map_or(row.selected, |ids| ids.contains(&index)),
            })
            .collect();
    }

    pub(super) fn toggle_part(&mut self, key: &str, index: usize) {
        if self.busy()
            || self.record.review_only
            || self.state.hunk_loading
            || self.state.selected_change.as_deref() != Some(key)
        {
            return;
        }
        let Ok(i) = key.parse::<usize>() else { return };
        let Some(change) = self.review.as_ref().and_then(|r| r.changes.get(i)) else {
            return;
        };
        let Some(row) = self.state.changes.get_mut(i) else {
            return;
        };
        let Some(hunk) = self.state.hunks.get_mut(index) else {
            return;
        };
        hunk.selected = !hunk.selected;
        let ids: Vec<_> = self
            .state
            .hunks
            .iter()
            .enumerate()
            .filter_map(|(n, h)| h.selected.then_some(n))
            .collect();
        row.selected = !ids.is_empty();
        row.partial = row.selected && ids.len() != self.state.hunks.len();
        if row.partial {
            self.partial.insert(change.path.clone(), ids);
        } else {
            self.partial.remove(&change.path);
        }
    }
    pub(super) fn toggle_whole(&mut self, key: &str) {
        if self.busy() || self.record.review_only {
            return;
        }
        let Ok(i) = key.parse::<usize>() else { return };
        let Some(row) = self.state.changes.get_mut(i) else {
            return;
        };
        let Some(c) = self.review.as_ref().and_then(|r| r.changes.get(i)) else {
            return;
        };
        row.selected = !row.selected;
        row.partial = false;
        self.partial.remove(&c.path);
        if self.state.selected_change.as_deref() == Some(key) {
            for h in &mut self.state.hunks {
                h.selected = row.selected;
            }
        }
    }
    pub(super) fn mark_all(&mut self, selected: bool) {
        if self.busy() || self.record.review_only {
            return;
        }
        self.partial.clear();
        for r in &mut self.state.changes {
            r.selected = selected;
            r.partial = false;
        }
        for h in &mut self.state.hunks {
            h.selected = selected;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai_workspace::{Change, EntryKind, EntryStamp};
    fn change(name: &str, hash: &str) -> Change {
        Change {
            path: name.into(),
            kind: ChangeKind::Modified,
            before: None,
            after: Some(EntryStamp {
                size: 7,
                mode: 0o644,
                kind: EntryKind::File,
                hash: hash.into(),
            }),
            preview: String::new(),
            preview_truncated: false,
        }
    }
    fn parts() -> Vec<ai_workspace::Hunk> {
        (0..3)
            .map(|i| ai_workspace::Hunk {
                title: format!("part {i}"),
                diff: String::new(),
            })
            .collect()
    }
    #[test]
    fn partial_choices_survive_index_shift_but_not_stale_content() {
        let mut task = Task::default();
        let review = Review {
            changes: vec![change("a", "1"), change("b", "2")],
            exclusions: Default::default(),
        };
        task.update_changes(Some(&review));
        task.review = Some(review);
        task.state.selected_change = Some("1".into());
        task.show_parts("1", parts());
        task.toggle_part("1", 0);
        task.toggle_part("0", 2);
        assert!(task.state.changes[1].partial);
        assert_eq!(task.partial[Path::new("b")], vec![1, 2]);
        let next = Review {
            changes: vec![change("b", "2")],
            exclusions: Default::default(),
        };
        task.update_changes(Some(&next));
        task.review = Some(next);
        task.state.selected_change = Some("0".into());
        task.show_parts("0", parts());
        assert!(!task.state.hunks[0].selected);
        let stale = Review {
            changes: vec![change("b", "3")],
            exclusions: Default::default(),
        };
        task.update_changes(Some(&stale));
        assert!(task.partial.is_empty());
        assert!(!task.state.changes[0].selected);
    }

    #[test]
    fn follow_up_requires_new_choices_even_if_the_same_files_reappear() {
        let review = Review {
            changes: vec![change("a", "1")],
            exclusions: Default::default(),
        };
        let mut task = Task::default();
        task.update_changes(Some(&review));
        task.review = Some(review.clone());
        task.toggle_whole("0");
        task.discard_review();
        task.update_changes(Some(&review));
        assert!(!task.state.changes[0].selected);
    }

    #[test]
    fn audit_selection_reopen() {
        let mut task = Task::default();
        let review = Review {
            changes: vec![change("a", "1"), change("b", "2")],
            exclusions: Default::default(),
        };
        task.update_changes(Some(&review));
        task.review = Some(review);
        task.state.selected_change = Some("1".into());
        task.show_parts("1", parts());
        task.toggle_part("1", 0);
        task.toggle_whole("0");
        assert!(task.state.changes[1].partial);
        let mut loaded = Task {
            record: serde_json::from_slice(&serde_json::to_vec(&task.record).unwrap()).unwrap(),
            ..Default::default()
        };
        loaded.update_changes(task.review.as_ref());
        assert!(
            loaded
                .state
                .changes
                .iter()
                .all(|row| !row.selected && !row.partial)
        );
        loaded.review = task.review;
        loaded.toggle_whole("0");
        let unchanged = loaded.review.clone();
        loaded.update_changes(unchanged.as_ref());
        assert!(loaded.state.changes[0].selected);
        assert!(!loaded.state.changes[1].selected);
        let changed = Review {
            changes: vec![change("a", "new"), change("b", "2"), change("c", "3")],
            exclusions: Default::default(),
        };
        loaded.update_changes(Some(&changed));
        assert!(
            loaded
                .state
                .changes
                .iter()
                .all(|row| !row.selected && !row.partial)
        );
    }
}
