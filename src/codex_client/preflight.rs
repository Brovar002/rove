//! Capability checks use the CLI's pure schema generator, before auth or app-server startup.
//! cli/src/main.rs dispatches generate-json-schema directly to app-server-protocol's generator.
use serde_json::Value;
use std::fs;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

const MAX_SCHEMA: u64 = 32 * 1024 * 1024;
static VERIFIED: OnceLock<Mutex<Option<(PathBuf, u64, SystemTime)>>> = OnceLock::new();

pub(super) fn verify(
    executable: &Path,
    temp_root: &Path,
    cancellation: &AtomicBool,
) -> Result<(), String> {
    if cancellation.load(Ordering::Acquire) {
        return Err(crate::tr::codex::TASK_CANCELLED.get().into());
    }
    let executable = executable
        .canonicalize()
        .map_err(|error| error.to_string())?;
    let metadata = executable.metadata().map_err(|error| error.to_string())?;
    let fingerprint = (
        executable.clone(),
        metadata.len(),
        metadata.modified().map_err(|error| error.to_string())?,
    );
    let cache = VERIFIED.get_or_init(|| Mutex::new(None));
    if cache
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .as_ref()
        == Some(&fingerprint)
    {
        return Ok(());
    }
    let unique = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_err(|error| error.to_string())?
        .as_nanos();
    let directory =
        SchemaDirectory(temp_root.join(format!("schema-{}-{unique}", std::process::id())));
    fs::create_dir(&directory.0).map_err(|error| error.to_string())?;
    let mut child = Command::new(&executable)
        .args([
            "app-server",
            "generate-json-schema",
            "--experimental",
            "--out",
        ])
        .arg(&directory.0)
        .current_dir(temp_root)
        .env_clear()
        .env("PATH", super::executable_path())
        .env("RUST_LOG", "off")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(|error| crate::tr::codex::capability_check_failed(&error))?;
    let deadline = Instant::now() + Duration::from_secs(15);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline && !cancellation.load(Ordering::Acquire) => {
                std::thread::sleep(Duration::from_millis(10))
            }
            result => {
                crate::platform::unix::signal_group(child.id() as i32, libc::SIGKILL);
                let _ = child.kill();
                let _ = child.wait();
                return Err(match result {
                    Err(error) => error.to_string(),
                    _ if cancellation.load(Ordering::Acquire) => {
                        crate::tr::codex::TASK_CANCELLED.get().into()
                    }
                    _ => crate::tr::codex::PROTOCOL_TIMEOUT.get().into(),
                });
            }
        }
    };
    if !status.success() {
        return Err(crate::tr::codex::schema_generation_failed(&status));
    }
    let path = directory
        .0
        .join("codex_app_server_protocol.v2.schemas.json");
    let path = if path.is_file() {
        path
    } else {
        directory.0.join("codex_app_server_protocol.schemas.json")
    };
    let metadata = fs::symlink_metadata(&path)
        .map_err(|error| crate::tr::codex::schema_creation_failed(&error))?;
    if !metadata.is_file() || metadata.file_type().is_symlink() || metadata.len() > MAX_SCHEMA {
        return Err(crate::tr::codex::UNSUPPORTED_SCHEMA_FILE.get().into());
    }
    let schema: Value = serde_json::from_slice(&fs::read(path).map_err(|error| error.to_string())?)
        .map_err(|error| crate::tr::codex::invalid_schema(&error))?;
    validate(&schema)?;
    *cache.lock().unwrap_or_else(|error| error.into_inner()) = Some(fingerprint);
    Ok(())
}

struct SchemaDirectory(PathBuf);
impl Drop for SchemaDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(super) fn validate(schema: &Value) -> Result<(), String> {
    for name in ["TurnStartParams", "ThreadStartParams", "ThreadResumeParams"] {
        let fields = definition(schema, name)
            .and_then(|value| value.get("properties"))
            .ok_or_else(|| crate::tr::codex::missing_schema_field(&name))?;
        for key in ["permissions", "runtimeWorkspaceRoots"] {
            if fields.get(key).is_none() {
                return Err(crate::tr::codex::CliUpdateRequired {
                    key: &key,
                    name: &name,
                }
                .render());
            }
        }
        if name != "TurnStartParams" && fields.get("config").is_none() {
            return Err(crate::tr::codex::ISOLATION_UNSUPPORTED.get().into());
        }
    }
    for name in ["ThreadStartResponse", "ThreadResumeResponse"] {
        if definition(schema, name)
            .and_then(|value| value.pointer("/properties/activePermissionProfile"))
            .is_none()
        {
            return Err(crate::tr::codex::PROFILE_UNVERIFIED.get().into());
        }
    }
    Ok(())
}

fn definition<'a>(schema: &'a Value, name: &str) -> Option<&'a Value> {
    for group in ["definitions", "$defs"] {
        if let Some(definitions) = schema.get(group).and_then(Value::as_object) {
            if let Some(value) = definitions.get(name) {
                return Some(value);
            }
            if let Some((_, value)) = definitions
                .iter()
                .find(|(key, _)| key.rsplit(['/', ':']).next() == Some(name))
            {
                return Some(value);
            }
        }
    }
    schema.get(name)
}
