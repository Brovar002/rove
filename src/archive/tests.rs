use super::*;
use std::fs;

static GO: AtomicBool = AtomicBool::new(false);

#[test]
fn deflated_zip_and_system_generated_tars_extract_identical_data() {
    let fixture = Extraction::new().unwrap();
    let file = fixture.root().join("entry.txt");
    let payload = b"archive file content\n".repeat(8192);
    fs::write(&file, &payload).unwrap();
    for (name, cmd, args) in [
        (
            "test.zip",
            "/usr/bin/zip",
            &["-q", "test.zip", "entry.txt"][..],
        ),
        (
            "test.tar.xz",
            "/usr/bin/tar",
            &["-cJf", "test.tar.xz", "entry.txt"][..],
        ),
        (
            "test.tar.bz2",
            "/usr/bin/tar",
            &["-cjf", "test.tar.bz2", "entry.txt"][..],
        ),
    ] {
        let status = std::process::Command::new(cmd)
            .current_dir(fixture.root())
            .args(args)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("COPYFILE_DISABLE", "1")
            .status()
            .unwrap();
        assert!(status.success(), "{name}");
        let archive = Archive::open(&fixture.root().join(name), &GO).unwrap();
        let output = archive.materialize(&["entry.txt".into()], &GO).unwrap();
        assert_eq!(fs::read(&output.paths[0]).unwrap(), payload);
    }
}

#[test]
fn inconsistent_zip_headers_and_excessive_expansion_fail_before_extraction() {
    let fixture = Extraction::new().unwrap();
    let path = fixture.root().join("bad.zip");
    let mut bytes = zip(&[("name", b"x")]);
    bytes[30] = 0;
    fs::write(&path, bytes).unwrap();
    assert!(Archive::open(&path, &GO).is_err());
    for size in [32 * 1024 * 1024u32, 513 * 1024 * 1024] {
        let mut bytes = zip(&[("name", b"x")]);
        let central = bytes.windows(4).position(|w| w == b"PK\x01\x02").unwrap();
        bytes[central + 24..central + 28].copy_from_slice(&size.to_le_bytes());
        fs::write(&path, bytes).unwrap();
        assert!(Archive::open(&path, &GO).is_err());
    }
}

fn tar(entries: &[(&str, u8, &[u8])]) -> Vec<u8> {
    let mut result = Vec::new();
    for (name, kind, content) in entries {
        let mut header = [0u8; 512];
        header[..name.len()].copy_from_slice(name.as_bytes());
        header[100..108].copy_from_slice(b"0000644\0");
        header[108..116].copy_from_slice(b"0000000\0");
        header[116..124].copy_from_slice(b"0000000\0");
        header[124..136].copy_from_slice(format!("{:011o}\0", content.len()).as_bytes());
        header[136..148].copy_from_slice(b"15000000000\0");
        header[148..156].fill(b' ');
        header[156] = *kind;
        if matches!(kind, b'1' | b'2') {
            header[157..166].copy_from_slice(b"../escape");
        }
        header[257..265].copy_from_slice(b"ustar\x0000");
        let checksum = header.iter().map(|n| *n as usize).sum::<usize>();
        header[148..156].copy_from_slice(format!("{checksum:06o}\0 ").as_bytes());
        result.extend_from_slice(&header);
        result.extend_from_slice(content);
        result.resize(result.len().next_multiple_of(512), 0);
    }
    result.resize(result.len() + 1024, 0);
    result
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut n = u32::MAX;
    for &byte in bytes {
        n ^= byte as u32;
        for _ in 0..8 {
            n = if n & 1 == 1 {
                (n >> 1) ^ 0xedb88320
            } else {
                n >> 1
            };
        }
    }
    !n
}

pub(super) fn zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    stored_zip(entries, true)
}

