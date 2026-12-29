use super::*;
use crate::sftp::tests::Fixture;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;

fn snapshot(f: &Fixture) -> Snapshot {
    Snapshot::scan(
        f.session(),
        f.0.join("local"),
        f.0.join("remote"),
        false,
        &AtomicBool::new(false),
        |_| {},
    )
    .unwrap()
}

fn row(table: &Table, path: &str) -> usize {
    table
        .rows
        .iter()
        .position(|row| row.relative == Path::new(path))
        .unwrap()
}

#[test]
fn the_two_directions_keep_independent_marks_and_skip_conflicts() {
    let f = Fixture::new();
    fs::write(f.0.join("local/new"), b"three").unwrap();
    fs::write(f.0.join("remote/there"), b"one").unwrap();
    fs::write(f.0.join("local/update"), b"abc").unwrap();
    fs::write(f.0.join("remote/update"), b"xyz").unwrap();
    fs::write(f.0.join("local/clash"), b"local").unwrap();
    fs::create_dir(f.0.join("remote/clash")).unwrap();
    symlink("update", f.0.join("local/link")).unwrap();
    let snapshot = snapshot(&f);
    for server in [0, 1] {
        let mut table = Table::build(snapshot.clone(), server);
        let upload = 1 - server;
        let download = server;
        let change = row(&table, "update");
        assert!(table.by_source[upload].plan.upload);
        assert!(!table.by_source[download].plan.upload);
        assert_eq!(table.conflicts, 1);
        assert_eq!(table.skipped, 1);
        for side in &table.by_source {
            for path in ["clash", "link"] {
                assert!(side.item_for_row[row(&table, path)].is_none());
            }
        }
        assert!(table.by_source[upload].item_for_row[row(&table, "there")].is_none());
        assert!(table.by_source[download].item_for_row[row(&table, "new")].is_none());
        assert_eq!(
            table.by_source[upload].totals,
            Totals {
                count: 1,
                replacements: 0,
                bytes: 5
            }
        );
        table.by_source[upload].toggle(change);
        assert_eq!(
            table.by_source[upload].totals,
            Totals {
                count: 2,
                replacements: 1,
                bytes: 8
            }
        );
        assert_eq!(
            table.by_source[download].totals,
            Totals {
                count: 1,
                replacements: 0,
                bytes: 3
            }
        );
    }
}

#[test]
fn queueing_requires_explicit_review_and_cannot_be_repeated() {
    let f = Fixture::new();
    fs::write(f.0.join("local/file"), b"before").unwrap();
    fs::write(f.0.join("remote/file"), b"after").unwrap();
    let scan = snapshot(&f);
    let mut remote = RemoteView {
        endpoint: RemoteSide {
            index: 0,
            authority: "example.invalid".to_owned(),
            login: crate::sftp::Login::Password,
            client: f.session(),
        },
        source: 0,
        stage: Stage::Plan,
        all: false,
        table: Some(Table::build(scan, 0)),
    };
    remote.review();
    assert_eq!(remote.stage, Stage::Plan);
    assert!(remote.confirm().is_none());
    remote.table.as_mut().unwrap().by_source[0].toggle_all();
    assert!(remote.confirm().is_none());
    remote.review();
    assert_eq!(remote.stage, Stage::Confirm);
    let Some(CompareEvent::QueueRemote {
        plan,
        selected,
        authority,
        login,
    }) = remote.confirm()
    else {
        panic!("Expected a confirmed download");
    };
    assert_eq!(selected, [true]);
    assert!(!plan.upload);
    assert_eq!(authority, "example.invalid");
    assert_eq!(login, crate::sftp::Login::Password);
    assert_eq!(remote.stage, Stage::Queued);
    assert!(remote.confirm().is_none());
    assert_eq!(fs::read(f.0.join("local/file")).unwrap(), b"before");
    assert_eq!(fs::read(f.0.join("remote/file")).unwrap(), b"after");
}

#[test]
fn the_review_keeps_opaque_and_multiline_names_distinct() {
    use super::view::path_text;
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    let opaque = Path::new(OsStr::from_bytes(b"one\xff"));
    assert_ne!(path_text(opaque), path_text(Path::new("one�")));
    assert_ne!(
        path_text(Path::new("one\nline")),
        path_text(Path::new("one line"))
    );
    assert!(!path_text(Path::new("one\nline")).contains('\n'));
    assert_eq!(
        path_text(Path::new("проект/данные.csv")),
        "проект/данные.csv"
    );
}

#[test]
fn direct_sync_and_compare_then_enter_both_start_from_the_active_pane() {
    let f = Fixture::new();
    fs::write(f.0.join("local/from-local"), b"local").unwrap();
    fs::write(f.0.join("remote/from-server"), b"server").unwrap();
    let scan = snapshot(&f);
    let client = f.session();
    for index in 0..2 {
        for active in 0..2 {
            for direct in [true, false] {
                let side = RemoteSide {
                    index,
                    authority: "host".to_owned(),
                    login: crate::sftp::Login::Keys,
                    client: client.clone(),
                };
                let mut view = RemoteView::new(side, active, direct);
                view.table = Some(Table::build(scan.clone(), index));
                if !direct {
                    assert_eq!(view.stage, Stage::Compare);
                    view.show_plan();
                }
                assert_eq!(view.stage, Stage::Plan);
                assert_eq!(view.source, active);
                assert_eq!(view.selection().unwrap().plan.upload, active != index);
                assert!(view.confirm().is_none());
            }
        }
    }
}
