use super::{
    DENSITIES, Dismiss, Down, Field, KEY_NAMES, LANGUAGES, Left, Preferences, Reset, Right, Rove,
    Section, Shortcut, Shortcuts, THEMES, Theme, Up,
};
use crate::{theme::rgb, tr};
use gpui::{prelude::*, *};

const BASE: u32 = 0x101419;
const PANEL: u32 = 0x151b21;
const LINE: u32 = 0x303f4b;
const TEXT: u32 = 0xd6e0e8;
const MUTED: u32 = 0x8293a1;
const ACCENT: u32 = 0x62b5df;
const CURSOR: u32 = 0xc3dce8;
const HOVER: u32 = 0x253441;
const BODY: f32 = 332.;

fn heading(keyboard: bool, cx: &Context<Rove>) -> Div {
    div()
        .h(px(44.))
        .bg(rgb(BASE))
        .px(px(20.))
        .flex()
        .items_center()
        .border_b_1()
        .border_color(rgb(LINE))
        .child(
            div()
                .w(px(182.))
                .flex()
                .items_center()
                .gap_2()
                .child(crate::kit::glyph(crate::icons::Icon::Settings, ACCENT))
                .text_size(px(14.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(tr::settings::TITLE.get()),
        )
        .children(
            [
                (false, tr::settings::APPEARANCE.get()),
                (true, tr::settings::KEYBOARD.get()),
            ]
            .into_iter()
            .map(|(keys, label)| {
                let active = keyboard == keys;
                div()
                    .id(("settings-section", usize::from(keys)))
                    .h_full()
                    .px(px(16.))
                    .flex()
                    .items_center()
                    .border_b_2()
                    .border_color(rgb(if active { ACCENT } else { BASE }))
                    .text_color(rgb(if active { ACCENT } else { MUTED }))
                    .cursor_pointer()
                    .hover(|s| s.text_color(rgb(TEXT)))
                    .child(label)
                    .on_click(cx.listener(move |this, _, _, cx| this.settings_section(keys, cx)))
            }),
        )
        .child(div().flex_1())
        .child(
            div()
                .id("settings-close")
                .px(px(5.))
                .h(px(28.))
                .flex()
                .items_center()
                .text_color(rgb(MUTED))
                .cursor_pointer()
                .hover(|s| s.text_color(rgb(TEXT)))
                .child(crate::kit::key("Esc"))
                .child(crate::kit::glyph(crate::icons::Icon::Close, MUTED))
                .gap_2()
                .on_click(cx.listener(|this, _, w, cx| this.close_preferences(w, cx))),
        )
}

fn row(state: &Preferences, field: Field, label: &'static str) -> Div {
    let focused = state.field == field;
    div()
        .h(px(if field == Field::Theme { 100. } else { 52. }))
        .pr(px(20.))
        .flex()
        .items_center()
        .child(
            div()
                .w(px(202.))
                .flex_none()
                .border_l_2()
                .border_color(rgb(if focused { ACCENT } else { PANEL }))
                .h(px(28.))
                .flex()
                .items_center()
                .pl(px(18.))
                .text_color(rgb(if focused { ACCENT } else { TEXT }))
                .child(label),
        )
}

fn choice(id: &'static str, index: usize, active: bool) -> Stateful<Div> {
    div()
        .id((id, index))
        .h(px(32.))
        .flex_1()
        .min_w_0()
        .flex()
        .justify_center()
        .items_center()
        .rounded(px(2.))
        .border_b_2()
        .bg(rgb(if active { 0x18394b } else { BASE }))
        .border_color(rgb(if active { ACCENT } else { LINE }))
        .text_color(rgb(if active { CURSOR } else { MUTED }))
        .cursor_pointer()
        .hover(|s| s.text_color(rgb(TEXT)).border_color(rgb(ACCENT)))
}

// Always use the actual candidate palette here, regardless of the live theme.
fn swatch(theme: Theme) -> Div {
    let [panel, accent, cursor] = [PANEL, ACCENT, CURSOR].map(|key| theme.resolve(key));
    let preview = |active| {
        let bar = |width: f32, color, opacity| {
            div()
                .w(px(width))
                .h(px(2.))
                .bg(gpui::rgb(color))
                .opacity(opacity)
        };
        div()
            .flex_1()
            .h_full()
            .p(px(4.))
            .flex()
            .flex_col()
            .justify_between()
            .border_t_1()
            .border_color(gpui::rgb(if active { accent } else { 0x506075 }))
            .bg(gpui::rgb(panel))
            .child(bar(21., accent, 1.))
            .child(if active {
                div().h(px(5.)).w_full().bg(gpui::rgb(cursor))
            } else {
                bar(32., 0xc1ccdc, 0.6)
            })
            .child(bar(if active { 27. } else { 16. }, 0xc1ccdc, 0.45))
            .child(bar(if active { 18. } else { 26. }, 0xc1ccdc, 0.3))
    };
    div()
        .flex()
        .gap(px(3.))
        .w_full()
        .h(px(32.))
        .child(preview(true))
        .child(preview(false))
}

fn toggle(
    state: &Preferences,
    field: Field,
    label: &'static str,
    on: bool,
    cx: &Context<Rove>,
) -> Stateful<Div> {
    row(state, field, label)
        .id(("settings-toggle", field as usize))
        .cursor_pointer()
        .child(div().flex_1())
        .child(
            div()
                .flex()
                .gap_2()
                .items_center()
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(rgb(if on { ACCENT } else { MUTED }))
                        .child(if on {
                            tr::settings::ON.get()
                        } else {
                            tr::settings::OFF.get()
                        }),
                )
                .child(
                    div()
                        .size(px(19.))
                        .rounded(px(2.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .border_1()
                        .border_color(rgb(if on { ACCENT } else { LINE }))
                        .bg(rgb(if on { 0x18394b } else { BASE }))
                        .when(on, |s| {
                            s.child(crate::kit::glyph(crate::icons::Icon::Check, CURSOR))
                        }),
                ),
        )
        .hover(|s| s.bg(rgb(HOVER)))
        .on_click(cx.listener(move |this, _, _, cx| this.toggle_display(field, cx)))
}

struct ActionLabel(Shortcut);
impl Render for ActionLabel {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .font_family(crate::platform::MONO_FONT)
            .text_size(px(11.))
            .bg(rgb(BASE))
            .border_1()
            .border_color(rgb(LINE))
            .text_color(rgb(TEXT))
            .child(self.0.description())
    }
}

impl Rove {
    fn appearance_options(&self, state: &Preferences, cx: &Context<Self>) -> Div {
        let choices = || div().flex_1().flex().gap(px(8.));
        let p = &self.places;
        div()
            .h(px(BODY))
            .py(px(12.))
            .flex()
            .flex_col()
            .child(
                row(state, Field::Theme, tr::settings::THEME.get()).child(
                    choices().children(
                        THEMES
                            .into_iter()
                            .zip(["Arch", "Dusk", "Pine"])
                            .enumerate()
                            .map(|(i, (theme, label))| {
                                let active = p.theme == theme;
                                choice("theme", i, active)
                                    .h(px(78.))
                                    .px(px(8.))
                                    .flex_col()
                                    .gap(px(6.))
                                    .child(swatch(theme))
                                    .child(
                                        div()
                                            .h(px(20.))
                                            .flex()
                                            .items_center()
                                            .gap(px(6.))
                                            .when(active, |s| {
                                                s.child(div().text_color(rgb(ACCENT)).child("✓"))
                                            })
                                            .child(label),
                                    )
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.choose_theme(theme, cx)
                                    }))
                            }),
                    ),
                ),
            )
            .child(
                row(state, Field::Language, tr::common::LANGUAGE.get()).child(choices().children(
                    LANGUAGES.into_iter().enumerate().map(|(i, lang)| {
                        let label = lang.native_name();
                        choice("language", i, p.language == lang)
                            .child(label)
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.choose_language(lang, cx)),
                            )
                    }),
                )),
            )
            .child(
                row(state, Field::Density, tr::settings::ROW_HEIGHT.get()).child(
                    choices().children(
                        DENSITIES
                            .into_iter()
                            .zip([
                                tr::settings::COMPACT.get(),
                                tr::settings::CLASSIC.get(),
                                tr::settings::SPACIOUS.get(),
                            ])
                            .enumerate()
                            .map(|(i, (density, label))| {
                                choice("density", i, p.density == density)
                                    .child(label)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.choose_density(density, cx)
                                    }))
                            }),
                    ),
                ),
            )
            .child(toggle(
                state,
                Field::Icons,
                tr::settings::FILE_ICONS.get(),
                p.icons,
                cx,
            ))
            .child(toggle(
                state,
                Field::FunctionBar,
                tr::settings::FUNCTION_KEY_BAR.get(),
                p.function_bar,
                cx,
            ))
    }

    fn keyboard_options(&self, state: &Preferences, cx: &Context<Self>) -> Div {
        let map = &self.places.shortcuts;
        let active = map.get(state.key);
        let actions = Shortcut::ALL.chunks(Shortcut::ALL.len().div_ceil(2));
        let header = || {
            div()
                .h(px(36.))
                .px_3()
                .flex()
                .gap_2()
                .items_center()
                .text_size(px(11.))
                .text_color(rgb(MUTED))
        };
        div()
            .h(px(BODY))
            .flex()
            .child(
                div()
                    .w(px(202.))
                    .bg(rgb(BASE))
                    .border_r_1()
                    .border_color(rgb(LINE))
                    .child(header().px(px(20.)).child(tr::settings::FUNCTION_KEY.get()))
                    .children(KEY_NAMES.into_iter().enumerate().map(|(index, name)| {
                        let selected = state.key == index;
                        div()
                            .id(("settings-key", index))
                            .h(px(31.))
                            .px(px(20.))
                            .flex()
                            .items_center()
                            .bg(rgb(if selected { CURSOR } else { BASE }))
                            .cursor_pointer()
                            .text_color(rgb(if selected { 0x14212a } else { TEXT }))
                            .when(!selected, |v| v.hover(|s| s.bg(rgb(HOVER))))
                            .child(
                                div()
                                    .w(px(42.))
                                    .text_color(rgb(if selected { 0x14212a } else { ACCENT }))
                                    .child(name),
                            )
                            .child(map.get(index).label())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(settings) = &mut this.preferences {
                                    settings.key = index;
                                    cx.notify();
                                }
                            }))
                    })),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .px_2()
                    .child(
                        header()
                            .child(div().text_color(rgb(ACCENT)).child(KEY_NAMES[state.key]))
                            .child("→")
                            .child(div().min_w_0().truncate().child(active.description())),
                    )
                    .child(div().flex().gap_2().children(actions.enumerate().map(
                        |(column, items)| {
                            div().flex_1().min_w_0().children(
                                items.iter().copied().enumerate().map(|(row, action)| {
                                    let selected = active == action;
                                    div()
                                        .id(("settings-action", column * Shortcut::ALL.len() + row))
                                        .h(px(25.))
                                        .px_2()
                                        .flex()
                                        .items_center()
                                        .rounded(px(3.))
                                        .cursor_pointer()
                                        .text_color(rgb(if selected { ACCENT } else { TEXT }))
                                        .when(selected, |s| s.bg(rgb(HOVER)))
                                        .hover(|s| s.bg(rgb(HOVER)))
                                        .child(div().w(px(24.)).child(if selected {
                                            "✓"
                                        } else {
                                            ""
                                        }))
                                        .child(action.label())
                                        .tooltip(move |_, cx| {
                                            cx.new(|_| ActionLabel(action)).into()
                                        })
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            if let Some(settings) = &this.preferences {
                                                this.places.shortcuts.set(settings.key, action);
                                                cx.notify();
                                            }
                                        }))
                                }),
                            )
                        },
                    ))),
            )
    }

    fn settings_footer(&self, keyboard: bool, cx: &Context<Self>) -> Div {
        let changed = self.places.shortcuts != Shortcuts::default();
        div()
            .h(px(40.))
            .bg(rgb(BASE))
            .px(px(20.))
            .border_t_1()
            .border_color(rgb(LINE))
            .flex()
            .items_center()
            .text_color(rgb(MUTED))
            .text_size(px(11.))
            .child(div().flex_1().child(if keyboard {
                tr::settings::KEYBOARD_NAVIGATION.get()
            } else {
                tr::settings::APPEARANCE_NAVIGATION.get()
            }))
            .when(keyboard, |s| {
                s.child(
                    div()
                        .id("reset-shortcuts")
                        .px_2()
                        .h(px(26.))
                        .flex()
                        .items_center()
                        .when(changed, |btn| {
                            btn.cursor_pointer()
                                .text_color(rgb(ACCENT))
                                .hover(|s| s.bg(rgb(HOVER)))
                                .on_click(cx.listener(|this, _, _, cx| this.reset_shortcuts(cx)))
                        })
                        .child(tr::settings::RESET_KEYS.get()),
                )
            })
            .when(!keyboard, |s| s.child(tr::settings::AUTOSAVE_HINT.get()))
    }

    pub(crate) fn preferences_dialog(&self, cx: &Context<Self>) -> AnyElement {
        let Some(state) = &self.preferences else {
            return div().into_any_element();
        };
        let keyboard = state.keyboard;
        div()
            .id("settings-scrim")
            .absolute()
            .inset_0()
            .occlude()
            .bg(rgba(0x050a12a8))
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, w, cx| this.close_preferences(w, cx)),
            )
            .child(
                div()
                    .id("settings-panel")
                    .key_context("RoveSettings RoveModal")
                    .track_focus(&state.focus)
                    .on_action(
                        cx.listener(|this, _: &Dismiss, w, cx| this.close_preferences(w, cx)),
                    )
                    .on_action(cx.listener(move |this, _: &Section, _, cx| {
                        this.settings_section(!keyboard, cx)
                    }))
                    .on_action(cx.listener(|this, _: &Up, _, cx| this.settings_select(-1, cx)))
                    .on_action(cx.listener(|this, _: &Down, _, cx| this.settings_select(1, cx)))
                    .on_action(cx.listener(|this, _: &Left, _, cx| this.settings_adjust(-1, cx)))
                    .on_action(cx.listener(|this, _: &Right, _, cx| this.settings_adjust(1, cx)))
                    .on_action(cx.listener(|this, _: &Reset, _, cx| this.reset_shortcuts(cx)))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .w(px(642.))
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .font_family(crate::platform::MONO_FONT)
                    .text_size(px(12.))
                    .line_height(px(18.))
                    .text_color(rgb(TEXT))
                    .bg(rgb(PANEL))
                    .border_1()
                    .border_color(rgb(0x476479))
                    .rounded(px(2.))
                    .shadow_lg()
                    .child(heading(keyboard, cx))
                    .child(if keyboard {
                        self.keyboard_options(state, cx)
                    } else {
                        self.appearance_options(state, cx)
                    })
                    .child(self.settings_footer(keyboard, cx)),
            )
            .into_any_element()
    }
}
