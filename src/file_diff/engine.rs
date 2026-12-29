//! File comparison keeps a byte-exact snapshot for each side. Aligned rows
//! are for presentation only. A copy always uses the original source bytes.
use crate::{
    app::Tab,
    editor::file::{MAX_BYTES, Snapshot},
    files::FileEntry,
    sftp::Sftp,
    tr::{editor, file_diff as text},
    workflow_ui::clean,
};
use similar::{DiffTag, TextDiff};
use std::{
    io,
    ops::Range,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use unicode_width::UnicodeWidthStr;

const MAX_LINES: usize = 65_536;
const MAX_LINE_BYTES: usize = 64 * 1024;

fn changed() -> io::Error {
    io::Error::other(text::CHANGED.get())
}

fn check(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Acquire) {
        return Err(io::ErrorKind::Interrupted.into());
    }
    Ok(())
}

#[derive(Clone)]
pub(super) struct Endpoint {
    entry: FileEntry,
    session: Option<Sftp>,
    authority: Option<String>,
}

impl Endpoint {
    pub fn from_tab(tab: &Tab) -> Result<Self, String> {
        if tab.loading || tab.projecting() || tab.dirty || tab.error.is_some() {
            return Err(crate::tr::file_menu::STALE.get().into());
        }
        let required = text::SELECT.get();
        if tab.archive.is_some() || tab.selection.len() > 1 {
            return Err(required.into());
        }
        let entry = if let Some(selected) = tab.selection.iter().next() {
            // In particular, remote listings have no ordered local index.
            tab.listed_entry(selected)
                .or_else(|| tab.entries.iter().find(|row| row.path == *selected))
        } else {
            tab.current_entry()
        }
        .filter(|e| !e.is_dir && !e.is_symlink)
        .ok_or(required)?;
        let (session, authority) = if let Some(remote) = &tab.remote {
            let client = remote.client();
            if remote.issue.is_some()
                || remote.listing
                || !client.is_connected()
                || entry.path.parent() != Some(&remote.directory)
            {
                return Err(crate::tr::file_menu::STALE.get().into());
            }
            (Some(client), Some(remote.authority.clone()))
        } else {
            (None, None)
        };
        Ok(Self {
            entry: entry.clone(),
            session,
            authority,
        })
    }

    pub fn label(&self) -> String {
        self.location(&self.entry.path)
    }
    fn location(&self, path: &std::path::Path) -> String {
        if let Some(host) = &self.authority {
            format!("sftp://{host}{}", clean(path))
        } else {
            clean(path)
        }
    }

    pub fn name(&self) -> String {
        clean(std::path::Path::new(
            self.entry.path.file_name().unwrap_or_default(),
        ))
    }

    pub fn remote(&self) -> bool {
        self.session.is_some()
    }

    pub fn pair(left: &Tab, right: &Tab) -> Result<[Self; 2], String> {
        let a = Self::from_tab(left)?;
        let b = Self::from_tab(right)?;
        if a.authority == b.authority && a.entry.path == b.entry.path {
            return Err(text::SAME_FILE.get().into());
        }
        Ok([a, b])
    }

    fn read(&self, cancel: &AtomicBool) -> io::Result<Snapshot> {
        check(cancel)?;
        let result = Snapshot::for_comparison(&self.entry.path, self.session.clone(), cancel)?;
        check(cancel)?;
        Ok(result)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Row {
    pub index: [Option<usize>; 2],
    pub change: Option<usize>,
}

#[derive(Clone, Debug)]
pub(super) struct Change {
    pub lines: [Range<usize>; 2],
    pub start: usize,
}

pub(super) struct Diff {
    pub rows: Vec<Row>,
    pub changes: Vec<Change>,
    // Each line start, followed by one sentinel at the end of the document.
    offsets: [Vec<usize>; 2],
    pub columns: usize,
}

fn visible_body(line: &str) -> &str {
    line.strip_suffix("\r\n")
        .or_else(|| line.strip_suffix('\n'))
        .unwrap_or(line)
}

fn split<'a>(value: &'a str, columns: &mut usize) -> io::Result<(Vec<&'a str>, Vec<usize>)> {
    let mut lines = Vec::new();
    let mut offsets = vec![0];
    let mut offset = 0;
    for line in value.split_inclusive('\n') {
        if lines.len() == MAX_LINES {
            return Err(io::Error::other(text::LARGE.get()));
        }
        let body = visible_body(line);
        if body.len() > MAX_LINE_BYTES {
            return Err(io::Error::other(text::LONG.get()));
        }
        // Tabs are drawn as four cells in the viewer.
        *columns = (*columns).max(body.width() + body.matches('\t').count() * 4);
        lines.push(line);
        offset += line.len();
        offsets.push(offset);
    }
    Ok((lines, offsets))
}

impl Diff {
    pub fn compare(values: [&str; 2], cancel: &AtomicBool) -> io::Result<Self> {
        check(cancel)?;
        let mut columns = 0;
        let (left, a) = split(values[0], &mut columns)?;
        check(cancel)?;
        let (right, b) = split(values[1], &mut columns)?;
        check(cancel)?;
        let mut rows = Vec::with_capacity(left.len().max(right.len()));
        let mut changes = Vec::new();
        // On very dissimilar files the deadline lets similar produce a
        // coarser (but still complete) patch instead of blocking for minutes.
        let diff = TextDiff::configure()
            .timeout(Duration::from_millis(450))
            .diff_slices(&left, &right);
        check(cancel)?;
        for op in diff.ops() {
            let lines = [op.old_range(), op.new_range()];
            let change = (op.tag() != DiffTag::Equal).then_some(changes.len());
            for n in 0..lines[0].len().max(lines[1].len()) {
                let index =
                    std::array::from_fn(|i| (n < lines[i].len()).then_some(lines[i].start + n));
                rows.push(Row { index, change });
            }
            if change.is_some() {
                let length = lines[0].len().max(lines[1].len());
                changes.push(Change {
                    lines,
                    start: rows.len() - length,
                });
            }
        }
        Ok(Self {
            rows,
            changes,
            offsets: [a, b],
            columns,
        })
    }

