//! Publication and undo tests use real same-volume exchanges. The archive
//! bytes, containing directory and every added marker belong to one fixture.
use super::{Archive, Change, Update, apply};
use crate::{
    archive::{Extraction, tests::zip},
    platform::copy::tests::{assert_attribute, set_attribute},
};
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

static GO: AtomicBool = AtomicBool::new(false);
static STOP: AtomicBool = AtomicBool::new(true);
const NOTE: &str = "docs/note.txt";
const ORIGINAL: &[u8] = b"\xef\xbb\xbfhello\r\n";
const OTHER: &[u8] = b"\0\x01\x02\xff";

fn fixture() -> (Extraction, PathBuf, Archive) {
    let temp = Extraction::new().unwrap();
    let path = temp.root().join("notes.zip");
    fs::write(&path, zip(&[(NOTE, ORIGINAL), ("image.bin", OTHER)])).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
    set_attribute(&path);
    let archive = Archive::open(&path, &GO).unwrap();
    (temp, path, archive)
}

fn edit(archive: &Archive, value: &str) -> Update {
    apply(
        archive,
        &Change::Edit {
            path: NOTE.into(),
            bytes: value.into(),
        },
        None,
        &GO,
    )
    .unwrap()
}

fn extract(archive: &Archive, member: &str) -> Vec<u8> {
    let out = archive.materialize(&[member.into()], &GO).unwrap();
    fs::read(&out.paths[0]).unwrap()
}

fn stages(temp: &Extraction) -> Vec<PathBuf> {
    fs::read_dir(temp.root())
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(".rove-zip-")
        })
        .collect()
}

#[test]
fn edit_keeps_metadata_and_unmodified_members_then_restores_exact_archive() {
    let (temp, path, archive) = fixture();
    let initial = fs::read(&path).unwrap();
    let pre = fs::metadata(&path).unwrap();
    let mut update = edit(&archive, "Привет\n");
    let post = fs::metadata(&path).unwrap();
    assert_eq!(update.archive.path(), path);
    assert_eq!(update.undo.path(), path);
    assert_ne!(post.ino(), pre.ino());
    assert_eq!(
        (post.uid(), post.gid(), post.mode()),
        (pre.uid(), pre.gid(), pre.mode())
    );
    assert_attribute(&path);
    assert_eq!(extract(&update.archive, NOTE), "Привет\n".as_bytes());
    assert_eq!(extract(&update.archive, "image.bin"), OTHER);
    assert!(archive.materialize(&[NOTE.into()], &GO).is_err());
    let saved = stages(&temp);
    assert_eq!(saved.len(), 1);
    assert_eq!(fs::metadata(&saved[0]).unwrap().mode() & 0o777, 0o700);
    let held = saved[0].join("version.zip");
    assert_eq!(fs::read(&held).unwrap(), initial);
    assert_eq!(fs::metadata(&held).unwrap().ino(), pre.ino());
    assert_attribute(&held);
    let restored = update.undo.apply(&GO).unwrap();
    assert_eq!(extract(&restored, NOTE), ORIGINAL);
    assert_eq!(fs::read(&path).unwrap(), initial);
    assert_eq!(fs::metadata(&path).unwrap().ino(), pre.ino());
    assert_attribute(&path);
    drop(update);
    assert!(stages(&temp).is_empty());
}

#[test]
fn two_edits_undo_in_reverse_order_even_when_exchange_changes_ctime() {
    let (temp, path, archive) = fixture();
    let initial = fs::read(&path).unwrap();
    let mut first = edit(&archive, "first\n");
    let previous = fs::read(&path).unwrap();
    let mut second = edit(&first.archive, "second\n");
    assert_eq!(stages(&temp).len(), 2);
    assert!(first.undo.apply(&GO).is_err());
    assert_eq!(extract(&second.archive, NOTE), b"second\n");
    let back = second.undo.apply(&GO).unwrap();
    assert_eq!(extract(&back, NOTE), b"first\n");
    assert_eq!(fs::read(&path).unwrap(), previous);
    drop(second);
    assert_eq!(stages(&temp).len(), 1);
    let back = first.undo.apply(&GO).unwrap();
    assert_eq!(fs::read(&path).unwrap(), initial);
    assert_eq!(extract(&back, NOTE), ORIGINAL);
    drop(first);
    assert!(stages(&temp).is_empty());
}

