//! Saved locations are inert. Only an explicit Connect action starts SSH.
//! Passwords, process state and SSH key contents never belong to a profile.
use super::{URL_PATH, authority, parse_address};
use crate::sftp::Login;
use crate::tr::{profiles as text, remote as messages};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

const MAX_PROFILES: usize = 64;
const MAX_NAME: usize = 96;
const MAX_ADDRESS: usize = 4096;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct Profile {
    pub(super) name: String,
    pub(super) address: String,
    #[serde(default)]
    pub(super) login: Login,
}

#[derive(Default, Debug, PartialEq, Eq)]
pub(super) struct Fields {
    pub name: String,
    pub host: String,
    pub user: String,
    pub port: String,
    pub folder: String,
    pub login: Login,
}

/// Persist only the canonical server and user. Path data is stored separately
/// as native components and profile passwords never form part of an address.
pub(crate) fn valid_authority(value: &str) -> bool {
    value.len() <= MAX_ADDRESS
        && parse_address(value)
            .is_ok_and(|(endpoint, path)| path == Path::new(".") && authority(&endpoint) == value)
}

pub(super) fn uri(host: &str, path: &Path) -> String {
    if path == Path::new(".") {
        return format!("sftp://{host}");
    }
    format!(
        "sftp://{host}{}",
        percent_encoding::percent_encode(path.as_os_str().as_bytes(), URL_PATH)
    )
}

fn folder_text(path: &Path) -> String {
    if path == Path::new(".") {
        String::new()
    } else if let Some(value) = path.to_str()
        && !value.ends_with(char::is_whitespace)
    {
        value.replace('%', "%25")
    } else {
        percent_encoding::percent_encode(path.as_os_str().as_bytes(), URL_PATH).to_string()
    }
}

impl Fields {
    pub fn from_address(value: &str, name: String) -> Result<Self, String> {
        let (endpoint, path) = parse_address(value)?;
        Ok(Self {
            name,
            host: if endpoint.host.contains(':') {
                format!("[{}]", endpoint.host)
            } else {
                endpoint.host
            },
            user: endpoint.user,
            port: if endpoint.port == 0 {
                String::new()
            } else {
                endpoint.port.to_string()
            },
            folder: folder_text(&path),
            login: Login::Keys,
        })
    }

    pub fn address(&self) -> Result<String, String> {
        self.login.validate()?;
        let input = self.host.trim();
        let host = if input.parse::<std::net::Ipv6Addr>().is_ok() {
            format!("[{input}]")
        } else {
            input.to_owned()
        };
        let (mut endpoint, mut path) = parse_address(&host)?;
        let user = self.user.trim();
        if !user.is_empty() {
            if !endpoint.user.is_empty() && endpoint.user != user {
                return Err(text::CONFLICT.get().into());
            }
            if user.starts_with('-')
                || user.len() > 255
                || !user
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-+".contains(&b))
            {
                return Err(crate::tr::sftp::INVALID_USERNAME.get().into());
            }
            endpoint.user = user.to_owned();
        }
        let port = self.port.trim();
        if !port.is_empty() {
            let port = port
                .parse::<u16>()
                .ok()
                .filter(|n| *n > 0)
                .ok_or(messages::INVALID_PORT.get())?;
            if endpoint.port != 0 && endpoint.port != port {
                return Err(text::CONFLICT.get().into());
            }
            endpoint.port = port;
        }
        if !self.folder.is_empty() && self.folder != "." {
            if !self.folder.starts_with('/') {
                return Err(text::ABSOLUTE_FOLDER.get().into());
            }
            let (_, folder) = parse_address(&format!("{}{}", authority(&endpoint), self.folder))?;
            if path != Path::new(".") && path != folder {
                return Err(text::CONFLICT.get().into());
            }
            path = folder;
        }
        let address = uri(&authority(&endpoint), &path);
        if address.len() > MAX_ADDRESS || endpoint.host.len() > 255 || endpoint.user.len() > 255 {
            return Err(text::ADDRESS_TOO_LONG.get().into());
        }
        Ok(address)
    }

