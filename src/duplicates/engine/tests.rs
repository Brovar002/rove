use super::super::Set;
use super::*;
use std::fs;
use std::os::unix::fs::symlink;

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "rove-exact-{}-{}",
            std::process::id(),
            crate::platform::fs::temporary_nonce()
        ));
        fs::create_dir(&path).unwrap();
        Self(path.canonicalize().unwrap())
    }

    fn file(&self, name: &str, data: &[u8]) -> PathBuf {
        let file = self.0.join(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, data).unwrap();
        file
    }

    fn groups(&self) -> Vec<Group> {
        scan(&self.0, false, &AtomicBool::new(false), |_| {})
            .unwrap()
            .0
    }

    fn pair(&self) -> Pair {
        self.file("photo", b"sample");
        self.file("second/backup", b"sample");
        let mut group = self.groups().pop().unwrap();
        Pair {
            copy: group.items.pop().unwrap(),
            keeper: group.items.pop().unwrap(),
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn validate(pairs: &[Pair]) -> io::Result<()> {
    preflight(pairs, &AtomicBool::new(false), &mut |_| {}).map(drop)
}

#[test]
fn same_length_and_same_name_are_not_matches_without_equal_bytes() {
    let f = Fixture::new();
    let mut payload = vec![42; BLOCK * 2 + 1];
    let keeper = f.file("one", &payload);
    f.file("nested/файл", &payload);
    f.file("third", &payload);
    payload[BLOCK * 2] = 0;
    f.file("x/one", &payload);
    f.file("small", b"ab");
    f.file("small copy", b"ab");
    f.file("empty", b"");
    f.file("empty copy", b"");
    let sets = f.groups();
    assert_eq!(sets.len(), 3);
    assert_eq!(sets[0].items.len(), 3);
    assert_eq!(sets[0].items[0].path, keeper);
    assert_eq!(sets[0].extra(), payload.len() as u64 * 2);
    assert_eq!(sets[1].extra(), 2);
    assert_eq!(sets[2].extra(), 0);
}

#[test]
fn links_hidden_paths_and_private_folders_are_excluded() {
    let f = Fixture::new();
    let visible = f.file("visible", b"a");
    f.file(".hidden/file", b"a");
    f.file(".git/index", b"a");
    f.file(".rove-sync-backup-123/a", b"a");
    f.file(".Trash/sub/file", b"a");
    let hard = f.file("a", b"a");
    fs::hard_link(hard, f.0.join("b")).unwrap();
    symlink(visible, f.0.join("link")).unwrap();
    symlink(&f.0, f.0.join("cycle")).unwrap();
    assert!(f.groups().is_empty());
    let all = scan(&f.0, true, &AtomicBool::new(false), |_| {}).unwrap();
    assert_eq!(all.0.len(), 1);
    assert_eq!(all.0[0].items.len(), 2);
    assert_eq!(all.1.files, 2);
    assert!(scan(&f.0.join(".git"), true, &AtomicBool::new(false), |_| {}).is_err());
    assert!(scan(&f.0.join("cycle"), true, &AtomicBool::new(false), |_| {}).is_err());
}

#[test]
fn keeper_and_marked_file_are_revalidated_even_if_the_size_is_unchanged() {
    for mutate_keeper in [false, true] {
        let f = Fixture::new();
        let pair = f.pair();
        validate(std::slice::from_ref(&pair)).unwrap();
        let path = if mutate_keeper {
            &pair.keeper.path
        } else {
            &pair.copy.path
        };
        fs::write(path, b"alter!").unwrap();
        assert!(validate(std::slice::from_ref(&pair)).is_err());
        assert_eq!(fs::read(path).unwrap(), b"alter!");
        assert!(pair.keeper.path.is_file() && pair.copy.path.is_file());
    }
}

#[test]
fn moving_an_ancestor_and_substituting_a_symlink_never_authorizes_trash() {
    let f = Fixture::new();
    let pair = f.pair();
    let before = f.0.join("second");
    let moved = f.0.join("relocated");
    fs::rename(&before, &moved).unwrap();
    symlink(&moved, &before).unwrap();
    assert!(validate(&[pair]).is_err());
    assert_eq!(fs::read(moved.join("backup")).unwrap(), b"sample");
}

#[test]
fn deletion_plan_must_leave_an_independent_keeper() {
    let f = Fixture::new();
    let pair = f.pair();
    let inverted = Pair {
        copy: pair.keeper.clone(),
        keeper: pair.copy.clone(),
    };
    assert!(validate(&[pair.clone(), inverted]).is_err());
    assert!(validate(&[pair.clone(), pair.clone()]).is_err());
    assert!(
        validate(&[Pair {
            copy: pair.copy.clone(),
            keeper: pair.copy
        }])
        .is_err()
    );
    assert!(validate(&[]).is_err());
}

#[test]
fn marking_all_and_changing_the_keeper_never_marks_every_file() {
    let f = Fixture::new();
    let _ = f.pair();
    f.file("third", b"sample");
    let mut set = Set::new(f.groups().pop().unwrap());
    assert!(set.marked.iter().all(|m| !*m));
    set.mark_all(true);
    assert_eq!(set.marked, [false, true, true]);
    assert!(!set.toggle(0));
    set.cursor = 2;
    set.keep();
    assert_eq!(set.marked, [false, true, false]);
    assert!(set.toggle(0));
    assert_eq!(set.marked, [true, true, false]);
    assert!(!set.toggle(2));
    let mut pairs = Vec::new();
    set.plan(&mut pairs);
    assert_eq!(pairs.len(), 2);
    validate(&pairs).unwrap();
    set.mark_all(false);
    assert!(set.toggle(2));
    assert_eq!(set.keeper, 0);
}

#[test]
fn cancellation_before_scan_and_during_preflight_leaves_both_files_alone() {
    let f = Fixture::new();
    let pair = f.pair();
    let stop = AtomicBool::new(true);
    assert_eq!(
        scan(&f.0, false, &stop, |_| {}).err().unwrap().kind(),
        io::ErrorKind::Interrupted
    );
    stop.store(false, Ordering::Relaxed);
    let status = preflight(std::slice::from_ref(&pair), &stop, &mut |_| {
        stop.store(true, Ordering::Relaxed)
    });
    assert_eq!(status.unwrap_err().kind(), io::ErrorKind::Interrupted);
    assert!(pair.keeper.path.exists() && pair.copy.path.exists());
}

#[test]
fn phase_notifications_include_byte_totals_before_work_starts() {
    let fixture = Fixture::new();
    let pair = fixture.pair();
    let mut events = Vec::new();
    let cancel = AtomicBool::new(false);
    let (_, progress) = scan(&fixture.0, false, &cancel, |event| events.push(event)).unwrap();
    assert!(
        events
            .iter()
            .any(|e| e.phase == Phase::Hashing && e.bytes == 0 && e.total_bytes == 12)
    );
    assert!(
        events
            .iter()
            .any(|e| e.phase == Phase::Comparing && e.bytes == 0 && e.total_bytes == 6)
    );
    assert_eq!(progress.bytes, 6);
    preflight(&[pair], &cancel, &mut |event| events.push(event)).unwrap();
    assert!(
        events
            .iter()
            .any(|e| e.phase == Phase::Verifying && e.bytes == 0 && e.total_bytes == 6)
    );
}

#[test]
fn a_keeper_replaced_after_verification_blocks_the_final_move() {
    let fixture = Fixture::new();
    let pair = fixture.pair();
    let cancel = AtomicBool::new(false);
    pair.verify(&mut vec![0; BLOCK * 2], &cancel, |_| {})
        .unwrap();
    fs::rename(&pair.keeper.path, fixture.0.join("old")).unwrap();
    fixture.file("photo", b"sample");
    assert!(pair.recheck(&cancel).is_err());
    assert_eq!(fs::read(pair.copy.path).unwrap(), b"sample");
}

#[cfg(target_os = "macos")]
#[test]
fn packages_and_explicit_subfolders_are_excluded() {
    let f = Fixture::new();
    f.file("a.png", b"fixture");
    f.file("Sample.app/Contents/Resources/a.png", b"fixture");
    f.file("Demo.photoslibrary/originals/b.png", b"fixture");
    assert!(
        scan(
            &f.0.join("Sample.app/Contents"),
            true,
            &AtomicBool::new(false),
            |_| {}
        )
        .is_err()
    );
    let g = f.groups();
    assert!(g.is_empty(), "includes package internals");
}
#[cfg(target_os = "macos")]
#[test]
fn equal_data_with_different_resource_forks_is_not_a_duplicate() {
    let f = Fixture::new();
    for (n, data) in [("one", b"A"), ("two", b"B")] {
        let p = f.file(n, b"");
        let fork = p.join("..namedfork/rsrc");
        fs::write(&fork, data).unwrap();
        assert_eq!(fs::read(&fork).unwrap(), data);
    }
    let (groups, progress) = scan(&f.0, true, &AtomicBool::new(false), |_| {}).unwrap();
    assert!(groups.is_empty(), "different resource forks grouped");
    assert_eq!(progress.resource_forks, 2);
}
