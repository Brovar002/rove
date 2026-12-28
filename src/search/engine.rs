//! Streaming, cancellable traversal. The first matching line identifies each file.
use crate::files::{self, FileEntry};
use regex::{Regex, RegexBuilder, bytes};
use std::fs::{self, Metadata, OpenOptions};
use std::io::{self, Read};
use std::num::NonZeroU16;
use std::ops::Range;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub(super) const MAX_HITS: usize = 10_000;
const BLOCK: usize = 64 * 1024;
const MAX_QUERY: usize = 4096;
const MAX_DEPTH: usize = 128;

#[derive(Debug)]
pub(super) struct Hit {
    pub entry: FileEntry,
    pub name_match: Option<Range<usize>>,
    pub excerpt: Option<Excerpt>,
}

#[derive(Debug)]
pub(super) struct Excerpt {
    pub line: usize,
    pub offset: u64,
    pub end: u64,
    pub text: String,
    pub highlight: Range<usize>,
}

#[derive(Debug, Default, Clone)]
pub(crate) struct Stats {
    pub checked: usize,
    pub inaccessible: usize,
    pub skipped: usize,
    pub limit: bool,
    pub first_error: Option<String>,
}

impl Stats {
    pub(super) fn failed(&mut self, path: &Path, error: io::Error) {
        self.inaccessible += 1;
        if self.first_error.is_none() {
            self.first_error = Some(format!("{} — {error}", path.display()));
        }
    }
}

pub(super) struct Batch {
    pub hits: Vec<Hit>,
    pub stats: Stats,
    pub finished: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct Query {
    pub name: String,
    pub text: String,
    pub case_sensitive: bool,
    pub hidden: bool,
}

struct Matcher {
    name: Option<Regex>,
    content: Option<bytes::Regex>,
    overlap: usize,
    hidden: bool,
}

impl Query {
    fn compile(self) -> Result<Matcher, String> {
        if self.name.is_empty() && self.text.is_empty() {
            return Err(crate::tr::search::QUERY_REQUIRED.get().into());
        }
        if self.name.len().max(self.text.len()) > MAX_QUERY {
            return Err(crate::tr::search::QUERY_TOO_LONG.get().into());
        }
        let name = if self.name.is_empty() || self.name == "*" {
            None
        } else {
            // Plain terms match a substring. A glob is a mask for the entire basename.
            let escaped = regex::escape(&self.name);
            let pattern = if self.name.contains(['*', '?']) {
                format!(r"\A{}\z", escaped.replace(r"\*", ".*").replace(r"\?", "."))
            } else {
                escaped
            };
            Some(
                RegexBuilder::new(&pattern)
                    .dot_matches_new_line(true)
                    .case_insensitive(!self.case_sensitive)
                    .build()
                    .map_err(|_| crate::tr::search::INVALID_NAME_PATTERN.get())?,
            )
        };
        let content = if self.text.is_empty() {
            None
        } else {
            Some(content_regex(&self.text, self.case_sensitive)?)
        };
        // One Unicode scalar can occupy four bytes even when its case-folded
        // counterpart is narrower. Retain the whole possible match and its context.
        let overlap = self.text.chars().count() * 4 + 128;
        Ok(Matcher {
            name,
            content,
            overlap,
            hidden: self.hidden,
        })
    }
}

fn content_regex(query: &str, case_sensitive: bool) -> Result<bytes::Regex, String> {
    bytes::RegexBuilder::new(&regex::escape(query))
        .case_insensitive(!case_sensitive)
        .build()
        .map_err(|_| crate::tr::search::INVALID_CONTENT_PATTERN.get().into())
}

pub(super) fn saved_match(
    text: &str,
    bom: bool,
    query: &str,
    case_sensitive: bool,
) -> Result<Option<Excerpt>, String> {
    let bytes = text.as_bytes();
    Ok(content_regex(query, case_sensitive)?
        .find(bytes)
        .map(|found| Excerpt::new(bytes, 0, if bom { 3 } else { 0 }, found.range())))
}

impl Excerpt {
    fn new(buffer: &[u8], line_offset: usize, byte_offset: u64, found: Range<usize>) -> Self {
        let offset = byte_offset + found.start as u64;
        let end = byte_offset + found.end as u64;
        let before = &buffer[..found.start];
        let after = &buffer[found.end..];
        let number = line_offset + 1 + before.iter().filter(|byte| **byte == b'\n').count();
        let prefix = &before[before
            .iter()
            .rposition(|byte| *byte == b'\n')
            .map_or(0, |n| n + 1)..];
        let suffix = &after[..after
            .iter()
            .position(|byte| *byte == b'\n')
            .unwrap_or(after.len())];
        let prefix = String::from_utf8_lossy(&prefix[prefix.len().saturating_sub(128)..]);
        let suffix = String::from_utf8_lossy(&suffix[..suffix.len().min(512)]);
        let prefix = prefix.trim_start();
        let start = prefix.char_indices().rev().nth(21).map_or(0, |(n, _)| n);
        let mut text = if start > 0 {
            String::from("…")
        } else {
            String::new()
        };
        text.push_str(&prefix[start..]);
        let mark = text.len();
        let matched = String::from_utf8_lossy(&buffer[found]);
        text.extend(matched.chars().take(128));
        let highlight = mark..text.len();
        if matched.len() > text.len() - mark {
            text.push('…');
        } else {
            text.extend(suffix.trim_end().chars().take(112));
        }
        // Keep byte offsets stable when flattening single-byte control characters.
        text = text.replace(['\r', '\t'], " ");
        Self {
            line: number,
            offset,
            end,
            text,
            highlight,
        }
    }
}

enum Content {
    Match(Excerpt, FileEntry),
    Miss,
    Binary,
}

fn first_match(
    path: &Path,
    matcher: &bytes::Regex,
    overlap: usize,
    buffer: &mut [u8],
    cancel: &AtomicBool,
) -> io::Result<Content> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Ok(Content::Miss);
    }
    // A growing log must not keep the worker busy forever.
    let mut input = file.take(metadata.len());
    let mut retained = 0;
    let mut line_offset = 0;
    let mut byte_offset = 0;
    while !cancel.load(Ordering::Relaxed) {
        let count = input.read(&mut buffer[retained..retained + BLOCK])?;
        if count == 0 {
            break;
        }
        let len = retained + count;
        if buffer[retained..len].contains(&0) {
            return Ok(Content::Binary);
        }
        if let Some(found) = matcher.find(&buffer[..len]) {
            return Ok(Content::Match(
                Excerpt::new(&buffer[..len], line_offset, byte_offset, found.range()),
                file_entry(path.to_owned(), &metadata),
            ));
        }
        let consumed = len.saturating_sub(overlap);
        byte_offset += consumed as u64;
        line_offset += buffer[..consumed]
            .iter()
            .filter(|byte| **byte == b'\n')
            .count();
        buffer.copy_within(consumed..len, 0);
        retained = len - consumed;
    }
    Ok(Content::Miss)
}

