//! Native macOS integrations. Only this subtree links Apple frameworks.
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

pub(crate) const MONO_FONT: &str = "Menlo";

/// Use the system opener even if a different executable is first in PATH.
pub(crate) fn open_file(path: &std::path::Path) -> std::io::Result<std::process::Child> {
    use std::process::{Command, Stdio};
    Command::new("/usr/bin/open")
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
}

pub(crate) const TITLEBAR_INSET: f32 = 94.;

pub(crate) fn titlebar() -> gpui::TitlebarOptions {
    use gpui::{point, px};
    gpui::TitlebarOptions {
        title: Some("Rove".into()),
        appears_transparent: true,
        traffic_light_position: Some(point(px(15.), px(15.))),
    }
}
