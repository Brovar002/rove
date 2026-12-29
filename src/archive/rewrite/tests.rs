use super::*;
use crate::archive::{Extraction, Format};
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
static GO: AtomicBool = AtomicBool::new(false);

fn empty(root: &Path) -> Archive {
    let path = root.join("empty.zip");
    let mut bytes = vec![0; 22];
    bytes[..4].copy_from_slice(b"PK\x05\x06");
    fs::write(&path, bytes).unwrap();
    Archive::open(&path, &GO).unwrap()
}
fn update(input: &Archive, change: Change, name: &str) -> Archive {
    let path = input.path().with_file_name(name);
    build(input, &change, &path, &GO).unwrap_or_else(|e| panic!("building {name}: {e}"));
    Archive::open(&path, &GO).unwrap()
}
fn bytes(archive: &Archive, name: &str) -> Vec<u8> {
    let out = archive
        .materialize(&[reader_key(Path::new(name))], &GO)
        .unwrap();
    fs::read(&out.paths[0]).unwrap()
}

#[test]
fn mkdir_add_edit_rename_move_delete_round_trip() {
    let f = Extraction::new().unwrap();
    let root = f.root();
    let first = empty(root);
    let docs = update(&first, Change::Mkdir("docs".into()), "one.zip");
    let source = root.join("input");
    fs::create_dir_all(source.join("sub")).unwrap();
    fs::write(source.join("sub/файл.txt"), b"before").unwrap();
    fs::write(source.join(".empty"), b"").unwrap();
    let bin = root.join("run.sh");
    fs::write(&bin, b"echo zip").unwrap();
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o750)).unwrap();
    let paths = vec![source.clone(), bin];
    let added = update(
        &docs,
        Change::Add {
            directory: "docs".into(),
            sources: paths.clone(),
        },
        "two.zip",
    );
    verify_added(&added, Path::new("docs"), &paths, &GO).unwrap();
    assert!(added.index.members[Path::new("docs/run.sh")].executable);
    assert_eq!(bytes(&added, "docs/input/.empty"), b"");
    let path = reader_key(Path::new("docs/input/sub/файл.txt"));
    let edited = update(
        &added,
        Change::Edit {
            path: path.to_owned(),
            bytes: b"after".to_vec(),
        },
        "three.zip",
    );
    assert_eq!(bytes(&edited, path.to_str().unwrap()), b"after");
    assert_eq!(bytes(&added, path.to_str().unwrap()), b"before");
    assert!(verify_added(&edited, Path::new("docs"), &paths, &GO).is_err());
    let renamed = update(
        &edited,
        Change::Rename {
            from: "docs/input".into(),
            to: "docs/Folder".into(),
        },
        "four.zip",
    );
    let moved = update(
        &renamed,
        Change::Move {
            paths: vec!["docs/Folder".into(), "docs/run.sh".into()],
            directory: PathBuf::new(),
        },
        "five.zip",
    );
    assert_eq!(bytes(&moved, "Folder/sub/файл.txt"), b"after");
    assert!(moved.index.members[Path::new("run.sh")].executable);
    assert_eq!(moved.entries(Path::new("docs"), true).len(), 0);
    let deleted = update(
        &moved,
        Change::Remove(vec!["Folder".into(), "run.sh".into(), "docs".into()]),
        "six.zip",
    );
    assert!(deleted.index.members.is_empty());
    assert_eq!(fs::read(source.join("sub/файл.txt")).unwrap(), b"before");
    assert!(first.index.members.is_empty());
}

