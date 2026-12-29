use super::*;

fn run(f: &Fixture, kind: OperationKind, source: &Path, options: Options) -> OperationJob {
    let sources = vec![source.to_owned()];
    let destination = f.directory("destination");
    let request = OperationRequest {
        source_ids: Some(recorded_ids(&sources)),
        kind,
        archive: None,
        sources,
        destination,
    };
    OperationJob::start_guarded(request, None, options, f.trash()).unwrap()
}

fn done(job: &OperationJob) -> OperationSnapshot {
    // resolve_conflict wakes the worker. Its current snapshot may still
    // show the answered prompt until the worker consumes that decision.
    let snapshot = finished(job);
    assert!(
        !snapshot.cancelled && snapshot.errors.is_empty(),
        "{snapshot:?}"
    );
    assert_eq!(snapshot.completed_items, snapshot.total_items);
    snapshot
}

fn undo(f: &Fixture, job: &OperationJob) {
    let mut batch = job.take_undo();
    assert!(batch.len() > 0);
    let report = batch.apply_with(&AtomicBool::new(false), &f.trash());
    assert!(report.error.is_none(), "{:?}", report.error);
}

#[test]
fn masked_merge_never_removes_excluded_entries_or_existing_siblings() {
    for kind in [OperationKind::Copy, OperationKind::Move] {
        let f = Fixture::new();
        let root = f.directory("photos");
        f.directory("photos/2025/cache");
        f.directory("photos/work");
        f.directory("destination/photos");
        fs::write(root.join("2025/shot.JPG"), b"image").unwrap();
        fs::write(root.join("2025/cache/temp.jpg"), b"local").unwrap();
        fs::write(root.join("work/note.md"), b"text").unwrap();
        fs::write(f.path("destination/photos/old.jpg"), b"retained").unwrap();
        let job = run(
            &f,
            kind,
            &root,
            Options::new("*.jpg", "cache/", false, false).unwrap(),
        );
        let snapshot = done(&job);
        assert!(snapshot.can_undo);
        assert_eq!(snapshot.skipped_items, 2);
        assert_eq!(
            snapshot.moved_items,
            usize::from(kind == OperationKind::Move)
        );
        assert_eq!(snapshot.completed_bytes, 5);
        assert_eq!(
            fs::read(f.path("destination/photos/2025/shot.JPG")).unwrap(),
            b"image"
        );
        assert_eq!(
            root.join("2025/shot.JPG").exists(),
            kind == OperationKind::Copy
        );
        assert_eq!(
            fs::read(root.join("2025/cache/temp.jpg")).unwrap(),
            b"local"
        );
        assert_eq!(fs::read(root.join("work/note.md")).unwrap(), b"text");
        assert!(!f.path("destination/photos/2025/cache").exists());
        assert!(!f.path("destination/photos/work").exists());
        undo(&f, &job);
        assert_eq!(fs::read(root.join("2025/shot.JPG")).unwrap(), b"image");
        assert_eq!(
            fs::read(f.path("destination/photos/old.jpg")).unwrap(),
            b"retained"
        );
        assert!(!f.path("destination/photos/2025").exists());
    }
}

#[test]
fn filtered_move_with_no_matches_creates_nothing_and_preserves_every_source() {
    let f = Fixture::new();
    let root = f.directory("src");
    let original = root.join("report.txt");
    fs::write(&original, b"untouched").unwrap();
    for path in [&root, &original] {
        let job = run(
            &f,
            OperationKind::Move,
            path,
            Options::new("*.rs", "", false, false).unwrap(),
        );
        let snapshot = done(&job);
        assert_eq!(snapshot.skipped_items, 1);
        assert!(!snapshot.can_undo);
        assert_eq!(snapshot.published_items, 0);
        assert!(
            fs::read_dir(f.path("destination"))
                .unwrap()
                .next()
                .is_none()
        );
        assert_eq!(fs::read(&original).unwrap(), b"untouched");
    }
}

