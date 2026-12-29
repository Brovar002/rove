use crate::app::{Rove, Sort, Tab};
use crate::archive::Format;
use crate::everyday::QueuedOperation;
use crate::operations::{ConflictChoice, OperationJob, OperationKind, OperationRequest, SourceIds};
use crate::session::{PaneState, SavedSort, SessionState, TabState, WindowState};
use crate::terminal::{TerminalEvent, TerminalLaunch, TerminalTarget, TerminalView};
use crate::transfers::Work;
use crate::viewer::{FileViewer, ViewerEvent};
use gpui::{AppContext as _, Context, Entity, Subscription, Timer, Window, WindowBounds};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

pub(crate) struct OperationDraft {
    pub restored: Option<crate::transfers::saved::Guard>,
    pub kind: OperationKind,
    pub sources: Vec<PathBuf>,
    pub source_ids: Option<SourceIds>,
    pub initial_destination: Option<PathBuf>,
    pub base: PathBuf,
    pub archive: Option<crate::archive::Archive>,
    pub parent: Option<PathBuf>,
    pub scroll: gpui::UniformListScrollHandle,
}

impl OperationDraft {
    pub fn parent_for(sources: &[PathBuf]) -> Option<PathBuf> {
        if sources.len() < 2 {
            return None;
        }
        let first = sources[0].parent()?;
        sources
            .iter()
            .all(|p| p.parent() == Some(first))
            .then(|| first.to_owned())
    }
}

/// Use the identities from the rows the user actually saw. Do not stat
/// sources on the UI thread, especially on slow or unmounted volumes.
pub(crate) fn selected_ids(tab: &Tab, paths: &[PathBuf]) -> Result<SourceIds, &'static str> {
    let bad = crate::tr::clipboard::VERIFICATION_FAILED.get();
    let mut ids = std::collections::HashMap::with_capacity(paths.len());
    if paths.len() <= 16 || paths.len() < tab.entries.len() / 64 {
        for path in paths {
            let item = tab.listed_entry(path).and_then(|e| e.identity).ok_or(bad)?;
            ids.insert(path.clone(), item);
        }
    } else {
        // Avoid repeated case folding and binary searches for large batches.
        let selected: std::collections::HashSet<_> = paths.iter().collect();
        for entry in tab.entries.iter() {
            if selected.contains(&entry.path) {
                ids.insert(entry.path.clone(), entry.identity.ok_or(bad)?);
            }
        }
        if ids.len() != selected.len() {
            return Err(bad);
        }
    }
    Ok(Arc::new(ids))
}

pub(crate) fn destination_label(path: &Path, home: &Path) -> String {
    if path
        .to_str()
        .is_some_and(|s| !s.chars().any(char::is_control))
    {
        crate::files::compact_path(path, Some(home))
    } else {
        // Show escaped control and non-UTF-8 bytes instead of silently turning
        // a tab into a space or displaying the name of a different directory.
        format!("{path:?}")
    }
}

fn resolve_destination(input: &str, initial: Option<&Path>, base: &Path, home: &Path) -> PathBuf {
    if let Some(path) = initial
        && input == destination_label(path, home)
    {
        return path.to_owned();
    }
    if input == "~" {
        return home.to_owned();
    }
    if let Some(path) = input.strip_prefix("~/") {
        return home.join(path);
    }
    base.join(input)
}

/// Keep the same native path order regardless of the visible sort or filter.
fn selection_paths(tab: &Tab) -> Vec<PathBuf> {
    if tab.selection.is_empty() {
        tab.current_entry()
            .map(|entry| vec![entry.path.clone()])
            .unwrap_or_default()
    } else {
        let mut paths: Vec<_> = tab.selection.iter().cloned().collect();
        // Marks are unique. A stable sort only adds scratch space.
        paths.sort_unstable();
        paths
    }
}

fn operation_sources(tab: &Tab, kind: OperationKind) -> Result<Vec<PathBuf>, String> {
    if kind == OperationKind::CreateDirectory {
        return Ok(Vec::new());
    }
    // Reject oversized jobs before cloning and sorting a very large selection.
    // The operation worker checks the limit again before changing any files.
    if tab.archive.is_none() {
        crate::operations::check_action_count(kind, tab.selection.len())
            .map_err(|error| error.to_string())?;
    }
    let sources = selection_paths(tab);
    if tab.results.is_some() && crate::app::results::overlapping(&sources) {
        return Err(crate::tr::results_panel::NESTED.get().into());
    }
    if sources.is_empty() {
        return Err(crate::tr::workflow::SELECTION_REQUIRED.get().into());
    }
    Ok(sources)
}

impl From<Sort> for SavedSort {
    fn from(sort: Sort) -> Self {
        match sort {
            Sort::Name => Self::Name,
            Sort::Extension => Self::Extension,
            Sort::Size => Self::Size,
            Sort::Modified => Self::Modified,
        }
    }
}

// Keep temporary queries and their text out of the saved session. If the
// last normal tab was closed, restore the search root as a regular folder.
fn saved_tabs(tabs: &[Tab]) -> impl Iterator<Item = (usize, &Tab)> {
    let temporary_only = tabs.iter().all(|tab| tab.results.is_some());
    tabs.iter()
        .enumerate()
        .filter(move |(i, tab)| tab.results.is_none() || (temporary_only && *i == 0))
}

fn saved_slot(tabs: &[Tab], active: usize) -> usize {
    saved_tabs(tabs)
        .take_while(|(i, _)| *i <= active)
        .count()
        .saturating_sub(1)
}

