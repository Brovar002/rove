//! SFTP shares the comparison surface and keyboard context. The scanner owns
//! the connection until it returns two read-only plans. Only a separate,
//! explicit confirmation transfers the selected plan to the background queue.
#[cfg(test)]
mod tests;
mod view;
use super::{CompareEvent, FolderCompare, Phase, Progress};
use crate::sftp::{
    Sftp,
    sync::{Kind, Node, Plan, Row, Snapshot, Status},
};
use gpui::{Context, ScrollStrategy};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

pub(crate) struct RemoteSide {
    pub index: usize,
    pub authority: String,
    pub login: crate::sftp::Login,
    pub client: Sftp,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Stage {
    Compare,
    Plan,
    Confirm,
    Queued,
}

pub(super) struct RemoteView {
    endpoint: RemoteSide,
    source: usize,
    stage: Stage,
    all: bool,
    table: Option<Table>,
}

#[derive(Default, Debug, PartialEq, Eq)]
struct Totals {
    count: usize,
    replacements: usize,
    bytes: u64,
}

struct Selection {
    plan: Arc<Plan>,
    // Each direction can have different actions and a different action order.
    item_for_row: Vec<Option<usize>>,
    marks: Vec<bool>,
    totals: Totals,
}

fn select_by_default(kind: Kind) -> bool {
    !matches!(kind, Kind::Replace)
}

impl Selection {
    fn new(plan: Plan, rows: &[Row]) -> Self {
        let index = plan
            .items
            .iter()
            .enumerate()
            .map(|(i, item)| (item.path.as_path(), i))
            .collect::<HashMap<_, _>>();
        let item_for_row = rows
            .iter()
            .map(|row| index.get(row.relative.as_path()).copied())
            .collect();
        let mut marks = plan
            .items
            .iter()
            .map(|item| select_by_default(item.kind))
            .collect::<Vec<_>>();
        plan.select_dependencies(&mut marks);
        let mut result = Self {
            plan: Arc::new(plan),
            item_for_row,
            marks,
            totals: Totals::default(),
        };
        result.recount();
        result
    }

    fn recount(&mut self) {
        let mut totals = Totals::default();
        for (item, marked) in self.plan.items.iter().zip(&self.marks) {
            if *marked {
                totals.count += 1;
                totals.replacements += usize::from(matches!(item.kind, Kind::Replace));
                totals.bytes = totals.bytes.saturating_add(item.bytes);
            }
        }
        self.totals = totals;
    }

    fn toggle(&mut self, row: usize) {
        if let Some(item) = self.item_for_row[row] {
            self.plan.toggle(&mut self.marks, item);
            self.recount();
        }
    }

    fn toggle_all(&mut self) {
        self.marks.fill(self.totals.count != self.plan.items.len());
        self.recount();
    }
}

struct Table {
    rows: Vec<Row>,
    by_source: [Selection; 2],
    same: usize,
    conflicts: usize,
    skipped: usize,
}

impl Table {
    fn build(snapshot: Snapshot, remote: usize) -> Self {
        let by_source = std::array::from_fn(|source| {
            Selection::new(snapshot.plan(source != remote), &snapshot.rows)
        });
        let mut table = Self {
            rows: snapshot.rows,
            by_source,
            same: 0,
            conflicts: 0,
            skipped: 0,
        };
        for row in &table.rows {
            match row.status {
                Status::Same => table.same += 1,
                Status::Conflict => table.conflicts += 1,
                Status::Skipped => table.skipped += 1,
                _ => {}
            }
        }
        table
    }
}

impl RemoteView {
    fn new(endpoint: RemoteSide, active: usize, sync: bool) -> Self {
        Self {
            endpoint,
            source: active,
            stage: if sync { Stage::Plan } else { Stage::Compare },
            all: false,
            table: None,
        }
    }

    fn show_plan(&mut self) {
        self.stage = Stage::Plan;
        self.all = false;
    }

    fn selection(&self) -> Option<&Selection> {
        self.table
            .as_ref()
            .map(|table| &table.by_source[self.source])
    }

    fn review(&mut self) {
        if self.stage == Stage::Plan && self.selection().is_some_and(|s| s.totals.count > 0) {
            self.stage = Stage::Confirm;
        }
    }

    fn confirm(&mut self) -> Option<CompareEvent> {
        if self.stage != Stage::Confirm {
            return None;
        }
        let selection = self.selection().filter(|s| s.totals.count > 0)?;
        let event = CompareEvent::QueueRemote {
            plan: selection.plan.clone(),
            selected: selection.marks.clone(),
            authority: self.endpoint.authority.clone(),
            login: self.endpoint.login.clone(),
        };
        // One click or Enter can enqueue a given review at most once.
        self.stage = Stage::Queued;
        Some(event)
    }

    fn row(&self, index: usize) -> Option<&Row> {
        self.table.as_ref()?.rows.get(index)
    }
}

impl FolderCompare {
    pub(crate) fn new_remote(
        roots: [PathBuf; 2],
        endpoint: RemoteSide,
        hidden: bool,
        active: usize,
        sync: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut view = Self::empty(roots, hidden, cx);
        view.remote = Some(Box::new(RemoteView::new(endpoint, active, sync)));
        view.scan_remote(cx);
        view
    }

