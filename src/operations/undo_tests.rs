use super::*;

fn restore(job: &OperationJob, fixture: &Fixture) -> journal::Report {
    let mut batch = job.take_undo();
    assert!(batch.len() > 0);
    batch.apply_with(&AtomicBool::new(false), &fixture.trash())
}

#[test]
fn stress_transfer_and_restore_nested_tree() {
    let f = Fixture::new();
    let destination = f.directory("copy");
    let moved = f.directory("move");
    let source = f.directory("source");
    let mut files = Vec::new();
    for folder in 0..16 {
        let parent = PathBuf::from(format!("group {folder}"));
        fs::create_dir(source.join(&parent)).unwrap();
        for i in 0..64 {
            let path = parent.join(format!("document-{i}.txt"));
            let data = format!("group {folder} file {i}\n").repeat(i);
            fs::write(source.join(&path), &data).unwrap();
            files.push((path, data));
        }
    }
    let verify = |dir: &Path| {
        for (path, data) in &files {
            assert_eq!(fs::read(dir.join(path)).unwrap(), data.as_bytes());
        }
        assert_clean(dir);
    };
    let copy = f.start(
        OperationKind::Copy,
        vec![source.clone()],
        destination.clone(),
    );
    let result = finished(&copy);
    assert!(result.errors.is_empty(), "{result:?}");
    assert_eq!(
        result.completed_bytes,
        files.iter().map(|(_, d)| d.len() as u64).sum::<u64>()
    );
    let copied = destination.join("source");
    verify(&copied);
    let relocate = f.start(OperationKind::Move, vec![copied.clone()], moved.clone());
    assert!(finished(&relocate).errors.is_empty());
    assert!(!copied.exists());
    let target = moved.join("source");
    verify(&target);
    let trash = f.start(OperationKind::Trash, vec![target.clone()], PathBuf::new());
    assert!(finished(&trash).errors.is_empty());
    assert!(!target.exists());
    for (job, dir) in [(&trash, &target), (&relocate, &copied), (&copy, &source)] {
        let report = restore(job, &f);
        assert!(report.error.is_none(), "{:?}", report.error);
        assert_eq!(report.count, 1);
        verify(dir);
    }
    for dir in [destination, moved] {
        assert!(fs::read_dir(dir).unwrap().next().is_none());
    }
}

#[test]
fn undo_copy_keeps_original_and_recycles_only_the_final_name() {
    let f = Fixture::new();
    let dir = f.directory("dir");
    let path = dir.join("item.txt");
    fs::write(&path, "source").unwrap();
    let job = f.start(OperationKind::PasteCopy, vec![path.clone()], dir.clone());
    assert!(finished(&job).errors.is_empty());
    assert_eq!(restore(&job, &f).count, 1);
    assert_eq!(fs::read_to_string(path).unwrap(), "source");
    assert!(!dir.join("item (2).txt").exists());
    assert_eq!(
        fs::read_to_string(f.path("trash/item (2).txt")).unwrap(),
        "source"
    );
    assert_clean(&dir);
}

#[test]
fn undo_created_folder_refuses_new_content() {
    let f = Fixture::new();
    let path = f.path("folder");
    let job = f.start(OperationKind::CreateDirectory, vec![], path.clone());
    assert!(finished(&job).errors.is_empty());
    fs::write(path.join("user"), "mine").unwrap();
    let result = restore(&job, &f);
    assert!(result.error.is_some());
    assert_eq!(result.count, 0);
    assert_eq!(fs::read_to_string(path.join("user")).unwrap(), "mine");
    let empty = f.path("empty");
    let job = f.start(OperationKind::CreateDirectory, vec![], empty.clone());
    assert!(finished(&job).errors.is_empty());
    assert_eq!(restore(&job, &f).count, 1);
    assert!(!empty.exists());
    assert!(f.path("trash/empty").is_dir());
}

#[test]
fn undo_preflight_blocks_a_whole_batch_when_nested_file_changed() {
    let f = Fixture::new();
    let dest = f.directory("dest");
    let nested = f.directory("dir/nested");
    fs::write(nested.join("item"), "source").unwrap();
    fs::write(f.path("another"), "keep").unwrap();
    let job = f.start(
        OperationKind::Copy,
        vec![f.path("dir"), f.path("another")],
        dest.clone(),
    );
    assert!(finished(&job).errors.is_empty());
    fs::write(dest.join("dir/nested/item"), "user edit").unwrap();
    let result = restore(&job, &f);
    assert!(result.error.is_some());
    assert_eq!(result.count, 0);
    assert_eq!(
        fs::read_to_string(dest.join("dir/nested/item")).unwrap(),
        "user edit"
    );
    assert!(dest.join("another").exists());
}

