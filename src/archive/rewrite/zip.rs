//! Classic single-disk ZIP records. Retained payloads stay compressed. Preserve
//! their timestamps, attributes, extra fields, comments and data descriptors.
//! Refuse ambiguous layouts instead of guessing where a record ends.
use super::{
    Archive, BLOCK, MAX_ENTRIES, MAX_PATH, MAX_TOTAL, check, check_expansion, invalid, safe_path,
    unsupported, verify_error,
};
use chrono::{Datelike, Timelike};
use flate2::{Compression, write::DeflateEncoder};
use std::fs::File;
use std::io::{self, Read, Seek, Write};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{SystemTime, UNIX_EPOCH};

const DIRECTORY_LIMIT: usize = 32 * 1024 * 1024;
const LOCAL: usize = 30;
const CENTRAL: usize = 46;
const END: usize = 22;
const UTF8: u16 = 0x800;

fn u16_at(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(bytes[at..at + 2].try_into().unwrap())
}
fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}
fn put16(bytes: &mut [u8], at: usize, value: u16) {
    bytes[at..at + 2].copy_from_slice(&value.to_le_bytes());
}
fn put32(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

fn limit() -> io::Error {
    invalid(crate::tr::archive::ARCHIVE_SIZE_LIMIT.get())
}

pub(super) struct Catalog {
    pub records: Vec<Original>,
    pub comment: Vec<u8>,
}

pub(super) struct Original {
    pub path: PathBuf,
    start: u64,
    end: u64,
    central: Vec<u8>,
}

impl Catalog {
    pub fn read(file: &File, archive: &Archive, cancel: &AtomicBool) -> io::Result<Self> {
        let length = file.metadata()?.len();
        let mut tail = vec![0; length.min((END + u16::MAX as usize) as u64) as usize];
        let tail_offset = length - tail.len() as u64;
        file.read_exact_at(&mut tail, tail_offset)?;
        let end = tail
            .windows(END)
            .enumerate()
            .rev()
            .find_map(|(i, b)| {
                (b.starts_with(b"PK\x05\x06") && i + END + u16_at(b, 20) as usize == tail.len())
                    .then_some(i)
            })
            .ok_or_else(unsupported)?;
        let e = &tail[end..];
        let count = u16_at(e, 10) as usize;
        let size = u32_at(e, 12) as usize;
        let offset = u64::from(u32_at(e, 16));
        if u32_at(e, 4) != 0
            || u16_at(e, 8) as usize != count
            || count > MAX_ENTRIES
            || e.len() != END + u16_at(e, 20) as usize
            || size > DIRECTORY_LIMIT
            || offset + size as u64 + e.len() as u64 != length
        {
            return Err(unsupported());
        }
        let mut bytes = vec![0; size];
        file.read_exact_at(&mut bytes, offset)?;
        let mut entries = bytes.as_slice();
        let mut records = Vec::with_capacity(count);
        for _ in 0..count {
            check(cancel)?;
            if entries.len() < CENTRAL
                || !entries.starts_with(b"PK\x01\x02")
                || u16_at(entries, 34) != 0
                || !matches!(u16_at(entries, 10), 0 | 8)
                || u16_at(entries, 8) & !(UTF8 | 0xe) != 0
            {
                return Err(unsupported());
            }
            let name_len = u16_at(entries, 28) as usize;
            let total =
                CENTRAL + name_len + u16_at(entries, 30) as usize + u16_at(entries, 32) as usize;
            let central = entries.get(..total).ok_or_else(unsupported)?;
            let name = std::str::from_utf8(&central[CENTRAL..CENTRAL + name_len])
                .map_err(|_| unsupported())?;
            let dir = name.ends_with('/');
            let path = safe_path(name, dir)?;
            let path = if archive.index.members.contains_key(&path) {
                path
            } else {
                super::reader_key(&path)
            };
            if !path.as_os_str().is_empty()
                && !archive.index.members.get(&path).is_some_and(|m| {
                    m.explicit && m.directory == dir && m.size == u64::from(u32_at(central, 24))
                })
            {
                return Err(unsupported());
            }
            records.push(Original {
                path,
                start: u64::from(u32_at(entries, 42)),
                end: 0,
                central: central.to_owned(),
            });
            entries = &entries[total..];
        }
        if !entries.is_empty() {
            return Err(unsupported());
        }

        // Some archivers order the central directory differently from the
        // physical sequence. Validate both, and keep the original logical order.
        let mut positions: Vec<_> = (0..count).collect();
        positions.sort_unstable_by_key(|i| records[*i].start);
        let mut next = offset;
        for i in positions.into_iter().rev() {
            check(cancel)?;
            let record = &mut records[i];
            record.end = next;
            record.validate(file)?;
            next = record.start;
        }
        if next != 0 {
            return Err(unsupported());
        } // No executable prefix or hidden records.
        Ok(Self {
            records,
            comment: e[END..].to_vec(),
        })
    }
}

impl Original {
    fn validate(&self, file: &File) -> io::Result<()> {
        if self.end < self.start + LOCAL as u64 {
            return Err(unsupported());
        }
        let mut local = [0; LOCAL];
        file.read_exact_at(&mut local, self.start)?;
        let central = &self.central;
        if !local.starts_with(b"PK\x03\x04")
            || local[6..10] != central[8..12]
            || u16_at(&local, 26) != u16_at(central, 28)
        {
            return Err(unsupported());
        }
        let name_len = u16_at(&local, 26) as usize;
        if name_len > MAX_PATH {
            return Err(unsupported());
        }
        let mut name = [0; MAX_PATH];
        file.read_exact_at(&mut name[..name_len], self.start + LOCAL as u64)?;
        if name[..name_len] != central[CENTRAL..CENTRAL + name_len] {
            return Err(unsupported());
        }
        let data = self.start + (LOCAL + name_len) as u64 + u64::from(u16_at(&local, 28));
        let end = data + u64::from(u32_at(central, 20));
        if u16_at(&local, 6) & 8 == 0 {
            if end != self.end || local[14..26] != central[16..28] {
                return Err(unsupported());
            }
        } else {
            // The sizes/CRC follow streamed data. ZIP64 central directories
            // are excluded by the reader. A local descriptor can still be wide.
            let descriptor = self.end.checked_sub(end).ok_or_else(unsupported)?;
            let mut trailer = [0; 24];
            if !matches!(descriptor, 12 | 16 | 20 | 24) {
                return Err(unsupported());
            }
            let mut bytes = &mut trailer[..descriptor as usize];
            file.read_exact_at(bytes, end)?;
            if matches!(descriptor, 16 | 24) {
                if !bytes.starts_with(b"PK\x07\x08") {
                    return Err(unsupported());
                }
                bytes = &mut bytes[4..];
            }
            if bytes.len() == 12 {
                if bytes[..] != central[16..28] {
                    return Err(unsupported());
                }
            } else if bytes[0..8] != central[16..24]
                || bytes[12..16] != central[24..28]
                || u32_at(bytes, 8) != 0
                || u32_at(bytes, 16) != 0
            {
                return Err(unsupported());
            }
        }
        Ok(())
    }

    pub fn crc(&self) -> u32 {
        u32_at(&self.central, 16)
    }

    pub fn permissions(&self) -> u32 {
        let mode = (u32_at(&self.central, 38) >> 16) & 0o777;
        if mode == 0 { 0o600 } else { mode }
    }

    pub fn comment(&self) -> &[u8] {
        let n = u16_at(&self.central, 32) as usize;
        &self.central[self.central.len() - n..]
    }
}

// A second filename in an Info-ZIP Unicode Path field would point at the old
// name after a move. Omit just that field, and set UTF-8 on the new name.
fn rename_header(header: &[u8], fixed: usize, flags: usize, name: &[u8]) -> io::Result<Vec<u8>> {
    let start = fixed + u16_at(header, fixed_name_len(fixed)) as usize;
    let end = start + u16_at(header, fixed_name_len(fixed) + 2) as usize;
    let mut extra = header.get(start..end).ok_or_else(unsupported)?;
    let mut result = header[..fixed].to_owned();
    put16(&mut result, flags, u16_at(header, flags) | UTF8);
    result.extend_from_slice(name);
    while !extra.is_empty() {
        if extra.len() < 4 {
            return Err(unsupported());
        }
        let size = 4 + u16_at(extra, 2) as usize;
        let field = extra.get(..size).ok_or_else(unsupported)?;
        if u16_at(field, 0) != 0x7075 {
            result.extend_from_slice(field);
        }
        extra = &extra[size..];
    }
    let extra_len = result.len() - fixed - name.len();
    put16(&mut result, fixed_name_len(fixed), name.len() as u16);
    put16(&mut result, fixed_name_len(fixed) + 2, extra_len as u16);
    result.extend_from_slice(&header[end..]);
    Ok(result)
}

fn fixed_name_len(fixed: usize) -> usize {
    if fixed == CENTRAL { 28 } else { 26 }
}

pub(super) struct Info<'a> {
    pub path: &'a Path,
    pub directory: bool,
    pub permissions: u32,
    pub modified: SystemTime,
    pub comment: &'a [u8],
}

