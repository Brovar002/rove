//! File-panel commands. Each overlay owns its own focus and returns to the list
//! that opened it, including previews and edits nested inside a search.
use crate::app::Rove;
use crate::editor::{EditorEvent, FileEditor};
use crate::operations::{self, OperationKind, OperationRequest};
use crate::search::{FileSearch, SearchEvent};
use gpui::{AppContext as _, Context, Window};
use std::path::{Path, PathBuf};

pub(crate) struct QueuedOperation {
    pub options: crate::transfer_options::Options,
    pub expected: Option<operations::volume::Expected>,
    pub request: OperationRequest,
    pub cut: Option<isize>,
}

pub(crate) struct RenameDraft {
    pub source: PathBuf,
    pub identity: (u64, u64),
    pub pane: usize,
    pub error: Option<String>,
    pub saving: bool,
}

impl Rove {
    pub fn copy_selection(&mut self, cut: bool, _window: &Window, cx: &mut Context<Self>) {
        let paths = self.selected_paths();
        let source_ids = if cut {
            match crate::workflow::selected_ids(self.panes[self.active].tab(), &paths) {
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
        #[cfg(target_os = "linux")]
        {
            // GPUI does not expose a raw display handle on its X11 backend.
            if cx.compositor_name() == "Wayland" && self.file_clipboard.wayland.is_none() {
                self.file_clipboard.wayland =
                    crate::platform::clipboard::wayland::Clipboard::new(_window);
            }
            self.queue_clipboard(crate::file_clipboard::Request::Write(paths, source_ids), cx);
        }

        #[cfg(target_os = "macos")]
        {
            self.status = Some(match self.file_clipboard.write(&paths, source_ids) {
                Ok(()) if cut => crate::tr::clipboard::cut_hint(&paths.len()),
                Ok(()) => crate::tr::clipboard::copied_hint(&paths.len()),
                Err(message) => message,
            });
            cx.notify();
        }
    }

    pub fn paste_selection(&mut self, cx: &mut Context<Self>) {
        let tab = self.panes[self.active].tab();
        let destination = tab.path.clone();
        #[cfg(target_os = "linux")]
        {
            // Pin both the folder name and identity before leaving the UI.
            let Some(id) = tab
                .directory_id
                .filter(|_| tab.remote.is_none() && tab.archive.is_none())
            else {
                self.status = Some(crate::tr::operations::DESTINATION_REPLACED.get().into());
                cx.notify();
                return;
            };
            self.queue_clipboard(crate::file_clipboard::Request::Read(destination, id), cx);
        }
        #[cfg(target_os = "macos")]
        match self.file_clipboard.read() {
            Ok(paste) => {
                let expected =
                    self.expected_destination(OperationKind::PasteCopy, &destination, cx);
                self.apply_paste(paste, destination, expected, cx);
            }
            Err(error) => {
                self.status = Some(error);
                cx.notify();
            }
        }
    }

    #[cfg(target_os = "linux")]
    fn queue_clipboard(&mut self, request: crate::file_clipboard::Request, cx: &mut Context<Self>) {
        if self.file_clipboard.enqueue(request) {
            self.process_clipboard(cx);
        }
    }

    #[cfg(target_os = "linux")]
    fn process_clipboard(&mut self, cx: &mut Context<Self>) {
        use crate::file_clipboard::Completion;
        self.pump_clipboard(cx);
        let Some(work) = self.file_clipboard.next_work() else {
            return;
        };
        let task = cx.background_executor().spawn(async move { work() });
        cx.spawn(async move |entity, cx| {
            let result = task.await;
            let _ = entity.update(cx, |this, cx| {
                if this.quitting {
                    return;
                }
                this.pump_clipboard(cx);
                match this.file_clipboard.complete(result) {
                    Completion::Notice(text) => this.status = Some(text),
                    Completion::Transfer(paste, path, id) => {
                        this.apply_paste(
                            paste,
                            path,
                            Some(operations::volume::Expected::Listed(id)),
                            cx,
                        );
                    }
                    Completion::Ignored => {}
                }
                this.process_clipboard(cx);
                cx.notify();
            });
        })
        .detach();
    }

    #[cfg(target_os = "linux")]
    fn pump_clipboard(&mut self, cx: &mut Context<Self>) {
        let board = &mut self.file_clipboard;
        if !board.wayland.as_mut().is_some_and(|wl| wl.pump(cx)) || board.pumping {
            return;
        }
        board.pumping = true;
        cx.spawn(async move |view, cx| {
            loop {
                gpui::Timer::after(std::time::Duration::from_millis(70)).await;
                if !view
                    .update(cx, |this, cx| {
                        let board = &mut this.file_clipboard;
                        board.pumping =
                            !this.quitting && board.wayland.as_mut().is_some_and(|wl| wl.pump(cx));
                        if !board.pumping && board.refresh() {
                            cx.notify();
                        }
                        board.pumping
                    })
                    .unwrap_or(false)
                {
                    break;
                }
            }
        })
        .detach();
    }

    fn apply_paste(
        &mut self,
        paste: crate::file_clipboard::Paste,
        destination: PathBuf,
        expected: Option<operations::volume::Expected>,
        cx: &mut Context<Self>,
    ) {
        let mut sources = paste.paths;
        if self.cut_in_progress == Some(paste.generation)
            || self
                .operation_queue
                .iter()
                .any(|op| op.cut() == Some(paste.generation))
        {
            self.status = Some(crate::tr::clipboard::MOVE_ALREADY_QUEUED.get().into());
            return;
        }
        let cut = paste.cut.is_some();
        if cut {
            sources.retain(|source| source.parent() != Some(&destination));
            if sources.is_empty() {
                self.status = Some(crate::tr::clipboard::SAME_FOLDER.get().into());
                return;
            }
        }
        let kind = if cut {
            OperationKind::Move
        } else {
            OperationKind::PasteCopy
        };
        self.enqueue(
            crate::transfers::Work::Local(QueuedOperation {
                options: Default::default(),
                expected,
                request: OperationRequest {
                    kind,
                    archive: None,
                    source_ids: paste.cut,
                    sources,
                    destination,
                },
                cut: cut.then_some(paste.generation),
            }),
            cx,
        );
    }

    pub fn begin_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let tab = self.panes[self.active].tab_mut();
        tab.focus_rename_target();
        let Some(entry) = tab.current_entry() else {
            self.status = Some(crate::tr::clipboard::SELECTION_REQUIRED.get().into());
            return;
        };
        let Some(identity) = entry.identity else {
            self.status = Some(crate::tr::clipboard::VERIFICATION_FAILED.get().into());
            return;
        };
        let source = entry.path.clone();
        let Some(name) = source
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| !n.contains(['\n', '\r', '\t']))
        else {
            self.status = Some(crate::tr::clipboard::MULTILINE_NAME.get().into());
            return;
        };
        let stem = if entry.is_dir {
            name.len()
        } else {
            source.file_stem().map_or(name.len(), |stem| stem.len())
        };
        self.rename_input.update(cx, |field, cx| {
            field.set_text(name, cx);
            field.select_name(stem, cx);
        });
        self.status = None;
        self.rename = Some(RenameDraft {
            source,
            identity,
            pane: self.active,
            error: None,
            saving: false,
        });
        self.rename_input.read(cx).focus_handle.focus(window);
        cx.notify();
    }

