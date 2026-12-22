//! A separate repository view. Every Git read and write runs off the UI
//! thread. The preview and the action always refer to the same snapshot.
mod document;
mod view;

use super::engine::{self, Action as Write, Change, Commit, Conflict, Diff, Side, Snapshot};
use crate::input::{InputEvent, TextInput};
use crate::tr;
use document::{Comparison, Document};
use gpui::{prelude::*, *};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// Reuse Git's line numbers, marker column, colors and clipping for agent
/// proposals. These rows are presentation only, never input to an apply.
pub(crate) struct PatchPreview(Document);
impl PatchPreview {
    pub fn new(text: &str, filename: Option<&str>, max_lines: usize) -> Self {
        let body = filename
            .and_then(|name| text.strip_prefix(name))
            .and_then(|tail| tail.strip_prefix('\n'))
            .filter(|rest| !rest.is_empty())
            .unwrap_or(text);
        let body = body
            .strip_prefix("--- baseline\n+++ working\n")
            .unwrap_or(body);
        Self(Document::bounded_patch(body, max_lines))
    }
    pub fn clipped(&self) -> bool {
        self.0.clipped
    }
    pub fn len(&self) -> usize {
        self.0.rows.len()
    }
    pub fn columns(&self) -> usize {
        self.0.width
    }
    pub fn row(&self, index: usize) -> Div {
        view::line_row(&self.0.rows[index], false).w_full()
    }
    pub fn totals(&self) -> (usize, usize) {
        (self.0.additions, self.0.removals)
    }
}

#[cfg(test)]
mod preview_tests {
    use super::PatchPreview;
    #[test]
    fn proposals_hide_only_the_generated_header_and_keep_prefixed_code() {
        let preview = PatchPreview::new(
            "x.rs\n--- baseline\n+++ working\n@@ -12,2 +12,2 @@\n--- old\n+++ new\n context\n",
            Some("x.rs"),
            10,
        );
        assert_eq!(preview.len(), 4);
        assert_eq!(preview.totals(), (1, 1));
        assert_eq!(preview.0.rows[1].old, Some(12));
        assert_eq!(preview.0.rows[2].new, Some(12));
        assert_eq!(preview.0.rows[3].new, Some(13));
        assert!(!preview.clipped());
        let meta = PatchPreview::new(
            "x.rs\nBinary content\nPermissions 644 → 755\n",
            Some("x.rs"),
            1,
        );
        assert!(meta.clipped());
        assert_eq!(meta.0.rows[0].text, "Binary content");
    }
}

#[derive(Clone, PartialEq, Action)]
#[action(namespace=rove_git,no_json)]
struct GitKey(&'static str);

pub(crate) fn init(cx: &mut App) {
    for key in [
        "escape",
        "cmd-w",
        "cmd-enter",
        "cmd-r",
        "cmd-s",
        "space",
        "left",
        "right",
        "up",
        "down",
        "pageup",
        "pagedown",
        "home",
        "end",
        "enter",
        "1",
        "2",
        "3",
        "4",
        "5",
    ] {
        let context = if matches!(key, "cmd-w" | "cmd-enter") {
            "RoveGit"
        } else {
            "RoveGit && !RoveTextInput"
        };
        cx.bind_keys([KeyBinding::new(
            &crate::keymap::binding(key),
            GitKey(key),
            Some(context),
        )]);
    }
}

#[derive(Clone, Debug)]
pub(crate) enum GitEvent {
    Close,
    Changed,
    Reveal(PathBuf),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Changes,
    Index,
    History,
    Branches,
    Stash,
}
const MODES: [Mode; 5] = [
    Mode::Changes,
    Mode::Index,
    Mode::History,
    Mode::Branches,
    Mode::Stash,
];
impl Mode {
    fn label(self) -> &'static str {
        match self {
            Self::Changes => tr::git::CHANGES.get(),
            Self::Index => tr::git::STAGED.get(),
            Self::History => tr::git::HISTORY.get(),
            Self::Branches => tr::git::BRANCHES.get(),
            Self::Stash => tr::git::STASH.get(),
        }
    }
}

