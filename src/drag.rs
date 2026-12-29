//! Dragging only creates a proposal. Publication, name conflicts and undo
//! follow the same path as an explicit F5 or F6 request.
use crate::app::Rove;
use crate::operations::{OperationKind, SourceIds};
use crate::theme::rgb;
use crate::workflow::OperationDraft;
use gpui::{
    App, Context, CursorStyle, Div, DragMoveEvent, ExternalPaths, Pixels, Point, Stateful, Window,
    div, prelude::*, px,
};
use std::cell::{Cell, OnceCell};
use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;

#[derive(Default)]
pub(crate) struct LocalDrag {
    files: OnceCell<Vec<PathBuf>>,
    source_ids: OnceCell<SourceIds>,
    exported: Cell<bool>,
}

struct DragLabel {
    offset: Point<Pixels>,
    label: String,
}

impl Render for DragLabel {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let moving = window.modifiers().shift;
        div()
            .pl(self.offset.x + px(12.))
            .pt(self.offset.y + px(12.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_1()
                    .font_family(crate::platform::MONO_FONT)
                    .text_size(px(12.))
                    .bg(rgb(0x19232b))
                    .border_1()
                    .border_color(rgb(0x6bbcec))
                    .text_color(rgb(0xd6e0e8))
                    .shadow_md()
                    .child(
                        div()
                            .text_color(rgb(if moving { 0xeabd77 } else { 0x83cdbb }))
                            .child(if moving {
                                crate::tr::common::MOVE_ITEMS.get()
                            } else {
                                crate::tr::common::COPY.get()
                            }),
                    )
                    .child(div().max_w(px(190.)).truncate().child(self.label.clone()))
                    .when(!moving, |el| {
                        el.child(
                            div()
                                .text_size(px(10.))
                                .text_color(rgb(0x91a2ae))
                                .child(crate::tr::drag::MOVE_HINT.get()),
                        )
                    }),
            )
    }
}

fn selected(path: &Path, marked: &HashSet<PathBuf>) -> Vec<PathBuf> {
    if !marked.contains(path) {
        return vec![path.to_owned()];
    }
    let mut group: Vec<_> = marked.iter().cloned().collect();
    group.sort_unstable();
    group
}

fn prepare(
    sources: &[PathBuf],
    destination: &Path,
    source_ids: Option<SourceIds>,
) -> Result<OperationDraft, &'static str> {
    let bad_path = crate::tr::drag::INVALID_LOCAL_PATH.get();
    let valid = |path: &Path| {
        path.is_absolute()
            && !path.components().any(|p| p == Component::ParentDir)
            && path
                .to_str()
                .is_some_and(|s| !s.chars().any(char::is_control))
    };
    if sources.is_empty() || !valid(destination) {
        return Err(bad_path);
    }
    let capacity = sources.len().min(crate::operations::journal::MAX_ACTIONS);
    let mut seen = HashSet::with_capacity(capacity);
    let mut paths = Vec::with_capacity(capacity);
    for path in sources {
        if !valid(path) || path.file_name().is_none() {
            return Err(bad_path);
        }
        if destination.starts_with(path) || path.parent() == Some(destination) {
            return Err(crate::tr::drag::INVALID_DESTINATION.get());
        }
        if seen.insert(path) {
            if seen.len() > crate::operations::journal::MAX_ACTIONS {
                return Err(crate::tr::file_fixes::TOO_MANY.get());
            }
            paths.push(path.clone())
        }
    }
    Ok(OperationDraft {
        restored: None,
        kind: if source_ids.is_some() {
            OperationKind::Move
        } else {
            OperationKind::Copy
        },
        base: destination.to_owned(),
        source_ids,
        initial_destination: Some(destination.to_owned()),
        parent: OperationDraft::parent_for(&paths),
        scroll: Default::default(),
        sources: paths,
        archive: None,
    })
}