    pub fn dismiss_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.rename.as_ref().is_some_and(|r| r.saving) {
            return;
        }
        self.rename = None;
        self.focus.focus(window);
        cx.notify();
    }

    pub fn rename_selected(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = self.rename.as_mut().filter(|draft| !draft.saving) else {
            return;
        };
        let source = draft.source.clone();
        let identity = draft.identity;
        draft.saving = true;
        draft.error = None;
        let work = cx.background_executor().spawn(async move {
            operations::rename_in_place(&source, &name, identity).map(|target| {
                let journal = operations::journal::Batch::renamed(&source, &target, identity);
                (target, journal)
            })
        });
        cx.spawn_in(window, async move |view, cx| {
            let result = work.await;
            let _ = view.update_in(cx, |this, window, cx| {
                let Some(mut draft) = this.rename.take() else {
                    return;
                };
                match result {
                    Ok((target, journal)) => {
                        this.after_rename(&draft.source, &target, cx);
                        if let Err(message) = this.undo.push(journal, false) {
                            this.status = Some(message.into());
                        }
                        if !this.has_conflict() {
                            this.focus.focus(window);
                        }
                    }
                    Err(error) => {
                        draft.saving = false;
                        draft.error = Some(error.to_string());
                        let tab = this.panes[draft.pane].tab();
                        if !this.has_conflict()
                            && (tab.path == draft.source.parent().unwrap_or(Path::new(""))
                                || (tab.results.is_some()
                                    && tab.current_entry().is_some_and(|e| e.path == draft.source)))
                        {
                            this.rename = Some(draft);
                            this.rename_input.read(cx).focus_handle.focus(window);
                        } else {
                            this.status = draft.error;
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn after_rename(&mut self, source: &Path, target: &Path, cx: &mut Context<Self>) {
        if source == target {
            return;
        }
        let name = target.file_name().unwrap_or_default().to_string_lossy();
        self.reflect_renames(&[(source.to_owned(), target.to_owned())], cx);
        let filter = &self.panes[self.active].tab().filter;
        self.status = Some(
            if (!self.show_hidden && name.starts_with('.'))
                || !name.to_lowercase().contains(&filter.to_lowercase())
            {
                crate::tr::clipboard::filtered_item(&name)
            } else {
                crate::tr::clipboard::new_name(&name)
            },
        );
    }

    /// Organization only moves regular files. Do not remap their former
    /// parent directories or leave an invisible selection in a different folder.
    pub(crate) fn reflect_file_moves(
        &mut self,
        pairs: &[(PathBuf, PathBuf)],
        cx: &mut Context<Self>,
    ) {
        self.invalidate_results(
            &pairs
                .iter()
                .flat_map(|(a, b)| [a.clone(), b.clone()])
                .collect::<Vec<_>>(),
        );
        let moved: std::collections::HashMap<_, _> = pairs
            .iter()
            .map(|(from, to)| (from.as_path(), to.as_path()))
            .collect();
        if moved.keys().any(|from| self.file_clipboard.is_cut(from)) {
            self.file_clipboard.cancel_cut();
        }
        for pane in &mut self.panes {
            for tab in &mut pane.tabs {
                if tab.remote.is_none() && tab.archive.is_none() {
                    tab.selection.retain(|p| !moved.contains_key(p.as_path()));
                }
            }
        }
        for i in 0..2 {
            let tab = self.panes[i].tab();
            if tab.remote.is_some() || tab.archive.is_some() {
                continue;
            }
            let last = tab
                .current_entry()
                .and_then(|item| moved.get(item.path.as_path()))
                .copied();
            let reveal = last
                .and_then(|to| to.strip_prefix(&tab.path).ok())
                .and_then(|relative| relative.components().next())
                .map(|name| tab.path.join(name));
            self.reload_at(i, reveal, cx);
        }
    }

    /// Resolve from original names exactly once. Swaps and cycles never cascade.
    pub fn reflect_renames(&mut self, changes: &[(PathBuf, PathBuf)], cx: &mut Context<Self>) {
        let Some(parent) = changes.first().and_then(|(old, _)| old.parent()) else {
            return;
        };
        self.invalidate_results(
            &changes
                .iter()
                .flat_map(|(a, b)| [a.clone(), b.clone()])
                .collect::<Vec<_>>(),
        );
        let changes: std::collections::HashMap<_, _> = changes
            .iter()
            .map(|(old, new)| (old.as_path(), new.as_path()))
            .collect();
        let remap = |path: &mut PathBuf| {
            let Ok(relative) = path.strip_prefix(parent) else {
                return;
            };
            let mut components = relative.components();
            let Some(name) = components.next() else {
                return;
            };
            if let Some(target) = changes.get(parent.join(name.as_os_str()).as_path()) {
                let rest = components.as_path();
                *path = if rest.as_os_str().is_empty() {
                    target.to_path_buf()
                } else {
                    target.join(rest)
                };
            }
        };
        let mut reveal = [None, None];
        for (i, pane) in self.panes.iter_mut().enumerate() {
            for (j, tab) in pane.tabs.iter_mut().enumerate() {
                let previous = tab.path.clone();
                remap(&mut tab.path);
                tab.remap_history(remap);
                if tab.remote.is_some() || tab.results.is_some() {
                    continue;
                }
                if let Some(view) = &tab.archive {
                    let old = view.index.outer_path();
                    let mut new = old.to_owned();
                    remap(&mut new);
                    if old == new {
                        continue;
                    }
                    tab.archive = None;
                    tab.entries = Default::default();
                    tab.counts = Default::default();
                    tab.visible.clear();
                    tab.cursor = None;
                    tab.clear_selection();
                    tab.filter.clear();
                    if j == pane.active_tab {
                        reveal[i] = Some(new);
                    }
                    continue;
                }
                if previous != tab.path {
                    tab.revision += 1;
                } else if tab.path != parent {
                    // Avoid copying unrelated tabs held by a pending reader.
                    continue;
                }
                // Reflected names can make the next read byte-for-byte equal
                // even though the old filter and column order are now wrong.
                tab.invalidate_order();
                if j == pane.active_tab
                    && let Some(entry) = tab.current_entry()
                    && let Some(target) = changes.get(entry.path.as_path())
                {
                    reveal[i] = Some(target.to_path_buf());
                }
                tab.selection = tab
                    .selection
                    .drain()
                    .map(|mut path| {
                        remap(&mut path);
                        path
                    })
                    .collect();
                for entry in std::sync::Arc::make_mut(&mut tab.entries) {
                    if let Some(target) = changes.get(entry.path.as_path()) {
                        entry.name = target
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into_owned();
                    }
                    remap(&mut entry.path);
                }
            }
        }
        if changes.keys().any(|old| self.file_clipboard.is_cut(old)) {
            self.file_clipboard.cancel_cut();
        }
        for (pane, target) in reveal.into_iter().enumerate() {
            self.reload_at(pane, target, cx);
        }
    }

    pub fn open_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let root = self.panes[self.active].tab().path.clone();
        let search = cx.new(|cx| match &self.panes[self.active].tab().results {
            Some(panel) => FileSearch::for_query(root.clone(), panel.query.clone(), cx),
            None => FileSearch::new(root.clone(), self.show_hidden, cx),
        });
        self.search_subscription =
            Some(
                cx.subscribe_in(&search, window, move |this, _, event, window, cx| {
                    if this.has_conflict() || this.editor.is_some() || this.viewer.is_some() {
                        return;
                    }
                    match event {
                        SearchEvent::Close => this.close_foreground(window, cx),
                        SearchEvent::Panel(snapshot, cursor) => {
                            if let Some(data) = snapshot.take() {
                                this.show_search_results(
                                    root.clone(),
                                    data,
                                    cursor.as_deref(),
                                    window,
                                    cx,
                                );
                            }
                        }
                        SearchEvent::Duplicates(hidden) => {
                            this.open_duplicates(*hidden, window, cx);
                        }
                        SearchEvent::Preview(path, range) => {
                            this.preview_path(path.clone(), range.clone(), window, cx)
                        }
                        SearchEvent::Edit(path, offset) => {
                            this.edit_at_byte(path.clone(), *offset, window, cx)
                        }
                        SearchEvent::Reveal(path) => {
                            if let Some(parent) = path.parent() {
                                this.close_foreground(window, cx);
                                if !this.show_hidden
                                    && path.file_name().is_some_and(|name| {
                                        name.as_encoded_bytes().starts_with(b".")
                                    })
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
                    }
                }),
            );
        search.read(cx).focus_prompt(window, cx);
        self.search = Some(search);
        cx.notify();
    }

    pub fn edit_current(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(entry) = self.panes[self.active]
            .tab()
            .current_entry()
            .filter(|entry| !entry.is_dir)
        {
            let path = entry.path.clone();
            if let Some(offset) = self.panes[self.active].tab().match_offset(&path) {
                self.edit_at_byte(path, offset, window, cx);
            } else {
                let editor = cx.new(|cx| FileEditor::new(path, cx));
                self.show_editor(editor, window, cx);
            }
        } else {
            self.status = Some(crate::tr::clipboard::TEXT_FILE_REQUIRED.get().into());
        }
    }

    pub(crate) fn edit_at_byte(
        &mut self,
        path: PathBuf,
        offset: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let editor = cx.new(|cx| FileEditor::at_byte(path, offset, cx));
        self.show_editor(editor, window, cx);
    }

    pub(crate) fn show_editor(
        &mut self,
        editor: gpui::Entity<FileEditor>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut saved = false;
        self.editor_subscription =
            Some(
                cx.subscribe_in(&editor, window, move |this, editor, event, window, cx| {
                    match event {
                        EditorEvent::Saved => {
                            saved = true;
                            if let Some(update) =
                                editor.update(cx, |file, _| file.take_zip_update())
                            {
                                this.zip_changed(update, cx);
                                return;
                            }
                            if let Some((path, _, _)) = editor.read(cx).saved_document() {
                                this.invalidate_results(&[path]);
                            }
                            this.reload(0, cx);
                            this.reload(1, cx);
                            this.status =
                                Some(editor.read(cx).backup_notice().unwrap_or_else(|| {
                                    crate::tr::clipboard::FILE_SAVED.get().into()
                                }));
                        }
                        EditorEvent::Close | EditorEvent::Quit => {
                            if saved
                                && let Some(search) = &this.search
                                && matches!(event, EditorEvent::Close)
                                && let Some((path, text, bom)) = editor.read(cx).saved_document()
                            {
                                search.update(cx, |search, cx| {
                                    search.refresh_edited(&path, text, bom, cx)
                                });
                            }
                            this.editor = None;
                            this.editor_subscription = None;
                            if matches!(event, EditorEvent::Quit) {
                                this.request_quit(window, cx);
                            } else {
                                this.restore_list_focus(window, cx);
                            }
                        }
                    }
                    cx.notify();
                }),
            );
        editor.read(cx).focus_handle.focus(window);
        self.editor = Some(editor);
        cx.notify();
    }

    pub fn restore_list_focus(&mut self, window: &mut Window, cx: &Context<Self>) {
        // A conflict may be stacked above F12. Consume the return target
        // only after the outer dialog is gone.
        let previous = if self.transfers.open() {
            None
        } else {
            self.terminal_return.take()
        };
        if let Some(focus) = &self.transfers.focus {
            focus.focus(window);
        } else if let Some(settings) = &self.preferences {
            settings.focus.focus(window);
        } else if let Some(git) = &self.git_screen {
            git.read(cx).focus_handle.focus(window);
        } else if let Some(editor) = &self.editor {
            editor.read(cx).focus_handle.focus(window);
        } else if let Some(viewer) = &self.viewer {
            viewer.read(cx).focus_handle.focus(window);
        } else if let Some(view) = &self.tools.duplicates {
            view.read(cx).focus_handle.focus(window);
        } else if let Some(view) = &self.tools.organizer {
            view.read(cx).focus_prompt(window, cx);
        } else if let Some(diff) = &self.tools.file_diff {
            diff.read(cx).focus_handle.focus(window);
        } else if let Some(compare) = &self.tools.compare {
            compare.read(cx).focus_handle.focus(window);
        } else if let Some(bulk) = &self.tools.bulk {
            bulk.read(cx).focus_prompt(window, cx);
        } else if let Some(search) = &self.search {
            search.read(cx).focus_handle.focus(window);
        } else if self.terminal_visible
            && let Some(tab) = self.terminals.get(self.active_terminal)
            && (self.terminal_expanded || previous == Some(tab.view.entity_id()))
        {
            tab.view.read(cx).focus_handle.focus(window);
        } else {
            self.focus.focus(window);
        }
    }

    pub fn close_foreground(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.preferences.is_some() {
            self.close_preferences(window, cx);
            return;
        }
        if self.git_screen.is_some() {
            self.close_git(window, cx);
            return;
        }
        if self.tools.zip.is_some() {
            self.dismiss_zip(window, cx);
            return;
        }
        if self.remote.is_open() {
            self.dismiss_remote(window, cx);
            return;
        }
        if let Some(diff) = &self.tools.file_diff {
            diff.update(cx, |dialog, cx| dialog.request_close(cx));
            return;
        }
        if self.tools.applying(cx) {
            return;
        }
        if let Some(editor) = &self.editor {
            editor.update(cx, |editor, cx| editor.request_close(false, cx));
            return;
        }
        if self.viewer.take().is_some() {
            self.viewer_subscription = None;
            self.tools.preview = None;
        } else if self.tools.busy() {
            self.tools.cancel();
            return;
        } else if self.tools.panel_open() {
            self.tools.clear();
        } else if self.search.take().is_some() {
            self.search_subscription = None;
        } else if self.rename.is_some() {
            self.dismiss_rename(window, cx);
            return;
        }
        self.restore_list_focus(window, cx);
        cx.notify();
    }
}
