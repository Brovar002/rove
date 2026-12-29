use super::engine::{Diff, Endpoint, Model};
use crate::{
    app::Tab,
    files,
    remote::RemoteTab,
    sftp::{
        Login, Sftp,
        tests::{Fixture, disconnect},
    },
};
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::Path;
use std::sync::atomic::AtomicBool;

static GO: AtomicBool = AtomicBool::new(false);

fn panel(root: &Path, client: Option<Sftp>) -> Tab {
    let mut tab = Tab::new(1, root.to_path_buf());
    let entries = if let Some(client) = client {
        let (directory, entries) = client.list(root, &GO).unwrap();
        RemoteTab::install(
            &mut tab,
            client,
            "test.invalid".into(),
            Login::Password,
            directory,
        );
        entries
    } else {
        files::read_directory(root, true).unwrap()
    };
    tab.replace_entries(entries);
    tab.cursor = Some(0);
    tab
}

fn fixture(files: [&[u8]; 2], servers: [bool; 2]) -> (Fixture, [Endpoint; 2]) {
    let f = Fixture::new();
    let tabs: [Tab; 2] = std::array::from_fn(|i| {
        let root = f.0.join(["local", "remote"][i]);
        fs::write(root.join("example.txt"), files[i]).unwrap();
        panel(&root, servers[i].then(|| f.session()))
    });
    let pair = Endpoint::pair(&tabs[0], &tabs[1]).unwrap();
    (f, pair)
}

#[test]
fn aligned_changes_include_insertions_and_deletions() {
    let diff = Diff::compare(["a\nold\nz\n", "new\na\nz\n"], &GO).unwrap();
    assert_eq!(diff.rows.len(), 4);
    assert_eq!(diff.changes.len(), 2);
    assert_eq!(diff.rows[0].index, [None, Some(0)]);
    assert_eq!(diff.rows[1].index, [Some(0), Some(1)]);
    assert_eq!(diff.rows[2].index, [Some(1), None]);
    assert_eq!(diff.changes[0].start, 0);
    assert_eq!(diff.changes[1].lines, [1..2, 2..2]);
}

#[test]
fn choosing_one_change_preserves_unrelated_differences_bom_and_unterminated_lines() {
    let left = "один\r\nновое\r\nтот же\r\nx".as_bytes();
    let right = "\u{feff}один\r\nстарое\r\nтот же\r\ny".as_bytes();
    let (f, pair) = fixture([left, right], [false, false]);
    let model = Model::load(&pair, true, &GO).unwrap();
    assert_eq!(model.diff.changes.len(), 2);
    let merged = model.apply(&pair, 0, 1, false, &GO).unwrap();
    assert_eq!(merged.diff.changes.len(), 1);
    let dst = f.0.join("remote/example.txt");
    assert_eq!(
        fs::read_to_string(&dst).unwrap(),
        "\u{feff}один\r\nновое\r\nтот же\r\ny"
    );
    assert_eq!(fs::read(f.0.join("local/example.txt")).unwrap(), left);
    let reverted = merged.apply(&pair, 0, 1, true, &GO).unwrap();
    assert_eq!(fs::read(&dst).unwrap(), right);
    assert!(reverted.undo.is_none());
    assert_eq!(reverted.diff.changes.len(), 2);
}

#[test]
fn insert_delete_and_undo_work_in_both_directions_even_for_empty_files() {
    for content in [
        ["", "a\n"],
        ["a\nb\nc\n", "a\nc\n"],
        ["no ending", "no ending\n"],
        ["a\r\n", "a\n"],
    ] {
        for target in 0..2 {
            let (f, pair) = fixture(content.map(str::as_bytes), [false, false]);
            let current = Model::load(&pair, true, &GO).unwrap();
            assert_eq!(current.diff.changes.len(), 1);
            let accepted = current.apply(&pair, 0, target, false, &GO).unwrap();
            let path = f.0.join(["local", "remote"][target]).join("example.txt");
            assert!(accepted.diff.changes.is_empty());
            assert_eq!(fs::read_to_string(&path).unwrap(), content[1 - target]);
            accepted.apply(&pair, 0, target, true, &GO).unwrap();
            assert_eq!(fs::read_to_string(&path).unwrap(), content[target]);
        }
    }
}

