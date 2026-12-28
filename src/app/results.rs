//! Search results are temporary tabs containing references to local files.
//! The search root provides context only. It is never a transfer destination.
use super::{Command, Rove, Tab};
use crate::search::{self, PanelResults, Query, Stats};
use crate::tr::results_panel as text;
use gpui::{Context, ScrollStrategy, Window};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

pub(crate) struct Results {
    pub query: Query,
    pub matches: HashMap<PathBuf, (usize, std::ops::Range<u64>)>,
    pub partial: bool,
    pub stats: Stats,
}

impl Results {
    pub fn label(&self) -> String {
        let q = &self.query;
        match (q.name.is_empty(), q.text.is_empty()) {
            (true, _) => format!("“{}”", q.text),
            (_, true) => q.name.clone(),
            _ => format!("{}  ·  “{}”", q.name, q.text),
        }
    }

    pub fn position(&self, path: &Path) -> Option<(usize, std::ops::Range<u64>)> {
        self.matches.get(path).cloned()
    }
}

impl Tab {
    pub fn is_folder(&self) -> bool {
        self.results.is_none() && self.archive.is_none() && self.remote.is_none()
    }
    pub(crate) fn focus_rename_target(&mut self) {
        if self.results.is_some()
            && self.selection.len() == 1
            && let Some(row) = self
                .selection
                .iter()
                .next()
                .and_then(|path| self.row_for_path(path))
        {
            self.cursor = Some(row);
            self.scroll.scroll_to_item(row, ScrollStrategy::Center);
        }
    }

    pub fn match_offset(&self, path: &Path) -> Option<u64> {
        self.results
            .as_ref()?
            .position(path)
            .map(|(_, range)| range.start)
    }
    fn result_rows(&mut self, data: PanelResults, reveal: Option<&Path>) {
        let PanelResults {
            query,
            entries,
            matches,
            stats,
            partial,
        } = data;
        let old_row = self.cursor.unwrap_or(0);
        let cursor = reveal
            .map(Path::to_owned)
            .or_else(|| self.current_entry().map(|e| e.path.clone()));
        let mut marks = HashMap::with_capacity(self.selection.len());
        // A new hit with the same basename or a replacement at a marked path
        // must never become part of a pending destructive selection.
        if !self.selection.is_empty() {
            for e in self.entries.iter() {
                if self.selection.contains(&e.path)
                    && let Some(id) = e.identity
                {
                    marks.insert(e.path.clone(), id);
                }
            }
        }
        self.clear_listing();
        self.error = None;
        self.dirty = false;
        self.loading = false;
        self.revision += 1;
        self.results = Some(Results {
            query,
            matches,
            stats,
            partial,
        });
        self.replace_entries(entries);
        self.selection = self
            .entries
            .iter()
            .filter(|e| e.identity.is_some_and(|id| marks.get(&e.path) == Some(&id)))
            .map(|e| e.path.clone())
            .collect();
        self.recount_selected();
        self.cursor = cursor
            .as_deref()
            .and_then(|p| self.row_for_path(p))
            .or_else(|| (!self.visible.is_empty()).then(|| old_row.min(self.visible.len() - 1)));
        if let Some(row) = self.cursor {
            self.scroll.scroll_to_item(row, ScrollStrategy::Center);
        }
    }

    fn invalidate_results(&mut self, changed: &[PathBuf]) {
        if self.results.is_some()
            && (changed.is_empty()
                || changed
                    .iter()
                    .any(|p| p.starts_with(&self.path) || self.path.starts_with(p)))
        {
            self.stop_results();
            self.dirty = true;
        }
    }

    pub(super) fn stop_results(&mut self) -> bool {
        if self.results.is_none() || !self.loading {
            return false;
        }
        self.read_cancel.cancel();
        self.revision += 1;
        self.loading = false;
        true
    }
}

/// A directory and one of its descendants cannot both be independent sources.
pub(crate) fn overlapping(paths: &[PathBuf]) -> bool {
    if paths.len() < 2 {
        return false;
    }
    let selected: HashSet<_> = paths.iter().map(PathBuf::as_path).collect();
    paths
        .iter()
        .any(|path| path.ancestors().skip(1).any(|p| selected.contains(p)))
}

impl Rove {
    /// Background operations can finish after their source tab has been
    /// deactivated. Rescan affected queries only when they become visible.
    pub(crate) fn invalidate_results(&mut self, changed: &[PathBuf]) {
        for tab in self.panes.iter_mut().flat_map(|p| p.tabs.iter_mut()) {
            tab.invalidate_results(changed);
        }
    }

    pub(crate) fn show_search_results(
        &mut self,
        root: PathBuf,
        results: PanelResults,
        cursor: Option<&Path>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pane = self.active;
        let mut tab = Tab::new(self.next_tab_id, root);
        self.next_tab_id += 1;
        tab.result_rows(results, cursor);
        self.close_foreground(window, cx);
        self.status = None;
        self.panes[pane].tabs.push(tab);
        let slot = self.panes[pane].tabs.len() - 1;
        self.switch_tab(pane, slot, window, cx);
    }