#[test]
fn equal_size_and_mtime_is_not_a_content_comparison() {
    let f = Fixture::new();
    let root = f.directory("src");
    let dest = f.directory("destination/src");
    for name in ["a.txt", "b.txt"] {
        fs::write(root.join(name), b"same").unwrap();
        fs::write(
            dest.join(name),
            if name == "a.txt" { b"same" } else { b"diff" },
        )
        .unwrap();
        let time = fs::metadata(root.join(name)).unwrap().modified().unwrap();
        fs::File::options()
            .write(true)
            .open(dest.join(name))
            .unwrap()
            .set_modified(time)
            .unwrap();
    }
    let job = run(
        &f,
        OperationKind::Move,
        &root,
        Options::new("", "", true, true).unwrap(),
    );
    let snapshot = wait_for(&job, |s| s.conflict.is_some() || s.finished);
    let conflict = snapshot.conflict.unwrap();
    assert_eq!(conflict.target, dest.join("b.txt").canonicalize().unwrap());
    job.resolve_conflict(conflict.id, ConflictChoice::Replace);
    let snapshot = done(&job);
    assert_eq!(snapshot.skipped_items, 1);
    assert_eq!(snapshot.moved_items, 1);
    assert_eq!(fs::read(root.join("a.txt")).unwrap(), b"same");
    assert_eq!(fs::read(dest.join("b.txt")).unwrap(), b"same");
    undo(&f, &job);
    assert_eq!(fs::read(root.join("b.txt")).unwrap(), b"same");
    assert_eq!(fs::read(dest.join("b.txt")).unwrap(), b"diff");
}

#[test]
fn filtered_copy_preserves_links_without_following_them() {
    let f = Fixture::new();
    let root = f.directory("src");
    symlink("../absent", root.join("alias")).unwrap();
    let job = run(
        &f,
        OperationKind::Copy,
        &root,
        Options::new("alias", "", true, true).unwrap(),
    );
    done(&job);
    assert_eq!(
        fs::read_link(f.path("destination/src/alias")).unwrap(),
        Path::new("../absent")
    );
    undo(&f, &job);
    assert!(!f.path("destination/src").exists());
}

#[test]
fn merge_refuses_a_directory_symlink_on_either_platform() {
    let f = Fixture::new();
    let root = f.directory("src");
    let other = f.directory("not-a-target");
    let child = f.directory("src/sub").join("file");
    fs::write(&child, b"private").unwrap();
    symlink(&other, f.directory("destination/src").join("sub")).unwrap();
    let job = run(
        &f,
        OperationKind::Move,
        &root,
        Options::new("*", "", false, false).unwrap(),
    );
    assert!(!finished(&job).errors.is_empty());
    assert_eq!(fs::read(child).unwrap(), b"private");
    assert!(!other.join("file").exists());
}

#[test]
fn reverting_a_merged_copy_keeps_later_additions() {
    let f = Fixture::new();
    let root = f.directory("src");
    fs::write(root.join("file"), b"copied").unwrap();
    let job = run(
        &f,
        OperationKind::Copy,
        &root,
        Options::new("*", "", false, true).unwrap(),
    );
    done(&job);
    let addition = f.path("destination/src/other");
    fs::write(&addition, b"later").unwrap();
    undo(&f, &job);
    assert_eq!(fs::read(addition).unwrap(), b"later");
    assert!(!f.path("destination/src/file").exists());
}

#[test]
fn resume_preserves_mode_mtime_and_contents_for_regular_and_empty_files() {
    for data in [vec![], vec![3u8; 800_000]] {
        let f = Fixture::new();
        let source = f.path("original");
        fs::write(&source, &data).unwrap();
        fs::set_permissions(&source, fs::Permissions::from_mode(0o750)).unwrap();
        fs::File::open(&source)
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs(1_500_000_000))
            .unwrap();
        copy::tests::set_attribute(&source);
        let original = fingerprint(&source).unwrap();
        let job = run(
            &f,
            OperationKind::Copy,
            &source,
            Options::new("", "", false, true).unwrap(),
        );
        let snapshot = done(&job);
        assert_eq!(snapshot.completed_bytes, data.len() as u64);
        let target = f.path("destination/original");
        let saved = fingerprint(&target).unwrap();
        assert_eq!(
            (saved.mode, saved.modified),
            (original.mode, original.modified)
        );
        copy::tests::assert_attribute(&target);
        assert_eq!(fs::read(target).unwrap(), data);
        assert_clean(&f.path("destination"));
        undo(&f, &job);
    }
}

