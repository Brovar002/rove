//! Batch renaming operates relative to pinned directories. The two passes allow
//! cycles and case-only changes without ever replacing a destination.
use crate::files::FileEntry;
use crate::metadata::Facts;
use crate::operations::{journal::MAX_ACTIONS, recovery::Ticket};
use crate::platform::fs::{self, Rename};
use crate::tr::rename_tools as text;
use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::ffi::CString;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

fn stale_message() -> &'static str {
    crate::tr::bulk::ITEM_CHANGED.get()
}
fn occupied_message() -> &'static str {
    crate::tr::bulk::NAME_TAKEN.get()
}
fn duplicate_message() -> &'static str {
    crate::tr::bulk::DUPLICATE_NAMES.get()
}
fn too_long_message() -> &'static str {
    crate::tr::bulk::NAME_TOO_LONG.get()
}
static SERIAL: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Case {
    #[default]
    Original,
    Lower,
    Upper,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Settings {
    pub regex: bool,
    pub pattern: String,
    pub find: String,
    pub replacement: String,
    pub start: String,
    pub digits: String,
    pub case: Case,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            pattern: "{name}{ext}".into(),
            regex: false,
            find: String::new(),
            replacement: String::new(),
            start: "1".into(),
            digits: "3".into(),
            case: Case::Original,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Preset {
    pub name: String,
    pub(super) settings: Settings,
}

impl Preset {
    pub fn valid(&self) -> bool {
        let s = &self.settings;
        !self.name.trim().is_empty()
            && self.name.chars().count() <= 48
            && self.name.trim() == self.name
            && s.start.len() <= 20
            && s.digits.len() <= 2
            && [
                &self.name,
                &s.pattern,
                &s.find,
                &s.replacement,
                &s.start,
                &s.digits,
            ]
            .iter()
            .all(|v| !v.chars().any(char::is_control))
            && s.pattern.len() + s.find.len() + s.replacement.len() <= 4096
            && Pattern::compile(s).is_ok()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Node {
    device: u64,
    inode: u64,
    birth: (i64, i64),
}
impl Node {
    fn identity(self) -> (u64, u64) {
        (self.device, self.inode)
    }
}

// Renaming can change ctime, but must never change file contents.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct Version {
    size: i64,
    modified: (i64, i64),
    changed: (i64, i64),
    regular: bool,
}

impl Version {
    fn after_rename(self, other: Self) -> bool {
        self.size == other.size && self.modified == other.modified && self.regular == other.regular
    }
}

// One dialog owns this short-lived cache. No metadata leaves the machine or
// gets written to the session. Avoid holding a lock during filesystem reads.
#[derive(Default)]
pub(super) struct Cache(Mutex<HashMap<String, (Node, Version, Facts)>>);

impl Cache {
    fn read(
        &self,
        parent: &File,
        name: &str,
        path: &Path,
        id: Node,
        version: Version,
    ) -> Result<Facts, &'static str> {
        if !version.regular {
            return Err(text::UNAVAILABLE.get());
        }
        let cache = || self.0.lock().unwrap_or_else(|e| e.into_inner());
        // An inode can be listed under several extensions through hard
        // links. The filename affects which image metadata can be used.
        if let Some((node, stamp, data)) = cache().get(name)
            && *node == id
            && *stamp == version
        {
            return Ok(data.clone());
        }
        let facts = Facts::read(path).map_err(|_| text::UNAVAILABLE.get())?;
        if lookup_version(parent, name).ok().flatten() != Some((id, version)) {
            return Err(stale_message());
        }
        let mut locked = cache();
        if locked.len() < MAX_ACTIONS || locked.contains_key(name) {
            locked.insert(name.to_owned(), (id, version, facts.clone()));
        }
        Ok(facts)
    }
}

pub(super) struct Row {
    pub old: String,
    pub new: String,
    pub problem: Option<&'static str>,
    pub fallback: bool,
    pub unknown_format: bool,
    source: Option<(Node, Version)>,
}
impl Row {
    pub fn changed(&self) -> bool {
        self.old != self.new && self.problem.is_none()
    }
}

pub(super) struct Preview {
    parent: PathBuf,
    directory: Node,
    pub rows: Vec<Row>,
    pub changes: usize,
    pub conflicts: usize,
}

enum Token {
    Text(String),
    Name,
    Extension,
    Size,
    Metadata(String),
    Number(Option<usize>),
}

fn digits(raw: &str) -> Result<usize, &'static str> {
    raw.trim()
        .parse::<usize>()
        .ok()
        .filter(|n| (1..=12).contains(n))
        .ok_or(crate::tr::bulk::INVALID_DIGITS.get())
}

fn parse(pattern: &str) -> Result<Vec<Token>, &'static str> {
    if pattern.trim().is_empty() {
        return Err(crate::tr::bulk::PATTERN_REQUIRED.get());
    }
    if pattern.len() > 4096 {
        return Err(crate::tr::bulk::PATTERN_TOO_LONG.get());
    }
    let mut tokens = Vec::new();
    let mut rest = pattern;
    let mut literal = String::new();
    while !rest.is_empty() {
        if let Some(tail) = rest.strip_prefix("{{") {
            literal.push('{');
            rest = tail;
        } else if let Some(tail) = rest.strip_prefix("}}") {
            literal.push('}');
            rest = tail;
        } else if let Some(tail) = rest.strip_prefix('{') {
            if !literal.is_empty() {
                tokens.push(Token::Text(std::mem::take(&mut literal)));
            }
            let (field, tail) = tail
                .split_once('}')
                .ok_or(crate::tr::bulk::UNCLOSED_FIELD.get())?;
            tokens.push(match field {
                "name" => Token::Name,
                "ext" => Token::Extension,
                "n" => Token::Number(None),
                "size" => Token::Size,
                _ if crate::metadata::is_field(field) => Token::Metadata(field.into()),
                _ if field.starts_with("n:") => Token::Number(Some(digits(&field[2..])?)),
                _ => {
                    return Err(crate::tr::bulk::UNKNOWN_FIELD.get());
                }
            });
            rest = tail;
        } else if rest.starts_with('}') {
            return Err(crate::tr::bulk::LITERAL_BRACES_HINT.get());
        } else {
            let at = rest.find(['{', '}']).unwrap_or(rest.len());
            literal.push_str(&rest[..at]);
            rest = &rest[at..];
        }
    }
    if !literal.is_empty() {
        tokens.push(Token::Text(literal));
    }
    Ok(tokens)
}

