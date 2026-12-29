use super::*;
use crate::{sftp::tests::Fixture, transfer_options::Options, transfers::Source};
use std::os::unix::fs::symlink;

fn request(f: &Fixture, upload: bool, name: &str) -> RemoteCopy {
    let local = f.0.join("local");
    let remote = f.0.join("remote");
    let source = if upload {
        local.join(name)
    } else {
        remote.join(name)
    };
    let meta = fs::symlink_metadata(&source).unwrap();
    RemoteCopy {
        options: Options::new("", "", false, true).unwrap(),
        login: Default::default(),
        authority: "fixture.invalid".into(),
        upload,
        local_id: crate::operations::volume::identity(&local).unwrap(),
        local,
        remote,
        sources: vec![source],
        stamps: vec![Source {
            directory: meta.is_dir(),
            size: meta.len(),
            modified: (!upload).then(|| UNIX_EPOCH + Duration::from_secs(meta.mtime() as u64)),
            mode: Some(meta.mode()),
            id: upload.then(|| (meta.dev(), meta.ino())),
        }],
    }
}

fn paths(f: &Fixture, upload: bool) -> (PathBuf, PathBuf) {
    let local = f.0.join("local/file");
    let remote = f.0.join("remote/file");
    if upload {
        (local, remote)
    } else {
        (remote, local)
    }
}

fn run(s: &Sftp, copy: &RemoteCopy) -> io::Result<(u64, u64, usize, usize)> {
    let mut last = (0, 0, 0, 0);
    s.queued_transfer(copy, &CLEANUP, &AtomicBool::new(false), |n, t, k, p| {
        assert!(n <= t);
        last = (n, t, k, p);
    })?;
    Ok(last)
}

fn partial(f: &Fixture, upload: bool, disconnect: bool) -> (RemoteCopy, PathBuf) {
    let s = f.session();
    let (source, dest) = paths(f, upload);
    fs::write(&source, vec![42; CHUNK * 3 + 17]).unwrap();
    let copy = request(f, upload, "file");
    let cancel = AtomicBool::new(false);
    if disconnect {
        s.lock(&CLEANUP).unwrap().disconnect_after_data = true;
    }
    let result = s.queued_transfer(
        &copy,
        &cancel,
        &AtomicBool::new(false),
        |n, _, _, published| {
            assert_eq!(published, 0);
            if !disconnect && n >= 2 * CHUNK as u64 {
                cancel.store(true, Ordering::Release);
            }
        },
    );
    assert!(result.is_err());
    if disconnect {
        assert!(!s.is_connected());
    }
    assert!(copy.has_partial());
    assert!(!dest.exists());
    let stage = fs::read_dir(dest.parent().unwrap())
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let item = stage.join("item");
    let len = fs::metadata(&item).unwrap().len();
    assert!(len > 0 && len < fs::metadata(&source).unwrap().len());
    (copy, item)
}

#[test]
fn reconnect_and_resume_both_directions_after_cancellation_or_a_lost_channel() {
    for upload in [false, true] {
        for disconnect in [true, false] {
            let f = Fixture::new();
            let (copy, item) = partial(&f, upload, disconnect);
            let prefix = fs::metadata(&item).unwrap().len();
            let (source, dest) = paths(&f, upload);
            let s = f.session();
            let accelerated = !upload || s.lock(&CLEANUP).unwrap().supports_copy_data();
            let mut first = None;
            let mut published = 0;
            s.queued_transfer(&copy, &CLEANUP, &AtomicBool::new(false), |n, _, _, p| {
                if n > 0 {
                    first.get_or_insert(n);
                }
                published = p;
            })
            .unwrap();
            assert_eq!(published, 1);
            if accelerated {
                assert_eq!(first, Some(prefix));
            }
            assert_eq!(fs::read(source).unwrap(), fs::read(dest).unwrap());
            assert!(!item.parent().unwrap().exists());
            assert!(!copy.has_partial());
        }
    }
}

#[test]
fn resume_never_repairs_a_mismatching_partial_or_takes_an_existing_destination() {
    for upload in [false, true] {
        let f = Fixture::new();
        let (copy, item) = partial(&f, upload, false);
        let s = f.session();
        let (_, dest) = paths(&f, upload);
        let size = fs::metadata(&item).unwrap().len();
        let changed = vec![43; size as usize];
        fs::write(&item, &changed).unwrap();
        assert!(run(&s, &copy).is_err());
        assert_eq!(fs::read(&item).unwrap(), changed);
        assert!(copy.has_partial());
        assert!(!dest.exists());
        fs::write(&dest, b"keep").unwrap();
        assert_eq!(
            run(&s, &copy).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(&dest).unwrap(), b"keep");
        assert_eq!(fs::read(&item).unwrap(), changed);
    }
}