#[test]
fn any_stale_side_blocks_writes_and_undo_even_if_size_and_mtime_match() {
    for target in [0, 1] {
        for changed in [0, 1] {
            let (f, pair) = fixture([b"abc", b"xyz"], [false, true]);
            let model = Model::load(&pair, true, &GO).unwrap();
            let path = f.0.join(["local", "remote"][changed]).join("example.txt");
            let modify = || {
                let before = fs::metadata(&path).unwrap().modified().unwrap();
                fs::write(&path, b"new").unwrap();
                fs::File::options()
                    .write(true)
                    .open(&path)
                    .unwrap()
                    .set_modified(before)
                    .unwrap();
            };
            let target_path = f.0.join(["local", "remote"][target]).join("example.txt");
            modify();
            let expected = fs::read(&target_path).unwrap();
            assert!(model.apply(&pair, 0, target, false, &GO).is_err());
            assert_eq!(fs::read(&target_path).unwrap(), expected);
            fs::write(&path, [b"abc", b"xyz"][changed]).unwrap();
            let model = Model::load(&pair, false, &GO)
                .unwrap()
                .apply(&pair, 0, target, false, &GO)
                .unwrap();
            modify();
            let expected = fs::read(&target_path).unwrap();
            assert!(model.apply(&pair, 0, target, true, &GO).is_err());
            assert_eq!(fs::read(&target_path).unwrap(), expected);
        }
    }
}

#[test]
fn sftp_applies_and_undoes_one_chunk_with_a_backup_and_keeps_permissions() {
    for servers in [[false, true], [true, false], [true, true]] {
        let (f, pair) = fixture([b"a\nb\nc\nd\n", b"a\nB\nc\nD\n"], servers);
        let target = usize::from(servers[1]);
        let dir = f.0.join(["local", "remote"][target]);
        let out = dir.join("example.txt");
        fs::set_permissions(&out, fs::Permissions::from_mode(0o640)).unwrap();
        let original = fs::read(&out).unwrap();
        let model = Model::load(&pair, true, &GO).unwrap();
        let result = model.apply(&pair, 1, target, false, &GO).unwrap();
        assert_eq!(result.diff.changes.len(), 1);
        assert!(
            result
                .backup
                .as_ref()
                .unwrap()
                .starts_with("sftp://test.invalid/")
        );
        let backup = result.docs[target].backup().unwrap();
        assert_eq!(fs::read(backup).unwrap(), original);
        assert_eq!(fs::metadata(&out).unwrap().mode() & 0o777, 0o640);
        assert_eq!(
            fs::read(&out).unwrap(),
            [b"a\nb\nc\nD\n", b"a\nB\nc\nd\n"][target]
        );
        result.apply(&pair, 0, target, true, &GO).unwrap();
        assert_eq!(fs::read(&out).unwrap(), original);
    }
}

#[test]
fn read_only_is_a_source_and_never_a_destination() {
    for remote in [false, true] {
        let (f, pair) = fixture([b"one", b"two"], [remote, false]);
        let left = f.0.join("local/example.txt");
        fs::set_permissions(&left, fs::Permissions::from_mode(0o444)).unwrap();
        let model = Model::load(&pair, true, &GO).unwrap();
        assert!(!model.docs[0].writable());
        assert!(model.apply(&pair, 0, 0, false, &GO).is_err());
        assert_eq!(fs::read(&left).unwrap(), b"one");
        assert!(model.apply(&pair, 0, 1, false, &GO).is_ok());
        assert_eq!(fs::read(f.0.join("remote/example.txt")).unwrap(), b"one");
    }
}