/// Retain the identity of the object that was actually matched. An operation
/// on a panel must be able to detect replacement between search and transfer.
fn file_entry(path: PathBuf, metadata: &Metadata) -> FileEntry {
    let is_dir = metadata.is_dir();
    FileEntry {
        name: path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        identity: Some((metadata.dev(), metadata.ino())),
        mode: NonZeroU16::new(metadata.mode() as u16),
        is_dir,
        is_symlink: false,
        size: metadata.len(),
        modified: metadata.modified().ok(),
        kind: files::classify(&path, is_dir),
        path,
    }
}

/// F4 publishes a fresh inode. Recheck just this file, including for
/// name-only searches, before another action can reuse its identity.
pub(super) fn edited(
    path: &Path,
    text: &str,
    bom: bool,
    query: &Query,
) -> io::Result<Option<(FileEntry, Option<Excerpt>)>> {
    let excerpt = if query.text.is_empty() {
        None
    } else {
        let Some(found) =
            saved_match(text, bom, &query.text, query.case_sensitive).map_err(io::Error::other)?
        else {
            return Ok(None);
        };
        Some(found)
    };
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)?;
    let metadata = file.metadata()?;
    let changed = || io::Error::other(crate::tr::editor::EXTERNAL_CHANGES.get());
    let prefix: &[u8] = if bom { b"\xef\xbb\xbf" } else { b"" };
    if !metadata.is_file() || metadata.len() != (prefix.len() + text.len()) as u64 {
        return Err(changed());
    }
    let mut buffer = vec![0; BLOCK];
    for part in [prefix, text.as_bytes()] {
        for expected in part.chunks(BLOCK) {
            let read = &mut buffer[..expected.len()];
            file.read_exact(read)?;
            if read != expected {
                return Err(changed());
            }
        }
    }
    let current = fs::symlink_metadata(path)?;
    if (
        metadata.dev(),
        metadata.ino(),
        metadata.ctime(),
        metadata.ctime_nsec(),
    ) != (
        current.dev(),
        current.ino(),
        current.ctime(),
        current.ctime_nsec(),
    ) {
        return Err(changed());
    }
    Ok(Some((file_entry(path.to_owned(), &metadata), excerpt)))
}

