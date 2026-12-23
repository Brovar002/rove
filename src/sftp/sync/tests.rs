//! Integration cases use a local SFTP subprocess, no credentials or network.
use super::*;
use crate::sftp::tests::Fixture;
use std::fs::{self, File};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::sync::atomic::Ordering;

static GO: AtomicBool = AtomicBool::new(false);

fn scan(f: &Fixture, hidden: bool) -> Snapshot {
    Snapshot::scan(
        f.session(),
        f.0.join("local"),
        f.0.join("remote"),
        hidden,
        &GO,
        |_| {},
    )
    .unwrap()
}

fn payloads(f: &Fixture, upload: bool) -> (PathBuf, PathBuf) {
    let a = f.0.join("local");
    let b = f.0.join("remote");
    if upload { (a, b) } else { (b, a) }
}

fn stages(path: &Path) -> Vec<PathBuf> {
    fs::read_dir(path)
        .unwrap()
        .filter_map(|entry| {
            let entry = entry.unwrap();
            entry
                .file_name()
                .to_string_lossy()
                .starts_with(".rove-sync-backup-")
                .then(|| entry.path())
        })
        .collect()
}

#[test]
fn round_trip_compares_bytes_and_keeps_old_versions_without_mirroring_deletes() {
    for upload in [true, false] {
        let f = Fixture::new();
        let (src, dst) = payloads(&f, upload);
        for dir in [&src, &dst] {
            fs::create_dir(dir.join("nested")).unwrap();
            fs::write(dir.join("identical"), "same").unwrap();
        }
        let bytes = vec![42u8; 2 * crate::sftp::CHUNK + 7];
        fs::write(src.join("nested/name"), "after").unwrap();
        fs::write(dst.join("nested/name"), "prior").unwrap();
        fs::set_permissions(dst.join("nested/name"), fs::Permissions::from_mode(0o640)).unwrap();
        fs::write(dst.join("only there"), "untouched").unwrap();
        fs::create_dir(src.join("папка")).unwrap();
        fs::write(src.join("папка/chunks"), &bytes).unwrap();
        fs::write(src.join("empty"), b"").unwrap();
        let snapshot = scan(&f, false);
        assert!(
            snapshot
                .rows
                .iter()
                .any(|r| r.relative == Path::new("identical") && r.status == Status::Same)
        );
        let plan = snapshot.plan(upload);
        assert_eq!(plan.items.len(), 4);
        let mut ticks = Vec::new();
        let report = plan.apply(&[true; 4], &GO, |p| ticks.push(p)).unwrap();
        assert_eq!(report.applied, 4);
        assert_eq!(report.bytes, bytes.len() as u64 + 5);
        assert!(
            ticks
                .iter()
                .any(|p| p.bytes > 0 && p.bytes < p.total && p.phase == Phase::Transfer)
        );
        assert_eq!(ticks.last().unwrap().applied, 4);
        let last = ticks.last().unwrap();
        assert_eq!(last.phase, Phase::Publish);
        assert_eq!(last.verified, last.verify_total);
        assert_eq!(last.verify_total, report.bytes * 3 + 2 * 5);
        assert!(
            ticks
                .iter()
                .any(|p| p.phase == Phase::Verify && p.verified > 0 && p.verified < p.verify_total)
        );
        assert_eq!(fs::read(dst.join("only there")).unwrap(), b"untouched");
        assert_eq!(fs::read(dst.join("папка/chunks")).unwrap(), bytes);
        assert_eq!(fs::read(dst.join("empty")).unwrap(), b"");
        assert_eq!(fs::read(dst.join("nested/name")).unwrap(), b"after");
        assert_eq!(
            fs::metadata(dst.join("nested/name"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o640
        );
        assert_eq!(
            fs::read(report.backup.unwrap().join("nested/name")).unwrap(),
            b"prior"
        );
        assert!(scan(&f, true).plan(upload).items.is_empty());
    }
}

#[test]
fn links_conflicts_hidden_and_private_folders_are_not_silently_transferred() {
    let f = Fixture::new();
    let (src, dst) = payloads(&f, true);
    fs::create_dir(src.join("blocked")).unwrap();
    fs::write(src.join("blocked/file"), b"one").unwrap();
    fs::write(dst.join("blocked"), b"two").unwrap();
    symlink(f.0.join("dest"), src.join("link")).unwrap();
    symlink("missing", dst.join("broken")).unwrap();
    fs::write(src.join(".visible-on-request"), b"hidden").unwrap();
    for dir in [&src, &dst] {
        fs::create_dir(dir.join(".git")).unwrap();
        fs::write(dir.join(".git/config"), b"private").unwrap();
        fs::create_dir(dir.join(".rove-sftp-trash-example")).unwrap();
    }
    let snapshot = scan(&f, false);
    assert_eq!(snapshot.rows.len(), 3);
    assert_eq!(
        snapshot
            .rows
            .iter()
            .filter(|r| r.status == Status::Conflict)
            .count(),
        1
    );
    assert_eq!(
        snapshot
            .rows
            .iter()
            .filter(|r| r.status == Status::Skipped)
            .count(),
        2
    );
    assert!(snapshot.plan(false).items.is_empty());
    assert!(snapshot.plan(true).items.is_empty());
    let snapshot = scan(&f, true);
    assert_eq!(snapshot.rows.len(), 4);
    assert_eq!(
        snapshot.plan(true).items[0].path,
        Path::new(".visible-on-request")
    );
    assert!(
        Snapshot::scan(
            f.session(),
            src.join("link"),
            dst.clone(),
            true,
            &GO,
            |_| {}
        )
        .is_err()
    );
    assert!(Snapshot::scan(f.session(), src, dst.join(".git"), true, &GO, |_| {}).is_err());
}

#[test]
fn selection_includes_missing_parents_but_excludes_unselected_siblings() {
    let f = Fixture::new();
    let (src, dst) = payloads(&f, true);
    fs::create_dir_all(src.join("a/b")).unwrap();
    for file in ["a/b/first", "a/b/second", "after"] {
        fs::write(src.join(file), "x").unwrap();
    }
    let plan = scan(&f, false).plan(true);
    let mut selected = vec![false; 5];
    plan.toggle(&mut selected, 0);
    assert_eq!(selected, [true, true, true, true, false]);
    plan.toggle(&mut selected, 0);
    assert_eq!(selected, [false; 5]);
    assert!(plan.apply(&selected, &GO, |_| {}).is_err());
    plan.toggle(&mut selected, 2);
    assert_eq!(selected, [true, true, true, false, false]);
    let result = plan.apply(&selected, &GO, |_| {}).unwrap();
    assert_eq!(result.applied, 3);
    assert!(result.backup.is_none());
    assert!(dst.join("a/b/first").is_file());
    assert!(!dst.join("a/b/second").exists());
    assert!(!dst.join("after").exists());
}

#[test]
fn remote_same_size_same_time_rewrite_never_replaces_either_version() {
    for upload in [true, false] {
        let f = Fixture::new();
        let local = f.0.join("local/file");
        let remote = f.0.join("remote/file");
        fs::write(&local, b"local").unwrap();
        fs::write(&remote, b"prior").unwrap();
        let ts = fs::metadata(&remote).unwrap().modified().unwrap();
        let plan = scan(&f, false).plan(upload);
        fs::write(&remote, b"other").unwrap();
        File::open(&remote).unwrap().set_modified(ts).unwrap();
        assert!(plan.apply(&[true], &GO, |_| {}).is_err());
        assert_eq!(fs::read(&local).unwrap(), b"local");
        assert_eq!(fs::read(&remote).unwrap(), b"other");
    }
}

#[test]
fn substitution_of_a_parent_symlink_blocks_both_directions() {
    for upload in [true, false] {
        let f = Fixture::new();
        let (src, dst) = payloads(&f, upload);
        fs::create_dir(src.join("sub")).unwrap();
        fs::create_dir(dst.join("sub")).unwrap();
        fs::write(src.join("sub/file"), "data").unwrap();
        let plan = scan(&f, false).plan(upload);
        fs::rename(dst.join("sub"), dst.join("original")).unwrap();
        symlink(f.0.join("dest"), dst.join("sub")).unwrap();
        assert!(plan.apply(&[true], &GO, |_| {}).is_err());
        assert!(!f.0.join("dest/file").exists());
        assert!(!dst.join("original/file").exists());
    }
}

#[test]
fn cancellation_during_transfer_and_publication_restores_both_sides() {
    for upload in [true, false] {
        for publishing in [false, true] {
            let f = Fixture::new();
            let (src, dst) = payloads(&f, upload);
            let stop = AtomicBool::new(false);
            fs::write(src.join("first"), vec![1u8; crate::sftp::CHUNK + 10]).unwrap();
            fs::write(dst.join("first"), b"original").unwrap();
            fs::write(src.join("last"), b"new").unwrap();
            let plan = scan(&f, false).plan(upload);
            let err = plan
                .apply(&[true, true], &stop, |p| {
                    if (publishing && p.applied == 1) || (!publishing && p.bytes > 0) {
                        stop.store(true, Ordering::Release);
                    }
                })
                .unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::Interrupted);
            assert_eq!(fs::read(dst.join("first")).unwrap(), b"original");
            assert!(!dst.join("last").exists());
            assert!(stages(&dst).is_empty(), "{err}");
        }
    }
}

#[test]
fn raced_destination_and_a_concurrent_edit_during_rollback_keep_the_users_files() {
    for upload in [true, false] {
        let f = Fixture::new();
        let (src, dst) = payloads(&f, upload);
        fs::write(src.join("first"), b"before").unwrap();
        fs::write(dst.join("first"), b"original").unwrap();
        fs::write(src.join("last"), b"new").unwrap();
        let plan = scan(&f, false).plan(upload);
        let err = plan
            .apply(&[true, true], &GO, |p| {
                if p.applied == 1 {
                    fs::write(dst.join("first"), b"edited").unwrap();
                    fs::write(dst.join("last"), b"another writer").unwrap();
                }
            })
            .unwrap_err();
        let directories = stages(&dst);
        assert_eq!(directories.len(), 1);
        assert!(
            err.to_string()
                .contains(&directories[0].display().to_string())
        );
        assert_eq!(fs::read(dst.join("last")).unwrap(), b"another writer");
        assert_eq!(fs::read(dst.join("first")).unwrap(), b"edited");
        assert_eq!(fs::read(directories[0].join("first")).unwrap(), b"original");
    }
}

#[test]
fn disconnect_before_publication_leaves_a_recovery_path_and_no_visible_changes() {
    let f = Fixture::new();
    let (src, dst) = payloads(&f, true);
    fs::write(src.join("file"), b"new").unwrap();
    fs::write(dst.join("file"), b"old").unwrap();
    let plan = scan(&f, false).plan(true);
    let error = plan
        .apply(&[true], &GO, |p| {
            if p.phase == Phase::Publish {
                plan.index.client.0.lock().unwrap().stop();
            }
        })
        .unwrap_err();
    assert_eq!(fs::read(dst.join("file")).unwrap(), b"old");
    let dirs = stages(&dst);
    assert_eq!(dirs.len(), 1);
    assert!(error.to_string().contains(&dirs[0].display().to_string()));
}

#[test]
fn replacing_a_local_root_between_review_and_publish_never_redirects_a_download() {
    let f = Fixture::new();
    let (src, dst) = payloads(&f, false);
    fs::write(src.join("file"), b"new").unwrap();
    let plan = scan(&f, false).plan(false);
    fs::rename(&dst, f.0.join("displaced")).unwrap();
    fs::create_dir(&dst).unwrap();
    assert!(plan.apply(&[true], &GO, |_| {}).is_err());
    assert_eq!(fs::read_dir(dst).unwrap().count(), 0);
}

#[test]
fn a_tampered_staging_file_is_neither_published_nor_deleted() {
    for upload in [true, false] {
        let f = Fixture::new();
        let (src, dst) = payloads(&f, upload);
        fs::write(src.join("file"), b"new").unwrap();
        let plan = scan(&f, false).plan(upload);
        let failure = plan
            .apply(&[true], &GO, |p| {
                if p.phase == Phase::Verify && p.verified == 0 && p.applied == 0 {
                    let staged = stages(&dst)[0].join("file");
                    let ts = fs::metadata(&staged).unwrap().modified().unwrap();
                    fs::write(&staged, b"alt").unwrap();
                    File::open(staged).unwrap().set_modified(ts).unwrap();
                }
            })
            .unwrap_err();
        assert!(!dst.join("file").exists());
        let retained = stages(&dst);
        assert_eq!(retained.len(), 1);
        assert!(
            failure
                .to_string()
                .contains(&retained[0].display().to_string())
        );
        assert_eq!(fs::read(retained[0].join("file")).unwrap(), b"alt");
    }
}

#[test]
fn scan_and_transfer_callbacks_never_hold_the_shared_sftp_wire() {
    let f = Fixture::new();
    let (src, dst) = payloads(&f, false);
    fs::write(src.join("chunks"), vec![2u8; 2 * crate::sftp::CHUNK + 5]).unwrap();
    let client = f.session();
    let snapshot = Snapshot::scan(client.clone(), dst.clone(), src, false, &GO, |_| {
        assert!(client.0.try_lock().is_ok());
    })
    .unwrap();
    let mut paused = false;
    snapshot
        .plan(false)
        .apply(&[true], &GO, |p| {
            assert!(client.0.try_lock().is_ok());
            if !paused && p.bytes > 0 && p.bytes < p.total {
                // Simulate refreshing a remote pane while its transfer is paused.
                let (_, entries) = client.list(Path::new("."), &GO).unwrap();
                assert!(entries.iter().any(|entry| entry.name == "chunks"));
                paused = true;
            }
        })
        .unwrap();
    assert!(paused);
    assert!(dst.join("chunks").is_file());
}

#[test]
fn download_replacement_keeps_local_attributes_on_both_versions() {
    use crate::platform::copy::tests::{assert_attribute, set_attribute};
    let f = Fixture::new();
    let (src, dst) = payloads(&f, false);
    let target = dst.join("a");
    fs::write(&target, b"old").unwrap();
    set_attribute(&target);
    fs::write(src.join("a"), b"new").unwrap();
    let report = scan(&f, false)
        .plan(false)
        .apply(&[true], &GO, |_| {})
        .unwrap();
    let backup = report.backup.unwrap().join("a");
    assert_attribute(&backup);
    assert_attribute(&target);
    assert_eq!(fs::read(backup).unwrap(), b"old");
    assert_eq!(fs::read(target).unwrap(), b"new");
}

#[test]
fn verification_is_cancellable_before_and_after_the_atomic_section() {
    for upload in [true, false] {
        for after in [false, true] {
            let f = Fixture::new();
            let (src, dst) = payloads(&f, upload);
            let stop = AtomicBool::new(false);
            let new = vec![2; 2 * crate::sftp::CHUNK + 1];
            fs::write(src.join("item"), &new).unwrap();
            fs::write(dst.join("item"), b"original").unwrap();
            let mut committed = false;
            let plan = scan(&f, false).plan(upload);
            let error = plan
                .apply(&[true], &stop, |p| {
                    if p.phase == Phase::Publish {
                        committed = true;
                    }
                    if committed == after && p.phase == Phase::Verify && p.verified > 0 {
                        assert!(p.verified < p.verify_total);
                        stop.store(true, Ordering::Release);
                    }
                })
                .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::Interrupted);
            assert_eq!(committed, after);
            assert_eq!(fs::read(dst.join("item")).unwrap(), b"original");
            assert!(stages(&dst).is_empty());
        }
    }
}
