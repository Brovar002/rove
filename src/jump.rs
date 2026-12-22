//! Quick open, saved places and locale chooser share one keyboard-driven palette.
mod engine;
mod view;

use crate::app::{Command, Rove, Sort, Tab};
use crate::i18n::Language;
use crate::input::{InputEvent, TextInput};
use crate::session::{Bookmark, SavedSort, Workspace};
use crate::tr;
use gpui::{
    App, AppContext as _, Context, Entity, KeyBinding, ScrollHandle, Subscription, Window, actions,
};
use std::path::PathBuf;
use std::sync::mpsc::Sender;

actions!(rove_jump, [Prev, Next, Remove, Close, Accept]);
pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("up", Prev, Some("RoveJump")),
        KeyBinding::new("down", Next, Some("RoveJump")),
        KeyBinding::new(crate::keymap::REMOVE, Remove, Some("RoveJump")),
        KeyBinding::new("secondary-w", Close, Some("RoveJump")),
        KeyBinding::new("secondary-enter", Accept, Some("RoveJump")),
    ]);
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Files,
    Places,
    Save,
    Language,
}
#[derive(Clone, PartialEq)]
enum Target {
    Item(PathBuf, bool),
    Bookmark(usize),
    Workspace(usize),
    Toggle,
    Save,
    Language(Language),
}
#[derive(Clone)]
struct Row {
    target: Target,
    name: String,
    detail: String,
    tag: &'static str,
}

pub(crate) struct Launcher {
    mode: Mode,
    input: Entity<TextInput>,
    _subscription: Subscription,
    requests: Option<Sender<String>>,
    query: String,
    root: PathBuf,
    index: usize,
    scroll: ScrollHandle,
    rows: Vec<Row>,
    message: String,
}