fn tabs_match(saved: &PaneState, tabs: &[Tab], active_tab: usize) -> bool {
    saved.active_tab == saved_slot(tabs, active_tab)
        && saved.tabs.len() == saved_tabs(tabs).count()
        && saved
            .tabs
            .iter()
            .zip(saved_tabs(tabs))
            .all(|(stored, (_, tab))| {
                stored.path == tab.path
                    && stored.sort == tab.sort.into()
                    && stored.descending == tab.descending
            })
}

fn snapshot_tabs(tabs: &[Tab], active_tab: usize) -> PaneState {
    PaneState {
        tabs: saved_tabs(tabs)
            .map(|(_, tab)| TabState {
                path: tab.path.clone(),
                sort: tab.sort.into(),
                descending: tab.descending,
            })
            .collect(),
        active_tab: saved_slot(tabs, active_tab),
    }
}

fn reusable_shell(launch: TerminalLaunch, exit: Option<crate::terminal::TerminalExit>) -> bool {
    launch == TerminalLaunch::Shell && exit.is_none()
}

pub(crate) struct TerminalTab {
    launch: TerminalLaunch,
    pub view: Entity<TerminalView>,
    pub target: TerminalTarget,
    pub label: String,
    pub _subscription: Subscription,
}

impl Rove {
    pub fn overlay_open(&self) -> bool {
        self.quitting
            || self.transfers.open()
            || self.file_menu.is_some()
            || self.automation.dialog.is_some()
            || self.recovery.is_open()
            || self.preferences.is_some()
            || self.launcher.is_some()
            || self.git_screen.is_some()
            || self.undo.busy()
            || self.remote.is_open()
            || self.operation_draft.is_some()
            || self.viewer.is_some()
            || self.rename.is_some()
            || self.editor.is_some()
            || self.search.is_some()
            || self.tools.busy()
            || self.tools.panel_open()
            || self.has_conflict()
    }

