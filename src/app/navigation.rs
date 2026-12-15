//! File-list navigation. The parent row lives above the virtualized rows and
//! has cursor -1. It can receive focus, but it never becomes a marked path.
use super::{Rove, Tab};
use gpui::{Context, ScrollStrategy, Window};

#[derive(Clone, Copy, PartialEq, Debug, gpui::Action)]
#[action(namespace = rove, no_json)]
pub(crate) enum FileNavigation {
    Page(isize),
    Extend(isize),
    Deselect,
}

impl Rove {
    pub(crate) fn navigate_files(
        &mut self,
        action: &FileNavigation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.focus.is_focused(window)
            || self.overlay_open()
            || self.commands_open
            || self.terminal_visible && self.terminal_expanded
            || self.ai_visible && self.ai_expanded
        {
            return;
        }
        self.panel_step((*action).into(), window, cx);
    }
}

pub(super) struct MarkRange {
    anchor: isize,
    // A row enters this stack only when this gesture added its mark.
    // Reversing direction leaves all previous selections intact.
    added: Vec<usize>,
}

impl MarkRange {
    fn include(&mut self, tab: &mut Tab, row: isize) {
        if let Ok(index) = usize::try_from(row) {
            let count = tab.selection.len();
            tab.mark_row(index);
            if tab.selection.len() > count {
                self.added.push(index);
            }
        }
    }

    fn retract(&mut self, tab: &mut Tab, row: isize) {
        if let Ok(index) = usize::try_from(row)
            && self.added.last() == Some(&index)
        {
            self.added.pop();
            tab.toggle_row(index);
        }
    }
}

impl Tab {
    pub(crate) fn set_all_marks(&mut self, mark: bool) {
        self.range = None;
        if mark {
            self.mark_visible();
        } else {
            self.clear_selection();
        }
    }

    fn advance(&mut self, delta: isize, extend: bool) {
        let pending = self.range.take();
        if self.visible.is_empty() {
            return;
        }
        let parent =
            self.archive.is_some() || self.remote.is_some() || self.path.parent().is_some();
        let start = self.cursor.map_or(-1, |i| i as isize);
        let end = start
            .saturating_add(delta)
            .clamp(if parent { -1 } else { 0 }, self.visible.len() as isize - 1);
        if extend {
            debug_assert_eq!(delta.unsigned_abs(), 1);
            let mut range = pending.unwrap_or_else(|| MarkRange {
                anchor: start,
                added: Vec::new(),
            });
            if end.abs_diff(range.anchor) > start.abs_diff(range.anchor) {
                if start == range.anchor {
                    range.include(self, start);
                }
                range.include(self, end);
            } else if start != end {
                range.retract(self, start);
                if end == range.anchor {
                    range.retract(self, end);
                }
            }
            if end != range.anchor {
                self.range = Some(range);
            }
        }
        self.cursor = usize::try_from(end).ok();
    }

    pub(super) fn step(&mut self, delta: isize, extend: bool) {
        self.advance(delta, extend);
        self.scroll
            .scroll_to_item(self.cursor.unwrap_or(0), ScrollStrategy::Center);
    }

    pub(super) fn page(&mut self, direction: isize, height: f32, offset: f32, row_height: f32) {
        // Only full rows fit on a page. Keeping the cursor's vertical position
        // avoids skipping a band of rows at the edge of each new page.
        let rows = ((height / row_height).floor() as usize).max(1);
        let first = (offset / row_height).floor() as usize;
        let slot = self
            .cursor
            .map_or(rows - 1, |i| i.saturating_sub(first).min(rows - 1));
        self.advance(direction * rows as isize, false);
        let row = self.cursor.unwrap_or(0);
        self.scroll
            .scroll_to_item_strict_with_offset(row, ScrollStrategy::Top, slot.min(row));
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Sort;
    use crate::app::tests::entry;

    fn tab(count: usize) -> Tab {
        let mut tab = Tab::new(1, "/test".into());
        tab.replace_entries(
            (0..count)
                .map(|i| entry(&format!("row-{i:02}"), false, i as u64 + 1))
                .collect(),
        );
        tab
    }

    #[test]
    fn page_uses_whole_rows_and_keeps_the_cursor_slot() {
        let mut tab = tab(30);
        assert_eq!(tab.cursor, None);
        tab.page(1, 199., 0., 25.);
        assert_eq!(tab.cursor, Some(6));
        tab.page(1, 199., 0., 25.);
        let request = tab.scroll.0.borrow().deferred_scroll_to_item.unwrap();
        assert_eq!((request.item_index, request.offset), (13, 6));
        assert!(request.scroll_strict);
        tab.page(-1, 199., 175., 25.);
        assert_eq!(tab.cursor, Some(6));
        tab.page(-1, 199., 0., 25.);
        assert_eq!(tab.cursor, None);
        tab.page(1, 199., 0., 30.);
        assert_eq!(tab.cursor, Some(5));
        tab.page(1, 0., 0., 30.);
        assert_eq!(tab.cursor, Some(6));
    }

    #[test]
    fn navigation_clamps_at_root_and_in_empty_folders() {
        let mut tab = tab(3);
        tab.path = "/".into();
        tab.page(-1, 150., 0., 25.);
        assert_eq!(tab.cursor, Some(0));
        tab.step(isize::MAX, false);
        assert_eq!(tab.cursor, Some(2));
        tab.step(isize::MIN, false);
        assert_eq!(tab.cursor, Some(0));
        tab.replace_entries(Vec::new());
        tab.page(1, 150., 0., 25.);
        tab.step(1, true);
        assert!(tab.cursor.is_none() && tab.selection.is_empty());
    }

    #[test]
    fn reversing_a_range_preserves_marks_and_updates_totals() {
        let mut tab = tab(6);
        tab.cursor = Some(2);
        tab.mark_row(3);
        tab.mark_row(5);
        let before = tab.selection.clone();
        tab.step(1, true);
        tab.step(1, true);
        assert_eq!(tab.counts.selected_bytes, 3 + 4 + 5 + 6);
        tab.step(-1, true);
        assert_eq!(tab.counts.selected_bytes, 3 + 4 + 6);
        tab.step(-1, true);
        assert_eq!(tab.selection, before);
        tab.step(-1, true);
        assert_eq!(tab.counts.selected_bytes, 2 + 3 + 4 + 6);
        tab.step(1, true);
        assert_eq!(tab.selection, before);
        assert_eq!(tab.counts.selected_files, 2);
    }

    #[test]
    fn range_never_marks_the_parent_and_stops_after_reordering() {
        let mut tab = tab(3);
        tab.step(1, true);
        assert_eq!(tab.selection.len(), 1);
        tab.step(-1, true);
        assert!(tab.selection.is_empty());
        tab.step(1, true);
        tab.step(1, true);
        tab.step(1, true);
        tab.step(1, true);
        assert_eq!(tab.selection.len(), 3);
        tab.step(-1, true);
        assert_eq!(tab.counts.selected_bytes, 3);
        tab.sort = Sort::Size;
        tab.descending = true;
        tab.rebuild();
        assert!(tab.range.is_none());
        tab.step(-1, true);
        assert_eq!(tab.selection.len(), 3);
        tab.step(1, false);
        assert!(tab.range.is_none());
        tab.set_all_marks(false);
        assert_eq!(tab.counts.selected_bytes, 0);
        assert_eq!(tab.cursor, Some(1));
    }
}
