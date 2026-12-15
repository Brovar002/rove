//! Window-level history of successful local jobs. One command reverses a whole
//! batch. Never serialize Trash locations or keep open file descriptors here.
use crate::app::Rove;
use crate::operations::journal::{Batch, MAX_ACTIONS};
use gpui::{Context, Window};
use std::collections::VecDeque;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

#[derive(Default)]
pub(crate) struct History {
    stack: VecDeque<Batch>,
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

    pub fn push(&mut self, batch: Batch) {
        if batch.unavailable() {
            self.stack.clear();
        } else if batch.len() > 0 {
            self.stack.push_back(batch);
            while self.stack.len() > 32
                || self.stack.iter().map(Batch::len).sum::<usize>() > MAX_ACTIONS
            {
                self.stack.pop_front();
            }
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
        let Some(mut batch) = self.undo.stack.pop_back() else {
            self.status = Some(crate::tr::undo::EMPTY_HISTORY.get().into());
            cx.notify();
            return;
        };
        let cancel = Arc::new(AtomicBool::new(false));
        self.undo.cancel = Some(cancel.clone());
        self.status = Some(crate::tr::undo::CHECKING_CHANGES.get().into());
        self.operation_errors.clear();
        self.operation_snapshot = None;
        self.focus.focus(window);
        let work = cx.background_executor().spawn(async move {
            let report = batch.apply(&cancel);
            (report, batch)
        });
        cx.spawn(async move |view, cx| {
            let (report, batch) = work.await;
            let _ = view.update(cx, |this, cx| {
                this.undo.cancel = None;
                this.undo.push(batch);
                if this.quitting {
                    return;
                }
                if report.moved.is_empty() {
                    for pane in 0..2 {
                        if this.panes[pane].tab().remote.is_none()
                            && this.panes[pane].tab().archive.is_none()
                        {
                            this.reload(pane, cx);
                        }
                    }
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
