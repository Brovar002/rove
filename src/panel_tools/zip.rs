//! ZIP actions use the same two panes and the same confirmation keys as F5.
//! No relative member name is ever handed to a local filesystem command.
use super::{ArchiveView, Rove};
use crate::{
    app::{Command, Tab},
    archive::{
        self, Archive, Password,
        rewrite::Change,
        transaction::{self, Update},
        transfer::Transfer,
    },
    icons::Icon,
    input::{InputEvent, TextInput},
    kit::{Tone, button, glyph, key},
    operations::{SourceIds, volume},
    theme::rgb,
    tr::{self, zip_actions as text},
    workflow::selected_ids,
};
use gpui::{prelude::*, *};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

#[derive(Clone)]
pub(super) enum Read {
    Open(PathBuf),
    Nested(Archive, PathBuf),
    Refresh(Archive),
}
impl Read {
    fn read(&self, key: Option<Arc<Password>>, cancel: &AtomicBool) -> io::Result<Archive> {
        match self {
            Self::Open(path) => Archive::read(path, key, None, cancel),
            Self::Nested(index, member) => index.nested(member, key, cancel),
            Self::Refresh(index) => index.refreshed(key, cancel),
        }
    }
    fn label(&self) -> String {
        match self {
            Self::Open(p) => p.display().to_string(),
            Self::Nested(a, p) => location(a, p),
            Self::Refresh(a) => a.address().display().to_string(),
        }
    }
}

fn location(archive: &Archive, path: &Path) -> String {
    format!(
        "{}!/{}",
        archive
            .path()
            .file_name()
            .unwrap_or_default()
            .to_string_lossy(),
        path.display()
    )
}

enum Action {
    Append {
        sources: Vec<PathBuf>,
        ids: SourceIds,
        moving: bool,
    },
    Members {
        source: Archive,
        paths: Vec<PathBuf>,
        moving: bool,
    },
    Extract {
        paths: Vec<PathBuf>,
        destination: PathBuf,
        id: volume::Id,
    },
    New,
    Rename(PathBuf),
    Delete(Vec<PathBuf>),
}

struct Job {
    index: Archive,
    directory: PathBuf,
    action: Action,
}
impl Job {
    fn title(&self) -> &'static str {
        match self.action {
            Action::Append { moving: true, .. } => text::MOVE_IN.get(),
            Action::Members { moving: true, .. } => text::MOVE.get(),
            Action::Append { .. } | Action::Members { .. } => text::ADD.get(),
            Action::Extract { .. } => text::MOVE_OUT.get(),
            Action::New => text::MKDIR.get(),
            Action::Rename(_) => text::RENAME.get(),
            Action::Delete(_) => text::REMOVE.get(),
        }
    }

    fn selected(&self) -> &[PathBuf] {
        match &self.action {
            Action::Append { sources, .. } => sources,
            Action::Members { paths, .. }
            | Action::Extract { paths, .. }
            | Action::Delete(paths) => paths,
            Action::Rename(path) => std::slice::from_ref(path),
            Action::New => &[],
        }
    }

    fn run(self, input: String, cancel: &AtomicBool) -> io::Result<(Update, Change)> {
        let Self {
            index,
            directory,
            action,
        } = self;
        let mut transfer = None;
        let _hold;
        let change = match action {
            Action::New => Change::Mkdir(directory.join(input)),
            Action::Rename(from) => Change::Rename {
                from,
                to: directory.join(input),
            },
            Action::Delete(list) => Change::Remove(list),
            Action::Append {
                sources,
                ids,
                moving,
            } => {
                for path in &sources {
                    let meta = std::fs::symlink_metadata(path)?;
                    if ids.get(path) != Some(&(meta.dev(), meta.ino())) {
                        return Err(io::Error::other(text::SOURCE_CHANGED.get()));
                    }
                }
                if moving {
                    transfer = Some(Transfer::Import {
                        directory: directory.clone(),
                        sources: sources.clone(),
                        ids,
                    });
                }
                Change::Add { directory, sources }
            }
            Action::Members {
                source,
                paths,
                moving,
            } => {
                if moving {
                    if source.path() != index.path() {
                        return Err(io::Error::other(text::SAME_ZIP.get()));
                    }
                    source.check_current()?;
                    Change::Move { paths, directory }
                } else {
                    _hold = source.materialize(&paths, cancel)?;
                    Change::Add {
                        directory,
                        sources: _hold.paths.clone(),
                    }
                }
            }
            Action::Extract {
                paths,
                destination,
                id,
            } => {
                transfer = Some(Transfer::Export {
                    paths: paths.clone(),
                    destination,
                    id,
                });
                Change::Remove(paths)
            }
        };
        let update = transaction::apply(&index, &change, transfer, cancel)?;
        Ok((update, change))
    }
}