fn name_parts(old: &str, directory: bool) -> (&str, &str) {
    if !directory
        && let Some(at) = old.rfind('.')
        && at > 0
        && at + 1 < old.len()
    {
        return old.split_at(at);
    }
    (old, "")
}

struct Pattern {
    tokens: Vec<Token>,
    regex: Option<Regex>,
    start: u64,
    width: usize,
    metadata: bool,
    dates: bool,
}

impl Pattern {
    fn compile(settings: &Settings) -> Result<Self, String> {
        let tokens = parse(&settings.pattern)?;
        if settings.find.len() > 4096 || settings.replacement.len() > 1023 {
            return Err(crate::tr::bulk::REPLACEMENT_TOO_LONG.get().into());
        }
        let regex = if settings.regex && !settings.find.is_empty() {
            let re = RegexBuilder::new(&settings.find)
                .size_limit(1024 * 1024)
                .build()
                .map_err(|_| text::INVALID_REGEX.get())?;
            validate_references(&re, &settings.replacement)?;
            Some(re)
        } else {
            None
        };
        let start = if tokens.iter().any(|token| matches!(token, Token::Number(_))) {
            settings
                .start
                .trim()
                .parse::<u64>()
                .map_err(|_| crate::tr::bulk::INVALID_START.get())?
        } else {
            0
        };
        let width = if tokens
            .iter()
            .any(|token| matches!(token, Token::Number(None)))
        {
            digits(&settings.digits)?
        } else {
            1
        };
        let metadata = tokens.iter().any(|t| matches!(t, Token::Metadata(_)));
        let dates = tokens.iter().any(|token| matches!(token, Token::Metadata(field) if crate::metadata::uses_capture_date(field)));
        Ok(Self {
            tokens,
            dates,
            regex,
            start,
            width,
            metadata,
        })
    }
}