fn stored_zip(entries: &[(&str, &[u8])], utf8: bool) -> Vec<u8> {
    let mut result = Vec::new();
    let mut central = Vec::new();
    for (name, content) in entries {
        let mut record = vec![0; 30];
        record[..4].copy_from_slice(b"PK\x03\x04");
        record[4] = 20;
        record[7] = if utf8 { 8 } else { 0 };
        record[14..18].copy_from_slice(&crc32(content).to_le_bytes());
        record[18..22].copy_from_slice(&(content.len() as u32).to_le_bytes());
        record[22..26].copy_from_slice(&(content.len() as u32).to_le_bytes());
        record[26..28].copy_from_slice(&(name.len() as u16).to_le_bytes());
        central.extend_from_slice(b"PK\x01\x02\x14\x03");
        central.extend_from_slice(&record[4..]);
        central.extend_from_slice(&[0; 10]);
        central.extend_from_slice(&(result.len() as u32).to_le_bytes());
        central.extend_from_slice(name.as_bytes());
        result.append(&mut record);
        result.extend_from_slice(name.as_bytes());
        result.extend_from_slice(content);
    }
    let offset = result.len() as u32;
    result.extend_from_slice(&central);
    result.extend_from_slice(b"PK\x05\x06\0\0\0\0");
    for _ in 0..2 {
        result.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    }
    result.extend_from_slice(&(central.len() as u32).to_le_bytes());
    result.extend_from_slice(&offset.to_le_bytes());
    result.extend_from_slice(b"\0\0");
    result
}

#[test]
fn zip_indexes_synthetic_directories_and_only_extracts_selected_bytes() {
    let fixture = Extraction::new().unwrap();
    let src = fixture.root().join("Фото.ZIP");
    fs::write(
        &src,
        zip(&[
            ("a/sub/данные.txt", b"hello"),
            ("a/.hidden", b"h"),
            ("other", b"world"),
        ]),
    )
    .unwrap();
    let archive = Archive::open(&src, &GO).unwrap();
    assert_eq!(archive.path(), src);
    assert_eq!(archive.entries(Path::new("a"), false).len(), 1);
    assert_eq!(archive.entries(Path::new("a"), true).len(), 2);
    let mut progress = Vec::new();
    let extraction = archive
        .materialize_with_progress(&["a/sub".into()], &GO, |n, total| progress.push((n, total)))
        .unwrap();
    assert_eq!(progress.first(), Some(&(0, 5)));
    assert_eq!(progress.last(), Some(&(5, 5)));
    let root = extraction.root().to_path_buf();
    assert_eq!(extraction.paths, [root.join("sub")]);
    assert_eq!(fs::read(root.join("sub/данные.txt")).unwrap(), b"hello");
    assert!(!root.join("other").exists());
    drop(extraction);
    assert!(!root.exists());
    let preview = archive
        .materialize(&["a/sub/данные.txt".into()], &GO)
        .unwrap();
    assert!(preview.paths[0].is_absolute());
    assert_eq!(preview.paths[0].file_name().unwrap(), "данные.txt");
    assert_eq!(fs::read(&preview.paths[0]).unwrap(), b"hello");
}

#[test]
fn tar_and_compressed_tar_accept_relative_root_and_late_directory_headers() {
    let fixture = Extraction::new().unwrap();
    let src = fixture.root().join("test.tar");
    fs::write(
        &src,
        tar(&[
            ("./", b'5', b""),
            ("./docs/one.txt", b'0', b"1"),
            ("./docs/", b'5', b""),
            ("./empty/", b'5', b""),
        ]),
    )
    .unwrap();
    let gz = fixture.root().join("test.tgz");
    let output = std::process::Command::new("/usr/bin/gzip")
        .args(["-c"])
        .arg(&src)
        .output()
        .unwrap();
    assert!(output.status.success());
    fs::write(&gz, output.stdout).unwrap();
    for path in [src, gz] {
        let archive = Archive::open(&path, &GO).unwrap();
        let extraction = archive
            .materialize(&["docs/one.txt".into(), "empty".into()], &GO)
            .unwrap();
        assert_eq!(fs::read(&extraction.paths[0]).unwrap(), b"1");
        assert!(extraction.paths[1].is_dir());
    }
}

#[test]
fn unsafe_headers_and_colliding_names_abort_the_whole_listing() {
    let fixture = Extraction::new().unwrap();
    let path = fixture.root().join("bad.tar");
    for (name, kind) in [
        ("../x", b'0'),
        ("a/../x", b'0'),
        ("/tmp/x", b'0'),
        ("C:/x", b'0'),
        ("x", b'1'),
        ("x", b'2'),
        ("x", b'3'),
        ("x", b'6'),
    ] {
        fs::write(&path, tar(&[("safe.txt", b'0', b"x"), (name, kind, b"")])).unwrap();
        assert!(Archive::open(&path, &GO).is_err(), "{name}, {kind}");
    }
    let path = fixture.root().join("bad.zip");
    for names in [
        ["A/X", "a/y"],
        ["x", "x/y"],
        ["x/y", "x"],
        ["A", "A"],
        ["a", "a\0b"],
        ["é", "e\u{301}"],
        ["safe", "..\\escape"],
    ] {
        fs::write(&path, zip(&[(names[0], b"x"), (names[1], b"y")])).unwrap();
        assert!(Archive::open(&path, &GO).is_err(), "{names:?}");
    }
}