#[test]
fn resume_receipt_is_exclusive_bound_to_login_and_ignores_substituted_links() {
    for upload in [false, true] {
        let f = Fixture::new();
        let (mut copy, item) = partial(&f, upload, false);
        copy.login = crate::sftp::Login::Password;
        assert!(!copy.has_partial());
        copy.login = crate::sftp::Login::Keys;
        let s = f.session();
        let lock = Checkpoint::open(Some(&copy), &copy.sources[0], true)
            .unwrap()
            .unwrap();
        assert!(run(&s, &copy).is_err());
        drop(lock);
        let other = f.0.join("displaced");
        fs::rename(&item, &other).unwrap();
        symlink(&other, &item).unwrap();
        let before = fs::read(&other).unwrap();
        assert!(run(&s, &copy).is_err());
        assert_eq!(fs::read(&other).unwrap(), before);
        assert_eq!(fs::read_link(&item).unwrap(), other);
        assert!(!paths(&f, upload).1.exists());
    }
}

#[test]
fn skip_compares_contents_and_ignores_neither_changed_bytes_nor_links() {
    for upload in [false, true] {
        let f = Fixture::new();
        let (source, dest) = paths(&f, upload);
        let s = f.session();
        fs::write(&source, b"abc").unwrap();
        fs::write(&dest, b"abc").unwrap();
        let mut copy = request(&f, upload, "file");
        copy.options.skip_identical = true;
        assert_eq!(run(&s, &copy).unwrap(), (0, 0, 1, 0));
        fs::write(&dest, b"abd").unwrap();
        assert_eq!(
            run(&s, &copy).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(&dest).unwrap(), b"abd");
        fs::remove_file(&dest).unwrap();
        symlink(&source, &dest).unwrap();
        assert!(run(&s, &copy).is_err());
        assert_eq!(fs::read_link(&dest).unwrap(), source);
        assert!(!copy.has_partial());
    }
}

#[test]
fn filters_prune_excluded_folders_and_do_not_create_empty_roots_or_conflicts() {
    for upload in [false, true] {
        let f = Fixture::new();
        let (source, dest) = paths(&f, upload);
        let s = f.session();
        fs::create_dir_all(source.join("folder/cache")).unwrap();
        fs::write(source.join("folder/cache/bad.txt"), b"private").unwrap();
        fs::write(source.join("folder/test.TXT"), b"text").unwrap();
        fs::write(source.join("folder/other.bin"), b"bin").unwrap();
        symlink("missing", source.join("folder/link")).unwrap();
        let mut copy = request(&f, upload, "file");
        copy.options = Options::new("", "file/", false, true).unwrap();
        assert_eq!(run(&s, &copy).unwrap(), (0, 0, 1, 0));
        assert!(!dest.exists());
        copy.options = Options::new("folder/*.txt", "cache/", false, true).unwrap();
        assert_eq!(run(&s, &copy).unwrap(), (4, 4, 3, 1));
        assert_eq!(fs::read(dest.join("folder/test.TXT")).unwrap(), b"text");
        assert!(!dest.join("folder/cache").exists());
        assert!(!dest.join("folder/other.bin").exists());
        copy.options = Options::new("*.md", "cache/", false, true).unwrap();
        assert_eq!(run(&s, &copy).unwrap(), (0, 0, 4, 0));
        assert!(!copy.has_partial());
    }
}

#[test]
fn plain_sftp_v3_restarts_upload_without_modifying_a_prior_handle() {
    let f = Fixture::new();
    let (copy, item) = partial(&f, true, false);
    let s = f.session();
    s.lock(&CLEANUP).unwrap().disable_copy_data();
    let old_link = f.0.join("old");
    fs::hard_link(&item, &old_link).unwrap();
    let prefix = fs::read(&old_link).unwrap();
    assert_eq!(run(&s, &copy).unwrap().3, 1);
    assert_eq!(fs::read(&old_link).unwrap(), prefix);
    let (source, dest) = paths(&f, true);
    assert_eq!(fs::read(source).unwrap(), fs::read(dest).unwrap());
}

#[test]
fn a_new_source_with_the_same_length_and_mtime_cannot_reuse_an_old_prefix() {
    for upload in [false, true] {
        let f = Fixture::new();
        let (copy, item) = partial(&f, upload, false);
        let before = fs::read(&item).unwrap();
        let (source, dest) = paths(&f, upload);
        let meta = fs::metadata(&source).unwrap();
        fs::write(&source, vec![77; meta.len() as usize]).unwrap();
        File::open(source)
            .unwrap()
            .set_modified(meta.modified().unwrap())
            .unwrap();
        assert!(run(&f.session(), &copy).is_err());
        assert_eq!(fs::read(item).unwrap(), before);
        assert!(!dest.exists());
    }
}

