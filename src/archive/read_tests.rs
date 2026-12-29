//! Public archive API checks. Every fixture is generated locally. No user
//! credentials or external downloads are needed by these tests.
use super::{Archive, Extraction, Password, needs_password, tests::zip};
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, atomic::AtomicBool};

static GO: AtomicBool = AtomicBool::new(false);

fn contents_twice(archive: &Archive, member: &str, bytes: &[u8]) {
    assert!(archive.matches_member(Path::new(member), Some(bytes.len() as u64)));
    let first = archive.materialize(&[member.into()], &GO).unwrap();
    let second = archive.materialize(&[member.into()], &GO).unwrap();
    let a = first.root().to_path_buf();
    let b = second.root().to_path_buf();
    assert_ne!(a, b);
    assert_eq!(fs::read(&first.paths[0]).unwrap(), bytes);
    drop(first);
    assert!(!a.exists());
    assert_eq!(fs::read(&second.paths[0]).unwrap(), bytes);
    drop(second);
    assert!(!b.exists());
}

#[test]
fn ordinary_7z_browses_and_extracts_using_the_system_archive_library() {
    let scratch = Extraction::new().unwrap();
    let root = scratch.root();
    fs::create_dir(root.join("docs")).unwrap();
    let body = b"7z fixture\n".repeat(100);
    fs::write(root.join("docs/example.txt"), &body).unwrap();
    fs::write(root.join("docs/unused.txt"), b"second").unwrap();
    let tar = if cfg!(target_os = "macos") {
        "/usr/bin/tar"
    } else {
        "/usr/bin/bsdtar"
    };
    let status = Command::new(tar)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("COPYFILE_DISABLE", "1")
        .current_dir(root)
        .args(["-c", "--format", "7zip", "-f", "sample.7z", "docs"])
        .status()
        .unwrap();
    assert!(status.success());
    let archive = Archive::open(&root.join("sample.7z"), &GO).unwrap();
    assert!(!archive.writable());
    assert_eq!(archive.entries(Path::new("docs"), true).len(), 2);
    contents_twice(&archive, "docs/example.txt", &body);
    assert!(
        archive
            .materialize(&["docs".into()], &AtomicBool::new(true))
            .is_err()
    );
}

fn rar_block(output: &mut Vec<u8>, kind: u8, flags: u16, body: &[u8]) {
    let mut block = vec![kind];
    block.extend(flags.to_le_bytes());
    block.extend(((body.len() + 7) as u16).to_le_bytes());
    block.extend(body);
    output.extend((crc32fast::hash(&block) as u16).to_le_bytes());
    output.extend(block);
}

// Minimal stored RAR4, made from scratch so CI can run without a RAR encoder.
fn rar(name: &str, payload: &[u8]) -> Vec<u8> {
    let mut bytes = b"Rar!\x1a\x07\0".to_vec();
    rar_block(&mut bytes, 0x73, 0, &[0; 6]);
    let mut file = Vec::new();
    file.extend((payload.len() as u32).to_le_bytes());
    file.extend((payload.len() as u32).to_le_bytes());
    file.push(3); // Unix
    file.extend(crc32fast::hash(payload).to_le_bytes());
    file.extend(0x4a210000_u32.to_le_bytes()); // DOS date
    file.extend([20, 0x30]); // extraction version and store method
    file.extend((name.len() as u16).to_le_bytes());
    file.extend(0o100644_u32.to_le_bytes());
    file.extend_from_slice(name.as_bytes());
    rar_block(&mut bytes, 0x74, 0x8000, &file);
    bytes.extend_from_slice(payload);
    rar_block(&mut bytes, 0x7b, 0, &[]);
    bytes
}

#[test]
fn ordinary_rar_synthesizes_missing_parents_and_refuses_traversal() {
    let scratch = Extraction::new().unwrap();
    let path = scratch.root().join("example.RAR");
    let payload = b"Hello from Rove!\n";
    fs::write(&path, rar("docs/notes.txt", payload)).unwrap();
    let archive = Archive::open(&path, &GO).unwrap();
    assert!(!archive.writable());
    assert!(archive.has_directory(Path::new("docs")));
    contents_twice(&archive, "docs/notes.txt", payload);
    fs::write(&path, rar("../outside", payload)).unwrap();
    assert!(Archive::open(&path, &GO).is_err());
    assert!(
        archive
            .materialize(&["docs/notes.txt".into()], &GO)
            .is_err()
    );
}