    fn scan_remote(&mut self, cx: &mut Context<Self>) {
        let remote = self.remote.as_mut().unwrap();
        remote.table = None;
        self.cancel.store(true, Ordering::Release);
        self.cancel = Arc::new(AtomicBool::new(false));
        self.phase = Phase::Running;
        self.progress = Progress::default();
        self.error = None;
        self.visible.clear();
        self.cursor = 0;
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);

        let side = remote.endpoint.index;
        let client = remote.endpoint.client.clone();
        let local = self.roots[1 - side].clone();
        let server = self.roots[side].clone();
        let hidden = self.hidden;
        let cancel = self.cancel.clone();
        let worker_cancel = cancel.clone();
        let (sender, receiver) = async_channel::bounded(1);
        let worker = cx.background_executor().spawn(async move {
            let mut last = Instant::now();
            let snapshot = Snapshot::scan(client, local, server, hidden, &worker_cancel, |p| {
                if last.elapsed() >= Duration::from_millis(100) {
                    let _ = sender.try_send((p.scanned, p.bytes));
                    last = Instant::now();
                }
            })?;
            Ok::<_, std::io::Error>(Table::build(snapshot, side))
        });

        cx.spawn(async move |entity, cx| {
            while let Ok((entries, bytes)) = receiver.recv().await {
                if cancel.load(Ordering::Acquire) {
                    return;
                }
                if entity
                    .update(cx, |view, cx| {
                        if Arc::ptr_eq(&view.cancel, &cancel) {
                            view.progress.entries = entries;
                            view.progress.bytes = bytes;
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    return;
                }
            }
            let result = worker.await;
            let _ = entity.update(cx, |view, cx| {
                if !Arc::ptr_eq(&view.cancel, &cancel) || cancel.load(Ordering::Acquire) {
                    return;
                }
                match result {
                    Ok(table) => {
                        view.remote.as_mut().unwrap().table = Some(table);
                        view.phase = Phase::Finished;
                        view.remote_rows();
                    }
                    Err(error) => {
                        view.error = Some(error.to_string());
                        view.phase = Phase::Failed;
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn remote_rows(&mut self) {
        let remote = self.remote.as_ref().unwrap();
        let Some(table) = &remote.table else { return };
        let row = self.visible.get(self.cursor).copied();
        self.visible.clear();
        // Keep every selected operation visible while reviewing a transfer.
        self.visible.extend(
            table
                .rows
                .iter()
                .enumerate()
                .filter_map(|(i, row)| (remote.all || row.status != Status::Same).then_some(i)),
        );
        self.cursor = row
            .and_then(|i| self.visible.binary_search(&i).ok())
            .unwrap_or_default();
        self.scroll
            .scroll_to_item(self.cursor, ScrollStrategy::Center);
    }

    pub(super) fn remote_key(&mut self, key: &str, page: isize, cx: &mut Context<Self>) {
        let remote = self.remote.as_mut().unwrap();
        if remote.stage == Stage::Queued {
            return;
        }
        if remote.stage == Stage::Confirm {
            match key {
                "escape" | "cmd-w" => remote.stage = Stage::Plan,
                "enter" => {
                    if let Some(event) = remote.confirm() {
                        cx.emit(event);
                    }
                }
                _ => return,
            }
            cx.notify();
            return;
        }
        match key {
            "cmd-w" => cx.emit(CompareEvent::Close),
            "escape" if remote.stage == Stage::Plan => remote.stage = Stage::Compare,
            "escape" => cx.emit(CompareEvent::Close),
            "ctrl-c" => self.stop(cx),
            "cmd-r" | "alt-h" => {
                self.hidden ^= key == "alt-h";
                self.scan_remote(cx);
            }
            "cmd-shift-y" | "enter" if remote.stage == Stage::Compare => {
                remote.show_plan();
                self.remote_rows();
            }
            "0" | "1" if remote.stage == Stage::Compare => {
                remote.all = key == "0";
                self.remote_rows();
            }
            "up" => return self.navigate(-1, cx),
            "down" => return self.navigate(1, cx),
            "pageup" => return self.navigate(-page, cx),
            "pagedown" => return self.navigate(page, cx),
            "home" => return self.navigate(isize::MIN, cx),
            "end" => return self.navigate(isize::MAX, cx),
            "f3" => {
                if let Some(row) = self
                    .visible
                    .get(self.cursor)
                    .and_then(|i| remote.row(*i))
                    .filter(|row| matches!(row.local, Some(Node::File(_))))
                {
                    cx.emit(CompareEvent::Preview(
                        self.roots[1 - remote.endpoint.index].join(&row.relative),
                    ));
                }
            }
            "cmd-enter" => remote.review(),
            _ if remote.stage == Stage::Plan => {
                if let Some(source) = super::sync_view::requested_source(key, remote.source, None) {
                    remote.source = source;
                } else if let Some(table) = &mut remote.table {
                    let selection = &mut table.by_source[remote.source];
                    match key {
                        "cmd-a" => selection.toggle_all(),
                        "space" | "enter" => {
                            if let Some(row) = self.visible.get(self.cursor) {
                                selection.toggle(*row);
                            }
                        }
                        _ => return,
                    }
                }
            }
            _ => return,
        }
        cx.notify();
    }
}
