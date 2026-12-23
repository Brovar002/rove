//! File facts shared by batch rename and organization. No metadata leaves the
//! requesting view. EXIF times describe the camera wall clock, not the Mac's
//! or Linux host's local interpretation of that instant.
use chrono::{Datelike, Local, NaiveDate, NaiveDateTime};
use exif::{In, Tag, Value};
use std::fs::{File, OpenOptions};
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::SystemTime;

// Shared by the organizer's photo mask and the metadata reader.
pub(crate) const PHOTO_SUFFIXES: &[&str] = &[
    "jpg", "jpeg", "heic", "heif", "png", "tif", "tiff", "webp", "avif", "gif", "dng", "raw",
    "jfif", "jpe", "cr2", "nef", "arw", "bmp",
];

// Bound bytes read because the TIFF parser can read to EOF. HEIF
// metadata may be stored far from the start of the file.
const HEADER_BUDGET: u64 = 4 * 1024 * 1024;

struct Header<'a> {
    file: &'a File,
    remaining: u64,
}

impl<'a> Header<'a> {
    fn open(mut file: &'a File) -> io::Result<BufReader<Self>> {
        file.rewind()?;
        Ok(BufReader::new(Self {
            file,
            remaining: HEADER_BUDGET,
        }))
    }
}

impl Read for Header<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = buf.len().min(self.remaining as usize);
        if n == 0 {
            return Ok(0);
        }
        let count = self.file.read(&mut buf[..n])?;
        self.remaining -= count as u64;
        Ok(count)
    }
}
impl Seek for Header<'_> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.file.seek(pos)
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Facts {
    size: u64,
    modified: Option<NaiveDateTime>,
    created: Option<NaiveDateTime>,
    shot: Option<NaiveDateTime>,
    model: Option<String>,
    dimensions: Option<(u32, u32)>,
    unknown_format: bool,
}

pub(crate) fn uses_capture_date(key: &str) -> bool {
    matches!(key, "date" | "time" | "year" | "month" | "day")
}

pub(crate) fn is_field(key: &str) -> bool {
    uses_capture_date(key)
        || matches!(
            key,
            "size" | "modified" | "created" | "camera" | "width" | "height"
        )
}

fn file_time(value: SystemTime) -> Option<NaiveDateTime> {
    let (secs, nanos) = match value.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(d) => (i64::try_from(d.as_secs()).ok()?, d.subsec_nanos()),
        Err(e) => {
            let d = e.duration();
            let floor = -i64::try_from(d.as_secs()).ok()?;
            if d.subsec_nanos() == 0 {
                (floor, 0)
            } else {
                (floor - 1, 1_000_000_000 - d.subsec_nanos())
            }
        }
    };
    let utc = chrono::DateTime::from_timestamp(secs, nanos)?;
    if !(1..=9999).contains(&utc.year()) {
        return None;
    }
    Some(utc.with_timezone(&Local).naive_local())
}

fn ascii(data: &exif::Exif, tag: Tag) -> Option<&[u8]> {
    let Value::Ascii(values) = &data.get_field(tag, In::PRIMARY)?.value else {
        return None;
    };
    values.first().map(Vec::as_slice)
}

fn shot_time(data: &exif::Exif) -> Option<NaiveDateTime> {
    let stamp = exif::DateTime::from_ascii(ascii(data, Tag::DateTimeOriginal)?).ok()?;
    if stamp.year == 0 {
        return None;
    }
    NaiveDate::from_ymd_opt(stamp.year.into(), stamp.month.into(), stamp.day.into())?.and_hms_opt(
        stamp.hour.into(),
        stamp.minute.into(),
        stamp.second.into(),
    )
}