enum Preview {
    Empty,
    Loading,
    Problem(String),
    Diff(Arc<Diff>, Vec<Document>),
    Patch(Document),
    Conflict(Arc<Conflict>, Comparison),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Dialog {
    Commit,
    Switch,
    Save,
    Apply,
    Resolve(Side),
}
impl Dialog {
    fn input(self) -> bool {
        matches!(self, Self::Commit | Self::Save)
    }
}

pub(crate) struct GitScreen {
    pub focus_handle: FocusHandle,
    folder: PathBuf,
    file: Option<PathBuf>,
    repo: Option<Arc<Snapshot>>,
    unstaged: Vec<usize>,
    staged: Vec<usize>,
    mode: Mode,
    cursor: usize,
    commits: Vec<Commit>,
    preview: Preview,
    scope: usize,
    list: UniformListScrollHandle,
    lines: UniformListScrollHandle,
    horizontal: ScrollHandle,
    dialog: Option<Dialog>,
    field: Entity<TextInput>,
    _subscription: Subscription,
    focus_pending: bool,
    message: Option<(String, bool)>,
    writing: bool,
    loading: bool,
    generation: u64,
}
impl EventEmitter<GitEvent> for GitScreen {}
impl Focusable for GitScreen {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl GitScreen {
    pub(crate) fn new(folder: PathBuf, selected: Option<PathBuf>, cx: &mut Context<Self>) -> Self {
        let field = cx.new(|cx| TextInput::new("", cx));
        let subscription = cx.subscribe(&field, |this: &mut Self, _, ev, cx| match ev {
            InputEvent::Cancelled => this.escape(cx),
            InputEvent::Submitted(_) => this.confirm(cx),
            InputEvent::Changed(_) => {
                this.message = None;
                cx.notify();
            }
        });
        let mut this = Self {
            folder,
            file: selected,
            repo: None,
            unstaged: vec![],
            staged: vec![],
            mode: Mode::Changes,
            cursor: 0,
            commits: vec![],
            preview: Preview::Empty,
            scope: 0,
            list: UniformListScrollHandle::new(),
            lines: UniformListScrollHandle::new(),
            horizontal: ScrollHandle::new(),
            dialog: None,
            field,
            _subscription: subscription,
            focus_handle: cx.focus_handle(),
            focus_pending: false,
            message: None,
            writing: false,
            loading: false,
            generation: 0,
        };
        this.reload(true, cx);
        this
    }

    pub(crate) fn writing(&self) -> bool {
        self.writing
    }