pub(crate) fn handoff(event: &DragMoveEvent<LocalDrag>, window: &mut Window, cx: &mut App) {
    if event.bounds.contains(&event.event.position) {
        let cursor = if event.event.modifiers.shift {
            CursorStyle::Arrow
        } else {
            CursorStyle::DragCopy
        };
        if cx.active_drag_cursor_style() != Some(cursor) {
            cx.set_active_drag_cursor_style(cursor, window);
        }
        return;
    }
    let drag = event.drag(cx);
    if !drag.exported.replace(true)
        && let Some(paths) = drag.files.get()
        && crate::platform::drag::begin(paths).is_some()
    {
        cx.stop_active_drag(window);
        cx.stop_propagation();
    }
}

impl Rove {
    fn local_drag_allowed(&self, pane: usize) -> bool {
        let tab = self.panes[pane].tab();
        !self.overlay_open() && !self.commands_open && tab.is_folder() && tab.error.is_none()
    }

    pub(crate) fn drag_row(
        &self,
        element: Stateful<Div>,
        pane: usize,
        row: usize,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        if !self.local_drag_allowed(pane) {
            return element;
        }
        let tab = self.panes[pane].tab();
        let entry = &tab.entries[tab.visible[row]];
        // The drag source and both drop targets on a folder share one
        // immutable native path. Never derive it from a truncated label.
        let path: Rc<Path> = Rc::from(entry.path.as_path());
        let tab_id = tab.id;
        let element = if entry.is_dir && !entry.is_symlink {
            self.drop_zone(element, pane, Some(path.clone()), cx)
        } else {
            element
        };
        let owner = cx.weak_entity();
        element.on_drag(LocalDrag::default(), move |drag, offset, _, cx| {
            // Materialize a large selection once on drag start, never per visible row.
            let paths = drag.files.get_or_init(|| {
                owner
                    .read_with(cx, |this, _| {
                        let tab = this.panes[pane].tab();
                        if !this.local_drag_allowed(pane)
                            || tab.id != tab_id
                            || path.parent() != Some(&tab.path)
                        {
                            return Vec::new();
                        }
                        let paths = selected(&path, &tab.selection);
                        // Shift may be pressed after dragging starts. Capture
                        // the original rows while they are still visible.
                        // Large groups can still be handed off to Finder, but
                        // Rove cannot journal a local drop of this size.
                        if paths.len() <= crate::operations::journal::MAX_ACTIONS
                            && let Ok(ids) = crate::workflow::selected_ids(tab, &paths)
                        {
                            let _ = drag.source_ids.set(ids);
                        }
                        paths
                    })
                    .unwrap_or_default()
            });
            let label = if paths.len() == 1 {
                path.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned()
            } else {
                crate::tr::drag::items(&paths.len())
            };
            cx.new(|_| DragLabel { offset, label })
        })
    }

    pub(crate) fn drag_panel(
        &self,
        element: Stateful<Div>,
        pane: usize,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        self.drop_zone(element, pane, None, cx)
    }

    pub(crate) fn drag_parent(
        &self,
        element: Stateful<Div>,
        pane: usize,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        if let Some(parent) = self.panes[pane].tab().path.parent() {
            self.drop_zone(element, pane, Some(Rc::from(parent)), cx)
        } else {
            element
        }
    }

    fn drop_zone(
        &self,
        element: Stateful<Div>,
        pane: usize,
        folder: Option<Rc<Path>>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        if !self.local_drag_allowed(pane) {
            return element;
        }
        let row = folder.is_some();
        let style = move |s: gpui::StyleRefinement| {
            if row {
                s.bg(rgb(0x315e73)).text_color(rgb(0xf6fcff))
            } else {
                s.border_color(rgb(0x83cdbb))
            }
        };
        let other = folder.clone();
        element
            .drag_over::<LocalDrag>(move |s, _, _, _| style(s))
            .drag_over::<ExternalPaths>(move |s, _, _, _| style(s))
            .on_drop(cx.listener(move |this, drag: &LocalDrag, window, cx| {
                if let Some(paths) = drag.files.get() {
                    if paths.len() > crate::operations::journal::MAX_ACTIONS {
                        this.status = Some(crate::tr::file_fixes::TOO_MANY.get().into());
                        cx.notify();
                        return;
                    }
                    let source_ids = if window.modifiers().shift {
                        let Some(ids) = drag.source_ids.get() else {
                            this.status =
                                Some(crate::tr::clipboard::VERIFICATION_FAILED.get().into());
                            cx.notify();
                            return;
                        };
                        Some(ids.clone())
                    } else {
                        None
                    };
                    this.propose_drop(pane, folder.as_deref(), paths, source_ids, window, cx)
                }
            }))
            .on_drop(cx.listener(move |this, drag: &ExternalPaths, window, cx| {
                this.propose_drop(pane, other.as_deref(), drag.paths(), None, window, cx)
            }))
    }

