use std::path::{Path, PathBuf};

pub(in crate::platform) fn data_root(home: &Path) -> PathBuf {
    home.join("Library/Application Support/Rove")
}

pub(crate) const ROOT_LABEL: &str = "Macintosh HD";

pub(crate) fn downloads_directory(home: &Path) -> PathBuf {
    home.join("Downloads")
}

/// Reading one of these folders may pause while macOS asks for permission.
pub(crate) fn may_prompt_for_access(path: &Path, home: &Path) -> bool {
    path.strip_prefix(home)
        .ok()
        .and_then(|p| p.iter().next())
        .is_some_and(|s| matches!(s.to_str(), Some("Desktop" | "Documents" | "Downloads")))
}

pub(crate) fn is_application(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == "app")
}

pub(crate) const GIT: &str = "/usr/bin/git";
pub(crate) const DISABLED_HELPER: &str = "/usr/bin/false";
pub(crate) const GIT_HOME: &str = "/var/empty";
pub(crate) const SYSTEM_PATH: &str = "/usr/bin:/bin";

pub(crate) const GIT_RULES: &[u8] = include_bytes!("../../../macos/rove.gitignore");

// Resolve the resource at runtime so a release never embeds the developer's
// checkout path. Cargo also sets CARGO_MANIFEST_DIR for custom target paths.
pub(crate) fn git_excludes_path(exe: &Path, manifest: Option<&Path>) -> Option<PathBuf> {
    let bin = exe.parent()?;
    if bin.ends_with("Contents/MacOS") {
        return Some(bin.with_file_name("Resources").join("rove.gitignore"));
    }
    let root = manifest.filter(|path| path.is_absolute()).or_else(|| {
        bin.ancestors()
            .find(|dir| dir.ends_with("target"))?
            .parent()
    })?;
    Some(root.join("macos/rove.gitignore"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn data_and_application_locations_preserve_the_macos_layout() {
        assert_eq!(
            data_root(Path::new("/test-home")),
            Path::new("/test-home/Library/Application Support/Rove")
        );
        assert!(is_application(Path::new("/Applications/Rove.app")));
        assert!(!is_application(Path::new(
            "/Applications/Rove.app/Contents"
        )));
    }

    #[test]
    fn protected_locations_are_relative_to_the_current_home() {
        let home = Path::new("/test-home");
        assert!(may_prompt_for_access(&downloads_directory(home), home));
        assert!(may_prompt_for_access(&home.join("Desktop/project"), home));
        assert!(may_prompt_for_access(&home.join("Documents"), home));
        assert!(!may_prompt_for_access(&home.join("Desktop-old"), home));
        assert!(!may_prompt_for_access(Path::new("/other/Desktop"), home));
    }

    #[test]
    fn recovery_rules_follow_the_bundle_or_cargo_layout() {
        let project = Path::new("/work/Rove");
        let exe = Path::new("/Applications/Rove.app/Contents/MacOS/rove");
        assert_eq!(
            git_excludes_path(exe, Some(project)).unwrap(),
            Path::new("/Applications/Rove.app/Contents/Resources/rove.gitignore")
        );
        for path in ["target/release/rove", "target/debug/deps/rove-tests"] {
            assert_eq!(
                git_excludes_path(&project.join(path), None).unwrap(),
                project.join("macos/rove.gitignore")
            );
        }
        assert_eq!(
            git_excludes_path(Path::new("/custom/release/rove"), Some(project)).unwrap(),
            project.join("macos/rove.gitignore")
        );
        assert!(git_excludes_path(Path::new("/custom/rove"), None).is_none());
    }
}