// The system writer emits local data descriptors, metadata extras and ./
// prefixes. Exercise the exact archive command used by the creation UI.
#[test]
fn revises_archives_created_by_rove_and_keeps_raw_records_and_comments() {
    let f = Extraction::new().unwrap();
    let dir = f.root();
    fs::create_dir(dir.join("src")).unwrap();
    fs::write(dir.join("src/main.rs"), b"before").unwrap();
    fs::write(dir.join("README.md"), b"unchanged").unwrap();
    let list = dir.join("files");
    fs::write(&list, b"./README.md\0./src/main.rs\0").unwrap();
    let archive = dir.join("before.zip");
    let status = crate::platform::archive::pack_command(Format::Zip, dir, &archive, &list)
        .status()
        .unwrap();
    assert!(status.success());
    let mut raw = fs::read(&archive).unwrap();
    let length = raw.len();
    let comment = b"archive notes";
    raw[length - 2..].copy_from_slice(&(comment.len() as u16).to_le_bytes());
    raw.extend_from_slice(comment);
    fs::write(&archive, &raw).unwrap();
    let first = Archive::open(&archive, &GO).unwrap();
    let revised = update(
        &first,
        Change::Edit {
            path: "src/main.rs".into(),
            bytes: vec![0xa7; BLOCK * 4 + 7],
        },
        "after.zip",
    );
    let last = fs::read(revised.path()).unwrap();
    assert_eq!(fs::read(first.path()).unwrap(), raw);
    assert!(last.ends_with(comment));
    let end = raw
        .windows(4)
        .enumerate()
        .skip(1)
        .find(|(_, s)| *s == b"PK\x03\x04")
        .unwrap()
        .0;
    assert_eq!(raw[..end], last[..end]);
    assert_eq!(bytes(&revised, "README.md"), b"unchanged");
    assert_eq!(bytes(&revised, "src/main.rs"), vec![0xa7; BLOCK * 4 + 7]);
    let renamed = update(
        &revised,
        Change::Rename {
            from: "README.md".into(),
            to: "данные.md".into(),
        },
        "renamed.zip",
    );
    assert_eq!(bytes(&renamed, "данные.md"), b"unchanged");
    let removed = update(
        &renamed,
        Change::Remove(vec!["src/main.rs".into()]),
        "removed.zip",
    );
    assert!(removed.matches_member(Path::new("src"), None));
    assert!(removed.entries(Path::new("src"), true).is_empty());
}

fn add(path: PathBuf) -> Change {
    Change::Add {
        directory: PathBuf::new(),
        sources: vec![path],
    }
}
fn reject(old: &Archive, change: Change) {
    let out = old.path().with_file_name("rejected.zip");
    let original = fs::read(old.path()).unwrap();
    assert!(build(old, &change, &out, &GO).is_err(), "{change:?}");
    assert!(!out.exists());
    assert_eq!(fs::read(old.path()).unwrap(), original);
}

#[test]
fn an_import_must_not_include_another_operations_private_backup() {
    let f = Extraction::new().unwrap();
    let archive = empty(f.root());
    let source = f.root().join("tree");
    let backup = source.join(".rove-zip-1234567890abcdef1234567890abcdef");
    fs::create_dir_all(&backup).unwrap();
    fs::write(backup.join("version.zip"), "private").unwrap();
    reject(&archive, add(source));
}

#[test]
fn malformed_paths_duplicates_and_moves_into_descendants_are_rejected() {
    let f = Extraction::new().unwrap();
    let archive = empty(f.root());
    let dir = f.root().join("tree");
    fs::create_dir_all(dir.join("sub")).unwrap();
    fs::write(dir.join("sub/a.txt"), b"a").unwrap();
    let old = update(&archive, add(dir.clone()), "tree.zip");
    for name in [
        "",
        "../out",
        "tree/../out",
        "/tmp/x",
        "tree/.",
        ".",
        "tree/sub/a.txt",
        "TREE/sub",
        "tree//b",
        "file:stream",
        "./tree",
        "tree/code\\file",
        "a\nb",
        "absent/missing",
    ] {
        reject(&old, Change::Mkdir(name.into()));
    }
    reject(&old, Change::Remove(Vec::new()));
    reject(&old, Change::Remove(vec!["tree".into(), "tree/sub".into()]));
    reject(
        &old,
        Change::Edit {
            path: "tree".into(),
            bytes: vec![],
        },
    );
    reject(
        &old,
        Change::Move {
            paths: vec!["tree".into()],
            directory: "tree/sub".into(),
        },
    );
    reject(
        &old,
        Change::Rename {
            from: "tree".into(),
            to: "tree/sub/loop".into(),
        },
    );
    reject(&old, add(dir));
}

