//! Only the separate SSH_ASKPASS process opens a password dialog. The helper
//! writes its answer directly to OpenSSH through the inherited response pipe.
use std::fs;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};

pub(crate) fn from_ssh() -> bool {
    // SAFETY: getppid has no preconditions. Recheck after resolving procfs.
    let parent = unsafe { libc::getppid() };
    if parent <= 1 {
        return false;
    }
    let Ok(expected) = fs::metadata(super::process::SSH) else {
        return false;
    };
    let Ok(actual) = fs::metadata(format!("/proc/{parent}/exe")) else {
        return false;
    };
    expected.is_file()
        && expected.dev() == actual.dev()
        && expected.ino() == actual.ino()
        && fs::metadata("/proc/self/fd/1").is_ok_and(|m| m.file_type().is_fifo())
        // SAFETY: the dialog is valid only while the SSH parent still exists.
        && unsafe { libc::getppid() } == parent
}

fn dialog(program: &str, title: &str) -> Command {
    let mut cmd = Command::new(program);
    if program == "/usr/bin/zenity" {
        cmd.args(["--password", "--title", title]);
    } else {
        cmd.arg(title);
    }
    // Forward only the desktop session state required by the system dialog.
    // In particular, do not propagate credentials or custom module loaders.
    cmd.env_clear()
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .env("PATH", super::paths::SYSTEM_PATH)
        .env("LC_ALL", "C.UTF-8");
    for name in [
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "XAUTHORITY",
        "XDG_RUNTIME_DIR",
        "DBUS_SESSION_BUS_ADDRESS",
        "HOME",
    ] {
        if let Some(value) = std::env::var_os(name) {
            cmd.env(name, value);
        }
    }
    cmd
}

pub(crate) fn prompt_user(target: &str) -> bool {
    let title = crate::tr::profiles::password_for(&target);
    for program in [
        "/usr/bin/zenity",
        "/usr/bin/ssh-askpass",
        "/usr/lib/openssh/gnome-ssh-askpass",
        "/usr/libexec/openssh/ssh-askpass",
        "/usr/lib/ssh/ssh-askpass",
    ] {
        if Path::new(program).is_file() && from_ssh() {
            // exec returns only on failure. Cancelling the actual dialog
            // terminates this helper and cannot trigger a second prompt.
            let _ = dialog(program, &title).exec();
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helper_uses_a_password_field_and_one_literal_title() {
        let title = "test+dev@example.invalid";
        let cmd = dialog("/usr/bin/zenity", title);
        assert_eq!(
            cmd.get_args().collect::<Vec<_>>(),
            ["--password", "--title", title]
        );
        assert!(
            cmd.get_envs()
                .all(|(k, _)| k != "SSH_ASKPASS" && k != "ROVE_SFTP_PROMPT")
        );
        assert_eq!(
            dialog("/usr/bin/ssh-askpass", title)
                .get_args()
                .collect::<Vec<_>>(),
            [title]
        );
    }
}
