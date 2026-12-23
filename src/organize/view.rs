use super::*;
use crate::{
    icons::Icon,
    kit::{Tip, Tone, button, glyph, key},
    theme::rgb,
    tr::{bulk, common},
    workflow_ui::{clean, paths},
};
use std::ops::Range;

const BASE: u32 = 0x101419;
const PANEL: u32 = 0x151b21;
const EDGE: u32 = 0x303f4b;
const SOFT: u32 = 0x24313b;
const TEXT: u32 = 0xd6e0e8;
const DIM: u32 = 0x8293a1;
const ACCENT: u32 = 0x62b5df;
const CURSOR: u32 = 0xc3dce8;
const INK: u32 = 0x14212a;
const GOLD: u32 = 0xd8d6ba;
const RED: u32 = 0xf09c93;
const HEIGHT: f32 = 26.;

impl Organizer {
    fn control(
        &self,
        id: &'static str,
        action: Intent,
        caption: &'static str,
        tone: Tone,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        button(id, tone)
            .child(caption)
            .when(tone != Tone::Disabled, |v| {
                v.on_click(cx.listener(move |this, _, w, cx| this.handle(action, w, cx)))
            })
    }

    fn header(&self, cx: &Context<Self>) -> Div {
        div()
            .h(px(50.))
            .flex_none()
            .pl(px(crate::platform::TITLEBAR_INSET))
            .pr_3()
            .pb_2()
            .flex()
            .gap_3()
            .items_end()
            .bg(rgb(BASE))
            .child(
                div()
                    .h(px(28.))
                    .flex()
                    .gap_2()
                    .items_center()
                    .text_size(px(14.))
                    .font_weight(FontWeight::MEDIUM)
                    .child(glyph(Icon::FolderPlus, ACCENT))
                    .child(tr::TITLE.get()),
            )
            .child(
                div()
                    .h(px(28.))
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .window_control_area(WindowControlArea::Drag)
                    .child(
                        paths::label("organization-base", clean(&self.root), 62)
                            .text_color(rgb(DIM)),
                    ),
            )
            .child(self.control(
                "org-close",
                Intent::Close,
                if self.applying {
                    common::CANCEL_HINT.get()
                } else {
                    common::CLOSE_HINT.get()
                },
                Tone::Quiet,
                cx,
            ))
    }

