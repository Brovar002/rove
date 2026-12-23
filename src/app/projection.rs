//! Build the expensive part of a large local listing off the UI thread.
//! Results only apply to the snapshot and sort/filter request that created
//! them. Cursor and marks are taken from the tab when the worker finishes.
use super::{FileEntry, Rove, Sort, Tab};
use crate::files;
use gpui::{Context, ScrollStrategy, Timer};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

pub(super) const LARGE: usize = 32_768;

#[derive(Default)]
pub(super) struct Cancellation(Option<Arc<AtomicBool>>);
impl Cancellation {
    pub fn renew(&mut self) -> Arc<AtomicBool> {
        self.cancel();
        let flag = Arc::new(AtomicBool::new(false));
        self.0 = Some(flag.clone());
        flag
    }
    pub fn cancel(&mut self) {
        if let Some(flag) = self.0.take() {
            flag.store(true, Ordering::Relaxed);
        }
    }
}
impl Drop for Cancellation {
    fn drop(&mut self) {
        self.cancel();
    }
}

#[derive(Clone, PartialEq, Debug)]
pub(super) struct View {
    sort: Sort,
    descending: bool,
    query: String,
}

pub(super) struct Prepared {
    view: View,
    visible: Vec<usize>,
    unfiltered: Arc<Vec<usize>>,
    dirs: usize,
    bytes: u64,
}

impl View {
    pub fn of(tab: &Tab) -> Self {
        Self {
            sort: tab.sort,
            descending: tab.descending,
            query: tab.filter.to_lowercase(),
        }
    }

    pub fn build(
        self,
        entries: &[FileEntry],
        mut order: Arc<Vec<usize>>,
        candidates: Option<Vec<usize>>,
        cancel: &AtomicBool,
    ) -> Option<Prepared> {
        let mut dirs = 0usize;
        let mut bytes = 0u64;
        let filtered = !self.query.is_empty();
        if let Some(mut rows) = candidates {
            // Extending a selective filter only needs the previous matches.
            // Their order is already correct for this exact snapshot.
            rows.retain(|&i| {
                let entry = &entries[i];
                if !files::folded(&entry.name).contains(&self.query) {
                    return false;
                }
                if entry.is_dir {
                    dirs += 1;
                } else {
                    bytes = bytes.saturating_add(entry.size);
                }
                true
            });
            return (!cancel.load(Ordering::Relaxed)).then_some(Prepared {
                view: self,
                visible: rows,
                unfiltered: order,
                dirs,
                bytes,
            });
        }
        let mut hits = Vec::with_capacity(if filtered { entries.len() } else { 0 });
        for (i, e) in entries.iter().enumerate() {
            if i % 1024 == 0 && cancel.load(Ordering::Relaxed) {
                return None;
            }
            if filtered {
                let hit = files::folded(&e.name).contains(&self.query);
                hits.push(hit);
                if !hit {
                    continue;
                }
            }
            if e.is_dir {
                dirs += 1;
            } else {
                bytes = bytes.saturating_add(e.size);
            }
        }
        let by_name = self.sort == Sort::Name && !self.descending;
        let (visible, unfiltered) = if by_name && filtered {
            (
                hits.into_iter()
                    .enumerate()
                    .filter_map(|(i, hit)| hit.then_some(i))
                    .collect(),
                Default::default(),
            )
        } else {
            if order.len() != entries.len() {
                let mut next: Vec<_> = (0..entries.len()).collect();
                Tab::sort_indices(entries, true, self.sort, self.descending, &mut next);
                order = Arc::new(next);
            }
            if filtered {
                (order.iter().copied().filter(|&i| hits[i]).collect(), order)
            } else {
                (Arc::unwrap_or_clone(order), Default::default())
            }
        };
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        Some(Prepared {
            view: self,
            visible,
            unfiltered,
            dirs,
            bytes,
        })
    }
}

impl Prepared {
    pub fn fits(&self, tab: &Tab) -> bool {
        self.view.sort == tab.sort
            && self.view.descending == tab.descending
            && self.view.query == tab.filter.to_lowercase()
    }
    pub fn install(self, tab: &mut Tab, anchor: Option<usize>) {
        tab.range = None;
        tab.sort_key = Some((tab.sort, tab.descending, tab.revision));
        tab.last_query = self.view.query;
        tab.visible = self.visible;
        tab.unfiltered = self.unfiltered;
        tab.counts.dirs = self.dirs;
        tab.counts.files = tab.visible.len() - self.dirs;
        tab.counts.bytes = self.bytes;
        let parent = anchor.is_none() && tab.path.parent().is_some() && tab.filter.is_empty();
        tab.cursor = anchor
            .and_then(|i| tab.visible.iter().position(|&n| n == i))
            .or_else(|| (!parent && !tab.visible.is_empty()).then_some(0));
    }
}

impl Tab {
    pub(crate) fn projecting(&self) -> bool {
        self.projection.0.is_some()
    }

    pub(crate) fn invalidate_order(&mut self) {
        self.projection.cancel();
        self.ordered = false;
        self.sort_key = None;
        self.last_query.clear();
        self.unfiltered = Default::default();
    }
}