    pub fn has_conflict(&self) -> bool {
        self.operation_snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.conflict.is_some())
    }
    pub fn selected_paths(&self) -> Vec<PathBuf> {
        selection_paths(self.panes[self.active].tab())
    }

    pub fn begin_operation(
        &mut self,
        kind: OperationKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .operation_snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.conflict.is_some())
        {
            return;
        }
        let sources = match operation_sources(self.panes[self.active].tab(), kind) {
            Ok(paths) => paths,
            Err(error) => {
                self.status = Some(error);
                cx.notify();
                return;
            }
        };
        self.commands_open = false;
        self.operation_error = None;
        let base = self.panes[self.active].tab().path.clone();
        let archive = self.panes[self.active]
            .tab()
            .archive
            .as_ref()
            .map(|view| view.index.clone());
        if archive.is_some() && kind != OperationKind::Copy {
            return;
        }
        let source_ids = if archive.is_none() && !matches!(kind, OperationKind::CreateDirectory) {
            match selected_ids(self.panes[self.active].tab(), &sources) {
                Ok(ids) => Some(ids),
                Err(message) => {
                    self.status = Some(message.into());
                    cx.notify();
                    return;
                }
            }
        } else {
            None
        };
        let initial_destination = matches!(kind, OperationKind::Copy | OperationKind::Move)
            .then(|| self.panes[1 - self.active].tab().path.clone());
        let destination = if let OperationKind::PackArchive(format) = kind {
            let stem = if sources.len() == 1 {
                sources[0]
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned()
            } else {
                crate::tr::common::ARCHIVE.get().to_owned()
            };
            format!("{stem}{}", format.suffix())
        } else if let Some(target) = &initial_destination {
            destination_label(target, &self.home)
        } else {
            String::new()
        };
        self.operation_input.update(cx, |input, cx| {
            input.set_text(&destination, cx);
            if let OperationKind::PackArchive(format) = kind {
                input.select_name(destination.len() - format.suffix().len(), cx);
            }
        });
        self.transfer_controls = (archive.is_none()
            && matches!(kind, OperationKind::Copy | OperationKind::Move))
        .then(|| crate::workflow_ui::controls::Controls::new(Default::default(), true, window, cx));
        self.operation_draft = Some(OperationDraft {
            restored: None,
            parent: OperationDraft::parent_for(&sources),
            scroll: Default::default(),
            kind,
            sources,
            source_ids,
            initial_destination,
            archive,
            base,
        });
        if matches!(kind, OperationKind::Trash) {
            self.dialog_focus.focus(window);
        } else {
            self.operation_input.read(cx).focus_handle.focus(window);
        }
        cx.notify();
    }

    pub(crate) fn expected_destination(
        &self,
        kind: OperationKind,
        destination: &Path,
        cx: &Context<Self>,
    ) -> Option<crate::operations::volume::Expected> {
        use crate::operations::volume::{self, Expected};
        let path = volume::folder(kind, destination)?;
        for tab in self.panes.iter().map(|pane| pane.tab()) {
            if tab.is_folder()
                && tab.path == path
                && let Some(id) = tab.directory_id
            {
                return Some(Expected::Listed(id));
            }
        }
        // A non-panel destination can be chosen by typing a path. Capture it
        // in the background when the actual transfer has to wait in the queue.
        self.operation_job.as_ref()?;
        let path = path.to_owned();
        let (sender, receiver) = std::sync::mpsc::channel();
        cx.background_executor()
            .spawn(async move {
                let _ = sender.send(volume::identity(&path));
            })
            .detach();
        Some(Expected::Pending(receiver))
    }

    pub(crate) fn set_archive_format(
        &mut self,
        format: Format,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_conflict() {
            return;
        }
        let Some(OperationDraft {
            kind: OperationKind::PackArchive(selected),
            ..
        }) = &mut self.operation_draft
        else {
            return;
        };
        *selected = format;
        self.operation_error = None;
        self.operation_input.update(cx, |input, cx| {
            let name = format.replace_suffix(&input.text());
            input.set_text(&name, cx);
            input.select_name(name.len() - format.suffix().len(), cx);
            input.focus_handle.focus(window);
        });
        cx.notify();
    }

    pub(crate) fn review_local_transfer(
        &mut self,
        request: OperationRequest,
        guard: crate::transfers::saved::Guard,
        options: crate::transfer_options::Options,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let destination = destination_label(&request.destination, &self.home);
        self.operation_input
            .update(cx, |field, cx| field.set_text(&destination, cx));
        self.operation_error = None;
        self.operation_draft = Some(OperationDraft {
            restored: Some(guard),
            parent: OperationDraft::parent_for(&request.sources),
            scroll: Default::default(),
            kind: request.kind,
            sources: request.sources,
            source_ids: request.source_ids,
            initial_destination: Some(request.destination.clone()),
            archive: None,
            base: request.destination,
        });
        self.transfer_controls = (request.kind != OperationKind::PasteCopy)
            .then(|| crate::workflow_ui::controls::Controls::new(options, true, window, cx));
        self.dialog_focus.focus(window);
        cx.notify();
    }

    pub fn confirm_operation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tools.zip.is_some() && !self.has_conflict() {
            self.confirm_zip(window, cx);
            return;
        }
        if self
            .operation_snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.conflict.is_some())
        {
            self.resolve_conflict(self.conflict_choice, window, cx);
            return;
        }
        let Some(draft) = &self.operation_draft else {
            return;
        };
        let input = self.operation_input.read(cx).text();
        if !matches!(draft.kind, OperationKind::Trash) && input.trim().is_empty() {
            self.operation_error = Some(
                match draft.kind {
                    OperationKind::CreateDirectory => {
                        crate::tr::workflow::FOLDER_NAME_REQUIRED.get()
                    }
                    OperationKind::PackArchive(_) => {
                        crate::tr::workflow::ARCHIVE_NAME_REQUIRED.get()
                    }
                    _ => crate::tr::workflow::DESTINATION_REQUIRED.get(),
                }
                .into(),
            );
            cx.notify();
            return;
        }
        let destination = if let OperationKind::PackArchive(format) = draft.kind {
            let Some(name) = format.output_name(&input) else {
                self.operation_error = Some(crate::tr::workflow::INVALID_ARCHIVE_NAME.get().into());
                cx.notify();
                return;
            };
            draft.base.join(name)
        } else if matches!(draft.kind, OperationKind::Trash) {
            PathBuf::new()
        } else {
            resolve_destination(
                &input,
                draft.initial_destination.as_deref(),
                &draft.base,
                &self.home,
            )
        };
        let options = match self
            .transfer_controls
            .as_mut()
            .map(|controls| controls.read(window, cx))
            .transpose()
        {
            Ok(options) => options.unwrap_or_default(),
            Err(message) => {
                self.operation_error = Some(message);
                cx.notify();
                return;
            }
        };
        let key = draft.restored.as_ref().map(|g| g.key);
        let expected = if let Some(guard) = &draft.restored {
            if draft.initial_destination.as_ref() != Some(&destination) {
                self.operation_error = Some(crate::tr::saved_queue::FIXED_TARGET.get().into());
                cx.notify();
                return;
            }
            if let Err(error) = guard.check_options(&options) {
                self.operation_error = Some(error.to_string());
                cx.notify();
                return;
            }
            Some(guard.expected())
        } else {
            self.expected_destination(draft.kind, &destination, cx)
        };
        let pending = QueuedOperation {
            options,
            expected,
            request: OperationRequest {
                kind: draft.kind,
                archive: draft.archive.clone(),
                sources: draft.sources.clone(),
                source_ids: draft.source_ids.clone(),
                destination,
            },
            cut: None,
        };
        self.operation_draft = None;
        self.transfer_controls = None;
        self.operation_error = None;
        self.focus.focus(window);
        self.enqueue_saved(key, Work::Local(pending), cx);
        cx.notify();
    }

    pub(crate) fn enqueue(&mut self, work: Work, cx: &mut Context<Self>) {
        self.enqueue_saved(None, work, cx);
    }

    pub(crate) fn enqueue_saved(&mut self, key: Option<u128>, work: Work, cx: &mut Context<Self>) {
        if self.operation_job.is_none() && self.operation_queue.is_empty() {
            self.operation_errors.clear();
        }
        self.operation_queue
            .push_back(self.transfers.admit(key, work));
        self.start_next_operation(cx);
        cx.notify();
    }

    pub(crate) fn start_next_operation(&mut self, cx: &mut Context<Self>) {
        if self.quitting {
            return;
        }
        if self.operation_job.is_some() {
            return;
        }
        if let Some(front) = self.operation_queue.front()
            && !self.transfers.saved.ready(front.summary.id)
        {
            return;
        }
        let Some(pending) = self.operation_queue.pop_front() else {
            return;
        };
        let cut = pending.cut();
        let archive_origin = match &pending.work {
            Work::Local(job) => job.request.archive.as_ref().map(|a| a.address().to_owned()),
            _ => None,
        };
        let touched = match &pending.work {
            Work::Local(job) => {
                let mut roots = Vec::new();
                if job.request.kind != OperationKind::Trash {
                    roots.push(job.request.destination.clone());
                }
                if matches!(job.request.kind, OperationKind::Move | OperationKind::Trash) {
                    roots.extend(job.request.sources.iter().cloned());
                }
                roots
            }
            Work::Transfer(_, copy) if !copy.upload => vec![copy.local.clone()],
            Work::Transfer(..) | Work::Relay(..) => Vec::new(),
            Work::Sync { plan, .. } => vec![plan.local.clone()],
        };
        let job = match self.transfers.begin(pending) {
            Work::Local(QueuedOperation {
                request,
                expected,
                options,
                ..
            }) => {
                if options.filtered() || options.skip_identical || options.resume {
                    OperationJob::start_with_options(request, expected, options)
                } else {
                    OperationJob::start(request, expected)
                }
            }
            Work::Relay(from, to, plan) => OperationJob::relay(from, to, plan),
            Work::Transfer(client, copy) => OperationJob::transfer(client, copy),
            Work::Sync { plan, selected, .. } => OperationJob::synchronize(plan, selected),
        };
        match job {
            Ok(job) => {
                self.cut_in_progress = cut;
                let job = Arc::new(job);
                self.operation_snapshot = Some(job.snapshot());
                self.conflict_choice = ConflictChoice::KeepBoth;
                self.status = None;
                self.operation_job = Some(job.clone());
                cx.spawn(async move |entity, cx| {
                    loop {
                        Timer::after(Duration::from_millis(80)).await;
                        let snapshot = job.snapshot();
                        let finished = snapshot.finished;
                        if entity
                            .update(cx, |this, cx| {
                                let tick = this
                                    .transfers
                                    .active
                                    .as_mut()
                                    .is_some_and(|active| active.update_clock(&snapshot));
                                let changed =
                                    tick || this.operation_snapshot.as_ref() != Some(&snapshot);
                                if finished {
                                    let done_id = this.transfers.active_id();
                                    if let Some(id) = done_id {
                                        this.transfers.saved.finish(id, &snapshot, this.quitting);
                                    }
                                    this.transfers.finish(&snapshot);
                                    if let Some(id) = done_id
                                        && !snapshot.can_undo
                                        && snapshot.errors.is_empty()
                                        && snapshot.skipped_items == 0
                                        && !snapshot.cancelled
                                        && snapshot.detail.is_none()
                                        && this.operation_errors.is_empty()
                                        && this.operation_queue.is_empty()
                                    {
                                        this.hide_finished_activity(id, cx);
                                    }
                                    if let Err(message) = this.undo.push_files(
                                        job.take_undo(),
                                        true,
                                        archive_origin.clone(),
                                    ) && !this.operation_errors.iter().any(|e| e == message)
                                    {
                                        this.operation_errors.push(message.into());
                                    }
                                    if let Some(generation) = this.cut_in_progress.take()
                                        && snapshot.moved_items > 0
                                    {
                                        this.file_clipboard.finish_cut(generation);
                                    }
                                    for error in &snapshot.errors {
                                        if this.operation_errors.len() < 256 {
                                            this.operation_errors.push(error.clone());
                                        }
                                    }
                                    // Progress, failures and Undo have a single home in the activity strip.
                                    this.operation_job = None;
                                    if this.operation_queue.is_empty()
                                        && (!this.operation_errors.is_empty()
                                            || this.recovery.visible())
                                    {
                                        this.scan_recovery(cx);
                                    }
                                }
                                this.operation_snapshot = Some(snapshot);
                                if finished {
                                    this.start_next_operation(cx);
                                    if !this.quitting {
                                        // Establish the next owner before polling a shared SFTP wire.
                                        if !touched.is_empty() {
                                            this.invalidate_results(&touched);
                                        }
                                        for pane in 0..2 {
                                            let tab = this.panes[pane].tab();
                                            if tab.results.is_none() || tab.dirty {
                                                this.reload(pane, cx);
                                            }
                                        }
                                    }
                                }
                                if changed || finished {
                                    cx.notify();
                                }
                            })
                            .is_err()
                        {
                            job.cancel();
                            break;
                        }
                        if finished {
                            break;
                        }
                    }
                })
                .detach();
            }
            Err(error) => {
                let mut failed = crate::operations::OperationSnapshot::start_error();
                failed
                    .errors
                    .push(crate::tr::workflow::start_failed(&error));
                if let Some(id) = self.transfers.active_id() {
                    self.transfers.saved.finish(id, &failed, self.quitting);
                }
                self.transfers.finish(&failed);
                self.operation_snapshot = Some(failed);
                self.status = Some(crate::tr::workflow::start_failed(&error));
                cx.spawn(async move |entity, cx| {
                    let _ = entity.update(cx, |this, cx| this.start_next_operation(cx));
                })
                .detach();
            }
        }
        cx.notify();
    }

    // A routine success stays in F12. Never dismiss a later job, a recovery
    // path, an error or the undo button on someone else's behalf.
    fn hide_finished_activity(&self, id: u64, cx: &mut Context<Self>) {
        cx.spawn(async move |entity, cx| {
            Timer::after(Duration::from_secs(6)).await;
            let _ = entity.update(cx, |this, cx| {
                if this.operation_job.is_none()
                    && !this.undo.busy()
                    && this.operation_errors.is_empty()
                    && this.transfers.recent.front().is_some_and(|job| {
                        job.summary.id == id
                            && this.operation_snapshot.as_ref() == Some(&job.snapshot)
                    })
                {
                    this.operation_snapshot = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn resolve_conflict(
        &mut self,
        choice: ConflictChoice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(job) = &self.operation_job
            && let Some(conflict) = self
                .operation_snapshot
                .as_ref()
                .and_then(|snapshot| snapshot.conflict.as_ref())
        {
            job.resolve_conflict(conflict.id, choice);
        }
        if let Some(snapshot) = &mut self.operation_snapshot {
            snapshot.conflict = None;
        }
        self.conflict_choice = ConflictChoice::KeepBoth;
        // A conflict from a queued job can temporarily cover another draft.
        if let Some(draft) = &self.operation_draft {
            if draft.kind == OperationKind::Trash {
                self.dialog_focus.focus(window)
            } else {
                self.operation_input.read(cx).focus_handle.focus(window);
            }
        } else {
            self.restore_list_focus(window, cx);
        }
        cx.notify();
    }

    pub fn cancel_operation(&mut self, cx: &mut Context<Self>) {
        if let Some(job) = &self.operation_job {
            job.cancel();
        }
        cx.notify();
    }

    pub fn dismiss_operation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tools.zip.is_some() && !self.has_conflict() {
            self.dismiss_zip(window, cx);
            return;
        }
        if self.has_conflict() {
            self.resolve_conflict(ConflictChoice::Cancel, window, cx);
            return;
        }
        self.operation_draft = None;
        self.transfer_controls = None;
        self.operation_error = None;
        self.focus.focus(window);
        cx.notify();
    }

    pub fn open_viewer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.panes[self.active]
            .tab()
            .current_entry()
            .map(|entry| entry.path.clone())
        else {
            return;
        };
        let range = self.panes[self.active]
            .tab()
            .results
            .as_ref()
            .and_then(|p| p.position(&path))
            .map(|(_, range)| range);
        self.preview_path(path, range, window, cx);
    }

    pub fn preview_path(
        &mut self,
        path: PathBuf,
        range: Option<std::ops::Range<u64>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tab = self.panes[self.active].tab();
        let can_edit = tab.archive.is_none()
            && tab.remote.is_none()
            && self.tools.preview.is_none()
            && !self.tools.panel_open()
            && (self.search.is_some()
                || tab
                    .current_entry()
                    .is_some_and(|e| e.path == path && !e.is_symlink));
        let view = cx.new(|cx| {
            let mut view = match range {
                Some(hit) => FileViewer::open_match(path, hit, cx),
                None => FileViewer::open(path, cx),
            };
            view.can_edit = can_edit;
            view
        });
        self.viewer_subscription = Some(cx.subscribe_in(
            &view,
            window,
            move |this, _, event, window, cx| {
                if matches!(event, ViewerEvent::Edit(..)) && (!can_edit || this.has_conflict()) {
                    return;
                }
                this.viewer = None;
                this.viewer_subscription = None;
                this.tools.preview = None;
                match event {
                    ViewerEvent::Close => this.restore_list_focus(window, cx),
                    ViewerEvent::Edit(path, offset) => {
                        this.edit_at_byte(path.clone(), *offset, window, cx)
                    }
                }
                cx.notify();
            },
        ));
        view.read(cx).focus_handle.focus(window);
        self.viewer = Some(view);
        cx.notify();
    }

    fn terminal_target(&self) -> Result<TerminalTarget, String> {
        let tab = self.panes[self.active].tab();
        match &tab.remote {
            Some(remote) => Ok(TerminalTarget {
                directory: remote.directory.clone(),
                ssh: Some(remote.ssh_host()?),
            }),
            None => Ok(TerminalTarget {
                directory: tab.path.clone(),
                ssh: None,
            }),
        }
    }

    pub(crate) fn hide_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.terminal_return = None;
        self.terminal_visible = false;
        self.terminal_expanded = false;
        self.terminal_resize = None;
        self.focus.focus(window);
        cx.notify();
    }

    pub fn toggle_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.overlay_open() {
            return;
        }
        if self.panes[self.active].tab().results.is_some() {
            if self.terminal_visible {
                self.hide_terminal(window, cx);
            }
            return;
        }
        let target = match self.terminal_target() {
            Ok(target) => target,
            Err(error) => {
                self.status = Some(error);
                cx.notify();
                return;
            }
        };
        let current = self.terminals.get(self.active_terminal);
        if self.terminal_visible
            && (self.terminal_expanded
                || self.terminal_has_focus(window, cx)
                || current.is_some_and(|tab| tab.target.matches(&target)))
        {
            self.hide_terminal(window, cx);
            return;
        }
        // An agent CLI may share the same local target. Never focus it as
        // a fallback for an exited shell or route shell input to it.
        let matches = |tab: &TerminalTab| {
            tab.target.matches(&target) && reusable_shell(tab.launch, tab.view.read(cx).exit)
        };
        if let Some(index) = current
            .filter(|tab| matches(tab))
            .map(|_| self.active_terminal)
            .or_else(|| self.terminals.iter().rposition(matches))
        {
            self.ai_visible = false;
            self.shell_visible = false;
            self.select_terminal(index, window, cx);
        } else {
            self.start_terminal(target, TerminalLaunch::Shell, None, window, cx);
        }
    }

    pub fn open_terminal(
        &mut self,
        launch: TerminalLaunch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.terminal_target() {
            Ok(target) => self.start_terminal(target, launch, None, window, cx),
            Err(error) => {
                self.status = Some(error);
                cx.notify();
            }
        }
    }

    pub(crate) fn reconnect_terminal(
        &mut self,
        id: gpui::EntityId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.overlay_open() || self.commands_open {
            return;
        }
        let Some(tab) = self.terminals.get(self.active_terminal) else {
            return;
        };
        if tab.view.entity_id() == id
            && tab.target.ssh.is_some()
            && tab.view.read(cx).exit.is_some()
        {
            self.start_terminal(
                tab.target.clone(),
                TerminalLaunch::Shell,
                Some(self.active_terminal),
                window,
                cx,
            );
        }
    }

    fn start_terminal(
        &mut self,
        target: TerminalTarget,
        launch: TerminalLaunch,
        replace: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ai_visible = false;
        self.commands_open = false;
        let label = target
            .ssh
            .as_ref()
            .map_or_else(|| launch.label().to_owned(), |host| host.authority.clone());
        match TerminalView::open(&target, launch, cx) {
            Ok(view) => {
                let subscription =
                    cx.subscribe_in(&view, window, |this, emitter, event, window, cx| {
                        match event {
                            TerminalEvent::Error(error) => this.status = Some(error.clone()),
                            TerminalEvent::Exited(exit) if !this.terminal_visible => {
                                let host = this
                                    .terminals
                                    .iter()
                                    .find(|tab| tab.view.entity_id() == emitter.entity_id())
                                    .and_then(|tab| tab.target.ssh.as_ref());
                                this.status = Some(match host {
                                    Some(host) => crate::tr::ssh::Exit {
                                        host: &host.authority,
                                        status: &exit.ssh_status(),
                                    }
                                    .render(),
                                    None => crate::tr::workflow::session_exit_code(
                                        &(exit.code().map_or(
                                            crate::tr::workflow::SIGNAL.get().into(),
                                            |code| code.to_string(),
                                        )),
                                    ),
                                });
                            }
                            TerminalEvent::Exited(_) => {}
                            TerminalEvent::TitleChanged(title) => {
                                if let Some(tab) = this
                                    .terminals
                                    .iter_mut()
                                    .find(|tab| tab.view.entity_id() == emitter.entity_id())
                                {
                                    tab.label = title
                                        .chars()
                                        .filter(|ch| !ch.is_control())
                                        .take(80)
                                        .collect();
                                }
                            }
                            TerminalEvent::CloseRequested => {
                                if let Some(index) = this
                                    .terminals
                                    .iter()
                                    .position(|tab| tab.view.entity_id() == emitter.entity_id())
                                {
                                    this.close_terminal(index, window, cx);
                                }
                            }
                            TerminalEvent::NewRequested => {
                                this.open_terminal(TerminalLaunch::Shell, window, cx)
                            }
                            TerminalEvent::CycleRequested(direction) => {
                                if !this.terminals.is_empty() {
                                    let next = (this.active_terminal as isize + direction)
                                        .rem_euclid(this.terminals.len() as isize)
                                        as usize;
                                    this.select_terminal(next, window, cx);
                                }
                            }
                        }
                        cx.notify();
                    });
                view.read(cx).focus_handle.focus(window);
                let tab = TerminalTab {
                    launch,
                    view,
                    target,
                    label,
                    _subscription: subscription,
                };
                self.active_terminal = if let Some(index) = replace {
                    self.terminals[index] = tab;
                    index
                } else {
                    self.terminals.push(tab);
                    self.terminals.len() - 1
                };
                self.terminal_scroll.scroll_to_item(self.active_terminal);
                self.terminal_visible = true;
                self.shell_visible = false;
                let active = self.active_terminal;
                let id = self.terminals[active].view.entity_id();
                // Only scrolling needs layout. A second focus request could
                // override a pane or prompt the user selected in the meantime.
                cx.on_next_frame(window, move |this, _, cx| {
                    if this.terminal_visible
                        && this.active_terminal == active
                        && this
                            .terminals
                            .get(active)
                            .is_some_and(|tab| tab.view.entity_id() == id)
                    {
                        this.terminal_scroll.scroll_to_item(active);
                        cx.notify();
                    }
                });
            }
            Err(error) => {
                self.status = Some(error.clone());
                self.shell_label = label;
                self.shell_output = error;
                self.shell_visible = true;
            }
        }
        cx.notify();
    }

    pub fn select_terminal(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.terminals.get(index) {
            self.active_terminal = index;
            self.terminal_scroll.scroll_to_item(index);
            self.terminal_visible = true;
            tab.view.read(cx).focus_handle.focus(window);
            cx.notify();
        }
    }

    pub(crate) fn remember_terminal_focus(&mut self, window: &Window, cx: &Context<Self>) {
        if self.terminal_has_focus(window, cx) {
            self.terminal_return = Some(self.terminals[self.active_terminal].view.entity_id());
        }
    }

    pub fn terminal_has_focus(&self, window: &Window, cx: &Context<Self>) -> bool {
        self.terminal_visible
            && self
                .terminals
                .get(self.active_terminal)
                .is_some_and(|tab| tab.view.read(cx).focus_handle.is_focused(window))
    }

    pub fn run_in_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.overlay_open() || !self.panes[self.active].tab().is_folder() {
            return;
        }
        let command = self.shell_input.read(cx).text();
        if command.trim().is_empty() {
            self.open_terminal(TerminalLaunch::Shell, window, cx);
            return;
        }
        let previous_count = self.terminals.len();
        self.open_terminal(TerminalLaunch::Shell, window, cx);
        if self.terminals.len() > previous_count {
            self.terminals[self.active_terminal]
                .view
                .update(cx, |view, cx| view.send_line(&command, cx));
            self.shell_input
                .update(cx, |input, cx| input.set_text("", cx));
        }
    }

    pub fn close_terminal(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index >= self.terminals.len() {
            return;
        }
        let tab = self.terminals.remove(index);
        tab.view.update(cx, |view, cx| view.stop(cx));
        self.active_terminal = self
            .active_terminal
            .saturating_sub(usize::from(index < self.active_terminal))
            .min(self.terminals.len().saturating_sub(1));
        if self.terminals.is_empty() {
            self.terminal_visible = false;
            self.terminal_expanded = false;
            self.terminal_resize = None;
            self.focus.focus(window);
        } else {
            self.select_terminal(self.active_terminal, window, cx);
        }
        cx.notify();
    }

    pub fn remember_session(&mut self, window: &Window) {
        if self.quitting {
            return;
        }
        if let WindowBounds::Windowed(bounds) = window.window_bounds() {
            self.window_state = WindowState {
                x: Some(f32::from(bounds.origin.x)),
                y: Some(f32::from(bounds.origin.y)),
                width: f32::from(bounds.size.width),
                height: f32::from(bounds.size.height),
            };
        }
        // This runs on every redraw, including cursor motion and terminal
        // frames. Only allocate a snapshot when persisted state has changed.
        let unchanged = self.last_session.as_ref().is_some_and(|s| {
            s.panes
                .iter()
                .zip(&self.panes)
                .all(|(saved, pane)| tabs_match(saved, &pane.tabs, pane.active_tab))
                && s.active_pane == self.active
                && s.show_hidden == self.show_hidden
                && s.window == self.window_state
                && s.terminal_height == Some(self.terminal_height)
                && s.places == self.places
        });
        if !unchanged {
            let state = SessionState {
                version: 1,
                places: self.places.clone(),
                panes: std::array::from_fn(|index| {
                    let pane = &self.panes[index];
                    snapshot_tabs(&pane.tabs, pane.active_tab)
                }),
                active_pane: self.active,
                show_hidden: self.show_hidden,
                window: self.window_state.clone(),
                terminal_height: Some(self.terminal_height),
            };
            self.last_session = Some(state.clone());
            if let Err(error) = self.session_writer.store(state) {
                self.status = Some(crate::tr::workflow::session_save_failed(&error));
            }
        }
        if let Some(error) = self.session_writer.last_error() {
            self.status = Some(crate::tr::workflow::session_save_failed(&error));
        }
    }

    pub fn request_quit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.quitting || self.quit_check_pending {
            return;
        }
        if let Some(editor) = &self.editor {
            editor.update(cx, |editor, cx| editor.request_close(true, cx));
            return;
        }
        // Flush the debounce before irreversible shutdown. A second window
        // may have changed the same settings since the last background save.
        self.remember_session(window);
        self.quit_check_pending = true;
        let submitted = self.last_session.clone();
        let writer = Arc::clone(&self.session_writer);
        let flush = cx
            .background_executor()
            .spawn(async move { writer.flush() });
        cx.spawn_in(window, async move |entity, cx| {
            let discard = if let Err(error) = flush.await {
                let Ok(prompt) = entity.update_in(cx, |_, window, cx| {
                    window.prompt(
                        gpui::PromptLevel::Warning,
                        &crate::tr::workflow::session_save_failed(&error),
                        None,
                        &[
                            gpui::PromptButton::cancel(crate::tr::common::CANCEL.get()),
                            gpui::PromptButton::new(crate::tr::agent_fixes::QUIT_UNSAVED.get()),
                        ],
                        cx,
                    )
                }) else {
                    return;
                };
                if !matches!(prompt.await, Ok(1)) {
                    let _ = entity.update(cx, |this, cx| {
                        this.quit_check_pending = false;
                        cx.notify();
                    });
                    return;
                }
                true
            } else {
                false
            };
            let _ = entity.update_in(cx, |this, window, cx| {
                this.quit_check_pending = false;
                if this.quitting {
                    return;
                }
                // Do not discard changes that arrived after this request.
                this.remember_session(window);
                if this.editor.is_some() || this.last_session != submitted {
                    this.request_quit(window, cx);
                    return;
                }
                if discard {
                    this.session_writer.discard_pending();
                }
                this.finish_quit(cx);
            });
        })
        .detach();
    }

    fn finish_quit(&mut self, cx: &mut Context<Self>) {
        self.quitting = true;
        self.live.stop();
        self.undo.cancel();
        self.stop_remote();
        if let Some(diff) = &self.tools.file_diff {
            diff.read(cx).cancel();
        }
        if let Some(compare) = &self.tools.compare {
            compare.read(cx).cancel_sync();
        }
        if let Some(view) = &self.tools.duplicates {
            view.read(cx).cancel();
        }
        if let Some(view) = &self.tools.organizer {
            view.read(cx).cancel();
        }
        self.tools.cancel();
        let ai_clients = self.ai.stop_for_quit();
        self.operation_queue.clear();
        for tab in &self.terminals {
            tab.view.update(cx, |view, cx| view.stop(cx));
        }
        self.cancel_shell(cx);
        let job = self.operation_job.clone();
        if let Some(job) = &job {
            job.cancel();
        }
        self.status = Some(crate::tr::workflow::SHUTTING_DOWN.get().into());
        cx.notify();
        cx.spawn(async move |entity, cx| {
            for client in ai_clients {
                cx.background_executor()
                    .spawn(async move {
                        client.stop();
                    })
                    .await;
            }
            while entity
                .update(cx, |this, cx| {
                    this.tools.busy()
                        || this.recovery.restoring()
                        || this.undo.busy()
                        || this
                            .git_screen
                            .as_ref()
                            .is_some_and(|screen| screen.read(cx).writing())
                        || this.remote.busy()
                        || this.tools.applying(cx)
                        || this.ai.applying()
                        || this.rename.as_ref().is_some_and(|draft| draft.saving)
                })
                .unwrap_or(false)
            {
                Timer::after(Duration::from_millis(20)).await;
            }
            if let Some(job) = job {
                while !job.snapshot().finished {
                    Timer::after(Duration::from_millis(20)).await;
                }
            }
            // Drain the writer before GPUI starts its short shutdown window.
            // Keep the UI responsive even on a busy or slow filesystem.
            if let Ok(flush) = entity.update(cx, |this, cx| this.ai.flush_background(cx)) {
                flush.await;
            }
            let _ = entity.update(cx, |this, cx| {
                if let Err(error) = this.session_writer.flush() {
                    eprintln!("Rove session: {error}");
                }
                cx.quit();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    #[test]
    fn tab_snapshot_tracks_only_persistent_fields_and_native_paths() {
        let native = PathBuf::from(OsString::from_vec(b"/raw/\xff".to_vec()));
        let mut tabs = [Tab::new(1, native.clone()), Tab::new(2, "/tmp".into())];
        let saved = snapshot_tabs(&tabs, 1);
        assert!(tabs_match(&saved, &tabs, 1));
        tabs[0].filter = "visible".into();
        tabs[0].cursor = Some(0);
        tabs[0].selection.insert(native.join("a"));
        assert!(tabs_match(&saved, &tabs, 1));
        assert!(!tabs_match(&saved, &tabs, 0));
        assert!(!tabs_match(&saved, &tabs[..1], 1));
        tabs[0].path = PathBuf::from(native.to_string_lossy().as_ref());
        assert!(!tabs_match(&saved, &tabs, 1));
        tabs[0].path = native;
        tabs[0].descending = true;
        assert!(!tabs_match(&saved, &tabs, 1));
        tabs[0].descending = false;
        for sort in [Sort::Size, Sort::Modified, Sort::Extension] {
            tabs[0].sort = sort;
            assert!(!tabs_match(&saved, &tabs, 1));
            assert!(tabs_match(&snapshot_tabs(&tabs, 1), &tabs, 1));
        }
    }

    #[test]
    fn search_queries_are_session_only_and_regular_tabs_keep_their_slot() {
        let mut results = Tab::new(2, "/first".into());
        results.results = Some(crate::app::results::Results {
            query: crate::search::Query {
                name: "private".into(),
                text: "test".into(),
                case_sensitive: false,
                hidden: false,
            },
            matches: Default::default(),
            partial: true,
            stats: Default::default(),
        });
        let tabs = [
            Tab::new(1, "/first".into()),
            results,
            Tab::new(3, "/last".into()),
        ];
        let saved = snapshot_tabs(&tabs, 2);
        assert_eq!(saved.active_tab, 1);
        assert_eq!(saved.tabs.len(), 2);
        assert_eq!(saved.tabs[1].path, Path::new("/last"));
        assert!(tabs_match(&saved, &tabs, 2));
        let in_results = snapshot_tabs(&tabs, 1);
        assert_eq!(in_results.active_tab, 0);
        assert!(tabs_match(&in_results, &tabs, 1));
        let last = snapshot_tabs(&tabs[1..2], 0);
        assert_eq!(last.tabs.len(), 1);
        assert_eq!(last.tabs[0].path, Path::new("/first"));
    }

    #[test]
    fn bulk_operation_checks_the_mark_count_before_building_the_dialog() {
        let mut tab = Tab::new(1, "/test".into());
        assert!(operation_sources(&tab, OperationKind::Trash).is_err());
        let marks = &mut tab.selection;
        marks.extend(
            (0..=crate::operations::journal::MAX_ACTIONS)
                .map(|i| PathBuf::from(format!("/test/{i}"))),
        );
        assert!(operation_sources(&tab, OperationKind::Move).is_err());
        assert!(
            operation_sources(&tab, OperationKind::CreateDirectory)
                .unwrap()
                .is_empty()
        );
        tab.selection.remove(Path::new("/test/0"));
        let accepted = operation_sources(&tab, OperationKind::Copy).unwrap();
        assert_eq!(accepted.len(), crate::operations::journal::MAX_ACTIONS);
        assert!(accepted.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn terminal_toggle_reuses_only_live_shells() {
        use crate::terminal::TerminalExit;
        assert!(reusable_shell(TerminalLaunch::Shell, None));
        for launch in [TerminalLaunch::Codex, TerminalLaunch::Claude] {
            assert!(!reusable_shell(launch, None));
        }
        for exit in [
            TerminalExit::Code(0),
            TerminalExit::Code(1),
            TerminalExit::Signal,
            TerminalExit::Unavailable,
        ] {
            assert!(!reusable_shell(TerminalLaunch::Shell, Some(exit)));
        }
    }

    #[test]
    fn transfer_defaults_keep_native_names_and_edited_paths_still_resolve() {
        let home = Path::new("/home/test");
        let base = home.join("source");
        for destination in [
            home.join("a\tb"),
            home.join("a\nb"),
            home.join(OsString::from_vec(b"a\xffb".to_vec())),
            home.join("a b"),
            home.join("отчёты"),
            home.to_owned(),
        ] {
            let label = destination_label(&destination, home);
            assert!(!label.contains(['\n', '\t', '\r']));
            assert_eq!(
                resolve_destination(&label, Some(&destination), &base, home),
                destination
            );
            for (edit, expected) in [
                ("~/a b", home.join("a b")),
                ("another", base.join("another")),
                ("/other", PathBuf::from("/other")),
            ] {
                assert_eq!(
                    resolve_destination(edit, Some(&destination), &base, home),
                    expected
                );
            }
        }
        assert_ne!(
            destination_label(&home.join("a\tb"), home),
            destination_label(&home.join("a b"), home)
        );
    }
}