#[test]
fn stale_replaced_archive_and_cancelled_extraction_never_publish() {
    let fixture = Extraction::new().unwrap();
    let src = fixture.root().join("s.tar");
    fs::write(&src, tar(&[("data", b'0', &vec![5; BLOCK * 2])])).unwrap();
    let cancel = AtomicBool::new(true);
    assert_eq!(
        Archive::open(&src, &cancel).unwrap_err().kind(),
        io::ErrorKind::Interrupted
    );
    cancel.store(false, Ordering::Relaxed);
    let archive = Archive::open(&src, &cancel).unwrap();
    let result = archive.materialize_with_progress(&["data".into()], &cancel, |bytes, _| {
        if bytes > 0 {
            cancel.store(true, Ordering::Relaxed)
        }
    });
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
    fs::rename(&src, fixture.root().join("renamed")).unwrap();
    fs::write(&src, tar(&[("data", b'0', b"changed")])).unwrap();
    assert!(archive.materialize(&["data".into()], &GO).is_err());
}

#[test]
fn corrupt_payload_cannot_escape_or_publish_and_cleanup_checks_ownership() {
    let fixture = Extraction::new().unwrap();
    let src = fixture.root().join("bad-crc.zip");
    let mut bytes = zip(&[("file", b"payload")]);
    bytes[34] ^= 1;
    fs::write(&src, bytes).unwrap();
    let archive = Archive::open(&src, &GO).unwrap();
    assert!(archive.materialize(&["file".into()], &GO).is_err());
    let temp = Extraction::new().unwrap();
    let path = temp.root().to_owned();
    fs::rename(&path, fixture.root().join("original")).unwrap();
    std::os::unix::fs::symlink(fixture.root(), &path).unwrap();
    drop(temp);
    assert!(path.is_symlink());
    assert!(src.exists());
    fs::remove_file(path).unwrap();
}

impl Archive {
    pub(crate) fn zip_fixture(path: &Path, entries: &[(&str, &[u8])]) -> Self {
        // Info-ZIP can store UTF-8 bytes without setting bit 11. macOS
        // decomposes the same name once the editor adds that flag.
        fs::write(path, stored_zip(entries, false)).unwrap();
        Self::open(path, &GO).unwrap()
    }
}

#[test]
fn large_zip_reads_the_last_member_and_refuses_a_truncated_directory() {
    let temp = Extraction::new().unwrap();
    let path = temp.root().join("many.zip");
    let names: Vec<_> = (0..4096).map(|i| format!("dir/{i:05}.txt")).collect();
    let entries: Vec<_> = names
        .iter()
        .map(|name| (name.as_str(), name.as_bytes()))
        .collect();
    let archive = Archive::zip_fixture(&path, &entries);
    assert_eq!(
        archive.entries(Path::new("dir"), false).len(),
        entries.len()
    );
    let last = names.last().unwrap();
    let out = archive.materialize(&[last.into()], &GO).unwrap();
    assert_eq!(fs::read(&out.paths[0]).unwrap(), last.as_bytes());
    let length = fs::metadata(&path).unwrap().len();
    fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(length - 1)
        .unwrap();
    assert!(Archive::open(&path, &GO).is_err());
    assert!(archive.materialize(&[last.into()], &GO).is_err());
}

#[test]
fn invalid_offsets_and_split_archives_are_rejected_before_publication() {
    let temp = Extraction::new().unwrap();
    let path = temp.root().join("broken.zip");
    let valid = zip(&[("a", b"first"), ("b", b"second")]);
    let central = valid.windows(4).position(|w| w == b"PK\x01\x02").unwrap();
    let end = valid.len() - 22;
    for (at, value) in [
        (central + 42, u32::MAX),
        (central + 20, u32::MAX),
        (end + 4, 1),
        (end + 12, u32::MAX),
        (end + 16, u32::MAX),
    ] {
        let mut bytes = valid.clone();
        bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
        fs::write(&path, &bytes).unwrap();
        assert!(Archive::open(&path, &GO).is_err(), "offset {at}");
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }
}
