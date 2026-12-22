//! Batch renaming operates relative to pinned directories. The two passes allow
//! cycles and case-only changes without ever replacing a destination.
use crate::files::FileEntry;
use crate::platform::fs::{self, Rename};
use std::collections::HashMap;
use std::ffi::CString;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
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

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Case {
    #[default]
    Original,
    Lower,
    Upper,
}

pub(super) struct Settings {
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
            find: String::new(),
            replacement: String::new(),
            start: "1".into(),
            digits: "3".into(),
            case: Case::Original,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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

pub(super) struct Row {
    pub old: String,
    pub new: String,
    pub problem: Option<&'static str>,
    node: Option<Node>,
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

fn render_name(
    old: &str,
    directory: bool,
    settings: &Settings,
    tokens: &[Token],
    number: u64,
    width: usize,
) -> Result<String, &'static str> {
    let (stem, ext) = name_parts(old, directory);
    let stem = if settings.find.is_empty() {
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
    for token in tokens {
        match token {
            Token::Name => name.push_str(&stem),
            Token::Extension => name.push_str(ext),
            Token::Text(text) => name.push_str(text),
            Token::Number(size) => {
                let size = size.unwrap_or(width);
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
    if name.encode_utf16().count() > 255 {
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
    let name = CString::new(name)?;
    let Some(stat) = fs::lookup_at(dir, &name)? else {
        return Ok(None);
    };
    Ok(Some(Node {
        device: fs::device_number(stat.st_dev),
        inode: stat.st_ino,
        birth: fs::birth_time(dir, &name, &stat)?,
    }))
}
fn dir_id(dir: &File) -> io::Result<Node> {
    lookup(dir, ".")?.ok_or_else(|| io::Error::other(crate::tr::bulk::FOLDER_UNAVAILABLE.get()))
}

pub(super) fn preview(
    entries: &[FileEntry],
    settings: &Settings,
    cancel: &AtomicBool,
) -> Result<Preview, String> {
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
    let tokens = parse(&settings.pattern)?;
    if settings.find.len() > 4096 || settings.replacement.len() > 1023 {
        return Err(crate::tr::bulk::REPLACEMENT_TOO_LONG.get().into());
    }
    let numbered = tokens.iter().any(|token| matches!(token, Token::Number(_)));
    let start = if numbered {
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
                node: None,
            });
            continue;
        };
        let node = lookup(&handle, old).ok().flatten();
        let mut problem = if node.is_none() || node.map(Node::identity) != entry.identity {
            Some(stale_message())
        } else {
            None
        };
        let candidate = start
            .checked_add(index as u64)
            .ok_or(crate::tr::bulk::NUMBER_TOO_LARGE.get())?;
        let new = match render_name(old, entry.is_dir, settings, &tokens, candidate, width) {
            Ok(new) => new,
            Err(message) => {
                problem = Some(message);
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
            node,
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
                    .is_some_and(|&j| rows[j].node == Some(existing) && rows[j].changed());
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
}
impl<'a> Stage<'a> {
    fn create(parent: &'a File) -> io::Result<Self> {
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
        Ok(Self {
            parent,
            dir,
            name,
            id,
        })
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
    if plan.conflicts > 0 || plan.changes == 0 {
        return Err(crate::tr::bulk::REVIEW_REQUIRED.get().into());
    }
    let parent = directory(&plan.parent).map_err(|e| e.to_string())?;
    if dir_id(&parent).map_err(|e| e.to_string())? != plan.directory {
        return Err(crate::tr::bulk::STALE_FOLDER.get().into());
    }
    let mut moves = Vec::with_capacity(plan.changes);
    for row in plan.rows.iter().filter(|row| row.changed()) {
        let id = row.node.ok_or(stale_message())?;
        if lookup(&parent, &row.old).map_err(|e| e.to_string())? != Some(id) {
            return Err(crate::tr::bulk::stale_item(&row.old));
        }
        moves.push(Move {
            row,
            id,
            slot: moves.len().to_string(),
            location: Location::Original,
        });
    }
    let stage = Stage::create(&parent).map_err(|e| crate::tr::bulk::preparation_failed(&e))?;
    let result = (|| -> io::Result<()> {
        for item in &mut moves {
            item.stage(&stage)?;
        }
        for (index, item) in moves.iter_mut().enumerate() {
            before_publish(index);
            item.publish(&stage)?;
        }
        Ok(())
    })();
    if let Err(error) = result {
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
        let mut first = None;
        for item in moves.iter().rev() {
            if matches!(item.location, Location::Staged)
                && checked_move(&stage.dir, &item.slot, &parent, &item.row.old, item.id).is_err()
            {
                incomplete = true;
                first.get_or_insert(item);
            }
        }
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
