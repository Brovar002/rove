//! Backend contracts. Keep these shared when another filesystem backend lands.
use super::*;
use std::fs;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt, symlink};
use std::path::PathBuf;

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("rove-platform-{:032x}", temporary_nonce()));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn exclusive_publish_never_replaces_files_or_broken_links() {
    let dir = Fixture::new();
    let source = dir.0.join("incoming");
    let target = dir.0.join("occupied");
    fs::write(&source, b"new").unwrap();
    fs::write(&target, b"previous").unwrap();
    assert_eq!(
        rename_exclusive(&source, &target).unwrap_err().kind(),
        io::ErrorKind::AlreadyExists
    );
    assert_eq!(fs::read(&target).unwrap(), b"previous");
    let link = dir.0.join("broken");
    symlink("missing", &link).unwrap();
    assert_eq!(
        rename_exclusive(&source, &link).unwrap_err().kind(),
        io::ErrorKind::AlreadyExists
    );
    assert_eq!(fs::read_link(link).unwrap(), Path::new("missing"));
    assert_eq!(fs::read(&source).unwrap(), b"new");
}

#[test]
fn publication_stays_relative_to_pinned_folders_when_names_are_reused() {
    let dir = Fixture::new();
    let original = dir.0.join("destination");
    let moved = dir.0.join("moved");
    fs::create_dir(&original).unwrap();
    let from = File::open(&dir.0).unwrap();
    let to = File::open(&original).unwrap();
    fs::rename(&original, &moved).unwrap();
    fs::create_dir(&original).unwrap();
    fs::write(dir.0.join("incoming"), b"new").unwrap();
    fs::write(moved.join("item"), b"old").unwrap();
    assert_eq!(
        rename_at(&from, c"incoming", &to, c"item", Rename::Exclusive)
            .unwrap_err()
            .kind(),
        io::ErrorKind::AlreadyExists
    );
    rename_at(&from, c"incoming", &to, c"item", Rename::Exchange).unwrap();
    assert_eq!(fs::read(dir.0.join("incoming")).unwrap(), b"old");
    assert_eq!(fs::read(moved.join("item")).unwrap(), b"new");
    assert!(!original.join("item").exists());
    for name in [c"..", c".", c"", c"../other", c"/absolute", c"nested/name"] {
        assert_eq!(
            rename_at(&from, c"incoming", &to, name, Rename::Exclusive)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(
            rename_at(&from, name, &to, c"output", Rename::Exchange)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
    }
    assert!(exchange(&moved.join("item"), &moved.join("missing")).is_err());
    assert_eq!(fs::read(moved.join("item")).unwrap(), b"new");
}

#[test]
fn repeated_scans_are_independent_even_when_a_visitor_stops_early() {
    let dir = Fixture::new();
    let handle = File::open(&dir.0).unwrap();
    for file in ["one", ".hidden", "three"] {
        fs::write(dir.0.join(file), b"").unwrap();
    }
    let error = for_each_name(&handle, |_| Err(io::ErrorKind::Interrupted.into())).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Interrupted);
    for _ in 0..2 {
        let mut names = Vec::new();
        for_each_name(&handle, |name| {
            names.push(name.to_owned());
            Ok(())
        })
        .unwrap();
        names.sort();
        assert_eq!(names, [".hidden", "one", "three"]);
    }
}

#[test]
fn copying_attributes_never_overwrites_edited_bytes() {
    let dir = Fixture::new();
    let source = dir.0.join("original");
    fs::write(&source, b"source").unwrap();
    fs::set_permissions(&source, fs::Permissions::from_mode(0o640)).unwrap();
    let input = File::open(&source).unwrap();
    for (name, mode) in [
        ("metadata", CopyMode::Metadata),
        ("editor", CopyMode::AttributesAndAcl),
    ] {
        let path = dir.0.join(name);
        fs::write(&path, b"edited").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let out = fs::OpenOptions::new().write(true).open(&path).unwrap();
        copy_file(&input, &out, mode).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"edited");
        let expected = if matches!(mode, CopyMode::Metadata) {
            0o640
        } else {
            0o600
        };
        assert_eq!(
            out.metadata().unwrap().permissions().mode() & 0o777,
            expected
        );
    }
    let path = dir.0.join("snapshot");
    let out = File::create_new(&path).unwrap();
    copy_file(&input, &out, CopyMode::ContentsAndMetadata).unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"source");
}

#[test]
fn relative_operations_reject_escapes_and_preserve_unowned_entries() {
    let dir = Fixture::new();
    let parent = File::open(&dir.0).unwrap();
    mkdir_at(&parent, c"work", 0o700).unwrap();
    let work = open_at(&parent, c"work", libc::O_RDONLY | libc::O_DIRECTORY, 0).unwrap();
    fs::write(dir.0.join("keep"), b"original").unwrap();
    symlink("../keep", dir.0.join("work/link")).unwrap();
    for invalid in [c"..", c"", c"../keep", c"/absolute", c"child/name"] {
        assert_eq!(
            open_at(&work, invalid, libc::O_RDONLY, 0)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(
            lookup_at(&work, invalid).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(
            unlink_at(&work, invalid, false).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(
            mkdir_at(&work, invalid, 0o700).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(
            replace_at(&work, c"link", invalid).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }
    assert!(lookup_at(&work, c"missing").unwrap().is_none());
    assert_eq!(
        stat_at(&work, c"link").unwrap().st_mode & libc::S_IFMT,
        libc::S_IFLNK
    );
    assert!(open_at(&work, c"link", libc::O_RDONLY, 0).is_err());
    assert!(unlink_at(&parent, c"work", true).is_err());
    unlink_at(&work, c"link", false).unwrap();
    unlink_at(&parent, c"work", true).unwrap();
    assert_eq!(fs::read(dir.0.join("keep")).unwrap(), b"original");
}