impl Info<'_> {
    fn fields(&self) -> (u16, u16, Vec<u8>) {
        let secs = self
            .modified
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
            .min(u32::MAX as u64) as u32;
        let date = chrono::DateTime::from_timestamp(i64::from(secs), 0)
            .unwrap()
            .with_timezone(&chrono::Local);
        let time = (date.hour() << 11 | date.minute() << 5 | (date.second() / 2)) as u16;
        let day = ((date.year().clamp(1980, 2107) as u32 - 1980) << 9
            | date.month() << 5
            | date.day()) as u16;
        let mut stamp = vec![0x55, 0x54, 5, 0, 1];
        stamp.extend_from_slice(&secs.to_le_bytes());
        (time, day, stamp)
    }
}

fn name(path: &Path, directory: bool) -> io::Result<Vec<u8>> {
    let mut bytes = path.as_os_str().as_encoded_bytes().to_owned();
    if directory {
        bytes.push(b'/');
    }
    if bytes.is_empty() || bytes.len() > MAX_PATH {
        return Err(unsupported());
    }
    Ok(bytes)
}

pub(super) struct Writer<'a> {
    out: &'a mut File,
    directory: Vec<u8>,
    count: usize,
    cancel: &'a AtomicBool,
    block: Vec<u8>,
}