#[test]
fn links_oversized_and_self_inputs_never_reach_the_archive() {
    let f = Extraction::new().unwrap();
    let base = f.root();
    let old = empty(base);
    let src = base.join("src");
    fs::create_dir(&src).unwrap();
    symlink("missing", src.join("alias")).unwrap();
    reject(&old, add(src.clone()));
    reject(&old, add(src.join("alias")));
    fs::remove_file(src.join("alias")).unwrap();
    fs::hard_link(old.path(), src.join("same")).unwrap();
    // Taking a hard link changes the stamp. Reopen so the identity check is exercised.
    let old = Archive::open(old.path(), &GO).unwrap();
    reject(&old, add(src.clone()));
    reject(&old, add(old.path().to_owned()));
    reject(&old, add(base.to_owned()));
    let huge = base.join("huge");
    File::create_new(&huge)
        .unwrap()
        .set_len(super::super::MAX_FILE + 1)
        .unwrap();
    reject(&old, add(huge));
}

#[test]
fn existing_or_redirected_stages_are_never_replaced() {
    let f = Extraction::new().unwrap();
    let old = empty(f.root());
    let sentinel = f.root().join("saved");
    fs::write(&sentinel, b"keep").unwrap();
    let alias = f.root().join("alias");
    symlink(&sentinel, &alias).unwrap();
    let change = Change::Mkdir("src".into());
    for path in [&sentinel, &alias, old.path()] {
        assert!(build(&old, &change, path, &GO).is_err());
    }
    assert!(alias.is_symlink());
    assert_eq!(fs::read(&sentinel).unwrap(), b"keep");
    let scratch = f.root().join("stage");
    assert_eq!(
        build(&old, &change, &scratch, &AtomicBool::new(true))
            .unwrap_err()
            .kind(),
        io::ErrorKind::Interrupted
    );
    assert!(!scratch.exists());
    build(&old, &change, &scratch, &GO).unwrap();
    assert_eq!(fs::metadata(&scratch).unwrap().mode() & 0o077, 0);
    fs::rename(old.path(), f.root().join("replaced")).unwrap();
    fs::rename(&scratch, old.path()).unwrap();
    reject(&old, change);
}

#[test]
fn source_tree_rechecks_data_and_membership_before_move() {
    let f = Extraction::new().unwrap();
    let old = empty(f.root());
    let src = f.root().join("docs");
    fs::create_dir(&src).unwrap();
    fs::write(src.join("text"), b"one").unwrap();
    let new = update(&old, add(src.clone()), "new.zip");
    let compare = || verify_added(&new, Path::new(""), std::slice::from_ref(&src), &GO);
    compare().unwrap();
    fs::write(src.join("text"), b"two").unwrap();
    assert!(compare().is_err());
    fs::write(src.join("text"), b"one").unwrap();
    fs::write(src.join("later"), b"").unwrap();
    assert!(compare().is_err());
    fs::remove_file(src.join("later")).unwrap();
    fs::remove_file(src.join("text")).unwrap();
    assert!(compare().is_err());
    assert_eq!(bytes(&new, "docs/text"), b"one");
}

#[test]
fn replacing_a_subdirectory_during_staging_stops_the_operation() {
    let f = Extraction::new().unwrap();
    let old = empty(f.root());
    let src = f.root().join("in");
    let moved = f.root().join("moved");
    fs::create_dir_all(src.join("child")).unwrap();
    fs::write(src.join("child/x"), b"file").unwrap();
    let selection = Sources::collect(
        &old,
        Path::new(""),
        std::slice::from_ref(&src),
        &GO,
        &mut Builder::default(),
    )
    .unwrap();
    fs::rename(src.join("child"), &moved).unwrap();
    symlink(&moved, src.join("child")).unwrap();
    assert!(selection.open(Path::new("in/child/x")).is_err());
    assert!(selection.recheck(&GO).is_err());
    assert_eq!(fs::read(moved.join("x")).unwrap(), b"file");
}

