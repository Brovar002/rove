//! cargo test --release --locked --offline --bin rove file_tools_bench:: -- --ignored --nocapture --test-threads=1
//!
//! These are warm-cache worker timings. GPUI scheduling, Ctrl+Q debounce,
//! painting, fixture generation, validation and result cleanup are excluded.
//! A separate process for each workload isolates peak RSS. The peak covers
//! the whole worker (including the test harness and warm-up), in MiB.
use crate::{
    app::Tab,
    archive::{self, Archive, Extraction},
    file_diff, files, peek,
};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

const MEMBERS: usize = 25_000;
const LINES: usize = 60_000;
const STRIDE: usize = 200;
const RUNS: usize = 9;
const STAGE: &str = "ROVE_TEST_FILE_TOOLS_STAGE";

fn fixture(root: &Path) {
    // All names are visible at the root. Both ZIP cases use the same bytes.
    let names = (0..MEMBERS)
        .map(|id| format!("file-{id:05}.txt"))
        .collect::<Vec<_>>();
    let records = names
        .iter()
        .map(|name| (name.as_str(), b"payload\n".as_slice()))
        .collect::<Vec<_>>();
    let zip = archive::benchmark_zip(&records);
    File::create_new(root.join("files.zip"))
        .unwrap()
        .write_all(&zip)
        .unwrap();

    // Exactly 64 bytes per line. Each isolated substitution is a separate hunk.
    for (name, changed) in [("before.txt", false), ("after.txt", true)] {
        let mut file = BufWriter::new(File::create_new(root.join(name)).unwrap());
        for i in 0..LINES {
            let tag = if changed && i % STRIDE == STRIDE / 2 {
                'B'
            } else {
                'A'
            };
            writeln!(
                file,
                "{i:05} {tag} {:<55}",
                "report=probe payload=sample-run duration=01234ms"
            )
            .unwrap();
        }
        file.flush().unwrap();
        assert_eq!(
            file.get_ref().metadata().unwrap().len(),
            (LINES * 64) as u64
        );
    }

    // Exercise both the PNG decoder and thumbnail path without a private photo.
    let image = image::RgbImage::from_fn(3072, 2048, |x, y| {
        image::Rgb([x as u8, y as u8, ((x / 8) ^ (y / 8)) as u8])
    });
    let mut output = BufWriter::new(File::create_new(root.join("sample.png")).unwrap());
    image
        .write_to(&mut output, image::ImageFormat::Png)
        .unwrap();
    output.flush().unwrap();
    eprintln!(
        "ROVE_FILE_TOOLS fixture os={} arch={} debug_assertions={} zip_entries={MEMBERS} zip_bytes={} lines_per_file={LINES} bytes_per_file={} changes={} png=3072x2048 png_bytes={}",
        std::env::consts::OS,
        std::env::consts::ARCH,
        cfg!(debug_assertions),
        zip.len(),
        LINES * 64,
        LINES / STRIDE,
        output.get_ref().metadata().unwrap().len()
    );
}

struct Usage {
    cpu_ms: f64,
    rss_mib: f64,
}

fn usage() -> Usage {
    let mut raw = std::mem::MaybeUninit::<libc::rusage>::uninit();
    // SAFETY: getrusage writes one rusage on success. Never read a failed call.
    let data = unsafe {
        assert_eq!(libc::getrusage(libc::RUSAGE_SELF, raw.as_mut_ptr()), 0);
        raw.assume_init()
    };
    let ms = |time: libc::timeval| time.tv_sec as f64 * 1_000.0 + time.tv_usec as f64 / 1_000.0;
    // Darwin reports bytes. Linux reports KiB.
    let unit = if cfg!(target_os = "macos") {
        1_048_576.0
    } else {
        1_024.0
    };
    Usage {
        cpu_ms: ms(data.ru_utime) + ms(data.ru_stime),
        rss_mib: data.ru_maxrss as f64 / unit,
    }
}

fn measure<T>(name: &str, load: impl Fn() -> T, verify: impl Fn(T)) {
    let baseline = usage();
    verify(load());
    let mut wall = [0.0; RUNS];
    let mut cpu = [0.0; RUNS];
    for i in 0..RUNS {
        let before = usage();
        let start = Instant::now();
        let result = std::hint::black_box(load());
        wall[i] = start.elapsed().as_secs_f64() * 1_000.0;
        cpu[i] = usage().cpu_ms - before.cpu_ms;
        verify(result);
    }
    let peak = usage().rss_mib;
    wall.sort_unstable_by(f64::total_cmp);
    cpu.sort_unstable_by(f64::total_cmp);
    eprintln!(
        "ROVE_FILE_TOOLS case={name} warmup=1 runs={RUNS} wall_median_ms={:.3} wall_min_ms={:.3} wall_max_ms={:.3} cpu_median_ms={:.3} initial_peak_mib={:.2} peak_rss_mib={peak:.2}",
        wall[RUNS / 2],
        wall[0],
        wall[RUNS - 1],
        cpu[RUNS / 2],
        baseline.rss_mib
    );
}

fn worker(case: &str) {
    let root = std::env::current_dir().unwrap();
    assert!(
        root.file_name()
            .unwrap()
            .as_encoded_bytes()
            .starts_with(b".rove-archive-")
    );
    if case == "fixture" {
        fixture(&root);
        return;
    }
    let listing = files::read_directory(&root, false).unwrap();
    let entry = |name: &str| listing.iter().find(|row| row.name == name).unwrap();
    match case {
        "open_zip" => {
            let path = &entry("files.zip").path;
            measure(
                case,
                || {
                    let archive = Archive::open(path, &AtomicBool::new(false)).unwrap();
                    let rows = archive.entries(Path::new(""), false);
                    (archive, rows)
                },
                |(_, rows)| assert_eq!(rows.len(), MEMBERS),
            );
        }
        "compare_files" => {
            let panel = |id, name| {
                let mut tab = Tab::new(id, root.clone());
                tab.replace_entries(vec![entry(name).clone()]);
                tab.cursor = Some(0);
                tab
            };
            let left = panel(1, "before.txt");
            let right = panel(2, "after.txt");
            measure(
                case,
                || file_diff::benchmark_load(&left, &right),
                |check| {
                    assert_eq!(check(), (LINES, LINES / STRIDE));
                },
            );
        }
        "quick_text" | "quick_image" | "quick_zip" => {
            let selected = entry(match case {
                "quick_text" => "before.txt",
                "quick_image" => "sample.png",
                _ => "files.zip",
            });
            measure(case, || peek::benchmark_read(selected), |check| check());
        }
        _ => panic!("unknown file benchmark"),
    }
}

#[test]
#[ignore = "synthetic file tools performance measurements"]
fn file_tools() {
    if let Ok(case) = std::env::var(STAGE) {
        worker(&case);
        return;
    }
    // Generate in a separate process as well. A large parent allocation can
    // otherwise raise the child's inherited memory high-water mark on Linux.
    let dir = Extraction::new().unwrap();
    let exe = std::env::current_exe().unwrap();
    for case in [
        "fixture",
        "open_zip",
        "compare_files",
        "quick_text",
        "quick_image",
        "quick_zip",
    ] {
        let child = Command::new(&exe)
            .args([
                "--exact",
                "file_tools_bench::file_tools",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .current_dir(dir.root())
            .env_clear()
            .env(STAGE, case)
            .output()
            .unwrap();
        let report = String::from_utf8_lossy(&child.stderr);
        assert!(
            child.status.success() && report.contains("ROVE_FILE_TOOLS "),
            "{case} failed: {child:?}"
        );
        eprint!("{report}");
    }
}
