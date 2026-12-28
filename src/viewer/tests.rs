use super::{PAGE_BYTES, is_binary, open_regular, read_page};
use std::fs::{self, File};
use std::io::{self, Seek, SeekFrom, Write};
use std::os::unix::fs::symlink;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_FIXTURE: AtomicU64 = AtomicU64::new(0);
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let id = NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("rove-viewer-{}-{id}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn binary_detection_keeps_unicode_and_plain_text_readable() {
    assert!(!is_binary("Привет 🦀\n\ttext".as_bytes()));
    assert!(!is_binary(b""));
    assert!(is_binary(b"a\0b"));
    assert!(is_binary(&[1, 2, 3, 4, 5]));
    assert!(!is_binary(&[0xff, 0xfd, b'a']));
}

#[test]
fn sparse_large_file_pages_preserve_split_utf8_characters() {
    let fixture = Fixture::new();
    let path = fixture.0.join("large.txt");
    let mut file = File::create(&path).unwrap();
    file.set_len(5 * 1024 * 1024 * 1024).unwrap();
    file.seek(SeekFrom::Start(PAGE_BYTES - 1)).unwrap();
    file.write_all("🦀END".as_bytes()).unwrap();
    let (mut file, metadata) = open_regular(&path).unwrap();
    let first = read_page(&mut file, metadata.len(), 0, false).unwrap();
    let second = read_page(&mut file, metadata.len(), PAGE_BYTES, false).unwrap();
    assert_eq!(first.end, PAGE_BYTES + 3);
    assert_eq!(second.start, first.end);
    assert!(first.lines.last().unwrap().ends_with('🦀'));
    assert!(second.lines[0].starts_with("END"));
    assert!(!first.lossy && !second.lossy);
    assert!(first.end - first.start <= PAGE_BYTES + 3);
    let end = read_page(&mut file, metadata.len(), metadata.len() - 1, true).unwrap();
    assert_eq!(end.end, metadata.len());
    assert_eq!(end.lines.len(), PAGE_BYTES as usize / 16);
}

#[test]
fn search_offsets_reveal_the_matching_row_inside_a_later_page() {
    let fixture = Fixture::new();
    let path = fixture.0.join("search.txt");
    let mut bytes = vec![b'a'; PAGE_BYTES as usize - 1];
    bytes.extend_from_slice("🦀END\n\nРаз\r\nДва\t".as_bytes());
    let target = bytes.len() as u64;
    bytes.extend_from_slice("Три\n".as_bytes());
    fs::write(&path, bytes).unwrap();
    let (mut file, metadata) = open_regular(&path).unwrap();
    let page = read_page(&mut file, metadata.len(), target, false).unwrap();
    assert_eq!(page.nominal_offset, PAGE_BYTES);
    assert_eq!(page.requested_line, 3);
    assert_eq!(page.lines[page.requested_line], "Два    Три");
}

#[test]
fn rejects_special_files_and_handles_regular_symlinks() {
    let fixture = Fixture::new();
    let file = fixture.0.join("regular.txt");
    fs::write(&file, "hello").unwrap();
    let link = fixture.0.join("link");
    symlink(&file, &link).unwrap();
    assert!(open_regular(&link).is_ok());
    assert!(open_regular(&fixture.0).is_err());
    let fifo = fixture.0.join("pipe");
    let name = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: name is NUL-terminated and belongs to this isolated fixture.
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    assert_eq!(
        open_regular(&fifo).unwrap_err().kind(),
        io::ErrorKind::InvalidInput
    );
}

use super::{
    Mode, ViewerContent,
    codec::Codec,
    pages::{Stamp, View},
    parse_offset, read_content, read_tail,
    scan::{Cancel, Hit, Request},
};
use std::path::Path;

fn stamp(path: &Path) -> Stamp {
    Stamp::new(&fs::metadata(path).unwrap())
}

fn find(path: &Path, query: &str, codec: Option<Codec>, from: u64, backwards: bool) -> Option<Hit> {
    Request {
        query: query.into(),
        codec,
        backwards,
        from,
        expected: stamp(path),
    }
    .run(path, &Cancel::default())
    .unwrap()
}