#[test]
fn undo_move_and_replace_restores_both_names() {
    for kind in [OperationKind::Copy, OperationKind::Move] {
        let f = Fixture::new();
        let dest = f.directory("dest");
        let from = f.path("item");
        let to = dest.join("item");
        fs::write(&from, "new").unwrap();
        fs::write(&to, "old").unwrap();
        let job = f.start(kind, vec![from.clone()], dest.clone());
        wait_for(&job, |s| s.conflict.is_some());
        job.resolve(ConflictChoice::Replace);
        assert!(finished(&job).errors.is_empty());
        assert_eq!(fs::read_to_string(&to).unwrap(), "new");
        let report = restore(&job, &f);
        assert!(report.error.is_none(), "{:?}", report.error);
        assert_eq!(report.count, 1);
        assert_eq!(fs::read_to_string(to).unwrap(), "old");
        assert_eq!(fs::read_to_string(from).unwrap(), "new");
        assert_clean(&dest);
    }
}

#[test]
fn undo_trash_and_rename_will_not_overwrite_a_recreated_original() {
    let f = Fixture::new();
    let original = f.path("item");
    fs::write(&original, "original").unwrap();
    let fp = fingerprint(&original).unwrap();
    let id = (fp.device, fp.inode);
    let renamed = rename_in_place(&original, "renamed", id).unwrap();
    let mut rename = journal::Batch::renamed(&original, &renamed, id);
    let job = f.start(OperationKind::Trash, vec![renamed.clone()], PathBuf::new());
    assert!(finished(&job).errors.is_empty());
    let mut trashed = job.take_undo();
    let cancel = AtomicBool::new(false);
    for (batch, path) in [(&mut trashed, &renamed), (&mut rename, &original)] {
        fs::write(path, "someone else").unwrap();
        assert_eq!(batch.apply_with(&cancel, &f.trash()).count, 0);
        assert_eq!(fs::read_to_string(path).unwrap(), "someone else");
        fs::rename(
            path,
            f.path("other").with_extension(path.file_name().unwrap()),
        )
        .unwrap();
        assert_eq!(batch.apply_with(&cancel, &f.trash()).count, 1);
        assert_eq!(fs::read_to_string(path).unwrap(), "original");
    }
}

#[test]
fn undo_recycles_directory_tree_and_never_follows_its_links() {
    let f = Fixture::new();
    let dest = f.directory("dest");
    let source = f.directory("tree/nested");
    fs::write(f.path("external"), "outside").unwrap();
    symlink(f.path("external"), source.join("link")).unwrap();
    let job = f.start(OperationKind::Copy, vec![f.path("tree")], dest.clone());
    assert!(finished(&job).errors.is_empty());
    fs::write(f.path("external"), "edited outside").unwrap();
    let report = restore(&job, &f);
    assert!(report.error.is_none(), "{:?}", report.error);
    assert_eq!(report.count, 1);
    assert_eq!(
        fs::read_to_string(f.path("external")).unwrap(),
        "edited outside"
    );
    assert!(f.path("trash/tree/nested/link").is_symlink());
}

#[test]
fn undo_rolls_back_replacement_if_recycling_fails() {
    let f = Fixture::new();
    let dest = f.directory("dest");
    fs::write(f.path("item"), "new").unwrap();
    fs::write(dest.join("item"), "old").unwrap();
    let job = f.start(OperationKind::Copy, vec![f.path("item")], dest.clone());
    wait_for(&job, |s| s.conflict.is_some());
    job.resolve(ConflictChoice::Replace);
    assert!(finished(&job).errors.is_empty());
    let failure: TrashHandler = Arc::new(|_, _| Err(io::Error::other("no trash")));
    let mut batch = job.take_undo();
    let report = batch.apply_with(&AtomicBool::new(false), &failure);
    assert!(report.error.is_some());
    assert_eq!(fs::read_to_string(dest.join("item")).unwrap(), "new");
    assert_eq!(fs::read_to_string(f.path("trash/item")).unwrap(), "old");
    assert_clean(&dest);
}

#[test]
fn cancel_during_second_move_keeps_first_move_undoable() {
    let f = Fixture::new();
    let dir = f.directory("destination");
    let first = f.path("first");
    let second = f.path("second");
    fs::write(&first, b"one").unwrap();
    fs::write(&second, b"two").unwrap();
    fs::write(dir.join("second"), b"keep").unwrap();
    let job = f.start(
        OperationKind::Move,
        vec![first.clone(), second.clone()],
        dir.clone(),
    );
    let pending = wait_for(&job, |s| s.conflict.is_some() || s.finished);
    assert_eq!(pending.moved_items, 1);
    assert!(pending.conflict.is_some());
    job.cancel();
    let result = finished(&job);
    assert!(result.cancelled && result.can_undo);
    assert_eq!(fs::read(dir.join("first")).unwrap(), b"one");
    assert!(!first.exists());
    assert_eq!(restore(&job, &f).count, 1);
    assert_eq!(fs::read(&first).unwrap(), b"one");
    assert_eq!(fs::read(&second).unwrap(), b"two");
    assert_eq!(fs::read(dir.join("second")).unwrap(), b"keep");
    assert!(!dir.join("first").exists());
    assert_clean(&dir);
}

