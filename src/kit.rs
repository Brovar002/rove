//! Common controls for keyboard-driven panels, overlays and toolbars.
use crate::{
    icons::{Icon, icon},
    theme::rgb,
};
use gpui::{prelude::*, *};

const BASE: u32 = 0x101419;
const RAISED: u32 = 0x1b252e;
const LINE: u32 = 0x303f4b;
const TEXT: u32 = 0xd6e0e8;
const MUTED: u32 = 0x8293a1;
const SOFT: u32 = 0x9db7c7;
const ACTIVE: u32 = 0x1b2832;
const ACCENT: u32 = 0x62b5df;
const CURSOR: u32 = 0xc3dce8;
const INK: u32 = 0x14212a;
const RED: u32 = 0xf49e9a;

pub(crate) fn duration(secs: u64) -> String {
    if secs >= 3600 {
        format!("{}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60)
    } else {
        format!("{:02}:{:02}", secs / 60, secs % 60)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tone {
    Quiet,
    Standard,
    Primary,
    Danger,
    Disabled,
    Active,
}

pub(crate) fn button(id: impl Into<ElementId>, tone: Tone) -> Stateful<Div> {
    let (fg, bg, border) = match tone {
        Tone::Quiet => (SOFT, None, None),
        Tone::Standard => (TEXT, Some(RAISED), Some(LINE)),
        Tone::Primary => (INK, Some(CURSOR), Some(CURSOR)),
        Tone::Danger => (RED, Some(0x342223), Some(0x634044)),
        Tone::Disabled => (MUTED, None, Some(LINE)),
        Tone::Active => (CURSOR, Some(ACTIVE), Some(0x355365)),
    };
    div()
        .id(id)
        .h(px(28.))
        .flex_none()
        .px(px(9.))
        .flex()
        .items_center()
        .justify_center()
        .gap(px(6.))
        .rounded(px(2.))
        .text_size(px(11.5))
        .line_height(px(18.))
        .whitespace_nowrap()
        .text_color(rgb(fg))
        .when_some(bg, |s, b| s.bg(rgb(b)))
        .when_some(border, |s, b| s.border_1().border_color(rgb(b)))
        .when(tone == Tone::Primary, |s| {
            s.font_weight(FontWeight::SEMIBOLD)
        })
        .when(tone == Tone::Disabled, |s| s.cursor_default().opacity(0.78))
        .when(tone != Tone::Disabled, |s| {
            s.cursor_pointer().hover(move |s| match tone {
                Tone::Primary => s.bg(rgb(ACCENT)).border_color(rgb(ACCENT)),
                Tone::Danger => s.bg(rgb(0x48282c)).border_color(rgb(RED)),
                Tone::Quiet => s.bg(rgb(0x253441)).text_color(rgb(TEXT)),
                _ => s
                    .bg(rgb(ACTIVE))
                    .border_color(rgb(0x476479))
                    .text_color(rgb(TEXT)),
            })
        })
}

pub(crate) fn key(label: &str) -> Div {
    div()
        .h(px(18.))
        .min_w(px(20.))
        .px(px(4.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(2.))
        .text_size(px(10.5))
        .line_height(px(15.))
        .text_color(rgb(SOFT))
        .bg(rgb(BASE))
        .border_1()
        .border_color(rgb(LINE))
        .child(label.to_owned())
}

pub(crate) fn glyph(icon_kind: Icon, color: u32) -> impl IntoElement {
    icon(icon_kind, rgb(color).into())
}

pub(crate) fn display_path(path: &std::path::Path) -> String {
    static HOME: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
    let home = HOME.get_or_init(crate::platform::paths::user_home);
    crate::files::compact_path(path, home.as_deref())
}

pub(crate) struct Tip(pub SharedString);
impl Render for Tip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.panel()
    }
}

impl Tip {
    pub(crate) fn panel(&self) -> Div {
        div()
            .px_2()
            .py_1()
            .max_w(px(560.))
            .rounded(px(2.))
            .border_1()
            .border_color(rgb(LINE))
            .bg(rgb(RAISED))
            .shadow_md()
            .font_family(crate::platform::MONO_FONT)
            .text_size(px(11.5))
            .line_height(px(18.))
            .text_color(rgb(TEXT))
            .whitespace_normal()
            .child(self.0.clone())
    }
}

/// Powerline separator. Two flat colors meet on the same pixel grid at any
/// scale, without assuming that the user's font contains private-use glyphs.
pub(crate) fn wedge(left: u32, right: u32) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            let mut path = PathBuilder::fill();
            path.move_to(bounds.origin);
            path.line_to(point(
                bounds.right(),
                bounds.top() + bounds.size.height * 0.5,
            ));
            path.line_to(point(bounds.left(), bounds.bottom()));
            path.close();
            if let Ok(path) = path.build() {
                window.paint_path(path, rgb(left));
            }
        },
    )
    .bg(rgb(right))
    .w(px(10.))
    .h_full()
    .flex_none()
}
