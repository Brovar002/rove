//! Public path policy. Independent overrides keep sessions and task copies
//! isolated in tests and allow users to put them on separate volumes.
use super::backend::paths;
#[cfg(target_os = "macos")]
use paths::data_root as state_root;
#[cfg(target_os = "linux")]
use paths::state_root;
use std::path::PathBuf;

pub(crate) use paths::{
    DISABLED_HELPER, GIT, GIT_HOME, GIT_RULES, ROOT_LABEL, SYSTEM_PATH, downloads_directory,
    git_excludes_path, is_application, may_prompt_for_access,
};

fn override_directory(variable: &str) -> Option<PathBuf> {
    std::env::var_os(variable)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// A relative HOME must never redirect user tools or SSH identities into
/// the directory the user is currently browsing.
pub(crate) fn user_home() -> Option<PathBuf> {
    override_directory("HOME").filter(|p| p.is_absolute())
}

pub(crate) fn home_directory() -> PathBuf {
    user_home().unwrap_or_else(|| PathBuf::from("/"))
}

pub(crate) fn state_directory() -> PathBuf {
    override_directory("ROVE_STATE_DIR").unwrap_or_else(|| state_root(&home_directory()))
}

pub(crate) fn task_directory() -> PathBuf {
    override_directory("ROVE_TASKS_DIR").unwrap_or_else(|| {
        let home = user_home().unwrap_or_else(std::env::temp_dir);
        paths::data_root(&home).join("tasks")
    })
}
