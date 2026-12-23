//! Small, versioned application state. Loading never changes the filesystem.

use crate::platform::paths::home_directory;
use serde::{Deserialize, Serialize};
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Duration;

const VERSION: u32 = 1;
const MAX_STATE_BYTES: u64 = 1024 * 1024;
const MAX_TABS: usize = 32;
static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionState {
    pub version: u32,
    pub places: Places,
    pub panes: [PaneState; 2],
    pub active_pane: usize,
    pub show_hidden: bool,
    pub window: WindowState,
    pub terminal_height: Option<f32>,
}

// Discard an unreadable preset independently. A future field or damaged
// entry must not reset the rest of the user's saved tabs and preferences.
fn read_presets<'de, D: serde::Deserializer<'de>, T: serde::de::DeserializeOwned>(
    deserializer: D,
) -> Result<Vec<T>, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(match value {
        serde_json::Value::Array(items) => items
            .into_iter()
            .filter_map(|item| serde_json::from_value(item).ok())
            .collect(),
        _ => Vec::new(),
    })
}

impl Default for Places {
    fn default() -> Self {
        Self {
            theme: Default::default(),
            density: Default::default(),
            icons: true,
            function_bar: true,
            shortcuts: Default::default(),
            automation: Default::default(),
            language: Default::default(),
            flows: Vec::new(),
            favorites: Vec::new(),
            workspaces: Vec::new(),
            sftp_profiles: Vec::new(),
            rename_presets: Vec::new(),
            organize_presets: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Places {
    pub theme: crate::theme::Theme,
    pub density: crate::theme::Density,
    pub icons: bool,
    pub function_bar: bool,
    pub shortcuts: crate::shortcuts::Shortcuts,
    pub automation: crate::app::automation::Book,
    pub language: crate::i18n::Language,
    pub flows: Vec<crate::pipeline::Template>,
    pub favorites: Vec<Bookmark>,
    pub workspaces: Vec<Workspace>,
    #[serde(
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "read_presets"
    )]
    pub(crate) rename_presets: Vec<crate::bulk::Preset>,
    #[serde(
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "read_presets"
    )]
    pub(crate) organize_presets: Vec<crate::organize::Preset>,
    #[serde(deserialize_with = "crate::remote::profiles::read_profiles")]
    pub(crate) sftp_profiles: Vec<crate::remote::profiles::Profile>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Bookmark(#[serde(with = "stored_path")] pub PathBuf);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Workspace {
    pub name: String,
    pub panes: [PaneState; 2],
    pub active_pane: usize,
    pub show_hidden: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PaneState {
    pub tabs: Vec<TabState>,
    pub active_tab: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TabState {
    #[serde(with = "stored_path")]
    pub path: PathBuf,
    pub sort: SavedSort,
    pub descending: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SavedSort {
    Extension,
    Size,
    Modified,
    #[default]
    #[serde(other)]
    Name,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowState {
    pub x: Option<f32>,
    pub y: Option<f32>,
    pub width: f32,
    pub height: f32,
}

impl Default for SessionState {
    fn default() -> Self {
        let home = home_directory();
        let current = std::env::current_dir()
            .ok()
            .filter(|path| path.is_dir())
            .unwrap_or_else(|| home.clone());
        let downloads = crate::platform::paths::downloads_directory(&home);
        let right = if downloads.is_dir() {
            downloads
        } else {
            home.clone()
        };
        Self {
            version: VERSION,
            places: Places::default(),
            panes: [PaneState::at(current), PaneState::at(right)],
            active_pane: 0,
            show_hidden: false,
            window: WindowState::default(),
            terminal_height: None,
        }
    }
}

impl Default for PaneState {
    fn default() -> Self {
        Self::at(home_directory())
    }
}

impl PaneState {
    pub fn at(path: PathBuf) -> Self {
        Self {
            tabs: vec![TabState {
                path,
                ..TabState::default()
            }],
            active_tab: 0,
        }
    }
}

impl Default for TabState {
    fn default() -> Self {
        Self {
            path: home_directory(),
            sort: SavedSort::Name,
            descending: false,
        }
    }
}

impl Default for WindowState {
    fn default() -> Self {
        Self {
            x: None,
            y: None,
            width: 1280.0,
            height: 800.0,
        }
    }
}

impl SessionState {
    pub fn validate(&mut self) {
        self.version = VERSION;
        self.places.automation.validate();
        self.places
            .rename_presets
            .truncate(crate::bulk::MAX_PRESETS);
        self.places
            .organize_presets
            .truncate(crate::organize::MAX_PRESETS);
        let mut names = std::collections::HashSet::new();
        self.places
            .rename_presets
            .retain(|p| p.valid() && names.insert(p.name.to_lowercase()));
        names.clear();
        self.places
            .organize_presets
            .retain(|p| p.valid() && names.insert(p.name.to_lowercase()));
        self.active_pane = self.active_pane.min(1);
        self.places
            .flows
            .retain(|f| f.validate().is_ok() && !f.reserved_name());
        self.places.flows.truncate(crate::pipeline::MAX_TEMPLATES);
        self.places.favorites.retain(|p| {
            p.0.is_absolute()
                && p.0.as_os_str().len() <= 8192
                && !p.0.as_os_str().as_bytes().contains(&0)
        });
        self.places.favorites.truncate(128);
        crate::remote::profiles::validate(&mut self.places.sftp_profiles);
        self.places.workspaces.retain(|w| {
            !w.name.trim().is_empty()
                && w.name.len() <= 256
                && !w.name.chars().any(char::is_control)
        });
        self.places.workspaces.truncate(32);
        for workspace in &mut self.places.workspaces {
            workspace.active_pane = workspace.active_pane.min(1);
        }
        for pane in self
            .panes
            .iter_mut()
            .chain(self.places.workspaces.iter_mut().flat_map(|w| &mut w.panes))
        {
            pane.tabs.truncate(MAX_TABS);
            if pane.tabs.is_empty() {
                pane.tabs.push(TabState::default());
            }
            pane.active_tab = pane.active_tab.min(pane.tabs.len() - 1);
            for tab in &mut pane.tabs {
                let bytes = tab.path.as_os_str().as_bytes();
                if bytes.is_empty() || bytes.len() > 8192 || bytes.contains(&0) {
                    tab.path = home_directory();
                } else if !tab.path.is_absolute() {
                    tab.path = home_directory().join(&tab.path);
                }
            }
        }
        self.window.width = finite_clamp(self.window.width, 940.0, 8192.0, 1280.0);
        self.window.height = finite_clamp(self.window.height, 560.0, 8192.0, 800.0);
        self.window.x = self
            .window
            .x
            .filter(|value| value.is_finite() && value.abs() <= 100_000.0);
        self.window.y = self
            .window
            .y
            .filter(|value| value.is_finite() && value.abs() <= 100_000.0);
        self.terminal_height = self
            .terminal_height
            .filter(|value| value.is_finite())
            .map(|value| value.clamp(80.0, self.window.height - 200.0));
    }
}

pub fn state_path() -> PathBuf {
    crate::platform::paths::state_directory().join("session.json")
}

pub fn load() -> SessionState {
    load_from(&state_path())
}

/// Coalesces UI snapshots on a sleeping worker. Drop saves the latest snapshot
/// and joins the worker, so application shutdown does not discard queued state.
pub struct SessionWriter {
    sender: Option<mpsc::Sender<WriterMessage>>,
    worker: Option<JoinHandle<()>>,
    error: Arc<Mutex<Option<String>>>,
}

enum WriterMessage {
    Store(Box<SessionState>),
    Flush(mpsc::Sender<io::Result<()>>),
    Discard,
    Shutdown,
}

impl SessionWriter {
    pub fn new() -> Self {
        Self::at(state_path())
    }

    pub fn at(path: PathBuf) -> Self {
        let initial = load_from(&path);
        Self::with_initial(path, initial)
    }

    pub(crate) fn with_initial(path: PathBuf, initial: SessionState) -> Self {
        let (sender, receiver) = mpsc::channel();
        let error = Arc::new(Mutex::new(None));
        let worker_error = Arc::clone(&error);
        match thread::Builder::new()
            .name("rove-session".into())
            .spawn(move || {
                run_writer(path, initial, receiver, worker_error);
            }) {
            Ok(worker) => Self {
                sender: Some(sender),
                worker: Some(worker),
                error,
            },
            Err(failure) => {
                *error
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(failure.to_string());
                Self {
                    sender: None,
                    worker: None,
                    error,
                }
            }
        }
    }

    pub fn store(&self, state: SessionState) -> io::Result<()> {
        self.send(WriterMessage::Store(Box::new(state)))
    }

    /// Blocks until earlier snapshots have been committed. Use when explicitly
    /// saving or shutting down, rather than on every UI update.
    pub fn flush(&self) -> io::Result<()> {
        let (sender, receiver) = mpsc::channel();
        self.send(WriterMessage::Flush(sender))?;
        receiver.recv().map_err(|_| {
            io::Error::new(
                io::ErrorKind::BrokenPipe,
                crate::tr::session::WRITER_STOPPED.get(),
            )
        })?
    }

    /// Only after the user chose to leave a failed session save behind.
    /// Shutdown and Drop must not retry a discarded snapshot.
    pub(crate) fn discard_pending(&self) {
        let _ = self.send(WriterMessage::Discard);
    }

    pub fn last_error(&self) -> Option<String> {
        self.error
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn send(&self, message: WriterMessage) -> io::Result<()> {
        self.sender
            .as_ref()
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    self.last_error()
                        .unwrap_or_else(|| crate::tr::session::WRITER_UNAVAILABLE.get().into()),
                )
            })?
            .send(message)
            .map_err(|_| {
                io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    crate::tr::session::WRITER_STOPPED.get(),
                )
            })
    }
}

impl Default for SessionWriter {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for SessionWriter {
    fn drop(&mut self) {
        if let Some(sender) = self.sender.take() {
            let _ = sender.send(WriterMessage::Shutdown);
        }
        if let Some(worker) = self.worker.take()
            && worker.join().is_err()
        {
            *self
                .error
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                Some(crate::tr::session::WRITER_CRASHED.get().into());
        }
    }
}

fn run_writer(
    path: PathBuf,
    mut baseline: SessionState,
    receiver: mpsc::Receiver<WriterMessage>,
    error: Arc<Mutex<Option<String>>>,
) {
    let mut pending = None;
    let mut debounce = false;
    loop {
        let message = if debounce {
            receiver.recv_timeout(Duration::from_millis(100))
        } else {
            receiver
                .recv()
                .map_err(|_| mpsc::RecvTimeoutError::Disconnected)
        };
        match message {
            Ok(WriterMessage::Store(state)) => {
                pending = Some(*state);
                debounce = true;
            }
            Ok(WriterMessage::Discard) => {
                pending = None;
                debounce = false;
            }
            Ok(WriterMessage::Flush(reply)) => {
                let result = persist_pending(&path, &mut baseline, &mut pending, &error);
                let _ = reply.send(result);
                debounce = false;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let _ = persist_pending(&path, &mut baseline, &mut pending, &error);
                debounce = false;
            }
            Ok(WriterMessage::Shutdown) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                let _ = persist_pending(&path, &mut baseline, &mut pending, &error);
                return;
            }
        }
    }
}

fn persist_pending(
    path: &Path,
    baseline: &mut SessionState,
    pending: &mut Option<SessionState>,
    error: &Mutex<Option<String>>,
) -> io::Result<()> {
    let Some(state) = pending.as_ref() else {
        return Ok(());
    };
    let result = save_to(path, baseline, state);
    *error
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) =
        result.as_ref().err().map(ToString::to_string);
    if result.is_ok() {
        // Keep this window's submitted snapshot as the baseline. Adopting
        // merged disk fields here would undo them on the next autosave.
        *baseline = state.clone();
        *pending = None;
    }
    result
}

