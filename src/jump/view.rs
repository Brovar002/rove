use super::{Accept, Close, Mode, Next, Prev, Remove, Rove, Target, tr};
use crate::theme::rgb;
use gpui::{prelude::*, *};
const MUTED: u32 = 0x8c9fad;
const BLUE: u32 = 0x69b7e3;
const LINE: u32 = 0x2d3e4c;
const BACK: u32 = 0x151b21;

impl Rove {
    fn step_jump(&mut self, delta: isize, cx: &mut Context<Self>) {
        if let Some(state) = &mut self.launcher {
            state.index = state
                .index
                .saturating_add_signed(delta)
                .min(state.rows.len().saturating_sub(1));
            state.scroll.scroll_to_item(state.index);
            cx.notify();
        }
    }
    pub fn jump_overlay(&self, height: Pixels, cx: &Context<Self>) -> AnyElement {
        let state = self.launcher.as_ref().unwrap();
        let (title, keys) = match state.mode {
            Mode::Files => (
                tr::common::QUICK_OPEN.get(),
                tr::navigation::QUICK_OPEN_KEYS.get(),
            ),
            Mode::Places => (
                tr::navigation::PLACES.get(),
                tr::navigation::PLACES_KEYS.get(),
            ),
            Mode::Save => (
                tr::navigation::SAVE_WORKSPACE.get(),
                tr::navigation::SAVE_WORKSPACE_KEYS.get(),
            ),
            Mode::Language => (
                tr::common::LANGUAGE.get(),
                tr::navigation::LANGUAGE_KEYS.get(),
            ),
        };
        let details = match state.mode {
            Mode::Files => crate::files::compact_path(&state.root, Some(&self.home)),
            Mode::Places => tr::navigation::FOLDERS_AND_WORKSPACES.get().into(),
            Mode::Save => self.panes.each_ref().map(|p| p.tab().title()).join("  ⇄  "),
            Mode::Language => tr::navigation::INTERFACE_LANGUAGE.get().into(),
        };
        div()
            .id("jump-scrim")
            .absolute()
            .inset_0()
            .bg(rgba(0x080e1599))
            .occlude()
            .flex()
            .justify_center()
            .items_start()
            .pt(px(82.))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, w, cx| this.close_jump(w, cx)),
            )
            .child(
                div()
                    .id("jump-dialog")
                    .key_context("RoveJump RoveModal")
                    .on_action(cx.listener(|this, _: &Prev, _, cx| this.step_jump(-1, cx)))
                    .on_action(cx.listener(|this, _: &Next, _, cx| this.step_jump(1, cx)))
                    .on_action(cx.listener(|this, _: &Close, w, cx| this.close_jump(w, cx)))
                    .on_action(cx.listener(|this, _: &Remove, _, cx| this.remove_place(cx)))
                    .on_action(cx.listener(|this, _: &Accept, w, cx| this.accept_jump(true, w, cx)))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .w(px(if state.mode == Mode::Language {
                        460.
                    } else {
                        680.
                    }))
                    .border_1()
                    .border_color(rgb(0x476479))
                    .rounded(px(2.))
                    .flex()
                    .flex_col()
                    .bg(rgb(BACK))
                    .shadow_lg()
                    .overflow_hidden()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .px_3()
                            .h(px(32.))
                            .bg(rgb(0x1b252e))
                            .border_b_1()
                            .border_color(rgb(LINE))
                            .child(div().flex_none().text_color(rgb(BLUE)).child(title))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(11.))
                                    .text_color(rgb(MUTED))
                                    .child(details),
                            )
                            .child(
                                div()
                                    .id("jump-close")
                                    .text_color(rgb(MUTED))
                                    .cursor_pointer()
                                    .hover(|s| s.text_color(rgb(BLUE)))
                                    .child("Esc")
                                    .on_click(cx.listener(|this, _, w, cx| this.close_jump(w, cx))),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .px_3()
                            .gap_2()
                            .items_center()
                            .h(px(40.))
                            .border_b_1()
                            .border_color(rgb(LINE))
                            .child(div().text_color(rgb(BLUE)).child("›"))
                            .child(div().flex_1().min_w_0().child(state.input.clone())),
                    )
                    .when(state.mode != Mode::Save, |v| {
                        v.child(
                            div()
                                .id("jump-items")
                                .max_h((height - px(235.)).min(px(420.)))
                                .overflow_y_scroll()
                                .track_scroll(&state.scroll)
                                .when(state.rows.is_empty(), |el| {
                                    el.child(div().px_3().py_2().text_color(rgb(MUTED)).child(
                                        if state.mode == Mode::Files && state.message.is_empty() {
                                            tr::navigation::SEARCHING.get()
                                        } else {
                                            tr::common::NO_MATCHES.get()
                                        },
                                    ))
                                })
                                .children(state.rows.iter().enumerate().map(|(i, row)| {
                                    let active = state.index == i;
                                    let tone = if active { 0x14212a } else { MUTED };
                                    let removable = matches!(
                                        row.target,
                                        Target::Bookmark(_) | Target::Workspace(_)
                                    );
                                    div()
                                        .id(("jump-item", i))
                                        .h(px(30.))
                                        .px_3()
                                        .flex()
                                        .items_center()
                                        .gap_3()
                                        .cursor_pointer()
                                        .bg(rgb(if active { 0xc3dce8 } else { BACK }))
                                        .text_color(rgb(if active { 0x14212a } else { 0xd6e0e8 }))
                                        .when(!active, |v| v.hover(|s| s.bg(rgb(0x253441))))
                                        .child(
                                            div()
                                                .w(px(25.))
                                                .flex_none()
                                                .text_size(px(11.))
                                                .text_color(rgb(if active { tone } else { BLUE }))
                                                .child(row.tag),
                                        )
                                        .child(
                                            div()
                                                .max_w(px(335.))
                                                .truncate()
                                                .child(row.name.clone()),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .text_right()
                                                .truncate()
                                                .text_color(rgb(tone))
                                                .text_size(px(11.))
                                                .child(row.detail.clone()),
                                        )
                                        .when(removable, |v| {
                                            v.child(
                                                div()
                                                    .id(("remove-place", i))
                                                    .text_color(rgb(tone))
                                                    .px_1()
                                                    .child("×")
                                                    .on_click(cx.listener(
                                                        move |this, _, _, cx| {
                                                            cx.stop_propagation();
                                                            if let Some(s) = &mut this.launcher {
                                                                s.index = i;
                                                            }
                                                            this.remove_place(cx);
                                                        },
                                                    )),
                                            )
                                        })
                                        .on_click(cx.listener(move |this, _, w, cx| {
                                            if let Some(s) = &mut this.launcher {
                                                s.index = i;
                                            }
                                            this.accept_jump(false, w, cx);
                                        }))
                                })),
                        )
                    })
                    .child(
                        div()
                            .px_3()
                            .flex()
                            .items_center()
                            .gap_2()
                            .h(px(32.))
                            .text_color(rgb(MUTED))
                            .text_size(px(11.))
                            .border_t_1()
                            .border_color(rgb(LINE))
                            .child(
                                div()
                                    .flex_1()
                                    .truncate()
                                    .text_color(rgb(if state.mode == Mode::Files {
                                        MUTED
                                    } else {
                                        0xe8a792
                                    }))
                                    .child(state.message.clone()),
                            )
                            .child(
                                div()
                                    .id("jump-accept")
                                    .cursor_pointer()
                                    .hover(|s| s.text_color(rgb(BLUE)))
                                    .child(keys)
                                    .on_click(
                                        cx.listener(|this, _, w, cx| {
                                            this.accept_jump(false, w, cx)
                                        }),
                                    ),
                            ),
                    ),
            )
            .into_any_element()
    }
}