    fn propose_drop(
        &mut self,
        pane: usize,
        folder: Option<&Path>,
        sources: &[PathBuf],
        source_ids: Option<SourceIds>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.local_drag_allowed(pane) {
            return;
        }
        let destination = folder.unwrap_or(&self.panes[pane].tab().path);
        match prepare(sources, destination, source_ids) {
            Ok(draft) => {
                let text = crate::files::compact_path(destination, Some(&self.home));
                self.activate(pane, window, cx);
                self.operation_error = None;
                self.operation_input
                    .update(cx, |input, cx| input.set_text(&text, cx));
                self.transfer_controls = Some(crate::workflow_ui::controls::Controls::new(
                    Default::default(),
                    true,
                    window,
                    cx,
                ));
                self.operation_draft = Some(draft);
                self.operation_input.read(cx).focus_handle.focus(window);
            }
            Err(error) => self.status = Some(error.into()),
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::{OperationKind, prepare, selected};
    use std::{
        collections::HashSet,
        path::{Path, PathBuf},
    };

    #[test]
    fn drag_includes_group_only_when_marked_row_was_grabbed() {
        let marked = HashSet::from([PathBuf::from("/b"), PathBuf::from("/a")]);
        assert_eq!(
            selected(Path::new("/a"), &marked),
            [Path::new("/a"), Path::new("/b")]
        );
        assert_eq!(selected(Path::new("/c"), &marked), [Path::new("/c")]);
    }

    #[test]
    fn dropped_paths_are_validated_before_the_dialog() {
        let dir = Path::new("/to");
        for bad in [
            "../bad",
            "/",
            "/top/../bad",
            "/to/same",
            "/to",
            "/bad\nname",
        ] {
            assert!(prepare(&[bad.into()], dir, None).is_err());
        }
        assert!(
            prepare(
                &["/to".into()],
                Path::new("/to/inner"),
                Some(Default::default())
            )
            .is_err()
        );
        assert!(prepare(&[], dir, None).is_err());
    }

    #[test]
    fn a_drop_counts_unique_paths_and_stops_before_creating_an_oversized_draft() {
        let limit = crate::operations::journal::MAX_ACTIONS;
        let mut paths: Vec<_> = (0..limit)
            .map(|i| PathBuf::from(format!("/from/item-{i}")))
            .collect();
        paths.push(paths[0].clone());
        let target = Path::new("/to");
        assert_eq!(prepare(&paths, target, None).unwrap().sources.len(), limit);
        paths.push("/from/extra".into());
        assert_eq!(
            prepare(&paths, target, None).err(),
            Some(crate::tr::file_fixes::TOO_MANY.get())
        );
    }

    #[test]
    fn external_drop_deduplicates_and_only_explicit_local_move_changes_kind() {
        let source = PathBuf::from("/from/Лето 2026");
        let paths = [source.clone(), source.clone()];
        let dest = Path::new("/to");
        let copy = prepare(&paths, dest, None).unwrap();
        assert_eq!(copy.kind, OperationKind::Copy);
        assert_eq!(copy.base, dest);
        assert_eq!(copy.sources, [source]);
        let identities = super::SourceIds::new(std::collections::HashMap::from([(
            paths[0].clone(),
            (1, 2),
        )]));
        let moving = prepare(&paths, dest, Some(identities.clone())).unwrap();
        assert_eq!(moving.kind, OperationKind::Move);
        assert_eq!(moving.source_ids, Some(identities));
        assert_eq!(moving.initial_destination.as_deref(), Some(dest));
    }
}
