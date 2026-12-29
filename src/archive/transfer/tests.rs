use super::*;
use crate::archive::rewrite::Change;
use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::symlink;
use std::sync::Arc;

struct Fixture {
    _private: Extraction,
    source: PathBuf,
    destination: PathBuf,
    trash: PathBuf,
    blank: Archive,
    full: Archive,
}
impl Fixture {
    fn new() -> Self {
        let private = Extraction::new().unwrap();
        let root = private.root();
        let source = root.join("source");
        let destination = root.join("destination");
        let trash = root.join("trash-test");
        fs::create_dir_all(source.join("sub")).unwrap();
        fs::create_dir_all(&destination).unwrap();
        fs::create_dir_all(&trash).unwrap();
        fs::write(source.join("sub/data"), b"before").unwrap();
        let old = root.join("original.zip");
        let mut bytes = vec![0; 22];
        bytes[..4].copy_from_slice(b"PK\x05\x06");
        fs::write(&old, bytes).unwrap();
        let blank = Archive::open(&old, &COMMIT).unwrap();
        let output = root.join("full.zip");
        let change = Change::Add {
            directory: PathBuf::new(),
            sources: vec![source.clone()],
        };
        rewrite::build(&blank, &change, &output, &COMMIT).unwrap();
        let full = Archive::open(&output, &COMMIT).unwrap();
        Self {
            _private: private,
            source,
            destination,
            trash,
            blank,
            full,
        }
    }

    fn import(&self) -> Transfer {
        let id = volume::identity(&self.source).unwrap();
        Transfer::Import {
            sources: vec![self.source.clone()],
            directory: PathBuf::new(),
            ids: Arc::new(HashMap::from([(self.source.clone(), id)])),
        }
    }

    fn export(&self) -> Transfer {
        Transfer::Export {
            paths: vec!["source".into()],
            destination: self.destination.clone(),
            id: volume::identity(&self.destination).unwrap(),
        }
    }

    fn recycle(&self, item: &Item) -> io::Result<Item> {
        item.move_to(Site::new(
            self.trash.join(item.site.path.file_name().unwrap()),
        )?)
    }
}

#[test]
fn import_holds_original_through_verification_and_undo_preserves_new_names() {
    let f = Fixture::new();
    let prepared = f.import().prepare(&f.blank, &f.full, &COMMIT).unwrap();
    let before = volume::identity(&f.source).unwrap();
    let mut undo = prepared
        .finish_with(&f.full, || {}, |i| f.recycle(i))
        .unwrap();
    assert!(!f.source.exists());
    fs::create_dir(&f.source).unwrap();
    fs::write(f.source.join("new"), b"keep").unwrap();
    assert!(undo.apply_with(&COMMIT, || {}, |i| f.recycle(i)).is_err());
    assert_eq!(fs::read(f.source.join("new")).unwrap(), b"keep");
    fs::rename(&f.source, f.destination.join("moved")).unwrap();
    undo.apply_with(&COMMIT, || {}, |i| f.recycle(i)).unwrap();
    assert_eq!(volume::identity(&f.source).unwrap(), before);
    assert_eq!(fs::read(f.source.join("sub/data")).unwrap(), b"before");
}

#[test]
fn export_never_replaces_existing_items_and_undo_retains_published_files() {
    let f = Fixture::new();
    let dest = f.destination.join("source");
    let staged = f.export().prepare(&f.full, &f.blank, &COMMIT).unwrap();
    assert!(!dest.exists());
    symlink(&f.source, &dest).unwrap();
    assert!(
        staged
            .finish_with(&f.blank, || {}, |i| f.recycle(i))
            .is_err()
    );
    assert!(dest.is_symlink());
    assert!(f.export().prepare(&f.full, &f.blank, &COMMIT).is_err());
    fs::remove_file(&dest).unwrap();
    let staged = f.export().prepare(&f.full, &f.blank, &COMMIT).unwrap();
    let mut undo = staged
        .finish_with(&f.blank, || {}, |i| f.recycle(i))
        .unwrap();
    assert_eq!(fs::read(dest.join("sub/data")).unwrap(), b"before");
    assert!(
        undo.apply_with(&AtomicBool::new(true), || {}, |i| f.recycle(i))
            .is_err()
    );
    assert!(dest.exists());
    undo.apply_with(&COMMIT, || {}, |i| f.recycle(i)).unwrap();
    assert!(!dest.exists());
    assert_eq!(
        fs::read(f.trash.join("source/sub/data")).unwrap(),
        b"before"
    );
}

#[test]
fn changing_nested_data_after_review_blocks_import_and_export_undo() {
    let f = Fixture::new();
    let staged = f.import().prepare(&f.blank, &f.full, &COMMIT).unwrap();
    fs::write(f.source.join("sub/data"), b"edited").unwrap();
    assert!(
        staged
            .finish_with(&f.full, || {}, |i| f.recycle(i))
            .is_err()
    );
    assert_eq!(fs::read(f.source.join("sub/data")).unwrap(), b"edited");
    assert!(f.import().prepare(&f.blank, &f.full, &COMMIT).is_err());
    let mut undo = f
        .export()
        .prepare(&f.full, &f.blank, &COMMIT)
        .unwrap()
        .finish_with(&f.blank, || {}, |i| f.recycle(i))
        .unwrap();
    let path = f.destination.join("source/sub/data");
    fs::write(&path, b"change").unwrap();
    assert!(undo.apply_with(&COMMIT, || {}, |i| f.recycle(i)).is_err());
    assert_eq!(fs::read(&path).unwrap(), b"change");
}

