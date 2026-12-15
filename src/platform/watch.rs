//! A backend delivers a borrowed batch. The watcher owns the subscription
//! generation and the policy for coalescing changes across panes.
use std::path::{Path, PathBuf};

pub(crate) use super::backend::watch::Stream;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Event<'a> {
    /// Metadata or contents changed.
    Changed(&'a Path),
    /// A name appeared, disappeared or now refers to a different object.
    Replaced(&'a Path),
    /// A watched directory or an ancestor moved.
    RootChanged(&'a Path),
    /// Individual changes are no longer reliable. Revisit all roots.
    Rescan,
}

pub(crate) trait Observer: Send + Sync + 'static {
    fn roots(&self) -> &[PathBuf];
    fn notify<'a>(&self, events: impl Iterator<Item = Event<'a>>);
}
