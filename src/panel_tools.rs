//! Virtual archive paths are relative to the index. They never become a shell
//! cwd, a persisted directory or filesystem operation sources directly.
use crate::{
    app::{Command, Rove},
    archive::{Archive, Extraction},
    bulk::{BulkEvent, BulkRename},
    compare::{CompareEvent, FolderCompare},
    duplicates::{DuplicateEvent, Duplicates},
    operations::OperationKind,
    organize::{OrganizeEvent, Organizer},
};
use gpui::{AppContext as _, ClipboardItem, Context, Entity, ScrollStrategy, Subscription, Window};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

pub(crate) struct ArchiveView {
    pub index: Archive,
    pub directory: PathBuf,
    forward: Vec<PathBuf>,
}

impl ArchiveView {
    pub fn name(&self) -> String {
        self.index
            .path()
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
    }
    pub fn label(&self) -> String {
        format!("{} /{}", self.name(), self.directory.display())
    }
}

#[derive(Default)]
pub(crate) struct PanelTools {
    pub bulk: Option<Entity<BulkRename>>,
    pub duplicates: Option<Entity<Duplicates>>,
    pub organizer: Option<Entity<Organizer>>,
    pub compare: Option<Entity<FolderCompare>>,
    subscription: Option<Subscription>,
    pub preview: Option<Extraction>,
    pub worker: Option<(&'static str, Arc<AtomicBool>)>,
}

impl PanelTools {
    pub fn busy(&self) -> bool {
        self.worker.is_some()
    }
    pub fn cancel(&self) {
        if let Some((_, cancel)) = &self.worker {
            cancel.store(true, Ordering::Release);
        }
    }
    pub fn panel_open(&self) -> bool {
        self.bulk.is_some()
            || self.compare.is_some()
            || self.organizer.is_some()
            || self.duplicates.is_some()
    }

    pub fn applying(&self, cx: &gpui::App) -> bool {
        self.bulk
            .as_ref()
            .is_some_and(|view| view.read(cx).is_applying())
            || self
                .compare
                .as_ref()
                .is_some_and(|view| view.read(cx).is_applying())
            || self
                .organizer
                .as_ref()
                .is_some_and(|view| view.read(cx).is_applying())
            || self
                .duplicates
                .as_ref()
                .is_some_and(|view| view.read(cx).is_applying())
    }

    pub fn clear(&mut self) {
        self.bulk = None;
        self.duplicates = None;
        self.organizer = None;
        self.compare = None;
        self.subscription = None;
    }
}

// Do not expand an empty or directory-only marked set to an entire folder.
// A panel filter limits unmarked input, and panel order defines numbering.
fn organize_entries(tab: &crate::app::Tab) -> Vec<crate::files::FileEntry> {
    tab.visible
        .iter()
        .map(|&i| &tab.entries[i])
        .filter(|entry| {
            !entry.is_dir
                && !entry.is_symlink
                && (tab.selection.is_empty() || tab.selection.contains(&entry.path))
        })
        .cloned()
        .collect()
}

impl Rove {
    fn local_tool_ready(&mut self, allow_results: bool, cx: &mut Context<Self>) -> bool {
        let tab = self.panes[self.active].tab();
        if self.operation_job.is_some()
            || !self.operation_queue.is_empty()
            || self.ai.writing()
            || self.undo.busy()
        {
            self.status = Some(crate::tr::common::FILE_OPERATION_BUSY.get().into());
        } else if tab.remote.is_some()
            || tab.archive.is_some()
            || (tab.directory_id.is_none() && !(allow_results && tab.results.is_some()))
            || tab.dirty
            || tab.loading
            || tab.error.is_some()
        {
            self.status = Some(crate::tr::file_tools::OPEN_FOLDER.get().into());
        } else {
            return true;
        }
        cx.notify();
        false
    }

