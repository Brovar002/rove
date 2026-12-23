//! Small pickers over the live preview. Applying a template only edits the
//! prompt. The file operation still needs its own explicit confirmation.
use super::{
    ACCENT, BASE, BulkEvent, BulkRename, CURSOR, DARK, LINE, MAX_PRESETS, MUTED, PANEL, Preset,
    RED, Settings, TEXT, TextInput, text,
};
use crate::kit::{Tone, button};
use crate::tr::{bulk, common};
use gpui::{prelude::*, *};
use std::ops::Range;

const BUILTINS: [(&crate::i18n::Message, &str); 4] = [
    (&bulk::PREFIX_PRESET, "{n} — {name}{ext}"),
    (&bulk::SUFFIX_PRESET, "{name}_{n}{ext}"),
    (&text::PHOTO_PRESET, "{date}_{time}_{n:03}{ext}"),
    (&text::SIZE_PRESET, "{name}_{width}x{height}{ext}"),
];
const FIELDS: [(&str, &crate::i18n::Message); 14] = [
    ("{name}", &bulk::NAME_FIELD_HINT),
    ("{ext}", &bulk::EXTENSION_FIELD_HINT),
    ("{n}", &bulk::NUMBER_FIELD_HINT),
    ("{date}", &text::DATE),
    ("{time}", &text::TIME),
    ("{year}", &text::YEAR),
    ("{month}", &text::MONTH),
    ("{day}", &text::DAY),
    ("{modified}", &text::MODIFIED),
    ("{created}", &text::CREATED),
    ("{size}", &text::SIZE),
    ("{width}", &text::WIDTH),
    ("{height}", &text::HEIGHT),
    ("{camera}", &text::CAMERA),
];

#[derive(Default, Debug, Copy, Clone, PartialEq, Eq)]
pub(super) enum Menu {
    #[default]
    Hidden,
    Fields,
    Templates,
    Save,
    Replace(usize),
    Remove(usize),
}

pub(super) struct Library {
    pub menu: Menu,
    pub name: Entity<TextInput>,
    pub saved: bool,
    pub refocus: bool,
    pub error: Option<&'static str>,
    presets: Vec<Preset>,
    cursor: usize,
    scroll: UniformListScrollHandle,
}

impl Library {
    pub fn new(presets: Vec<Preset>, cx: &mut Context<BulkRename>) -> Self {
        Self {
            name: cx.new(|cx| TextInput::new(text::PRESET_NAME.get(), cx)),
            menu: Menu::Hidden,
            presets,
            saved: false,
            refocus: false,
            error: None,
            cursor: 0,
            scroll: UniformListScrollHandle::new(),
        }
    }

    pub fn open(&self) -> bool {
        self.menu != Menu::Hidden
    }

    fn count(&self) -> usize {
        match self.menu {
            Menu::Fields => FIELDS.len(),
            Menu::Templates => self.presets.len() + BUILTINS.len(),
            _ => 0,
        }
    }

    pub fn step(&mut self, delta: isize) {
        if self.count() > 0 {
            self.cursor = self
                .cursor
                .saturating_add_signed(delta)
                .min(self.count() - 1);
            self.scroll.scroll_to_item(self.cursor, ScrollStrategy::Top);
        }
    }

    fn option(&self, index: usize) -> (&str, &str) {
        if self.menu == Menu::Fields {
            let (field, hint) = FIELDS[index];
            (field, hint.get())
        } else if let Some(preset) = self.presets.get(index) {
            (&preset.name, &preset.settings.pattern)
        } else {
            let (label, pattern) = BUILTINS[index - self.presets.len()];
            (label.get(), pattern)
        }
    }
}

impl BulkRename {
    pub(super) fn settings(&self, cx: &App) -> Settings {
        let [pattern, find, replacement, start, digits] =
            self.fields.each_ref().map(|field| field.read(cx).text());
        Settings {
            pattern,
            find,
            replacement,
            start,
            digits,
            case: self.case,
            regex: self.regex,
        }
    }

    pub(super) fn load_settings(
        &mut self,
        config: &Settings,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.case = config.case;
        self.regex = config.regex;
        let values = [
            &config.pattern,
            &config.find,
            &config.replacement,
            &config.start,
            &config.digits,
        ];
        for (input, value) in self.fields.iter().zip(values) {
            input.update(cx, |field, cx| {
                field.set_text(value.as_str(), cx);
                field.select_contents(cx);
            });
        }
        self.focus_prompt(w, cx);
        self.update_plan(cx);
    }

