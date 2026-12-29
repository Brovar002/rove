//! A passive startup notice. Only the explicit review dialog can start a restore.
use crate::app::Rove;
use crate::icons::Icon;
use crate::kit::{Tip, Tone, button, glyph, key};
use crate::operations::recovery::{self, Item, Status};
use crate::theme::rgb;
use crate::tr::{common, recovery_ui as words};
use crate::workflow_ui::{dialog_path, fit_path};
use gpui::{prelude::*, *};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

const PANEL: u32 = 0x151b21;
const LINE: u32 = 0x303f4b;
const TEXT: u32 = 0xd6e0e8;
const MUTED: u32 = 0x8293a1;
const GOLD: u32 = 0xd8d6ba;
const GREEN: u32 = 0x91cda1;
const RED: u32 = 0xf49e9a;

actions!(
    rove_recovery,
    [Close, Hide, Next, Previous, Rescan, Reveal, Restore]
);

pub(crate) fn init(cx: &mut App) {
    let scope = Some("RoveRecovery");
    cx.bind_keys([
        KeyBinding::new("escape", Close, scope),
        KeyBinding::new("secondary-w", Close, scope),
        KeyBinding::new("h", Hide, scope),
        KeyBinding::new("left", Previous, scope),
        KeyBinding::new("right", Next, scope),
        KeyBinding::new("secondary-r", Rescan, scope),
        KeyBinding::new("enter", Reveal, scope),
        KeyBinding::new("secondary-enter", Restore, scope),
    ]);
}

#[derive(Default)]
pub(crate) struct Recovery {
    items: Vec<Item>,
    index: usize,
    hidden: bool,
    dialog: Option<FocusHandle>,
    scanning: bool,
    writing: bool,
    problem: Option<String>,
    result: Option<PathBuf>,
    exposed: Option<(u64, PathBuf)>,
}

fn can_restore(status: Status) -> bool {
    matches!(status, Status::Recoverable | Status::Occupied)
}
fn can_reveal(status: Status) -> bool {
    matches!(
        status,
        Status::Recoverable | Status::Occupied | Status::Partial
    )
}

fn descriptions(status: Status) -> (&'static str, &'static str) {
    let (label, note) = match status {
        Status::Recoverable => (words::READY, words::READY_NOTE),
        Status::Occupied => (words::OCCUPIED, words::OCCUPIED_NOTE),
        Status::Partial => (words::PARTIAL, words::PARTIAL_NOTE),
        Status::Offline => (words::OFFLINE, words::OFFLINE_NOTE),
        Status::Changed => (words::CHANGED, words::CHANGED_NOTE),
    };
    (label.get(), note.get())
}

fn display(path: &Path) -> String {
    if path
        .to_str()
        .is_some_and(|s| !s.chars().any(char::is_control))
    {
        crate::kit::display_path(path)
    } else {
        format!("{path:?}")
    }
}

impl Recovery {
    pub fn is_open(&self) -> bool {
        self.dialog.is_some()
    }
    pub fn restoring(&self) -> bool {
        self.writing
    }
    pub fn visible(&self) -> bool {
        !self.hidden && (self.current().is_some() || self.problem.is_some())
    }
    fn current(&self) -> Option<&Item> {
        self.items.get(self.index)
    }
    fn pending(&self) -> bool {
        self.writing || self.scanning
    }
    fn multiple(&self) -> bool {
        self.items.len() > 1 || (self.result.is_some() && !self.items.is_empty())
    }
    pub fn visible_name(&mut self, tab: u64, parent: &Path) -> Option<OsString> {
        let (id, path) = self.exposed.as_ref()?;
        if tab != *id {
            return None;
        }
        if path.parent() != Some(parent) {
            self.exposed = None;
            return None;
        }
        path.file_name().map(ToOwned::to_owned)
    }
    fn step(&mut self, by: isize) {
        if self.pending() || self.items.is_empty() {
            return;
        }
        if self.result.take().is_none() {
            self.index = (self.index as isize + by).rem_euclid(self.items.len() as isize) as usize;
        }
        self.problem = None;
    }
}