fn camera(model: &[u8]) -> Option<String> {
    let raw = std::str::from_utf8(model).ok()?.trim();
    if raw.is_empty() || raw.len() > 160 || matches!(raw, "." | "..") {
        return None;
    }
    Some(raw.replace(
        |c: char| {
            c.is_control()
                || matches!(c, '/'|'\\'|':'|'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
        },
        "_",
    ))
}

fn dimensions(data: &exif::Exif) -> Option<(u32, u32)> {
    let n = |tag| {
        data.get_field(tag, In::PRIMARY)?
            .value
            .get_uint(0)
            .filter(|v| *v > 0)
    };
    Some((
        n(Tag::PixelXDimension).or_else(|| n(Tag::ImageWidth))?,
        n(Tag::PixelYDimension).or_else(|| n(Tag::ImageLength))?,
    ))
}

impl Facts {
    pub(crate) fn read(path: &Path) -> io::Result<Self> {
        let meta = path.symlink_metadata()?;
        if !meta.is_dir() && !meta.is_file() {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        let mut facts = Self {
            size: meta.len(),
            modified: meta.modified().ok().and_then(file_time),
            created: meta.created().ok().and_then(file_time),
            shot: None,
            model: None,
            dimensions: None,
            unknown_format: false,
        };
        let suffix = path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if !meta.is_file() || !(PHOTO_SUFFIXES.contains(&suffix.as_str()) || suffix == "ico") {
            return Ok(facts);
        }
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)?;
        use std::os::unix::fs::MetadataExt;
        let actual = file.metadata()?;
        if !actual.is_file() || (actual.dev(), actual.ino()) != (meta.dev(), meta.ino()) {
            return Err(io::Error::other(crate::tr::bulk::ITEM_CHANGED.get()));
        }
        // A .raw suffix can describe TIFF or a proprietary format. Both
        // readers sniff the bounded header instead of assuming the codec.
        match exif::Reader::new().read_from_container(&mut Header::open(&file)?) {
            Ok(data) => {
                facts.shot = shot_time(&data);
                facts.model = ascii(&data, Tag::Model).and_then(camera);
                facts.dimensions = dimensions(&data);
            }
            Err(exif::Error::NotFound(_)) => {}
            Err(_) => facts.unknown_format = true,
        }
        if facts.dimensions.is_none()
            && let Ok(reader) = image::ImageReader::new(Header::open(&file)?).with_guessed_format()
        {
            facts.unknown_format &= reader.format().is_none();
            facts.dimensions = reader.into_dimensions().ok();
        }
        Ok(facts)
    }

    pub(crate) fn unknown_format(&self) -> bool {
        self.unknown_format
    }

    pub(crate) fn captured(&self) -> bool {
        self.shot.is_some()
    }

    pub(crate) fn value(&self, key: &str) -> Option<String> {
        let date = self.shot.or(self.modified);
        Some(match key {
            "date" => date?.format("%Y-%m-%d").to_string(),
            "time" => date?.format("%H%M%S").to_string(),
            "year" => date?.format("%Y").to_string(),
            "month" => date?.format("%m").to_string(),
            "day" => date?.format("%d").to_string(),
            "modified" => self.modified?.format("%Y-%m-%d").to_string(),
            "created" => self.created?.format("%Y-%m-%d").to_string(),
            "camera" => self.model.clone()?,
            "size" => self.size.to_string(),
            "width" => self.dimensions?.0.to_string(),
            "height" => self.dimensions?.1.to_string(),
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sftp::tests::Fixture;
    use std::fs;
    use std::os::unix::fs::symlink;

    // Minimal little-endian TIFF. Model in IFD0, DateTimeOriginal in sub-IFD.
    fn example(stamp: &[u8; 20]) -> Vec<u8> {
        let mut b = b"II*\x00\x08\x00\x00\x00\x02\x00".to_vec();
        let entry = |id: u16, kind: u16, n: u32, at: u32| {
            let mut row = Vec::new();
            row.extend(id.to_le_bytes());
            row.extend(kind.to_le_bytes());
            row.extend(n.to_le_bytes());
            row.extend(at.to_le_bytes());
            row
        };
        b.extend(entry(0x0110, 2, 8, 56));
        b.extend(entry(0x8769, 4, 1, 38));
        b.extend([0; 4]);
        b.extend([1, 0]);
        b.extend(entry(0x9003, 2, 20, 64));
        b.extend([0; 4]);
        b.extend(b"X/4 Pro\0");
        b.extend(stamp);
        b
    }

    #[test]
    fn exif_capture_time_wins_and_camera_cannot_insert_a_path() {
        let tmp = Fixture::new();
        let tiff = example(b"2012:02:29 01:04:59\0");
        let mut jpeg = vec![0xff, 0xd8, 0xff, 0xe1];
        jpeg.extend(((tiff.len() + 8) as u16).to_be_bytes());
        jpeg.extend(b"Exif\0\0");
        jpeg.extend(&tiff);
        jpeg.extend([0xff, 0xd9]);
        for (name, bytes) in [("cam.tif", tiff), ("cam.JPG", jpeg)] {
            let path = tmp.0.join(name);
            fs::write(&path, bytes).unwrap();
            let facts = Facts::read(&path).unwrap();
            assert!(facts.captured());
            for (key, expected) in [
                ("year", "2012"),
                ("month", "02"),
                ("day", "29"),
                ("time", "010459"),
                ("date", "2012-02-29"),
                ("camera", "X_4 Pro"),
            ] {
                assert!(is_field(key));
                assert_eq!(facts.value(key).as_deref(), Some(expected));
            }
        }
        assert!(camera(b"..").is_none());
    }

    #[test]
    fn invalid_capture_dates_and_unknown_images_fall_back_to_file_time() {
        let tmp = Fixture::new();
        let path = tmp.0.join("untitled.tiff");
        for bytes in [example(b"2015:02:29 12:00:00\0"), b"broken".to_vec()] {
            fs::write(&path, bytes).unwrap();
            let facts = Facts::read(&path).unwrap();
            assert!(!facts.captured());
            assert_eq!(facts.value("date"), facts.value("modified"));
            assert!(facts.value("date").is_some());
        }
        assert_eq!(
            Facts::read(&path).unwrap().value("size").as_deref(),
            Some("6")
        );
        let link = tmp.0.join("link.tiff");
        symlink(&path, &link).unwrap();
        assert!(Facts::read(&link).is_err());
    }

    #[test]
    fn dimensions_without_exif_and_limited_reads() {
        let tmp = Fixture::new();
        let path = tmp.0.join("sample.png");
        image::GrayImage::new(97, 64).save(&path).unwrap();
        let facts = Facts::read(&path).unwrap();
        assert_eq!(facts.value("width").as_deref(), Some("97"));
        assert_eq!(facts.value("height").as_deref(), Some("64"));
        assert_eq!(facts.value("camera"), None);
        let file = File::open(&path).unwrap();
        let mut stream = Header {
            file: &file,
            remaining: 12,
        };
        let mut bytes = Vec::new();
        stream.read_to_end(&mut bytes).unwrap();
        stream.rewind().unwrap();
        assert_eq!(stream.read(&mut [0; 10]).unwrap(), 0);
        assert_eq!(bytes.len(), 12);
    }

    #[test]
    fn raw_files_use_the_container_signature_and_report_unknown_formats() {
        let tmp = Fixture::new();
        let path = tmp.0.join("cam.RAW");
        fs::write(&path, example(b"2012:02:29 01:04:59\0")).unwrap();
        let captured = Facts::read(&path).unwrap();
        assert!(captured.captured());
        assert_eq!(captured.value("date").as_deref(), Some("2012-02-29"));
        assert!(!captured.unknown_format());

        fs::write(&path, b"not a recognized image").unwrap();
        let unknown = Facts::read(&path).unwrap();
        assert!(unknown.unknown_format());
        assert_eq!(unknown.value("date"), unknown.value("modified"));

        image::GrayImage::new(1, 1)
            .save_with_format(&path, image::ImageFormat::Png)
            .unwrap();
        let missing = Facts::read(&path).unwrap();
        assert!(!missing.captured());
        assert!(!missing.unknown_format());
    }
}
