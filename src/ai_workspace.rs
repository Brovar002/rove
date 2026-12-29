//! Isolated task snapshots and reviewed filesystem changes. This module never runs an agent.

mod apply;
mod branch;
mod hunks;
#[cfg(test)]
mod tests;

use crate::platform::fs as platform_fs;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{CString, OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub use apply::ApplyReport;
pub use hunks::Hunk;

const MAX_RECORD_BYTES: u64 = 32 * 1024 * 1024;
const MAX_EXCLUSION_EXAMPLES: usize = 256;
static NEXT_ID: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WorkspaceOptions {
    #[serde(default, with = "optional_path_bytes")]
    pub store_root: Option<PathBuf>,
    pub max_entries: usize,
    pub max_total_bytes: u64,
    pub max_file_bytes: u64,
    pub max_preview_bytes: usize,
}

impl Default for WorkspaceOptions {
    fn default() -> Self {
        Self {
            store_root: None,
            max_entries: 20_000,
            max_total_bytes: 512 * 1024 * 1024,
            max_file_bytes: 64 * 1024 * 1024,
            max_preview_bytes: 128 * 1024,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ExclusionSummary {
    pub total: usize,
    pub entries: Vec<ExcludedPath>,
    pub omitted: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ExcludedPath {
    #[serde(with = "path_bytes")]
    pub path: PathBuf,
    pub reason: String,
}

impl ExclusionSummary {
    fn add(&mut self, path: PathBuf, reason: &str) {
        self.total += 1;
        if self.entries.len() < MAX_EXCLUSION_EXAMPLES {
            self.entries.push(ExcludedPath {
                path,
                reason: reason.into(),
            });
        } else {
            self.omitted += 1;
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum EntryKind {
    File,
    Directory,
    Symlink,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct EntryStamp {
    pub kind: EntryKind,
    pub size: u64,
    pub mode: u32,
    pub hash: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum ChangeKind {
    Added,
    Modified,
    Deleted,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Change {
    #[serde(with = "path_bytes")]
    pub path: PathBuf,
    pub kind: ChangeKind,
    pub before: Option<EntryStamp>,
    pub after: Option<EntryStamp>,
    /// Generated on demand by Workspace::preview, avoiding a large batch allocation.
    pub preview: String,
    pub preview_truncated: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Review {
    pub changes: Vec<Change>,
    pub exclusions: ExclusionSummary,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Workspace {
    pub id: String,
    #[serde(with = "path_bytes")]
    pub task_dir: PathBuf,
    #[serde(with = "path_bytes")]
    pub source_root: PathBuf,
    #[serde(with = "path_bytes")]
    pub baseline_root: PathBuf,
    #[serde(with = "path_bytes")]
    pub working_root: PathBuf,
    pub exclusions: ExclusionSummary,
    #[serde(skip)]
    pub(crate) included: IncludedPaths,
    options: WorkspaceOptions,
    source_identity: Identity,
    baseline_identity: Identity,
    working_identity: Identity,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct Identity {
    device: u64,
    inode: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct ManifestEntry {
    #[serde(with = "path_bytes")]
    path: PathBuf,
    stamp: EntryStamp,
}

#[derive(Serialize, Deserialize)]
struct Record {
    version: u32,
    workspace: Workspace,
    baseline: Vec<ManifestEntry>,
}

type Manifest = BTreeMap<PathBuf, EntryStamp>;

#[derive(Clone, Debug, Default)]
pub(crate) struct IncludedPaths {
    pub total: usize,
    pub examples: Vec<PathBuf>,
}

impl IncludedPaths {
    fn new<'a>(paths: impl ExactSizeIterator<Item = &'a PathBuf>) -> Self {
        Self {
            total: paths.len(),
            examples: paths.take(16).cloned().collect(),
        }
    }
}

pub fn default_store_root() -> PathBuf {
    crate::platform::paths::task_directory()
}

impl Workspace {
    #[cfg(test)]
    pub fn prepare_with_options(
        source_root: &Path,
        selected: &[PathBuf],
        options: WorkspaceOptions,
    ) -> io::Result<Self> {
        Self::prepare(source_root, selected, options, &AtomicBool::new(false))
    }

    pub fn prepare(
        source_root: &Path,
        selected: &[PathBuf],
        options: WorkspaceOptions,
        cancel: &AtomicBool,
    ) -> io::Result<Self> {
        check_cancel(cancel)?;
        validate_options(&options)?;
        // The relative scan below never sees a sensitive parent of the
        // workspace. Check both the chosen name and the resolved directory.
        validate_source_root(source_root)?;
        let source_root = fs::canonicalize(source_root)?;
        validate_source_root(&source_root)?;
        let selected = normalize_selection(&source_root, selected, options.max_entries, cancel)?;
        let source = Dir::open_absolute(&source_root)?;
        let store = options
            .store_root
            .clone()
            .unwrap_or_else(default_store_root);
        fs::create_dir_all(&store)?;
        let store = fs::canonicalize(store)?;
        if store == source_root {
            return Err(invalid(
                crate::tr::workspace::SEPARATE_STORAGE_REQUIRED.get(),
            ));
        }
        let store_directory = Dir::open_absolute(&store)?;
        let id = fresh_id();
        let task_dir = store.join(&id);
        let cleanup_path = task_dir.clone();
        store_directory.mkdir(OsStr::new(&id), 0o700)?;
        let task = store_directory.child(OsStr::new(&id))?;
        let result = (|| {
            task.mkdir(OsStr::new("baseline"), 0o700)?;
            task.mkdir(OsStr::new("working"), 0o700)?;
            let baseline = task.child(OsStr::new("baseline"))?;
            let working = task.child(OsStr::new("working"))?;
            let storage_relative = store.strip_prefix(&source_root).ok();
            let mut exclusions = ExclusionSummary::default();
            let manifest = scan(
                &source,
                &selected,
                &options,
                &mut exclusions,
                storage_relative,
                cancel,
            )?;
            if !selected.is_empty() && manifest.is_empty() {
                return Err(invalid(crate::tr::workspace::SELECTION_EXCLUDED.get()));
            }
            copy_manifest(&source, &baseline, &manifest, &options, cancel)?;
            copy_manifest(&baseline, &working, &manifest, &options, cancel)?;
            check_cancel(cancel)?;
            let workspace = Self {
                id,
                task_dir: task_dir.clone(),
                source_root,
                baseline_root: task_dir.join("baseline"),
                working_root: task_dir.join("working"),
                included: IncludedPaths::new(manifest.keys()),
                exclusions,
                options,
                source_identity: source.identity()?,
                baseline_identity: baseline.identity()?,
                working_identity: working.identity()?,
            };
            let record = Record {
                version: 1,
                workspace: workspace.clone(),
                baseline: manifest
                    .into_iter()
                    .map(|(path, stamp)| ManifestEntry { path, stamp })
                    .collect(),
            };
            write_json(&task, "workspace.json", &record)?;
            check_cancel(cancel)?;
            Ok(workspace)
        })();
        if result.is_err() {
            // This task directory was created above and has never been exposed to an agent.
            let _ = fs::remove_dir_all(cleanup_path);
        }
        result
    }

    pub fn load(task_dir: &Path) -> io::Result<Self> {
        let canonical = fs::canonicalize(task_dir)?;
        let task = Dir::open_absolute(&canonical)?;
        let record: Record = read_json(&task, "workspace.json")?;
        validate_record(&record, &canonical)?;
        let mut workspace = record.workspace;
        workspace.included = IncludedPaths::new(record.baseline.iter().map(|entry| &entry.path));
        Ok(workspace)
    }

    /// Check the exact copy after the user has had a chance to inspect it.
    /// No client should have created its own files yet.
    pub fn verify_initial_copy(&self, cancel: &AtomicBool) -> io::Result<()> {
        let working = self.working_directory()?;
        let expected = self
            .current_record()?
            .baseline
            .into_iter()
            .map(|entry| (entry.path, entry.stamp))
            .collect::<Manifest>();
        let mut exclusions = ExclusionSummary::default();
        let actual = scan(&working, &[], &self.options, &mut exclusions, None, cancel)?;
        // An interrupted Codex capability check may have left its empty
        // scratch folder. Neither a link nor a populated directory qualifies.
        let empty_scratch = exclusions.total == 1
            && exclusions
                .entries
                .first()
                .is_some_and(|entry| entry.path == Path::new(".rove-tmp"))
            && working
                .child(OsStr::new(".rove-tmp"))
                .and_then(|dir| dir.names(0))
                .is_ok();
        if actual != expected || (exclusions.total > 0 && !empty_scratch) {
            return Err(invalid(crate::tr::workspace::COPY_BASELINE_MISMATCH.get()));
        }
        Ok(())
    }

    pub fn review(&self) -> io::Result<Review> {
        let baseline = self.baseline_manifest()?;
        let working = self.working_directory()?;
        let mut exclusions = ExclusionSummary::default();
        let current = scan(
            &working,
            &[],
            &self.options,
            &mut exclusions,
            None,
            &AtomicBool::new(false),
        )?;
        let paths: BTreeSet<_> = baseline.keys().chain(current.keys()).cloned().collect();
        let mut changes = Vec::new();
        for path in paths {
            let before = baseline.get(&path).cloned();
            let after = current.get(&path).cloned();
            if before == after {
                continue;
            }
            let kind = match (&before, &after) {
                (None, _) => ChangeKind::Added,
                (_, None) => ChangeKind::Deleted,
                _ => ChangeKind::Modified,
            };
            let preview_truncated = before
                .iter()
                .chain(after.iter())
                .any(|stamp| stamp.size > self.options.max_preview_bytes as u64);
            changes.push(Change {
                path,
                kind,
                before,
                after,
                preview: String::new(),
                preview_truncated,
            });
        }
        Ok(Review {
            changes,
            exclusions,
        })
    }

    pub fn preview(&self, change: &Change) -> io::Result<String> {
        validate_relative(&change.path)?;
        let baseline = self.baseline_directory()?;
        let working = self.working_directory()?;
        if entry_stamp(&baseline, &change.path, &self.options)? != change.before
            || entry_stamp(&working, &change.path, &self.options)? != change.after
        {
            return Err(invalid(
                crate::tr::workspace::FILE_CHANGED_SINCE_REVIEW.get(),
            ));
        }
        let cap = self.options.max_preview_bytes;
        let before = preview_bytes(&baseline, &change.path, change.before.as_ref(), cap)?;
        let after = preview_bytes(&working, &change.path, change.after.as_ref(), cap)?;
        let mut result = format!("{}\n", change.path.display());
        if let (Ok(before), Ok(after)) = (
            std::str::from_utf8(&before.0),
            std::str::from_utf8(&after.0),
        ) && !before.contains('\0')
            && !after.contains('\0')
        {
            let diff = similar::TextDiff::configure()
                .timeout(Duration::from_millis(150))
                .diff_lines(before, after);
            result.push_str(
                &diff
                    .unified_diff()
                    .context_radius(3)
                    .header("baseline", "working")
                    .to_string(),
            );
        } else {
            result.push_str(crate::tr::workspace::BINARY_CONTENT.get());
        }
        if change.before.as_ref().map(|stamp| stamp.mode)
            != change.after.as_ref().map(|stamp| stamp.mode)
        {
            result.push_str(
                &crate::tr::workspace::PermissionsChange {
                    after: &(change
                        .after
                        .as_ref()
                        .map(|stamp| format!("{:o}", stamp.mode))
                        .unwrap_or_else(|| "—".into())),
                    before: &(change
                        .before
                        .as_ref()
                        .map(|stamp| format!("{:o}", stamp.mode))
                        .unwrap_or_else(|| "—".into())),
                }
                .render(),
            );
        }
        let truncated = before.1 || after.1 || result.len() > cap;
        truncate_utf8(&mut result, cap);
        if truncated {
            result.push_str(crate::tr::workspace::PREVIEW_TRUNCATED.get());
        }
        Ok(result)
    }

    pub fn apply(&self, review: &Review, selected: &[PathBuf]) -> io::Result<ApplyReport> {
        self.apply_parts(review, selected, &BTreeMap::new())
    }

    fn baseline_manifest(&self) -> io::Result<Manifest> {
        self.checked_baseline(&AtomicBool::new(false))
    }

    fn checked_baseline(&self, cancel: &AtomicBool) -> io::Result<Manifest> {
        check_cancel(cancel)?;
        let record = self.current_record()?;
        let baseline = checked_directory(
            &record.workspace.baseline_root,
            record.workspace.baseline_identity,
        )?;
        let manifest: Manifest = record
            .baseline
            .into_iter()
            .map(|entry| (entry.path, entry.stamp))
            .collect();
        let actual = scan(
            &baseline,
            &[],
            &self.options,
            &mut ExclusionSummary::default(),
            None,
            cancel,
        )?;
        if actual != manifest {
            return Err(invalid(crate::tr::workspace::BASELINE_MODIFIED.get()));
        }
        Ok(manifest)
    }

    fn current_record(&self) -> io::Result<Record> {
        let task = Dir::open_absolute(&self.task_dir)?;
        let record: Record = read_json(&task, "workspace.json")?;
        validate_record(&record, &self.task_dir)?;
        if record.workspace.id != self.id
            || record.workspace.source_identity != self.source_identity
        {
            return Err(invalid(crate::tr::workspace::COPY_METADATA_CHANGED.get()));
        }
        Ok(record)
    }

    fn source_directory(&self) -> io::Result<Dir> {
        checked_directory(&self.source_root, self.source_identity)
    }

    fn baseline_directory(&self) -> io::Result<Dir> {
        let record = self.current_record()?;
        checked_directory(
            &record.workspace.baseline_root,
            record.workspace.baseline_identity,
        )
    }

    pub fn verify_working_directory(&self) -> io::Result<()> {
        self.working_directory().map(drop)
    }

    fn working_directory(&self) -> io::Result<Dir> {
        checked_directory(&self.working_root, self.working_identity)
    }
}

fn validate_record(record: &Record, task_dir: &Path) -> io::Result<()> {
    let workspace = &record.workspace;
    if record.version != 1
        || workspace.task_dir != task_dir
        || workspace.baseline_root.parent() != Some(task_dir)
        || !workspace.baseline_root.file_name().is_some_and(|name| {
            name == "baseline" || name.to_string_lossy().starts_with("baseline-")
        })
        || workspace.working_root != task_dir.join("working")
        || !workspace.source_root.is_absolute()
        || record.baseline.len() > workspace.options.max_entries
    {
        return Err(invalid(crate::tr::workspace::INVALID_COPY_METADATA.get()));
    }
    validate_source_root(&workspace.source_root)?;
    validate_options(&workspace.options)?;
    let mut paths = BTreeSet::new();
    for entry in &record.baseline {
        validate_relative(&entry.path)?;
        if exclusion_reason(&entry.path).is_some() || !paths.insert(&entry.path) {
            return Err(invalid(crate::tr::workspace::INVALID_BASELINE_PATH.get()));
        }
    }
    Ok(())
}

fn validate_options(options: &WorkspaceOptions) -> io::Result<()> {
    if options.max_entries == 0
        || options.max_entries > 100_000
        || options.max_total_bytes == 0
        || options.max_total_bytes > 8 * 1024 * 1024 * 1024
        || options.max_file_bytes == 0
        || options.max_file_bytes > options.max_total_bytes
        || options.max_preview_bytes < 1024
        || options.max_preview_bytes > 1024 * 1024
    {
        return Err(invalid(crate::tr::workspace::INVALID_SIZE_LIMITS.get()));
    }
    Ok(())
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

fn validate_relative(path: &Path) -> io::Result<()> {
    if path.as_os_str().is_empty()
        || path.as_os_str().as_bytes().contains(&0)
        || path
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err(invalid(crate::tr::workspace::PATH_OUTSIDE_WORKSPACE.get()));
    }
    Ok(())
}

fn check_cancel(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Acquire) {
        return Err(io::ErrorKind::Interrupted.into());
    }
    Ok(())
}

fn normalize_selection(
    root: &Path,
    paths: &[PathBuf],
    limit: usize,
    cancel: &AtomicBool,
) -> io::Result<Vec<PathBuf>> {
    if paths.len() > limit {
        return Err(invalid(crate::tr::workspace::TASK_ITEM_LIMIT.get()));
    }
    let mut selected = BTreeSet::new();
    for path in paths {
        check_cancel(cancel)?;
        let relative = if path.is_absolute() {
            let parent = path
                .parent()
                .ok_or_else(|| invalid(crate::tr::workspace::DRIVE_ROOT_FORBIDDEN.get()))?;
            let name = path
                .file_name()
                .ok_or_else(|| invalid(crate::tr::workspace::INVALID_SELECTION_PATH.get()))?;
            validate_source_root(parent)?;
            fs::canonicalize(parent)?
                .join(name)
                .strip_prefix(root)
                .map_err(|_| invalid(crate::tr::workspace::SELECTION_OUTSIDE_SOURCE.get()))?
                .to_path_buf()
        } else {
            path.clone()
        };
        validate_relative(&relative)?;
        selected.insert(relative);
    }
    let mut roots = Vec::with_capacity(selected.len());
    for path in &selected {
        check_cancel(cancel)?;
        if !path
            .ancestors()
            .skip(1)
            .any(|parent| selected.contains(parent))
        {
            roots.push(path.clone());
        }
    }
    Ok(roots)
}

fn validate_source_root(path: &Path) -> io::Result<()> {
    for component in path.components() {
        let Component::Normal(name) = component else {
            continue;
        };
        let name = name.to_string_lossy().to_ascii_lowercase();
        if is_credential_name(&name) {
            return Err(invalid(crate::tr::workspace::CREDENTIALS_EXCLUDED.get()));
        }
        if is_vcs_data(&name) || is_rove_data(&name) {
            return Err(invalid(crate::tr::workspace::SELECTION_EXCLUDED.get()));
        }
    }
    Ok(())
}

fn is_vcs_data(name: &str) -> bool {
    matches!(name, ".git" | ".hg" | ".svn")
}

fn is_rove_data(name: &str) -> bool {
    name.starts_with(".rove-ai-")
        || name.starts_with(".rove-sync-backup-")
        || name.starts_with(".rove-operation-")
        || name.starts_with(".rove-zip-")
        || name.starts_with(".rove-archive-")
        || name.starts_with(".rove-sftp-")
        || name.starts_with(".rove-rename-")
        || name == ".rove-tmp"
}

fn is_credential_name(name: &str) -> bool {
    matches!(
        name,
        ".ssh"
            | ".aws"
            | ".gnupg"
            | ".azure"
            | ".kube"
            | ".codex"
            | ".claude"
            | "keychains"
            | "gcloud"
            | ".git-credentials"
            | ".npmrc"
            | ".pypirc"
            | ".netrc"
            | ".password-store"
            | ".secrets"
            | ".credentials"
            | "credentials"
            | "credentials.json"
            | "credentials.toml"
            | "secrets.json"
            | "secrets.yaml"
            | "secrets.yml"
            | "secrets.toml"
    ) || name == ".env"
        || name.starts_with(".env.")
        || name.starts_with("id_rsa")
        || name.starts_with("id_ed25519")
        || name.ends_with(".p8")
        || name.ends_with(".cer")
        || name.ends_with(".certsigningrequest")
        || name.ends_with(".pem")
        || name.ends_with(".key")
        || name.ends_with(".p12")
        || name.ends_with(".pfx")
        || name.ends_with(".keychain")
        || name.ends_with(".keychain-db")
}

fn exclusion_reason(path: &Path) -> Option<&'static str> {
    for component in path.components() {
        let Component::Normal(name) = component else {
            continue;
        };
        let name = name.to_string_lossy().to_ascii_lowercase();
        if is_credential_name(&name) {
            return Some(crate::tr::workspace::PRIVATE_SETTINGS.get());
        }
        if is_vcs_data(&name) {
            return Some(crate::tr::workspace::VERSION_CONTROL_DATA.get());
        }
        if is_rove_data(&name) {
            return Some(crate::tr::workspace::ROVE_TASK_DATA.get());
        }
        if matches!(
            name.as_str(),
            "target"
                | "node_modules"
                | "build"
                | "dist"
                | ".next"
                | ".cache"
                | ".venv"
                | "venv"
                | "__pycache__"
                | ".pytest_cache"
                | ".gradle"
                | ".ds_store"
        ) {
            return Some(crate::tr::workspace::BUILD_ARTIFACTS.get());
        }
    }
    None
}

// O_NOFOLLOW only checks the last component. Open each directory relative
// to its parent so a substituted symlink cannot redirect a later lookup.
struct Dir(File);

impl Dir {
    fn open_absolute(path: &Path) -> io::Result<Self> {
        if !path.is_absolute() {
            return Err(invalid(crate::tr::workspace::ABSOLUTE_PATH_REQUIRED.get()));
        }
        let mut directory = Self(File::open("/")?);
        for component in path.components() {
            match component {
                Component::RootDir => {}
                Component::Normal(name) => directory = directory.child(name)?,
                _ => {
                    return Err(invalid(crate::tr::workspace::INVALID_ABSOLUTE_PATH.get()));
                }
            }
        }
        Ok(directory)
    }

    fn child(&self, name: &OsStr) -> io::Result<Self> {
        Ok(Self(open_at(
            self,
            name,
            libc::O_RDONLY | libc::O_DIRECTORY,
            0,
        )?))
    }

    fn descend(&self, relative: &Path) -> io::Result<Self> {
        let mut current = Self(self.0.try_clone()?);
        if relative.as_os_str().is_empty() {
            return Ok(current);
        }
        validate_relative(relative)?;
        for component in relative.components() {
            if let Component::Normal(name) = component {
                current = current.child(name)?;
            }
        }
        Ok(current)
    }

    fn mkdir(&self, name: &OsStr, mode: libc::mode_t) -> io::Result<()> {
        platform_fs::mkdir_at(&self.0, &c_name(name)?, mode)
    }

    fn identity(&self) -> io::Result<Identity> {
        let metadata = self.0.metadata()?;
        Ok(Identity {
            device: metadata.dev(),
            inode: metadata.ino(),
        })
    }

    fn names(&self, maximum: usize) -> io::Result<Vec<OsString>> {
        let mut names = Vec::new();
        platform_fs::for_each_name(&self.0, |name| {
            if names.len() >= maximum {
                return Err(invalid(crate::tr::workspace::FOLDER_ITEM_LIMIT.get()));
            }
            names.push(name.to_owned());
            Ok(())
        })?;
        names.sort();
        Ok(names)
    }
}

fn checked_directory(path: &Path, expected: Identity) -> io::Result<Dir> {
    let directory = Dir::open_absolute(path)?;
    if directory.identity()? != expected {
        return Err(invalid(crate::tr::workspace::TASK_FOLDER_REPLACED.get()));
    }
    Ok(directory)
}

fn remove_owned_snapshot(
    task: &Dir,
    path: &Path,
    expected: Identity,
    maximum: usize,
) -> io::Result<()> {
    let name = path
        .file_name()
        .ok_or_else(|| invalid(crate::tr::workspace::INVALID_SNAPSHOT_PATH.get()))?;
    if name != "baseline" && !name.to_string_lossy().starts_with("baseline-") {
        return Err(invalid(crate::tr::workspace::FOREIGN_SNAPSHOT.get()));
    }
    let snapshot = task.child(name)?;
    if snapshot.identity()? != expected {
        return Err(invalid(crate::tr::workspace::SNAPSHOT_REPLACED.get()));
    }
    let mut remaining = maximum.saturating_add(1);
    remove_snapshot_contents(&snapshot, &mut remaining)?;
    let name = c_name(name)?;
    platform_fs::unlink_at(&task.0, &name, true)
}

fn remove_snapshot_contents(directory: &Dir, remaining: &mut usize) -> io::Result<()> {
    directory
        .0
        .set_permissions(fs::Permissions::from_mode(0o700))?;
    for name in directory.names(*remaining)? {
        *remaining = remaining
            .checked_sub(1)
            .ok_or_else(|| invalid(crate::tr::workspace::SNAPSHOT_DELETION_LIMIT.get()))?;
        let Some(stat) = stat_at(directory, &name)? else {
            continue;
        };
        let is_directory = stat.st_mode & libc::S_IFMT == libc::S_IFDIR;
        if is_directory {
            remove_snapshot_contents(&directory.child(&name)?, remaining)?;
        }
        let name = c_name(&name)?;
        platform_fs::unlink_at(&directory.0, &name, is_directory)?;
    }
    Ok(())
}

fn c_name(name: &OsStr) -> io::Result<CString> {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.contains(&b'/') || bytes == b"." || bytes == b".." {
        return Err(invalid(crate::tr::workspace::INVALID_ITEM_NAME.get()));
    }
    CString::new(bytes).map_err(|_| invalid(crate::tr::workspace::NULL_BYTE_IN_NAME.get()))
}

fn open_at(parent: &Dir, name: &OsStr, flags: i32, mode: u32) -> io::Result<File> {
    platform_fs::open_at(&parent.0, &c_name(name)?, flags, mode)
}

fn parent_of(root: &Dir, path: &Path) -> io::Result<(Dir, OsString)> {
    validate_relative(path)?;
    let parent = root.descend(path.parent().unwrap_or(Path::new("")))?;
    Ok((parent, path.file_name().unwrap().to_os_string()))
}

fn stat_at(parent: &Dir, name: &OsStr) -> io::Result<Option<libc::stat>> {
    platform_fs::lookup_at(&parent.0, &c_name(name)?)
}

fn read_link(parent: &Dir, name: &OsStr) -> io::Result<Vec<u8>> {
    let name = c_name(name)?;
    let mut buffer = vec![0_u8; 256];
    loop {
        let count = platform_fs::read_link_at(&parent.0, &name, &mut buffer)?;
        if count < buffer.len() {
            buffer.truncate(count);
            return Ok(buffer);
        }
        if buffer.len() >= 1024 * 1024 {
            return Err(invalid(crate::tr::workspace::SYMLINK_TOO_LONG.get()));
        }
        buffer.resize(buffer.len() * 2, 0);
    }
}

fn entry_stamp(
    root: &Dir,
    relative: &Path,
    options: &WorkspaceOptions,
) -> io::Result<Option<EntryStamp>> {
    let (parent, name) = match parent_of(root, relative) {
        Ok(value) => value,
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    stamp_at(&parent, &name, options)
}

fn stamp_at(
    parent: &Dir,
    name: &OsStr,
    options: &WorkspaceOptions,
) -> io::Result<Option<EntryStamp>> {
    let Some(stat) = stat_at(parent, name)? else {
        return Ok(None);
    };
    let mode = platform_fs::mode_bits(stat.st_mode) & 0o7777;
    let file_type = stat.st_mode & libc::S_IFMT;
    let stamp = if file_type == libc::S_IFDIR {
        EntryStamp {
            kind: EntryKind::Directory,
            size: 0,
            mode,
            hash: String::new(),
        }
    } else if file_type == libc::S_IFLNK {
        let target = read_link(parent, name)?;
        EntryStamp {
            kind: EntryKind::Symlink,
            size: target.len() as u64,
            mode,
            hash: format!("{:x}", Sha256::digest(&target)),
        }
    } else if file_type == libc::S_IFREG {
        let mut file = open_at(parent, name, libc::O_RDONLY, 0)?;
        let before = file.metadata()?;
        if !before.is_file() || before.len() > options.max_file_bytes {
            return Err(invalid(crate::tr::workspace::FILE_SIZE_LIMIT.get()));
        }
        let mut hash = Sha256::new();
        let mut buffer = [0_u8; 64 * 1024];
        let mut bytes = 0_u64;
        loop {
            let count = file.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            bytes = bytes.saturating_add(count as u64);
            if bytes > options.max_file_bytes {
                return Err(invalid(crate::tr::workspace::FILE_SIZE_LIMIT.get()));
            }
            hash.update(&buffer[..count]);
        }
        let after = file.metadata()?;
        if metadata_version(&before) != metadata_version(&after) || after.len() != bytes {
            return Err(invalid(
                crate::tr::workspace::FILE_CHANGED_DURING_READ.get(),
            ));
        }
        EntryStamp {
            kind: EntryKind::File,
            size: bytes,
            mode: after.mode() & 0o7777,
            hash: format!("{:x}", hash.finalize()),
        }
    } else {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            crate::tr::workspace::SPECIAL_FILES_EXCLUDED.get(),
        ));
    };
    Ok(Some(stamp))
}

fn metadata_version(metadata: &fs::Metadata) -> (u64, u64, u64, u32, i64, i64, i64, i64) {
    (
        metadata.dev(),
        metadata.ino(),
        metadata.len(),
        metadata.mode(),
        metadata.mtime(),
        metadata.mtime_nsec(),
        metadata.ctime(),
        metadata.ctime_nsec(),
    )
}

fn scan(
    root: &Dir,
    selected: &[PathBuf],
    options: &WorkspaceOptions,
    exclusions: &mut ExclusionSummary,
    storage: Option<&Path>,
    cancel: &AtomicBool,
) -> io::Result<Manifest> {
    check_cancel(cancel)?;
    let mut pending = Vec::new();
    if selected.is_empty() {
        pending.extend(
            root.names(options.max_entries)?
                .into_iter()
                .map(|name| (PathBuf::from(name), true)),
        );
    } else {
        let mut parents = BTreeSet::new();
        for path in selected {
            check_cancel(cancel)?;
            // Excluded selections must not create even an empty parent in
            // the manifest, or a wholly excluded selection could look valid.
            if let Some(reason) = exclusion_reason(path) {
                exclusions.add(path.clone(), reason);
                continue;
            }
            if storage.is_some_and(|storage| path.starts_with(storage)) {
                exclusions.add(path.clone(), crate::tr::workspace::ROVE_TASK_STORAGE.get());
                continue;
            }
            pending.push((path.clone(), true));
            for parent in path.ancestors().skip(1) {
                if parent.as_os_str().is_empty() || !parents.insert(parent) {
                    break;
                }
                if parents.len() > options.max_entries {
                    return Err(invalid(crate::tr::workspace::TASK_ITEM_LIMIT.get()));
                }
                pending.push((parent.to_path_buf(), false));
            }
        }
    }
    let mut manifest: Manifest = BTreeMap::new();
    let mut walked = BTreeSet::new();
    let mut excluded = BTreeSet::new();
    let mut bytes = 0_u64;
    while let Some((path, recursive)) = pending.pop() {
        check_cancel(cancel)?;
        validate_relative(&path)?;
        let reason = if storage.is_some_and(|storage| path.starts_with(storage)) {
            Some(crate::tr::workspace::ROVE_TASK_STORAGE.get())
        } else {
            exclusion_reason(&path)
        };
        if let Some(reason) = reason {
            if excluded.insert(path.clone()) {
                exclusions.add(path, reason);
            }
            continue;
        }
        let stamp = if let Some(stamp) = manifest.get(&path) {
            stamp.clone()
        } else {
            let stamp = match entry_stamp(root, &path, options) {
                Ok(Some(stamp)) => stamp,
                Ok(None) => {
                    return Err(invalid(crate::tr::workspace::snapshot_item_missing(
                        &path.display(),
                    )));
                }
                Err(error) if error.kind() == io::ErrorKind::Unsupported => {
                    exclusions.add(path, crate::tr::workspace::SPECIAL_FILE.get());
                    continue;
                }
                Err(error) => return Err(error),
            };
            if manifest.len() >= options.max_entries {
                return Err(invalid(crate::tr::workspace::TASK_ITEM_LIMIT.get()));
            }
            bytes = bytes.saturating_add(stamp.size);
            if bytes > options.max_total_bytes {
                return Err(invalid(crate::tr::workspace::TASK_SIZE_LIMIT.get()));
            }
            manifest.insert(path.clone(), stamp.clone());
            stamp
        };
        if recursive && stamp.kind == EntryKind::Directory && walked.insert(path.clone()) {
            let directory = root.descend(&path)?;
            pending.extend(
                directory
                    .names(options.max_entries)?
                    .into_iter()
                    .map(|name| (path.join(name), true)),
            );
            if pending.len() > options.max_entries {
                return Err(invalid(crate::tr::workspace::TASK_ITEM_LIMIT.get()));
            }
        }
    }
    Ok(manifest)
}

fn copy_manifest(
    source: &Dir,
    destination: &Dir,
    manifest: &Manifest,
    options: &WorkspaceOptions,
    cancel: &AtomicBool,
) -> io::Result<()> {
    for (path, expected) in manifest {
        check_cancel(cancel)?;
        if entry_stamp(source, path, options)?.as_ref() != Some(expected) {
            return Err(invalid(
                crate::tr::workspace::SOURCE_CHANGED_DURING_COPY.get(),
            ));
        }
        let (from_parent, from_name) = parent_of(source, path)?;
        let (to_parent, to_name) = parent_of(destination, path)?;
        copy_entry(
            &from_parent,
            &from_name,
            &to_parent,
            &to_name,
            expected,
            options,
        )?;
    }
    for (path, stamp) in manifest.iter().rev() {
        check_cancel(cancel)?;
        if stamp.kind == EntryKind::Directory {
            destination
                .descend(path)?
                .0
                .set_permissions(fs::Permissions::from_mode(stamp.mode))?;
        }
    }
    Ok(())
}

fn copy_entry(
    source: &Dir,
    source_name: &OsStr,
    destination: &Dir,
    destination_name: &OsStr,
    expected: &EntryStamp,
    options: &WorkspaceOptions,
) -> io::Result<()> {
    match expected.kind {
        EntryKind::Directory => destination.mkdir(destination_name, 0o700)?,
        EntryKind::Symlink => {
            let target = read_link(source, source_name)?;
            let target = CString::new(target)
                .map_err(|_| invalid(crate::tr::workspace::INVALID_SYMBOLIC_LINK.get()))?;
            let name = c_name(destination_name)?;
            platform_fs::symlink_at(
                &destination.0,
                &name,
                &target,
                expected.mode as libc::mode_t,
            )?;
        }
        EntryKind::File => {
            let from = open_at(source, source_name, libc::O_RDONLY, 0)?;
            if !from.metadata()?.is_file() {
                return Err(invalid(crate::tr::workspace::SOURCE_TYPE_CHANGED.get()));
            }
            let to = open_at(
                destination,
                destination_name,
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
                0o600,
            )?;
            platform_fs::copy_file(&from, &to, platform_fs::CopyMode::ContentsAndMetadata)?;
            to.set_permissions(fs::Permissions::from_mode(expected.mode))?;
            to.sync_all()?;
        }
    }
    if expected.kind != EntryKind::Directory
        && stamp_at(destination, destination_name, options)?.as_ref() != Some(expected)
    {
        return Err(invalid(crate::tr::workspace::COPY_BASELINE_MISMATCH.get()));
    }
    Ok(())
}

fn preview_bytes(
    root: &Dir,
    path: &Path,
    stamp: Option<&EntryStamp>,
    cap: usize,
) -> io::Result<(Vec<u8>, bool)> {
    let Some(stamp) = stamp else {
        return Ok((Vec::new(), false));
    };
    let (parent, name) = parent_of(root, path)?;
    match stamp.kind {
        EntryKind::Directory => Ok((b"directory\n".to_vec(), false)),
        EntryKind::Symlink => {
            let mut target = read_link(&parent, &name)?;
            let truncated = target.len() > cap;
            target.truncate(cap);
            Ok((target, truncated))
        }
        EntryKind::File => {
            let file = open_at(&parent, &name, libc::O_RDONLY, 0)?;
            let mut bytes = Vec::with_capacity(cap.min(stamp.size as usize));
            file.take(cap as u64 + 1).read_to_end(&mut bytes)?;
            let truncated = bytes.len() > cap;
            bytes.truncate(cap);
            Ok((bytes, truncated))
        }
    }
}

fn truncate_utf8(text: &mut String, maximum: usize) {
    let mut end = maximum.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
}

fn fresh_id() -> String {
    let time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!(
        "{time:x}-{:x}-{:x}",
        std::process::id(),
        NEXT_ID.fetch_add(1, Ordering::Relaxed)
    )
}

fn write_json<T: Serialize>(directory: &Dir, name: &str, value: &T) -> io::Result<()> {
    let bytes = serde_json::to_vec(value).map_err(io::Error::other)?;
    if bytes.len() as u64 > MAX_RECORD_BYTES {
        return Err(invalid(crate::tr::workspace::METADATA_TOO_LARGE.get()));
    }
    let temporary = format!(".record-{}", fresh_id());
    let mut file = open_at(
        directory,
        OsStr::new(&temporary),
        libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
        0o600,
    )?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    let from = c_name(OsStr::new(&temporary))?;
    let to = c_name(OsStr::new(name))?;
    platform_fs::replace_at(&directory.0, &from, &to)?;
    directory.0.sync_all()
}

fn read_json<T: for<'de> Deserialize<'de>>(directory: &Dir, name: &str) -> io::Result<T> {
    let file = open_at(directory, OsStr::new(name), libc::O_RDONLY, 0)?;
    if !file.metadata()?.is_file() || file.metadata()?.len() > MAX_RECORD_BYTES {
        return Err(invalid(crate::tr::workspace::INVALID_METADATA_SIZE.get()));
    }
    let mut bytes = Vec::new();
    file.take(MAX_RECORD_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_RECORD_BYTES {
        return Err(invalid(crate::tr::workspace::INVALID_METADATA_SIZE.get()));
    }
    serde_json::from_slice(&bytes).map_err(io::Error::other)
}

mod path_bytes {
    use super::*;
    pub fn serialize<S: serde::Serializer>(path: &Path, serializer: S) -> Result<S::Ok, S::Error> {
        path.as_os_str().as_bytes().serialize(serializer)
    }
    pub fn deserialize<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<PathBuf, D::Error> {
        Vec::<u8>::deserialize(deserializer).map(|bytes| PathBuf::from(OsString::from_vec(bytes)))
    }
}

mod optional_path_bytes {
    use super::*;
    pub fn serialize<S: serde::Serializer>(
        path: &Option<PathBuf>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        path.as_ref()
            .map(|path| path.as_os_str().as_bytes())
            .serialize(serializer)
    }
    pub fn deserialize<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<PathBuf>, D::Error> {
        Option::<Vec<u8>>::deserialize(deserializer)
            .map(|bytes| bytes.map(|bytes| PathBuf::from(OsString::from_vec(bytes))))
    }
}

mod path_list_bytes {
    use super::*;
    pub fn serialize<S: serde::Serializer>(
        paths: &[PathBuf],
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        paths
            .iter()
            .map(|path| path.as_os_str().as_bytes())
            .collect::<Vec<_>>()
            .serialize(serializer)
    }
    pub fn deserialize<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Vec<PathBuf>, D::Error> {
        Vec::<Vec<u8>>::deserialize(deserializer).map(|paths| {
            paths
                .into_iter()
                .map(|bytes| PathBuf::from(OsString::from_vec(bytes)))
                .collect()
        })
    }
}
