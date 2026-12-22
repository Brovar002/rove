use super::*;
use crate::{
    icons::Icon,
    kit::{Tone, button, glyph, key},
    theme::rgb,
};
use gpui::{prelude::*, *};

const BASE: u32 = 0x101419;
const PANEL: u32 = 0x151b21;
const MUTED: u32 = 0x8293a1;
const TEXT: u32 = 0xd6e0e8;
const LINE: u32 = 0x303f4b;
const ACCENT: u32 = 0x62b5df;
const CURSOR: u32 = 0xc3dce8;
const INK: u32 = 0x14212a;
const WARN: u32 = 0xd8d6ba;

fn row() -> Div {
    div().flex().flex_none().items_center().gap_2()
}
fn spacer() -> Div {
    div().min_w_0().flex_1()
}
fn small(s: &'static str) -> Div {
    div().text_color(rgb(MUTED)).text_size(px(11.)).child(s)
}

impl Rove {
    pub(crate) fn macro_strip(&self, cx: &Context<Self>) -> AnyElement {
        let recording = self.automation.recording.as_ref();
        let label = if let Some(steps) = recording {
            text::recording(&steps.len())
        } else {
            text::playing(&self.automation.playing.unwrap_or_default())
        };
        row()
            .h(px(32.))
            .px_3()
            .bg(rgb(0x1b252e))
            .text_size(px(11.5))
            .child(glyph(
                if recording.is_some() {
                    Icon::Stop
                } else {
                    Icon::Play
                },
                WARN,
            ))
            .child(div().text_color(rgb(WARN)).child(label))
            .when(recording.is_some(), |v| {
                v.child(small(text::RECORD_HINT.get()))
            })
            .child(spacer())
            .child(
                button("macro-cancel", Tone::Quiet)
                    .child(text::CANCEL.get())
                    .child(key("Esc"))
                    .on_click(cx.listener(|this, _, _, cx| this.cancel_macro(cx))),
            )
            .when(recording.is_some(), |v| {
                v.child(
                    button("macro-save", Tone::Active)
                        .child(text::STOP_SAVE.get())
                        .child(key(hotkey!(macro_key, "R")))
                        .on_click(cx.listener(|this, _, w, cx| this.toggle_macro(w, cx))),
                )
            })
            .into_any_element()
    }
    pub(crate) fn user_commands_dialog(&self, w: &Window, cx: &Context<Self>) -> AnyElement {
        let d = self.automation.dialog.as_ref().unwrap();
        let book = &self.places.automation;
        let selected = book.commands.get(d.index);
        let list = d.mode == Mode::List;
        let edit = matches!(d.mode, Mode::Edit(_));
        let title = match d.mode {
            Mode::Edit(None) => text::NEW_TITLE.get(),
            Mode::Edit(Some(_)) => text::EDIT_TITLE.get(),
            _ => text::TITLE.get(),
        };
        let mut body = div().flex().flex_col().p_4().gap_3();
        if list {
            body = body.child(
                row()
                    .child(glyph(Icon::Play, ACCENT))
                    .child(div().child(if book.steps.is_empty() {
                        text::NO_RECORDING.get().into()
                    } else {
                        text::recorded(&book.steps.len())
                    }))
                    .child(spacer())
                    .child(
                        button("macro-start", Tone::Quiet)
                            .child(text::RECORD.get())
                            .child(key(hotkey!(macro_key, "R")))
                            .on_click(
                                cx.listener(|this, _, w, cx| this.dialog_macro(false, w, cx)),
                            ),
                    )
                    .when(!book.steps.is_empty(), |r| {
                        r.child(
                            button("macro-play", Tone::Quiet)
                                .child(text::PLAY.get())
                                .child(key(hotkey!(macro_key, "P")))
                                .on_click(
                                    cx.listener(|this, _, w, cx| this.dialog_macro(true, w, cx)),
                                ),
                        )
                        .child(
                            button("macro-clear", Tone::Quiet)
                                .child(text::CLEAR.get())
                                .on_click(cx.listener(|this, _, w, cx| {
                                    this.confirm_user_action(Mode::Clear, w, cx)
                                })),
                        )
                    }),
            );
            if book.commands.is_empty() {
                body = body.child(
                    div()
                        .py_4()
                        .bg(rgb(BASE))
                        .flex()
                        .flex_col()
                        .gap_1()
                        .items_center()
                        .child(text::START.get())
                        .child(div().text_color(rgb(ACCENT)).child("ls -lh {selected}")),
                );
            } else {
                body = body.child(
                    div()
                        .id("saved-rows")
                        .bg(rgb(BASE))
                        .max_h(px(216.))
                        .overflow_y_scroll()
                        .track_scroll(&d.scroll)
                        .children(book.commands.iter().enumerate().map(|(i, cmd)| {
                            let chosen = i == d.index;
                            row()
                                .id(("saved-row", i))
                                .px_3()
                                .h(px(36.))
                                .cursor_pointer()
                                .bg(rgb(if chosen { CURSOR } else { BASE }))
                                .text_color(rgb(if chosen { INK } else { TEXT }))
                                .when(!chosen, |e| e.hover(|e| e.bg(rgb(0x253441))))
                                .child(div().w(px(180.)).truncate().child(cmd.name.clone()))
                                .child(
                                    spacer()
                                        .truncate()
                                        .text_color(rgb(if chosen { INK } else { MUTED }))
                                        .child(cmd.template.clone()),
                                )
                                .on_click(cx.listener(move |this, ev: &gpui::ClickEvent, w, cx| {
                                    if let Some(d) = &mut this.automation.dialog {
                                        d.index = i;
                                        d.error = None;
                                        cx.notify();
                                    }
                                    if ev.click_count() == 2 {
                                        this.accept_user_command(w, cx);
                                    }
                                }))
                        })),
                );
            }
            body = body.child(small(text::REVIEW_HINT.get()));
        } else if edit {
            for (i, label) in [text::NAME.get(), text::TEMPLATE.get()]
                .into_iter()
                .enumerate()
            {
                let field = &d.fields[i];
                body = body.child(
                    div().flex().flex_col().gap_1().child(small(label)).child(
                        div()
                            .h(px(34.))
                            .px_2()
                            .flex()
                            .flex_col()
                            .justify_center()
                            .bg(rgb(BASE))
                            .border_1()
                            .border_color(rgb(if field.read(cx).focus_handle.is_focused(w) {
                                ACCENT
                            } else {
                                LINE
                            }))
                            .child(field.clone()),
                    ),
                );
            }
            for (slot, desc) in [
                ("{cwd}", text::CWD.get()),
                ("{item}", text::ITEM.get()),
                ("{selected}", text::SELECTED.get()),
                ("{other}", text::OTHER.get()),
            ] {
                body = body.child(
                    row()
                        .h(px(15.))
                        .child(div().w(px(106.)).text_color(rgb(ACCENT)).child(slot))
                        .child(desc),
                );
            }
            body = body
                .child(small(text::PLACEHOLDER_RULE.get()))
                .child(small(text::STORAGE_HINT.get()));
        } else {
            let warning = match d.mode {
                Mode::Delete => text::DELETE_CONFIRM.get(),
                Mode::Clear => text::CLEAR_CONFIRM.get(),
                _ => text::REPLACE_CONFIRM.get(),
            };
            body = body.child(div().text_color(rgb(WARN)).child(warning));
            if d.mode != Mode::Clear
                && let Some(cmd) = selected
            {
                body = body.child(div().truncate().child(cmd.name.clone()));
            }
        }
        let footer = row()
            .border_t_1()
            .border_color(rgb(LINE))
            .px_3()
            .h(px(48.))
            .when(list, |r| {
                r.child(
                    button("saved-new", Tone::Quiet)
                        .child(text::NEW.get())
                        .child(key(hotkey!(primary, "N")))
                        .on_click(
                            cx.listener(|this, _, w, cx| this.edit_user_command(true, w, cx)),
                        ),
                )
                .when(selected.is_some(), |r| {
                    r.child(
                        button("saved-edit", Tone::Quiet)
                            .child(text::EDIT.get())
                            .child(key(hotkey!(primary, "E")))
                            .on_click(
                                cx.listener(|this, _, w, cx| this.edit_user_command(false, w, cx)),
                            ),
                    )
                    .child(
                        button("saved-remove", Tone::Quiet)
                            .child(text::DELETE.get())
                            .child(key(hotkey!("⌘", "Ctrl+Shift+", "⌫")))
                            .on_click(cx.listener(|this, _, w, cx| {
                                this.confirm_user_action(Mode::Delete, w, cx)
                            })),
                    )
                })
            })
            .when(!list, |r| {
                r.child(
                    button("saved-cancel", Tone::Quiet)
                        .child(text::CANCEL.get())
                        .on_click(cx.listener(|this, _, w, cx| this.back_user_commands(w, cx))),
                )
            })
            .child(spacer())
            .when(!list || selected.is_some(), |r| {
                r.child(
                    button(
                        "saved-accept",
                        if matches!(d.mode, Mode::Delete | Mode::Clear) {
                            Tone::Danger
                        } else {
                            Tone::Primary
                        },
                    )
                    .child(match d.mode {
                        Mode::Edit(_) => text::SAVE.get(),
                        Mode::Delete => text::DELETE.get(),
                        Mode::Clear => text::CLEAR.get(),
                        Mode::Replace => text::REPLACE.get(),
                        Mode::List => text::INSERT.get(),
                    })
                    .child(if edit { hotkey!(primary, "S") } else { "↵" })
                    .on_click(cx.listener(|this, _, w, cx| this.accept_user_command(w, cx))),
                )
            });
        div()
            .id("saved-overlay")
            .absolute()
            .inset_0()
            .occlude()
            .bg(rgba(0x060b12ab))
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, w, cx| this.back_user_commands(w, cx)),
            )
            .child(
                div()
                    .id("saved-dialog")
                    .w(px(680.))
                    .bg(rgb(PANEL))
                    .text_color(rgb(TEXT))
                    .rounded(px(3.))
                    .border_1()
                    .border_color(rgb(0x476479))
                    .flex()
                    .flex_col()
                    .shadow_lg()
                    .text_size(px(12.))
                    .line_height(px(19.))
                    .track_focus(&d.focus)
                    .key_context("RoveSaved RoveModal")
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_action(
                        cx.listener(|this, _: &Cancel, w, cx| this.back_user_commands(w, cx)),
                    )
                    .on_action(
                        cx.listener(|this, _: &Accept, w, cx| this.accept_user_command(w, cx)),
                    )
                    .on_action(
                        cx.listener(|this, _: &New, w, cx| this.edit_user_command(true, w, cx)),
                    )
                    .on_action(
                        cx.listener(|this, _: &Edit, w, cx| this.edit_user_command(false, w, cx)),
                    )
                    .on_action(
                        cx.listener(|this, _: &Record, w, cx| this.dialog_macro(false, w, cx)),
                    )
                    .on_action(cx.listener(|this, _: &Play, w, cx| this.dialog_macro(true, w, cx)))
                    .on_action(cx.listener(|this, _: &Remove, w, cx| {
                        this.confirm_user_action(Mode::Delete, w, cx)
                    }))
                    .on_action(cx.listener(|this, _: &Field, w, cx| this.switch_user_field(w, cx)))
                    .on_action(cx.listener(|this, _: &Save, w, cx| this.save_user_command(w, cx)))
                    .on_action(cx.listener(|this, _: &Prev, _, cx| this.choose_command(-1, cx)))
                    .on_action(cx.listener(|this, _: &Next, _, cx| this.choose_command(1, cx)))
                    .child(
                        row()
                            .px_4()
                            .bg(rgb(BASE))
                            .h(px(42.))
                            .child(glyph(Icon::Terminal, ACCENT))
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_size(px(13.))
                                    .child(title),
                            )
                            .child(spacer())
                            .child(
                                button("saved-close", Tone::Quiet)
                                    .child(key("Esc"))
                                    .child(glyph(Icon::Close, MUTED))
                                    .on_click(
                                        cx.listener(|this, _, w, cx| {
                                            this.back_user_commands(w, cx)
                                        }),
                                    ),
                            ),
                    )
                    .child(body)
                    .when_some(d.error, |v, msg| {
                        v.child(div().px_4().pb_2().text_color(rgb(0xf49e9a)).child(msg))
                    })
                    .child(footer),
            )
            .into_any_element()
    }
}