    // A refresh may introduce changes above the current block. Preserve
    // its location instead of its ordinal number in the old comparison.
    pub fn nearest(&self, row: usize) -> usize {
        let i = self.changes.partition_point(|change| change.start < row);
        match (i.checked_sub(1), self.changes.get(i)) {
            (None, _) => 0,
            (Some(prev), None) => prev,
            (Some(prev), Some(next)) if row - self.changes[prev].start < next.start - row => prev,
            _ => i,
        }
    }

    pub fn count(&self, side: usize) -> usize {
        self.offsets[side].len() - 1
    }
    fn range(&self, side: usize, lines: Range<usize>) -> Range<usize> {
        self.offsets[side][lines.start]..self.offsets[side][lines.end]
    }
    pub fn line<'a>(&self, value: &'a str, side: usize, index: usize) -> &'a str {
        &value[self.range(side, index..index + 1)]
    }
    fn replace(&self, values: [&str; 2], change: usize, to: usize) -> io::Result<Arc<str>> {
        let lines = &self.changes.get(change).ok_or_else(changed)?.lines;
        let from = 1 - to;
        let src = &values[from][self.range(from, lines[from].clone())];
        let dest = self.range(to, lines[to].clone());
        let len = values[to].len() - dest.len() + src.len();
        if len > MAX_BYTES {
            return Err(io::Error::other(editor::FILE_TOO_LARGE.get()));
        }
        let mut output = String::with_capacity(len);
        output.push_str(&values[to][..dest.start]);
        output.push_str(src);
        output.push_str(&values[to][dest.end..]);
        Ok(output.into())
    }
}

#[derive(Clone)]
pub(super) struct Undo {
    pub target: usize,
    pub row: usize,
    pub written: Range<usize>,
    pub original: Range<usize>,
    text: Arc<str>,
}

pub(super) struct Model {
    pub docs: [Snapshot; 2],
    pub diff: Diff,
    pub undo: Option<Undo>,
    pub backup: Option<String>,
}

impl Model {
    pub fn load(pair: &[Endpoint; 2], initial: bool, cancel: &AtomicBool) -> io::Result<Self> {
        let docs = [pair[0].read(cancel)?, pair[1].read(cancel)?];
        let ids = docs.each_ref().map(Snapshot::local_identity);
        if ids[0].is_some() && ids[0] == ids[1] {
            return Err(io::Error::other(text::SAME_FILE.get()));
        }
        if initial {
            for (endpoint, id) in pair.iter().zip(ids) {
                if endpoint
                    .entry
                    .identity
                    .is_some_and(|expected| Some(expected) != id)
                {
                    return Err(changed());
                }
            }
        }
        let diff = Diff::compare([&docs[0].text, &docs[1].text], cancel)?;
        Ok(Self {
            docs,
            diff,
            undo: None,
            backup: None,
        })
    }

    pub fn apply(
        &self,
        pair: &[Endpoint; 2],
        change: usize,
        to: usize,
        undo: bool,
        cancel: &AtomicBool,
    ) -> io::Result<Self> {
        check(cancel)?;
        if !self.docs[to].writable() {
            return Err(io::Error::other(editor::READ_ONLY_FILE.get()));
        }
        let replacement = if undo {
            self.undo
                .as_ref()
                .filter(|u| u.target == to)
                .ok_or_else(changed)?
                .text
                .clone()
        } else {
            self.diff
                .replace([&self.docs[0].text, &self.docs[1].text], change, to)?
        };
        let mut docs = self.docs.clone();
        let previous = std::mem::replace(&mut docs[to].text, replacement.clone());
        // Build and validate the next view before committing any change.
        let diff = Diff::compare([&docs[0].text, &docs[1].text], cancel)?;
        // Read both even for Undo. A stale diff cannot overwrite either file.
        // The editor additionally checks the destination again as it saves.
        for side in [to, 1 - to] {
            if !self.docs[side].same_revision(&pair[side].read(cancel)?) {
                return Err(changed());
            }
        }
        check(cancel)?;
        docs[to] = self.docs[to].save_comparison(&pair[to].entry.path, replacement)?;
        let backup = docs[to].backup().map(|path| pair[to].location(path));
        let undo = (!undo).then(|| {
            let block = &self.diff.changes[change];
            let original = block.lines[to].clone();
            let written = original.start..original.start + block.lines[1 - to].len();
            Undo {
                target: to,
                row: block.start,
                written,
                original,
                text: previous,
            }
        });
        Ok(Self {
            docs,
            diff,
            undo,
            backup,
        })
    }
}