impl Rove {
    fn recovery_blocked(&self) -> bool {
        self.quitting
            || self.operation_job.is_some()
            || !self.operation_queue.is_empty()
            || self.undo.busy()
            || self.remote.busy()
            || self.tools.busy()
            || self.rename.is_some()
            || self.tools.panel_open()
            || self.editor.is_some()
            || self.git_screen.is_some()
            || self.operation_draft.is_some()
            || self.shell_running
            || self.ai.writing()
    }

    pub(crate) fn scan_recovery(&mut self, cx: &mut Context<Self>) {
        if self.recovery.pending() || self.recovery_blocked() {
            return;
        }
        self.recovery.scanning = true;
        self.recovery.problem = None;
        self.recovery.result = None;
        let work = cx
            .background_executor()
            .spawn(async { recovery::discover() });
        cx.spawn(async move |entity, cx| {
            let result = work.await;
            let _ = entity.update(cx, |this, cx| {
                let state = &mut this.recovery;
                let visible = state.visible();
                state.scanning = false;
                match result {
                    Ok(items) => {
                        let index = state
                            .current()
                            .and_then(|current| items.iter().position(|i| i.held == current.held));
                        state.items = items;
                        state.index = index.unwrap_or(0);
                    }
                    Err(error) => {
                        state.items.clear();
                        state.problem = Some(words::check_failed(&error));
                    }
                }
                if !this.quitting && (visible || state.is_open() || state.visible()) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(crate) fn open_recovery(
        &mut self,
        refresh: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.overlay_open() || self.commands_open {
            return;
        }
        if self.recovery_blocked() {
            self.status = Some(common::FILE_OPERATION_BUSY.get().into());
            cx.notify();
            return;
        }
        self.recovery.hidden = false;
        self.recovery.result = None;
        let focus = cx.focus_handle();
        focus.focus(window);
        self.recovery.dialog = Some(focus);
        if refresh {
            self.scan_recovery(cx);
        }
        cx.notify();
    }

    pub(crate) fn close_recovery(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.recovery.writing {
            return;
        }
        if self.recovery.dialog.take().is_some() {
            self.recovery.result = None;
            self.focus.focus(window);
            cx.notify();
        }
    }

    fn hide_recovery(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.recovery.writing {
            return;
        }
        self.recovery.hidden = true;
        self.close_recovery(window, cx);
        cx.notify();
    }

    fn reveal_retained(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let state = &self.recovery;
        if state.pending() || state.problem.is_some() || self.recovery_blocked() {
            return;
        }
        let Some(path) = state.result.clone().or_else(|| {
            state
                .current()
                .filter(|i| can_reveal(i.state))
                .map(|i| i.held.clone())
        }) else {
            return;
        };
        let Some(folder) = path.parent().map(Path::to_owned) else {
            return;
        };
        self.close_recovery(window, cx);
        self.recovery.exposed = Some((self.panes[self.active].tab().id, path.clone()));
        self.focus.focus(window);
        self.navigate_at(self.active, folder, true, Some(path), cx);
    }

    fn restore_retained(&mut self, cx: &mut Context<Self>) {
        let s = &self.recovery;
        if !s.is_open()
            || s.pending()
            || s.problem.is_some()
            || s.result.is_some()
            || self.recovery_blocked()
        {
            return;
        }
        let Some(item) = s.current().filter(|i| can_restore(i.state)).cloned() else {
            return;
        };
        self.recovery.writing = true;
        cx.notify();
        let work = cx.background_executor().spawn(async move {
            // A displaced original and an unfinished incoming copy can
            // share one record. Keep the second item visible for review.
            recovery::restore(&item).map(|path| (path, recovery::discover()))
        });
        cx.spawn(async move |entity, cx| {
            let result = work.await;
            let _ = entity.update(cx, |this, cx| {
                let s = &mut this.recovery;
                s.writing = false;
                if this.quitting {
                    return;
                }
                match result {
                    Ok((path, remaining)) => {
                        if let Ok(items) = remaining {
                            s.items = items;
                        } else {
                            s.items.remove(s.index);
                        }
                        s.index = s.index.min(s.items.len().saturating_sub(1));
                        this.status = Some(words::restored(&display(&path)));
                        s.result = Some(path);
                        this.peek.invalidate();
                        for side in 0..2 {
                            let tab = this.panes[side].tab();
                            if tab.remote.is_none() && tab.archive.is_none() {
                                this.reload(side, cx);
                            }
                        }
                    }
                    Err(error) => s.problem = Some(words::restore_failed(&error)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn cycle_recovery(&mut self, by: isize, cx: &mut Context<Self>) {
        self.recovery.step(by);
        cx.notify();
    }

    fn recovery_pager(&self, cx: &Context<Self>) -> AnyElement {
        let s = &self.recovery;
        let arrow = |next: bool| {
            let (icon, hint, delta) = if next {
                (Icon::ChevronRight, words::NEXT, 1)
            } else {
                (Icon::ChevronLeft, words::PREVIOUS, -1)
            };
            button(("recovery-arrow", usize::from(next)), Tone::Quiet)
                .px_1()
                .child(glyph(icon, MUTED))
                .tooltip(move |_, cx| cx.new(|_| Tip(hint.get().into())).into())
                .on_click(cx.listener(move |this, _, _, cx| this.cycle_recovery(delta, cx)))
        };
        div()
            .flex_none()
            .flex()
            .gap_1()
            .items_center()
            .child(arrow(false))
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(rgb(TEXT))
                    .child(format!("{}/{}", s.index + 1, s.items.len())),
            )
            .child(arrow(true))
            .into_any_element()
    }

    // The F12 row already offers the useful action for this exact partial
    // file. Unrelated receipts, including backups, must remain visible.
    pub(crate) fn show_recovery_strip(&self) -> bool {
        let state = &self.recovery;
        if !state.visible() {
            return false;
        }
        if state.problem.is_none()
            && let [item] = state.items.as_slice()
            && let Some(source) = item.resumable_source()
        {
            return !self
                .transfers
                .saved
                .rows
                .iter()
                .any(|row| row.covers(source, &item.target))
                && self.operation_job.is_none()
                && self.operation_queue.is_empty()
                && !state.pending();
        }
        true
    }

    pub(crate) fn recovery_strip(&self, cx: &Context<Self>) -> AnyElement {
        let s = &self.recovery;
        let (details, name, label) = if let Some(error) = &s.problem {
            (error.clone(), error.clone(), "")
        } else if let Some(item) = s.current() {
            let path = display(&item.target);
            let name = item
                .target
                .file_name()
                .map_or_else(|| path.clone(), |n| display(Path::new(n)));
            (path, name, descriptions(item.state).0)
        } else {
            return div().into_any_element();
        };
        let enabled = !s.pending() && !self.recovery_blocked() && !self.overlay_open();
        div()
            .h(px(37.))
            .px_3()
            .flex_none()
            .flex()
            .items_center()
            .gap_2()
            .border_t_1()
            .border_color(rgb(LINE))
            .bg(rgb(PANEL))
            .text_size(px(11.5))
            .child(glyph(Icon::Undo, GOLD))
            .child(
                div()
                    .flex_none()
                    .text_color(rgb(GOLD))
                    .child(words::TITLE.get()),
            )
            .when(s.items.len() > 1 && !s.pending(), |v| {
                v.child(self.recovery_pager(cx))
            })
            .child(
                div()
                    .id("recovery-target")
                    .min_w_0()
                    .flex_1()
                    .truncate()
                    .child(name)
                    .tooltip(move |_, cx| cx.new(|_| Tip(details.clone().into())).into()),
            )
            .child(div().text_color(rgb(MUTED)).child(label))
            .child(
                button(
                    "recovery-review",
                    if enabled {
                        Tone::Active
                    } else {
                        Tone::Disabled
                    },
                )
                .child(words::REVIEW.get())
                .when(enabled, |b| {
                    b.on_click(cx.listener(|this, _, w, cx| this.open_recovery(false, w, cx)))
                }),
            )
            .child(
                button(
                    "recovery-refresh",
                    if enabled { Tone::Quiet } else { Tone::Disabled },
                )
                .px_1()
                .child(glyph(Icon::Refresh, MUTED))
                .tooltip(|_, cx| cx.new(|_| Tip(common::REFRESH.get().into())).into())
                .when(enabled, |b| {
                    b.on_click(cx.listener(|this, _, _, cx| {
                        this.scan_recovery(cx);
                        cx.notify();
                    }))
                }),
            )
            .child(
                button("recovery-hide", Tone::Quiet)
                    .px_1()
                    .child(glyph(Icon::Close, MUTED))
                    .tooltip(|_, cx| cx.new(|_| Tip(words::HIDE_HINT.get().into())).into())
                    .on_click(cx.listener(|this, _, w, cx| this.hide_recovery(w, cx))),
            )
            .into_any_element()
    }

    fn recovery_details(&self) -> AnyElement {
        let s = &self.recovery;
        let mut content = div()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .text_size(px(12.))
            .line_height(px(19.));
        if s.scanning || s.writing {
            return content
                .child(if s.scanning {
                    words::CHECKING.get()
                } else {
                    words::RESTORING.get()
                })
                .into_any_element();
        }
        if let Some(error) = &s.problem {
            return content
                .child(
                    div()
                        .whitespace_normal()
                        .text_color(rgb(RED))
                        .child(error.clone()),
                )
                .into_any_element();
        }
        if let Some(result) = &s.result {
            return content
                .child(div().flex().text_color(rgb(GREEN)).child(dialog_path(
                    "restored-path",
                    &words::restored(&fit_path(&display(result), 64)),
                    result,
                    82,
                )))
                .into_any_element();
        }
        let Some(item) = s.current() else {
            return content.child(words::EMPTY.get()).into_any_element();
        };
        let (title, note) = if item.is_batch() {
            use crate::tr::file_fixes as fixes;
            match item.state {
                Status::Recoverable => (fixes::BATCH.get(), fixes::BATCH_NOTE.get()),
                Status::Changed => (fixes::BATCH.get(), fixes::BATCH_CHANGED.get()),
                _ => descriptions(item.state),
            }
        } else {
            descriptions(item.state)
        };
        content = content.child(div().text_color(rgb(GOLD)).child(title));
        for (i, (label, path)) in [
            (
                words::ORIGINAL,
                if item.is_batch() {
                    item.target.parent().unwrap_or(&item.target)
                } else {
                    &item.target
                },
            ),
            (words::RETAINED, item.held.as_path()),
        ]
        .into_iter()
        .enumerate()
        {
            let name = display(path);
            content = content.child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .flex_none()
                            .w(px(118.))
                            .text_color(rgb(MUTED))
                            .child(label.get()),
                    )
                    .child(dialog_path(("recovery-path", i), &name, path, 68)),
            );
        }
        content
            .child(
                div()
                    .whitespace_normal()
                    .text_color(rgb(0x9db7c7))
                    .child(note),
            )
            .into_any_element()
    }

    pub(crate) fn recovery_dialog(&self, cx: &Context<Self>) -> AnyElement {
        let s = &self.recovery;
        let Some(focus) = &s.dialog else {
            return div().into_any_element();
        };
        let status = s
            .current()
            .map(|t| t.state)
            .filter(|_| s.problem.is_none() && s.result.is_none());
        let enabled = !s.pending() && !self.recovery_blocked();
        let show = enabled && (s.result.is_some() || status.is_some_and(can_reveal));
        let restore = enabled && status.is_some_and(can_restore);
        let accept = if status == Some(Status::Occupied) {
            words::RESTORE_COPY
        } else {
            words::RESTORE
        };
        let panel = div()
            .id("recovery-dialog")
            .track_focus(focus)
            .key_context("RoveRecovery RoveModal")
            .on_action(cx.listener(|this, _: &Close, w, cx| this.close_recovery(w, cx)))
            .on_action(cx.listener(|this, _: &Hide, w, cx| this.hide_recovery(w, cx)))
            .on_action(cx.listener(|this, _: &Next, _, cx| this.cycle_recovery(1, cx)))
            .on_action(cx.listener(|this, _: &Previous, _, cx| this.cycle_recovery(-1, cx)))
            .on_action(cx.listener(|this, _: &Rescan, _, cx| {
                this.scan_recovery(cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &Reveal, w, cx| this.reveal_retained(w, cx)))
            .on_action(cx.listener(|this, _: &Restore, _, cx| this.restore_retained(cx)))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .w(px(690.))
            .flex()
            .flex_col()
            .border_1()
            .border_color(rgb(0x476479))
            .rounded(px(4.))
            .shadow_lg()
            .bg(rgb(PANEL))
            .text_color(rgb(TEXT))
            .overflow_hidden()
            .child(
                div()
                    .h(px(42.))
                    .px_3()
                    .flex()
                    .gap_2()
                    .items_center()
                    .border_b_1()
                    .border_color(rgb(LINE))
                    .child(glyph(Icon::Undo, GOLD))
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(words::TITLE.get()),
                    )
                    .when(s.multiple() && !s.pending() && s.result.is_none(), |v| {
                        v.child(self.recovery_pager(cx))
                    })
                    .child(div().flex_1())
                    .when(!s.writing, |v| {
                        v.child(
                            button("close-recovery", Tone::Quiet)
                                .child(common::CLOSE.get())
                                .child(key("Esc"))
                                .on_click(cx.listener(|this, _, w, cx| this.close_recovery(w, cx))),
                        )
                    }),
            )
            .child(self.recovery_details())
            .when(!s.pending(), |v| {
                v.child(
                    div()
                        .h(px(46.))
                        .px_3()
                        .flex()
                        .items_center()
                        .gap_2()
                        .border_t_1()
                        .border_color(rgb(LINE))
                        .when(!s.items.is_empty(), |v| {
                            v.child(
                                button("hide-recovery", Tone::Quiet)
                                    .child(words::HIDE.get())
                                    .child(key("H"))
                                    .tooltip(|_, cx| {
                                        cx.new(|_| Tip(words::HIDE_HINT.get().into())).into()
                                    })
                                    .on_click(
                                        cx.listener(|this, _, w, cx| this.hide_recovery(w, cx)),
                                    ),
                            )
                        })
                        .child(
                            button("retry-recovery", Tone::Quiet)
                                .child(common::REFRESH.get())
                                .child(key(hotkey!(primary, "R")))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.scan_recovery(cx);
                                    cx.notify();
                                })),
                        )
                        .child(div().flex_1())
                        .when(s.multiple() && s.result.is_some(), |v| {
                            v.child(
                                button("recovery-next", Tone::Quiet)
                                    .child(words::NEXT.get())
                                    .child(key("→"))
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.cycle_recovery(1, cx)),
                                    ),
                            )
                        })
                        .when(show, |v| {
                            v.child(
                                button("reveal-retained", Tone::Standard)
                                    .child(words::REVEAL.get())
                                    .child(key("↵"))
                                    .on_click(
                                        cx.listener(|this, _, w, cx| this.reveal_retained(w, cx)),
                                    ),
                            )
                        })
                        .when(restore, |v| {
                            v.child(
                                button("restore-retained", Tone::Primary)
                                    .child(accept.get())
                                    .child(hotkey!(primary, "↵"))
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.restore_retained(cx)),
                                    ),
                            )
                        }),
                )
            });
        div()
            .absolute()
            .inset_0()
            .occlude()
            .bg(rgba(0x050a12a8))
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, w, cx| this.close_recovery(w, cx)),
            )
            .child(panel)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{Path, PathBuf, Recovery, Status, can_restore, can_reveal};
    #[test]
    fn only_verified_complete_items_can_be_restored() {
        for state in [Status::Recoverable, Status::Occupied] {
            assert!(can_restore(state) && can_reveal(state));
        }
        for state in [Status::Offline, Status::Changed] {
            assert!(!can_restore(state) && !can_reveal(state));
        }
        assert!(!can_restore(Status::Partial) && can_reveal(Status::Partial));
    }

    #[test]
    fn retained_item_is_visible_only_in_the_requested_tab_and_directory() {
        let mut r = Recovery {
            exposed: Some((7, PathBuf::from("/example/.item"))),
            ..Default::default()
        };
        assert!(r.visible_name(4, Path::new("/example")).is_none());
        assert_eq!(
            r.visible_name(7, Path::new("/example")),
            Some(".item".into())
        );
        assert!(r.visible_name(7, Path::new("/other")).is_none());
        assert!(r.visible_name(7, Path::new("/example")).is_none());
    }
}