#[test]
fn replacing_an_earlier_publication_does_not_offer_an_impossible_undo() {
    for kind in [OperationKind::Copy, OperationKind::Move] {
        let f = Fixture::new();
        let first = f.directory("one").join("item");
        let second = f.directory("two").join("item");
        fs::write(&first, b"first").unwrap();
        fs::write(&second, b"second").unwrap();
        let dest = f.directory("destination");
        let older = f.start(OperationKind::CreateDirectory, vec![], f.path("older"));
        assert!(finished(&older).can_undo);
        let mut history = crate::undo::History::default();
        history.push(older.take_undo(),true).unwrap();
        assert!(history.available());

        let job = f.start(kind, vec![first, second], dest.clone());
        wait_for(&job, |s| s.conflict.is_some());
        job.resolve(ConflictChoice::Replace);
        let result = finished(&job);
        assert_eq!(result.errors,[crate::tr::file_fixes::UNDO_MISSING.get()]);
        assert!(!result.can_undo);
        let batch = job.take_undo();
        assert!(batch.unavailable());
        assert!(history.push(batch,true).is_err());
        assert!(history.available());
        assert!(history.activity_id().is_none());
        assert!(f.path("older").exists());
        assert_eq!(fs::read(dest.join("item")).unwrap(), b"second");
        assert_eq!(fs::read(f.path("trash/item")).unwrap(), b"first");
    }
}

#[test]
fn replacing_a_case_alias_also_disables_undo_on_insensitive_volumes() {
    let f = Fixture::new();
    let first = f.directory("one").join("stuff");
    let second = f.directory("two").join("STUFF");
    fs::write(&first, b"initial").unwrap();
    if !first.with_file_name("STUFF").exists() {
        return; // A case-sensitive volume keeps the two publications distinct.
    }
    fs::write(&second, b"replacement").unwrap();
    let dest = f.directory("dest");
    let job = f.start(OperationKind::Copy, vec![first, second], dest.clone());
    wait_for(&job, |s| s.conflict.is_some());
    job.resolve(ConflictChoice::Replace);
    let result = finished(&job);
    assert_eq!(result.errors,[crate::tr::file_fixes::UNDO_MISSING.get()]);
    assert!(!result.can_undo);
    assert_eq!(fs::read(dest.join("STUFF")).unwrap(), b"replacement");
    assert_eq!(fs::read(f.path("trash/stuff")).unwrap(), b"initial");
}

#[test]
fn large_selections_capture_cached_identities_by_path_and_reject_missing_rows() {
    let f = Fixture::new();
    let dir = f.directory("sources");
    let paths = (0..20)
        .map(|i| {
            let path = dir.join(format!("f{i}"));
            fs::write(&path, "original").unwrap();
            path
        })
        .collect::<Vec<_>>();
    let mut tab = crate::app::Tab::new(0, dir.clone());
    tab.entries = crate::files::read_directory(&dir, false).unwrap().into();
    let original = recorded_ids(&paths);
    fs::rename(&paths[0], f.path("earlier")).unwrap();
    fs::write(&paths[0], "replacement").unwrap();
    assert_eq!(
        crate::workflow::selected_ids(&tab, &paths).unwrap(),
        original
    );
    std::sync::Arc::make_mut(&mut tab.entries).pop();
    assert!(crate::workflow::selected_ids(&tab, &paths).is_err());
}

#[test]
fn failed_trash_that_swaps_the_held_item_cannot_undo_a_successful_restore() {
    let f = Fixture::new();
    let dest = f.directory("dest");
    fs::write(f.path("item"), b"new").unwrap();
    fs::write(dest.join("item"), b"old").unwrap();
    let job = f.start(OperationKind::Copy, vec![f.path("item")], dest.clone());
    wait_for(&job, |s| s.conflict.is_some());
    job.resolve(ConflictChoice::Replace);
    assert!(finished(&job).errors.is_empty());
    let saved = f.path("other");
    let failure: TrashHandler = Arc::new(move |held, _| {
        fs::rename(held, &saved)?;
        fs::write(held, b"unrelated")?;
        Err(io::Error::other("simulated failure after rename"))
    });
    let report = job
        .take_undo()
        .apply_with(&AtomicBool::new(false), &failure);
    assert!(report.error.is_some());
    assert_eq!(fs::read(dest.join("item")).unwrap(), b"old");
    assert_eq!(fs::read(f.path("other")).unwrap(), b"new");
    let dir = fs::read_dir(&dest)
        .unwrap()
        .flatten()
        .find(|e| e.path().is_dir())
        .unwrap();
    assert_eq!(fs::read(dir.path().join("item")).unwrap(), b"unrelated");
}
