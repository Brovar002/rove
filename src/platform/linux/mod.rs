//! Native Linux integrations for the shared two-pane application.
pub(crate) mod archive;
pub(crate) mod askpass;
pub(crate) mod clipboard;
pub(crate) mod copy;
pub(crate) mod drag;
pub(super) mod fs;
pub(crate) mod listing;
pub(super) mod paths;
pub(crate) mod process;
pub(crate) mod trash;
pub(crate) mod watch;

pub(crate) const MONO_FONT: &str = "DejaVu Sans Mono";
pub(crate) const TITLEBAR_INSET: f32 = 12.;

pub(crate) fn titlebar() -> gpui::TitlebarOptions {
    gpui::TitlebarOptions {
        title: Some("Rove".into()),
        ..Default::default()
    }
}

pub(crate) fn open_file(path: &std::path::Path) -> std::io::Result<std::process::Child> {
    use std::process::{Command, Stdio};
    // An absolute path cannot be interpreted as a switch or a URI scheme.
    Command::new("/usr/bin/xdg-open")
        .arg(std::path::absolute(path)?)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
}