    fn reload(&mut self, initial: bool, cx: &mut Context<Self>) {
        if self.writing || self.loading || self.dialog.is_some() {
            return;
        }
        self.generation += 1;
        self.loading = true;
        self.preview = Preview::Empty;
        let folder = self
            .repo
            .as_ref()
            .map_or_else(|| self.folder.clone(), |s| s.root.clone());
        let job = cx
            .background_executor()
            .spawn(async move { engine::snapshot(&folder) });
        cx.spawn(async move |view, cx| {
            let result = job.await;
            let _ = view.update(cx, |this, cx| {
                this.loading = false;
                this.unstaged.clear();
                this.staged.clear();
                this.commits.clear();
                match result {
                    Ok(repo) => {
                        let first = initial || this.repo.is_none();
                        this.file = this
                            .file
                            .take()
                            .filter(|file| file.starts_with(&repo.root) && file != &repo.root);
                        for (i, c) in repo.changes.iter().enumerate() {
                            if c.staged {
                                this.staged.push(i)
                            } else {
                                this.unstaged.push(i)
                            }
                        }
                        this.repo = Some(Arc::new(repo));
                        let mode = if first {
                            if this.file.is_some() && this.file_index(Mode::Changes).is_none() {
                                if this.file_index(Mode::Index).is_some() {
                                    Mode::Index
                                } else {
                                    Mode::History
                                }
                            } else if this.unstaged.is_empty() && !this.staged.is_empty() {
                                Mode::Index
                            } else {
                                Mode::Changes
                            }
                        } else if this.mode == Mode::Changes
                            && this.unstaged.is_empty()
                            && !this.staged.is_empty()
                        {
                            Mode::Index
                        } else if this.mode == Mode::Index && this.staged.is_empty() {
                            Mode::Changes
                        } else {
                            this.mode
                        };
                        this.switch(mode, cx);
                    }
                    Err(error) => {
                        this.repo = None;
                        this.preview = Preview::Problem(error);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn changes(&self, mode: Mode) -> &[usize] {
        match mode {
            Mode::Changes => &self.unstaged,
            Mode::Index => &self.staged,
            _ => &[],
        }
    }
    fn count(&self, mode: Mode) -> usize {
        match mode {
            Mode::History => self.commits.len(),
            Mode::Branches => self.repo.as_ref().map_or(0, |s| s.branches.len()),
            Mode::Stash => self.repo.as_ref().map_or(0, |s| s.stashes.len()),
            _ => self.changes(mode).len(),
        }
    }
    fn change(&self, index: usize) -> Option<&Change> {
        self.repo
            .as_ref()?
            .changes
            .get(*self.changes(self.mode).get(index)?)
    }
    fn file_index(&self, mode: Mode) -> Option<usize> {
        let repo = self.repo.as_ref()?;
        let path = self.file.as_ref()?.strip_prefix(&repo.root).ok()?;
        self.changes(mode)
            .iter()
            .position(|&i| repo.changes[i].path == path)
    }

    fn switch(&mut self, mode: Mode, cx: &mut Context<Self>) {
        if self.loading || self.writing || self.dialog.is_some() {
            return;
        }
        let Some(repo) = self.repo.clone() else {
            return;
        };
        let same = self.mode == mode;
        self.mode = mode;
        self.commits.clear();
        self.generation += 1;
        self.preview = Preview::Empty;
        self.scope = 0;
        self.cursor = match mode {
            Mode::Branches => repo
                .branches
                .iter()
                .position(|s| s == &repo.branch)
                .unwrap_or(0),
            Mode::Changes | Mode::Index => self.file_index(mode).unwrap_or_else(|| {
                if same {
                    self.cursor.min(self.count(mode).saturating_sub(1))
                } else {
                    0
                }
            }),
            _ => 0,
        };
        self.list
            .scroll_to_item(self.cursor, ScrollStrategy::Center);
        if mode == Mode::History {
            let Some(file) = self.file.clone() else {
                cx.notify();
                return;
            };
            let revision = self.generation;
            self.preview = Preview::Loading;
            let job = cx
                .background_executor()
                .spawn(async move { engine::history(&repo, &file) });
            cx.spawn(async move |view, cx| {
                let result = job.await;
                let _ = view.update(cx, |this, cx| {
                    if this.generation != revision {
                        return;
                    }
                    match result {
                        Ok(commits) => {
                            this.commits = commits;
                            this.inspect(false, cx);
                        }
                        Err(e) => {
                            this.preview = Preview::Problem(e);
                            cx.notify();
                        }
                    }
                });
            })
            .detach();
            cx.notify();
            return;
        }
        self.inspect(false, cx);
    }

    fn choose(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.writing
            || self.loading
            || self.dialog.is_some()
            || index >= self.count(self.mode)
            || index == self.cursor
        {
            return;
        }
        self.message = None;
        self.cursor = index;
        self.list.scroll_to_item(index, ScrollStrategy::Center);
        self.inspect(true, cx)
    }
    fn inspect(&mut self, debounce: bool, cx: &mut Context<Self>) {
        self.scope = 0;
        self.reset_scroll();
        self.generation += 1;
        self.preview = Preview::Empty;
        cx.notify();
        let Some(repo) = self.repo.clone() else {
            return;
        };
        if self.count(self.mode) == 0 || self.mode == Mode::Branches {
            return;
        }
        if let Some(change) = self.change(self.cursor) {
            self.file = Some(repo.root.join(&change.path));
        }
        let mode = self.mode;
        let ix = self.cursor;
        let commit = self.commits.get(ix).cloned();
        let change = self.change(ix).cloned();
        self.preview = Preview::Loading;
        let revision = self.generation;
        cx.spawn(async move |view, cx| {
            if debounce {
                Timer::after(Duration::from_millis(65)).await;
                if !view
                    .update(cx, |this, _| this.generation == revision)
                    .unwrap_or(false)
                {
                    return;
                }
            }
            let result = cx
                .background_executor()
                .spawn(async move {
                    match mode {
                        Mode::History => engine::show(&repo, &commit.unwrap())
                            .map(|text| Preview::Patch(Document::patch(&text))),
                        Mode::Stash => engine::stash_diff(&repo, &repo.stashes[ix])
                            .map(|text| Preview::Patch(Document::patch(&text))),
                        Mode::Branches => unreachable!(),
                        Mode::Changes | Mode::Index => {
                            let row = change.unwrap();
                            if row.conflict {
                                engine::conflict(&repo, &row).map(|data| {
                                    let view = Comparison::new(&data);
                                    Preview::Conflict(Arc::new(data), view)
                                })
                            } else {
                                engine::diff(&repo, &row).map(|data| {
                                    let docs = std::iter::once(Document::patch(&data.text))
                                        .chain(data.hunks.iter().map(|h| Document::patch(&h.text)))
                                        .collect();
                                    Preview::Diff(Arc::new(data), docs)
                                })
                            }
                        }
                    }
                })
                .await;
            let _ = view.update(cx, |this, cx| {
                if this.generation != revision {
                    return;
                }
                this.preview = result.unwrap_or_else(Preview::Problem);
                cx.notify();
            });
        })
        .detach();
    }

    fn reset_scroll(&mut self) {
        self.lines = UniformListScrollHandle::new();
        self.horizontal = ScrollHandle::new();
    }
    fn set_scope(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.writing || self.loading || self.dialog.is_some() {
            return;
        }
        self.scope = match &self.preview {
            Preview::Diff(data, _) if data.hunks.len() > 1 => index.min(data.hunks.len()),
            Preview::Conflict(..) => index.min(2),
            _ => return,
        };
        self.reset_scroll();
        cx.notify();
    }

    fn can_commit(&self) -> bool {
        self.repo.as_ref().is_some_and(|s| {
            (s.merging || !self.staged.is_empty()) && !s.changes.iter().any(|c| c.conflict)
        })
    }
    fn can_stash(&self) -> bool {
        self.repo.as_ref().is_some_and(|s| {
            !s.merging && !s.changes.is_empty() && !s.changes.iter().any(|c| c.conflict)
        })
    }
    fn offer(&mut self, dialog: Dialog, cx: &mut Context<Self>) {
        if self.dialog.is_some() || self.writing || self.loading {
            return;
        }
        let Some(s) = self.repo.as_ref() else { return };
        self.message = None;
        let warning = match dialog {
            Dialog::Commit if s.changes.iter().any(|c| c.conflict) => {
                Some(tr::git::COMMIT_CONFLICT.get())
            }
            Dialog::Commit if !self.can_commit() => Some(tr::git::NO_STAGED_CHANGES.get()),
            Dialog::Save if !self.can_stash() => Some(tr::git::NOTHING_TO_STASH.get()),
            Dialog::Switch if s.branches.get(self.cursor).is_none_or(|b| b == &s.branch) => {
                Some(tr::git::BRANCH_ALREADY_ACTIVE.get())
            }
            Dialog::Apply | Dialog::Switch if !s.changes.is_empty() => {
                Some(tr::git::UNCOMMITTED_CHANGES.get())
            }
            Dialog::Apply if !matches!(self.preview, Preview::Patch(_)) => return,
            Dialog::Resolve(_) if !matches!(self.preview, Preview::Conflict(..)) => return,
            _ => None,
        };
        if let Some(warning) = warning {
            self.message = Some((warning.into(), true));
        } else {
            self.dialog = Some(dialog);
            self.focus_pending = true;
            if dialog.input() {
                self.field.update(cx, |field, cx| {
                    field.set_text("", cx);
                    field.set_placeholder(
                        if dialog == Dialog::Commit {
                            tr::git::COMMIT_MESSAGE.get()
                        } else {
                            tr::git::STASH_MESSAGE.get()
                        },
                        cx,
                    );
                });
            }
        }
        cx.notify();
    }

    fn confirm(&mut self, cx: &mut Context<Self>) {
        if self.writing || self.loading {
            return;
        }
        let Some(s) = self.repo.as_ref() else { return };
        let Some(dialog) = self.dialog else { return };
        let action = match dialog {
            Dialog::Apply => Write::ApplyStash(s.stashes[self.cursor].clone()),
            Dialog::Switch => Write::Switch(s.branches[self.cursor].clone()),
            Dialog::Resolve(side) => {
                let Preview::Conflict(data, _) = &self.preview else {
                    return;
                };
                let Some(change) = self.change(self.cursor) else {
                    return;
                };
                Write::Resolve(change.clone(), (**data).clone(), side)
            }
            Dialog::Commit | Dialog::Save => {
                let text = self.field.read(cx).text().trim().to_owned();
                if text.is_empty() {
                    self.message = Some((tr::git::MESSAGE_REQUIRED.get().into(), true));
                    cx.notify();
                    return;
                }
                if dialog == Dialog::Commit {
                    Write::Commit(text)
                } else {
                    Write::SaveStash(text)
                }
            }
        };
        self.dialog = None;
        self.focus_pending = true;
        self.write(action, cx);
    }

    fn write(&mut self, action: Write, cx: &mut Context<Self>) {
        if self.writing || self.loading || self.dialog.is_some() {
            return;
        }
        let Some(repo) = self.repo.clone() else {
            return;
        };
        self.writing = true;
        self.message = None;
        self.generation += 1;
        let job = cx
            .background_executor()
            .spawn(async move { engine::mutate(&repo, action) });
        cx.spawn(async move |view, cx| {
            let result = job.await;
            let _ = view.update(cx, |this, cx| {
                this.writing = false;
                this.message = Some(match result {
                    Ok(m) => (m, false),
                    Err(e) => (e, true),
                });
                cx.emit(GitEvent::Changed);
                this.reload(false, cx);
            });
        })
        .detach();
        cx.notify();
    }

    fn stage(&mut self, cx: &mut Context<Self>) {
        let Some(c) = self.change(self.cursor) else {
            return;
        };
        let Preview::Diff(data, _) = &self.preview else {
            return;
        };
        self.write(
            Write::Toggle(c.clone(), (**data).clone(), self.scope.checked_sub(1)),
            cx,
        );
    }
    fn activate(&mut self, cx: &mut Context<Self>) {
        match self.mode {
            Mode::Changes | Mode::Index if matches!(self.preview, Preview::Conflict(..)) => {
                self.offer(Dialog::Resolve(side_at(self.scope)), cx);
            }
            Mode::Changes | Mode::Index | Mode::History => {
                if let Some(path) = &self.file {
                    cx.emit(GitEvent::Reveal(path.clone()));
                }
            }
            Mode::Branches => self.offer(Dialog::Switch, cx),
            Mode::Stash => self.offer(Dialog::Apply, cx),
        }
    }
    fn escape(&mut self, cx: &mut Context<Self>) {
        if self.writing {
            return;
        }
        if self.dialog.take().is_some() {
            self.message = None;
            self.focus_pending = true;
            cx.notify();
        } else {
            cx.emit(GitEvent::Close);
        }
    }
    fn key(&mut self, key: &str, cx: &mut Context<Self>) {
        if self.writing {
            return;
        }
        match key {
            "cmd-w" | "escape" => self.escape(cx),
            "cmd-enter" | "enter" if self.dialog.is_some() => self.confirm(cx),
            _ if self.dialog.is_some() || self.loading => {}
            "cmd-r" => {
                self.message = None;
                self.reload(false, cx);
            }
            "cmd-enter" => self.offer(Dialog::Commit, cx),
            "cmd-s" => self.offer(Dialog::Save, cx),
            "enter" => self.activate(cx),
            "space" => self.stage(cx),
            "left" => self.set_scope(self.scope.saturating_sub(1), cx),
            "right" => self.set_scope(self.scope + 1, cx),
            "up" => self.choose(self.cursor.saturating_sub(1), cx),
            "down" => self.choose(self.cursor + 1, cx),
            "home" => self.choose(0, cx),
            "end" => self.choose(self.count(self.mode).saturating_sub(1), cx),
            "pageup" | "pagedown" => {
                let scroll = &self.lines.0.borrow().base_handle;
                let mut offset = scroll.offset();
                offset.y += px(if key == "pageup" { 300. } else { -300. });
                scroll.set_offset(offset);
                cx.notify();
            }
            k => {
                if let Some(&m) = k
                    .parse::<usize>()
                    .ok()
                    .and_then(|n| MODES.get(n.checked_sub(1)?))
                {
                    self.message = None;
                    self.switch(m, cx);
                }
            }
        }
    }
}
fn side_at(index: usize) -> Side {
    match index {
        0 => Side::Ours,
        1 => Side::Theirs,
        _ => Side::Manual,
    }
}