    fn field(
        &self,
        index: usize,
        caption: &'static str,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let field = &self.fields[index];
        let focus = field.read(cx).focus_handle.is_focused(window);
        div()
            .min_w_0()
            .h(px(30.))
            .border_1()
            .border_color(rgb(if focus { ACCENT } else { EDGE }))
            .flex()
            .items_center()
            .bg(rgb(PANEL))
            .child(
                div()
                    .pl_2()
                    .flex_none()
                    .text_size(px(11.))
                    .text_color(rgb(if focus { ACCENT } else { DIM }))
                    .child(caption),
            )
            .child({
                let value = (index == 1 && !focus).then(|| field.read(cx).text());
                div()
                    .relative()
                    .min_w_0()
                    .flex_1()
                    .child(field.clone())
                    .when_some(value.filter(|v| v.chars().count() > 25), |el, value| {
                        // Show recognizable mask prefixes instead of the editor's scroll offset.
                        let first = value
                            .split([',', ';'])
                            .take(3)
                            .map(str::trim)
                            .collect::<Vec<_>>()
                            .join(", ");
                        let short =
                            if first.chars().count() <= 21 && value.split([',', ';']).count() > 3 {
                                format!("{first}, …")
                            } else {
                                crate::ui::navigation::fit_name(&value, 24)
                            };
                        el.child(
                            div()
                                .id("mask-summary")
                                .absolute()
                                .inset_0()
                                .occlude()
                                .bg(rgb(PANEL))
                                .pl_1()
                                .cursor(CursorStyle::IBeam)
                                .flex()
                                .items_center()
                                .child(short)
                                .hoverable_tooltip(move |_, cx| {
                                    cx.new(|_| Tip(value.replace([',', ';'], ", ").into()))
                                        .into()
                                })
                                .on_click(cx.listener(|this, _, w, cx| {
                                    let input = &this.fields[1];
                                    input.read(cx).focus_handle.focus(w);
                                    input.update(cx, |field, cx| field.select_contents(cx));
                                    cx.notify();
                                })),
                        )
                    })
            })
    }
    fn toolbar(&self, window: &Window, cx: &Context<Self>) -> Div {
        let options = Layout::CHOICES;
        let shortcut = [
            hotkey!(option, "1"),
            hotkey!(option, "2"),
            hotkey!(option, "3"),
            hotkey!(option, "4"),
        ];
        div()
            .flex_none()
            .flex()
            .flex_col()
            .px_3()
            .py_2()
            .gap_2()
            .bg(rgb(PANEL))
            .border_y_1()
            .border_color(rgb(EDGE))
            .child(
                div()
                    .flex()
                    .gap_1()
                    .items_center()
                    .children(options.into_iter().enumerate().map(|(i, choice)| {
                        button(
                            ("org-layout", i),
                            if self.layout == Some(choice) {
                                Tone::Active
                            } else {
                                Tone::Quiet
                            },
                        )
                        .child(key(shortcut[i]))
                        .child(choice.label())
                        .on_click(cx.listener(move |this, _, w, cx| {
                            this.handle(Intent::Choose(choice), w, cx)
                        }))
                    }))
                    .child(div().flex_1())
                    .child(
                        self.control("org-rules", Intent::Rules, tr::SAVED.get(), Tone::Quiet, cx)
                            .child(key(hotkey!(primary, "P"))),
                    )
                    .child(
                        self.control(
                            "org-save",
                            Intent::Save,
                            tr::SAVE.get(),
                            if self.plan.is_some() {
                                Tone::Standard
                            } else {
                                Tone::Disabled
                            },
                            cx,
                        )
                        .child(key(hotkey!(primary, "S"))),
                    ),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(self.field(0, tr::RULE.get(), window, cx).flex_1())
                    .child(
                        self.field(1, tr::MASK.get(), window, cx)
                            .w(px(288.))
                            .flex_none(),
                    ),
            )
            .child(
                div()
                    .id("org-field-hint")
                    .text_size(px(11.))
                    .line_height(px(17.))
                    .text_color(rgb(DIM))
                    .child(tr::RULE_HELP.get())
                    .tooltip(|_, cx| cx.new(|_| Tip(tr::PATH_HINT.get().into())).into()),
            )
    }
    fn labels(&self) -> Div {
        div()
            .h(px(29.))
            .flex_none()
            .flex()
            .items_center()
            .text_size(px(11.))
            .text_color(rgb(DIM))
            .border_b_1()
            .border_color(rgb(SOFT))
            .child(div().w(px(42.)).text_center().child("✓"))
            .child(div().flex_1().px_2().child(bulk::CURRENT.get()))
            .child(div().w(px(40.)))
            .child(div().flex_1().px_2().child(tr::DESTINATION.get()))
            .child(div().w(px(155.)).px_2().child(tr::ACTION.get()))
    }