impl<'a> Writer<'a> {
    pub fn new(out: &'a mut File, cancel: &'a AtomicBool) -> Self {
        Self {
            out,
            directory: Vec::new(),
            count: 0,
            cancel,
            block: vec![0; BLOCK],
        }
    }
    fn position(&mut self) -> io::Result<u32> {
        let pos = self.out.stream_position()?;
        if pos > MAX_TOTAL {
            return Err(limit());
        }
        Ok(pos as u32)
    }

    fn register(&mut self, mut header: Vec<u8>, offset: u32) -> io::Result<()> {
        if self.count >= MAX_ENTRIES || self.directory.len() + header.len() > DIRECTORY_LIMIT {
            return Err(limit());
        }
        put32(&mut header, 42, offset);
        self.directory.extend_from_slice(&header);
        self.count += 1;
        Ok(())
    }

    pub fn retain(
        &mut self,
        src: &File,
        row: Original,
        path: &Path,
        directory: bool,
    ) -> io::Result<()> {
        let offset = self.position()?;
        let mut at = row.start;
        let header = if row.path == path {
            row.central
        } else {
            let new_name = name(path, directory)?;
            let mut local = vec![0; LOCAL];
            src.read_exact_at(&mut local, at)?;
            let len = LOCAL + u16_at(&local, 26) as usize + u16_at(&local, 28) as usize;
            local.resize(len, 0);
            src.read_exact_at(&mut local, at)?;
            self.out
                .write_all(&rename_header(&local, LOCAL, 6, &new_name)?)?;
            at += len as u64;
            rename_header(&row.central, CENTRAL, 8, &new_name)?
        };
        while at < row.end {
            check(self.cancel)?;
            let n = (row.end - at).min(BLOCK as u64) as usize;
            src.read_exact_at(&mut self.block[..n], at)?;
            self.out.write_all(&self.block[..n])?;
            at += n as u64;
        }
        self.register(header, offset)
    }