    pub(super) fn open_menu(&mut self, mode: Menu, w: &mut Window, cx: &mut Context<Self>) {
        if self.applying || self.library.open() {
            return;
        }
        self.library.error = None;
        self.library.menu = mode;
        self.library.scroll = UniformListScrollHandle::new();
        self.library.cursor = 0;
        if mode == Menu::Save {
            self.library.name.update(cx, |field, cx| {
                field.set_text("", cx);
            });
        }
        self.focus_prompt(w, cx);
        cx.notify();
    }

    pub(super) fn dismiss_menu(&mut self, cx: &mut Context<Self>) {
        self.library.menu = match self.library.menu {
            Menu::Remove(_) => Menu::Templates,
            Menu::Replace(_) => Menu::Save,
            _ => Menu::Hidden,
        };
        self.library.error = None;
        self.library.refocus = true;
        cx.notify();
    }

    pub(super) fn save_template(&mut self, cx: &mut Context<Self>) {
        let preset = Preset {
            name: self.library.name.read(cx).text().trim().to_owned(),
            settings: self.settings(cx),
        };
        let library = &mut self.library;
        let key = preset.name.to_lowercase();
        let existing = library
            .presets
            .iter()
            .position(|p| p.name.to_lowercase() == key);
        library.error = None;
        if preset.name.is_empty()
            || preset.name.chars().count() > 48
            || preset.name.chars().any(char::is_control)
        {
            library.error = Some(text::PRESET_HINT.get());
        } else if !preset.valid() {
            library.error = Some(text::PRESET_INVALID.get());
        } else if let Some(i) = existing
            && library.menu != Menu::Replace(i)
        {
            library.menu = Menu::Replace(i);
            library.refocus = true;
        } else if existing.is_none() && library.presets.len() >= MAX_PRESETS {
            library.error = Some(text::PRESET_LIMIT.get());
        } else {
            if let Some(i) = existing {
                library.presets.remove(i);
            }
            library.presets.insert(0, preset);
            library.saved = true;
            library.menu = Menu::Hidden;
            library.refocus = true;
            cx.emit(BulkEvent::Presets(library.presets.clone()));
        }
        cx.notify();
    }

    pub(super) fn ask_remove(&mut self, cx: &mut Context<Self>) {
        let library = &mut self.library;
        if library.menu == Menu::Templates && library.cursor < library.presets.len() {
            library.menu = Menu::Remove(library.cursor);
            cx.notify();
        }
    }

    pub(super) fn accept_menu(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.applying {
            return;
        }
        let index = self.library.cursor;
        match self.library.menu {
            Menu::Templates => {
                let config = match self.library.presets.get(index) {
                    Some(preset) => preset.settings.clone(),
                    None => Settings {
                        pattern: BUILTINS[index - self.library.presets.len()].1.into(),
                        ..Settings::default()
                    },
                };
                self.library.menu = Menu::Hidden;
                self.load_settings(&config, w, cx);
            }
            Menu::Fields => {
                let token = FIELDS[index].0;
                self.library.menu = Menu::Hidden;
                self.fields[0].update(cx, |field, cx| {
                    field.replace_text_in_range(None, token, w, cx);
                    field.focus_handle.focus(w);
                });
            }
            Menu::Save | Menu::Replace(_) => self.save_template(cx),
            Menu::Remove(i) => {
                self.library.presets.remove(i);
                self.library.menu = Menu::Templates;
                self.library.saved = false;
                self.library.step(0);
                cx.emit(BulkEvent::Presets(self.library.presets.clone()));
            }
            Menu::Hidden => self.focus_prompt(w, cx),
        }
        cx.notify();
    }