// regex expands an unknown group to the empty string. Flag a bad group in
// the preview rather than silently dropping part of a filename.
fn validate_references(regex: &Regex, replacement: &str) -> Result<(), &'static str> {
    let bad = text::INVALID_REFERENCE.get();
    let mut tail = replacement;
    while let Some((_, rest)) = tail.split_once('$') {
        if let Some(after) = rest.strip_prefix('$') {
            tail = after;
            continue;
        }
        let group = if let Some(braced) = rest.strip_prefix('{') {
            let (field, after) = braced.split_once('}').ok_or(bad)?;
            tail = after;
            field
        } else {
            let end = rest
                .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .unwrap_or(rest.len());
            tail = &rest[end..];
            if end == 0 {
                continue;
            }
            &rest[..end]
        };
        let known = match group.parse::<usize>() {
            Ok(index) => index < regex.captures_len(),
            Err(_) => regex.capture_names().flatten().any(|name| name == group),
        };
        if !known {
            return Err(bad);
        }
    }
    Ok(())
}

fn render_name(
    old: &str,
    directory: bool,
    settings: &Settings,
    pattern: &Pattern,
    number: u64,
    facts: Option<&Facts>,
    bytes: Option<i64>,
) -> Result<String, &'static str> {
    let (stem, ext) = name_parts(old, directory);
    let stem = if let Some(regex) = &pattern.regex {
        regex
            .replace_all(stem, settings.replacement.as_str())
            .into_owned()
    } else if settings.find.is_empty() {
        stem.to_owned()
    } else {
        stem.replace(&settings.find, &settings.replacement)
    };
    let stem = match settings.case {
        Case::Original => stem,
        Case::Lower => stem.to_lowercase(),
        Case::Upper => stem.to_uppercase(),
    };
    let mut name = String::new();
    for token in &pattern.tokens {
        match token {
            Token::Name => name.push_str(&stem),
            Token::Extension => name.push_str(ext),
            Token::Text(text) => name.push_str(text),
            // Size is already present in the pinned listing. No EXIF read.
            Token::Size => name.push_str(&bytes.ok_or(text::UNAVAILABLE.get())?.to_string()),
            Token::Metadata(field) => {
                let value = facts
                    .and_then(|data| data.value(field))
                    .filter(|s| !s.trim().is_empty())
                    .ok_or(text::UNAVAILABLE.get())?;
                name.push_str(&value);
            }
            Token::Number(size) => {
                let size = size.unwrap_or(pattern.width);
                name.push_str(&format!("{number:0size$}"));
            }
        }
        if name.len() > 1023 {
            return Err(too_long_message());
        }
    }
    if name.trim().is_empty()
        || matches!(name.as_str(), "." | "..")
        || name.contains('/')
        || name.chars().any(char::is_control)
    {
        return Err(crate::tr::bulk::INVALID_NAME.get());
    }
    if name.encode_utf16().count() > 255 || (cfg!(target_os = "linux") && name.len() > 255) {
        return Err(too_long_message());
    }
    Ok(name)
}

// This key is only a preview. Exclusive renames remain the final authority.
fn key(name: &str, sensitive: bool) -> String {
    let normal = fs::normalized_name(name);
    if sensitive {
        normal
    } else {
        normal.to_lowercase()
    }
}

fn directory(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_CLOEXEC)
        .open(path)
}

fn lookup(dir: &File, name: &str) -> io::Result<Option<Node>> {
    Ok(lookup_version(dir, name)?.map(|(node, _)| node))
}

fn lookup_version(dir: &File, name: &str) -> io::Result<Option<(Node, Version)>> {
    let name = CString::new(name)?;
    let Some(stat) = fs::lookup_at(dir, &name)? else {
        return Ok(None);
    };
    Ok(Some((
        Node {
            device: fs::device_number(stat.st_dev),
            inode: stat.st_ino,
            birth: fs::birth_time(dir, &name, &stat)?,
        },
        Version {
            size: stat.st_size,
            modified: (stat.st_mtime, stat.st_mtime_nsec),
            changed: (stat.st_ctime, stat.st_ctime_nsec),
            regular: stat.st_mode & libc::S_IFMT == libc::S_IFREG,
        },
    )))
}
fn dir_id(dir: &File) -> io::Result<Node> {
    lookup(dir, ".")?.ok_or_else(|| io::Error::other(crate::tr::bulk::FOLDER_UNAVAILABLE.get()))
}

#[cfg(test)]
fn preview(
    entries: &[FileEntry],
    settings: &Settings,
    cancel: &AtomicBool,
) -> Result<Preview, String> {
    preview_cached(entries, settings, cancel, &Cache::default())
}