fn valid_name(name: &str) -> bool {
    !matches!(name.trim(), "" | "." | "..")
        && name.len() <= 255
        && !name.contains(['/', ':', '\\'])
        && !name.chars().any(char::is_control)
}
enum Intent {
    Unlock(Read),
    Change(Job),
}

pub(crate) struct ZipDialog {
    intent: Intent,
    input: Option<Entity<TextInput>>,
    _subscription: Option<Subscription>,
    error: Option<String>,
}

#[derive(PartialEq)]
struct Position {
    directory: PathBuf,
    entry: Option<PathBuf>,
}

impl Position {
    fn capture(tab: &Tab) -> Self {
        Self {
            directory: tab.archive.as_ref().unwrap().directory.clone(),
            entry: tab.current_entry().map(|e| e.path.clone()),
        }
    }
}

// Save only the two row anchors, never the listing, file bytes or a second
// copy of a potentially large set of marks. A new user choice wins on Undo.
struct Anchor {
    id: u64,
    before: Position,
    after: Position,
    rename: Option<(PathBuf, PathBuf)>,
}

#[derive(Default)]
pub(crate) struct ZipPositions(Vec<Anchor>);

fn remap(path: &Path, from: &Path, to: &Path) -> PathBuf {
    match path.strip_prefix(from) {
        Ok(tail) if tail.as_os_str().is_empty() => to.to_owned(),
        Ok(tail) => to.join(tail),
        Err(_) => path.to_owned(),
    }
}

impl ArchiveView {
    fn install(
        &mut self,
        archive: &Archive,
        change: Option<&Change>,
        restore: Option<&Position>,
    ) -> bool {
        if let Some(parent) = self.parent.as_mut() {
            parent.install(archive, change, None);
        }
        if self.index.path() != archive.path() {
            return false;
        }
        self.index = archive.clone();
        if let Some(before) = restore {
            self.directory.clone_from(&before.directory);
        } else {
            match change {
                Some(Change::Rename { from, to }) => {
                    self.directory = remap(&self.directory, from, to);
                }
                Some(Change::Move { paths, directory }) => {
                    if let Some(from) = paths.iter().find(|p| self.directory.starts_with(p))
                        && let Some(name) = from.file_name()
                    {
                        self.directory = remap(&self.directory, from, &directory.join(name));
                    }
                }
                _ => {}
            }
        }
        while !self.directory.as_os_str().is_empty() {
            if let Some(dir) = archive.resolve_member(&self.directory)
                && archive.has_directory(dir)
            {
                self.directory = dir.to_owned();
                break;
            }
            self.directory.pop();
        }
        self.forward.clear();
        true
    }
}

fn reveal(change: &Change, active: bool) -> Option<PathBuf> {
    match change {
        Change::Mkdir(path) | Change::Rename { to: path, .. } if active => Some(path.clone()),
        Change::Move { paths, directory }
        | Change::Add {
            sources: paths,
            directory,
        } if !active => Some(directory.join(paths.first()?.file_name()?)),
        _ => None,
    }
}

