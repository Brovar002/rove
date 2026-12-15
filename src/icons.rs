//! Small, grid-aligned glyphs drawn by GPUI. No system emoji, font packs or image I/O.
use crate::files::{FileEntry, FileKind};
use gpui::{Hsla, IntoElement, PathBuilder, canvas, point, prelude::*, px};

#[derive(Clone, Copy, PartialEq)]
pub enum Icon {
    ChevronLeft,
    ChevronRight,
    Play,
    Pause,
    Stop,
    Close,
    Expand,
    Collapse,
    Clock,
    Edit,
    Copy,
    Alert,
    Move,
    Trash,
    Undo,
    FolderPlus,
    Down,
    ChevronUp,
    Plus,
    Refresh,
    Filter,
    Search,
    Quick,
    Compare,
    Server,
    Terminal,
    Git,
    Agents,
    Settings,
    Eye,
    EyeOff,
    Command,
    Folder,
    Parent,
    File,
    Text,
    Code,
    Config,
    Image,
    Package,
    Media,
    Link,
    Check,
    Arrow,
    Book,
    Shell,
}

pub fn file_icon(entry: &FileEntry) -> (Icon, u32) {
    if entry.is_symlink {
        return (Icon::Link, 0x85d4be);
    }
    if entry.is_dir {
        return (Icon::Folder, 0x62b5df);
    }
    let ext = entry
        .path
        .extension()
        .and_then(|v| v.to_str())
        .unwrap_or_default();
    match entry.kind {
        FileKind::Code if matches!(ext, "toml" | "yml" | "yaml" | "json" | "xml" | "lock") => {
            (Icon::Config, 0xe3bd79)
        }
        FileKind::Code if matches!(ext, "sh" | "zsh" | "bash" | "fish") => (Icon::Shell, 0x88d6aa),
        FileKind::Code if ext == "rs" => (Icon::Code, 0xe9a080),
        FileKind::Code => (Icon::Code, 0x79c6d6),
        FileKind::Document if matches!(ext, "md" | "markdown" | "rst") => (Icon::Book, 0x85cdb8),
        FileKind::Document if ext == "pdf" => (Icon::Text, 0xed958e),
        FileKind::Document => (Icon::Text, 0x9db7c7),
        FileKind::Archive => (Icon::Package, 0xc3a3ed),
        FileKind::Image => (Icon::Image, 0xcba5ed),
        FileKind::Audio | FileKind::Video => (Icon::Media, 0xe39cbf),
        _ => (Icon::File, 0x8293a1),
    }
}

