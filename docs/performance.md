# Performance and reliability

## 0.2.0-alpha · Large folders

The [reader](../src/files.rs) requests metadata in batches on macOS and looks up individual names relative to an open directory on Linux. If native enumeration fails on an unsupported filesystem, Rove restarts the scan with the portable reader. Changing folders cancels obsolete reads. For local folders with at least 32,768 items, interactive sorting, filtering and preparation of refreshed rows can run off the UI thread. A result must still match the tab, revision, entry snapshot and current query to be displayed.

### Directory read times

These measurements compare commit `6e38005` with the 0.2.0-alpha candidate. Both readers used the same temporary directory of empty files. The harness warmed each implementation once, alternated their execution order, checked the ordered names and metadata after each pass and excluded fixture creation and removal. Values are median milliseconds, previous → candidate. The timing includes reading metadata and ordering names. It excludes drawing the list.

| Local environment | 10,000 files · 8 passes | 100,000 · 6 passes | 1,000,000 · 4 passes |
| --- | ---: | ---: | ---: |
| Apple Silicon · APFS | 9.03 → 8.84 | 163.24 → 129.29 | 7,348 → 4,232 |
| Debian 12 · ARM64 | 5.58 → 5.05 | 63.14 → 56.82 | 1,088 → 1,089 |
| Debian 12 · emulated x86-64 | 6.85 → 5.91 | 80.04 → 69.13 | 1,439 → 1,346 |

At one million files the APFS median fell by about 42%. The ARM64 Linux result was effectively unchanged. Linux ran inside a local container with an overlay filesystem. The x86-64 numbers include CPU emulation. Separate runs with different fixtures varied substantially, especially during concurrent builds. Use these results to compare implementations on the same host only.

### Time spent updating the panel

The opt-in directory test also times a refresh of a million entries sorted by size with the cursor on a marked row. In a single run, preparing the indices and totals took 50 ms on macOS, 54 ms on Linux ARM64 and 69 ms on emulated x86-64. Installing the prepared result took 0.15, 0.18 and 0.17 ms respectively. The installation timing excludes reading the directory, preparing and dropping the old snapshot, GPUI layout and GPU presentation. The complete workload still allocates two listings during a refresh.