#[test]
fn transfer_rejects_changed_archive_or_destination_identity() {
    let f = Fixture::new();
    let prepared = f.import().prepare(&f.blank, &f.full, &COMMIT).unwrap();
    assert!(
        prepared
            .finish_with(&f.blank, || {}, |i| f.recycle(i))
            .is_err()
    );
    assert!(f.source.exists());
    let plan = f.export();
    fs::rename(&f.destination, f.trash.join("replaced")).unwrap();
    fs::create_dir(&f.destination).unwrap();
    assert!(plan.prepare(&f.full, &f.blank, &COMMIT).is_err());
    assert_eq!(fs::read_dir(&f.destination).unwrap().count(), 0);
}

#[test]
fn a_trash_error_rolls_back_earlier_imports_before_restoring_the_archive() {
    let f = Fixture::new();
    let other = f.destination.join("second");
    fs::write(&other, b"other").unwrap();
    let paths = vec![f.source.clone(), other.clone()];
    let ids = paths
        .iter()
        .map(|p| {
            let meta = fs::metadata(p).unwrap();
            (p.clone(), (meta.dev(), meta.ino()))
        })
        .collect();
    let output = f.destination.join("after.zip");
    let change = Change::Add {
        directory: PathBuf::new(),
        sources: paths.clone(),
    };
    rewrite::build(&f.blank, &change, &output, &COMMIT).unwrap();
    let ready = Archive::open(&output, &COMMIT).unwrap();
    let op = Transfer::Import {
        sources: paths,
        directory: PathBuf::new(),
        ids: Arc::new(ids),
    };
    let staged = op.prepare(&f.blank, &ready, &COMMIT).unwrap();
    let mut protected = false;
    let outcome = staged.finish_with(
        &ready,
        || protected = true,
        |item| {
            if item.site.path == other {
                assert!(!f.source.exists());
                Err(io::ErrorKind::PermissionDenied.into())
            } else {
                f.recycle(item)
            }
        },
    );
    assert!(protected);
    assert!(matches!(outcome,Err(e) if e.kind()==io::ErrorKind::PermissionDenied));
    assert_eq!(fs::read(f.source.join("sub/data")).unwrap(), b"before");
    assert_eq!(fs::read(other).unwrap(), b"other");
    assert_eq!(fs::read_dir(f.trash).unwrap().count(), 0);
}

#[test]
fn undo_accepts_cancellation_until_the_first_move_and_commits_the_whole_selection() {
    use std::sync::atomic::Ordering;
    let f = Fixture::new();
    let other = f.destination.join("second");
    fs::write(&other, b"other").unwrap();
    let mut undo = Undo {
        actions: vec![
            Restore::Extracted(Item::capture(&other, &COMMIT).unwrap()),
            Restore::Extracted(Item::capture(&f.source, &COMMIT).unwrap()),
        ],
    };
    let cancel = AtomicBool::new(true);
    let stopped = undo.apply_with(
        &cancel,
        || panic!("cancelled at preflight"),
        |i| f.recycle(i),
    );
    assert!(matches!(stopped,Err(e) if e.kind()==io::ErrorKind::Interrupted));
    assert!(f.source.exists() && other.exists());
    assert_eq!(undo.actions.len(), 2);

    cancel.store(false, Ordering::Release);
    let mut protected = false;
    undo.apply_with(
        &cancel,
        || protected = true,
        |item| {
            let trashed = f.recycle(item)?;
            cancel.store(true, Ordering::Release);
            Ok(trashed)
        },
    )
    .unwrap();
    assert!(protected && undo.actions.is_empty());
    assert!(!f.source.exists() && !other.exists());
    assert_eq!(
        fs::read(f.trash.join("source/sub/data")).unwrap(),
        b"before"
    );
    assert_eq!(fs::read(f.trash.join("second")).unwrap(), b"other");
}

#[test]
fn failed_undo_can_resume_without_repeating_the_already_completed_move() {
    let f = Fixture::new();
    let other = f.destination.join("second");
    fs::write(&other, b"other").unwrap();
    let mut undo = Undo {
        actions: vec![
            Restore::Extracted(Item::capture(&other, &COMMIT).unwrap()),
            Restore::Extracted(Item::capture(&f.source, &COMMIT).unwrap()),
        ],
    };
    let mut protected = false;
    let failed = undo.apply_with(
        &COMMIT,
        || protected = true,
        |item| {
            if item.site.path == other {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            f.recycle(item)
        },
    );
    assert!(failed.is_err() && protected);
    assert_eq!(undo.actions.len(), 1);
    assert!(!f.source.exists());
    assert_eq!(
        fs::read(f.trash.join("source/sub/data")).unwrap(),
        b"before"
    );
    assert_eq!(fs::read(&other).unwrap(), b"other");
    undo.apply_with(&COMMIT, || {}, |i| f.recycle(i)).unwrap();
    assert!(!other.exists());
    assert_eq!(fs::read(f.trash.join("second")).unwrap(), b"other");
}