    pub(crate) fn open_duplicates(
        &mut self,
        hidden: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.local_tool_ready(false, cx) {
            return;
        }
        let root = self.panes[self.active].tab().path.clone();
        let view = cx.new(|cx| Duplicates::new(root, hidden, cx));
        self.tools.subscription =
            Some(
                cx.subscribe_in(&view, window, |this, _, event, w, cx| match event {
                    DuplicateEvent::Changed(batch) => {
                        if let Err(message) = this.undo.push(batch.take(), false) {
                            this.status = Some(message.into());
                        }
                        for i in 0..2 {
                            let tab = this.panes[i].tab();
                            if tab.archive.is_none() && tab.remote.is_none() {
                                this.reload(i, cx);
                            }
                        }
                        cx.notify();
                    }
                    DuplicateEvent::Close => this.close_foreground(w, cx),
                    DuplicateEvent::Preview(path) => this.preview_path(path.clone(), None, w, cx),
                    DuplicateEvent::Reveal(path) => {
                        if let Some(parent) = path.parent() {
                            this.close_foreground(w, cx);
                            if !this.show_hidden
                                && path
                                    .file_name()
                                    .is_some_and(|name| name.as_encoded_bytes().starts_with(b"."))
                            {
                                this.show_hidden = true;
                                this.reload(1 - this.active, cx);
                            }
                            this.navigate_at(
                                this.active,
                                parent.to_owned(),
                                true,
                                Some(path.clone()),
                                cx,
                            );
                        }
                    }
                }),
            );
        self.search = None;
        self.search_subscription = None;
        view.read(cx).focus_handle.focus(window);
        self.tools.duplicates = Some(view);
        cx.notify();
    }

    pub(crate) fn open_organizer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.local_tool_ready(false, cx) {
            return;
        }
        let tab = self.panes[self.active].tab();
        let entries = organize_entries(tab);
        if entries.is_empty() {
            self.status = Some(crate::tr::file_tools::NO_FILES.get().into());
            cx.notify();
            return;
        }
        let root = tab.path.clone();
        let presets = self.places.organize_presets.clone();
        let view = cx.new(|cx| Organizer::new(entries, root, presets, cx));
        self.tools.subscription = Some(cx.subscribe_in(&view, window, |this, _, event, w, cx| {
            match event {
                OrganizeEvent::Presets(presets) => {
                    this.places.organize_presets = presets.clone();
                    this.remember_session(w);
                    return;
                }
                OrganizeEvent::Close => {}
                OrganizeEvent::Applied(changes, undo) => {
                    if let Some(batch) = undo.take() {
                        this.undo.organized(batch);
                    }
                    this.reflect_file_moves(changes, cx);
                    this.status = Some(crate::tr::file_tools::moved(&changes.len()));
                }
            }
            this.tools.clear();
            this.focus.focus(w);
            cx.notify();
        }));
        view.read(cx).focus_prompt(window, cx);
        self.tools.organizer = Some(view);
        cx.notify();
    }

    pub fn open_bulk(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.local_tool_ready(true, cx) {
            return;
        }
        let tab = self.panes[self.active].tab();
        let entries: Vec<_> = if tab.selection.is_empty() {
            tab.current_entry().cloned().into_iter().collect()
        } else {
            tab.visible
                .iter()
                .map(|&i| &tab.entries[i])
                .filter(|entry| tab.selection.contains(&entry.path))
                .cloned()
                .collect()
        };
        if entries.is_empty() {
            self.status = Some(crate::tr::panels::BATCH_RENAME_HINT.get().into());
            return;
        }
        if entries
            .iter()
            .any(|entry| entry.path.parent() != entries[0].path.parent())
        {
            self.status = Some(crate::tr::bulk::MIXED_PARENT_FOLDERS.get().into());
            cx.notify();
            return;
        }
        let presets = self.places.rename_presets.clone();
        let bulk = cx.new(|cx| BulkRename::new(entries, presets, cx));
        self.tools.subscription =
            Some(
                cx.subscribe_in(&bulk, window, |this, _, event, window, cx| {
                    match event {
                        BulkEvent::Close => {
                            this.reload(0, cx);
                            this.reload(1, cx);
                        }
                        BulkEvent::Presets(presets) => {
                            this.places.rename_presets = presets.clone();
                            this.remember_session(window);
                            return;
                        }
                        BulkEvent::Applied(changes, undo) => {
                            if let Some(batch) = undo.take() {
                                this.undo.renamed(batch);
                            }
                            this.reflect_renames(changes, cx);
                            this.status = Some(crate::tr::panels::renamed(&changes.len()));
                        }
                    }
                    this.tools.clear();
                    this.focus.focus(window);
                    cx.notify();
                }),
            );
        bulk.read(cx).focus_prompt(window, cx);
        self.tools.bulk = Some(bulk);
        cx.notify();
    }