#[test]
fn a_new_file_at_the_archive_path_cannot_be_overwritten_by_a_stale_panel() {
    let (temp, path, archive) = fixture();
    let other = temp.root().join("replacement.zip");
    let bytes = zip(&[("different", b"unrelated file")]);
    fs::write(&other, &bytes).unwrap();
    fs::rename(&other, &path).unwrap();
    assert!(apply(&archive, &Change::Remove(vec![NOTE.into()]), None, &GO).is_err());
    assert_eq!(fs::read(path).unwrap(), bytes);
    assert!(stages(&temp).is_empty());
}

#[test]
fn same_inode_size_and_mtime_do_not_authorize_undo_after_external_edits() {
    let (temp, path, archive) = fixture();
    let mut result = edit(&archive, "new contents");
    let modified = fs::metadata(&path).unwrap().modified().unwrap();
    let mut changed = fs::read(&path).unwrap();
    changed[0] ^= 1;
    fs::write(&path, &changed).unwrap();
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    assert!(result.undo.apply(&GO).is_err());
    assert_eq!(fs::read(&path).unwrap(), changed);
    assert_eq!(stages(&temp).len(), 1);
    drop(result);
    assert!(stages(&temp).is_empty());
}

#[test]
fn an_exchanged_backup_is_neither_restored_nor_deleted() {
    let (temp, path, archive) = fixture();
    let mut result = edit(&archive, "new contents");
    let expected = fs::read(&path).unwrap();
    let held = stages(&temp)[0].join("version.zip");
    let stranger = temp.root().join("stranger");
    fs::write(&stranger, b"unrelated").unwrap();
    fs::rename(stranger, &held).unwrap();
    assert!(result.undo.apply(&GO).is_err());
    drop(result);
    assert_eq!(fs::read(held).unwrap(), b"unrelated");
    assert_eq!(fs::read(path).unwrap(), expected);
}

#[test]
fn preflight_and_cancellation_leave_no_unowned_stage_or_published_change() {
    let (temp, path, archive) = fixture();
    let initial = fs::read(&path).unwrap();
    let stopped = apply(&archive, &Change::Mkdir("sub".into()), None, &STOP);
    assert!(matches!(stopped,Err(e) if e.kind()==std::io::ErrorKind::Interrupted));
    for operation in [
        Change::Edit {
            path: "missing".into(),
            bytes: Vec::new(),
        },
        Change::Mkdir("docs".into()),
        Change::Rename {
            from: "docs".into(),
            to: "docs/inside".into(),
        },
    ] {
        assert!(apply(&archive, &operation, None, &GO).is_err());
        assert_eq!(fs::read(&path).unwrap(), initial);
        assert!(stages(&temp).is_empty());
    }
    let mut updated = edit(&archive, "changed");
    let published = fs::read(&path).unwrap();
    assert!(updated.undo.apply(&STOP).is_err());
    assert_eq!(fs::read(&path).unwrap(), published);
    updated.undo.apply(&GO).unwrap();
    assert_eq!(fs::read(&path).unwrap(), initial);
    drop(updated);
    assert!(stages(&temp).is_empty());
}

#[test]
fn hard_links_read_only_archives_and_replaced_symlinks_are_protected() {
    let (temp, path, archive) = fixture();
    let original = fs::read(&path).unwrap();
    let alias = temp.root().join("alias");
    let change = Change::Remove(vec![NOTE.into()]);
    fs::hard_link(&path, &alias).unwrap();
    let linked = Archive::open(&path, &GO).unwrap();
    assert!(!linked.writable());
    assert!(apply(&linked, &change, None, &GO).is_err());
    fs::remove_file(&alias).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o440)).unwrap();
    let protected = Archive::open(&path, &GO).unwrap();
    assert!(!protected.writable());
    assert!(apply(&protected, &change, None, &GO).is_err());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
    fs::rename(&path, &alias).unwrap();
    symlink(&alias, &path).unwrap();
    assert!(apply(&archive, &change, None, &GO).is_err());
    assert_eq!(fs::read(alias).unwrap(), original);
    assert!(path.is_symlink());
    assert!(stages(&temp).is_empty());
}