    pub(super) fn refresh_results(
        &mut self,
        pane: usize,
        reveal: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let tab = self.panes[pane].tab_mut();
        let Some(results) = &tab.results else {
            return;
        };
        let query = results.query.clone();
        let root = tab.path.clone();
        let token = tab.read_cancel.renew();
        let id = tab.id;
        tab.revision += 1;
        let revision = tab.revision;
        // Retrying a failed or stale search must not restore permission
        // to use its old rows if the retry is then cancelled.
        tab.loading = true;
        let cancel = token.clone();
        let work = cx
            .background_executor()
            .spawn(async move { search::rerun(root, query, &cancel) });
        cx.spawn(async move |view, cx| {
            let answer = work.await;
            if token.load(Ordering::Relaxed) {
                return;
            }
            let _ = view.update(cx, |this, cx| {
                let Some(tab) = this
                    .panes
                    .iter_mut()
                    .flat_map(|p| p.tabs.iter_mut())
                    .find(|tab| tab.id == id && tab.revision == revision && tab.results.is_some())
                else {
                    return;
                };
                tab.loading = false;
                match answer {
                    Ok(snapshot) => tab.result_rows(snapshot, reveal.as_deref()),
                    Err(error) => {
                        tab.error = Some(error);
                        tab.dirty = true;
                        tab.clear_selection();
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn close_results(
        &mut self,
        pane: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let index = self.panes[pane].active_tab;
        if self.panes[pane].tabs.len() == 1 {
            let root = self.panes[pane].tab().path.clone();
            self.navigate(pane, root, false, cx);
            self.focus.focus(window);
        } else {
            self.close_tab(pane, index, window, cx);
        }
    }

    fn reveal_result(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.active;
        let Some(entry) = self.panes[pane].tab().current_entry() else {
            self.close_results(pane, window, cx);
            return;
        };
        let (folder, reveal) = if entry.is_dir {
            (entry.path.clone(), None)
        } else {
            let Some(folder) = entry.path.parent() else {
                return;
            };
            (folder.to_owned(), Some(entry.path.clone()))
        };
        let existing = self.panes[pane]
            .tabs
            .iter()
            .position(|t| t.is_folder() && t.path == folder && t.filter.is_empty());
        let index = existing.unwrap_or_else(|| {
            let idx = self.panes[pane].tabs.len();
            self.panes[pane]
                .tabs
                .push(Tab::new(self.next_tab_id, folder.clone()));
            self.next_tab_id += 1;
            idx
        });
        if !self.show_hidden
            && reveal
                .as_deref()
                .and_then(Path::file_name)
                .is_some_and(|name| name.as_encoded_bytes().starts_with(b"."))
        {
            self.show_hidden = true;
            if self.panes[1 - pane].tab().is_folder() {
                self.reload(1 - pane, cx);
            }
        }
        self.activate(pane, window, cx);
        self.panes[pane].active_tab = index;
        self.panes[pane].tab_scroll.scroll_to_item(index);
        self.panes[pane].editing_path = false;
        self.panes[pane].filter_visible = false;
        self.panes[pane]
            .filter_input
            .update(cx, |field, cx| field.set_text("", cx));
        self.reload_at(pane, reveal, cx);
    }

    pub(super) fn handle_result_command(
        &mut self,
        command: Command,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let pane = self.active;
        if self.panes[pane].tab().results.is_none() {
            return false;
        }
        match command {
            Command::Open => self.reveal_result(window, cx),
            Command::Back | Command::Parent => self.close_results(pane, window, cx),
            Command::CutSelection | Command::CopySelection
                if overlapping(&self.selected_paths()) =>
            {
                self.status = Some(text::NESTED.get().into())
            }
            _ => return false,
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        operations::{ConflictChoice, OperationJob, OperationKind, OperationRequest},
        sftp::tests::Fixture,
        workflow::selected_ids,
    };
    use std::{
        fs,
        sync::atomic::AtomicBool,
        time::{Duration, Instant},
    };

    fn find(root: &Path) -> PanelResults {
        search::rerun(
            root.to_owned(),
            Query {
                name: "*.txt".into(),
                text: "needle".into(),
                hidden: false,
                case_sensitive: false,
            },
            &AtomicBool::new(false),
        )
        .unwrap()
    }

    fn two() -> (Fixture, Tab, PathBuf, PathBuf) {
        let dir = Fixture::new();
        let root = dir.0.join("local");
        let a = root.join("one/report.txt");
        let b = root.join("two/report.txt");
        for file in [&a, &b] {
            fs::create_dir(file.parent().unwrap()).unwrap();
        }
        fs::write(&a, "one\nneedle").unwrap();
        fs::write(&b, "two\nmore\nneedle").unwrap();
        let mut tab = Tab::new(1, root.clone());
        tab.result_rows(find(&root), Some(&b));
        (dir, tab, a, b)
    }

    fn copy(tab: &Tab, paths: Vec<PathBuf>, dest: PathBuf) -> crate::operations::OperationSnapshot {
        let job = OperationJob::start(
            OperationRequest {
                source_ids: Some(selected_ids(tab, &paths).unwrap()),
                kind: OperationKind::Copy,
                archive: None,
                sources: paths,
                destination: dest,
            },
            None,
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            let state = job.snapshot();
            if state.finished {
                return state;
            }
            if let Some(conflict) = state.conflict {
                job.resolve_conflict(conflict.id, ConflictChoice::KeepBoth);
            }
            if Instant::now() >= deadline {
                job.cancel();
                panic!("file operation timed out");
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn positions_and_marks_use_native_paths_across_rescan_and_filtering() {
        let (_dir, mut tab, a, b) = two();
        assert_eq!(tab.current_entry().unwrap().path, b);
        assert_eq!(tab.match_offset(&a), Some(4));
        assert_eq!(tab.match_offset(&b), Some(9));
        tab.mark_visible();
        tab.sort = crate::app::Sort::Size;
        tab.descending = true;
        tab.filter = "port".into();
        tab.rebuild();
        assert_eq!(tab.current_entry().unwrap().path, b);
        fs::rename(&a, a.with_extension("old")).unwrap();
        fs::write(&a, "needle").unwrap();
        tab.result_rows(find(&tab.path), None);
        assert_eq!(tab.selection, HashSet::from([b.clone()]));
        assert_eq!(tab.counts.selected_files, 1);
        assert_eq!(tab.match_offset(&a), Some(0));
        assert_eq!(tab.current_entry().unwrap().path, b);
        fs::write(&b, "no longer here").unwrap();
        tab.result_rows(find(&tab.path), None);
        assert_eq!(tab.match_offset(&b), None);
        assert!(tab.selection.is_empty());
        assert_eq!(tab.current_entry().unwrap().path, a);
    }

    #[test]
    fn copying_two_equal_basenames_uses_both_parents_and_conflict_policy() {
        let (dir, mut tab, a, b) = two();
        tab.mark_visible();
        let target = dir.0.join("dest");
        let snapshot = copy(&tab, vec![a.clone(), b.clone()], target.clone());
        assert!(snapshot.errors.is_empty(), "{:?}", snapshot.errors);
        let mut actual = fs::read_dir(target)
            .unwrap()
            .map(|e| fs::read(e.unwrap().path()).unwrap())
            .collect::<Vec<_>>();
        actual.sort();
        assert_eq!(actual, [fs::read(a).unwrap(), fs::read(b).unwrap()]);
    }

    #[test]
    fn replaced_hit_is_not_copied_from_stale_selection() {
        let (dir, tab, a, _) = two();
        fs::rename(&a, a.with_extension("saved")).unwrap();
        fs::write(&a, "other file").unwrap();
        let target = dir.0.join("dest");
        let snapshot = copy(&tab, vec![a], target.clone());
        assert!(!snapshot.errors.is_empty());
        assert!(fs::read_dir(target).unwrap().next().is_none());
    }

    #[test]
    fn cancelling_refresh_preserves_snapshot_and_disarms_old_worker() {
        let (_dir, mut tab, _, b) = two();
        tab.loading = true;
        let token = tab.read_cancel.renew();
        let generation = tab.revision;
        assert!(tab.stop_results());
        assert!(token.load(Ordering::Relaxed));
        assert_ne!(generation, tab.revision);
        assert!(!tab.loading);
        assert!(!tab.stop_results());
        assert_eq!(tab.current_entry().unwrap().path, b);
    }

    #[test]
    fn only_a_successful_refresh_revives_a_stale_search() {
        let (_dir, mut tab, a, _) = two();
        tab.invalidate_results(&[PathBuf::from("/unrelated")]);
        assert!(!tab.dirty);
        tab.loading = true;
        let old = tab.read_cancel.renew();
        tab.invalidate_results(&[a]);
        assert!(tab.dirty && old.load(Ordering::Relaxed) && !tab.loading);
        tab.loading = true;
        assert!(tab.stop_results());
        assert!(tab.dirty);
        tab.result_rows(find(&tab.path), None);
        assert!(!tab.dirty && !tab.loading && tab.error.is_none());
    }

    #[test]
    fn rename_on_a_single_mark_does_not_pick_the_next_row() {
        let (_dir, mut tab, a, b) = two();
        tab.mark_row(tab.row_for_path(&a).unwrap());
        tab.cursor = tab.row_for_path(&b);
        tab.focus_rename_target();
        assert_eq!(tab.current_entry().unwrap().path, a);
    }

    #[test]
    fn nested_and_sibling_selections_are_distinct() {
        let paths = |names: &[&str]| names.iter().map(PathBuf::from).collect::<Vec<_>>();
        assert!(overlapping(&paths(&["/a/b/c", "/a"])));
        assert!(!overlapping(&paths(&["/a/b", "/a/bc", "/c/b"])));
    }
}