fn marked_page(path: &Path, codec: Option<Codec>, found: Hit) -> super::Page {
    let (file, meta) = open_regular(path).unwrap();
    View {
        offset: found.start,
        hex: codec.is_none(),
        tail: false,
        hit: Some(found),
        codec: codec.unwrap_or(Codec::Utf8),
    }
    .read(&file, Stamp::new(&meta))
    .unwrap()
}

#[test]
fn text_search_crosses_pages_and_reports_exact_highlights_beyond_tabs() {
    let fixture = Fixture::new();
    let path = fixture.0.join("file");
    let mut bytes = vec![b'a'; PAGE_BYTES as usize * 3 - 5];
    bytes.extend_from_slice(b"\n\t");
    let first = bytes.len() as u64;
    bytes.extend_from_slice("Я🦀ТЕСТ".as_bytes());
    let last = bytes.len() as u64;
    bytes.extend_from_slice("    next".as_bytes());
    fs::write(&path, bytes).unwrap();
    let codec = Some(Codec::Utf8);
    let backwards = find(&path, "я🦀тест", codec, last, true).unwrap();
    let forwards = find(&path, "я🦀тест", codec, 0, false).unwrap();
    assert_eq!(forwards, backwards);
    assert_eq!(
        forwards,
        Hit {
            start: first,
            end: last,
            wrapped: false
        }
    );
    let page = marked_page(&path, codec, forwards);
    assert_eq!(page.nominal_offset, 2 * PAGE_BYTES);
    assert_eq!(page.requested_line, 1);
    let (row, range) = &page.marks[0];
    assert_eq!(range.start, 4);
    assert_eq!(&page.lines[*row][range.clone()], "Я🦀ТЕСТ");
    assert_eq!(page.row_starts[1], first - 1);
}

#[test]
fn search_advances_between_matches_on_one_line_wraps_and_treats_metacharacters_literally() {
    let f = Fixture::new();
    let path = f.0.join("words");
    fs::write(&path, b"X.*x.*x..").unwrap();
    let codec = Some(Codec::Utf8);
    let q = "x.*";
    let a = find(&path, q, codec, 0, false).unwrap();
    let b = find(&path, q, codec, a.end, false).unwrap();
    assert_eq!((a.start, b.start), (0, 3));
    assert_eq!(find(&path, q, codec, b.start, true), Some(a));
    let wrap = find(&path, q, codec, b.end, false).unwrap();
    assert!(wrap.wrapped);
    assert_eq!(wrap.start, 0);
    let reverse = find(&path, q, codec, 0, true).unwrap();
    assert!(reverse.wrapped);
    assert_eq!(reverse.start, 3);
    assert!(find(&path, "missing", codec, 1, true).is_none());
}

#[test]
fn utf16_surrogate_pair_crosses_the_boundary_once_in_both_endiannesses() {
    let f = Fixture::new();
    let path = f.0.join("utf16");
    for codec in [Codec::Utf16Le, Codec::Utf16Be] {
        let text = format!(
            "\u{feff}{}🦀Шестёрка\n",
            "a".repeat(PAGE_BYTES as usize / 2 - 2)
        );
        let bytes: Vec<_> = text
            .encode_utf16()
            .flat_map(|u| {
                if codec == Codec::Utf16Le {
                    u.to_le_bytes()
                } else {
                    u.to_be_bytes()
                }
            })
            .collect();
        fs::write(&path, &bytes).unwrap();
        let show = |offset| {
            let ViewerContent::Page(page) =
                read_content(&path, offset, Mode::Auto, None, None).unwrap()
            else {
                panic!("expected a text page")
            };
            assert_eq!(page.codec, codec);
            assert!(!page.hex && !page.lossy);
            page
        };
        let a = show(0);
        let b = show(PAGE_BYTES);
        assert!(a.lines[0].starts_with('a') && a.lines[0].ends_with('🦀'));
        assert_eq!(a.end, b.start);
        assert_eq!(b.start, PAGE_BYTES + 2);
        assert_eq!(b.lines[0], "Шестёрка");
        let hit = find(&path, "🦀шестёрка", Some(codec), 0, false).unwrap();
        assert_eq!(hit.start, PAGE_BYTES - 2);
        let marked = marked_page(&path, Some(codec), hit);
        assert_eq!(&marked.lines[0][marked.marks[0].1.clone()], "🦀Шестёрка");
    }
}