    pub fn generate(
        &mut self,
        info: Info<'_>,
        input: &mut (impl Read + Seek),
        size: u64,
    ) -> io::Result<u32> {
        check(self.cancel)?;
        let offset = self.position()?;
        let name = name(info.path, info.directory)?;
        let (time, day, extra) = info.fields();
        let mut header = [0; LOCAL];
        header[..4].copy_from_slice(b"PK\x03\x04");
        put16(&mut header, 4, 20);
        put16(&mut header, 6, UTF8);
        put16(&mut header, 10, time);
        put16(&mut header, 12, day);
        put16(&mut header, 26, name.len() as u16);
        put16(&mut header, 28, extra.len() as u16);
        self.out.write_all(&header)?;
        self.out.write_all(&name)?;
        self.out.write_all(&extra)?;
        let start = self.position()?;
        let mut crc = 0u32;
        if size != 0 {
            let mut encoded = DeflateEncoder::new(&mut *self.out, Compression::fast());
            crc = copy(input, &mut encoded, size, &mut self.block, self.cancel)?;
            encoded.finish()?;
            if check_expansion(size, u64::from(self.position()? - start)).is_err() {
                // Keep highly repetitive input readable under the same expansion
                // limits that apply when opening any archive.
                input.rewind()?;
                self.out.set_len(u64::from(start))?;
                self.out.seek(io::SeekFrom::Start(u64::from(start)))?;
                if copy(input, self.out, size, &mut self.block, self.cancel)? != crc {
                    return Err(verify_error());
                }
            } else {
                put16(&mut header, 8, 8);
            }
        }
        put32(&mut header, 14, crc);
        put32(&mut header, 18, self.position()? - start);
        put32(&mut header, 22, size as u32);
        self.out.write_all_at(&header, u64::from(offset))?;

        let mut central = vec![0; CENTRAL];
        central[..4].copy_from_slice(b"PK\x01\x02");
        put16(&mut central, 4, 0x0314);
        central[6..32].copy_from_slice(&header[4..]);
        put16(&mut central, 32, info.comment.len() as u16);
        let (kind, dos) = if info.directory {
            (0o040000, 0x10)
        } else {
            (0o100000, 0)
        };
        put32(
            &mut central,
            38,
            ((kind | (info.permissions & 0o777)) << 16) | dos,
        );
        central.extend_from_slice(&name);
        central.extend_from_slice(&extra);
        central.extend_from_slice(info.comment);
        self.register(central, offset)?;
        Ok(crc)
    }

    pub fn finish(mut self, comment: &[u8]) -> io::Result<()> {
        check(self.cancel)?;
        let offset = self.position()?;
        let mut end = [0; END];
        end[..4].copy_from_slice(b"PK\x05\x06");
        put16(&mut end, 8, self.count as u16);
        put16(&mut end, 10, self.count as u16);
        put32(&mut end, 12, self.directory.len() as u32);
        put32(&mut end, 16, offset);
        put16(&mut end, 20, comment.len() as u16);
        if u64::from(offset) + (self.directory.len() + END + comment.len()) as u64 > MAX_TOTAL {
            return Err(limit());
        }
        self.out.write_all(&self.directory)?;
        self.out.write_all(&end)?;
        self.out.write_all(comment)?;
        self.out.sync_all()
    }
}

fn copy(
    from: &mut impl Read,
    to: &mut impl Write,
    size: u64,
    buffer: &mut [u8],
    cancel: &AtomicBool,
) -> io::Result<u32> {
    let mut remaining = size;
    let mut crc = crc32fast::Hasher::new();
    while remaining > 0 {
        check(cancel)?;
        let n = remaining.min(buffer.len() as u64) as usize;
        from.read_exact(&mut buffer[..n])?;
        crc.update(&buffer[..n]);
        to.write_all(&buffer[..n])?;
        remaining -= n as u64;
    }
    Ok(crc.finalize())
}
