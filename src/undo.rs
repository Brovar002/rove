//! Window-level history of successful local jobs. One command reverses a whole
//! batch. Never serialize Trash locations or keep open file descriptors here.
use crate::app::Rove;
use crate::operations::journal::{Batch, MAX_ACTIONS, Report};
use crate::panel_tools::ZipPositions;
use gpui::{Context, Window};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

// Group transactions retain their own rollback logic. In particular a
// two-name swap cannot be undone by independent filesystem renames.
struct ZipUndo {
    operation: crate::archive::transaction::Undo,
    positions: ZipPositions,
}

enum Entry {
    Zip(Option<Box<ZipUndo>>),
    Files(Batch, Option<PathBuf>),
    Rename(crate::bulk::Undo),
    Organize(crate::organize::Undo),
}

impl Entry {
    fn len(&self) -> usize {
        match self {
            Self::Zip(x) => usize::from(x.is_some()),
            Self::Files(x, _) => x.len(),
            Self::Rename(x) => x.len(),
            Self::Organize(x) => x.len(),
        }
    }

    fn apply(&mut self, cancel: &AtomicBool) -> Report {
        let result = match self {
            Self::Zip(_) => unreachable!(),
            Self::Files(batch, _) => return batch.apply(cancel),
            Self::Rename(x) => x.apply(cancel),
            Self::Organize(x) => x.apply(cancel),
        };
        match result {
            Ok(moved) => Report {
                count: moved.len(),
                moved,
                error: None,
            },
            Err(reason) => Report {
                error: Some(std::io::Error::other(reason)),
                ..Report::default()
            },
        }
    }
}

#[derive(Default)]
pub(crate) struct History {
    stack: VecDeque<Entry>,
    revision: u64,
    activity: Option<u64>,
    cancel: Option<Arc<AtomicBool>>,
}

impl History {
    pub fn busy(&self) -> bool {
        self.cancel.is_some()
    }

    pub fn cancel(&self) {
        if let Some(flag) = &self.cancel {
            flag.store(true, Ordering::Release);
        }
    }

    /// Only the completed queue job may own the action in the activity strip.
    /// A captured button also has to match after a new operation is recorded.
    pub fn activity_id(&self) -> Option<u64> {
        self.activity
            .filter(|id| *id == self.revision && self.available())
    }

    pub fn push(&mut self, batch: Batch, activity: bool) -> Result<(), &'static str> {
        self.push_files(batch, activity, None)
    }

    pub(crate) fn push_files(
        &mut self,
        batch: Batch,
        activity: bool,
        archive: Option<PathBuf>,
    ) -> Result<(), &'static str> {
        if batch.unavailable() {
            self.activity = None;
            return Err(crate::tr::file_fixes::UNDO_MISSING.get());
        }
        let recorded = batch.len() > 0;
        self.record(Entry::Files(batch, archive));
        if activity {
            self.activity = recorded.then_some(self.revision);
        }
        Ok(())
    }

    pub(crate) fn zip(
        &mut self,
        operation: crate::archive::transaction::Undo,
        positions: ZipPositions,
    ) {
        self.record(Entry::Zip(Some(Box::new(ZipUndo {
            operation,
            positions,
        }))));
    }

    pub fn renamed(&mut self, undo: crate::bulk::Undo) {
        self.record(Entry::Rename(undo));
    }

    pub fn organized(&mut self, undo: crate::organize::Undo) {
        self.record(Entry::Organize(undo));
    }

    fn record(&mut self, entry: Entry) {
        if entry.len() > 0 {
            self.revision = self.revision.wrapping_add(1);
            self.activity = None;
            self.stack.push_back(entry);
            while self.stack.len() > 32
                || self.stack.iter().map(Entry::len).sum::<usize>() > MAX_ACTIONS
            {
                self.stack.pop_front();
            }
        }
    }

    // Ctrl+Z in an archive must never reverse an unrelated local job.
    pub(crate) fn for_archive(&self, path: &Path) -> bool {
        match self.stack.back() {
            Some(Entry::Zip(Some(undo))) => undo.operation.path() == path,
            Some(Entry::Files(_, Some(origin))) => origin == path,
            _ => false,
        }
    }

    pub fn available(&self) -> bool {
        !self.busy() && !self.stack.is_empty()
    }
}

