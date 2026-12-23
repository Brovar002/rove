//! Explicit opt-in because creating the largest fixture exercises APFS heavily.
//! ROVE_BENCH_ENTRIES=1000000 cargo test --release directory_throughput -- --ignored --nocapture
use super::{Sort, Tab};
use crate::files;
use std::fs;
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("rove-dir-bench-{}-{stamp}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0) {
            eprintln!("Remove fixture {}: {error}", self.0.display());
        }
    }
}

fn measure<T>(op: impl FnOnce() -> T) -> (T, f64) {
    let start = Instant::now();
    let result = op();
    (result, start.elapsed().as_secs_f64() * 1000.)
}

#[test]
#[ignore = "creates large temporary directories, requires ROVE_BENCH_ENTRIES"]
fn directory_throughput() {
    let Ok(value) = std::env::var("ROVE_BENCH_ENTRIES") else {
        return;
    };
    let limit: usize = value.parse().expect("expected 10000, 100000 or 1000000");
    assert!(matches!(limit, 10_000 | 100_000 | 1_000_000));
    let dir = Fixture::new();
    let mut created = 0;
    for count in [10_000, 100_000, 1_000_000]
        .into_iter()
        .filter(|n| *n <= limit)
    {
        eprintln!("Creating {count} files in {}", dir.0.display());
        for i in created..count {
            let prefix = if i % 16 == 0 { "Report" } else { "report" };
            fs::File::create_new(dir.0.join(format!("{prefix}-{i:07}.txt"))).unwrap();
        }
        created = count;
        let (mut entries, read) = measure(|| files::read_directory(&dir.0, false).unwrap());
        assert_eq!(entries.len(), count);
        // Keep disk I/O independent of the test data distribution. Give size
        // sorting a deterministic, nontrivial order even on empty fixtures.
        for (i, e) in entries.iter_mut().enumerate() {
            e.size = (i as u64 * 104729) % 65537;
        }
        let mut tab = Tab::new(1, dir.0.clone());
        let (_, install) = measure(|| tab.install_entries(entries, true));
        tab.cursor = Some(count / 2);
        let cursor = tab.current_entry().unwrap().path.clone();
        tab.sort = Sort::Size;
        let (_, sort) = measure(|| tab.rebuild());
        assert_eq!(tab.current_entry().unwrap().path, cursor);
        assert!(
            tab.visible
                .windows(2)
                .all(|p| tab.entries[p[0]].size <= tab.entries[p[1]].size)
        );
        tab.filter = "REPORT-0".into();
        let (_, filter) = measure(|| tab.rebuild());
        assert_eq!(tab.visible.len(), count);
        tab.filter = "007".into();
        let (_, narrow) = measure(|| tab.rebuild());
        assert!(!tab.visible.is_empty() && tab.visible.len() < count);
        tab.filter.clear();
        let (_, clear) = measure(|| tab.rebuild());
        assert_eq!(tab.visible.len(), count);
        tab.cursor = Some(count / 2);
        tab.mark_row(count / 2);
        let marked = tab.current_entry().unwrap().path.clone();
        let mut changed = tab.entries.as_ref().clone();
        changed[0].size += 1;
        let (_, refresh) = measure(|| tab.install_entries(changed, true));
        assert_eq!(tab.current_entry().unwrap().path, marked);
        assert!(tab.selection.contains(&marked));
        let unchanged = tab.entries.as_ref().clone();
        let (_, same) = measure(|| tab.install_entries(unchanged, true));
        // Time the handoff independently of sorting and deferred disposal.
        let mut updated = tab.entries.as_ref().clone();
        updated[0].size += 1;
        let updated = std::sync::Arc::new(updated);
        let old = tab.entries.clone();
        let (prepared, worker) = measure(|| {
            super::projection::View::of(&tab)
                .build(
                    &updated,
                    Default::default(),
                    None,
                    &std::sync::atomic::AtomicBool::new(false),
                )
                .unwrap()
        });
        let (_, handoff) = measure(|| tab.install_new(updated, true, Some(prepared)));
        assert_eq!(tab.current_entry().unwrap().path, marked);
        assert!(tab.selection.contains(&marked));
        drop(old);
        eprintln!("{count} projected refresh, ms: worker={worker:.2} handoff={handoff:.3}");
        eprintln!(
            "{count} files, ms: read={read:.2} install={install:.2} size_sort={sort:.2} filter={filter:.2} narrow={narrow:.2} clear={clear:.2} changed={refresh:.2} unchanged={same:.2}"
        );
    }
}
