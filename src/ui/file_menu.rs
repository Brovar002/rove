//! File actions share the commands and the confirmation dialogs of the panes.
//! Opening a menu never changes the marked set, even on an unmarked row.
mod actions;
#[cfg(test)]
mod tests;

use super::*;
use crate::{
    kit::Tip,
    shortcuts::Shortcuts,
    tr::{common, file_menu as words, panels},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Hit {
    Row(usize),
    Parent,
    Background,
    Keyboard,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Scope {
    Item,
    Marked,
    Directory,
    Parent,
}

fn scope(tab: &Tab, hit: Hit) -> Scope {
    let entry = tab.current_entry();
    let marked = entry.is_some_and(|e| tab.selection.contains(&e.path));
    target_scope(hit, entry.is_some(), marked, tab.selection.len())
}

fn target_scope(hit: Hit, has_item: bool, marked: bool, count: usize) -> Scope {
    match hit {
        Hit::Parent => Scope::Parent,
        Hit::Background => Scope::Directory,
        Hit::Keyboard if count > 0 && (!marked || count > 1) => Scope::Marked,
        _ if !has_item => Scope::Directory,
        _ if marked && count > 1 => Scope::Marked,
        _ => Scope::Item,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Location {
    Local,
    Archive,
    Remote,
}

impl Location {
    fn of(tab: &Tab) -> Self {
        if tab.remote.is_some() {
            Self::Remote
        } else if tab.archive.is_some() {
            Self::Archive
        } else {
            Self::Local
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Choice {
    Run(Command),
    OpenTab,
    OpenOther,
    FolderPath,
    RevealFolder,
    ClearMarks,
}

impl From<Command> for Choice {
    fn from(cmd: Command) -> Self {
        Self::Run(cmd)
    }
}

struct Row {
    choice: Choice,
    label: &'static str,
    hint: &'static str,
    icon: Icon,
    group: u8,
}

#[derive(Clone, Copy)]
struct Options {
    scope: Scope,
    here: Location,
    there: Location,
    directory: bool,
    archive: bool,
    symlink: bool,
    size: u64,
    hidden: bool,
    peek: bool,
    can_mark: bool,
    parent: Option<&'static str>,
    available: bool,
    writable_target: bool,
}

// Save only the target row and the list generation. Do not copy all marked
// paths or do disk I/O just to open a menu on a large directory.
pub(crate) struct FileMenu {
    focus: FocusHandle,
    pane: usize,
    tab: u64,
    revision: u64,
    target: Option<files::FileEntry>,
    other_tab: (u64, u64),
    marks: usize,
    scope: Scope,
    position: Point<Pixels>,
    title: String,
    rows: Vec<Row>,
    index: Option<usize>,
}

impl FileMenu {
    fn valid(&self, this: &Rove) -> bool {
        let tab = this.panes[self.pane].tab();
        self.pane == this.active
            && self.tab == tab.id
            && tab.revision == self.revision
            && self.target.as_ref() == tab.current_entry()
            && self.marks == tab.selection.len()
            && !tab.dirty
            && !this.has_conflict()
    }

    fn step(&mut self, delta: isize) {
        let count = self.rows.len();
        self.index = Some(match self.index {
            None if delta < 0 => count - 1,
            None => 0,
            Some(i) => (i as isize + delta).rem_euclid(count as isize) as usize,
        });
    }
}

fn position_for(tab: &Tab, pane: usize, window: &Window, row_height: f32) -> Point<Pixels> {
    let scroll = tab.scroll.0.borrow();
    let handle = &scroll.base_handle;
    let bounds = handle.bounds();
    if bounds.size.height <= px(0.) {
        return point(
            window.viewport_size().width * (pane as f32 * 0.5) + px(42.),
            px(140.),
        );
    }
    let y = tab.cursor.map_or(bounds.top(), |row| {
        bounds.top() + handle.offset().y + px(row as f32 * row_height + row_height)
    });
    point(
        bounds.left() + px(40.),
        y.clamp(bounds.top(), bounds.bottom()),
    )
}

impl Rove {
    pub(super) fn with_file_menu(
        &self,
        el: Stateful<Div>,
        pane: usize,
        hit: Hit,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        el.on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, event: &MouseDownEvent, w, cx| {
                cx.stop_propagation();
                this.show_file_menu(pane, hit, Some(event.position), w, cx);
            }),
        )
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, event: &MouseDownEvent, w, cx| {
                if cfg!(target_os = "macos") && event.modifiers.control {
                    cx.stop_propagation();
                    w.prevent_default();
                    this.show_file_menu(pane, hit, Some(event.position), w, cx);
                }
            }),
        )
    }

    pub(super) fn show_file_menu(
        &mut self,
        pane: usize,
        hit: Hit,
        point: Option<Point<Pixels>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.overlay_open() || self.commands_open || self.remote.busy() {
            return;
        }
        let tab = self.panes[pane].tab();
        if tab.loading || tab.dirty || tab.remote.as_ref().is_some_and(|r| r.listing) {
            return;
        }
        if let Hit::Row(index) = hit
            && index >= tab.visible.len()
        {
            return;
        }
        self.activate(pane, window, cx);
        let tab = self.panes[pane].tab_mut();
        match hit {
            Hit::Row(i) => tab.cursor = Some(i),
            Hit::Parent => tab.cursor = None,
            _ => {}
        }
        let tab = self.panes[pane].tab();
        let other = self.panes[1 - pane].tab();
        let scope = scope(tab, hit);
        let entry = tab.current_entry();
        let title = match scope {
            Scope::Marked => crate::tr::workflow::selected(&tab.selection.len()),
            Scope::Item => {
                let item = entry.unwrap();
                if item.name.chars().any(char::is_control) || item.path.to_str().is_none() {
                    format!("{:?}", item.path.file_name().unwrap_or_default())
                } else {
                    item.name.clone()
                }
            }
            _ => tab.title(),
        };
        let rows = Options {
            scope,
            here: Location::of(tab),
            there: Location::of(other),
            directory: entry.is_some_and(|e| e.is_dir),
            archive: entry
                .is_some_and(|e| !e.is_dir && !e.is_symlink && crate::archive::supports(&e.path)),
            symlink: scope == Scope::Item && entry.is_some_and(|e| e.is_symlink),
            size: entry.map_or(0, |e| e.size),
            hidden: self.show_hidden,
            peek: self.peek.on,
            can_mark: !tab.selection.is_empty(),
            parent: if tab
                .archive
                .as_ref()
                .is_some_and(|v| v.directory.as_os_str().is_empty())
            {
                Some(words::LEAVE_ARCHIVE.get())
            } else if let Some(remote) = &tab.remote {
                remote
                    .directory
                    .parent()
                    .map(|_| panels::PARENT_FOLDER.get())
            } else {
                (tab.archive.is_some() || tab.path.parent().is_some())
                    .then(|| panels::PARENT_FOLDER.get())
            },
            available: tab.error.is_none(),
            writable_target: !other.loading
                && other.error.is_none()
                && !other
                    .remote
                    .as_ref()
                    .is_some_and(|r| r.listing || r.issue.is_some()),
        }
        .rows();
        if rows.is_empty() {
            return;
        }
        let focus = cx.focus_handle();
        focus.focus(window);
        self.file_menu = Some(FileMenu {
            focus,
            pane,
            tab: tab.id,
            revision: tab.revision,
            target: entry.cloned(),
            other_tab: (other.id, other.revision),
            marks: tab.selection.len(),
            scope,
            position: point
                .unwrap_or_else(|| position_for(tab, pane, window, self.places.density.height())),
            index: (hit == Hit::Keyboard).then_some(0),
            title,
            rows,
        });
        cx.notify();
    }

    pub(crate) fn dismiss_file_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.file_menu.take().is_some() {
            if !self.has_conflict() {
                self.focus.focus(window);
            }
            cx.notify();
        }
    }

    fn pick_file_action(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(menu) = self.file_menu.take() else {
            return;
        };
        self.focus.focus(window);
        cx.notify();
        if !menu.valid(self) || self.overlay_open() {
            self.status = Some(words::STALE.get().into());
            return;
        }
        let Some(row) = menu.rows.get(index) else {
            return;
        };
        let pane = menu.pane;
        let other = self.panes[1 - pane].tab();
        if matches!(
            row.choice,
            Choice::OpenOther | Choice::Run(Command::Move | Command::Copy)
        ) && (menu.other_tab != (other.id, other.revision) || other.dirty || other.loading)
        {
            self.status = Some(words::STALE.get().into());
            return;
        }
        let tab = self.panes[pane].tab_mut();
        match row.choice {
            Choice::Run(action) => {
                if menu.scope == Scope::Item
                    && !tab.selection.is_empty()
                    && tab
                        .current_entry()
                        .is_some_and(|e| !tab.selection.contains(&e.path))
                    && matches!(
                        action,
                        Command::Copy
                            | Command::Move
                            | Command::Trash
                            | Command::CopySelection
                            | Command::CutSelection
                            | Command::Rename
                            | Command::Permissions
                            | Command::Pack
                    )
                {
                    tab.set_all_marks(false);
                }
                self.execute(action, window, cx);
            }
            Choice::ClearMarks => tab.set_all_marks(false),
            Choice::OpenTab | Choice::OpenOther => {
                let Some(path) = tab
                    .current_entry()
                    .filter(|e| e.is_dir)
                    .map(|e| e.path.clone())
                else {
                    return;
                };
                if row.choice == Choice::OpenTab {
                    self.new_file_tab(pane, path, window, cx);
                } else {
                    self.peek = Default::default();
                    self.navigate(1 - pane, path, true, cx);
                    self.activate(pane, window, cx);
                }
            }
            Choice::FolderPath => {
                cx.write_to_clipboard(ClipboardItem::new_string(
                    tab.path.to_string_lossy().into_owned(),
                ));
                self.status = Some(panels::PATH_COPIED.get().into());
            }
            Choice::RevealFolder => cx.reveal_path(&tab.path),
        }
    }

    fn menu_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(menu) = &mut self.file_menu else {
            return;
        };
        let key = &event.keystroke;
        cx.stop_propagation();
        match key.key.as_str() {
            "escape" => self.dismiss_file_menu(window, cx),
            "f10" if key.modifiers.shift => self.dismiss_file_menu(window, cx),
            "up" if !crate::keymap::primary(&key.modifiers) => menu.step(-1),
            "down" if !crate::keymap::primary(&key.modifiers) => menu.step(1),
            "tab" => menu.step(if key.modifiers.shift { -1 } else { 1 }),
            "home" => menu.index = Some(0),
            "end" => menu.index = Some(menu.rows.len() - 1),
            "enter" | "space" if !event.is_held => {
                let index = menu.index.unwrap_or(0);
                self.pick_file_action(index, window, cx);
            }
            _ if !event.is_held => {
                if let Some(index) = menu
                    .rows
                    .iter()
                    .position(|row| row.matches(key, &self.places.shortcuts))
                {
                    self.pick_file_action(index, window, cx);
                }
            }
            _ => return,
        }
        cx.notify();
    }

    pub(super) fn file_menu_overlay(&self, cx: &Context<Self>) -> impl IntoElement {
        let menu = self.file_menu.as_ref().unwrap();
        let popup = div()
            .id("file-menu")
            .track_focus(&menu.focus)
            .key_context("RoveMenu")
            .on_key_down(cx.listener(Self::menu_key))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _, w, cx| {
                    cx.stop_propagation();
                    this.dismiss_file_menu(w, cx);
                }),
            )
            .flex()
            .flex_col()
            .w(px(294.))
            .py(px(4.))
            .rounded(px(3.))
            .border_1()
            .border_color(rgb(0x476479))
            .bg(rgb(PANEL))
            .shadow_lg()
            .child(
                div()
                    .h(px(27.))
                    .flex_none()
                    .px_3()
                    .flex()
                    .items_center()
                    .text_size(px(11.))
                    .text_color(rgb(if menu.scope == Scope::Marked {
                        MARKED
                    } else {
                        DIRECTORY
                    }))
                    .child(
                        div()
                            .id("menu-target")
                            .min_w_0()
                            .flex_1()
                            .truncate()
                            .child(navigation::fit_name(&menu.title, 38))
                            .tooltip({
                                let full = menu.title.clone();
                                move |_, cx| cx.new(|_| Tip(full.clone().into())).into()
                            }),
                    ),
            )
            .children(menu.rows.iter().enumerate().map(|(i, row)| {
                let active = menu.index == Some(i);
                let warn = row.choice == Choice::Run(Command::Trash);
                let color = if active {
                    CURSOR_TEXT
                } else if warn {
                    0xf49e9a
                } else {
                    TEXT
                };
                let subtle = if active || warn { color } else { MUTED };
                div()
                    .flex_none()
                    .when(i == 0 || row.group != menu.rows[i - 1].group, |el| {
                        el.child(div().mx(px(9.)).my(px(3.)).h(px(1.)).bg(rgb(LINE)))
                    })
                    .child(
                        div()
                            .id(("file-action", i))
                            .mx(px(4.))
                            .h(px(26.))
                            .px(px(8.))
                            .flex()
                            .items_center()
                            .gap_2()
                            .cursor_pointer()
                            .text_color(rgb(color))
                            .when(active, |v| v.bg(rgb(if warn { 0xf49e9a } else { CURSOR })))
                            .child(icon(row.icon, rgb(subtle).into()))
                            .child(div().flex_1().min_w_0().truncate().child(row.label))
                            .child(
                                div()
                                    .flex_none()
                                    .text_size(px(11.))
                                    .text_color(rgb(subtle))
                                    .child(row.key(&self.places.shortcuts)),
                            )
                            .on_mouse_move(cx.listener(move |this, _, _, cx| {
                                if let Some(menu) = &mut this.file_menu
                                    && menu.index != Some(i)
                                {
                                    menu.index = Some(i);
                                    cx.notify();
                                }
                            }))
                            .on_click(cx.listener(move |this, _, w, cx| {
                                cx.stop_propagation();
                                this.pick_file_action(i, w, cx)
                            })),
                    )
            }));
        div()
            .id("file-popup-shield")
            .absolute()
            .inset_0()
            .occlude()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, w, cx| {
                    cx.stop_propagation();
                    this.dismiss_file_menu(w, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _, w, cx| {
                    cx.stop_propagation();
                    this.dismiss_file_menu(w, cx);
                }),
            )
            .on_scroll_wheel(cx.listener(|this, _, w, cx| {
                cx.stop_propagation();
                this.dismiss_file_menu(w, cx);
            }))
            .child(
                anchored()
                    .position(menu.position)
                    .snap_to_window_with_margin(px(6.))
                    .child(popup),
            )
    }
}