pub(super) fn preview_cached(
    entries: &[FileEntry],
    settings: &Settings,
    cancel: &AtomicBool,
    cache: &Cache,
) -> Result<Preview, String> {
    // Bound the selection before parsing or touching any image. A single
    // batch must fit in the shared undo journal or the user cannot revert it.
    if entries.len() > MAX_ACTIONS {
        return Err(crate::tr::organize::LIMIT.get().into());
    }
    let pattern = Pattern::compile(settings)?;
    let parent = entries
        .first()
        .and_then(|entry| entry.path.parent())
        .ok_or(crate::tr::bulk::SELECTION_REQUIRED.get())?;
    if entries
        .iter()
        .any(|entry| entry.path.parent() != Some(parent))
    {
        return Err(crate::tr::bulk::MIXED_PARENT_FOLDERS.get().into());
    }
    let handle = directory(parent).map_err(|e| crate::tr::bulk::folder_error(&e))?;
    let directory = dir_id(&handle).map_err(|e| e.to_string())?;
    let sensitive = fs::case_sensitive(&handle);
    let mut rows: Vec<Row> = Vec::with_capacity(entries.len());
    let mut targets = HashMap::<String, usize>::new();
    let mut sources = HashMap::<String, usize>::new();
    for (index, entry) in entries.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            return Err(crate::tr::common::CANCELLED.get().into());
        }
        let Some(old) = entry.path.file_name().and_then(|s| s.to_str()) else {
            rows.push(Row {
                old: entry.name.clone(),
                new: String::new(),
                problem: Some(crate::tr::bulk::INVALID_NAME_ENCODING.get()),
                source: None,
                fallback: false,
                unknown_format: false,
            });
            continue;
        };
        let source = lookup_version(&handle, old).ok().flatten();
        let mut problem =
            if source.is_none() || source.map(|(node, _)| node.identity()) != entry.identity {
                Some(stale_message())
            } else {
                None
            };
        let candidate = pattern
            .start
            .checked_add(index as u64)
            .ok_or(crate::tr::bulk::NUMBER_TOO_LARGE.get())?;
        let mut fallback = false;
        let mut unknown_format = false;
        let proposed = (|| {
            let facts = if pattern.metadata && problem.is_none() {
                let (node, version) = source.ok_or(stale_message())?;
                Some(cache.read(&handle, old, &entry.path, node, version)?)
            } else {
                None
            };
            unknown_format = facts.as_ref().is_some_and(Facts::unknown_format);
            fallback = pattern.dates && facts.as_ref().is_some_and(|data| !data.captured());
            render_name(
                old,
                entry.is_dir,
                settings,
                &pattern,
                candidate,
                facts.as_ref(),
                source.and_then(|(_, v)| v.regular.then_some(v.size)),
            )
        })();
        let new = match proposed {
            Ok(new) => new,
            Err(message) => {
                problem.get_or_insert(message);
                String::new()
            }
        };
        if let Some(other) = sources.insert(key(old, sensitive), index) {
            rows[other].problem = Some(crate::tr::bulk::DUPLICATE_SELECTION.get());
            problem = Some(crate::tr::bulk::DUPLICATE_SELECTION.get());
        }
        if !new.is_empty()
            && let Some(other) = targets.insert(key(&new, sensitive), index)
        {
            rows[other].problem = Some(duplicate_message());
            problem = Some(duplicate_message());
        }
        rows.push(Row {
            old: old.into(),
            new,
            problem,
            fallback,
            unknown_format,
            source,
        });
    }
    for i in 0..rows.len() {
        if cancel.load(Ordering::Relaxed) {
            return Err(crate::tr::common::CANCELLED.get().into());
        }
        if !rows[i].changed() {
            continue;
        }
        let issue = match lookup(&handle, &rows[i].new) {
            Ok(None) => None,
            Ok(Some(existing)) => {
                let vacated = sources
                    .get(&key(&rows[i].new, sensitive))
                    .is_some_and(|&j| {
                        rows[j].source.map(|(id, _)| id) == Some(existing) && rows[j].changed()
                    });
                (!vacated).then_some(occupied_message())
            }
            Err(_) => Some(crate::tr::bulk::NAME_CHECK_FAILED.get()),
        };
        rows[i].problem = issue;
    }
    let changes = rows.iter().filter(|row| row.changed()).count();
    let conflicts = rows.iter().filter(|row| row.problem.is_some()).count();
    Ok(Preview {
        parent: parent.to_path_buf(),
        directory,
        rows,
        changes,
        conflicts,
    })
}

