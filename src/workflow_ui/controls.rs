//! One disclosure for both local and SFTP transfers. Each dialog starts
//! clean unless the user explicitly reviews an existing request from F12.
use super::{ACCENT, BASE, DETAIL, GREEN, LINE, MUTED, SOFT, TEXT};
use crate::{
    app::Rove,
    input::{InputEvent, TextInput},
    kit::key,
    theme::rgb,
    tr::transfer_controls as text,
    transfer_options::Options,
};
use gpui::{prelude::*, *};

actions!(
    rove_options,
    [Expand, ToggleSkip, ToggleResume, Next, Previous]
);
pub(crate) fn init(cx: &mut App) {
    let context = Some("RoveOptions");
    cx.bind_keys([
        KeyBinding::new("alt-o", Expand, context),
        KeyBinding::new("alt-i", ToggleSkip, context),
        KeyBinding::new("alt-r", ToggleResume, context),
        KeyBinding::new("tab", Next, context),
        KeyBinding::new("shift-tab", Previous, context),
    ]);
}

pub(crate) fn bind(element: Stateful<Div>, cx: &Context<Rove>) -> Stateful<Div> {
    element
        .on_action(cx.listener(|this, _: &Expand, w, cx| this.toggle_options(w, cx)))
        .on_action(cx.listener(|this, _: &ToggleSkip, _, cx| this.toggle_transfer(false, cx)))
        .on_action(cx.listener(|this, _: &ToggleResume, _, cx| this.toggle_transfer(true, cx)))
        .on_action(cx.listener(|this, _: &Next, w, cx| this.step_option(false, w, cx)))
        .on_action(cx.listener(|this, _: &Previous, w, cx| this.step_option(true, w, cx)))
}

pub(crate) struct Controls {
    fields: [Entity<TextInput>; 2],
    pub(crate) expanded: bool,
    pub(super) invalid: Option<usize>,
    skip: bool,
    resume: Option<bool>,
    _subscriptions: Vec<Subscription>,
}

impl Controls {
    pub(crate) fn new(
        options: Options,
        can_resume: bool,
        w: &mut Window,
        cx: &mut Context<Rove>,
    ) -> Self {
        let (include, exclude) = options.patterns();
        let fields = [("*.rs; *.toml", include), ("target; .git; *.tmp", exclude)].map(
            |(example, value)| {
                cx.new(|cx| {
                    let mut field = TextInput::new(example, cx);
                    field.set_text(value, cx);
                    field
                })
            },
        );
        let subscriptions = fields
            .iter()
            .map(|field| {
                cx.subscribe_in(field, w, |this, _, event, w, cx| {
                    if this.has_conflict() {
                        return;
                    }
                    let server = this.remote.is_open();
                    match event {
                        InputEvent::Submitted(_) if server => this.run_remote(w, cx),
                        InputEvent::Cancelled if server => this.dismiss_remote(w, cx),
                        InputEvent::Submitted(_) => this.confirm_operation(w, cx),
                        InputEvent::Cancelled => this.dismiss_operation(w, cx),
                        InputEvent::Changed(_) => {
                            if let Some(controls) = this.transfer_controls.as_mut() {
                                controls.invalid = None;
                            }
                            if server {
                                this.clear_transfer_error();
                            } else {
                                this.operation_error = None;
                            }
                            cx.notify();
                        }
                    }
                })
            })
            .collect();
        Self {
            fields,
            invalid: None,
            expanded: options.filtered() || options.skip_identical || options.resume,
            skip: options.skip_identical,
            resume: can_resume.then_some(options.resume),
            _subscriptions: subscriptions,
        }
    }

    pub(crate) fn read(&mut self, w: &mut Window, cx: &App) -> Result<Options, String> {
        Options::new(
            &self.fields[0].read(cx).text(),
            &self.fields[1].read(cx).text(),
            self.skip,
            self.resume == Some(true),
        )
        .map_err(|error| {
            self.expanded = true;
            self.invalid = Some(error.field);
            self.fields[error.field].read(cx).focus_handle.focus(w);
            error.message
        })
    }