/// Missing, malformed, oversized, and unsupported-version files use defaults.
pub fn load_from(path: &Path) -> SessionState {
    read_state(path).unwrap_or_default()
}

fn read_state(path: &Path) -> io::Result<SessionState> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > MAX_STATE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            crate::tr::session::INVALID_FILE.get(),
        ));
    }
    let mut bytes = Vec::new();
    file.take(MAX_STATE_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_STATE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            crate::tr::session::FILE_TOO_LARGE.get(),
        ));
    }
    let mut state: SessionState = serde_json::from_slice(&bytes)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    if state.version > VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            crate::tr::session::UNSUPPORTED_VERSION.get(),
        ));
    }
    state.validate();
    Ok(state)
}

/// Merge only preferences actually edited in this window. A concurrent edit
/// to the same preference needs review rather than silently dropping a list.
fn merge_preferences(previous: &Places, current: &Places, next: &mut Places) -> io::Result<()> {
    macro_rules! field {
        ($name:ident) => {
            if next.$name == previous.$name {
                next.$name.clone_from(&current.$name);
            } else if current.$name != previous.$name && next.$name != current.$name {
                return Err(io::Error::other(crate::tr::review::SESSION_CONFLICT.get()));
            }
        };
    }
    field!(theme);
    field!(density);
    field!(icons);
    field!(function_bar);
    field!(shortcuts);
    field!(automation);
    field!(language);
    field!(flows);
    field!(favorites);
    field!(workspaces);
    field!(rename_presets);
    field!(organize_presets);
    field!(sftp_profiles);
    Ok(())
}