impl Rove {
    pub fn undo_file_operation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.overlay_open() {
            return;
        }
        if self.operation_job.is_some() || !self.operation_queue.is_empty() || self.ai.writing() {
            self.status = Some(crate::tr::undo::OPERATIONS_PENDING.get().into());
            cx.notify();
            return;
        }
        if let Some(view) = self.panes[self.active].tab().archive.as_ref()
            && !self.undo.for_archive(view.index.address())
        {
            self.status = Some(crate::tr::zip_actions::ZIP_ONLY.get().into());
            cx.notify();
            return;
        }
        let Some(mut batch) = self.undo.stack.pop_back() else {
            self.status = Some(crate::tr::undo::EMPTY_HISTORY.get().into());
            cx.notify();
            return;
        };
        let cancel = Arc::new(AtomicBool::new(false));
        self.undo.activity = None;
        self.undo.cancel = Some(cancel.clone());
        self.status = Some(crate::tr::undo::CHECKING_CHANGES.get().into());
        self.operation_errors.clear();
        self.operation_snapshot = None;
        self.focus.focus(window);
        let work = cx.background_executor().spawn(async move {
            let (report, restored) = if let Entry::Zip(Some(undo)) = &mut batch {
                match undo.operation.apply(&cancel) {
                    Ok(archive) => {
                        let positions = std::mem::take(&mut undo.positions);
                        batch = Entry::Zip(None);
                        (
                            Report {
                                count: 1,
                                ..Default::default()
                            },
                            Some((archive, positions)),
                        )
                    }
                    Err(e) => (
                        Report {
                            error: Some(e),
                            ..Default::default()
                        },
                        None,
                    ),
                }
            } else {
                (batch.apply(&cancel), None)
            };
            (report, batch, restored)
        });
        cx.spawn(async move |view, cx| {
            let (report, batch, restored) = work.await;
            let _ = view.update(cx, |this, cx| {
                this.undo.cancel = None;
                let organized = matches!(batch, Entry::Organize(_));
                this.undo.record(batch);
                if this.quitting {
                    return;
                }
                if let Some((archive, positions)) = restored {
                    this.install_zip(archive, positions, cx);
                }
                if report.moved.is_empty() {
                    this.invalidate_results(&[]);
                    for pane in 0..2 {
                        if this.panes[pane].tab().remote.is_none()
                            && this.panes[pane].tab().archive.is_none()
                        {
                            this.reload(pane, cx);
                        }
                    }
                } else if organized {
                    this.reflect_file_moves(&report.moved, cx);
                } else {
                    this.reflect_renames(&report.moved, cx);
                }
                let count = report.count;
                this.status = Some(match report.error {
                    Some(error) => {
                        let description = crate::tr::undo::stopped_count(&count);
                        this.operation_snapshot =
                            Some(crate::operations::OperationSnapshot::undo_error(count));
                        this.operation_errors.push(error.to_string());
                        description
                    }
                    None => crate::tr::undo::undone(&count),
                });
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;
    #[test]
    fn activity_belongs_to_the_job_not_the_last_command() {
        let dir = std::env::temp_dir().join(format!("rove-undo-activity-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let rename = |name: &str| {
            let path = dir.join(name);
            std::fs::write(&path, "test").unwrap();
            let m = path.metadata().unwrap();
            Batch::renamed(&dir.join("old"), &path, (m.dev(), m.ino()))
        };
        let mut history = History::default();
        let archive = dir.join("source.zip");
        history
            .push_files(rename("a"), true, Some(archive.clone()))
            .unwrap();
        assert!(history.for_archive(&archive));
        assert!(!history.for_archive(&dir.join("other.zip")));
        let old = history.activity_id().unwrap();
        history.push(rename("b"), false).unwrap();
        assert!(!history.for_archive(&archive));
        assert_eq!(history.activity_id(), None);
        history.push(rename("c"), true).unwrap();
        assert_ne!(history.activity_id().unwrap(), old);
        let invalid = Batch::renamed(&dir.join("old"), &dir.join("missing"), (0, 0));
        assert!(history.push(invalid, true).is_err());
        assert_eq!(history.stack.len(), 3);
        assert!(history.activity_id().is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
