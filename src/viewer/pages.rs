//! Page boundaries stay anchored to absolute file offsets. Adjacent reads
//! agree on split UTF-8 characters and UTF-16 surrogate pairs.
use super::{PAGE_BYTES, codec::Codec, scan::Hit};
use std::fmt::Write as _;
use std::fs::{File, Metadata};
use std::io;
use std::ops::Range;
use std::os::unix::fs::{FileExt, MetadataExt};
use unicode_width::UnicodeWidthStr;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Stamp {
    id: (u64, u64),
    pub len: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}
impl Stamp {
    pub fn new(meta: &Metadata) -> Self {
        Self {
            id: (meta.dev(), meta.ino()),
            len: meta.len(),
            modified: (meta.mtime(), meta.mtime_nsec()),
            changed: (meta.ctime(), meta.ctime_nsec()),
        }
    }
}

#[derive(Default)]
pub(super) struct Block {
    pub start: u64,
    pub limit: u64,
    bytes: Vec<u8>,
    span: Range<usize>,
}
impl Block {
    pub fn data(&self) -> &[u8] {
        &self.bytes[self.span.clone()]
    }
    pub fn len(&self) -> u64 {
        self.span.len() as u64
    }

    pub fn read(
        &mut self,
        file: &File,
        size: u64,
        from: u64,
        codec: Option<Codec>,
        extra: u64,
    ) -> io::Result<()> {
        let base = from.saturating_sub(4) & !1;
        let consumed = from.saturating_sub(base);
        let count = size
            .saturating_sub(base)
            .min(consumed + PAGE_BYTES + extra + 4) as usize;
        self.bytes.resize(count, 0);
        file.read_exact_at(&mut self.bytes, base)?;
        let align = |i: u64| {
            codec.map_or((i as usize).min(count), |c| {
                c.align(&self.bytes, i as usize)
            })
        };
        let mut first = align(consumed);
        if base + first as u64 == 0
            && let Some(c) = codec
        {
            first = c.bom(&self.bytes);
        }
        self.start = base + first as u64;
        self.limit = base + align(consumed + PAGE_BYTES) as u64;
        self.span = first..align(consumed + PAGE_BYTES + extra);
        Ok(())
    }
}

pub(super) struct Page {
    pub lines: Vec<String>,
    pub columns: usize,
    pub requested_line: usize,
    pub start: u64,
    pub end: u64,
    pub nominal_offset: u64,
    pub file_size: u64,
    pub hex: bool,
    pub lossy: bool,
    pub codec: Codec,
    pub stamp: Stamp,
    pub marks: Vec<(usize, Range<usize>)>,
    pub row_starts: Vec<u64>,
}

impl Page {
    pub fn edit_offset(
        &self,
        active: usize,
        first: usize,
        count: usize,
        anchor: Option<u64>,
    ) -> u64 {
        if count > 0 && !(first..first.saturating_add(count)).contains(&active) {
            self.row_starts.get(first).copied()
        } else {
            anchor
                .filter(|p| (self.start..self.end).contains(p))
                .or_else(|| self.row_starts.get(active).copied())
        }
        .unwrap_or(self.start)
    }
}

#[derive(Clone, Copy)]
pub(super) struct View {
    pub offset: u64,
    pub hex: bool,
    pub tail: bool,
    pub codec: Codec,
    pub hit: Option<Hit>,
}