struct Stage<'a> {
    parent: &'a File,
    dir: File,
    name: CString,
    id: Node,
    path: PathBuf,
    ticket: Option<Ticket>,
}
impl<'a> Stage<'a> {
    fn create(parent: &'a File, plan: &Preview, moves: &[Move<'_>]) -> io::Result<Self> {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let name = CString::new(format!(
            ".rove-rename-{stamp:x}-{:x}",
            SERIAL.fetch_add(1, Ordering::Relaxed)
        ))?;
        // A private directory on the same volume makes both rename passes atomic per entry.
        fs::mkdir_at(parent, &name, 0o700)?;
        let dir = fs::open_at(parent, &name, libc::O_RDONLY | libc::O_DIRECTORY, 0)?;
        let id = dir_id(&dir)?;
        let path = plan.parent.join(name.to_str().unwrap());
        let mut stage = Self {
            parent,
            dir,
            name,
            id,
            path,
            ticket: None,
        };
        let batch = RenameBatch(
            moves
                .iter()
                .map(|m| Step {
                    old: m.row.old.clone(),
                    new: m.row.new.clone(),
                    id: m.id,
                    version: m.row.source.unwrap().1,
                })
                .collect(),
        );
        let target = plan.parent.join(&moves.first().ok_or_else(stale)?.row.old);
        stage.ticket = Some(Ticket::batch(
            &target,
            plan.directory.identity(),
            &stage.path,
            id.identity(),
            batch,
        )?);
        Ok(stage)
    }
}
impl Drop for Stage<'_> {
    fn drop(&mut self) {
        if lookup(self.parent, self.name.to_str().unwrap())
            .ok()
            .flatten()
            == Some(self.id)
        {
            let _ = fs::unlink_at(self.parent, &self.name, true);
        }
        if let Some(ticket) = &self.ticket {
            ticket.retire_if_finished(&self.path);
        }
    }
}

fn stale() -> io::Error {
    io::Error::other(stale_message())
}

// The index is the numeric slot in the private staging directory. Never
// interpret a stored name as a path, even if a receipt has been modified.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct Step {
    old: String,
    new: String,
    id: Node,
    version: Version,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct RenameBatch(Vec<Step>);

impl RenameBatch {
    fn staged(&self, parent: &File, dir: &File, publishing: bool) -> io::Result<Vec<bool>> {
        if self.0.is_empty() || self.0.len() > MAX_ACTIONS {
            return Err(stale());
        }
        let sensitive = fs::case_sensitive(parent);
        let mut old = std::collections::HashSet::new();
        let mut new = std::collections::HashSet::new();
        let mut published = HashMap::new();
        let mut staged = Vec::with_capacity(self.0.len());
        for (index, step) in self.0.iter().enumerate() {
            if [&step.old, &step.new].iter().any(|name| {
                name.is_empty() || name.contains(['/', '\0']) || matches!(name.as_str(), "." | "..")
            }) || !old.insert(key(&step.old, sensitive))
                || !new.insert(key(&step.new, sensitive))
            {
                return Err(stale());
            }
            let held = lookup_version(dir, &index.to_string())?;
            staged.push(held.is_some());
            let actual = if let Some(held) = held {
                held
            } else if publishing {
                published.insert(key(&step.new, sensitive), step.id);
                lookup_version(parent, &step.new)?.ok_or_else(stale)?
            } else {
                lookup_version(parent, &step.old)?.ok_or_else(stale)?
            };
            if actual.0 != step.id || !step.version.after_rename(actual.1) {
                return Err(stale());
            }
        }
        // Unknown material in the private directory may be a renamed slot.
        // Leave the entire mapping available for manual review.
        fs::for_each_name(dir, |name| {
            let slot = name.to_str().ok_or_else(stale)?;
            let index = slot.parse::<usize>().map_err(|_| stale())?;
            if slot != index.to_string() || staged.get(index) != Some(&true) {
                return Err(stale());
            }
            Ok(())
        })?;
        // Destinations vacated by rollback are the only occupied names that
        // can be safely restored. Check the entire cycle before moving any.
        for (step, held) in self.0.iter().zip(&staged) {
            if (publishing || *held)
                && let Some(id) = lookup(parent, &step.old)?
                && published.get(&key(&step.old, sensitive)) != Some(&id)
            {
                return Err(stale());
            }
        }
        Ok(staged)
    }