#[test]
fn a_bad_retained_payload_aborts_and_removes_only_the_new_copy() {
    let f = Extraction::new().unwrap();
    let root = f.root();
    let path = root.join("bad.zip");
    fs::write(root.join("note"), b"this must not change").unwrap();
    assert!(
        std::process::Command::new("/usr/bin/zip")
            .env_clear()
            .current_dir(root)
            .args(["-q0", "bad.zip", "note"])
            .status()
            .unwrap()
            .success()
    );
    let mut data = fs::read(&path).unwrap();
    let position = data.windows(9).position(|w| w == b"this must").unwrap();
    data[position] ^= 42;
    fs::write(&path, data).unwrap();
    let old = Archive::open(&path, &GO).unwrap();
    reject(&old, Change::Mkdir("added".into()));
}

#[test]
fn generated_payload_survives_an_independent_zip_reader() {
    let f = Extraction::new().unwrap();
    let old = empty(f.root());
    let source = f.root().join("file.bin");
    let data: Vec<_> = (0..524_301).map(|i| (i % 251) as u8).collect();
    fs::write(&source, &data).unwrap();
    let new = update(&old, add(source), "writable.zip");
    let out = std::process::Command::new("/usr/bin/unzip")
        .env_clear()
        .arg("-p")
        .arg(new.path())
        .arg("file.bin")
        .current_dir(f.root())
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(out.stdout, data);
}

#[test]
fn writers_reject_unsupported_flags_and_unsafe_layouts() {
    let f = Extraction::new().unwrap();
    let old = empty(f.root());
    let src = f.root().join("file");
    fs::write(&src, b"content").unwrap();
    let new = update(&old, add(src), "archive.zip");
    let raw = fs::read(new.path()).unwrap();
    let central = raw.windows(4).position(|w| w == b"PK\x01\x02").unwrap();
    let check = f.root().join("modified.zip");
    for (offset, mask) in [
        (6, 1),
        (central + 8, 1),
        (central + 10, 1),
        (central + 42, 1),
        (central + 34, 1),
    ] {
        let mut copy = raw.clone();
        copy[offset] ^= mask;
        fs::write(&check, copy).unwrap();
        assert!(Catalog::read(&File::open(&check).unwrap(), &new, &GO).is_err());
    }
}

#[test]
fn an_import_cannot_process_the_same_selected_subtree_twice() {
    let f = Extraction::new().unwrap();
    let old = empty(f.root());
    let dir = f.root().join("folder");
    fs::create_dir(&dir).unwrap();
    let child = dir.join("child");
    fs::write(&child, b"original").unwrap();
    reject(
        &old,
        Change::Add {
            directory: PathBuf::new(),
            sources: vec![child.clone(), dir.clone()],
        },
    );
    reject(
        &old,
        Change::Add {
            directory: PathBuf::new(),
            sources: vec![dir.clone(), child.clone()],
        },
    );
    reject(&old, add(dir.join("../folder/child")));
    assert_eq!(fs::read(child).unwrap(), b"original");
}

#[test]
fn cancellation_during_compression_stops_before_the_next_input_block() {
    use std::io::{Read, Seek, SeekFrom};
    use std::sync::atomic::Ordering;
    struct Once<'a>(&'a AtomicBool, Cursor<Vec<u8>>);
    impl Read for Once<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.0.store(true, Ordering::Release);
            self.1.read(buf)
        }
    }
    impl Seek for Once<'_> {
        fn seek(&mut self, seek: SeekFrom) -> io::Result<u64> {
            self.1.seek(seek)
        }
    }
    let f = Extraction::new().unwrap();
    let cancel = AtomicBool::new(false);
    let mut output = File::create_new(f.root().join("stage")).unwrap();
    let mut writer = Writer::new(&mut output, &cancel);
    let mut input = Once(&cancel, Cursor::new(vec![b'X'; BLOCK * 4]));
    let info = Info {
        path: Path::new("x"),
        directory: false,
        permissions: 0o600,
        modified: SystemTime::now(),
        comment: &[],
    };
    let error = writer
        .generate(info, &mut input, (BLOCK * 4) as u64)
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Interrupted);
    assert_eq!(input.1.position(), BLOCK as u64);
}