impl View {
    pub fn read(&self, file: &File, stamp: Stamp) -> io::Result<Page> {
        let file_size = stamp.len;
        let last = file_size.saturating_sub(1) / PAGE_BYTES * PAGE_BYTES;
        let nominal_offset = if self.tail {
            last
        } else {
            (self.offset / PAGE_BYTES * PAGE_BYTES).min(last)
        };
        // A log that has only just crossed a page boundary would otherwise
        // show a few bytes of content and a mostly empty window.
        let from = if self.tail {
            file_size.saturating_sub(PAGE_BYTES)
        } else {
            nominal_offset
        };
        // The panel allows a 4096-byte literal. Unicode case folding can
        // widen every scalar to four bytes. Never allocate from an unchecked
        // caller-provided range, even if a panel refers to an older file.
        let changed = || io::Error::other(crate::tr::viewer_extra::CHANGED.get());
        let extra = if let Some(h) = self.hit {
            if h.start != self.offset
                || h.start >= h.end
                || h.end > file_size
                || h.end - h.start > 4 * 4096
            {
                return Err(changed());
            }
            h.end.saturating_sub(from.saturating_add(PAGE_BYTES))
        } else {
            0
        };
        let mut block = Block::default();
        block.read(
            file,
            file_size,
            from,
            (!self.hex).then_some(self.codec),
            extra,
        )?;
        let start = block.start;
        let end = start + block.len();
        let data = block.data();
        let relative = |offset: u64| offset.saturating_sub(start).min(block.len()) as usize;
        if let Some(h) = self.hit
            && (h.start < start
                || h.end > end
                || (!self.hex
                    && [h.start, h.end].into_iter().any(|at| {
                        let raw = relative(at);
                        self.codec.align(data, raw) != raw
                    })))
        {
            return Err(changed());
        }
        let target = relative(self.offset);
        let explicit = !self.tail && self.offset > start && self.offset < end;
        let mut marks = Vec::new();
        let mut row_starts = Vec::new();
        let mut lines = Vec::new();
        let hit = self.hit.map(|h| relative(h.start)..relative(h.end));
        let requested_line;
        let mut lossy = false;
        if self.hex {
            requested_line = target / 16;
            let hit = hit.or_else(|| explicit.then_some(target..target + 1));
            for (index, bytes) in data.chunks(16).enumerate() {
                let pos = index * 16;
                let mut line = format!("{:016x}  ", start + pos as u64);
                for byte in bytes {
                    let _ = write!(line, "{byte:02x} ");
                }
                for _ in bytes.len()..16 {
                    line.push_str("   ");
                }
                line.push_str(" │");
                for byte in bytes {
                    line.push(if (0x20..=0x7e).contains(byte) {
                        *byte as char
                    } else {
                        '.'
                    });
                }
                line.push('│');
                if let Some(hit) = &hit {
                    let a = hit.start.saturating_sub(pos);
                    let b = hit.end.saturating_sub(pos).min(bytes.len());
                    if a < b {
                        marks.push((index, 18 + a * 3..18 + b * 3 - 1));
                        // Hexadecimal and printable columns highlight the
                        // same bytes. StyledText ranges are UTF-8 byte ranges.
                        let ascii = 18 + 16 * 3 + " │".len();
                        marks.push((index, ascii + a..ascii + b));
                    }
                }
                lines.push(line);
            }
        } else {
            let (decoded, bad) = self.codec.decode(data);
            lossy = bad;
            let position = |raw: usize| {
                if self.codec == Codec::Utf8 && !bad {
                    raw
                } else {
                    self.codec.decode(&data[..raw]).0.len()
                }
            };
            let target = position(target).min(decoded.len());
            requested_line = decoded.as_bytes()[..target]
                .iter()
                .filter(|b| **b == b'\n')
                .count();
            let text_hit = hit.map(|h| position(h.start)..position(h.end)).or_else(|| {
                if !explicit {
                    return None;
                }
                let at = decoded.floor_char_boundary(target);
                decoded[at..]
                    .chars()
                    .next()
                    .map(|ch| at..at + ch.len_utf8())
            });
            let mut pos = 0;
            for (i, line) in decoded.split('\n').enumerate() {
                let text = line.strip_suffix('\r').unwrap_or(line);
                if self.codec == Codec::Utf8 && !lossy {
                    row_starts.push(start + pos as u64);
                }
                if let Some(hit) = &text_hit {
                    let a = hit.start.saturating_sub(pos);
                    let b = hit.end.saturating_sub(pos).min(text.len());
                    if a < b && text.is_char_boundary(a) && text.is_char_boundary(b) {
                        marks.push((i, present(&text[..a]).len()..present(&text[..b]).len()));
                    }
                }
                lines.push(present(text));
                pos += line.len() + 1;
            }
        }
        let columns = lines.iter().map(|line| line.width()).max().unwrap_or(0);
        Ok(Page {
            lines,
            columns,
            requested_line,
            start,
            end,
            nominal_offset,
            file_size,
            hex: self.hex,
            lossy,
            codec: self.codec,
            stamp,
            marks,
            row_starts,
        })
    }
}

fn present(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\t' => out.push_str("    "),
            c if c.is_control() => out.push('·'),
            c => out.push(c),
        }
    }
    out
}
