//! Cancellable literal search. Each window owns the matches that start
//! in it and reads a small lookahead to finish the last possible match.
use super::{
    PAGE_BYTES,
    codec::Codec,
    open_regular,
    pages::{Block, Stamp},
};
use crate::tr::viewer_extra as tr;
use regex::RegexBuilder;
use std::fs::File;
use std::io;
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

const LIMIT: usize = 1024;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Hit {
    pub start: u64,
    pub end: u64,
    pub wrapped: bool,
}

#[derive(Default)]
pub(super) struct Cancel {
    pub stopped: AtomicBool,
    pub scanned: AtomicU64,
}

pub(super) struct Running {
    pub cancel: Arc<Cancel>,
    pub total: u64,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.cancel.stopped.store(true, Ordering::Relaxed);
    }
}

enum Pattern {
    Text(regex::Regex, Codec),
    Hex(regex::bytes::Regex),
}

impl Pattern {
    fn new(query: &str, codec: Option<Codec>) -> io::Result<Self> {
        if query.is_empty() || query.len() > LIMIT {
            return Err(io::Error::other(tr::QUERY_LIMIT.get()));
        }
        let Some(codec) = codec else {
            let digits = query
                .chars()
                .filter(|c| !c.is_ascii_whitespace())
                .collect::<String>();
            if digits.is_empty()
                || !digits.len().is_multiple_of(2)
                || !digits.bytes().all(|b| b.is_ascii_hexdigit())
            {
                return Err(io::Error::other(tr::HEX_INVALID.get()));
            }
            let mut pattern = String::from("(?-u:");
            for pair in digits.as_bytes().as_chunks::<2>().0 {
                pattern.push_str("\\x");
                pattern.push(pair[0] as char);
                pattern.push(pair[1] as char);
            }
            pattern.push(')');
            return regex::bytes::Regex::new(&pattern)
                .map(Self::Hex)
                .map_err(io::Error::other);
        };
        RegexBuilder::new(&regex::escape(query))
            .case_insensitive(true)
            .build()
            .map(|regex| Self::Text(regex, codec))
            .map_err(io::Error::other)
    }

    fn find(&self, window: &Block, starts: &Range<u64>, backwards: bool) -> Option<(u64, u64)> {
        let first = starts.start.saturating_sub(window.start).min(window.len()) as usize;
        let last = (starts.end.min(window.limit)).saturating_sub(window.start) as usize;
        if first >= last {
            return None;
        }
        let data = window.data();
        let base = window.start;
        match self {
            Self::Hex(regex) => {
                let mut hits = regex
                    .find_iter(&data[first..])
                    .take_while(|m| m.start() < last - first);
                let m = if backwards { hits.last() } else { hits.next() }?;
                Some((
                    base + (first + m.start()) as u64,
                    base + (first + m.end()) as u64,
                ))
            }
            Self::Text(regex, codec) => {
                let first = codec.align(data, first);
                let last = codec.align(data, last);
                if first >= last {
                    return None;
                }
                let bytes = &data[first..];
                let (text, lossy) = codec.decode(bytes);
                let stop = if *codec == Codec::Utf8 && !lossy {
                    last - first
                } else {
                    codec.decode(&data[first..last]).0.len()
                };
                let mut hits = regex.find_iter(&text).take_while(|m| m.start() < stop);
                let m = if backwards { hits.last() } else { hits.next() }?;
                let offset = |pos| base + (first + codec.offset(bytes, &text, pos, lossy)) as u64;
                Some((offset(m.start()), offset(m.end())))
            }
        }
    }
}

pub(super) struct Request {
    pub query: String,
    pub codec: Option<Codec>,
    pub backwards: bool,
    pub from: u64,
    pub expected: Stamp,
}

impl Request {
    pub fn run(&self, path: &Path, cancel: &Cancel) -> io::Result<Option<Hit>> {
        let (file, metadata) = open_regular(path)?;
        if Stamp::new(&metadata) != self.expected {
            return Err(io::Error::other(tr::CHANGED.get()));
        }
        let result = self.search(&file, cancel)?;
        let (_, now) = open_regular(path)?;
        if Stamp::new(&now) != self.expected {
            return Err(io::Error::other(tr::CHANGED.get()));
        }
        Ok(result)
    }

    fn search(&self, file: &File, cancel: &Cancel) -> io::Result<Option<Hit>> {
        let pattern = Pattern::new(&self.query, self.codec)?;
        let size = self.expected.len;
        let from = self.from.min(size);
        let ranges = if self.backwards {
            [0..from, from..size]
        } else {
            [from..size, 0..from]
        };
        let mut block = Block::default();
        for (pass, range) in ranges.into_iter().enumerate() {
            if range.is_empty() {
                continue;
            }
            let last = (range.end - 1) / PAGE_BYTES;
            let first = range.start / PAGE_BYTES;
            for step in 0..=last - first {
                if cancel.stopped.load(Ordering::Relaxed) {
                    return Err(io::ErrorKind::Interrupted.into());
                }
                let page = if self.backwards {
                    last - step
                } else {
                    first + step
                };
                let start = page * PAGE_BYTES;
                // Unicode simple case folding can change the byte width of a
                // character. Four bytes per input byte covers UTF-8 and UTF-16.
                let extra = self.query.len() as u64 * 4 + 4;
                block.read(file, size, start, self.codec, extra)?;
                if let Some((start, end)) = pattern.find(&block, &range, self.backwards) {
                    return Ok(Some(Hit {
                        start,
                        end,
                        wrapped: pass == 1,
                    }));
                }
                let done = (start.saturating_add(PAGE_BYTES).min(range.end))
                    .saturating_sub(start.max(range.start));
                cancel.scanned.fetch_add(done, Ordering::Relaxed);
            }
        }
        Ok(None)
    }
}