The [row label cache](../src/ui/labels.rs) keeps at most 128 slots per panel. To measure only the CPU work of preparing 64 visible labels, run `cargo test --locked --release --bin rove row_label_throughput -- --ignored --nocapture`. Compare this microbenchmark with the [GUI workload](#repeating-a-release-measurement) before drawing conclusions about scroll smoothness.

## Earlier macOS measurements

Measurements from a local Apple Silicon Mac with 14 logical CPUs, macOS 27.2.1, APFS, Rust 1.100.1 and the release profile. These are development measurements from December 2026. Other file systems, encryption, metadata, open applications and cache state can change the results.

### Directory workload

The [opt-in benchmark](../src/app/benchmarks.rs) creates a private temporary directory and fills it with empty files. It exercises Rove's directory reader and tab model. The fixture removes its own directory on drop. Start small. One million files require substantial space and time to create and remove.

```sh
ROVE_BENCH_ENTRIES=10000 cargo test --locked --release directory_throughput -- --ignored --nocapture
```

Set the limit to `100000` or `1000000` for the larger workloads. The reader includes directory enumeration, metadata access and initial name ordering. After reading, the benchmark assigns deterministic sizes in memory for a nontrivial size sort. It checks sort order, cursor position, filter results and selection preservation.

Each cell shows milliseconds before → after. These are individual runs of the tab operations. The cost of creating the fixture is excluded.

| Operation | 10,000 files | 100,000 files | 1,000,000 files |
| --- | ---: | ---: | ---: |
| Install listing | 0.06 → 0.02 | 0.25 → 0.09 | 3.19 → 2.06 |
| Sort by size | 0.68 → 0.26 | 17.04 → 3.25 | 469.59 → 44.80 |
| Filter matching all names | 0.61 → 0.15 | 20.02 → 1.93 | 460.05 → 58.37 |
| Narrow filter | 0.27 → 0.14 | 4.31 → 1.31 | 53.97 → 53.35 |
| Clear filter | 0.55 → 0.01 | 11.75 → 0.09 | 351.02 → 1.26 |
| Apply a snapshot with one change | 1.81 → 0.48 | 30.84 → 8.16 | 577.86 → 123.43 |
| Apply an identical snapshot | 0.19 → 0.18 | 2.10 → 3.03 | 31.81 → 29.46 |

Applying a snapshot starts after the read and preparation of the new listing. The benchmark keeps a cursor and a marked file in a pane sorted by size. Filtering reuses that order until the sort or listing changes. A filtered tab may keep one additional index per file. A sparse selection uses binary search in the local name order.

### File system variability

In the first complete runs, directory reads took 17.57 → 18.47 ms, 178.63 → 164.63 ms and 6.78 → 7.49 s respectively. Separate runs on different directories made the largest result hard to interpret.

A second local harness ran both readers against the same directory after warming the cache. It alternated implementations and kept the four-worker default. Median times were 15.14 → 14.05 ms and 161.68 → 151.43 ms over four passes, and 6.31 → 5.26 s over three passes at one million files. That last result ranged from 5.96 to 8.62 s before and 5.16 to 6.79 s after. Reading metadata remains the main delay. Eight workers did worse at the largest size.

### Launch, scrolling and memory

A temporary instrumented build ran with isolated home, session and task directories, 2,049 entries on the left and 40 on the right. The launch timer ran from spawning a fresh process to a next-frame callback after both listings were populated. The first launch was 343 ms and the next three were 222, 218 and 211 ms. The OS caches were left intact. A first launch after a reboot can take longer.

For 360 programmatic scroll steps, median CPU time to construct a visible row fell from 3.49 to 2.71 microseconds. The median interval to the next frame was 8.28 → 8.31 ms, with a 95th percentile of 9.01 → 9.09 ms. The row measurement excludes GPU presentation. File names use borrowed stems and a fast path for printable ASCII. Unicode names retain grapheme-aware truncation.

An isolated ten-second idle interval used 74 ms of process CPU time, about 0.74% of one core. At the end of the interval RSS was 97 MiB and the macOS physical footprint was 181 MiB. The two metrics account for memory differently. After scrolling they reached 103 MiB and 191 MiB. macOS counted 1,212 interrupt wakeups and zero package-idle wakeups during the idle sample. Direct battery energy was not measured.

**Open issue.** The macOS `leaks` tool reported 13 allocations totaling 480 bytes in the isolated run. Counts varied slightly across launches. A separate diagnostic run with malloc stack logging reported the same 13 allocations totaling 688 bytes before and after scrolling. The traces included GPUI macOS font lookup and window display calls.

Rove now reuses the primary display bounds when centering the window. In a repeat run with stack logging, GPUI's primary display lookup accounted for two reported allocations instead of three. Both samples showed the same 12 allocations totaling 640 bytes, with matching root addresses before and after 360 scroll steps. Counts vary between launches. These short runs do not establish long-term memory behavior or the absence of other leaks.

## Transfer and refresh checks · December 15, 2026

The local copy preflight used to compare each selected path with every earlier path. It now sorts a temporary list of references by path component and checks adjacent paths for duplicates or nesting. The operation retains the selection order. For 4,096 files in one directory, the median preparation time over three runs fell from 277.74 ms to 69.20 ms. The timer excludes file creation and copying.

The 100,000-entry fixture took 239.28 ms to read, 3.19 ms to sort by size, 1.78 ms to match every name, 1.16 ms to narrow the filter and 0.09 ms to clear it. These are single-run model timings. The stress suite also copies a tree of 1,024 files, moves it, trashes it in a temporary directory, undoes all three operations and verifies contents throughout.

```sh
cargo test --locked --release --bin rove stress_prepare_many -- --nocapture
cargo test --locked --release --bin rove stress_transfer_and_restore
cargo test --locked --release --bin rove sftp:: remote::
sh scripts/build-macos.sh
python3 scripts/measure-macos.py --blocks 4 --leaks
python3 scripts/measure-macos.py --blocks 3 --leaks-each
```

## Repeating a release measurement

Use the [macOS script](../scripts/measure-macos.py) with an app bundle or the [Linux script](../scripts/measure-linux.py) with the extracted executable. Both create private test folders, a separate home and a fresh Rove session for every launch. The test reuses the same fixture and OS caches across launches. Launching the benchmark does not require an account or a connection.

```sh
python3 scripts/measure-macos.py --bundle dist/Rove.app --entries 10000 --runs 3 --quick --frames 120 --json
python3 scripts/measure-linux.py --binary target/release/rove --display x11 --entries 10000 --runs 3 --quick --frames 120 --json
python3 scripts/measure-linux.py --binary target/release/rove --display wayland --entries 10000 --runs 3 --quick --frames 120 --json
```

On Linux run as an ordinary user with `dbus-daemon`, Vulkan and fonts, plus `xvfb` and `openbox` on both backends. Wayland also requires `weston` to provide a nested compositor on the virtual X11 display. The script starts its own display and D-Bus session. On macOS keep the test window visible. The script gives the temporary app a separate bundle identifier and an ad hoc signature.

- `--ready-marker` measures wall time from spawning Rove to the next frame callback after both listings load. `--frames 120` enables the marker and requests scroll intervals before idle. These callbacks measure application timing and exclude any later GPU presentation delay. Omit both flags on older builds without markers. Those runs use a fixed warmup and report no startup timing.
- `--quick` uses two-second idle samples before and after a burst of eight batches spaced 250 ms apart. The standard workload starts with 2,048 and 40 files. Each of six blocks alternates creation and removal of eight files per pane every half second for 60 batches, with 15-second idle samples before and after all blocks. `--blocks 0` skips file changes.
- `--json` returns the individual runs and the median for each metric. CPU is a percentage of one logical core. RSS and the macOS physical footprint are in MiB at the end of each phase. Linux samples the Rove process alone. Virtual desktops and CPU emulation affect these measurements. Compare runs using the same display backend, machine and workload.

### Historical macOS workload

The following measurements used the original macOS workload.

| Four-block run | CPU | RSS | Physical footprint |
| --- | ---: | ---: | ---: |
| Idle before changes | 0.84% | 107.5 MiB | 177.6 MiB |
| During changes, range of block samples | 5.83–6.67% | 109.8–111.1 MiB | 303.4–304.6 MiB |
| Idle after changes | 0.79% | 111.1 MiB | 182.2 MiB |

The four-block run reported 11 leaked allocations (416 bytes) before changes and 17 (608 bytes) afterward. An earlier eight-block run reported 12 (448 bytes) at the start and 18 (640 bytes) at the end. In a separate three-block diagnostic run with malloc stack logging, five samples all reported the same 11 allocations (592 bytes) with unchanged root addresses. Traces included GPUI font lookup and macOS display handling. These measurements do not identify the cause of the extra 192 bytes in the two uninstrumented runs.

**Open issue** — A follow-up run without stack logging sampled the app at startup, after each 30-second block and after another idle interval. The five totals were 416, 416, 448, 448 and 480 bytes. The two additional objects were identified as `CFString` and `TSMInputSource`. The increases varied across runs and did not follow each refresh batch. These short tests cannot establish long-term memory behavior.

The SFTP tests use a local OpenSSH subsystem over pipes and temporary fixtures. They cover totals in both directions, explicit recovery-folder selection, changes after scanning, interruption during cleanup, verified permissions, reconnect without replay and reopening profiles in a fresh process. They require no account or external server.

## Rust compatibility

Rust 1.100.1 reports two future incompatibilities in indirect dependencies of GPUI 0.2.2. The macOS dependency `block 0.1.6` declares an external static with an uninhabited Rust type. The build-time crate `proc-macro-error2 2.0.1` re-exports a private crate. Neither warning blocks this build. Keep the diagnostics visible and check both paths when updating GPUI or the Rust toolchain.

```sh
cargo report future-incompatibilities
cargo tree --locked -i block
cargo tree --locked -i proc-macro-error2
```

## Local regression checks

```sh
cargo test --locked --release --bin rove operations::crash_tests
cargo test --locked --release stress_
cargo test --locked --release --test localization
cargo test --locked --release -- --include-ignored --skip live_handshake_without_model_turn --skip directory_throughput
```

The last command includes tests for a private macOS pasteboard, FSEvents and the local command sandbox. It excludes the live Codex handshake and the large directory fixture. The agent queue tests use local test doubles.

- **Files.** Tests cover interruption during a second move, undo of the completed move, replaced source identities, duplicate destination names, preservation of native paths, and recovery after missing or denied directory access. The permission test uses a mode-000 directory. It does not change macOS privacy grants.
- **Recovery.** Subprocess tests exit without cleanup during copying, between two renames and immediately after publication. They check recovery with existing names, changed backups, a missing volume and an incomplete tree. Fault injection covers allocation, quota and device errors. A local macOS check also used a temporary 32 MiB HFS+ image to exercise a successful cross-volume move, a 48 MiB move that exhausted space and a disconnect during the replacement prompt. The previous destination was checked again after reattaching the image.
- **Session.** Invalid, oversized and future-version state files survive autosave. The writer can resume after the file is repaired.
- **Terminal.** A 50,000-line ANSI burst checks bounded scrollback, final output and exit status. Eight resize and close cycles check child shutdown.
- **Git.** A local repository with 4,096 paths checks mixed changes, unusual filenames and stale writes. A separate boundary case checks that conflicts count toward the 50,000-change limit.
- **Agents.** Four rounds of 16 simulated tasks check queue shutdown, isolation of messages, restoration of the latest 30 summaries and readability of all 64 stored records. Restoration must not send requests automatically.