impl Rove {
    pub fn close_jump(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.launcher = None;
        self.focus.focus(window);
        cx.notify();
    }
    pub fn open_jump(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) {
        let (mode, label) = match command {
            Command::Jump => (Mode::Files, tr::navigation::QUICK_OPEN_PLACEHOLDER.get()),
            Command::SaveWorkspace => (Mode::Save, tr::navigation::WORKSPACE_PLACEHOLDER.get()),
            Command::Language => (Mode::Language, tr::navigation::SELECT_LANGUAGE.get()),
            _ => (Mode::Places, tr::navigation::FAVORITES_AND_WORKSPACES.get()),
        };
        let root = self.panes[self.active].tab().path.clone();
        let input = cx.new(|cx| TextInput::new(label, cx));
        let subscription =
            cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
                InputEvent::Changed(query) => {
                    if let Some(state) = &mut this.launcher {
                        state.query = query.clone();
                        state.index = 0;
                        state.scroll.scroll_to_item(0);
                        state.message.clear();
                        state.rows.clear();
                        if let Some(requests) = &state.requests {
                            let _ = requests.send(query.clone());
                        } else {
                            this.jump_places();
                        }
                    }
                    cx.notify()
                }
                InputEvent::Cancelled => this.close_jump(window, cx),
                InputEvent::Submitted(_) => this.accept_jump(false, window, cx),
            });
        input.read(cx).focus_handle.focus(window);
        let mut launcher = Launcher {
            mode,
            input: input.clone(),
            _subscription: subscription,
            root: root.clone(),
            query: String::new(),
            rows: vec![],
            index: 0,
            requests: None,
            scroll: ScrollHandle::new(),
            message: String::new(),
        };
        if mode == Mode::Files {
            match engine::start(root, self.show_hidden) {
                Err(e) => launcher.message = e.to_string(),
                Ok((requests, results)) => {
                    launcher.requests = Some(requests);
                    let id = input.entity_id();
                    cx.spawn(async move |view, cx| {
                        while let Ok(result) = results.recv().await {
                            if !view
                                .update(cx, |this, cx| {
                                    let Some(state) = this
                                        .launcher
                                        .as_mut()
                                        .filter(|s| s.input.entity_id() == id)
                                    else {
                                        return false;
                                    };
                                    if state.query != result.query {
                                        return true;
                                    }
                                    let current = state
                                        .rows
                                        .get(state.index)
                                        .filter(|_| state.index != 0)
                                        .map(|row| &row.target);
                                    let rows: Vec<_> = result
                                        .hits
                                        .into_iter()
                                        .map(|(relative, is_dir)| {
                                            let name = relative
                                                .file_name()
                                                .unwrap_or_default()
                                                .to_string_lossy()
                                                .into_owned();
                                            let detail = relative
                                                .parent()
                                                .unwrap_or(&relative)
                                                .to_string_lossy()
                                                .into_owned();
                                            Row {
                                                target: Target::Item(
                                                    state.root.join(relative),
                                                    is_dir,
                                                ),
                                                name,
                                                detail,
                                                tag: if is_dir {
                                                    tr::common::DIRECTORY_SHORT.get()
                                                } else {
                                                    "·"
                                                },
                                            }
                                        })
                                        .collect();
                                    state.index = current
                                        .and_then(|t| rows.iter().position(|r| &r.target == t))
                                        .unwrap_or(0);
                                    state.rows = rows;
                                    state.message = if result.limited {
                                        tr::common::LIMIT_REACHED.get().into()
                                    } else if result.done {
                                        tr::navigation::searched(&result.scanned)
                                    } else {
                                        tr::navigation::scanning(&result.scanned)
                                    };
                                    if result.skipped > 0 {
                                        state
                                            .message
                                            .push_str(&tr::navigation::skipped(&result.skipped));
                                    }
                                    cx.notify();
                                    true
                                })
                                .unwrap_or(false)
                            {
                                break;
                            }
                        }
                    })
                    .detach();
                }
            }
        }
        self.launcher = Some(launcher);
        self.jump_places();
        cx.notify();
    }

    fn jump_places(&mut self) {
        let Some(state) = &mut self.launcher else {
            return;
        };
        let tab = self.panes[self.active].tab();
        let mut rows = Vec::new();
        match state.mode {
            Mode::Files | Mode::Save => return,
            Mode::Language => {
                for lang in [Language::Ru, Language::En] {
                    let name = lang.native_name();
                    rows.push(Row {
                        target: Target::Language(lang),
                        name: name.into(),
                        detail: String::new(),
                        tag: if self.places.language == lang {
                            "✓"
                        } else {
                            " "
                        },
                    });
                }
                state.index = usize::from(self.places.language == Language::En);
            }
            Mode::Places => {
                for (i, w) in self.places.workspaces.iter().enumerate() {
                    let panes = w.panes.each_ref().map(|p| {
                        let t = &p.tabs[p.active_tab];
                        t.path
                            .file_name()
                            .unwrap_or(t.path.as_os_str())
                            .to_string_lossy()
                            .into_owned()
                    });
                    rows.push(Row {
                        target: Target::Workspace(i),
                        name: w.name.clone(),
                        detail: panes.join("  ⇄  "),
                        tag: "⇄",
                    });
                }
                for (i, b) in self.places.favorites.iter().enumerate() {
                    rows.push(Row {
                        target: Target::Bookmark(i),
                        name: b
                            .0
                            .file_name()
                            .unwrap_or(b.0.as_os_str())
                            .to_string_lossy()
                            .into_owned(),
                        detail: crate::files::compact_path(&b.0, Some(&self.home)),
                        tag: "★",
                    });
                }
                if tab.remote.is_none() && tab.archive.is_none() {
                    let starred = self.places.favorites.iter().any(|b| b.0 == tab.path);
                    rows.push(Row {
                        target: Target::Toggle,
                        name: if starred {
                            tr::navigation::UNBOOKMARK_FOLDER.get()
                        } else {
                            tr::navigation::BOOKMARK_FOLDER.get()
                        }
                        .into(),
                        detail: hotkey!(primary, "D").into(),
                        tag: if starred { "−" } else { "+" },
                    });
                    rows.push(Row {
                        target: Target::Save,
                        name: tr::common::SAVE_WORKSPACE.get().into(),
                        detail: hotkey!(shift, "B").into(),
                        tag: "+",
                    });
                }
            }
        }
        let query = state.query.trim().to_lowercase();
        if !query.is_empty() {
            rows.retain(|r| {
                engine::score(&format!("{} {}", r.name, r.detail).to_lowercase(), &query).is_some()
            });
        }
        state.index = state.index.min(rows.len().saturating_sub(1));
        state.rows = rows;
    }
    fn accept_jump(&mut self, reveal: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = &self.launcher else { return };
        if state.mode == Mode::Save {
            let name = state.query.trim().to_owned();
            let issue = if name.is_empty() || name.len() > 256 || name.chars().any(char::is_control)
            {
                Some(tr::navigation::INVALID_WORKSPACE_NAME.get())
            } else if self
                .places
                .workspaces
                .iter()
                .any(|w| w.name.to_lowercase() == name.to_lowercase())
            {
                Some(tr::navigation::WORKSPACE_NAME_TAKEN.get())
            } else if self.panes.iter().any(|pane| pane.tabs.len() > 32) {
                Some(tr::navigation::TAB_LIMIT.get())
            } else if self.places.workspaces.len() >= 32 {
                Some(tr::navigation::WORKSPACE_LIMIT.get())
            } else if self
                .panes
                .iter()
                .flat_map(|p| &p.tabs)
                .any(|t| t.remote.is_some() || t.archive.is_some())
            {
                Some(tr::navigation::LOCAL_TABS_REQUIRED.get())
            } else {
                None
            };
            if let Some(error) = issue {
                self.launcher.as_mut().unwrap().message = error.into();
                cx.notify();
                return;
            }
            self.remember_session(window);
            if let Some(saved) = &self.last_session {
                self.places.workspaces.push(Workspace {
                    name: name.clone(),
                    panes: saved.panes.clone(),
                    active_pane: self.active,
                    show_hidden: self.show_hidden,
                });
                self.status = Some(tr::navigation::workspace_saved(&name));
            }
            self.close_jump(window, cx);
            return;
        }
        let Some(row) = state.rows.get(state.index) else {
            return;
        };
        let target = row.target.clone();
        let pane = self.active;
        if matches!(target, Target::Workspace(_))
            && self
                .panes
                .iter()
                .flat_map(|p| &p.tabs)
                .any(|t| t.remote.is_some())
        {
            self.launcher.as_mut().unwrap().message =
                tr::navigation::DISCONNECT_REQUIRED.get().into();
            cx.notify();
            return;
        }
        self.close_jump(window, cx);
        match target {
            Target::Item(path, true) if !reveal => self.navigate(pane, path, true, cx),
            Target::Item(path, _) => {
                if let Some(dir) = path.parent() {
                    self.navigate_at(pane, dir.to_owned(), true, Some(path), cx)
                }
            }
            Target::Bookmark(i) => {
                self.navigate(pane, self.places.favorites[i].0.clone(), true, cx)
            }
            Target::Workspace(i) => self.restore_workspace(i, cx),
            Target::Toggle => self.star_folder(pane, cx),
            Target::Save => self.open_jump(Command::SaveWorkspace, window, cx),
            Target::Language(lang) => self.change_language(lang, cx),
        }
    }

    fn remove_place(&mut self, cx: &mut Context<Self>) {
        let Some(state) = &mut self.launcher else {
            return;
        };
        let Some(row) = state.rows.get(state.index) else {
            return;
        };
        match row.target {
            Target::Bookmark(i) => {
                self.places.favorites.remove(i);
            }
            Target::Workspace(i) => {
                self.places.workspaces.remove(i);
            }
            _ => return,
        }
        self.jump_places();
        cx.notify();
    }
    pub fn star_folder(&mut self, pane: usize, cx: &mut Context<Self>) {
        let path = &self.panes[pane].tab().path;
        self.status = Some(
            if let Some(index) = self.places.favorites.iter().position(|b| &b.0 == path) {
                self.places.favorites.remove(index);
                tr::navigation::BOOKMARK_REMOVED.get()
            } else if self.places.favorites.len() >= 128 {
                tr::navigation::BOOKMARK_LIMIT.get()
            } else {
                self.places.favorites.push(Bookmark(path.clone()));
                tr::navigation::BOOKMARK_ADDED.get()
            }
            .to_owned(),
        );
        cx.notify();
    }
    fn restore_workspace(&mut self, index: usize, cx: &mut Context<Self>) {
        let workspace = &self.places.workspaces[index];
        self.active = workspace.active_pane;
        self.show_hidden = workspace.show_hidden;
        self.peek = Default::default();
        for (pane, saved) in self.panes.iter_mut().zip(&workspace.panes) {
            pane.tabs = saved
                .tabs
                .iter()
                .map(|item| {
                    let mut tab = Tab::new(self.next_tab_id, item.path.clone());
                    self.next_tab_id += 1;
                    tab.sort = match item.sort {
                        SavedSort::Name => Sort::Name,
                        SavedSort::Extension => Sort::Extension,
                        SavedSort::Modified => Sort::Modified,
                        SavedSort::Size => Sort::Size,
                    };
                    tab.descending = item.descending;
                    tab
                })
                .collect();
            pane.active_tab = saved.active_tab;
            pane.tab_scroll.scroll_to_item(saved.active_tab);
            pane.editing_path = false;
            pane.filter_visible = false;
            pane.filter_input
                .update(cx, |field, cx| field.set_text("", cx));
        }
        self.status = Some(tr::navigation::workspace_restored(&workspace.name));
        self.reload(0, cx);
        self.reload(1, cx);
    }
    pub(crate) fn change_language(&mut self, lang: Language, cx: &mut Context<Self>) {
        self.places.language = lang;
        crate::i18n::set(lang);
        crate::app::update_menus(cx);
        for pane in &self.panes {
            pane.path_input.update(cx, |v, cx| {
                v.set_placeholder(tr::common::FOLDER_PATH.get(), cx)
            });
            pane.filter_input.update(cx, |v, cx| {
                v.set_placeholder(tr::common::FILTER_BY_NAME.get(), cx)
            });
        }
        for (field, placeholder) in [
            (&self.shell_input, tr::common::COMMAND_PLACEHOLDER.get()),
            (
                &self.command_input,
                tr::common::COMMAND_SEARCH_PLACEHOLDER.get(),
            ),
            (&self.operation_input, tr::common::FOLDER_PATH_OR_NAME.get()),
            (&self.rename_input, tr::common::NEW_NAME.get()),
        ] {
            field.update(cx, |v, cx| v.set_placeholder(placeholder, cx));
        }
        self.remote.refresh_language(cx);
        self.ai_panel
            .update(cx, |panel, cx| panel.refresh_language(cx));
        self.status = None;
        self.peek = Default::default();
        cx.notify();
    }
}
