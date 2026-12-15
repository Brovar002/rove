//! OpenSSH runs a second copy of this executable as its password prompt.
//! The secure field and the SSH reply pipe belong to that process only.
use crate::{i18n, platform::askpass};
use std::io;
use std::process::Command;

const MODE: &str = "ROVE_SFTP_PROMPT";

pub(super) fn configure(command: &mut Command) -> io::Result<()> {
    command
        .env("SSH_ASKPASS", std::env::current_exe()?)
        .env("SSH_ASKPASS_REQUIRE", "force")
        .env_remove("SSH_ASKPASS_PROMPT")
        .env(MODE, if i18n::english() { "en" } else { "ru" });
    Ok(())
}

fn password_target(prompt: &str) -> Option<&str> {
    let target = prompt.trim_end().strip_suffix("'s password:")?;
    (!target.is_empty() && target.len() <= 512 && !target.chars().any(char::is_control))
        .then_some(target)
}

pub(crate) fn run() -> Option<i32> {
    let mode = std::env::var_os(MODE)?;
    if !askpass::from_ssh() || std::env::var_os("SSH_ASKPASS_PROMPT").is_some() {
        return Some(1);
    }
    i18n::set(if mode == "ru" {
        i18n::Language::Ru
    } else {
        i18n::Language::En
    });
    let prompt = std::env::args_os().nth(1).unwrap_or_default();
    let Some(target) = prompt.to_str().and_then(password_target) else {
        return Some(1);
    };
    Some(if askpass::prompt_user(target) { 0 } else { 1 })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_password_request_can_open_the_field() {
        assert_eq!(
            password_target("dev@example.test's password: "),
            Some("dev@example.test")
        );
        for other in [
            "",
            "Enter passphrase for key",
            "Continue connecting (yes/no)?",
            "line\nbreak's password: ",
        ] {
            assert_eq!(password_target(other), None);
        }
    }

    #[test]
    fn login_choices_are_exclusive_and_always_check_host_keys() {
        use super::super::{Endpoint, Login, ssh_command};
        let endpoint = Endpoint {
            host: "work".into(),
            user: "tester".into(),
            port: 2222,
        };
        for login in [
            Login::Keys,
            Login::Password,
            Login::Identity("/test/a key".into()),
        ] {
            let cmd = ssh_command(&endpoint, &login).unwrap();
            assert_eq!(cmd.get_program(), crate::platform::process::SSH);
            let args = cmd
                .get_args()
                .map(|s| s.to_str().unwrap())
                .collect::<Vec<_>>();
            assert!(args.contains(&"StrictHostKeyChecking=yes"));
            assert!(args.contains(&"NumberOfPasswordPrompts=1"));
            assert_eq!(
                args.contains(&"PasswordAuthentication=yes"),
                login == Login::Password
            );
            assert_eq!(
                args.contains(&"PubkeyAuthentication=no"),
                login == Login::Password
            );
            assert_eq!(args.contains(&"BatchMode=yes"), login != Login::Password);
            assert_eq!(
                args.contains(&"/test/a key"),
                matches!(login, Login::Identity(_))
            );
            assert_eq!(
                cmd.get_envs().any(|(k, _)| k == MODE),
                login == Login::Password
            );
        }
    }
}