#[test]
fn verification_can_be_cancelled_and_repeated_from_a_complete_private_copy() {
    for upload in [false, true] {
        let f = Fixture::new();
        let s = f.session();
        let (source, dest) = paths(&f, upload);
        fs::write(&source, vec![55; CHUNK + 93]).unwrap();
        let copy = request(&f, upload, "file");
        let cancel = AtomicBool::new(false);
        let result = s.transfer_with_verification(
            &copy,
            &cancel,
            &AtomicBool::new(false),
            |_, _, _, _| {},
            |n, t| {
                assert!(n <= t);
                if n > 0 {
                    cancel.store(true, Ordering::Release);
                }
            },
        );
        assert!(result.is_err());
        assert!(cancel.load(Ordering::Acquire));
        assert!(copy.has_partial());
        assert!(!dest.exists());
        assert_eq!(run(&f.session(), &copy).unwrap().3, 1);
        assert_eq!(fs::read(source).unwrap(), fs::read(dest).unwrap());
        assert!(!copy.has_partial());
    }
}

#[test]
fn upload_rechecks_bytes_changed_during_a_verification_pause() {
    let f = Fixture::new();
    let (source, dest) = paths(&f, true);
    fs::write(&source, vec![8; CHUNK + 8]).unwrap();
    let s = f.session();
    let copy = request(&f, true, "file");
    let paused = AtomicBool::new(false);
    let mut modified = false;
    let result = s.transfer_with_verification(
        &copy,
        &CLEANUP,
        &paused,
        |_, _, _, _| {},
        |done, _| {
            if done > 0 && !modified {
                let item = fs::read_dir(&copy.remote)
                    .unwrap()
                    .next()
                    .unwrap()
                    .unwrap()
                    .path()
                    .join("item");
                let meta = fs::metadata(&item).unwrap();
                fs::write(&item, vec![9; meta.len() as usize]).unwrap();
                File::open(item)
                    .unwrap()
                    .set_modified(meta.modified().unwrap())
                    .unwrap();
                modified = true;
                paused.store(true, Ordering::Release);
            }
        },
    );
    assert!(modified && result.is_err());
    assert!(!dest.exists());
    assert!(copy.has_partial());
}

#[test]
fn worker_recovers_once_only_for_resumable_noninteractive_transfers() {
    use crate::operations::OperationJob;
    use crate::sftp::tests::local_server;
    use std::{
        process::Command,
        sync::{Arc, atomic::AtomicUsize},
        time::Instant,
    };

    for upload in [false, true] {
        for (resume, interactive) in [(true, false), (false, false), (true, true)] {
            let f = Fixture::new();
            let (source, dest) = paths(&f, upload);
            fs::write(&source, vec![61; CHUNK * 2 + 9]).unwrap();
            let mut copy = request(&f, upload, "file");
            copy.options.resume = resume;
            let mut client = f.session();
            let attempts = Arc::new(AtomicUsize::new(0));
            if interactive {
                copy.login = crate::sftp::Login::Password;
            } else {
                let count = attempts.clone();
                client.1 = Some(Arc::new(move || {
                    count.fetch_add(1, Ordering::Relaxed);
                    let mut command = Command::new(local_server());
                    command.env_clear();
                    Ok(command)
                }));
            }
            client.lock(&CLEANUP).unwrap().disconnect_after_data = true;
            let request = Arc::new(copy);
            let job = OperationJob::transfer(client, request.clone()).unwrap();
            let started = Instant::now();
            let state = loop {
                let state = job.snapshot();
                if state.finished {
                    break state;
                }
                assert!(
                    started.elapsed() < Duration::from_secs(12),
                    "worker stalled: {state:?}"
                );
                std::thread::sleep(Duration::from_millis(2));
            };
            let recovered = resume && !interactive;
            assert_eq!(attempts.load(Ordering::Relaxed), usize::from(recovered));
            assert_eq!(state.errors.is_empty(), recovered, "{state:?}");
            assert_eq!(state.published_items, usize::from(recovered));
            assert_eq!(request.has_partial(), resume && interactive);
            if recovered {
                assert_eq!(fs::read(dest).unwrap(), fs::read(source).unwrap());
            } else {
                assert!(!dest.exists());
            }
        }
    }
}

#[test]
fn manually_removed_private_stages_allow_a_fresh_copy() {
    for upload in [false, true] {
        let f = Fixture::new();
        let (copy, item) = partial(&f, upload, false);
        let stage = item.parent().unwrap().to_owned();
        fs::remove_file(item).unwrap();
        fs::remove_dir(stage).unwrap();
        assert_eq!(run(&f.session(), &copy).unwrap().3, 1);
        assert!(!copy.has_partial());
        let (source, dest) = paths(&f, upload);
        assert_eq!(fs::read(source).unwrap(), fs::read(dest).unwrap());
    }
}

#[test]
fn retry_does_not_wait_for_an_inherited_receipt_descriptor() {
    let f = Fixture::new();
    let (copy, _) = partial(&f, false, false);
    let lock = Checkpoint::open(Some(&copy), &copy.sources[0], true)
        .unwrap()
        .unwrap();
    let inherited = lock.duplicate_handle().unwrap();
    assert!(Checkpoint::open(Some(&copy), &copy.sources[0], true).is_err());
    drop(lock);
    assert_eq!(run(&f.session(), &copy).unwrap().3, 1);
    drop(inherited);
}