#[test]
fn marked_file_takes_precedence_and_ambiguous_stale_or_identical_selections_fail() {
    for remote in [false, true] {
        let f = Fixture::new();
        let root = f.0.join("local");
        fs::write(root.join("a"), b"a").unwrap();
        fs::write(root.join("b"), b"b").unwrap();
        let mut tab = panel(&root, remote.then(|| f.session()));
        tab.mark_row(1);
        assert_eq!(Endpoint::from_tab(&tab).unwrap().name(), "b");
        assert!(Endpoint::pair(&tab, &tab).is_err());
        tab.mark_row(0);
        assert!(Endpoint::from_tab(&tab).is_err());
        tab.clear_selection();
        tab.cursor = None;
        assert!(Endpoint::from_tab(&tab).is_err());
        tab.cursor = Some(0);
        tab.dirty = true;
        assert!(Endpoint::from_tab(&tab).is_err());
    }
}

#[test]
fn cancellation_and_lost_transport_leave_both_originals_in_place() {
    let f = Fixture::new();
    let source = f.0.join("local");
    let dest = f.0.join("remote");
    fs::write(source.join("a"), b"x").unwrap();
    fs::write(dest.join("a"), b"y").unwrap();
    let client = f.session();
    let pair = Endpoint::pair(&panel(&source, None), &panel(&dest, Some(client.clone()))).unwrap();
    let stop = AtomicBool::new(true);
    assert!(Model::load(&pair, true, &stop).is_err());
    let model = Model::load(&pair, true, &GO).unwrap();
    assert!(model.apply(&pair, 0, 1, false, &stop).is_err());
    disconnect(&client);
    assert!(model.apply(&pair, 0, 1, false, &GO).is_err());
    assert!(model.apply(&pair, 0, 0, false, &GO).is_err());
    assert_eq!(fs::read(source.join("a")).unwrap(), b"x");
    assert_eq!(fs::read(dest.join("a")).unwrap(), b"y");
}

#[test]
fn binary_invalid_utf8_symlinks_and_excessive_text_are_rejected() {
    let cancel = AtomicBool::new(true);
    assert!(Diff::compare(["", ""], &cancel).is_err());
    assert!(Diff::compare([&"\n".repeat(65_537), ""], &GO).is_err());
    assert!(Diff::compare(["", &"q".repeat(65_537)], &GO).is_err());
    for bytes in [b"ab\0c".as_slice(), b"\xff\x01".as_slice()] {
        let (_f, pair) = fixture([bytes, b"text"], [false, false]);
        assert!(Model::load(&pair, true, &GO).is_err());
    }
    let (f, pair) = fixture([b"ref", b"destination"], [false, false]);
    let file = f.0.join("remote/example.txt");
    fs::rename(&file, f.0.join("dest/held")).unwrap();
    symlink(f.0.join("dest/held"), &file).unwrap();
    assert!(Model::load(&pair, true, &GO).is_err());
    assert_eq!(fs::read(file).unwrap(), b"destination");
}

#[test]
fn refresh_and_undo_follow_the_original_block_even_when_the_count_changes() {
    let (_f, pair) = fixture(
        [b"first\nsame\none\ntwo\nend\n", b"old\nsame\nthree\nend\n"],
        [false, false],
    );
    let before = Model::load(&pair, true, &GO).unwrap();
    let merged = before.apply(&pair, 1, 1, false, &GO).unwrap();
    let undo = merged.undo.as_ref().unwrap();
    assert_eq!(undo.original, 2..3);
    assert_eq!(undo.written, 2..4);
    assert_eq!(merged.diff.changes.len(), 1);
    let restored = merged.apply(&pair, 0, 1, true, &GO).unwrap();
    assert_eq!(restored.diff.nearest(undo.row), 1);
    assert_eq!(restored.diff.nearest(usize::MAX), 1);
    assert_eq!(restored.diff.nearest(0), 0);
    assert_eq!(Diff::compare(["", ""], &GO).unwrap().nearest(9), 0);
}
