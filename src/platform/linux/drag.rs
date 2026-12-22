//! GPUI keeps ownership of intra-window drags. A Linux desktop drag needs
//! the initiating surface and input serial, which this hook cannot access.
use std::path::PathBuf;

pub(crate) fn begin(_paths: &[PathBuf]) -> Option<()> {
    None
}