fn install_rows(
    tab: &mut Tab,
    archive: &Archive,
    hidden: bool,
    change: Option<&Change>,
    target: Option<&Path>,
    undo: Option<&Anchor>,
) -> Option<Anchor> {
    tab.archive.as_ref()?;
    let before = Position::capture(tab);
    let restore = undo.filter(|a| a.after == before).map(|a| &a.before);
    let view = tab.archive.as_mut()?;
    if !view.install(archive, change, restore) {
        return None;
    }
    let directory = view.directory.clone();
    let entries = archive.entries(&directory, hidden);
    let old_row = tab.cursor;
    let rename = match change {
        Some(Change::Rename { from, to }) => Some((
            from.clone(),
            archive.resolve_member(to).unwrap_or(to).to_owned(),
        )),
        None | Some(Change::Edit { .. }) if undo.is_none() => {
            before.entry.as_ref().and_then(|path| {
                let actual = archive.resolve_member(path)?;
                (path != actual).then(|| (path.clone(), actual.to_owned()))
            })
        }
        _ => None,
    };
    let renamed = rename
        .as_ref()
        .map(|(a, b)| (a, b))
        .or_else(|| undo?.rename.as_ref().map(|(a, b)| (b, a)));
    let map = |old: &Path| {
        let path = if let Some((from, to)) = renamed {
            remap(old, from, to)
        } else if before.directory != directory
            && !before.directory.as_os_str().is_empty()
            && (matches!(change, Some(Change::Move { .. })) || restore.is_some())
        {
            remap(old, &before.directory, &directory)
        } else {
            old.to_owned()
        };
        archive
            .resolve_member(&path)
            .filter(|p| p.parent() == Some(directory.as_path()))
            .map(Path::to_owned)
    };
    let previous = before.entry.as_deref().and_then(map);
    let requested = target.and_then(|p| archive.resolve_member(p));
    let marks = tab
        .selection
        .iter()
        .filter_map(|path| map(path))
        .filter(|path| {
            hidden
                || !path
                    .file_name()
                    .is_some_and(|n| n.as_encoded_bytes().starts_with(b"."))
        })
        .collect();
    tab.revision += 1;
    tab.replace_entries(entries);
    tab.selection = marks;
    tab.recount_selected();
    tab.error = None;
    tab.dirty = false;
    tab.loading = false;
    let row = |path: &Path| {
        tab.visible
            .iter()
            .position(|&i| tab.entries[i].path == path)
    };
    tab.cursor = if let Some(position) = restore {
        position
            .entry
            .as_deref()
            .and_then(row)
            .or(position.entry.as_ref().and(tab.cursor))
    } else {
        requested
            .and_then(row)
            .or_else(|| previous.as_deref().and_then(row))
            .or_else(|| {
                old_row
                    .zip(tab.visible.len().checked_sub(1))
                    .map(|(i, last)| i.min(last))
            })
            .or(tab.cursor)
    };
    if tab.cursor != old_row {
        tab.scroll
            .scroll_to_item(tab.cursor.unwrap_or(0), ScrollStrategy::Center);
    }
    Some(Anchor {
        id: tab.id,
        before,
        after: Position::capture(tab),
        rename,
    })
}

