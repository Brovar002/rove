//! ZIP actions use the same two panes and the same confirmation keys as F5.
//! No relative member name is ever handed to a local filesystem command.
use super::{ArchiveView, Rove};
use crate::{
    app::Command,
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

    fn run(self, input: String, cancel: &AtomicBool) -> io::Result<Update> {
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
        transaction::apply(&index, &change, transfer, cancel)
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

impl ArchiveView {
    fn install(&mut self, archive: &Archive) -> bool {
        if let Some(parent) = self.parent.as_mut() {
            parent.install(archive);
        }
        if self.index.path() != archive.path() {
            return false;
        }
        self.index = archive.clone();
        while !self.index.has_directory(&self.directory) && self.directory.pop() {}
        self.forward.clear();
        true
    }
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
                        if matches!(job, Read::Refresh(_))
                            && let Some(view) = &mut tab.archive
                        {
                            view.index = index;
                            if !view.index.has_directory(&view.directory) {
                                view.directory.clear();
                            }
                            view.forward.clear();
                        } else {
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
                        }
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

    pub(crate) fn install_zip(&mut self, archive: Archive, cx: &mut Context<Self>) {
        self.invalidate_results(&[archive.path().to_owned()]);
        for pane in 0..2 {
            for tab in &mut self.panes[pane].tabs {
                if let Some(view) = &mut tab.archive
                    && view.install(&archive)
                {
                    let entries = view.index.entries(&view.directory, self.show_hidden);
                    tab.revision += 1;
                    tab.clear_selection();
                    tab.replace_entries(entries);
                    tab.error = None;
                    tab.dirty = false;
                }
            }
        }
        self.peek.invalidate();
        cx.notify();
    }

    pub(crate) fn zip_changed(&mut self, result: Update, cx: &mut Context<Self>) {
        self.undo.zip(result.undo);
        self.install_zip(result.archive, cx);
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
                            Ok(update) => this.zip_changed(update, cx),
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
    use super::valid_name;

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