#[test]
fn legacy_search_preserves_actual_file_offsets() {
    let f = Fixture::new();
    let path = f.0.join("legacy");
    for (codec, enc) in [
        (Codec::Windows1251, encoding_rs::WINDOWS_1251),
        (Codec::Koi8R, encoding_rs::KOI8_R),
    ] {
        let (encoded, _, _) = enc.encode("Язык\tданных");
        fs::write(&path, encoded).unwrap();
        let h = find(&path, "ДАННЫХ", Some(codec), 0, false).unwrap();
        assert_eq!((h.start, h.end), (5, 11));
        let page = marked_page(&path, Some(codec), h);
        assert_eq!(&page.lines[0][page.marks[0].1.clone()], "данных");
    }
}

#[test]
fn hex_search_crosses_rows_and_pages_in_a_sparse_file_larger_than_four_gib() {
    let f = Fixture::new();
    let path = f.0.join("binary");
    let mut file = File::create(&path).unwrap();
    let pos = 5 * 1024 * 1024 * 1024 - 2_u64;
    file.seek(SeekFrom::Start(pos)).unwrap();
    file.write_all(&[0x41, 0xff, 0x00, 0x42]).unwrap();
    let hit = find(&path, "41 ff 0042", None, pos + 4, true).unwrap();
    assert_eq!((hit.start, hit.end), (pos, pos + 4));
    let page = marked_page(&path, None, hit);
    assert_eq!(page.marks.len(), 4);
    let parts = page
        .marks
        .iter()
        .map(|(i, span)| &page.lines[*i][span.clone()])
        .collect::<Vec<_>>();
    assert_eq!(parts, ["41 ff", "A.", "00 42", ".B"]);
}

#[test]
fn invalid_queries_cancellation_and_file_changes_stop_without_applying_a_hit() {
    let f = Fixture::new();
    let path = f.0.join("scan");
    fs::write(&path, b"original").unwrap();
    let mut req = Request {
        query: "ff 1".into(),
        codec: None,
        backwards: false,
        from: 0,
        expected: stamp(&path),
    };
    for query in ["ff f", "ff x0", "   ", &"ff".repeat(513)] {
        req.query = query.into();
        assert!(req.run(&path, &Cancel::default()).is_err());
    }
    req.query = "original".into();
    req.codec = Some(Codec::Utf8);
    let stopped = Cancel::default();
    stopped.stopped.store(true, Ordering::Relaxed);
    assert_eq!(
        req.run(&path, &stopped).unwrap_err().kind(),
        io::ErrorKind::Interrupted
    );
    fs::rename(&path, f.0.join("old")).unwrap();
    fs::write(&path, b"original").unwrap();
    assert!(req.run(&path, &Cancel::default()).is_err());
}

#[test]
fn tail_skips_unchanged_files_and_follows_append_truncation_and_rotation() {
    let f = Fixture::new();
    let path = f.0.join("tail.log");
    fs::write(&path, b"start").unwrap();
    let a = read_tail(&path, None, None).unwrap().unwrap();
    assert_eq!(a.lines, ["start"]);
    assert!(read_tail(&path, None, Some(a.stamp)).unwrap().is_none());
    let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
    file.write_all(b"\nnext").unwrap();
    let b = read_tail(&path, None, Some(a.stamp)).unwrap().unwrap();
    assert_eq!(b.lines, ["start", "next"]);
    fs::write(&path, b"reset").unwrap();
    let c = read_tail(&path, None, Some(b.stamp)).unwrap().unwrap();
    assert_eq!(c.lines, ["reset"]);
    fs::rename(&path, f.0.join("old.log")).unwrap();
    assert_eq!(
        read_tail(&path, None, Some(c.stamp)).err().unwrap().kind(),
        io::ErrorKind::NotFound
    );
    fs::write(&path, b"fresh").unwrap();
    let d = read_tail(&path, None, Some(c.stamp)).unwrap().unwrap();
    assert_eq!(d.lines, ["fresh"]);
    file.write_all(b"old descriptor only").unwrap();
    assert!(read_tail(&path, None, Some(d.stamp)).unwrap().is_none());
}

