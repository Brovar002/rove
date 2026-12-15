use super::screen::{GitEvent, GitScreen};
use crate::{app::Rove, tr};
use gpui::{AppContext as _, Context, Window};

impl Rove {
    pub(crate) fn open_git(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.overlay_open() {
            return;
        }
        let tab = self.panes[self.active].tab();
        if tab.remote.is_some() || tab.archive.is_some() {
            return;
        }
        if self.operation_job.is_some() || self.undo.busy() || self.ai.writing() {
            self.status = Some(tr::git::FILE_OPERATIONS_BUSY.get().into());
            cx.notify();
            return;
        }
        let path = tab.path.clone();
        let selected = tab
            .current_entry()
            .filter(|e| !e.is_dir)
            .map(|e| e.path.clone());
        let screen = cx.new(|cx| GitScreen::new(path, selected, cx));
        self.git_subscription =
            Some(
                cx.subscribe_in(&screen, window, |this, _, event, window, cx| match event {
                    GitEvent::Close => this.close_git(window, cx),
                    GitEvent::Changed => {
                        for pane in &mut this.panes {
                            let tab = pane.tab_mut();
                            if tab.archive.is_none() && tab.remote.is_none() {
                                tab.git.clear();
                                tab.dirty = true;
                            }
                        }
                    }
                    GitEvent::Reveal(path) => {
                        if let Some(folder) = path.parent() {
                            this.close_git(window, cx);
                            if this.git_screen.is_none() {
                                this.navigate_at(
                                    this.active,
                                    folder.to_owned(),
                                    true,
                                    Some(path.to_owned()),
                                    cx,
                                );
                            }
                        }
                    }
                }),
            );
        screen.read(cx).focus_handle.focus(window);
        self.git_screen = Some(screen);
        cx.notify();
    }
    pub(crate) fn close_git(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .git_screen
            .as_ref()
            .is_some_and(|s| s.read(cx).writing())
        {
            return;
        }
        self.git_screen = None;
        self.git_subscription = None;
        self.focus.focus(window);
        cx.notify();
    }
}