impl Rove {
    pub(super) fn read_archive_job(
        &mut self,
        job: Read,
        key: Option<Arc<Password>>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pane = self.active;
        let id = self.panes[pane].tab().id;
        let cancel = Arc::new(AtomicBool::new(false));
        self.tools.worker = Some((tr::panels::READING_ARCHIVE.get(), cancel.clone()));
        self.focus.focus(w);
        let work = cx.background_executor().spawn(async move {
            let result = job.read(key, &cancel);
            (result, job)
        });
        cx.spawn_in(w, async move |view, cx| {
            let (result, job) = work.await;
            let _ = view.update_in(cx, |this, w, cx| {
                let stopped = this
                    .tools
                    .worker
                    .take()
                    .is_none_or(|(_, flag)| flag.load(Ordering::Acquire));
                cx.notify();
                if this.quitting || stopped || this.panes[pane].tab().id != id {
                    return;
                }
                match result {
                    Ok(index) => {
                        let tab = this.panes[pane].tab_mut();
                        if matches!(job, Read::Refresh(_)) && tab.archive.is_some() {
                            // Refresh can load an external replacement at the same path.
                            tab.clear_selection();
                            install_rows(tab, &index, this.show_hidden, None, None, None);
                            this.peek.invalidate();
                            this.status = None;
                            return;
                        }
                        let parent = matches!(job, Read::Nested(..))
                            .then(|| tab.archive.take().map(Box::new))
                            .flatten();
                        tab.results = None;
                        tab.archive = Some(ArchiveView {
                            index,
                            directory: PathBuf::new(),
                            forward: vec![],
                            parent,
                        });
                        this.reset_archive_directory(pane, None, cx);
                    }
                    Err(error) if archive::needs_password(&error) => {
                        let message = error.to_string();
                        this.show_zip(Intent::Unlock(job), w, cx);
                        if message != text::LOCKED.get()
                            && let Some(dialog) = &mut this.tools.zip
                        {
                            dialog.error = Some(message);
                        }
                    }
                    Err(error) => this.status = Some(tr::panels::archive_error(&error)),
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn install_zip(
        &mut self,
        archive: Archive,
        positions: ZipPositions,
        cx: &mut Context<Self>,
    ) {
        self.apply_zip(&archive, None, &positions, cx);
    }

    fn apply_zip(
        &mut self,
        archive: &Archive,
        change: Option<&Change>,
        undo: &ZipPositions,
        cx: &mut Context<Self>,
    ) -> ZipPositions {
        self.invalidate_results(&[archive.path().to_owned()]);
        let mut positions = ZipPositions::default();
        for pane in 0..2 {
            let shown = self.panes[pane].tab().id;
            let target = change.and_then(|change| reveal(change, pane == self.active));
            for tab in &mut self.panes[pane].tabs {
                if tab.archive.is_none() {
                    continue;
                }
                let previous = undo.0.iter().find(|a| a.id == tab.id);
                let focus = target.as_deref().filter(|_| shown == tab.id);
                if let Some(anchor) =
                    install_rows(tab, archive, self.show_hidden, change, focus, previous)
                {
                    positions.0.push(anchor);
                }
            }
        }
        self.peek.invalidate();
        cx.notify();
        positions
    }

    pub(crate) fn zip_changed(&mut self, result: Update, cx: &mut Context<Self>) {
        self.commit_zip(result, None, cx);
    }

    fn commit_zip(&mut self, result: Update, change: Option<&Change>, cx: &mut Context<Self>) {
        let positions = self.apply_zip(&result.archive, change, &ZipPositions::default(), cx);
        self.undo.zip(result.undo, positions);
        for pane in 0..2 {
            if self.panes[pane].tab().is_folder() {
                self.reload(pane, cx);
            }
        }
        self.status = Some(text::DONE.get().into());
        cx.notify();
    }

    fn zip_plan(&self, command: Command) -> Result<Option<Job>, &'static str> {
        let tab = self.panes[self.active].tab();
        let other = self.panes[1 - self.active].tab();
        let empty = tr::common::SELECTION_REQUIRED.get();
        let readonly = text::CANNOT_UPDATE.get();
        let moving = command == Command::Move;
        if matches!(command, Command::Copy | Command::Move)
            && let Some(dest) = &other.archive
        {
            if !dest.writable() {
                return Err(readonly);
            }
            let sources = self.selected_paths();
            if sources.is_empty() {
                return Err(empty);
            }
            let action = if let Some(source) = &tab.archive {
                if moving && (dest.index.path() != source.index.path() || !source.writable()) {
                    return Err(text::SAME_ZIP.get());
                }
                Action::Members {
                    source: source.index.clone(),
                    paths: sources,
                    moving,
                }
            } else if tab.is_folder() {
                let ids = selected_ids(tab, &sources)?;
                Action::Append {
                    ids,
                    sources,
                    moving,
                }
            } else {
                return Err(readonly);
            };
            return Ok(Some(Job {
                index: dest.index.clone(),
                directory: dest.directory.clone(),
                action,
            }));
        }
        let Some(view) = &tab.archive else {
            return Ok(None);
        };
        let action = match command {
            Command::CreateDirectory => Action::New,
            Command::Rename => {
                let mut selected = self.selected_paths();
                if selected.len() != 1 {
                    return Err(text::SELECT_ONE.get());
                }
                Action::Rename(selected.pop().unwrap())
            }
            Command::Trash | Command::Move => {
                let paths = self.selected_paths();
                if paths.is_empty() {
                    return Err(empty);
                }
                if moving {
                    if !other.is_folder() {
                        return Err(tr::panels::LOCAL_DESTINATION_HINT.get());
                    }
                    Action::Extract {
                        paths,
                        destination: other.path.clone(),
                        id: other
                            .directory_id
                            .ok_or_else(|| text::SOURCE_CHANGED.get())?,
                    }
                } else {
                    Action::Delete(paths)
                }
            }
            _ => return Ok(None),
        };
        if !view.writable() {
            return Err(readonly);
        }
        Ok(Some(Job {
            index: view.index.clone(),
            directory: view.directory.clone(),
            action,
        }))
    }

    pub(super) fn zip_action(
        &mut self,
        command: Command,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if command == Command::Edit
            && let Some(view) = &self.panes[self.active].tab().archive
        {
            if !view.writable() {
                self.status = Some(text::CANNOT_UPDATE.get().into());
                return true;
            }
            let tab = self.panes[self.active].tab();
            let Some(entry) = tab
                .current_entry()
                .filter(|e| !e.is_dir && e.size <= crate::editor::MAX_BYTES as u64)
            else {
                self.status = Some(tr::clipboard::TEXT_FILE_REQUIRED.get().into());
                return true;
            };
            let index = view.index.clone();
            let path = entry.path.clone();
            let cancel = Arc::new(AtomicBool::new(false));
            self.tools.worker = Some((tr::panels::OPENING_ARCHIVE_FILE.get(), cancel.clone()));
            let work = cx.background_executor().spawn(async move {
                let result = index.materialize(std::slice::from_ref(&path), &cancel);
                (index, path, result)
            });
            cx.spawn_in(w, async move |view, cx| {
                let (index, path, result) = work.await;
                let _ = view.update_in(cx, |this, w, cx| {
                    let stopped = this
                        .tools
                        .worker
                        .take()
                        .is_none_or(|(_, flag)| flag.load(Ordering::Acquire));
                    cx.notify();
                    if stopped || this.quitting {
                        return;
                    }
                    match result {
                        Ok(temp) => {
                            let editor = cx.new(|cx| {
                                crate::editor::FileEditor::archive(index, path, temp, cx)
                            });
                            this.show_editor(editor, w, cx);
                        }
                        Err(e) => this.status = Some(e.to_string()),
                    }
                });
            })
            .detach();
            return true;
        }
        match self.zip_plan(command) {
            Ok(None) => return false,
            Err(e) => self.status = Some(e.into()),
            Ok(Some(job)) => self.show_zip(Intent::Change(job), w, cx),
        }
        true
    }

    fn show_zip(&mut self, intent: Intent, w: &mut Window, cx: &mut Context<Self>) {
        let mut input = None;
        let mut subscription = None;
        let needs_input = matches!(
            &intent,
            Intent::Unlock(_)
                | Intent::Change(Job {
                    action: Action::Rename(_) | Action::New,
                    ..
                })
        );
        if needs_input {
            let field = cx.new(|cx| {
                if matches!(&intent, Intent::Unlock(_)) {
                    return TextInput::password(text::PASSWORD.get(), cx);
                }
                let mut field = TextInput::new(tr::common::NEW_NAME.get(), cx);
                if let Intent::Change(Job {
                    action: Action::Rename(path),
                    ..
                }) = &intent
                {
                    field.set_text(
                        path.file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into_owned(),
                        cx,
                    );
                    field.select_contents(cx);
                }
                field
            });
            subscription = Some(
                cx.subscribe_in(&field, w, |this, _, event, w, cx| match event {
                    InputEvent::Submitted(_) => this.confirm_zip(w, cx),
                    InputEvent::Cancelled => this.dismiss_zip(w, cx),
                    InputEvent::Changed(_) => {
                        if let Some(current) = &mut this.tools.zip {
                            current.error = None;
                        }
                        cx.notify();
                    }
                }),
            );
            field.read(cx).focus_handle.focus(w);
            input = Some(field);
        } else {
            self.dialog_focus.focus(w);
        }
        self.tools.zip = Some(ZipDialog {
            intent,
            input,
            _subscription: subscription,
            error: None,
        });
        cx.notify();
    }

    pub(crate) fn dismiss_zip(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.tools.zip = None;
        self.focus.focus(w);
        cx.notify();
    }

    pub(crate) fn confirm_zip(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = &mut self.tools.zip else {
            return;
        };
        if self.quitting {
            return;
        }
        let value = dialog
            .input
            .as_ref()
            .map(|field| field.read(cx).text())
            .unwrap_or_default();
        if dialog.input.is_some()
            && !matches!(&dialog.intent, Intent::Unlock(_))
            && !valid_name(&value)
        {
            dialog.error = Some(text::INVALID_NAME.get().into());
            cx.notify();
            return;
        }
        let dialog = self.tools.zip.take().unwrap();
        self.focus.focus(w);
        match dialog.intent {
            Intent::Unlock(read) => match Password::new(value.into_bytes()) {
                Ok(password) => self.read_archive_job(read, Some(Arc::new(password)), w, cx),
                Err(error) => {
                    self.show_zip(Intent::Unlock(read), w, cx);
                    if let Some(current) = &mut self.tools.zip {
                        current.error = Some(error.to_string());
                    }
                }
            },
            Intent::Change(job) => {
                let touches_local = matches!(
                    &job.action,
                    Action::Append { moving: true, .. } | Action::Extract { .. }
                );
                let cancel = Arc::new(AtomicBool::new(false));
                self.tools.worker = Some((text::WORKING.get(), cancel.clone()));
                let task = cx
                    .background_executor()
                    .spawn(async move { job.run(value, &cancel) });
                cx.spawn(async move |view, cx| {
                    let result = task.await;
                    let _ = view.update(cx, |this, cx| {
                        this.tools.worker = None;
                        if touches_local {
                            // Even a partly rolled-back move can affect other search tabs.
                            this.invalidate_results(&[]);
                        }
                        // The swap may have committed just before cancellation.
                        match result {
                            Ok((update, change)) => this.commit_zip(update, Some(&change), cx),
                            Err(e) if e.kind() == io::ErrorKind::Interrupted => {
                                this.status = Some(tr::common::CANCELLED.get().into())
                            }
                            Err(e) => this.status = Some(e.to_string()),
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
        }
        cx.notify();
    }

    pub(crate) fn zip_overlay(&self, d: &ZipDialog, cx: &Context<Self>) -> AnyElement {
        const BLUE: u32 = 0x62b5df;
        const MUTED: u32 = 0x95acba;
        const BORDER: u32 = 0x303f4b;
        let (title, action, path, notice, files, red) = match &d.intent {
            Intent::Unlock(job) => (
                text::UNLOCK.get(),
                tr::panels::OPEN.get(),
                job.label(),
                text::PRIVATE.get(),
                &[][..],
                false,
            ),
            Intent::Change(job) => {
                let loc = location(&job.index, &job.directory);
                let path = match &job.action {
                    Action::Extract { destination, .. } => {
                        format!("{loc}  →  {}", crate::kit::display_path(destination))
                    }
                    Action::Members { source, .. } => format!(
                        "{}  →  {loc}",
                        source
                            .path()
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                    ),
                    _ => loc,
                };
                let notice = match &job.action {
                    Action::Append { moving: true, .. } => text::MOVE_NOTE.get(),
                    Action::Extract { .. } => text::EXPORT_NOTE.get(),
                    _ => text::SAFE.get(),
                };
                let red = matches!(job.action, Action::Delete(_));
                (
                    job.title(),
                    if red {
                        text::REMOVE.get()
                    } else {
                        text::SAVE.get()
                    },
                    path,
                    notice,
                    job.selected(),
                    red,
                )
            }
        };
        let tone = if red { 0xf49e9a } else { BLUE };
        div()
            .id("zip-overlay")
            .absolute()
            .inset_0()
            .occlude()
            .bg(rgba(0x060b12bd))
            .flex()
            .items_center()
            .justify_center()
            .key_context("RoveModal")
            .track_focus(&self.dialog_focus)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .w(px(620.))
                    .max_w_full()
                    .bg(rgb(0x151b21))
                    .border_1()
                    .border_color(rgb(0x476479))
                    .text_color(rgb(0xd6e0e8))
                    .flex()
                    .flex_col()
                    .shadow_lg()
                    .child(
                        div()
                            .flex()
                            .h(px(42.))
                            .px_4()
                            .gap_3()
                            .items_center()
                            .bg(rgb(0x101419))
                            .border_b_1()
                            .border_color(rgb(BORDER))
                            .child(glyph(Icon::Package, tone))
                            .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
                            .child(div().flex_1())
                            .when(!files.is_empty(), |r| {
                                r.child(
                                    div()
                                        .text_size(px(11.))
                                        .text_color(rgb(MUTED))
                                        .child(tr::workflow::selected(&files.len())),
                                )
                            }),
                    )
                    .child(
                        div()
                            .p_4()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                crate::workflow_ui::paths::label("zip-location", path, 72)
                                    .text_color(rgb(BLUE)),
                            )
                            .when(!files.is_empty(), |el| {
                                el.child(
                                    div()
                                        .px_3()
                                        .py_2()
                                        .bg(rgb(0x101419))
                                        .flex()
                                        .flex_col()
                                        .children(files.iter().take(5).enumerate().map(|(i, f)| {
                                            crate::workflow_ui::paths::label(
                                                ("zip-source", i),
                                                crate::workflow_ui::clean(f),
                                                69,
                                            )
                                        }))
                                        .when(files.len() > 5, |r| {
                                            r.child(tr::remote::more(&(files.len() - 5)))
                                        }),
                                )
                            })
                            .when_some(d.input.clone(), |el, input| {
                                el.child(
                                    div()
                                        .bg(rgb(0x101419))
                                        .border_1()
                                        .border_color(rgb(tone))
                                        .p(px(4.))
                                        .child(input),
                                )
                            })
                            .child(
                                div()
                                    .text_color(rgb(MUTED))
                                    .text_size(px(11.))
                                    .whitespace_normal()
                                    .child(notice),
                            )
                            .when_some(d.error.clone(), |el, e| {
                                el.child(
                                    div().text_color(rgb(0xf49e9a)).whitespace_normal().child(e),
                                )
                            }),
                    )
                    .child(
                        div()
                            .px_4()
                            .h(px(49.))
                            .border_t_1()
                            .border_color(rgb(BORDER))
                            .bg(rgb(0x101419))
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().flex_1())
                            .child(
                                button("zip-cancel", Tone::Quiet)
                                    .child(tr::common::CANCEL_BUTTON.get())
                                    .child(key("Esc"))
                                    .on_click(
                                        cx.listener(|this, _, w, cx| this.dismiss_zip(w, cx)),
                                    ),
                            )
                            .child(
                                button("zip-ok", if red { Tone::Danger } else { Tone::Primary })
                                    .child(action)
                                    .child("↵")
                                    .on_click(
                                        cx.listener(|this, _, w, cx| this.confirm_zip(w, cx)),
                                    ),
                            ),
                    ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Anchor, Archive, ArchiveView, AtomicBool, Change, Path, PathBuf, Tab, install_rows, reveal,
        transaction, valid_name,
    };
    use crate::app::Sort;
    use crate::archive::Extraction;

    static GO: AtomicBool = AtomicBool::new(false);

    fn fixture() -> (Extraction, Tab) {
        let t = Extraction::new().unwrap();
        let archive = Archive::zip_fixture(
            &t.root().join("test.zip"),
            &[
                ("folder/entry", b"x"),
                ("a", b"aaa"),
                ("b", b"bb"),
                ("c", b"c"),
                ("мой файл.txt", b"four"),
            ],
        );
        let mut tab = Tab::new(1, t.root().to_owned());
        let rows = archive.entries(Path::new(""), false);
        tab.archive = Some(ArchiveView {
            index: archive,
            directory: PathBuf::new(),
            forward: vec![],
            parent: None,
        });
        tab.replace_entries(rows);
        (t, tab)
    }

    fn focus(tab: &mut Tab, name: &str) {
        let key = crate::platform::fs::normalized_name(name);
        tab.cursor = tab
            .visible
            .iter()
            .position(|&i| crate::platform::fs::normalized_name(&tab.entries[i].name) == key);
        assert!(tab.cursor.is_some());
    }

    fn commit(tab: &mut Tab, change: Change) -> (Anchor, transaction::Undo) {
        let update =
            transaction::apply(&tab.archive.as_ref().unwrap().index, &change, None, &GO).unwrap();
        let target = reveal(&change, true);
        let anchor = install_rows(
            tab,
            &update.archive,
            false,
            Some(&change),
            target.as_deref(),
            None,
        )
        .unwrap();
        (anchor, update.undo)
    }

    fn undo(tab: &mut Tab, (anchor, mut operation): (Anchor, transaction::Undo)) {
        let old = operation.apply(&GO).unwrap();
        install_rows(tab, &old, false, None, None, Some(&anchor)).unwrap();
    }

    #[test]
    fn f4_tracks_the_edited_member_across_sort_changes_and_repeated_unicode_saves() {
        let (_temp, mut tab) = fixture();
        tab.sort = Sort::Size;
        focus(&mut tab, "мой файл.txt");
        tab.mark_row(tab.cursor.unwrap());
        let path = tab.current_entry().unwrap().path.clone();
        let first = commit(
            &mut tab,
            Change::Edit {
                path,
                bytes: vec![0; 7],
            },
        );
        assert_eq!(tab.current_entry().unwrap().size, 7);
        assert_eq!(tab.counts.selected_bytes, 7);
        let path = tab.current_entry().unwrap().path.clone();
        let second = commit(
            &mut tab,
            Change::Edit {
                path,
                bytes: vec![],
            },
        );
        assert_eq!(tab.current_entry().unwrap().size, 0);
        undo(&mut tab, second);
        undo(&mut tab, first);
        assert_eq!(tab.current_entry().unwrap().size, 4);
        assert_eq!(tab.counts.selected_bytes, 4);
    }

    #[test]
    fn mkdir_rename_and_undo_follow_the_name_but_respect_a_new_cursor() {
        let (_temp, mut tab) = fixture();
        focus(&mut tab, "b");
        let created = commit(&mut tab, Change::Mkdir("new".into()));
        assert_eq!(tab.current_entry().unwrap().name, "new");
        undo(&mut tab, created);
        assert_eq!(tab.current_entry().unwrap().name, "b");
        tab.mark_row(tab.cursor.unwrap());
        let renamed = commit(
            &mut tab,
            Change::Rename {
                from: "b".into(),
                to: "z".into(),
            },
        );
        assert_eq!(tab.current_entry().unwrap().name, "z");
        assert!(tab.selection.contains(Path::new("z")));
        focus(&mut tab, "a");
        undo(&mut tab, renamed);
        assert_eq!(tab.current_entry().unwrap().name, "a");
        assert!(tab.selection.contains(Path::new("b")));
    }

    #[test]
    fn removed_or_moved_member_falls_back_to_neighbour_then_undo_returns_to_it() {
        for change in [
            Change::Remove(vec!["b".into()]),
            Change::Move {
                paths: vec!["b".into()],
                directory: "folder".into(),
            },
        ] {
            let (_temp, mut tab) = fixture();
            focus(&mut tab, "a");
            tab.mark_row(tab.cursor.unwrap());
            focus(&mut tab, "b");
            let op = commit(&mut tab, change);
            assert_eq!(tab.current_entry().unwrap().name, "c");
            assert!(tab.selection.contains(Path::new("a")));
            undo(&mut tab, op);
            assert_eq!(tab.current_entry().unwrap().name, "b");
        }
    }

    #[test]
    fn hidden_rename_never_leaves_an_invisible_destructive_mark() {
        let (_temp, mut tab) = fixture();
        focus(&mut tab, "b");
        tab.mark_row(tab.cursor.unwrap());
        let _updated = commit(
            &mut tab,
            Change::Rename {
                from: "b".into(),
                to: ".hidden".into(),
            },
        );
        assert!(tab.selection.is_empty());
        assert_eq!(tab.counts.selected_bytes, 0);
        assert_eq!(tab.current_entry().unwrap().name, "c");
    }

    #[test]
    fn archive_entry_names_are_single_components() {
        for name in [
            "",
            "  ",
            "..",
            ".",
            "../file",
            "a/b",
            r"a\b",
            "a:b",
            "a\nb",
            "a\0b",
            &"ю".repeat(128),
        ] {
            assert!(!valid_name(name));
        }
        for name in ["файл.txt", ".gitignore", "a b", &"ю".repeat(127)] {
            assert!(valid_name(name));
        }
    }
}
