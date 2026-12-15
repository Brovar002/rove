//! Watch just the rendered local directories. A notification during a read
//! dirties the tab once and never supersedes a pending navigation/reveal.
use crate::app::{Rove, Tab};
use crate::watcher::DirectoryWatcher;
use gpui::Context;
use std::path::PathBuf;

#[derive(Default)]
pub(crate) struct LivePanels {
    watcher: Option<DirectoryWatcher>,
    watched: Vec<PathBuf>,
    scheduled: bool,
    pub disabled: bool,
}

impl LivePanels {
    pub fn new(cx: &mut Context<Rove>) -> Self {
        let (watcher, events) = match DirectoryWatcher::new() {
            Ok(ready) => ready,
            Err(error) => {
                eprintln!("Rove: {error}");
                return Self {
                    disabled: true,
                    ..Default::default()
                };
            }
        };
        cx.spawn(async move |entity, cx| {
            while let Ok(changes) = events.recv().await {
                if entity
                    .update(cx, |this, cx| {
                        let mut refresh = false;
                        for side in &mut this.panes {
                            let tab = side.tab_mut();
                            if tab.archive.is_none()
                                && tab.remote.is_none()
                                && changes.contains(&tab.path)
                            {
                                tab.dirty = true;
                                refresh = true;
                            }
                        }
                        if refresh {
                            this.flush_live_updates(cx);
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        Self {
            watcher: Some(watcher),
            ..Default::default()
        }
    }

    pub fn stop(&mut self) {
        self.watcher = None;
        self.watched.clear();
    }
}

fn pending_local_change(tab: &Tab) -> bool {
    tab.dirty && !tab.loading && tab.remote.is_none() && tab.archive.is_none()
}

impl Rove {
    pub fn observe_panels(&mut self, cx: &mut Context<Self>) {
        if self.quitting {
            return;
        }
        if let Some(watcher) = &mut self.live.watcher {
            let paths = self
                .panes
                .iter()
                .map(|p| p.tab())
                .filter(|t| t.archive.is_none() && t.remote.is_none())
                .map(|t| &t.path);
            if !self.live.watched.iter().eq(paths.clone()) {
                self.live.watched = paths.cloned().collect();
                watcher.update(self.live.watched.clone());
            }
        }
        // Render can be caused by finishing a dialog or a filesystem read.
        // Defer invalidation until after the current view has been painted.
        if !self.live.scheduled
            && self.can_refresh()
            && self
                .panes
                .iter()
                .any(|side| pending_local_change(side.tab()))
        {
            self.live.scheduled = true;
            let view = cx.weak_entity();
            cx.defer(move |cx| {
                let _ = view.update(cx, |this, cx| {
                    this.live.scheduled = false;
                    this.flush_live_updates(cx);
                });
            });
        }
    }

    fn can_refresh(&self) -> bool {
        !self.quitting
            && self.file_menu.is_none()
            && self.operation_job.is_none()
            && !self.undo.busy()
            && self.rename.is_none()
            && self.tools.bulk.is_none()
            && self.tools.compare.is_none()
            && self.git_screen.is_none()
            && !self.remote.busy()
            && !self.tools.busy()
    }

    fn flush_live_updates(&mut self, cx: &mut Context<Self>) {
        if !self.can_refresh() {
            return;
        }
        for pane in 0..2 {
            if pending_local_change(self.panes[pane].tab()) {
                self.reload(pane, cx);
            }
        }
    }
}
