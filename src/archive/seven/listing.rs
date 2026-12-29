//! Parse 7-Zip's technical listing one bounded line at a time. Never use
//! arbitrary output as a diagnostic or pass it back as a command option.
use super::{Index, unsupported};
use crate::archive::{
    Builder, MAX_ENTRIES, MAX_PATH, MAX_PATH_BYTES, Member, check_expansion, safe_path,
};
use std::collections::HashMap;
use std::io;

const MAX_LINE: usize = MAX_PATH + 128;
const MAX_OUTPUT: usize = MAX_PATH_BYTES + MAX_ENTRIES * 1024;

pub(super) struct Listing {
    compressed: u64,
    consumed: usize,
    records: usize,
    line: Vec<u8>,
    fields: HashMap<String, String>,
    builder: Builder,
}

fn flag(value: &str) -> io::Result<bool> {
    match value {
        "+" => Ok(true),
        "-" => Ok(false),
        _ => Err(unsupported()),
    }
}
impl Listing {
    pub fn new(compressed: u64) -> Self {
        Self {
            compressed,
            consumed: 0,
            records: 0,
            line: Vec::new(),
            fields: HashMap::new(),
            builder: Builder::default(),
        }
    }
    pub fn push(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.consumed = self
            .consumed
            .checked_add(bytes.len())
            .ok_or_else(unsupported)?;
        if self.consumed > MAX_OUTPUT {
            return Err(unsupported());
        }
        for part in bytes.split_inclusive(|&b| b == b'\n') {
            if self.line.len() + part.len() > MAX_LINE {
                return Err(unsupported());
            }
            self.line.extend_from_slice(part);
            if self.line.last() == Some(&b'\n') {
                self.line.pop();
                self.consume_line()?;
                self.line.clear();
            }
        }
        Ok(())
    }
    fn consume_line(&mut self) -> io::Result<()> {
        let line = std::str::from_utf8(&self.line).map_err(|_| unsupported())?;
        if line.is_empty() {
            return self.commit();
        }
        // Depending on the build, 7zz prints one of these two prompts
        // before the first record even when stdin is a pipe.
        if self.fields.is_empty()
            && self.records == 0
            && matches!(
                line.trim(),
                "Enter password:" | "Enter password (will not be echoed):"
            )
        {
            return Ok(());
        }
        if line.chars().any(char::is_control) {
            return Err(unsupported());
        }
        let (key, value) = line.split_once(" = ").ok_or_else(unsupported)?;
        if self.fields.is_empty() != (key == "Path") || self.fields.contains_key(key) {
            return Err(unsupported());
        }
        match key {
            "Path" | "Folder" | "Size" | "Packed Size" | "Modified" | "Accessed" | "Created"
            | "Attributes" | "CRC" | "Encrypted" | "Method" | "Block" | "Solid" | "Host OS"
            | "Version" | "Volume Index" | "Characteristics" | "Checksum" | "User" | "Group"
            | "User ID" | "Group ID" => {}
            "Alternate Stream" | "Split Before" | "Split After" | "Anti" | "Commented"
                if value == "-" => {}
            "Symbolic Link" | "Hard Link" | "Copy Link" | "NT Security" if value.is_empty() => {}
            _ => return Err(unsupported()),
        }
        self.fields.insert(key.into(), value.into());
        Ok(())
    }
    fn commit(&mut self) -> io::Result<()> {
        if self.fields.is_empty() {
            return Ok(());
        }
        self.records += 1;
        if self.records > MAX_ENTRIES {
            return Err(unsupported());
        }
        let field = |key: &str| {
            self.fields
                .get(key)
                .map(String::as_str)
                .ok_or_else(unsupported)
        };
        let attributes = field("Attributes")?;
        let mut directory = false;
        let mut executable = false;
        for token in attributes.split_ascii_whitespace() {
            if token.len() == 10 && token.is_ascii() {
                match token.as_bytes()[0] {
                    b'-' => {}
                    b'd' => directory = true,
                    _ => return Err(unsupported()),
                }
                executable = matches!(token.as_bytes()[3], b'x' | b's');
            } else if token.bytes().all(|c| {
                matches!(
                    c,
                    b'A' | b'R' | b'H' | b'S' | b'D' | b'_' | b'.' | b'C' | b'I' | b'T' | b'X'
                )
            }) {
                directory |= token.contains('D');
            } else {
                return Err(unsupported());
            }
        }
        if let Some(value) = self.fields.get("Folder")
            && flag(value)? != directory
        {
            return Err(unsupported());
        }
        let size = field("Size")?.parse::<u64>().map_err(|_| unsupported())?;
        if directory && size != 0 {
            return Err(unsupported());
        }
        flag(field("Encrypted")?)?;
        let raw = field("Path")?;
        let path = safe_path(raw, directory)?;
        if path.as_os_str().is_empty() || path.as_os_str() != raw.trim_end_matches('/') {
            return Err(unsupported());
        }
        let modified = self
            .fields
            .get("Modified")
            .and_then(|s| chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S%.f").ok())
            .map(|dt| dt.and_utc().into());
        self.builder.insert(
            path,
            Member {
                directory,
                size,
                modified,
                executable,
                explicit: true,
            },
        )?;
        check_expansion(self.builder.unpacked, self.compressed)?;
        self.fields.clear();
        Ok(())
    }
    pub fn finish(mut self) -> io::Result<Index> {
        if !self.line.is_empty() {
            self.consume_line()?;
        }
        self.commit()?;
        Ok(self.builder.finish())
    }
}