    fn line(&self, line: usize, columns: usize, cx: &Context<Self>) -> Stateful<Div> {
        let id = ("organize-row", line);
        let base = div()
            .id(id)
            .w_full()
            .h(px(HEIGHT))
            .flex()
            .items_center()
            .cursor_pointer();
        let Some(plan) = &self.plan else {
            return base;
        };
        let Some(row) = self.lines.get(line) else {
            return base;
        };
        let generation = self.pending.clone();
        match *row {
            Line::Folder(start, end) => {
                let parent = plan.rows[start]
                    .target
                    .parent()
                    .map(clean)
                    .unwrap_or_else(|| bulk::CHECK.get().into());
                base.px_3()
                    .gap_2()
                    .bg(rgb(0x1b252e))
                    .text_color(rgb(ACCENT))
                    .hover(|v| v.bg(rgb(0x223542)))
                    .child(glyph(Icon::Folder, ACCENT))
                    .child(div().flex_1().min_w_0().child(paths::label(
                        ("organized-folder", start),
                        parent,
                        columns * 2,
                    )))
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(rgb(DIM))
                            .child(tr::matched(&(end - start))),
                    )
                    .on_click(cx.listener(move |this, _, w, cx| {
                        if !Arc::ptr_eq(&generation, &this.pending) {
                            return;
                        }
                        this.cursor = start;
                        this.focus_handle.focus(w);
                        this.toggle(start, end, cx);
                    }))
            }
            Line::File(index) => {
                let row = &plan.rows[index];
                let marked = self.marks[index];
                let active = self.cursor == index;
                let conflict = row.problem.is_some();
                let color = if active {
                    INK
                } else if conflict {
                    RED
                } else if marked {
                    TEXT
                } else {
                    DIM
                };
                let status = if conflict {
                    row.problem.unwrap_or_default()
                } else if !marked {
                    tr::UNCHANGED.get()
                } else if row.fallback && row.unknown_format {
                    crate::tr::file_fixes::UNKNOWN_FORMAT.get()
                } else if row.fallback {
                    tr::FALLBACK.get()
                } else {
                    tr::MOVE.get()
                };
                let leaf = row
                    .target
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                base.bg(rgb(if active { CURSOR } else { PANEL }))
                    .text_color(rgb(color))
                    .when(!active, |v| v.hover(|v| v.bg(rgb(0x253441))))
                    .child(
                        div()
                            .w(px(42.))
                            .flex_none()
                            .text_center()
                            .text_color(rgb(if active || conflict {
                                color
                            } else if marked {
                                ACCENT
                            } else {
                                DIM
                            }))
                            .child(if conflict {
                                " ! "
                            } else if marked {
                                "[×]"
                            } else {
                                "[ ]"
                            }),
                    )
                    .child(div().flex_1().min_w_0().px_2().child(paths::label(
                        ("org-current", index),
                        row.source.clone(),
                        columns,
                    )))
                    .child(div().w(px(40.)).flex_none().text_center().child(if marked {
                        "→"
                    } else {
                        "·"
                    }))
                    .child(div().flex_1().min_w_0().px_2().child(paths::label(
                        ("org-leaf", index),
                        leaf,
                        columns,
                    )))
                    .child(
                        div()
                            .w(px(155.))
                            .flex_none()
                            .px_2()
                            .truncate()
                            .text_size(px(11.))
                            .text_color(rgb(if active || conflict {
                                color
                            } else if marked && row.fallback {
                                GOLD
                            } else if marked {
                                ACCENT
                            } else {
                                DIM
                            }))
                            .child(status),
                    )
                    .on_click(cx.listener(move |this, _, w, cx| {
                        if !Arc::ptr_eq(&generation, &this.pending) {
                            return;
                        }
                        this.cursor = index;
                        this.focus_handle.focus(w);
                        this.toggle(index, index + 1, cx);
                    }))
            }
        }
    }

    fn summary(&self) -> String {
        if self.applying {
            return tr::APPLYING.get().into();
        }
        if let Some(err) = &self.error {
            return err.clone();
        }
        if let Some(plan) = &self.plan {
            return tr::Summary {
                marked: &self.marked,
                blocked: &plan.conflicts,
                filtered: &plan.filtered,
            }
            .render();
        }
        tr::CHECKING.get().into()
    }
    fn footer(&self, cx: &Context<Self>) -> Div {
        let current = self.plan.as_ref().and_then(|p| p.rows.get(self.cursor));
        let retry = self.error.is_some();
        let tone = if self.marked > 0 && !self.applying && !retry {
            Tone::Primary
        } else {
            Tone::Disabled
        };
        div()
            .flex_none()
            .flex()
            .flex_col()
            .child(
                div()
                    .h(px(27.))
                    .px_3()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_size(px(11.))
                    .text_color(rgb(DIM))
                    .when_some(current, |v, row| {
                        v.child(
                            div().flex_1().min_w_0().child(
                                paths::label(
                                    "org-final-path",
                                    row.problem
                                        .map_or_else(|| clean(&row.target), str::to_owned),
                                    if self.fallback > 0 { 42 } else { 104 },
                                )
                                .text_color(rgb(if row.problem.is_some() { RED } else { DIM })),
                            ),
                        )
                    })
                    .when(self.fallback > 0, |v| {
                        v.child(
                            div()
                                .text_color(rgb(GOLD))
                                .child(tr::fallback_notice(&self.fallback)),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .h(px(44.))
                    .border_t_1()
                    .border_color(rgb(EDGE))
                    .px_3()
                    .bg(rgb(PANEL))
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .text_size(px(11.5))
                            .text_color(rgb(if retry { RED } else { TEXT }))
                            .child(paths::label("org-summary", self.summary(), 68)),
                    )
                    .when(!retry, |v| {
                        v.child(
                            self.control(
                                "org-all",
                                Intent::ToggleAll,
                                tr::ALL_HINT.get(),
                                Tone::Quiet,
                                cx,
                            )
                            .child(key(hotkey!(primary, "A"))),
                        )
                        .child(
                            self.control(
                                "org-toggle",
                                Intent::Toggle,
                                tr::MARK.get(),
                                Tone::Quiet,
                                cx,
                            )
                            .child(key("Space")),
                        )
                    })
                    .when(retry, |v| {
                        v.child(
                            self.control(
                                "org-refresh",
                                Intent::Refresh,
                                tr::REFRESH.get(),
                                Tone::Standard,
                                cx,
                            )
                            .child(key(hotkey!(primary, "R"))),
                        )
                    })
                    .child(
                        self.control("org-review", Intent::Review, tr::CHECK.get(), tone, cx)
                            .child(hotkey!(primary, "↵")),
                    ),
            )
    }

    fn modal(&self, window: &Window, cx: &Context<Self>) -> Div {
        let selecting = self.popup == Popup::List;
        let disabled = selecting && self.presets.is_empty();
        let (title, action) = match self.popup {
            Popup::List => (tr::SAVED.get().into(), tr::LOAD.get()),
            Popup::Remove => (tr::FORGET.get().into(), tr::FORGET.get()),
            Popup::Save => (tr::SAVE.get().into(), tr::SAVE.get()),
            _ => (tr::confirm(&self.marked), tr::DO_MOVE.get()),
        };
        let panel = div()
            .w(px(584.))
            .flex()
            .flex_col()
            .bg(rgb(PANEL))
            .shadow_lg()
            .border_1()
            .border_color(rgb(EDGE))
            .child(
                div()
                    .h(px(43.))
                    .px_4()
                    .flex()
                    .items_center()
                    .text_size(px(14.))
                    .bg(rgb(0x1b252e))
                    .text_color(rgb(ACCENT))
                    .child(title),
            )
            .child(div().p_4().flex().flex_col().gap_2().map(|body| {
                match self.popup {
                    Popup::Save => body
                        .child(self.field(2, tr::RULE_NAME.get(), window, cx))
                        .child(
                            div()
                                .text_color(rgb(if self.save_error { RED } else { DIM }))
                                .child(if self.save_error {
                                    tr::RULE_LIMIT.get()
                                } else {
                                    tr::SAVE_HINT.get()
                                }),
                        ),
                    Popup::List if disabled => {
                        body.child(div().text_color(rgb(DIM)).child(tr::NO_SAVED.get()))
                    }
                    Popup::List => body.child(
                        uniform_list(
                            "org-rule-list",
                            self.presets.len(),
                            cx.processor(|this, range: Range<usize>, _, cx| {
                                range
                                    .map(|index| {
                                        let rule = &this.presets[index];
                                        let active = this.rule_cursor == index;
                                        div()
                                            .id(("org-rule", index))
                                            .w_full()
                                            .flex()
                                            .items_center()
                                            .h(px(34.))
                                            .px_2()
                                            .gap_3()
                                            .cursor_pointer()
                                            .bg(rgb(if active { CURSOR } else { BASE }))
                                            .text_color(rgb(if active { INK } else { TEXT }))
                                            .child(
                                                div()
                                                    .w(px(170.))
                                                    .truncate()
                                                    .child(rule.name.clone()),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .truncate()
                                                    .child(rule.pattern.clone()),
                                            )
                                            .on_click(cx.listener(
                                                move |this, event: &ClickEvent, w, cx| {
                                                    this.rule_cursor = index;
                                                    if event.click_count() == 2 {
                                                        this.handle(Intent::Enter, w, cx);
                                                    }
                                                    cx.notify();
                                                },
                                            ))
                                    })
                                    .collect::<Vec<_>>()
                            }),
                        )
                        .h(px(34. * self.presets.len().min(7) as f32))
                        .track_scroll(self.rule_scroll.clone()),
                    ),
                    Popup::Remove => body.child(self.presets[self.rule_cursor].name.clone()),
                    _ => body
                        .child(self.summary())
                        .child(
                            paths::label("org-confirm-base", clean(&self.root), 66)
                                .text_color(rgb(ACCENT)),
                        )
                        .child(
                            div()
                                .whitespace_normal()
                                .text_color(rgb(DIM))
                                .child(tr::CONFIRM_NOTICE.get()),
                        )
                        .child(div().text_color(rgb(DIM)).child(tr::UNDO_HINT.get())),
                }
            }))
            .child(
                div()
                    .h(px(48.))
                    .flex()
                    .items_center()
                    .px_4()
                    .gap_2()
                    .border_t_1()
                    .border_color(rgb(EDGE))
                    .when(selecting && !disabled, |v| {
                        v.child(self.control(
                            "org-remove",
                            Intent::Remove,
                            tr::FORGET.get(),
                            Tone::Quiet,
                            cx,
                        ))
                    })
                    .child(div().flex_1())
                    .child(
                        self.control("org-back", Intent::Close, tr::BACK.get(), Tone::Quiet, cx)
                            .child(key("Esc")),
                    )
                    .child(
                        self.control(
                            "org-accept",
                            Intent::Enter,
                            action,
                            if disabled {
                                Tone::Disabled
                            } else if self.popup == Popup::Remove {
                                Tone::Danger
                            } else {
                                Tone::Primary
                            },
                            cx,
                        )
                        .child("↵"),
                    ),
            );
        div()
            .absolute()
            .inset_0()
            .occlude()
            .bg(rgba(0x080e15b0))
            .flex()
            .items_center()
            .justify_center()
            .child(panel)
    }
}

impl Render for Organizer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.focus_list {
            self.focus_list = false;
            self.focus_handle.focus(window);
        }
        let columns = ((f32::from(window.viewport_size().width) - 276.) / 16.).max(12.) as usize;
        div()
            .id("organize")
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(rgb(BASE))
            .text_color(rgb(TEXT))
            .font_family(crate::platform::MONO_FONT)
            .text_size(px(12.))
            .line_height(px(HEIGHT))
            .track_focus(&self.focus_handle)
            .key_context("RoveOrganize")
            .on_action(cx.listener(|this, k: &OrganizeKey, w, cx| this.handle(k.0, w, cx)))
            .child(self.header(cx))
            .child(self.toolbar(window, cx))
            .child(self.labels())
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .bg(rgb(PANEL))
                    .overflow_hidden()
                    .when(self.plan.as_ref().is_some_and(|p| p.rows.is_empty()), |v| {
                        v.child(
                            div()
                                .px_4()
                                .py_3()
                                .text_color(rgb(DIM))
                                .child(tr::EMPTY.get()),
                        )
                    })
                    .child(
                        uniform_list(
                            "organize-list",
                            self.lines.len(),
                            cx.processor(move |this, range: Range<usize>, _, cx| {
                                range.map(|i| this.line(i, columns, cx)).collect::<Vec<_>>()
                            }),
                        )
                        .size_full()
                        .track_scroll(self.scroll.clone()),
                    ),
            )
            .child(self.footer(cx))
            .when(self.applying, |v| {
                v.child(div().absolute().inset_0().occlude().bg(rgba(0x10141944)))
            })
            .when(self.popup != Popup::None, |v| {
                v.child(self.modal(window, cx))
            })
    }
}