pub fn icon(kind: Icon, color: Hsla) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            let at = |x: f32, y: f32| point(bounds.left() + px(x), bounds.top() + px(y));
            let mut path = match kind {
                Icon::Folder => PathBuilder::fill(),
                Icon::Check | Icon::Arrow => PathBuilder::stroke(px(1.8)),
                _ => PathBuilder::stroke(px(1.32)),
            };
            let mut draw = |pts: &[(f32, f32)]| {
                path.move_to(at(pts[0].0, pts[0].1));
                for &(x, y) in &pts[1..] {
                    path.line_to(at(x, y));
                }
                if pts.first() == pts.last() {
                    path.close()
                }
            };
            type Stroke<'a> = &'a mut dyn FnMut(&[(f32, f32)]);
            let ring = |draw: Stroke<'_>, x: f32, y: f32, r: f32| {
                let t = r * 0.707;
                draw(&[
                    (x, y - r),
                    (x + t, y - t),
                    (x + r, y),
                    (x + t, y + t),
                    (x, y + r),
                    (x - t, y + t),
                    (x - r, y),
                    (x - t, y - t),
                    (x, y - r),
                ]);
            };
            match kind {
                Icon::ChevronRight => draw(&[(7., 4.), (12., 9.), (7., 14.)]),
                Icon::Down => draw(&[(4., 7.), (9., 12.), (14., 7.)]),
                Icon::Play => draw(&[(5., 3.), (15., 9.), (5., 15.), (5., 3.)]),
                Icon::Pause => {
                    draw(&[(6., 3.), (6., 15.)]);
                    draw(&[(12., 3.), (12., 15.)]);
                }
                Icon::Stop => draw(&[(4., 4.), (14., 4.), (14., 14.), (4., 14.), (4., 4.)]),
                Icon::Close => {
                    draw(&[(4.5, 4.5), (13.5, 13.5)]);
                    draw(&[(4.5, 13.5), (13.5, 4.5)]);
                }
                Icon::Expand => {
                    draw(&[(9.5, 3.), (15., 3.), (15., 8.5)]);
                    draw(&[(15., 3.), (10., 8.)]);
                    draw(&[(8.5, 15.), (3., 15.), (3., 9.5)]);
                    draw(&[(3., 15.), (8., 10.)]);
                }
                Icon::Collapse => {
                    draw(&[(10., 2.), (10., 8.), (16., 8.)]);
                    draw(&[(10., 8.), (15., 3.)]);
                    draw(&[(8., 16.), (8., 10.), (2., 10.)]);
                    draw(&[(8., 10.), (3., 15.)]);
                }
                Icon::Clock => {
                    ring(&mut draw, 9., 9., 6.5);
                    draw(&[(9., 4.75), (9., 9.), (12., 10.5)]);
                }
                Icon::Edit => {
                    draw(&[
                        (2.5, 15.5),
                        (3.5, 11.5),
                        (12.5, 2.5),
                        (15.5, 5.5),
                        (6.5, 14.5),
                        (2.5, 15.5),
                    ]);
                    draw(&[(10.5, 4.5), (13.5, 7.5)]);
                }
                Icon::Copy => {
                    draw(&[(11., 4.5), (11., 2.), (2., 2.), (2., 11.), (4.5, 11.)]);
                    draw(&[(6.5, 6.5), (16., 6.5), (16., 16.), (6.5, 16.), (6.5, 6.5)]);
                }
                Icon::Move => {
                    draw(&[(2., 9.), (15., 9.)]);
                    draw(&[(9.5, 3.5), (15., 9.), (9.5, 14.5)]);
                }
                Icon::Alert => {
                    draw(&[(1.5, 15.), (9., 2.), (16.5, 15.), (1.5, 15.)]);
                    draw(&[(9., 6.5), (9., 10.75)]);
                    draw(&[(9., 12.), (9., 13.25)]);
                }
                Icon::Trash => {
                    draw(&[(2., 4.75), (16., 4.75)]);
                    draw(&[(6., 4.75), (6., 2.25), (12., 2.25), (12., 4.75)]);
                    draw(&[(4., 5.), (5., 15.5), (13., 15.5), (14., 5.)]);
                    draw(&[(7.5, 7.), (7.5, 13.)]);
                    draw(&[(10.5, 7.), (10.5, 13.)]);
                }
                Icon::Undo => {
                    draw(&[(6.5, 3.), (2.5, 7.), (6.5, 11.)]);
                    path.move_to(at(2.5, 7.));
                    path.line_to(at(10., 7.));
                    path.curve_to(at(15., 12.), at(15., 7.));
                    path.line_to(at(15., 15.));
                }
                Icon::FolderPlus => {
                    draw(&[
                        (2., 14.5),
                        (2., 3.5),
                        (7., 3.5),
                        (9., 5.5),
                        (16., 5.5),
                        (16., 8.),
                    ]);
                    draw(&[(2., 14.5), (8., 14.5)]);
                    draw(&[(9., 12.5), (16.5, 12.5)]);
                    draw(&[(12.75, 8.75), (12.75, 16.25)]);
                }
                Icon::ChevronLeft => draw(&[(11., 4.), (6., 9.), (11., 14.)]),
                Icon::ChevronUp => {
                    draw(&[(4., 9.), (9., 4.), (14., 9.)]);
                    draw(&[(9., 4.), (9., 15.)]);
                }
                Icon::Plus => {
                    draw(&[(4., 9.), (14., 9.)]);
                    draw(&[(9., 4.), (9., 14.)]);
                }
                Icon::Refresh => {
                    draw(&[(10.5, 7.), (15., 7.), (15., 2.5)]);
                    path.move_to(at(15., 7.));
                    path.curve_to(at(9., 3.), at(13., 3.));
                    path.curve_to(at(3., 9.), at(3., 3.));
                    path.curve_to(at(9., 15.), at(3., 15.));
                    path.curve_to(at(14.5, 11.), at(13., 15.));
                }
                Icon::Quick => {
                    // A tiny index of files and the jump arrow.
                    draw(&[(2., 4.), (11., 4.)]);
                    draw(&[(2., 9.), (7., 9.)]);
                    draw(&[(2., 14.), (7., 14.)]);
                    draw(&[(11., 7.), (15., 11.), (11., 15.)]);
                }
                Icon::Search => {
                    draw(&[(11.5, 11.5), (16., 16.)]);
                    path.move_to(at(7.5, 2.25));
                    path.curve_to(at(12.75, 7.5), at(12.75, 2.25));
                    path.curve_to(at(7.5, 12.75), at(12.75, 12.75));
                    path.curve_to(at(2.25, 7.5), at(2.25, 12.75));
                    path.curve_to(at(7.5, 2.25), at(2.25, 2.25));
                    path.close();
                }
                Icon::Server => {
                    for y in [2.5, 10.] {
                        draw(&[(2., y), (16., y), (16., y + 5.25), (2., y + 5.25), (2., y)]);
                        draw(&[(4., y + 2.6), (6., y + 2.6)]);
                    }
                }
                Icon::Compare => {
                    draw(&[(2., 5.5), (15., 5.5), (11.5, 2.)]);
                    draw(&[(16., 12.5), (3., 12.5), (6.5, 16.)]);
                }
                Icon::Terminal => {
                    draw(&[(1.5, 3.), (16.5, 3.), (16.5, 15.), (1.5, 15.), (1.5, 3.)]);
                    draw(&[(4., 6.), (7., 9.), (4., 12.)]);
                    draw(&[(9., 12.), (13., 12.)]);
                }
                Icon::Git => {
                    ring(&mut draw, 4.5, 13.75, 2.);
                    ring(&mut draw, 13.5, 4.25, 2.);
                    draw(&[(4.5, 2.), (4.5, 12.)]);
                    path.move_to(at(13.5, 6.));
                    path.curve_to(at(5., 11.5), at(13.5, 10.75));
                }
                Icon::Agents => {
                    draw(&[
                        (7.5, 2.),
                        (9.4, 7.4),
                        (14.5, 9.5),
                        (9.4, 11.4),
                        (7.5, 16.5),
                        (5.6, 11.4),
                        (0.5, 9.5),
                        (5.6, 7.4),
                        (7.5, 2.),
                    ]);
                    draw(&[(14.5, 1.), (14.5, 6.)]);
                    draw(&[(12., 3.5), (17., 3.5)]);
                }
                Icon::Eye | Icon::EyeOff => {
                    ring(&mut draw, 9., 9., 2.35);
                    if kind == Icon::EyeOff {
                        draw(&[(2., 2.), (16., 16.)]);
                    }
                    path.move_to(at(1., 9.));
                    path.curve_to(at(17., 9.), at(9., -1.));
                    path.curve_to(at(1., 9.), at(9., 19.));
                    path.close();
                }
                Icon::Command => {
                    draw(&[(2., 5.), (6., 9.), (2., 13.)]);
                    for y in [5., 9., 13.] {
                        draw(&[(9., y), (16., y)]);
                    }
                }
                Icon::Settings | Icon::Config => {
                    for (x, y) in [(6., 4.5), (12., 9.), (7.5, 13.5)] {
                        draw(&[(2., y), (x - 1.55, y)]);
                        ring(&mut draw, x, y, 1.55);
                        draw(&[(x + 1.55, y), (16., y)]);
                    }
                }
                Icon::Filter => {
                    draw(&[(2., 5.), (16., 5.)]);
                    draw(&[(4.5, 9.), (13.5, 9.)]);
                    draw(&[(7., 13.), (11., 13.)]);
                }
                Icon::Folder => {
                    draw(&[
                        (2., 3.25),
                        (7.25, 3.25),
                        (9., 5.25),
                        (16., 5.25),
                        (16., 6.25),
                        (2., 6.25),
                        (2., 3.25),
                    ]);
                    draw(&[
                        (2., 7.25),
                        (16., 7.25),
                        (16., 14.75),
                        (2., 14.75),
                        (2., 7.25),
                    ]);
                }
                Icon::Parent => {
                    draw(&[(3., 8.), (8., 3.), (13., 8.)]);
                    draw(&[(8., 3.), (8., 13.5), (15., 13.5)]);
                }
                Icon::Check => draw(&[(2.75, 9.), (7., 13.25), (15.5, 4.75)]),
                Icon::Arrow => draw(&[(5.5, 3.5), (11., 9.), (5.5, 14.5)]),
                Icon::Link => {
                    draw(&[(3., 15.), (14., 4.)]);
                    draw(&[(5., 4.), (14., 4.), (14., 13.)]);
                }
                Icon::Shell => {
                    draw(&[(2., 5.), (6., 9.), (2., 13.)]);
                    draw(&[(8., 13.), (15., 13.)]);
                }
                Icon::File | Icon::Text => {
                    draw(&[
                        (3.5, 2.),
                        (10.5, 2.),
                        (14.5, 6.),
                        (14.5, 16.),
                        (3.5, 16.),
                        (3.5, 2.),
                    ]);
                    draw(&[(10., 2.), (10., 6.5), (14., 6.5)]);
                    if kind == Icon::Text {
                        for y in [9., 12.] {
                            draw(&[(6., y), (12., y)]);
                        }
                    }
                }
                Icon::Book => {
                    draw(&[
                        (2., 3.5),
                        (7., 3.5),
                        (9., 5.),
                        (11., 3.5),
                        (16., 3.5),
                        (16., 13.5),
                        (11., 13.5),
                        (9., 15.),
                        (7., 13.5),
                        (2., 13.5),
                        (2., 3.5),
                    ]);
                    draw(&[(9., 5.), (9., 15.)]);
                }
                Icon::Code => {
                    draw(&[(5.25, 5.), (1.75, 9.), (5.25, 13.)]);
                    draw(&[(12.75, 5.), (16.25, 9.), (12.75, 13.)]);
                    draw(&[(10.75, 3.), (7.25, 15.)]);
                }
                Icon::Image | Icon::Media => {
                    draw(&[(2., 3.), (16., 3.), (16., 15.), (2., 15.), (2., 3.)]);
                    if kind == Icon::Media {
                        draw(&[(7., 6.), (12., 9.), (7., 12.), (7., 6.)]);
                    } else {
                        draw(&[(2., 12.), (6., 8.5), (9., 11.5), (11.5, 9.), (16., 13.)]);
                        ring(&mut draw, 11.5, 6.25, 1.);
                    }
                }
                Icon::Package => {
                    draw(&[
                        (2.5, 5.25),
                        (9., 2.),
                        (15.5, 5.25),
                        (15.5, 12.75),
                        (9., 16.),
                        (2.5, 12.75),
                        (2.5, 5.25),
                    ]);
                    draw(&[(2.5, 5.25), (9., 8.5), (15.5, 5.25)]);
                    draw(&[(9., 8.5), (9., 16.)]);
                }
            }
            if let Ok(path) = path.build() {
                window.paint_path(path, color);
            }
        },
    )
    .size(px(18.))
    .flex_none()
}

// A folded, split chevron. Both halves share the same 3:2 slope.
pub fn mark() -> impl IntoElement {
    canvas(
        |_, _, _| (),
        |b, (), window, _| {
            let at = |x: f32, y: f32| point(b.left() + px(x), b.top() + px(y));
            for (c, pts) in [
                (
                    0x62b5df,
                    &[(0., 20.), (11.5, 2.), (15., 7.5), (7., 20.)][..],
                ),
                (
                    0x1793d1,
                    &[
                        (10.5, 17.5),
                        (15.8, 9.25),
                        (22.5, 20.),
                        (16., 20.),
                        (15.5, 19.),
                        (14.75, 20.),
                        (9., 20.),
                    ][..],
                ),
            ] {
                let mut p = PathBuilder::fill();
                p.move_to(at(pts[0].0, pts[0].1));
                for &(x, y) in &pts[1..] {
                    p.line_to(at(x, y));
                }
                p.close();
                if let Ok(p) = p.build() {
                    window.paint_path(p, crate::theme::rgb(c));
                }
            }
        },
    )
    .size(px(23.))
    .flex_none()
}