// A synthetic ZipCrypto entry generated once with 7-Zip, storing "sample\n".
// Its fixed bytes avoid a terminal password prompt and any password in argv.
fn protected() -> Vec<u8> {
    const FIXTURE: &str = concat!(
        "504b030414000100000000b09f27ef9e4b30130000000700000008000000",
        "64656d6f2e74787460721ccc729a6860e35d08ed8b038903e5a6cb504b01",
        "023f0314000100000000b09f27ef9e4b3013000000070000000800240000",
        "00000000002080a4810000000064656d6f2e7478740a0020000000000001",
        "0018000070e461da53bf0100000000000000000000000000000000504b05",
        "0600000000010001005a000000390000000000",
    );
    (0..FIXTURE.len())
        .step_by(2)
        .map(|p| u8::from_str_radix(&FIXTURE[p..p + 2], 16).unwrap())
        .collect()
}
fn key(sample: &str) -> Arc<Password> {
    Arc::new(Password::new(sample.as_bytes().to_vec()).unwrap())
}

#[test]
fn zip_requires_the_correct_password_and_retains_it_only_for_the_open_view() {
    let scratch = Extraction::new().unwrap();
    let path = scratch.root().join("input.zip");
    fs::write(&path, protected()).unwrap();
    assert!(needs_password(&Archive::open(&path, &GO).unwrap_err()));
    let err = Archive::read(&path, Some(key("invalid-key")), None, &GO).unwrap_err();
    assert!(needs_password(&err), "{err}");
    assert!(!err.to_string().contains("invalid-key"));
    let pass = key("sample-key");
    let weak = Arc::downgrade(&pass);
    let archive = Archive::read(&path, Some(pass), None, &GO).unwrap();
    assert!(!format!("{archive:?}").contains("sample-key"));
    assert!(!archive.writable());
    let refreshed = archive.refreshed(None, &GO).unwrap();
    drop(archive);
    assert!(weak.upgrade().is_some());
    contents_twice(&refreshed, "demo.txt", b"sample\n");
    drop(refreshed);
    assert!(weak.upgrade().is_none());
    assert!(needs_password(&Archive::open(&path, &GO).unwrap_err()));
}

#[test]
fn nested_archive_retains_a_private_source_until_the_last_view_closes() {
    let scratch = Extraction::new().unwrap();
    let path = scratch.root().join("outer.zip");
    let plain = zip(&[("notes.txt", b"hello")]);
    let outer = zip(&[
        ("docs/inner.zip", &plain),
        ("protected.zip", &protected()),
        ("not.zip", b"invalid"),
    ]);
    fs::write(&path, &outer).unwrap();
    let archive = Archive::open(&path, &GO).unwrap();
    assert!(archive.writable());
    assert!(archive.nested(Path::new("not.zip"), None, &GO).is_err());
    assert!(needs_password(
        &archive
            .nested(Path::new("protected.zip"), None, &GO)
            .unwrap_err()
    ));
    let locked = archive
        .nested(Path::new("protected.zip"), Some(key("sample-key")), &GO)
        .unwrap();
    let locked_path = locked.path().to_path_buf();
    contents_twice(&locked, "demo.txt", b"sample\n");
    drop(locked);
    assert!(!locked_path.parent().unwrap().exists());
    let nested = archive
        .nested(Path::new("docs/inner.zip"), None, &GO)
        .unwrap();
    assert!(!nested.writable());
    assert_eq!(nested.outer_path(), path);
    let sibling = archive
        .nested(Path::new("docs/inner.zip"), None, &GO)
        .unwrap();
    assert_ne!(sibling.path(), nested.path());
    assert_eq!(sibling.address(), nested.address());
    assert_eq!(
        nested.address().display().to_string(),
        format!("{}!/docs/inner.zip", path.display())
    );
    let extracted = nested.path().to_path_buf();
    assert_eq!(fs::read(&extracted).unwrap(), plain);
    let clone = nested.clone();
    let refreshed = nested.refreshed(None, &GO).unwrap();
    assert_eq!(refreshed.address(), nested.address());
    drop(nested);
    drop(clone);
    drop(archive);
    assert!(extracted.exists());
    contents_twice(&refreshed, "notes.txt", b"hello");
    drop(refreshed);
    assert!(!extracted.parent().unwrap().exists());
    assert_eq!(fs::read(path).unwrap(), outer);
}
