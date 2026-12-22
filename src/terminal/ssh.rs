//! Launch the system SSH client directly in a PTY. The host belongs to the
//! terminal tab, independent of subsequent file-pane navigation or reconnects.
use crate::sftp::{Endpoint, Login};
use portable_pty::CommandBuilder;
use std::path::{Path, PathBuf};

#[derive(Clone, Eq, PartialEq)]
pub(crate) struct SshHost {
    pub authority: String,
    pub endpoint: Endpoint,
    pub login: Login,
}

#[derive(Clone)]
pub(crate) struct TerminalTarget {
    pub directory: PathBuf,
    pub ssh: Option<SshHost>,
}

impl TerminalTarget {
    pub(crate) fn matches(&self, other: &Self) -> bool {
        // Preserve the last local terminal when browsing other local folders.
        // Never reuse a shell belonging to a different host, login or SSH path.
        self.ssh == other.ssh && (self.ssh.is_none() || self.directory == other.directory)
    }
}

impl super::TerminalExit {
    /// OpenSSH normally returns the remote command status. It also uses 255
    /// for client errors, so that value alone cannot diagnose authentication
    /// or a disconnect. Never copy remote terminal output into notifications.
    pub(crate) fn ssh_status(self) -> String {
        use crate::tr::ssh;
        match self {
            Self::Code(0) => ssh::FINISHED.get().into(),
            Self::Code(127) => ssh::CHECK_COMMAND.get().into(),
            Self::Code(255) => ssh::CHECK_OUTPUT.get().into(),
            Self::Code(code) => ssh::shell_exit(&code),
            Self::Signal => ssh::INTERRUPTED.get().into(),
            Self::Unavailable => ssh::NO_STATUS.get().into(),
        }
    }
}