    pub fn open_compare(&mut self, sync: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.compare_saved(None, sync, window, cx);
    }
    pub(crate) fn compare_saved(
        &mut self,
        restored: Option<u128>,
        sync: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.operation_job.is_some() {
            self.status = Some(crate::tr::common::FILE_OPERATION_BUSY.get().into());
            return;
        }
        let tabs = [self.panes[0].tab(), self.panes[1].tab()];
        let remote_count = tabs.iter().filter(|tab| tab.remote.is_some()).count();
        if tabs.iter().any(|tab| tab.archive.is_some()) || remote_count > 1 {
            self.status = Some(
                if remote_count == 0 {
                    crate::tr::panels::COMPARE_FOLDERS_REQUIRED.get()
                } else {
                    crate::tr::sync_panel::COMPARE_REQUIRED.get()
                }
                .into(),
            );
            cx.notify();
            return;
        }
        let roots = tabs.map(|tab| {
            tab.remote
                .as_ref()
                .map_or_else(|| tab.path.clone(), |r| r.directory.clone())
        });
        let endpoint = tabs
            .iter()
            .enumerate()
            .find_map(|(index, tab)| tab.remote.as_ref().map(|remote| (index, remote)));
        let compare = if let Some((index, remote)) = endpoint {
            if remote.issue.is_some()
                || remote.listing
                || !remote.client().is_connected()
                || tabs[1 - index].loading
                || tabs[1 - index].directory_id.is_none()
            {
                self.status = Some(crate::tr::sync_panel::WAIT_FOR_CONNECTION.get().into());
                cx.notify();
                return;
            }
            let side = crate::compare::RemoteSide {
                index,
                authority: remote.authority.clone(),
                login: remote.login.clone(),
                client: remote.client(),
            };
            cx.new(|cx| {
                FolderCompare::new_remote(roots, side, self.show_hidden, self.active, sync, cx)
            })
        } else {
            cx.new(|cx| FolderCompare::new_local(roots, self.show_hidden, self.active, sync, cx))
        };
        self.tools.subscription = Some(cx.subscribe_in(
            &compare,
            window,
            move |this, _, event, window, cx| {
                if this.has_conflict() || this.viewer.is_some() {
                    return;
                }
                match event {
                    CompareEvent::QueueRemote {
                        plan,
                        selected,
                        authority,
                        login,
                    } => {
                        this.close_foreground(window, cx);
                        this.enqueue_saved(
                            restored,
                            crate::transfers::Work::Sync {
                                plan: plan.clone(),
                                selected: selected.clone(),
                                authority: authority.clone(),
                                login: login.clone(),
                            },
                            cx,
                        );
                    }
                    CompareEvent::Synced => {
                        this.reload(0, cx);
                        this.reload(1, cx);
                    }
                    CompareEvent::Close => this.close_foreground(window, cx),
                    CompareEvent::Preview(path) => {
                        this.preview_path(path.clone(), None, window, cx)
                    }
                    CompareEvent::Reveal(left, right) => {
                        this.close_foreground(window, cx);
                        let active = this.active;
                        let reveal_hidden = !this.show_hidden
                            && [left, right].iter().any(|path| {
                                path.as_ref()
                                    .and_then(|p| p.file_name())
                                    .is_some_and(|name| name.as_encoded_bytes().starts_with(b"."))
                            });
                        if reveal_hidden {
                            this.show_hidden = true;
                        }
                        for (pane, path) in [left, right].into_iter().enumerate() {
                            if let Some(path) = path
                                && let Some(parent) = path.parent()
                            {
                                this.navigate_at(
                                    pane,
                                    parent.to_owned(),
                                    true,
                                    Some(path.to_owned()),
                                    cx,
                                );
                            } else if reveal_hidden {
                                this.reload(pane, cx);
                            }
                        }
                        this.active = if left.is_none() {
                            1
                        } else if right.is_none() {
                            0
                        } else {
                            active
                        };
                        cx.notify();
                    }
                }
            },
        ));
        compare.read(cx).focus_handle.focus(window);
        self.tools.compare = Some(compare);
        cx.notify();
    }

    pub fn open_archive(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let tab = self.panes[self.active].tab();
        let Some(entry) = tab
            .current_entry()
            .filter(|entry| !entry.is_dir && !entry.is_symlink)
        else {
            self.status = Some(crate::tr::panels::ARCHIVE_FILE_REQUIRED.get().into());
            return;
        };
        self.read_archive(entry.path.clone(), None, window, cx);
    }

