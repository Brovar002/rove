use super::{Callback, DirectoryWatcher, Event, Observer, Shared};
use async_channel::Receiver;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[test]
fn filters_descendants_but_keeps_both_visible_roots_and_journal_loss() {
    let shared = Arc::new(Shared::default());
    let callback = Callback {
        shared: Arc::downgrade(&shared),
        generation: 0,
        roots: vec!["/one".into(), "/one/two".into()],
    };
    callback.notify(
        [
            Event::Changed(Path::new("/one/two/sub/file")),
            Event::Changed(Path::new("/other")),
        ]
        .into_iter(),
    );
    assert!(shared.lock().batch.is_none());
    callback.notify([Event::Changed(Path::new("/one/two/file"))].into_iter());
    assert_eq!(shared.lock().batch.as_ref().unwrap().mask, 2);
    callback.notify([Event::Replaced(Path::new("/one/file"))].into_iter());
    let batch = shared.lock().batch.take().unwrap();
    assert_eq!(batch.mask, 3);
    assert!(!batch.rearm);
    callback.notify([Event::Rescan].into_iter());
    let batch = shared.lock().batch.take().unwrap();
    assert_eq!(batch.mask, u8::MAX);
    assert!(batch.rearm);
    callback.notify([Event::RootChanged(Path::new("/one"))].into_iter());
    let batch = shared.lock().batch.take().unwrap();
    assert_eq!(batch.mask, 3);
    assert!(batch.rearm);
    shared.lock().generation = 1;
    callback.notify([Event::RootChanged(Path::new("/one"))].into_iter());
    assert!(shared.lock().batch.is_none());
}

#[test]
fn replacing_a_watched_root_rearms_both_views_but_writing_does_not() {
    let shared = Arc::new(Shared::default());
    let callback = Callback {
        shared: Arc::downgrade(&shared),
        generation: 0,
        roots: vec!["/one".into(), "/one/two".into()],
    };
    let path = Path::new("/one/two");
    callback.notify([Event::Changed(path)].into_iter());
    let batch = shared.lock().batch.take().unwrap();
    assert_eq!(batch.mask, 3);
    assert!(!batch.rearm);
    callback.notify([Event::Replaced(path)].into_iter());
    let batch = shared.lock().batch.take().unwrap();
    assert_eq!(batch.mask, 3);
    assert!(batch.rearm);
}

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let id = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = std::env::temp_dir().join(format!("rove-watch-{}-{id}", std::process::id()));
        fs::create_dir(&base).unwrap();
        Self(base.canonicalize().unwrap())
    }
    fn create(&self, name: &str) -> PathBuf {
        let path = self.0.join(name);
        fs::create_dir(&path).unwrap();
        path
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn receive(rx: &Receiver<Vec<PathBuf>>, root: &Path) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if let Ok(paths) = rx.try_recv()
            && paths.iter().any(|path| path == root)
        {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("No directory notification for {}", root.display());
}

#[test]
#[ignore = "requires the local directory notification service"]
fn file_changes_rename_delete_root_replacement_and_subscription_shutdown() {
    let fixture = Fixture::new();
    let left = fixture.create("left");
    let right = fixture.create("right");
    let file = left.join("проверка.txt");
    fs::write(&file, "before").unwrap();
    let (mut watcher, rx) = DirectoryWatcher::new().unwrap();
    watcher.update(vec![left.clone(), right.clone()]);
    receive(&rx, &left);
    let unchanged = watcher.shared.lock().generation;
    watcher.update(vec![right.clone(), left.clone(), right.clone()]);
    assert_eq!(watcher.shared.lock().generation, unchanged);
    fs::write(&file, "changed in place").unwrap();
    receive(&rx, &left);
    let renamed = left.join("renamed");
    fs::rename(&file, &renamed).unwrap();
    receive(&rx, &left);
    fs::remove_file(&renamed).unwrap();
    receive(&rx, &left);
    for n in 0..50 {
        fs::write(right.join(n.to_string()), "data").unwrap();
    }
    receive(&rx, &right);
    watcher.update(vec![left.clone()]);
    receive(&rx, &left);
    fs::write(right.join("inactive"), "ignored").unwrap();
    std::thread::sleep(Duration::from_millis(450));
    assert!(rx.try_recv().is_err());
    fs::rename(&left, fixture.0.join("old")).unwrap();
    receive(&rx, &left);
    std::thread::sleep(Duration::from_millis(450));
    assert!(
        rx.try_recv().is_err(),
        "a missing root should not cause a refresh loop"
    );
    fs::create_dir(&left).unwrap();
    receive(&rx, &left);
    fs::write(left.join("new"), "new").unwrap();
    receive(&rx, &left);
    drop(watcher);
    assert!(rx.is_closed());
}