    fn option_row(&self, index: usize, cx: &Context<Self>) -> Stateful<Div> {
        let active = index == self.library.cursor;
        let (name, description) = self.library.option(index);
        let short = crate::ui::navigation::fit_name;
        let fields = self.library.menu == Menu::Fields;
        let label_columns = if fields { 12 } else { 23 };
        let detail_columns = if fields { 59 } else { 48 };
        div()
            .id(("bulk-option", index))
            .h(px(30.))
            .w_full()
            .px_3()
            .flex()
            .gap_3()
            .items_center()
            .cursor_pointer()
            .bg(rgb(if active { CURSOR } else { PANEL }))
            .when(!active, |v| v.hover(|s| s.bg(rgb(0x21323e))))
            .child(
                div()
                    .w(px(if fields { 100. } else { 174. }))
                    .flex_none()
                    .text_color(rgb(if active {
                        DARK
                    } else if fields {
                        ACCENT
                    } else {
                        TEXT
                    }))
                    .child(short(name, label_columns)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_color(rgb(if active { DARK } else { MUTED }))
                    .child(short(description, detail_columns)),
            )
            .on_click(cx.listener(move |view, event: &ClickEvent, w, cx| {
                view.library.cursor = index;
                // Keep saved templates selectable for the Remove action.
                // Built-ins and token rows have only one action.
                if fields || index >= view.library.presets.len() || event.click_count() == 2 {
                    view.accept_menu(w, cx);
                } else {
                    cx.notify();
                }
            }))
    }

    pub(super) fn library_menu(&self, cx: &mut Context<Self>) -> Div {
        let library = &self.library;
        let count = library.count();
        let (title, action) = match library.menu {
            Menu::Fields => (text::FIELDS_TITLE.get(), text::INSERT.get()),
            Menu::Templates => (text::TITLE.get(), text::USE_TEMPLATE.get()),
            Menu::Save => (text::SAVE_TITLE.get(), text::SAVE_NOW.get()),
            Menu::Replace(_) => (text::CONFIRM_REPLACE.get(), text::REPLACE.get()),
            Menu::Remove(_) => (text::CONFIRM_REMOVE.get(), text::REMOVE_NOW.get()),
            Menu::Hidden => unreachable!(),
        };
        let destructive = matches!(library.menu, Menu::Remove(_));
        let can_remove = library.menu == Menu::Templates && library.cursor < library.presets.len();
        let confirm = match library.menu {
            Menu::Replace(i) | Menu::Remove(i) => Some(i),
            _ => None,
        };
        let name = library.name.clone();
        let error = library.error;
        let save = library.menu == Menu::Save;
        let scroll = library.scroll.clone();
        let content = div()
            .w(px(588.))
            .flex()
            .flex_col()
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(LINE))
            .shadow_lg()
            .child(
                div()
                    .flex()
                    .items_center()
                    .h(px(40.))
                    .bg(rgb(BASE))
                    .px_3()
                    .gap_2()
                    .child(
                        div()
                            .font_weight(FontWeight::MEDIUM)
                            .text_size(px(13.))
                            .child(title),
                    )
                    .child(div().flex_1())
                    .when(count > 0, |v| {
                        v.child(
                            div()
                                .text_size(px(11.))
                                .text_color(rgb(MUTED))
                                .child(format!("{} / {}", self.library.cursor + 1, count)),
                        )
                    }),
            )
            .when_some(confirm, |v, i| {
                v.child(
                    div()
                        .px_3()
                        .py_2()
                        .text_color(rgb(ACCENT))
                        .child(self.library.presets[i].name.clone()),
                )
            })
            .when(save, |v| {
                v.child(
                    div()
                        .mx_3()
                        .my_2()
                        .border_1()
                        .border_color(rgb(ACCENT))
                        .h(px(32.))
                        .child(name),
                )
            })
            .when_some(error, |v, error| {
                v.child(div().px_3().pb_2().text_color(rgb(RED)).child(error))
            })
            .when(count > 0, |v| {
                v.child(
                    uniform_list(
                        "bulk-options",
                        count,
                        cx.processor(|view, range: Range<usize>, _, cx| {
                            range
                                .map(|index| view.option_row(index, cx))
                                .collect::<Vec<_>>()
                        }),
                    )
                    .track_scroll(scroll)
                    .w_full()
                    .h(px(30. * count.min(10) as f32)),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .h(px(44.))
                    .bg(rgb(BASE))
                    .child(
                        button("bulk-dismiss", Tone::Quiet)
                            .child(common::CANCEL_HINT.get())
                            .on_click(cx.listener(|view, _, _, cx| view.dismiss_menu(cx))),
                    )
                    .child(div().flex_1())
                    .when(can_remove, |row| {
                        row.child(
                            button("bulk-remove", Tone::Quiet)
                                .child(text::REMOVE.get())
                                .on_click(cx.listener(|view, _, _, cx| view.ask_remove(cx))),
                        )
                    })
                    .child(
                        button(
                            "bulk-accept",
                            if destructive {
                                Tone::Danger
                            } else {
                                Tone::Primary
                            },
                        )
                        .child(action)
                        .on_click(cx.listener(|view, _, w, cx| view.accept_menu(w, cx))),
                    ),
            );
        div()
            .absolute()
            .inset_0()
            .occlude()
            .bg(rgba(0x080e15ae))
            .flex()
            .items_center()
            .justify_center()
            .child(content)
    }
}