    pub fn profile(&self) -> Result<Profile, String> {
        let address = self.address()?;
        let name = self.name.trim();
        let name = if name.is_empty() {
            authority(&parse_address(&address)?.0)
        } else {
            name.to_string()
        };
        if !valid_name(&name) {
            return Err(text::INVALID_NAME.get().into());
        }
        Ok(Profile {
            name,
            address,
            login: self.login.clone(),
        })
    }
}

fn valid_name(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= MAX_NAME && !value.chars().any(char::is_control)
}

/// Do not discard unrelated tabs or preferences if a single saved
/// endpoint has been edited by hand or has an unknown authentication type.
pub(crate) fn read_profiles<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<Profile>, D::Error> {
    let value = serde_json::Value::deserialize(d)?;
    Ok(match value {
        serde_json::Value::Array(items) => items
            .into_iter()
            .filter_map(|value| serde_json::from_value(value).ok())
            .collect(),
        _ => Vec::new(),
    })
}

pub(crate) fn validate(profiles: &mut Vec<Profile>) {
    let mut names = HashSet::new();
    profiles.retain(|p| {
        valid_name(&p.name)
            && p.login.validate().is_ok()
            && p.address.len() <= MAX_ADDRESS
            && Fields::from_address(&p.address, String::new())
                .and_then(|f| f.address())
                .is_ok_and(|normalized| normalized == p.address)
            && names.insert(p.name.trim().to_lowercase())
    });
    profiles.truncate(MAX_PROFILES);
}