impl SshHost {
    pub(super) fn command(&self, directory: &Path) -> Result<CommandBuilder, String> {
        let ssh = crate::sftp::shell_command(&self.endpoint, &self.login, directory)
            .map_err(|error| error.to_string())?;
        let mut command = CommandBuilder::new(ssh.get_program());
        command.args(ssh.get_args());
        // The server path belongs only to the remote shell. A local cwd inside
        // an arbitrary project could change the resolution of SSH config paths.
        command.cwd("/");
        command.env_clear();
        for name in [
            "HOME",
            "USER",
            "LOGNAME",
            "LANG",
            "TMPDIR",
            "DISPLAY",
            "WAYLAND_DISPLAY",
            "XAUTHORITY",
            "XDG_RUNTIME_DIR",
            "DBUS_SESSION_BUS_ADDRESS",
        ] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        if !matches!(self.login, Login::Password)
            && let Some(socket) = std::env::var_os("SSH_AUTH_SOCK")
        {
            command.env("SSH_AUTH_SOCK", socket);
        }
        command.env("PATH", crate::platform::paths::SYSTEM_PATH);
        for (name, value) in ssh.get_envs() {
            if let Some(value) = value {
                command.env(name, value);
            } else {
                command.env_remove(name);
            }
        }
        Ok(command)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;
    use std::io::Write;
    use std::process::{Command, Stdio};

    fn host(login: Login) -> SshHost {
        SshHost {
            authority: "dev@build:2201".into(),
            endpoint: Endpoint {
                host: "build".into(),
                user: "dev".into(),
                port: 2201,
            },
            login,
        }
    }

    #[test]
    fn ssh_exit_explains_the_observed_status_without_guessing_a_network_failure() {
        use super::super::TerminalExit::{Code, Signal, Unavailable};
        use crate::tr::ssh;

        assert_eq!(Code(0).ssh_status(), ssh::FINISHED.get());
        assert_eq!(Code(127).ssh_status(), ssh::CHECK_COMMAND.get());
        assert_eq!(Code(255).ssh_status(), ssh::CHECK_OUTPUT.get());
        assert_eq!(Signal.ssh_status(), ssh::INTERRUPTED.get());
        assert_eq!(Unavailable.ssh_status(), ssh::NO_STATUS.get());
        for code in [1, 23, 126, 128, 130, 254] {
            assert_eq!(Code(code).ssh_status(), ssh::shell_exit(&code));
        }
    }

    #[test]
    fn local_ssh_and_other_credentials_have_independent_sessions() {
        let local = TerminalTarget {
            directory: "/one".into(),
            ssh: None,
        };
        assert!(local.matches(&TerminalTarget {
            directory: "/two".into(),
            ssh: None
        }));
        let remote = TerminalTarget {
            directory: "/one".into(),
            ssh: Some(host(Login::Keys)),
        };
        assert!(!local.matches(&remote));
        assert!(remote.matches(&remote.clone()));
        let mut other = remote.clone();
        other.directory = "/two".into();
        assert!(!remote.matches(&other));
        other = remote.clone();
        other.ssh = Some(host(Login::Password));
        assert!(!remote.matches(&other));
        other = remote.clone();
        other.ssh.as_mut().unwrap().endpoint.port = 22;
        assert!(!remote.matches(&other));
    }

    #[test]
    fn ssh_uses_a_pty_with_strict_host_checks_and_one_login_method() {
        for login in [
            Login::Keys,
            Login::Identity("/test/my key".into()),
            Login::Password,
        ] {
            let cmd = host(login.clone())
                .command(Path::new("/remote/work"))
                .unwrap();
            let args = cmd
                .get_argv()
                .iter()
                .map(|arg| arg.to_str().unwrap())
                .collect::<Vec<_>>();
            assert_eq!(args[0], crate::platform::process::SSH);
            assert_eq!(cmd.get_cwd().unwrap(), "/");
            assert_eq!(
                &args[args.len() - 7..args.len() - 1],
                ["-p", "2201", "-l", "dev", "--", "build"]
            );
            for flag in [
                "-tt",
                "EscapeChar=none",
                "StrictHostKeyChecking=yes",
                "ControlPath=none",
                "ForwardAgent=no",
                "ClearAllForwardings=yes",
                "PermitLocalCommand=no",
            ] {
                assert!(args.contains(&flag));
            }
            for flag in ["-s", "-T", "sftp", "RequestTTY=no"] {
                assert!(!args.contains(&flag));
            }
            let password = login == Login::Password;
            assert_eq!(args.contains(&"PasswordAuthentication=yes"), password);
            assert_eq!(args.contains(&"BatchMode=yes"), !password);
            assert_eq!(
                args.contains(&"/test/my key"),
                matches!(login, Login::Identity(_))
            );
            assert_eq!(
                cmd.get_env("SSH_ASKPASS_REQUIRE"),
                Some(OsStr::new(if password { "force" } else { "never" }))
            );
            assert_eq!(cmd.get_env("ROVE_SFTP_PROMPT").is_some(), password);
            assert!(cmd.get_env("SSH_ASKPASS_PROMPT").is_none());
            if password {
                assert!(cmd.get_env("SSH_AUTH_SOCK").is_none());
            }
        }
    }

    #[test]
    fn invalid_hosts_names_and_relative_paths_never_start_a_shell() {
        let mut bad = host(Login::Keys);
        bad.endpoint.host = "-oBad".into();
        assert!(bad.command(Path::new("/")).is_err());
        let target = host(Login::Keys);
        for path in ["", "relative", "/root/../escape", "/x\0y"] {
            assert!(target.command(Path::new(path)).is_err());
        }
    }

    // Exercise the exact final command in two isolated local shells. No real
    // SSH connection, agent or shell profile is involved.
    fn local_bootstrap(root: &Path, path: &Path) -> std::process::Output {
        let cmd =
            crate::sftp::shell_command(&host(Login::Keys).endpoint, &Login::Keys, path).unwrap();
        let startup = cmd.get_args().last().unwrap();
        let mut child = Command::new("/bin/sh")
            .current_dir(root)
            .env_clear()
            .env("HOME", root)
            .env("SHELL", "/bin/sh")
            .env("PATH", "/usr/bin:/bin")
            .arg("-c")
            .arg(startup)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let _ = child
            .stdin
            .take()
            .unwrap()
            .write_all(b"printf '%s' \"$PWD\"; exit 0\n");
        child.wait_with_output().unwrap()
    }

    #[test]
    fn ssh_directory_is_literal_and_an_unavailable_folder_ends_the_session() {
        let fixture = crate::sftp::tests::Fixture::new();
        let path = fixture
            .0
            .join("проект ' \\ \" ; $(touch unexpected) \x60touch unsafe\x60\n");
        std::fs::create_dir(&path).unwrap();
        let result = local_bootstrap(&fixture.0, &path);
        assert!(result.status.success());
        assert_eq!(result.stdout, path.as_os_str().as_encoded_bytes());
        assert!(!fixture.0.join("unexpected").exists());
        assert!(!fixture.0.join("unsafe").exists());
        let missing = local_bootstrap(&fixture.0, &fixture.0.join("missing"));
        assert!(!missing.status.success());
        assert!(missing.stdout.is_empty());
    }
}
