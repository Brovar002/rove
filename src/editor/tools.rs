use super::{FileEditor, Tool, find::Matches};
use crate::input::TextInput;
use gpui::{Context, Window};

impl FileEditor {
    pub(super) fn hide_find(&mut self) {
        self.tool = Tool::Closed;
        self.tool_error = None;
        self.replaced = None;
        self.restore_focus = true;
    }

    pub(super) fn open_location(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !self.editable() {
            return;
        }
        self.tool = Tool::GoTo;
        self.invalid_location = false;
        self.restore_focus = false;
        let pos = format!("{}:{}", self.doc.row() + 1, self.doc.column() + 1);
        self.location.update(cx, |field, cx| {
            field.set_text(pos, cx);
            field.select_contents(cx);
        });
        self.location.read(cx).focus_handle.focus(w);
        cx.notify();
    }

    pub(super) fn go_to(&mut self, value: &str) {
        if !self.editable() || self.tool != Tool::GoTo {
            return;
        }
        if let Some(position) = self.doc.location(value) {
            self.doc.move_to(position, false);
            self.doc.goal = None;
            self.top = self.doc.row().saturating_sub(self.viewport_rows / 2);
            self.follow = true;
            self.hide_find();
        } else {
            self.invalid_location = true;
        }
    }

    pub(super) fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_search(Tool::Find, window, cx);
    }

    pub(super) fn open_search(&mut self, tool: Tool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.editable() {
            return;
        }
        let switch_to_replacement =
            self.tool == Tool::Find && tool == Tool::Replace && !self.query.is_empty();
        let selection = &self.doc.text[self.doc.sel.range()];
        if !switch_to_replacement
            && !selection.is_empty()
            && selection.len() <= 1024
            && !selection.contains(['\n', '\r', '\t'])
            && self.query != selection
        {
            self.query = selection.to_string();
            self.matches = None;
            self.find
                .update(cx, |field, cx| field.set_text(selection, cx));
        }
        self.restore_focus = false;
        self.tool = tool;
        self.find_match(false, true);
        let field = if switch_to_replacement {
            &self.replacement
        } else {
            &self.find
        };
        field.update(cx, TextInput::select_contents);
        field.read(cx).focus_handle.focus(window);
        cx.notify();
    }

    fn update_matches(&mut self) {
        if self
            .matches
            .as_ref()
            .is_some_and(|m| m.revision == self.doc.revision)
        {
            return;
        }
        match Matches::new(&self.doc, &self.query, self.sensitive) {
            Ok(m) => self.matches = m,
            Err(error) => {
                self.matches = None;
                self.tool_error = Some(error);
            }
        }
    }

    pub(super) fn changed(&mut self) {
        self.replaced = None;
        self.tool_error = None;
        if matches!(self.tool, Tool::Find | Tool::Replace) {
            self.update_matches();
        }
    }

    pub(super) fn find_match(&mut self, back: bool, include_current: bool) {
        self.tool_error = None;
        self.replaced = None;
        self.update_matches();
        if let Some(matches) = &self.matches {
            matches.select(&mut self.doc, back, include_current);
            self.follow = true;
        }
    }

    pub(super) fn replace_matches(&mut self, value: &str, all: bool) {
        if !self.editable() || self.tool != Tool::Replace {
            return;
        }
        self.changed();
        let Some(list) = &self.matches else { return };
        match list.replace(&mut self.doc, value, all) {
            Ok(count) => {
                if count > 0 {
                    self.just_saved = false;
                    self.error = None;
                    self.update_matches();
                    if all {
                        // Undo should target this one document edit immediately.
                        self.restore_focus = true;
                        self.replaced = Some(count);
                    } else if let Some(list) = &self.matches {
                        list.select(&mut self.doc, false, true);
                        if list.count == 0 {
                            self.replaced = Some(count);
                        }
                    }
                }
                self.follow = true;
            }
            Err(error) => self.tool_error = Some(error),
        }
    }
}