    fn read_archive(
        &mut self,
        path: PathBuf,
        directory: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pane = self.active;
        let id = self.panes[pane].tab().id;
        let cancel = Arc::new(AtomicBool::new(false));
        self.tools.worker = Some((crate::tr::panels::READING_ARCHIVE.get(), cancel.clone()));
        self.focus.focus(window);
        let work = cx.background_executor().spawn(async move {
            let result = Archive::open(&path, &cancel);
            (result, cancel.load(Ordering::Acquire))
        });
        cx.spawn_in(window, async move |view, cx| {
            let (result, cancelled) = work.await;
            let _ = view.update_in(cx, |this, _, cx| {
                let stopped = this
                    .tools
                    .worker
                    .take()
                    .is_none_or(|(_, flag)| flag.load(Ordering::Acquire));
                if this.quitting || cancelled || stopped || this.panes[pane].tab().id != id {
                    cx.notify();
                    return;
                }
                match result {
                    Ok(index) => {
                        let tab = this.panes[pane].tab_mut();
                        let mut directory = directory.unwrap_or_default();
                        // A refreshed archive may no longer contain the old folder.
                        if !directory.as_os_str().is_empty()
                            && !index
                                .entries(directory.parent().unwrap_or(Path::new("")), true)
                                .iter()
                                .any(|entry| entry.is_dir && entry.path == directory)
                        {
                            directory.clear();
                        }
                        tab.results = None;
                        tab.archive = Some(ArchiveView {
                            index,
                            directory,
                            forward: Vec::new(),
                        });
                        this.reset_archive_directory(pane, None, cx);
                    }
                    Err(error) => this.status = Some(crate::tr::panels::archive_error(&error)),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn reset_archive_directory(
        &mut self,
        pane: usize,
        reveal: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let state = &mut self.panes[pane];
        state.editing_path = false;
        state.filter_visible = false;
        state
            .filter_input
            .update(cx, |input, cx| input.set_text("", cx));
        let tab = state.tab_mut();
        tab.entries = Default::default();
        tab.counts = Default::default();
        tab.visible.clear();
        tab.clear_selection();
        tab.cursor = None;
        tab.filter.clear();
        tab.scroll.scroll_to_item(0, ScrollStrategy::Top);
        self.status = None;
        self.refresh_archive_rows(pane, reveal, cx);
    }

    pub fn refresh_archive_rows(
        &mut self,
        pane: usize,
        reveal: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let tab = self.panes[pane].tab_mut();
        let Some(view) = &tab.archive else {
            return;
        };
        let entries = view.index.entries(&view.directory, self.show_hidden);
        tab.revision += 1;
        tab.loading = false;
        tab.error = None;
        tab.replace_entries(entries);
        if let Some(target) = reveal
            && let Some(row) = tab
                .visible
                .iter()
                .position(|&i| tab.entries[i].path == target)
        {
            tab.cursor = Some(row);
            tab.scroll.scroll_to_item(row, ScrollStrategy::Center);
        }
        cx.notify();
    }

    fn archive_parent(&mut self, cx: &mut Context<Self>) {
        let pane = self.active;
        let Some(view) = &mut self.panes[pane].tab_mut().archive else {
            return;
        };
        if view.directory.as_os_str().is_empty() {
            self.leave_archive(cx);
        } else {
            let previous = view.directory.clone();
            view.forward.push(previous.clone());
            view.directory.pop();
            self.reset_archive_directory(pane, Some(previous), cx);
        }
    }

    pub fn leave_archive(&mut self, cx: &mut Context<Self>) {
        let pane = self.active;
        let tab = self.panes[pane].tab();
        if let Some(view) = &tab.archive {
            self.navigate_at(
                pane,
                tab.path.clone(),
                false,
                Some(view.index.path().to_owned()),
                cx,
            );
        }
    }

    fn preview_member(
        &mut self,
        index: Archive,
        member: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cancel = Arc::new(AtomicBool::new(false));
        self.tools.worker = Some((
            crate::tr::panels::OPENING_ARCHIVE_FILE.get(),
            cancel.clone(),
        ));
        self.focus.focus(window);
        let label = format!("{}!/{}", index.path().display(), member.display());
        let task = cx
            .background_executor()
            .spawn(async move { index.materialize(&[member], &cancel) });
        cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |this, window, cx| {
                let stopped = this
                    .tools
                    .worker
                    .take()
                    .is_none_or(|(_, flag)| flag.load(Ordering::Acquire));
                if !stopped && !this.quitting {
                    match result {
                        Ok(temp) => {
                            let Some(path) = temp.paths.first().cloned() else {
                                cx.notify();
                                return;
                            };
                            this.tools.preview = Some(temp);
                            this.preview_path(path, None, window, cx);
                            if let Some(viewer) = &this.viewer {
                                viewer.update(cx, |v, cx| {
                                    v.display_path = Some(label);
                                    cx.notify();
                                });
                            }
                        }
                        Err(error) => this.status = Some(crate::tr::panels::preview_error(&error)),
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub fn handle_archive_command(
        &mut self,
        command: Command,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let pane = self.active;
        if matches!(command, Command::Copy | Command::Move)
            && self.panes[1 - pane].tab().archive.is_some()
        {
            self.status = Some(crate::tr::panels::LOCAL_DESTINATION_HINT.get().into());
            return true;
        }
        let tab = self.panes[pane].tab();
        let Some(view) = &tab.archive else {
            return false;
        };
        match command {
            Command::Open | Command::Preview => {
                let Some(entry) = tab.current_entry() else {
                    if matches!(command, Command::Open) {
                        self.archive_parent(cx);
                    }
                    return true;
                };
                if entry.is_dir {
                    let path = entry.path.clone();
                    let view = self.panes[pane].tab_mut().archive.as_mut().unwrap();
                    view.directory = path;
                    view.forward.clear();
                    self.reset_archive_directory(pane, None, cx);
                } else {
                    self.preview_member(view.index.clone(), entry.path.clone(), window, cx);
                }
            }
            Command::Back | Command::Parent => self.archive_parent(cx),
            Command::Forward => {
                let view = self.panes[pane].tab_mut().archive.as_mut().unwrap();
                if let Some(next) = view.forward.pop() {
                    view.directory = next;
                    self.reset_archive_directory(pane, None, cx);
                }
            }
            Command::Refresh => self.read_archive(
                view.index.path().to_owned(),
                Some(view.directory.clone()),
                window,
                cx,
            ),
            Command::Reveal => cx.reveal_path(view.index.path()),
            Command::CopyPath => {
                let member = tab
                    .current_entry()
                    .map_or(&view.directory, |entry| &entry.path);
                cx.write_to_clipboard(ClipboardItem::new_string(format!(
                    "{}!/{}",
                    view.index.path().display(),
                    member.display()
                )));
                self.status = Some(crate::tr::panels::ARCHIVE_PATH_COPIED.get().into());
            }
            Command::Copy => self.begin_operation(OperationKind::Copy, window, cx),
            Command::Compare
            | Command::Sync
            | Command::Connect
            | Command::ToggleHidden
            | Command::FocusFilter
            | Command::NewTab
            | Command::CloseTab
            | Command::SwapPanes
            | Command::FocusPath
            | Command::Terminal => return false,
            _ => self.status = Some(crate::tr::panels::EXTRACT_HINT.get().into()),
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::organize_entries;
    use crate::{app::Tab, files, sftp::tests::Fixture};

    #[test]
    fn organization_honors_marks_filter_and_order_without_collecting_links_or_folders() {
        let f = Fixture::new();
        let root = f.0.join("local");
        for name in ["one.txt", "two.txt", "private.jpg"] {
            std::fs::write(root.join(name), name).unwrap();
        }
        let folder = root.join("folder");
        std::fs::create_dir(&folder).unwrap();
        std::os::unix::fs::symlink(root.join("one.txt"), root.join("link")).unwrap();
        let mut tab = Tab::new(1, root.clone());
        tab.replace_entries(files::read_directory(&root, false).unwrap());
        assert_eq!(organize_entries(&tab).len(), 3);
        tab.selection.insert(folder);
        assert!(organize_entries(&tab).is_empty());
        tab.selection.insert(root.join("two.txt"));
        assert_eq!(organize_entries(&tab)[0].name, "two.txt");
        tab.selection.clear();
        tab.visible
            .retain(|&i| tab.entries[i].name.ends_with(".txt"));
        tab.visible.reverse();
        assert_eq!(
            organize_entries(&tab)
                .iter()
                .map(|item| item.name.as_str())
                .collect::<Vec<_>>(),
            ["two.txt", "one.txt"]
        );
    }
}
