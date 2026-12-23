//! Compile-time boundary for native services. Shared code imports this
//! module and never needs to know which backend owns a system resource.
#[cfg(target_os = "linux")]
#[path = "linux/mod.rs"]
mod backend;

#[cfg(target_os = "macos")]
#[path = "macos/mod.rs"]
mod backend;

pub(crate) use backend::listing;
pub(crate) mod fs;
pub(crate) mod paths;
pub(crate) mod unix;
pub(crate) mod watch;

pub(crate) use backend::{
    MONO_FONT, TITLEBAR_INSET, archive, askpass, clipboard, copy, drag, open_file, process,
    titlebar, trash,
};