fn save_to(path: &Path, baseline: &SessionState, state: &SessionState) -> io::Result<()> {
    let mut state = state.clone();
    state.validate();
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                crate::tr::session::MISSING_PARENT.get(),
            )
        })?;
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)?;
    // A rename changes the session inode. Serialize the entire read/merge/
    // publish cycle on the stable parent descriptor shared by both processes.
    let directory = fs::File::open(parent)?;
    directory.lock()?;
    match read_state(path) {
        Ok(current) => {
            merge_preferences(&baseline.places, &current.places, &mut state.places)?;
            if state.show_hidden == baseline.show_hidden {
                state.show_hidden = current.show_hidden;
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let bytes = serde_json::to_vec_pretty(&state)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    if bytes.len() as u64 > MAX_STATE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            crate::tr::session::DATA_TOO_LARGE.get(),
        ));
    }
    let sequence = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
    let temporary = parent.join(format!(".session-{}-{sequence}.tmp", std::process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)?;
    let result = (|| {
        file.write_all(&bytes)?;
        file.sync_all()?;
        // Loading defaults must never turn a failed read into consent to
        // discard a newer session, an unreadable file or a broken document.
        if let Err(error) = read_state(path)
            && error.kind() != io::ErrorKind::NotFound
        {
            return Err(error);
        }
        fs::rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn finite_clamp(value: f32, minimum: f32, maximum: f32, fallback: f32) -> f32 {
    if value.is_finite() {
        value.clamp(minimum, maximum)
    } else {
        fallback
    }
}

// Strings keep normal session files readable. A byte array preserves the rare
// Unix filename that cannot be represented by Unicode without losing its path.
pub(crate) mod stored_path {
    use serde::{Deserialize, Deserializer, Serializer};
    use std::ffi::OsString;
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    use std::path::{Path, PathBuf};

    pub fn serialize<S: Serializer>(path: &Path, serializer: S) -> Result<S::Ok, S::Error> {
        match path.to_str() {
            Some(path) => serializer.serialize_str(path),
            None => serializer.serialize_bytes(path.as_os_str().as_bytes()),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<PathBuf, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum StoredPath {
            Text(String),
            Bytes(Vec<u8>),
        }
        Ok(match StoredPath::deserialize(deserializer)? {
            StoredPath::Text(path) => PathBuf::from(path),
            StoredPath::Bytes(bytes) => PathBuf::from(OsString::from_vec(bytes)),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    #[test]
    fn malformed_templates_do_not_reset_the_session_or_replace_a_good_rule() {
        let good =
            serde_json::json!({"name":"Receipts","pattern":"Invoices/{name}{ext}","mask":"*.pdf"});
        let mut state:SessionState=serde_json::from_value(serde_json::json!({
            "version":1,"active_pane":1,
            "places":{"organize_presets":[{},good,{"name":"receipts","pattern":"Other/{name}{ext}","mask":"*"},{"name":"Escape","pattern":"../new","mask":"*"}],
            "rename_presets":[{"name":"broken","settings":{"pattern":false}}] }
        })).unwrap();
        state.validate();
        assert_eq!(state.active_pane, 1);
        assert!(state.places.rename_presets.is_empty());
        assert_eq!(state.places.organize_presets.len(), 1);
        assert_eq!(
            state.places.organize_presets[0].pattern,
            "Invoices/{name}{ext}"
        );
        let json = serde_json::to_value(state).unwrap();
        assert_eq!(
            json["places"]["organize_presets"],
            serde_json::json!([good])
        );
    }

    #[test]
    fn visual_preferences_preserve_legacy_tabs_and_round_trip() {
        let mut state: SessionState =
            serde_json::from_str(r#"{"version":1,"places":{"language":"ru","theme":"retired"}}"#)
                .unwrap();
        assert_eq!(state.places.theme, crate::theme::Theme::Arch);
        assert!(state.places.icons && state.places.function_bar);
        state.places.theme = crate::theme::Theme::Dusk;
        state.places.density = crate::theme::Density::Spacious;
        state.places.icons = false;
        state.places.function_bar = false;
        state
            .places
            .shortcuts
            .set(0, crate::shortcuts::Shortcut::Git);
        let persisted = serde_json::to_string(&state).unwrap();
        assert_eq!(state, serde_json::from_str(&persisted).unwrap());
    }

    #[test]
    fn missing_or_unknown_language_defaults_to_english() {
        use crate::i18n::Language;
        assert_eq!(SessionState::default().places.language, Language::En);
        for json in [
            r#"{"version":1}"#,
            r#"{"places":{}}"#,
            r#"{"places":{"language":"unknown"}}"#,
        ] {
            let state: SessionState = serde_json::from_str(json).unwrap();
            assert_eq!(state.places.language, Language::En);
        }
    }

    #[test]
    fn explicit_language_survives_restart_with_saved_places() {
        use crate::i18n::Language;
        let fixture = Fixture::new();
        let mut state: SessionState =
            serde_json::from_str(r#"{"version":1,"places":{"language":"ru"}}"#).unwrap();
        assert_eq!(state.places.language, Language::Ru);
        state
            .places
            .favorites
            .push(Bookmark(PathBuf::from(OsString::from_vec(vec![47, 255]))));
        state.places.workspaces.push(Workspace {
            name: "Design".into(),
            panes: state.panes.clone(),
            active_pane: 1,
            show_hidden: true,
        });
        for lang in [Language::Ru, Language::En] {
            state.places.language = lang;
            save_to(&fixture.path(), &load_from(&fixture.path()), &state).unwrap();
            assert_eq!(load_from(&fixture.path()).places, state.places);
        }
    }

    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
            let directory =
                std::env::temp_dir().join(format!("rove-session-{}-{id}", std::process::id()));
            fs::create_dir(&directory).unwrap();
            Self(directory)
        }
        fn path(&self) -> PathBuf {
            self.0.join("session.json")
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn missing_corrupt_and_future_states_have_usable_defaults() {
        let fixture = Fixture::new();
        assert_eq!(load_from(&fixture.path()).panes[0].tabs.len(), 1);
        fs::write(fixture.path(), b"{broken json").unwrap();
        assert_eq!(load_from(&fixture.path()).version, VERSION);
        fs::write(fixture.path(), br#"{"version":999,"show_hidden":true}"#).unwrap();
        assert!(!load_from(&fixture.path()).show_hidden);
    }

    #[test]
    fn autosave_preserves_unreadable_or_newer_sessions_until_repaired() {
        let fixture = Fixture::new();
        let path = fixture.path();
        let writer = SessionWriter::at(path.clone());
        for original in [
            br#"{"version":999,"unknown":"keep me"}"#.to_vec(),
            b"{broken json".to_vec(),
            vec![b'x'; MAX_STATE_BYTES as usize + 1],
        ] {
            fs::write(&path, &original).unwrap();
            writer.store(load_from(&path)).unwrap();
            assert!(writer.flush().is_err());
            assert!(writer.last_error().is_some());
            assert_eq!(fs::read(&path).unwrap(), original);
            assert_eq!(fs::read_dir(&fixture.0).unwrap().count(), 1);
        }

        // A repair made outside Rove must also work without restarting it.
        fs::write(&path, br#"{"version":0,"show_hidden":true}"#).unwrap();
        writer.store(load_from(&path)).unwrap();
        writer.flush().unwrap();
        assert!(writer.last_error().is_none());
        assert!(read_state(&path).unwrap().show_hidden);
        assert!(
            fs::read_to_string(path)
                .unwrap()
                .contains(&format!(r#""version": {VERSION}"#))
        );
    }

    #[test]
    fn session_writer_refuses_to_replace_a_symlink() {
        let fixture = Fixture::new();
        let target = fixture.0.join("other");
        fs::write(&target, b"{}").unwrap();
        std::os::unix::fs::symlink(&target, fixture.path()).unwrap();
        let writer = SessionWriter::at(fixture.path());
        writer.store(SessionState::default()).unwrap();
        assert!(writer.flush().is_err());
        drop(writer);
        assert!(fixture.path().is_symlink());
        assert_eq!(fs::read(target).unwrap(), b"{}");
        assert_eq!(fs::read_dir(&fixture.0).unwrap().count(), 2);
    }

    #[test]
    fn old_fields_receive_defaults_and_indices_are_clamped() {
        let fixture = Fixture::new();
        fs::write(fixture.path(), br#"{"panes":[{"tabs":[{"path":"/tmp"}],"active_tab":99},{"tabs":[]}],"active_pane":8,"show_hidden":true,"window":{"width":10,"height":900}}"#).unwrap();
        let state = load_from(&fixture.path());
        assert_eq!(state.panes[0].tabs[0].path, Path::new("/tmp"));
        assert_eq!(state.panes[0].tabs[0].sort, SavedSort::Name);
        assert_eq!(state.panes[0].active_tab, 0);
        assert_eq!(state.panes[1].tabs.len(), 1);
        assert_eq!(state.active_pane, 1);
        assert_eq!(state.window.width, 940.0);
        assert_eq!(state.window.height, 900.0);
        assert!(state.show_hidden);
    }

    #[test]
    fn atomic_roundtrip_preserves_native_paths_and_replaces_state() {
        let fixture = Fixture::new();
        let mut state = SessionState::default();
        state.panes[0].tabs[0].path = PathBuf::from(OsString::from_vec(b"/tmp/file-\xff".to_vec()));
        state.panes[0].tabs[0].sort = SavedSort::Modified;
        state.panes[0].tabs[0].descending = true;
        state.terminal_height = Some(180.0);
        save_to(&fixture.path(), &load_from(&fixture.path()), &state).unwrap();
        let restored = load_from(&fixture.path());
        assert_eq!(restored.panes[0].tabs[0].path, state.panes[0].tabs[0].path);
        assert_eq!(restored.panes[0].tabs[0].sort, SavedSort::Modified);
        assert!(restored.panes[0].tabs[0].descending);
        state.show_hidden = true;
        save_to(&fixture.path(), &load_from(&fixture.path()), &state).unwrap();
        assert!(load_from(&fixture.path()).show_hidden);
        assert_eq!(fs::read_dir(&fixture.0).unwrap().count(), 1);
    }

    #[test]
    fn writer_flush_and_drop_commit_the_latest_snapshot() {
        let fixture = Fixture::new();
        let writer = SessionWriter::at(fixture.path());
        let mut state = SessionState::default();
        for index in 0..20 {
            state.window.width = 1000.0 + index as f32;
            writer.store(state.clone()).unwrap();
        }
        writer.flush().unwrap();
        assert_eq!(load_from(&fixture.path()).window.width, 1019.0);
        assert!(writer.last_error().is_none());
        state.show_hidden = true;
        writer.store(state).unwrap();
        drop(writer);
        assert!(load_from(&fixture.path()).show_hidden);

        let blocker = fixture.0.join("ordinary-file");
        fs::write(&blocker, b"not a directory").unwrap();
        let writer = SessionWriter::at(blocker.join("session.json"));
        writer.store(SessionState::default()).unwrap();
        assert!(writer.flush().is_err());
        assert!(writer.last_error().is_some());
    }

    #[test]
    fn stale_window_keeps_new_favorites_across_repeated_saves() {
        let temp = Fixture::new();
        let path = temp.path();
        let first = SessionWriter::at(path.clone());
        let second = SessionWriter::at(path.clone());
        let mut a = SessionState::default();
        let mut b = a.clone();
        a.places.favorites.push(Bookmark(PathBuf::from("/demo")));
        first.store(a.clone()).unwrap();
        first.flush().unwrap();
        for pane in [1, 0] {
            b.active_pane = pane;
            b.places.icons = false;
            second.store(b.clone()).unwrap();
            second.flush().unwrap();
            let saved = load_from(&path);
            assert_eq!(saved.places.favorites, a.places.favorites);
            assert!(!saved.places.icons);
            assert_eq!(saved.active_pane, pane);
        }
        b.places
            .favorites
            .push(Bookmark(PathBuf::from("/different")));
        second.store(b).unwrap();
        assert!(second.flush().is_err());
        assert_eq!(load_from(&path).places.favorites, a.places.favorites);
        // Cancelling the quit prompt leaves the conflict pending.
        assert!(second.flush().is_err());
        second.discard_pending();
        second.flush().unwrap();
        drop(second);
        assert_eq!(load_from(&path).places.favorites, a.places.favorites);
    }

    #[test]
    fn concurrent_windows_do_not_lose_independent_settings() {
        let temp = Fixture::new();
        let path = temp.path();
        let base = SessionState::default();
        let mut a = base.clone();
        a.places.icons = false;
        let mut b = base.clone();
        b.places.favorites.push(Bookmark("/other".into()));
        thread::scope(|s| {
            s.spawn(|| save_to(&path, &base, &a).unwrap());
            s.spawn(|| save_to(&path, &base, &b).unwrap());
        });
        let saved = load_from(&path);
        assert_eq!(saved.places.favorites, b.places.favorites);
        assert!(!saved.places.icons);
    }
}