impl Rove {
    pub(super) fn project_large_tab(
        &mut self,
        pane: usize,
        filtering: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let tab = self.panes[pane].tab_mut();
        if !tab.ordered
            || tab.entries.len() < LARGE
            || tab.remote.is_some()
            || tab.archive.is_some()
            || tab.error.is_some()
        {
            return false;
        }
        let view = View::of(tab);
        let id = tab.id;
        let revision = tab.revision;
        let cancel = tab.projection.renew();
        let entries = tab.entries.clone();
        let key = (tab.sort, tab.descending, revision);
        let mut order = Arc::default();
        let mut candidates = None;
        // Keep the old selection addressable during a sort. During a filter,
        // hide the previous hits immediately so Enter cannot open a stale row.
        let anchor = tab
            .cursor
            .and_then(|i| tab.visible.get(i))
            .copied()
            .or(tab.pending_anchor);
        if filtering {
            tab.pending_anchor = anchor;
            if tab.sort_key == Some(key) {
                if tab.sort != Sort::Name || tab.descending {
                    if tab.unfiltered.len() != entries.len() && tab.visible.len() == entries.len() {
                        tab.unfiltered = Arc::new(std::mem::take(&mut tab.visible));
                    }
                    // A second keystroke can cancel the first task without
                    // losing the cached order or re-sorting the directory.
                    order = tab.unfiltered.clone();
                }
                if !tab.last_query.is_empty()
                    && view.query.starts_with(&tab.last_query)
                    && tab.visible.len() < entries.len() / 4
                {
                    candidates = Some(std::mem::take(&mut tab.visible));
                }
            }
            tab.visible.clear();
            tab.cursor = None;
            tab.range = None;
            tab.counts = Default::default();
            tab.last_query.clear();
        }
        cx.spawn(async move |entity, cx| {
            if filtering {
                Timer::after(Duration::from_millis(16)).await;
            }
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let flag = cancel.clone();
            let source = entries.clone();
            let task = cx
                .background_executor()
                .spawn(async move { view.build(&source, order, candidates, &flag) });
            let Some(result) = task.await else { return };
            let _ = entity.update(cx, |this, cx| {
                let Some(tab) = this
                    .panes
                    .iter_mut()
                    .flat_map(|p| &mut p.tabs)
                    .find(|t| t.id == id)
                else {
                    return;
                };
                if cancel.load(Ordering::Relaxed)
                    || revision != tab.revision
                    || !Arc::ptr_eq(&tab.entries, &entries)
                    || !result.fits(tab)
                {
                    return;
                }
                tab.projection.cancel();
                let current = tab.cursor.and_then(|i| tab.visible.get(i)).copied();
                result.install(
                    tab,
                    if filtering {
                        anchor
                    } else {
                        current.or(tab.pending_anchor)
                    },
                );
                tab.pending_anchor = None;
                if let Some(row) = tab.cursor {
                    tab.scroll.scroll_to_item(
                        row,
                        if filtering {
                            ScrollStrategy::Top
                        } else {
                            ScrollStrategy::Center
                        },
                    );
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::entry;
    #[test]
    fn projection_keeps_directory_order_filters_and_ties() {
        let mut tab = Tab::new(0, "/test".into());
        tab.install_entries(
            vec![
                entry("dir", true, 0),
                entry("a.rs", false, 30),
                entry("b.txt", false, 30),
                entry("C.rs", false, 1),
                entry("два.RS", false, 2),
            ],
            true,
        );
        for sort in [Sort::Size, Sort::Name, Sort::Modified, Sort::Extension] {
            for descending in [true, false] {
                for query in ["", "RS", "ДВ", "not-found"] {
                    tab.sort = sort;
                    tab.descending = descending;
                    tab.filter = query.into();
                    tab.rebuild();
                    let expected = (tab.visible.clone(), tab.counts);
                    let projection = View::of(&tab)
                        .build(&tab.entries, Arc::default(), None, &AtomicBool::new(false))
                        .unwrap();
                    assert!(projection.fits(&tab));
                    tab.filter.push('!');
                    assert!(!projection.fits(&tab));
                    tab.filter.pop();
                    projection.install(&mut tab, Some(3));
                    assert_eq!((tab.visible.clone(), tab.counts), expected);
                }
            }
        }
    }

    #[test]
    fn repeated_queries_share_the_order_and_cancel_safely() {
        let mut tab = Tab::new(0, "/test".into());
        let files = (0..1024)
            .map(|i| entry(&format!("note-{i:04}.txt"), false, i))
            .collect();
        tab.install_entries(files, true);
        tab.sort = Sort::Size;
        tab.descending = true;
        tab.filter = "note-00".into();
        tab.rebuild();
        let order = tab.unfiltered.clone();
        let candidates = std::mem::take(&mut tab.visible);
        tab.filter.push('3');
        let cancel = tab.projection.renew();
        assert!(tab.projecting());
        let first = View::of(&tab)
            .build(&tab.entries, order.clone(), Some(candidates), &cancel)
            .unwrap();
        assert_eq!(first.visible, (30..40).rev().collect::<Vec<_>>());
        assert!(Arc::ptr_eq(&first.unfiltered, &order));
        tab.filter.push('7');
        assert!(!first.fits(&tab));
        let next = tab.projection.renew();
        assert!(
            View::of(&tab)
                .build(&tab.entries, order.clone(), None, &cancel)
                .is_none()
        );
        let result = View::of(&tab)
            .build(&tab.entries, order, None, &next)
            .unwrap();
        result.install(&mut tab, Some(37));
        assert_eq!(tab.current_entry().unwrap().size, 37);
        tab.clear_listing();
        assert!(!tab.projecting());
        assert!(next.load(Ordering::Relaxed));
    }

    #[test]
    fn replacing_or_dropping_an_owner_stops_obsolete_work() {
        let mut slot = Cancellation::default();
        let old = slot.renew();
        let latest = slot.renew();
        let tab = Tab::new(0, "/test".into());
        assert!(
            View::of(&tab)
                .build(&[], Arc::default(), None, &old)
                .is_none()
        );
        assert!(!latest.load(Ordering::Relaxed));
        drop(slot);
        assert!(latest.load(Ordering::Relaxed));
    }
}