    pub(crate) fn inspect(&self, parent: &File, dir: &File, publishing: bool) -> io::Result<bool> {
        Ok(self.staged(parent, dir, publishing)?.contains(&true))
    }

    pub(crate) fn restore(
        &self,
        parent: &File,
        dir: &File,
        publishing: bool,
        before_restore: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<()> {
        let staged = self.staged(parent, dir, publishing)?;
        if !staged.contains(&true) {
            return Err(stale());
        }
        if publishing {
            for (index, step) in self.0.iter().enumerate().rev() {
                if !staged[index] {
                    checked_move(parent, &step.new, dir, &index.to_string(), step.id)?;
                    #[cfg(test)]
                    crate::operations::recovery::test_crash_point(&format!("detached-{index}"));
                }
            }
            before_restore()?;
            #[cfg(test)]
            crate::operations::recovery::test_crash_point("restoring");
        }
        for (index, step) in self.0.iter().enumerate().rev() {
            if publishing || staged[index] {
                checked_move(dir, &index.to_string(), parent, &step.old, step.id)?;
                #[cfg(test)]
                crate::operations::recovery::test_crash_point(&format!("restored-{index}"));
            }
        }
        Ok(())
    }
}

fn exclusive(from: &File, old: &str, to: &File, new: &str) -> io::Result<()> {
    let old = CString::new(old)?;
    let new = CString::new(new)?;
    fs::rename_at(from, &old, to, &new, Rename::Exclusive)
}
fn checked_move(from: &File, old: &str, to: &File, new: &str, expected: Node) -> io::Result<()> {
    if lookup(from, old)? != Some(expected) {
        return Err(io::Error::other(stale_message()));
    }
    exclusive(from, old, to, new)?;
    if lookup(to, new).ok().flatten() == Some(expected) {
        return Ok(());
    }
    // A replacement may have raced the preflight. Put it back without clobbering
    // someone else's newly created original name.
    if exclusive(to, new, from, old).is_err() {
        return Err(io::Error::other(
            crate::tr::bulk::CheckDestination {
                message: &stale_message(),
                new: &new,
            }
            .render(),
        ));
    }
    Err(io::Error::other(stale_message()))
}

#[derive(Clone, Copy)]
enum Location {
    Original,
    Staged,
    Published,
}
struct Move<'a> {
    row: &'a Row,
    id: Node,
    slot: String,
    location: Location,
}
impl Move<'_> {
    fn stage(&mut self, stage: &Stage<'_>) -> io::Result<()> {
        checked_move(stage.parent, &self.row.old, &stage.dir, &self.slot, self.id)?;
        self.location = Location::Staged;
        Ok(())
    }
    fn publish(&mut self, stage: &Stage<'_>) -> io::Result<()> {
        checked_move(&stage.dir, &self.slot, stage.parent, &self.row.new, self.id)?;
        self.location = Location::Published;
        Ok(())
    }
}

pub(super) type Applied = Vec<(PathBuf, PathBuf)>;
pub(super) fn apply(plan: &Preview) -> Result<Applied, String> {
    transact(plan, |_| {})
}

fn transact(plan: &Preview, before_publish: impl Fn(usize)) -> Result<Applied, String> {
    execute(plan, false, &AtomicBool::new(false), before_publish)
}

pub(crate) struct Undo(Preview);

impl Undo {
    pub(super) fn from_preview(plan: &Preview) -> Self {
        // Keep reviewed identities rather than looking the files up after the
        // fact. A later replacement at the same path must not enter history.
        let rows = plan
            .rows
            .iter()
            .filter(|row| row.changed())
            .map(|row| Row {
                old: row.new.clone(),
                new: row.old.clone(),
                source: row.source,
                fallback: false,
                unknown_format: false,
                problem: None,
            })
            .collect();
        Self(Preview {
            parent: plan.parent.clone(),
            directory: plan.directory,
            rows,
            changes: plan.changes,
            conflicts: 0,
        })
    }

    pub fn len(&self) -> usize {
        self.0.changes
    }

    pub fn apply(&mut self, cancel: &AtomicBool) -> Result<Applied, String> {
        let changes = execute(&self.0, true, cancel, |_| {})?;
        self.0.changes = 0;
        self.0.rows.clear();
        Ok(changes)
    }
}