    pub(crate) fn view(&self, moving: bool, window: &Window, cx: &Context<Rove>) -> Div {
        let mut active = Vec::new();
        if self
            .fields
            .iter()
            .any(|field| !field.read(cx).text().trim().is_empty())
        {
            active.push(text::FILTERED.get());
        }
        if self.skip {
            active.push(text::SKIP.get());
        }
        let resume = self.resume == Some(true);
        if resume {
            active.push(text::RESUME.get());
        }
        let toggle = |is_resume: bool,
                      checked: bool,
                      title: &'static str,
                      shortcut: &'static str| {
            div()
                .id(if is_resume { "opt-resume" } else { "opt-skip" })
                .flex()
                .gap_2()
                .items_center()
                .h(px(26.))
                .px_1()
                .cursor_pointer()
                .hover(|d| d.bg(rgb(SOFT)))
                .child(
                    div()
                        .text_color(rgb(if checked { GREEN } else { MUTED }))
                        .child(if checked { "[×]" } else { "[ ]" }),
                )
                .child(
                    div()
                        .text_color(rgb(if checked { TEXT } else { DETAIL }))
                        .child(title),
                )
                .child(key(shortcut))
                .on_click(cx.listener(move |this, _, _, cx| this.toggle_transfer(is_resume, cx)))
        };
        let row = div()
            .id("transfer-options")
            .flex()
            .items_center()
            .gap_2()
            .h(px(24.))
            .cursor_pointer()
            .text_color(rgb(ACCENT))
            .hover(|d| d.bg(rgb(SOFT)))
            .child(if self.expanded { "▾" } else { "▸" })
            .child(text::OPTIONS.get())
            .child(key(hotkey!(option, "O")))
            .child(div().flex_1())
            .when(!self.expanded, |row| {
                row.child(
                    div()
                        .text_color(rgb(GREEN))
                        .text_size(px(11.))
                        .child(active.join("  ·  ")),
                )
            })
            .on_click(cx.listener(|this, _, w, cx| this.toggle_options(w, cx)));
        let body = div()
            .flex()
            .flex_col()
            .gap_1()
            .text_size(px(12.))
            .child(row);
        if !self.expanded {
            return body;
        }
        let hint = if resume {
            text::RESUME_HINT.get()
        } else if moving {
            text::MOVE_HINT.get()
        } else {
            text::MASK_HINT.get()
        };
        body.child(
            div().flex().gap_3().children(
                self.fields
                    .iter()
                    .zip([text::INCLUDE.get(), text::EXCLUDE.get()])
                    .enumerate()
                    .map(|(index, (field, caption))| {
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(rgb(DETAIL))
                                    .child(caption),
                            )
                            .child(
                                div()
                                    .p(px(3.))
                                    .bg(rgb(BASE))
                                    .border_1()
                                    .border_color(rgb(LINE))
                                    .when(field.read(cx).focus_handle.is_focused(window), |d| {
                                        d.border_color(rgb(ACCENT))
                                    })
                                    .when(self.invalid == Some(index), |d| {
                                        d.border_color(rgb(super::RED))
                                    })
                                    .child(field.clone()),
                            )
                    }),
            ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_4()
                .child(toggle(
                    false,
                    self.skip,
                    text::SKIP.get(),
                    hotkey!(option, "I"),
                ))
                .when(self.resume.is_some(), |d| {
                    d.child(toggle(
                        true,
                        resume,
                        text::RESUME.get(),
                        hotkey!(option, "R"),
                    ))
                }),
        )
        .child(div().text_size(px(11.)).text_color(rgb(DETAIL)).child(hint))
    }
}

impl Rove {
    fn toggle_options(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(options) = self.transfer_controls.as_mut() else {
            return;
        };
        options.expanded = !options.expanded;
        if options.expanded {
            options.fields[0].read(cx).focus_handle.focus(w);
        } else if self.remote.is_open() {
            self.remote.focus.focus(w);
        } else if self
            .operation_draft
            .as_ref()
            .is_some_and(|d| d.restored.is_some())
        {
            self.dialog_focus.focus(w);
        } else {
            self.operation_input.read(cx).focus_handle.focus(w);
        }
        cx.notify();
    }

    fn step_option(&mut self, back: bool, w: &mut Window, cx: &mut Context<Self>) {
        let Some(options) = self.transfer_controls.as_ref() else {
            return;
        };
        if !options.expanded {
            self.toggle_options(w, cx);
            return;
        }
        let main = if self.remote.is_open() {
            &self.remote.focus
        } else if self
            .operation_draft
            .as_ref()
            .is_some_and(|d| d.restored.is_some())
        {
            &self.dialog_focus
        } else {
            &self.operation_input.read(cx).focus_handle
        };
        let cycle = [
            main,
            &options.fields[0].read(cx).focus_handle,
            &options.fields[1].read(cx).focus_handle,
        ];
        let current = cycle.iter().position(|f| f.is_focused(w)).unwrap_or(0);
        cycle[(current + if back { 2 } else { 1 }) % 3].focus(w);
        cx.notify();
    }

    fn toggle_transfer(&mut self, resume: bool, cx: &mut Context<Self>) {
        let Some(options) = self.transfer_controls.as_mut() else {
            return;
        };
        if resume {
            let Some(flag) = &mut options.resume else {
                return;
            };
            *flag = !*flag;
        } else {
            options.skip = !options.skip;
        }
        options.expanded = true;
        cx.notify();
    }
}
