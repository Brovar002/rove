//! A search tab owns a local snapshot. Opening it does not walk the tree
//! again. Explicit refresh reuses the same matcher and traversal limits.
use super::{Hit, Query, Stats, engine};
use crate::files::FileEntry;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug)]
pub(crate) struct PanelResults {
    pub query: Query,
    pub entries: Vec<FileEntry>,
    pub matches: HashMap<PathBuf, (usize, std::ops::Range<u64>)>,
    pub stats: Stats,
    pub partial: bool,
}

impl PanelResults {
    fn empty(query: Query) -> Self {
        Self {
            query,
            entries: Vec::new(),
            matches: HashMap::new(),
            stats: Stats::default(),
            partial: true,
        }
    }
    fn push(&mut self, entry: FileEntry, location: Option<(usize, std::ops::Range<u64>)>) {
        if let Some(position) = location {
            self.matches.insert(entry.path.clone(), position);
        }
        self.entries.push(entry);
    }

    /// The modal retains its rows if the receiving pane cannot accept
    /// another tab. Only copy display metadata, never line excerpts.
    pub(super) fn snapshot(query: Query, hits: &[Hit], stats: Stats, partial: bool) -> Self {
        let mut panel = Self::empty(query);
        panel.partial = partial || stats.limit || stats.inaccessible != 0;
        panel.stats = stats;
        panel.entries.reserve(hits.len());
        for hit in hits {
            panel.push(hit.entry.clone(), hit.location());
        }
        panel
    }
}

impl Hit {
    fn location(&self) -> Option<(usize, std::ops::Range<u64>)> {
        self.excerpt.as_ref().map(|m| (m.line, m.offset..m.end))
    }
}

/// A cancelled refresh never replaces a prior good snapshot with an empty
/// list. The original, explicitly stopped search can still be exported.
pub(crate) fn rerun(
    root: PathBuf,
    query: Query,
    cancel: &AtomicBool,
) -> Result<PanelResults, String> {
    let mut panel = PanelResults::empty(query.clone());
    let mut finished = false;
    engine::run(root, query, cancel, |batch| {
        for hit in batch.hits {
            let location = hit.location();
            panel.push(hit.entry, location);
        }
        panel.stats = batch.stats;
        finished = batch.finished;
        !cancel.load(Ordering::Relaxed)
    })?;
    if !finished || cancel.load(Ordering::Relaxed) {
        return Err(crate::tr::common::STOPPED.get().into());
    }
    panel.partial = panel.stats.limit || panel.stats.inaccessible != 0;
    Ok(panel)
}
