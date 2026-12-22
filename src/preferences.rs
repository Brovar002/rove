//! Immediate, session-backed settings. This modal owns its focus so the
//! function keys being assigned cannot run a file action underneath it.
mod view;

use crate::app::Rove;
use crate::i18n::Language;
use crate::shortcuts::{KEY_NAMES, Shortcut, Shortcuts};
use crate::theme::{self, Density, Theme};
use gpui::{App, Context, FocusHandle, KeyBinding, Window, actions};

const THEMES: [Theme; 3] = [Theme::Arch, Theme::Dusk, Theme::Pine];
const LANGUAGES: [Language; 2] = [Language::En, Language::Ru];
const DENSITIES: [Density; 3] = [Density::Compact, Density::Classic, Density::Spacious];

actions!(
    rove_settings,
    [Dismiss, Section, Up, Down, Left, Right, Reset]
);

pub fn init(cx: &mut App) {
    let scope = Some("RoveSettings");
    cx.bind_keys([
        KeyBinding::new("escape", Dismiss, scope),
        KeyBinding::new("secondary-w", Dismiss, scope),
        KeyBinding::new("secondary-,", Dismiss, scope),
        KeyBinding::new("tab", Section, scope),
        KeyBinding::new("shift-tab", Section, scope),
        KeyBinding::new("up", Up, scope),
        KeyBinding::new("down", Down, scope),
        KeyBinding::new("left", Left, scope),
        KeyBinding::new("right", Right, scope),
        KeyBinding::new("space", Right, scope),
        KeyBinding::new("enter", Right, scope),
        KeyBinding::new(crate::keymap::REMOVE, Reset, scope),
    ]);
}

#[derive(Clone, Copy, PartialEq)]
enum Field {
    Theme,
    Language,
    Density,
    Icons,
    FunctionBar,
}
const FIELDS: [Field; 5] = [
    Field::Theme,
    Field::Language,
    Field::Density,
    Field::Icons,
    Field::FunctionBar,
];

pub(crate) struct Preferences {
    pub(crate) focus: FocusHandle,
    previous: FocusHandle,
    keyboard: bool,
    field: Field,
    key: usize,
}

fn next<T: Copy + PartialEq>(choices: &[T], value: T, by: isize) -> T {
    let index = choices.iter().position(|v| *v == value).unwrap_or_default();
    choices[(index as isize + by).rem_euclid(choices.len() as isize) as usize]
}

impl Rove {
    pub(crate) fn open_preferences(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.overlay_open() {
            return;
        }
        let previous = window.focused(cx).unwrap_or_else(|| self.focus.clone());
        let focus = cx.focus_handle();
        focus.focus(window);
        self.preferences = Some(Preferences {
            focus,
            previous,
            keyboard: false,
            field: FIELDS[0],
            key: 0,
        });
        cx.notify();
    }

    pub(crate) fn close_preferences(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(settings) = self.preferences.take() {
            settings.previous.focus(window);
            cx.notify();
        }
    }

    fn settings_section(&mut self, keyboard: bool, cx: &mut Context<Self>) {
        if let Some(settings) = &mut self.preferences {
            settings.keyboard = keyboard;
            cx.notify();
        }
    }

    fn settings_select(&mut self, by: isize, cx: &mut Context<Self>) {
        let Some(settings) = &mut self.preferences else {
            return;
        };
        if settings.keyboard {
            settings.key =
                (settings.key as isize + by).rem_euclid(KEY_NAMES.len() as isize) as usize;
        } else {
            settings.field = next(&FIELDS, settings.field, by);
        }
        cx.notify();
    }

    fn settings_adjust(&mut self, by: isize, cx: &mut Context<Self>) {
        let Some(settings) = &self.preferences else {
            return;
        };
        let places = &self.places;
        if settings.keyboard {
            let action = next(Shortcut::ALL, places.shortcuts.get(settings.key), by);
            self.places.shortcuts.set(settings.key, action);
            cx.notify();
            return;
        }
        match settings.field {
            Field::Theme => self.choose_theme(next(&THEMES, places.theme, by), cx),
            Field::Language => self.choose_language(next(&LANGUAGES, places.language, by), cx),
            Field::Density => self.choose_density(next(&DENSITIES, places.density, by), cx),
            field => self.toggle_display(field, cx),
        }
    }

    fn choose_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        if let Some(settings) = &mut self.preferences {
            settings.field = Field::Theme;
            self.places.theme = theme;
            theme::set(theme);
            cx.refresh_windows();
            cx.notify();
        }
    }

    fn choose_language(&mut self, language: Language, cx: &mut Context<Self>) {
        if let Some(settings) = &mut self.preferences {
            settings.field = Field::Language;
            if self.places.language != language {
                self.change_language(language, cx);
            }
            cx.notify();
        }
    }

    fn choose_density(&mut self, density: Density, cx: &mut Context<Self>) {
        if let Some(settings) = &mut self.preferences {
            settings.field = Field::Density;
            self.places.density = density;
            self.keep_cursors_visible();
            cx.notify();
        }
    }

    fn keep_cursors_visible(&self) {
        for tab in self.panes.iter().flat_map(|pane| &pane.tabs) {
            if let Some(row) = tab.cursor {
                tab.scroll.scroll_to_item(row, gpui::ScrollStrategy::Center);
            }
        }
    }

    fn toggle_display(&mut self, field: Field, cx: &mut Context<Self>) {
        if let Some(settings) = &mut self.preferences {
            settings.field = field;
            let value = match field {
                Field::Icons => &mut self.places.icons,
                Field::FunctionBar => &mut self.places.function_bar,
                _ => return,
            };
            *value = !*value;
            if field == Field::FunctionBar {
                self.keep_cursors_visible();
            }
            cx.notify();
        }
    }

    fn reset_shortcuts(&mut self, cx: &mut Context<Self>) {
        if self.preferences.as_ref().is_some_and(|s| s.keyboard) {
            self.places.shortcuts = Shortcuts::default();
            cx.notify();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn settings_cycle_both_ways() {
        assert!(next(&FIELDS, Field::Theme, -1) == Field::FunctionBar);
        assert!(next(&LANGUAGES, Language::Ru, 1) == Language::En);
        assert!(next(&DENSITIES, Density::Compact, -1) == Density::Spacious);
        assert!(next(&THEMES, Theme::Pine, 1) == Theme::Arch);
    }
}