pub(super) fn put(
    profiles: &mut Vec<Profile>,
    index: Option<usize>,
    value: Profile,
) -> Result<usize, String> {
    let key = value.name.to_lowercase();
    if profiles
        .iter()
        .enumerate()
        .any(|(i, p)| Some(i) != index && p.name.trim().to_lowercase() == key)
    {
        return Err(text::DUPLICATE.get().into());
    }
    if let Some(i) = index {
        *profiles.get_mut(i).ok_or(text::UNKNOWN_PROFILE.get())? = value;
        return Ok(i);
    }
    if profiles.len() >= MAX_PROFILES {
        return Err(text::PROFILE_LIMIT.get().into());
    }
    profiles.push(value);
    Ok(profiles.len() - 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn addresses_round_trip_with_aliases_ipv6_and_escaped_folders() {
        for address in [
            "sftp://work",
            "sftp://maria@[::1]:2201/",
            "sftp://user@host/%D0%94%D0%BE%D0%BC%20%25%20%23",
            "sftp://host/%FF",
            "sftp://host/work%20",
        ] {
            let fields = Fields::from_address(address, "Workspace".into()).unwrap();
            assert_eq!(fields.address().unwrap(), address);
        }
        let fields = Fields {
            host: "::1".into(),
            user: "ci".into(),
            folder: "/Site files".into(),
            port: "2222".into(),
            ..Default::default()
        };
        assert_eq!(
            fields.address().unwrap(),
            "sftp://ci@[::1]:2222/Site%20files"
        );
        let p = Fields {
            host: "staging".into(),
            ..Default::default()
        }
        .profile()
        .unwrap();
        assert_eq!(
            (p.name.as_str(), p.address.as_str()),
            ("staging", "sftp://staging")
        );
    }

    #[test]
    fn invalid_or_ambiguous_details_are_never_saved() {
        for host in [
            "-V",
            "host:0",
            "a:b@host",
            "sftp://test:example@host",
            "sftp://host/../etc",
            "sftp://host/a?token=x",
            "sftp://host/a#part",
        ] {
            assert!(
                Fields {
                    host: host.into(),
                    ..Default::default()
                }
                .profile()
                .is_err(),
                "{host}"
            );
        }
        let data = Fields {
            host: "joe@disk:22/data".into(),
            user: "other".into(),
            ..Default::default()
        };
        assert!(data.address().is_err());
        assert!(
            Fields {
                host: "disk".into(),
                user: "joe@other".into(),
                ..Default::default()
            }
            .address()
            .is_err()
        );
        assert!(
            Fields {
                host: "disk".into(),
                folder: "docs".into(),
                ..Default::default()
            }
            .address()
            .is_err()
        );
    }

    #[test]
    fn authentication_is_metadata_only_and_credentials_do_not_roundtrip() {
        let mut state:crate::session::SessionState=serde_json::from_str(r#"{
            "places":{"sftp_profiles":[
                {"name":"lab","address":"sftp://dev@lab.invalid:2222","login":"password","password":"ignore-this-fixture"},
                {"name":"key","address":"sftp://server","login":{"identity":"~/test/key"}},
                {"name":"invalid","address":"sftp://other","login":{"unknown":"ignore-this-fixture"}},
                {"name":"uri","address":"sftp://user:ignore-this-fixture@host","login":"password"}
            ]}}"#).unwrap();
        state.validate();
        let profiles = &state.places.sftp_profiles;
        assert_eq!(profiles.len(), 2);
        assert_eq!(profiles[0].login, Login::Password);
        assert_eq!(profiles[1].login, Login::Identity("~/test/key".into()));
        let json = serde_json::to_value(state).unwrap();
        assert!(!json.to_string().contains("ignore-this-fixture"));
        assert!(json["places"]["sftp_profiles"][0].get("password").is_none());
    }

    #[test]
    fn saved_profiles_reload_after_a_process_restart() {
        use crate::session::{SessionState, SessionWriter};
        use crate::sftp::tests::Fixture;
        use std::{env, process::Command};

        const CHILD: &str = "ROVE_TEST_READ_PROFILES";
        let expected = [
            ("Server", Login::Password),
            ("Alias", Login::Keys),
            ("Other", Login::Identity("~/test/identity".into())),
        ]
        .map(|(name, login)| {
            Fields {
                name: name.into(),
                login,
                host: "lab.invalid".into(),
                user: "test".into(),
                port: "2222".into(),
                folder: "/Копии #1".into(),
            }
            .profile()
            .unwrap()
        });
        if env::var_os(CHILD).is_some() {
            // Read only the child's private session using the startup path.
            let root = env::current_dir().unwrap();
            assert_eq!(crate::session::state_path(), root.join("session.json"));
            let state = crate::session::load();
            assert_eq!(state.places.sftp_profiles, expected);
            for p in &state.places.sftp_profiles {
                let mut fields = Fields::from_address(&p.address, p.name.clone()).unwrap();
                fields.login = p.login.clone();
                assert_eq!(&fields.profile().unwrap(), p);
            }
            return;
        }

        let fixture = Fixture::new();
        let writer = SessionWriter::at(fixture.0.join("session.json"));
        let mut state = SessionState::default();
        for profile in expected {
            put(&mut state.places.sftp_profiles, None, profile).unwrap();
        }
        writer.store(state).unwrap();
        drop(writer);
        let output = Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                "remote::profiles::tests::saved_profiles_reload_after_a_process_restart",
            ])
            .env_clear()
            .current_dir(&fixture.0)
            .env(CHILD, "1")
            .env("HOME", &fixture.0)
            .env("ROVE_STATE_DIR", &fixture.0)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "{output:?}"
        );
    }

    #[test]
    fn saved_profiles_are_explicit_and_survive_session_roundtrip() {
        let mut state = crate::session::SessionState::default();
        let saved = &mut state.places.sftp_profiles;
        let mut fields = Fields {
            host: "test.example".into(),
            name: "Work".into(),
            ..Default::default()
        };
        assert_eq!(put(saved, None, fields.profile().unwrap()), Ok(0));
        fields.name = "WORK".into();
        assert!(put(saved, None, fields.profile().unwrap()).is_err());
        fields.folder = "/next".into();
        put(saved, Some(0), fields.profile().unwrap()).unwrap();
        let bytes = serde_json::to_vec(&state).unwrap();
        let mut loaded: crate::session::SessionState = serde_json::from_slice(&bytes).unwrap();
        loaded.validate();
        assert_eq!(loaded.places.sftp_profiles, state.places.sftp_profiles);
        assert_eq!(
            loaded.places.sftp_profiles[0].address,
            "sftp://test.example/next"
        );
        let mut profiles = loaded.places.sftp_profiles;
        profiles.push(Profile {
            name: "Unsafe".into(),
            address: "sftp://test:bad@host/path".into(),
            login: Login::Keys,
        });
        validate(&mut profiles);
        assert_eq!(profiles.len(), 1);
    }
}