fn execute(
    plan: &Preview,
    reverse: bool,
    cancel: &AtomicBool,
    before_publish: impl Fn(usize),
) -> Result<Applied, String> {
    if plan.changes > MAX_ACTIONS {
        return Err(crate::tr::organize::LIMIT.get().into());
    }
    if plan.conflicts > 0 || plan.changes == 0 {
        return Err(crate::tr::bulk::REVIEW_REQUIRED.get().into());
    }
    let parent = directory(&plan.parent).map_err(|e| e.to_string())?;
    if dir_id(&parent).map_err(|e| e.to_string())? != plan.directory {
        return Err(crate::tr::bulk::STALE_FOLDER.get().into());
    }
    let mut moves = Vec::with_capacity(plan.changes);
    for row in plan.rows.iter().filter(|row| row.changed()) {
        if cancel.load(Ordering::Acquire) {
            return Err(crate::tr::common::CANCELLED.get().into());
        }
        let (id, version) = row.source.ok_or(stale_message())?;
        let current = lookup_version(&parent, &row.old).map_err(|e| e.to_string())?;
        if !current.is_some_and(|(node, now)| {
            id == node
                && if reverse {
                    version.after_rename(now)
                } else {
                    version == now
                }
        }) {
            return Err(crate::tr::bulk::stale_item(&row.old));
        }
        moves.push(Move {
            row,
            id,
            slot: moves.len().to_string(),
            location: Location::Original,
        });
    }
    let mut stage = Stage::create(&parent, plan, &moves)
        .map_err(|e| crate::tr::bulk::preparation_failed(&e))?;
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> io::Result<()> {
        let check = || {
            if cancel.load(Ordering::Acquire) {
                Err(io::Error::from(io::ErrorKind::Interrupted))
            } else {
                Ok(())
            }
        };
        for item in &mut moves {
            check()?;
            item.stage(&stage)?;
            #[cfg(test)]
            crate::operations::recovery::test_crash_point(&format!("staged-{}", item.slot));
        }
        stage.ticket.as_mut().unwrap().publishing(true)?;
        for (index, item) in moves.iter_mut().enumerate() {
            before_publish(index);
            check()?;
            item.publish(&stage)?;
            #[cfg(test)]
            crate::operations::recovery::test_crash_point(&format!("published-{}", item.slot));
        }
        Ok(())
    }));
    if !matches!(result, Ok(Ok(()))) {
        // First detach every committed destination. Restoring a cycle directly
        // in reverse order would collide with another still-published item.
        let mut incomplete = false;
        for item in moves.iter_mut().rev() {
            if matches!(item.location, Location::Published) {
                if checked_move(&parent, &item.row.new, &stage.dir, &item.slot, item.id).is_ok() {
                    item.location = Location::Staged;
                } else {
                    incomplete = true;
                }
            }
        }
        // If a detach failed, leave the rest in the publishing phase. A
        // second interruption must never leave a mix of old and new names.
        incomplete = incomplete || stage.ticket.as_mut().unwrap().publishing(false).is_err();
        let mut first = None;
        if !incomplete {
            for item in moves.iter().rev() {
                if matches!(item.location, Location::Staged)
                    && checked_move(&stage.dir, &item.slot, &parent, &item.row.old, item.id)
                        .is_err()
                {
                    incomplete = true;
                    first.get_or_insert(item);
                }
            }
        }
        let error = match result {
            Err(panic) => std::panic::resume_unwind(panic),
            Ok(Err(error)) => error,
            Ok(Ok(())) => unreachable!(),
        };
        if incomplete
            || moves
                .iter()
                .any(|m| lookup(&stage.dir, &m.slot).map_or(true, |node| node.is_some()))
        {
            let path = plan.parent.join(stage.name.to_str().unwrap());
            let clue =
                first.map_or_else(String::new, |m| format!(" «{}» → {}.", m.row.old, m.slot));
            return Err(crate::tr::bulk::RollbackIncomplete {
                clue: &clue,
                error: &error,
                path: &path.display(),
            }
            .render());
        }
        return Err(crate::tr::bulk::rename_cancelled(&error));
    }
    Ok(moves
        .into_iter()
        .map(|item| {
            (
                plan.parent.join(&item.row.old),
                plan.parent.join(&item.row.new),
            )
        })
        .collect())
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