#[test]
fn f6_checks_the_same_selection_and_never_undoes_over_a_local_edit() {
    use crate::{archive::transfer::Transfer, operations::volume};
    let (temp, path, archive) = fixture();
    let destination = temp.root().join("export");
    fs::create_dir(&destination).unwrap();
    let original = fs::read(&path).unwrap();
    let target = destination.join("note.txt");
    let export = || {
        Some(Transfer::Export {
            paths: vec![NOTE.into()],
            id: volume::identity(&destination).unwrap(),
            destination: destination.clone(),
        })
    };
    let change = Change::Remove(vec![NOTE.into()]);
    let other = Change::Remove(vec!["image.bin".into()]);
    assert!(apply(&archive, &other, export(), &GO).is_err());
    assert!(apply(&archive, &change, export(), &STOP).is_err());
    assert!(stages(&temp).is_empty() && !target.exists());
    assert_eq!(fs::read(&path).unwrap(), original);

    let mut update = apply(&archive, &change, export(), &GO).unwrap();
    let published = fs::read(&path).unwrap();
    assert_eq!(fs::read(&target).unwrap(), ORIGINAL);
    assert_eq!(extract(&update.archive, "image.bin"), OTHER);
    assert!(update.archive.materialize(&[NOTE.into()], &GO).is_err());
    assert!(update.undo.apply(&STOP).is_err());
    assert!(!update.undo.backup.retain);
    assert_eq!(fs::read(&target).unwrap(), ORIGINAL);
    fs::write(&target, b"edited outside Rove").unwrap();
    assert!(update.undo.apply(&GO).is_err());
    assert!(!update.undo.backup.retain);
    assert_eq!(fs::read(&target).unwrap(), b"edited outside Rove");
    assert_eq!(fs::read(&path).unwrap(), published);
    assert_eq!(fs::read(&update.undo.backup.path).unwrap(), original);
    drop(update);
    assert!(stages(&temp).is_empty());
}

#[test]
fn failed_side_commit_keeps_a_recovery_zip_only_after_external_mutation_starts() {
    for started in [false, true] {
        let (temp, path, archive) = fixture();
        let initial = fs::read(&path).unwrap();
        let mut update = edit(&archive, "payload from disk");
        let published = fs::read(&path).unwrap();
        let backup = update.undo.backup.path.clone();
        update.undo.backup.retain = started;
        let error = update.undo.backup.rollback(
            &update.archive,
            update.undo.parent,
            std::io::ErrorKind::PermissionDenied.into(),
        );
        assert_eq!(
            error.to_string().contains(&backup.display().to_string()),
            started
        );
        drop(update);
        assert_eq!(fs::read(&path).unwrap(), initial);
        if started {
            assert_eq!(fs::read(&backup).unwrap(), published);
            let recovered = Archive::open(&backup, &GO).unwrap();
            assert_eq!(extract(&recovered, NOTE), b"payload from disk");
        } else {
            assert!(stages(&temp).is_empty());
        }
    }
}

#[test]
fn interrupted_rollback_keeps_the_original_and_never_replaces_a_new_archive() {
    let (temp, path, archive) = fixture();
    let initial = fs::read(&path).unwrap();
    let mut update = edit(&archive, "changed");
    let saved = update.undo.backup.path.clone();
    let replacement = temp.root().join("other.zip");
    let bytes = zip(&[("updated", b"unrelated edit")]);
    fs::write(&replacement, &bytes).unwrap();
    fs::rename(&replacement, &path).unwrap();
    let error = update.undo.backup.rollback(
        &update.archive,
        update.undo.parent,
        std::io::ErrorKind::PermissionDenied.into(),
    );
    assert!(error.to_string().contains(&saved.display().to_string()));
    drop(update);
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert_eq!(fs::read(saved).unwrap(), initial);
}

#[test]
fn cancellation_after_copying_metadata_removes_the_private_stage() {
    let (temp, path, archive) = fixture();
    let original = fs::read(&path).unwrap();
    let mut backup = super::Backup::new(temp.root()).unwrap();
    super::rewrite::build(&archive, &Change::Mkdir("new".into()), &backup.path, &GO).unwrap();
    let file = backup.inherit(&fs::File::open(&path).unwrap()).unwrap();
    assert_eq!(file.metadata().unwrap().mode() & 0o777, 0o640);
    assert_attribute(&backup.path);
    let stopped = Archive::open(&backup.path, &STOP);
    assert!(matches!(stopped,Err(e) if e.kind()==std::io::ErrorKind::Interrupted));
    drop(backup);
    assert!(stages(&temp).is_empty());
    assert_eq!(fs::read(path).unwrap(), original);
}