/// The emitter controls backpressure. Returning false stops traversal immediately.
pub(super) fn run(
    root: PathBuf,
    query: Query,
    cancel: &AtomicBool,
    mut emit: impl FnMut(Batch) -> bool,
) -> Result<(), String> {
    let query = query.compile()?;
    if cancel.load(Ordering::Relaxed) {
        return Ok(());
    }
    let first = fs::symlink_metadata(&root)
        .and_then(|meta| {
            if !meta.is_dir() {
                return Err(io::ErrorKind::NotADirectory.into());
            }
            fs::read_dir(&root)
        })
        .map_err(|e| {
            crate::tr::search::OpenFailed {
                error: &e,
                path: &root.display(),
            }
            .render()
        })?;
    let mut stack = vec![(root, first)];
    let mut stats = Stats::default();
    let mut hits = Vec::new();
    let mut total = 0;
    let mut last_update = Instant::now();
    let mut buffer = vec![0; BLOCK + query.overlap];
    while let Some((parent, entries)) = stack.last_mut() {
        if cancel.load(Ordering::Relaxed) {
            return Ok(());
        }
        if hits.len() >= 64 || last_update.elapsed() >= Duration::from_millis(70) {
            if !emit(Batch {
                hits: std::mem::take(&mut hits),
                stats: stats.clone(),
                finished: false,
            }) {
                return Ok(());
            }
            last_update = Instant::now();
        }
        let Some(entry) = entries.next() else {
            stack.pop();
            continue;
        };
        let entry = match entry {
            Ok(item) => item,
            Err(e) => {
                stats.failed(parent, e);
                continue;
            }
        };
        let name = entry.file_name();
        if !query.hidden && name.as_encoded_bytes().starts_with(b".") {
            continue;
        }
        let kind = match entry.file_type() {
            Ok(kind) => kind,
            Err(e) => {
                stats.failed(&entry.path(), e);
                continue;
            }
        };
        if !kind.is_file() && !kind.is_dir() {
            continue;
        }
        stats.checked += 1;
        if kind.is_dir() {
            let path = entry.path();
            if stack.len() >= MAX_DEPTH {
                stats.failed(
                    &path,
                    io::Error::other(crate::tr::search::DEPTH_LIMIT.get()),
                );
            } else {
                match fs::read_dir(&path) {
                    Ok(entries) => stack.push((path, entries)),
                    Err(error) => stats.failed(&path, error),
                }
            }
            if query.content.is_some() {
                continue;
            }
        }
        let name_match = if let Some(pattern) = &query.name {
            let Some(found) = pattern.find(&name.to_string_lossy()).map(|m| m.range()) else {
                continue;
            };
            Some(found)
        } else {
            None
        };
        // A selective name search rejects most entries. Allocate their
        // full paths only for directory traversal and accepted names.
        let path = entry.path();
        let (excerpt, item) = if let Some(content) = &query.content {
            match first_match(&path, content, query.overlap, &mut buffer, cancel) {
                Ok(Content::Match(excerpt, item)) => (Some(excerpt), item),
                Ok(Content::Miss) => continue,
                Ok(Content::Binary) => {
                    stats.skipped += 1;
                    continue;
                }
                Err(error) => {
                    stats.failed(&path, error);
                    continue;
                }
            }
        } else {
            // DirEntry::metadata does not follow symlinks. Reject a type
            // change after enumeration instead of exporting the replacement.
            match entry.metadata() {
                Ok(meta)
                    if (kind.is_dir() && meta.is_dir()) || (kind.is_file() && meta.is_file()) =>
                {
                    (None, file_entry(path, &meta))
                }
                Ok(_) => continue,
                Err(error) => {
                    stats.failed(&path, error);
                    continue;
                }
            }
        };
        hits.push(Hit {
            entry: item,
            name_match,
            excerpt,
        });
        total += 1;
        if total >= MAX_HITS {
            stats.limit = true;
            break;
        }
    }
    if !cancel.load(Ordering::Relaxed) {
        emit(Batch {
            hits,
            stats,
            finished: true,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::sync::atomic::AtomicUsize;

    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "rove-search-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
        fn find(
            &self,
            name: &str,
            text: &str,
            case_sensitive: bool,
            hidden: bool,
        ) -> (Vec<Hit>, Stats) {
            let mut rows = Vec::new();
            let mut stats = Stats::default();
            run(
                self.0.clone(),
                Query {
                    name: name.into(),
                    text: text.into(),
                    case_sensitive,
                    hidden,
                },
                &AtomicBool::new(false),
                |batch| {
                    rows.extend(batch.hits);
                    stats = batch.stats;
                    true
                },
            )
            .unwrap();
            (rows, stats)
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn blocked_subtree_does_not_hide_siblings_and_can_be_retried() {
        use std::os::unix::fs::PermissionsExt;
        // A privileged test process can read a mode-000 directory.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let tree = Fixture::new();
        let locked = tree.0.join("locked");
        fs::create_dir(&locked).unwrap();
        fs::write(locked.join("hidden.txt"), b"inside").unwrap();
        fs::write(tree.0.join("visible.txt"), b"outside").unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        let listing = crate::files::read_directory(&locked, false);
        let (hits, stats) = tree.find("*.txt", "", false, false);
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(listing.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(stats.inaccessible, 1);
        assert!(stats.first_error.unwrap().contains("locked"));
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].entry.path, tree.0.join("visible.txt"));
        let (hits, stats) = tree.find("*.txt", "", false, false);
        assert_eq!(hits.len(), 2);
        assert_eq!(stats.inaccessible, 0);
    }

    #[test]
    fn saved_edits_update_cursor_target_including_bom_and_crlf() {
        let hit = saved_match("начало\r\n🦀 искомое", true, "ИСКОМ", false)
            .unwrap()
            .unwrap();
        assert_eq!(hit.offset, 3 + "начало\r\n🦀 ".len() as u64);
        assert_eq!(hit.line, 2);
        assert_eq!(&hit.text[hit.highlight], "иском");
        assert!(
            saved_match("другой текст", false, "ИСКОМ", false)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn search_masks_names_and_text_independently_and_together() {
        let tree = Fixture::new();
        let nested = tree.0.join("Папка");
        fs::create_dir(&nested).unwrap();
        fs::write(nested.join("Ёж.1.TXT"), "нет\r\n   ЗИМА + [1]\nЗима").unwrap();
        fs::write(tree.0.join("archive.txt.bak"), "ЗИМА + [1]").unwrap();
        fs::write(tree.0.join("archive.txt"), "лето").unwrap();
        let (hits, _) = tree.find("ё?.?.txt", "зима + [1]", false, false);
        assert_eq!(hits.len(), 1);
        let line = hits[0].excerpt.as_ref().unwrap();
        assert_eq!(line.line, 2);
        assert_eq!(&line.text[line.highlight.clone()], "ЗИМА + [1]");
        assert_eq!(tree.find("*.txt", "зима", true, false).0.len(), 0);
        assert_eq!(tree.find("*.txt", "", false, false).0.len(), 2);
        assert_eq!(tree.find("", "зима", false, false).0.len(), 2);
        assert!(tree.find("апк", "", false, false).0[0].entry.is_dir);
    }

    #[test]
    fn name_search_skips_hidden_trees_and_never_follows_links() {
        let tree = Fixture::new();
        let hidden = tree.0.join(".cache");
        fs::create_dir(&hidden).unwrap();
        fs::write(hidden.join("needle.txt"), "needle").unwrap();
        symlink(&hidden, tree.0.join("link")).unwrap();
        symlink(&tree.0, hidden.join("cycle")).unwrap();
        symlink(hidden.join("needle.txt"), tree.0.join("needle-link")).unwrap();
        assert_eq!(tree.find("needle", "", false, false).0.len(), 0);
        assert_eq!(tree.find("needle", "", false, true).0.len(), 1);
        assert_eq!(tree.find("", "needle", false, true).0.len(), 1);
    }

    #[test]
    fn content_crosses_a_utf8_block_boundary_and_counts_real_lines() {
        let tree = Fixture::new();
        let mut text = String::from("a\nb\n");
        text.push_str(&" ".repeat(BLOCK * 2 - 5));
        text.push_str("Привет\n");
        fs::write(tree.0.join("long.txt"), text).unwrap();
        fs::write(tree.0.join("binary"), b"\0needle").unwrap();
        let (hits, stats) = tree.find("", "прИвет", false, false);
        assert_eq!(stats.skipped, 1);
        let line = hits[0].excerpt.as_ref().unwrap();
        assert_eq!(line.line, 3);
        assert_eq!(line.offset, (BLOCK * 2 - 1) as u64);
        assert_eq!(&line.text[line.highlight.clone()], "Привет");
    }

    #[test]
    fn cancellation_and_backpressure_stop_traversal_without_a_finished_batch() {
        let tree = Fixture::new();
        for n in 0..96 {
            fs::write(tree.0.join(format!("{n}.txt")), "a").unwrap();
        }
        let query = || Query {
            name: "*".into(),
            text: String::new(),
            case_sensitive: false,
            hidden: false,
        };
        run(tree.0.clone(), query(), &AtomicBool::new(true), |_| {
            panic!("cancelled search emitted a batch")
        })
        .unwrap();
        let mut calls = 0;
        run(tree.0.clone(), query(), &AtomicBool::new(false), |batch| {
            calls += 1;
            assert!(!batch.finished);
            false
        })
        .unwrap();
        assert_eq!(calls, 1);
    }

    fn panel_query(name: &str, text: &str) -> Query {
        Query {
            name: name.into(),
            text: text.into(),
            case_sensitive: false,
            hidden: false,
        }
    }

    #[test]
    fn panel_recalls_original_hits_and_refreshes_only_on_request() {
        use crate::search::{PanelResults, rerun};
        let f = Fixture::new();
        let docs = f.0.join("docs");
        let archive = f.0.join("другое");
        fs::create_dir(&docs).unwrap();
        fs::create_dir(&archive).unwrap();
        let left = docs.join("Report.TXT");
        let right = archive.join("Report.TXT");
        fs::write(&left, "\u{feff}title\r\n  Needle").unwrap();
        fs::write(&right, "★\n\nNEEDLE").unwrap();
        symlink(&right, f.0.join("Symlink.txt")).unwrap();
        let query = panel_query("*.txt", "needle");
        let (hits, stats) = f.find(&query.name, &query.text, false, false);
        assert_eq!(hits.len(), 2);
        let refreshed = rerun(f.0.clone(), query.clone(), &AtomicBool::new(false)).unwrap();
        let meta = left.metadata().unwrap();
        fs::remove_file(&left).unwrap();
        // Sending the visible rows to the panel must never rescan the tree.
        let panel = PanelResults::snapshot(query.clone(), &hits, stats, false);
        assert!(!panel.partial);
        assert_eq!(panel.entries.len(), 2);
        let a = "\u{feff}title\r\n  ".len() as u64;
        let b = "★\n\n".len() as u64;
        assert_eq!(panel.matches[&left], (2, a..a + 6));
        assert_eq!(panel.matches[&right], (3, b..b + 6));
        assert_eq!(panel.matches, refreshed.matches);
        let entry = panel.entries.iter().find(|e| e.path == left).unwrap();
        assert_eq!(entry.name, "Report.TXT");
        assert_eq!(entry.identity, Some((meta.dev(), meta.ino())));
        assert_eq!(entry.size, meta.len());
        assert_eq!(entry.mode, NonZeroU16::new(meta.mode() as u16));
        assert_eq!(entry.modified, meta.modified().ok());
        assert_eq!(entry.kind, files::FileKind::Document);
        assert!(!entry.is_dir && !entry.is_symlink);
        let next = rerun(f.0.clone(), query, &AtomicBool::new(false)).unwrap();
        assert_eq!(next.entries.len(), 1);
        assert_eq!(next.entries[0].path, right);
        assert!(!next.matches.contains_key(&left));
        assert!(rerun(f.0.clone(), next.query, &AtomicBool::new(true)).is_err());
    }

    #[test]
    fn name_panel_retains_flags_directories_and_empty_refresh() {
        let f = Fixture::new();
        let dir = f.0.join(".cache").join("Match.TXT");
        fs::create_dir_all(&dir).unwrap();
        let file = f.0.join("Match.txt");
        fs::write(&file, b"name only").unwrap();
        let query = Query {
            case_sensitive: true,
            hidden: true,
            ..panel_query("*.TXT", "")
        };
        let refresh =
            || crate::search::rerun(f.0.clone(), query.clone(), &AtomicBool::new(false)).unwrap();
        let panel = refresh();
        assert!(panel.query.hidden && panel.query.case_sensitive);
        assert_eq!(panel.entries.len(), 1);
        assert_eq!(panel.entries[0].path, dir);
        assert!(panel.entries[0].is_dir);
        assert!(panel.matches.is_empty());
        fs::remove_dir(&dir).unwrap();
        let empty = refresh();
        assert!(empty.entries.is_empty() && !empty.partial);
        let link = f.0.join("link");
        symlink(dir.parent().unwrap(), &link).unwrap();
        assert!(crate::search::rerun(link, query, &AtomicBool::new(false)).is_err());
    }

    #[test]
    fn stopped_and_limited_results_cannot_look_complete() {
        use crate::search::PanelResults;
        let f = Fixture::new();
        for n in 0..96 {
            fs::write(f.0.join(n.to_string()), "").unwrap();
        }
        let query = panel_query("*", "");
        let mut hits = Vec::new();
        let mut stats = Stats::default();
        run(
            f.0.clone(),
            query.clone(),
            &AtomicBool::new(false),
            |batch| {
                assert!(!batch.finished);
                hits.extend(batch.hits);
                stats = batch.stats;
                hits.is_empty()
            },
        )
        .unwrap();
        let stopped = PanelResults::snapshot(query.clone(), &hits, stats.clone(), true);
        assert!(stopped.partial && !stopped.entries.is_empty());
        assert!(stopped.entries.len() < 96);
        assert_eq!(stopped.stats.checked, stats.checked);
        stats.limit = true;
        assert!(PanelResults::snapshot(query.clone(), &hits, stats.clone(), false).partial);
        stats.limit = false;
        stats.inaccessible = 1;
        assert!(PanelResults::snapshot(query, &hits, stats, false).partial);
    }

    #[test]
    fn edited_result_gets_new_identity_and_new_first_match() {
        let f = Fixture::new();
        let file = f.0.join("file.txt");
        let temp = f.0.join("saved");
        let content = panel_query("*.txt", "needle");
        fs::write(&file, "needle").unwrap();
        let previous = file.metadata().unwrap().ino();
        fs::write(&temp, "\u{feff}first\r\nneedle").unwrap();
        fs::rename(&temp, &file).unwrap();
        let (entry, excerpt) = edited(&file, "first\r\nneedle", true, &content)
            .unwrap()
            .unwrap();
        assert_ne!(entry.identity.unwrap().1, previous);
        assert_eq!(entry.identity.unwrap().1, file.metadata().unwrap().ino());
        let excerpt = excerpt.unwrap();
        assert_eq!((excerpt.line, excerpt.offset), (2, 10));
        assert!(edited(&file, "other\r\nneedle", true, &content).is_err());
        let (by_name, excerpt) = edited(&file, "first\r\nneedle", true, &panel_query("file", ""))
            .unwrap()
            .unwrap();
        assert_eq!(entry, by_name);
        assert!(excerpt.is_none());
        fs::write(&file, "no longer here").unwrap();
        assert!(
            edited(&file, "no longer here", false, &content)
                .unwrap()
                .is_none()
        );
        symlink(&file, &temp).unwrap();
        assert!(edited(&temp, "no longer here", false, &panel_query("*", "")).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn native_paths_even_with_identical_lossy_labels() {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
        let f = Fixture::new();
        let a = f.0.join(OsStr::from_bytes(b"bad-\xFF"));
        let b = f.0.join(OsStr::from_bytes(b"bad-\xFE"));
        fs::write(&a, b"test").unwrap();
        fs::write(&b, b"line\ntest").unwrap();
        let p = crate::search::rerun(
            f.0.clone(),
            panel_query("*", "test"),
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(p.entries.len(), 2);
        assert_eq!(p.entries[0].name, p.entries[1].name);
        assert_eq!(p.matches[&a], (1, 0..4));
        assert_eq!(p.matches[&b], (2, 5..9));
    }
}
