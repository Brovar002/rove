#[macro_use]
mod keymap;

mod agents;
mod ai_panel;
mod ai_tasks;
mod ai_workspace;
mod app;
mod archive;
mod bulk;
mod claude_client;
mod codex_client;
mod compare;
mod drag;
mod duplicates;
mod editor;
mod everyday;
mod file_clipboard;
mod file_diff;
#[cfg(test)]
mod file_tools_bench;
mod files;
mod git;
mod i18n;
mod icons;
mod input;
mod jump;
mod kit;
mod live;
mod metadata;
mod metrics;
mod operations;
mod organize;
mod panel_tools;
mod peek;
mod pipeline;
mod platform;
mod preferences;
mod recovery_ui;
mod remote;
mod search;
mod session;
mod sftp;
mod shell;
mod shortcuts;
mod terminal;
mod theme;
mod transfer_options;
mod transfers;
mod ui;
mod tr {
    include!(concat!(env!("OUT_DIR"), "/messages.rs"));
}
mod undo;
mod viewer;
mod watcher;
mod workflow;
mod workflow_ui;

use app::*;
use gpui::{prelude::*, *};
use std::path::PathBuf;

// Keep a delimited version in stripped binaries for offline cross-packaging.
static BUILD_MARKER: &str = concat!("ROVE_BUILD_VERSION[", env!("CARGO_PKG_VERSION"), "]");

fn main() {
    std::hint::black_box(BUILD_MARKER);
    // When invoked by OpenSSH only the one-shot secure prompt may run.
    // Avoid loading a session or starting any app services in that process.
    if let Some(code) = sftp::askpass::run() {
        std::process::exit(code);
    }
    let home = platform::paths::home_directory();
    let mut saved = session::load();
    let writer = session::SessionWriter::with_initial(session::state_path(), saved.clone());
    for (index, path) in std::env::args_os().skip(1).take(2).enumerate() {
        saved.panes[index] = session::PaneState::at(PathBuf::from(path));
    }
    saved.validate();
    i18n::set(saved.places.language);
    theme::set(saved.places.theme);
    Application::new().run(move |cx: &mut App| {
        input::init(cx);
        app::init(cx);
        preferences::init(cx);
        git::screen::init(cx);
        jump::init(cx);
        bulk::init(cx);
        duplicates::init(cx);
        organize::init(cx);
        compare::init(cx);
        file_diff::init(cx);
        remote::init(cx);
        terminal::init(cx);
        viewer::init(cx);
        editor::init(cx);
        search::init(cx);
        ai_panel::init(cx);
        cx.on_window_closed(|cx| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        let display = cx.primary_display().map(|display| display.bounds());
        let width = display.map_or(saved.window.width, |bounds| {
            saved.window.width.min(f32::from(bounds.size.width))
        });
        let height = display.map_or(saved.window.height, |bounds| {
            saved
                .window
                .height
                .min(f32::from(bounds.size.height) - 48.0)
        });
        // Reuse the screen bounds used for sizing. GPUI's centered(None, ...)
        // would query NSScreen again while opening the same window.
        let window_size = size(px(width), px(height));
        let mut bounds = display
            .map(|screen| Bounds::centered_at(screen.center(), window_size))
            .unwrap_or_else(|| Bounds::new(point(px(0.), px(0.)), window_size));
        if let (Some(x), Some(y)) = (saved.window.x, saved.window.y) {
            let visible = cx.displays().iter().any(|display| {
                let bounds = display.bounds();
                x >= f32::from(bounds.left())
                    && y >= f32::from(bounds.top())
                    && x + 120.0 < f32::from(bounds.right())
                    && y + 40.0 < f32::from(bounds.bottom())
            });
            if visible {
                bounds.origin = point(px(x), px(y));
            }
        }
        let main_window = cx
            .open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    titlebar: Some(platform::titlebar()),
                    #[cfg(target_os = "linux")]
                    app_id: Some("dev.rove.desktop".to_owned()),
                    #[cfg(target_os = "linux")]
                    window_decorations: Some(WindowDecorations::Server),
                    window_min_size: Some(size(px(940.0), px(560.0))),
                    ..Default::default()
                },
                move |window, cx| cx.new(|cx| Rove::new(saved, writer, home, window, cx)),
            )
            .expect("Rove could not open a window");
        cx.on_action(move |_: &Quit, cx| {
            if main_window
                .update(cx, |this, window, cx| this.request_quit(window, cx))
                .is_err()
            {
                cx.quit();
            }
        });
        cx.activate(true);
    });
}
