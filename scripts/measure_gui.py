"""Shared release GUI workload. Only the child Rove process contributes CPU time."""

import argparse
from contextlib import contextmanager
import json
import math
from pathlib import Path
import statistics
import subprocess
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
MIB = 1024 * 1024


def bounded(low, high):
    def parse(value):
        number = int(value)
        if not low <= number <= high:
            raise argparse.ArgumentTypeError(f"expected a value from {low} to {high}")
        return number

    return parse


def arguments(description):
    parser = argparse.ArgumentParser(description=description)
    parser.add_argument("--entries", type=bounded(1, 1_000_000), default=2048,
                        help="files in the left pane (default 2048), plus 40 in the right pane")
    parser.add_argument("--runs", type=bounded(1, 30), default=1, help="fresh launches")
    parser.add_argument("--blocks", type=bounded(0, 120), help="change bursts (default 6, quick 1)")
    parser.add_argument("--quick", action="store_true", help="two-second idle and change samples")
    parser.add_argument("--ready-marker", action="store_true",
                        help="time launch to ROVE_BENCH_READY on stderr")
    parser.add_argument("--frames", type=bounded(1, 600), default=0,
                        help="request a scroll trace before idle (implies --ready-marker)")
    parser.add_argument("--timeout", type=bounded(1, 600), default=60,
                        help="timeout per startup or scroll signal in seconds")
    parser.add_argument("--json", action="store_true", help="print one JSON report")
    return parser


def require_running(proc):
    if proc.poll() is not None:
        raise RuntimeError(f"Benchmark process exited unexpectedly ({proc.returncode})")


@contextmanager
def process(command, env, cwd, **options):
    child = subprocess.Popen(command, env=env, cwd=cwd, stdin=subprocess.DEVNULL, **options)
    try:
        yield child
        require_running(child)
    finally:
        if child.poll() is None:
            child.terminate()
            try:
                child.wait(timeout=5)
            except subprocess.TimeoutExpired:
                child.kill()
                child.wait()
                raise RuntimeError("Benchmark process did not stop after SIGTERM") from None


def wait_signal(proc, stream, signal, timeout):
    # A private regular file cannot backpressure a verbose child. Consume
    # only complete lines, keeping the cursor for the next marker.
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        require_running(proc)
        position = stream.tell()
        line = stream.readline()
        if not line.endswith(b"\n"):
            stream.seek(position)
            time.sleep(.002)
            continue
        name, _, payload = line.rstrip().partition(b" ")
        if name == signal.encode("ascii"):
            return payload.decode("ascii")
    raise RuntimeError(f"Timed out waiting for {signal}. Check that the build supports this marker.")


def scroll_metrics(payload, expected):
    fields = dict(pair.split("=", 1) for pair in payload.split())
    if int(fields["frames"]) != expected:
        raise ValueError("Unexpected scroll frame count")
    intervals = [float(fields[key]) for key in ("median_us", "p95_us", "max_us")]
    if not all(math.isfinite(x) and x >= 0 for x in intervals) or intervals != sorted(intervals):
        raise ValueError("Invalid scroll intervals")
    return dict(frames=expected, median_us=intervals[0], p95_us=intervals[1], max_us=intervals[2])


def median(rows):
    return {key: (median([row[key] for row in rows]) if isinstance(value, dict)
                  else statistics.median(row[key] for row in rows))
            for key, value in rows[0].items()}


def change_burst(folders, batches, interval):
    for batch in range(batches):
        for folder in folders:
            for i in range(8):
                path = folder / f"sample-{i}.txt"
                if batch % 2:
                    path.unlink()
                else:
                    path.write_text(f"batch {batch}")
        time.sleep(interval)


def trial(root, folders, args, binary, env, usage, inspect):
    state = root / "state"
    state.mkdir()
    (state / "session.json").write_text(json.dumps({
        "version": 1, "window": {"width": 1040, "height": 680},
    }))
    env = dict(env, ROVE_STATE_DIR=str(state), ROVE_TASKS_DIR=str(root / "tasks"))
    if args.ready_marker:
        env["ROVE_BENCH_READY"] = "1"
    if args.frames:
        env["ROVE_BENCH_FRAMES"] = str(args.frames)
    result = {}
    diagnostics = []
    log = root / "markers.log"
    with log.open("wb") as error, log.open("rb") as stream:
        start = time.monotonic()
        with process([binary, *folders], env, root, stderr=error, stdout=subprocess.DEVNULL) as child:
            if args.ready_marker:
                wait_signal(child, stream, "ROVE_BENCH_READY", args.timeout)
                result["ready_ms"] = (time.monotonic() - start) * 1000
                if args.frames:
                    payload = wait_signal(child, stream, "ROVE_BENCH_SCROLL", args.timeout)
                    result["scroll"] = scroll_metrics(payload, args.frames)

            def sample(action):
                require_running(child)
                begin, cpu, _ = usage(child)
                action()
                require_running(child)
                end, after, memory = usage(child)
                elapsed = end - begin
                return dict(seconds=elapsed, cpu_pct=(after - cpu) * 100 / elapsed, **memory)

            def idle():
                return sample(lambda: time.sleep(2 if args.quick else 15))

            # Exclude shader setup and the last asynchronous refresh from idle.
            time.sleep((1 if args.quick else 3) if args.ready_marker else 4)
            result["idle"] = idle()
            if inspect:
                diagnostics.append(inspect(child, env))
            for i in range(args.blocks):
                result[f"burst_{i+1}"] = sample(lambda: change_burst(
                    folders, 8 if args.quick else 60, .25 if args.quick else .5))
                if inspect and args.leaks_each:
                    diagnostics.append(inspect(child, env))
            if args.blocks:
                time.sleep(1 if args.quick else 3)
                result["recovery"] = idle()
                if inspect:
                    diagnostics.append(inspect(child, env))
    return result, diagnostics


def describe(label, result):
    for key, value in result.items():
        if isinstance(value, dict):
            values = " ".join(f"{name}={v:.2f}" for name, v in value.items())
            print(f"{label} {key} {values}", flush=True)
        else:
            print(f"{label} {key}={value:.2f}", flush=True)


def measure(args, display, platform, usage, inspect=None):
    if args.frames:
        args.ready_marker = True
    if args.blocks is None:
        args.blocks = 1 if args.quick else 6
    runs, diagnostics = [], []
    with tempfile.TemporaryDirectory(prefix="rove-bench-") as directory:
        root = Path(directory).resolve()
        left, right = root / "left", root / "right"
        for folder, count in [(left, args.entries), (right, 40)]:
            folder.mkdir()
            for i in range(count):
                (folder / f"report-{i:07}.txt").touch(exist_ok=False)
        with platform(root, args) as (binary, env):
            for i in range(args.runs):
                scratch = root / f"launch-{i+1}"
                scratch.mkdir()
                result, notes = trial(scratch, (left, right), args, binary, env, usage, inspect)
                runs.append(result)
                if notes:
                    diagnostics.append(notes)
                if not args.json:
                    describe(f"run {i+1}", result)
                    for note in notes:
                        print(note, flush=True)
    middle = median(runs)
    if args.json:
        print(json.dumps(dict(display=display, entries=args.entries, quick=args.quick,
                              blocks=args.blocks, runs=runs, median=middle, diagnostics=diagnostics),
                         allow_nan=False))
    elif len(runs) > 1:
        describe("median", middle)
