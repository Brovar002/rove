//! Linux desktop locations. Relative XDG paths would depend on the directory
//! Rove happened to start in and are ignored.
use std::ffi::OsStr;
use std::fs::OpenOptions;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

fn xdg_root(value: Option<&OsStr>, home: &Path, fallback: &str) -> PathBuf {
    value
        .map(Path::new)
        .filter(|path| path.is_absolute())
        .map_or_else(|| home.join(fallback), Path::to_owned)
}

pub(in crate::platform) fn state_root(home: &Path) -> PathBuf {
    xdg_root(
        std::env::var_os("XDG_STATE_HOME").as_deref(),
        home,
        ".local/state",
    )
    .join("rove")
}

pub(in crate::platform) fn data_root(home: &Path) -> PathBuf {
    xdg_root(
        std::env::var_os("XDG_DATA_HOME").as_deref(),
        home,
        ".local/share",
    )
    .join("rove")
}

pub(crate) const ROOT_LABEL: &str = "/";

pub(crate) fn downloads_directory(home: &Path) -> PathBuf {
    let path = xdg_root(
        std::env::var_os("XDG_CONFIG_HOME").as_deref(),
        home,
        ".config",
    )
    .join("user-dirs.dirs");
    read_user_dirs(&path)
        .and_then(|contents| parse_downloads(home, &contents))
        .unwrap_or_else(|| home.join("Downloads"))
}

fn read_user_dirs(path: &Path) -> Option<String> {
    const LIMIT: u64 = 64 * 1024;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)
        .ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut contents = String::new();
    file.take(LIMIT + 1).read_to_string(&mut contents).ok()?;
    (contents.len() <= LIMIT as usize).then_some(contents)
}

// xdg-user-dirs writes double-quoted paths. Interpret only its documented
// $HOME prefix and escaped literals. The file is never executed as a script.
fn parse_downloads(home: &Path, contents: &str) -> Option<PathBuf> {
    let line = contents.lines().find(|line| {
        line.split_once('=')
            .is_some_and(|(key, _)| key.trim() == "XDG_DOWNLOAD_DIR")
    })?;
    let value = line
        .split_once('=')?
        .1
        .trim()
        .strip_prefix('"')?
        .strip_suffix('"')?;
    let (base, suffix) = if let Some(relative) = value.strip_prefix("$HOME/") {
        (home, relative)
    } else {
        (Path::new("/"), value.strip_prefix('/')?)
    };
    let mut decoded = String::new();
    let mut chars = suffix.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next()? {
                escaped @ ('\\' | '"' | '$' | '`') => decoded.push(escaped),
                _ => return None,
            },
            '$' | '`' | '"' | '\0' => return None,
            _ => decoded.push(c),
        }
    }
    let relative = Path::new(&decoded);
    if relative.is_absolute() {
        return None;
    }
    Some(base.join(relative))
}

pub(crate) fn may_prompt_for_access(_path: &Path, _home: &Path) -> bool {
    false
}

// A directory named *.app is a regular folder on Linux.
pub(crate) fn is_application(_path: &Path) -> bool {
    false
}

pub(crate) const GIT: &str = "/usr/bin/git";
pub(crate) const DISABLED_HELPER: &str = "/usr/bin/false";
pub(crate) const GIT_HOME: &str = "/var/empty";
pub(crate) const SYSTEM_PATH: &str = "/usr/bin:/bin";
pub(crate) const GIT_RULES: &[u8] = include_bytes!("../../../macos/rove.gitignore");

pub(crate) fn git_excludes_path(exe: &Path, manifest: Option<&Path>) -> Option<PathBuf> {
    let bin = exe.parent()?;
    let portable = bin.join("rove.gitignore");
    if portable.is_file() {
        return Some(portable);
    }
    if bin.ends_with("bin") {
        let installed = bin.parent()?.join("share/rove/rove.gitignore");
        if installed.is_file() {
            return Some(installed);
        }
    }
    let root = manifest.filter(|path| path.is_absolute()).or_else(|| {
        bin.ancestors()
            .find(|dir| dir.ends_with("target"))?
            .parent()
    })?;
    // git::recovery_excludes verifies the resource bytes before launching Git.
    Some(root.join("macos/rove.gitignore"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_absolute_xdg_values_override_the_home_directory() {
        let home = Path::new("/home/test");
        for value in [None, Some(OsStr::new("")), Some(OsStr::new("relative"))] {
            assert_eq!(
                xdg_root(value, home, ".local/state"),
                home.join(".local/state")
            );
        }
        let external = Path::new("/mnt/state");
        assert_eq!(
            xdg_root(Some(external.as_os_str()), home, ".local/state"),
            external
        );
    }

    #[test]
    fn downloads_paths_allow_unicode_but_never_expand_a_command() {
        let home = Path::new("/home/test");
        let download = |value| {
            parse_downloads(
                home,
                &format!("# xdg-user-dirs\nXDG_DOWNLOAD_DIR=\"{value}\""),
            )
        };
        assert_eq!(download("$HOME/Загрузки 2"), Some(home.join("Загрузки 2")));
        assert_eq!(download("$HOME/"), Some(home.to_owned()));
        assert_eq!(
            download(r"/mnt/My \$Folder"),
            Some(PathBuf::from("/mnt/My $Folder"))
        );
        for path in [
            "relative",
            "$HOME2/path",
            "$HOME/$(command)",
            "/mnt/`command`",
        ] {
            assert!(download(path).is_none());
        }
    }

    #[test]
    fn git_resource_uses_the_cargo_checkout_when_developing() {
        let root = Path::new("/project");
        let expected = root.join("macos/rove.gitignore");
        assert_eq!(
            git_excludes_path(&root.join("target/debug/deps/rove"), None),
            Some(expected.clone())
        );
        assert_eq!(
            git_excludes_path(Path::new("/custom/rove"), Some(root)),
            Some(expected)
        );
    }
}