#[test]
fn tail_keeps_context_after_a_page_break() {
    let f = Fixture::new();
    let path = f.0.join("tail.log");
    let mut data = "x".repeat(PAGE_BYTES as usize - 6);
    data.push_str("\nline\nz");
    fs::write(&path, &data).unwrap();
    let tail = read_tail(&path, None, None).unwrap().unwrap();
    assert_eq!(tail.file_size, PAGE_BYTES + 1);
    assert_eq!(&tail.lines[1..], ["line", "z"]);
    assert!(tail.end - tail.start <= PAGE_BYTES);
}

#[test]
fn jump_accepts_large_decimal_and_hex_offsets_but_never_wraps() {
    assert_eq!(parse_offset(" 0x100000000 ", 1 << 38), Some(1 << 32));
    assert_eq!(parse_offset("123", 124), Some(123));
    for q in ["abc", "123", "-1", "0xf7", "18446744073709551616"] {
        assert_eq!(parse_offset(q, 123), None);
    }
}

#[test]
fn distant_results_and_direct_jumps_use_displayed_utf8_offsets() {
    let fixture = Fixture::new();
    let path = fixture.0.join("long");
    let prefix = "a\tД".repeat(12_000);
    let at = prefix.len();
    let text = format!("{prefix}Юникод");
    fs::write(&path, &text).unwrap();
    let codec = Some(Codec::Utf8);
    let hit = find(&path, "Юникод", codec, 0, false).unwrap();
    assert_eq!(hit.start, at as u64);
    let page = marked_page(&path, codec, hit);
    assert_eq!(page.marks[0].0, 0);
    assert_eq!(page.marks[0].1.start, 12_000 * 7);
    assert_eq!(&page.lines[0][page.marks[0].1.clone()], "Юникод");
    let ViewerContent::Page(jumped) =
        read_content(&path, at as u64 + 1, Mode::Text, None, None).unwrap()
    else {
        panic!()
    };
    assert_eq!(&jumped.lines[0][jumped.marks[0].1.clone()], "Ю");
}

#[test]
fn results_panel_highlights_full_unicode_range_and_hands_start_to_editor() {
    let f = Fixture::new();
    let path = f.0.join("result.txt");
    let mut data = b"\xef\xbb\xbf".to_vec();
    data.resize(PAGE_BYTES as usize - 6, b'x');
    data.extend_from_slice(b"\n\t");
    let start = data.len() as u64;
    let matched = "Я🦀ТЕСТ".repeat(500);
    data.extend_from_slice(matched.as_bytes());
    let end = data.len() as u64;
    data.extend_from_slice(b" suffix");
    fs::write(&path, data).unwrap();
    let hit = Hit {
        start,
        end,
        wrapped: false,
    };
    let ViewerContent::Page(page) =
        read_content(&path, start, Mode::Text, None, Some(hit)).unwrap()
    else {
        panic!()
    };
    assert_eq!(page.requested_line, 1);
    assert_eq!(page.marks.len(), 1);
    let (row, columns) = &page.marks[0];
    assert_eq!(columns.start, 4);
    assert_eq!(&page.lines[*row][columns.clone()], matched);
    assert_eq!(
        page.edit_offset(page.requested_line, 0, 20, Some(start)),
        start
    );
}

#[test]
fn stale_and_malformed_panel_ranges_are_never_clipped_into_false_matches() {
    let fixture = Fixture::new();
    let path = fixture.0.join("changed.txt");
    fs::write(&path, "a🦀bc").unwrap();
    for (start, end) in [
        (1, 4),
        (2, 5),
        (3, 2),
        (1, 8),
        (8, 9),
        (1, u64::MAX),
        (u64::MAX, 0),
    ] {
        let hit = Hit {
            start,
            end,
            wrapped: false,
        };
        assert!(read_content(&path, start, Mode::Text, None, Some(hit)).is_err());
    }
    let hit = Hit {
        start: 0,
        end: 5,
        wrapped: false,
    };
    let ViewerContent::Page(page) = read_content(&path, 0, Mode::Text, None, Some(hit)).unwrap()
    else {
        panic!()
    };
    assert_eq!(page.marks, [(0, 0..5)]);
    fs::write(&path, b"a").unwrap();
    assert!(read_content(&path, 0, Mode::Text, None, Some(hit)).is_err());
    fs::write(&path, vec![b'a'; 20_000]).unwrap();
    assert!(
        read_content(
            &path,
            0,
            Mode::Text,
            None,
            Some(Hit {
                start: 0,
                end: 20_000,
                wrapped: false
            })
        )
        .is_err()
    );
}