#[test]
fn resume_never_claims_an_unregistered_partial() {
    let f = Fixture::new();
    let source = f.path("new");
    fs::write(&source, b"new contents").unwrap();
    let unknown = f
        .directory("destination/.rove-operation-1-2-3")
        .join("incoming");
    fs::write(&unknown, b"foreign").unwrap();
    let job = run(
        &f,
        OperationKind::Copy,
        &source,
        Options::new("", "", false, true).unwrap(),
    );
    done(&job);
    assert_eq!(fs::read(unknown).unwrap(), b"foreign");
    assert_eq!(
        fs::read(f.path("destination/new")).unwrap(),
        b"new contents"
    );
}

#[test]
fn cancel_during_pause_keeps_a_private_prefix_that_a_new_job_can_finish() {
    let f = Fixture::new();
    let source = f.path("large");
    fs::write(&source, vec![27u8; 800_000]).unwrap();
    let destination = f.directory("destination");
    let request = OperationRequest {
        kind: OperationKind::Copy,
        archive: None,
        source_ids: None,
        sources: vec![source.clone()],
        destination: destination.clone(),
    };
    let start = || {
        let request = request.clone();
        let trash = f.trash();
        OperationJob::spawn(1, move |worker| {
            resume::PAUSE_BLOCK.set(true);
            execute(
                request,
                None,
                worker,
                &trash,
                &Options::new("", "", false, true).unwrap(),
            )
        })
        .unwrap()
    };
    let job = start();
    let paused = wait_for(&job, |s| s.pause == Pause::Paused || s.finished);
    assert_eq!(paused.pause, Pause::Paused);
    assert!(paused.completed_bytes > 0 && paused.completed_bytes < 800_000);
    job.cancel();
    let cancelled = finished(&job);
    assert!(cancelled.cancelled && cancelled.errors.is_empty());
    assert!(cancelled.detail.is_some());
    assert!(!destination.join("large").exists());
    let prefix = fs::read_dir(&destination)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
        .join("incoming");
    let before = fs::metadata(&prefix).unwrap();
    assert_eq!(before.mode() & 0o077, 0);
    assert_eq!(before.len(), paused.completed_bytes);
    let next = start();
    let again = wait_for(&next, |s| s.pause == Pause::Paused || s.finished);
    assert_eq!(again.pause, Pause::Paused);
    assert!(again.completed_bytes > paused.completed_bytes);
    next.toggle_pause();
    done(&next);
    let target = destination.join("large");
    assert_eq!(fs::metadata(&target).unwrap().ino(), before.ino());
    assert_eq!(fs::read(target).unwrap(), fs::read(source).unwrap());
    assert_clean(&destination);
}

#[test]
fn unfiltered_move_with_resume_still_renames_whole_trees() {
    let f = Fixture::new();
    let source = f.directory("tree");
    fs::write(source.join("a"), b"first").unwrap();
    let before = fingerprint(&source).unwrap();
    let job = run(
        &f,
        OperationKind::Move,
        &source,
        Options::new("", "", true, true).unwrap(),
    );
    let snapshot = done(&job);
    assert_eq!(snapshot.moved_items, 1);
    assert!(!source.exists());
    assert!(before.same_object(&fingerprint(&f.path("destination/tree")).unwrap()));
    undo(&f, &job);
    assert_eq!(fs::read(source.join("a")).unwrap(), b"first");
}

#[test]
fn replacing_a_merge_parent_during_a_conflict_keeps_both_trees() {
    for replace_source in [false, true] {
        let f = Fixture::new();
        let root = f.directory("src");
        let target = f.directory("destination/src");
        fs::write(root.join("a"), b"from").unwrap();
        fs::write(target.join("a"), b"to").unwrap();
        let job = run(
            &f,
            OperationKind::Move,
            &root,
            Options::new("*", "", true, true).unwrap(),
        );
        let waiting = wait_for(&job, |s| s.conflict.is_some() || s.finished);
        let swap = if replace_source { &root } else { &target };
        fs::rename(swap, f.path("held")).unwrap();
        symlink(f.path("held"), swap).unwrap();
        job.resolve_conflict(waiting.conflict.unwrap().id, ConflictChoice::Replace);
        let result = finished(&job);
        assert!(!result.errors.is_empty(), "{result:?}");
        assert_eq!(fs::read(root.join("a")).unwrap(), b"from");
        assert_eq!(fs::read(target.join("a")).unwrap(), b"to");
        assert_eq!(result.published_items, 0);
    }
}
