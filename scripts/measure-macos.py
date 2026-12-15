"""Measure an isolated release process while its local directories change."""

import argparse
import ctypes
from pathlib import Path
import plistlib
import shutil
import subprocess
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
SYSTEM = ctypes.CDLL("/usr/lib/libSystem.B.dylib", use_errno=True)
SCALE = (ctypes.c_uint32 * 2)()
if SYSTEM.mach_timebase_info(ctypes.byref(SCALE)) != 0:
    raise RuntimeError("Cannot read the Mach clock scale")


def usage(proc):
    if proc.poll() is not None:
        raise RuntimeError(f"Rove exited unexpectedly ({proc.returncode})")
    # rusage_info_v0 in sys/resource.h starts with a 16-byte UUID.
    data = (ctypes.c_uint64 * 12)()
    if SYSTEM.proc_pid_rusage(proc.pid, 0, ctypes.byref(data)) != 0:
        raise OSError(ctypes.get_errno(), "proc_pid_rusage failed")
    cpu = (data[2] + data[3]) * SCALE[0] / SCALE[1] / 1e9
    return time.monotonic(), cpu, data[8] / 2**20, data[9] / 2**20


def sample(proc, phase, before):
    now = usage(proc)
    elapsed = now[0] - before[0]
    cpu = 100 * (now[1] - before[1]) / elapsed
    print(f"{phase:<12} {elapsed:6.1f}s  CPU {cpu:6.2f}% of one core  "
          f"RSS {now[2]:6.1f} MiB  footprint {now[3]:6.1f} MiB", flush=True)


def leaks(proc, env):
    usage(proc)
    check = subprocess.run(
        ["/usr/bin/leaks", "--noContent", "--quiet", str(proc.pid)], env=env,
        capture_output=True, text=True, timeout=30,
    )
    summary = [line for line in check.stdout.splitlines() if "leaks for" in line]
    if not summary or check.returncode not in (0, 1):
        raise RuntimeError(f"leaks failed ({check.returncode}) {check.stderr[:300]}")
    print(*summary, flush=True)


def run(root, args):
    # A separate bundle ID keeps macOS from reusing a running Rove instance.
    bundle = root / "Rove Bench.app"
    shutil.copytree(ROOT / "dist/Rove.app", bundle)
    plist = bundle / "Contents/Info.plist"
    metadata = plistlib.loads(plist.read_bytes())
    metadata.update(CFBundleName="Rove Bench", CFBundleDisplayName="Rove Bench",
                    CFBundleIdentifier="dev.rove.localbench")
    plist.write_bytes(plistlib.dumps(metadata))
    subprocess.run(["/usr/bin/codesign", "--force", "--sign", "-", "--timestamp=none",
                    bundle], check=True)
    env = dict(HOME=str(root), ROVE_STATE_DIR=str(root / "state"),
               ROVE_TASKS_DIR=str(root / "tasks"), TMPDIR=str(root),
               PATH="/usr/bin:/bin", LANG="en_US.UTF-8")
    left, right = root / "left", root / "right"
    for folder, count in [(left, 2048), (right, 40)]:
        folder.mkdir()
        for i in range(count):
            (folder / f"report-{i:06}.txt").touch()
    proc = subprocess.Popen([bundle / "Contents/MacOS/rove", left, right],
                            env=env, cwd=root)
    try:
        time.sleep(4)
        start = usage(proc)
        time.sleep(15)
        sample(proc, "idle", start)
        if args.leaks or args.leaks_each:
            leaks(proc, env)
        for block in range(args.blocks):
            start = usage(proc)
            for batch in range(60):
                for folder in (left, right):
                    for i in range(8):
                        path = folder / f"sample-{i}.txt"
                        if batch % 2:
                            path.unlink()
                        else:
                            path.write_text(f"round {block} batch {batch}")
                time.sleep(0.5)
            sample(proc, f"block {block + 1}", start)
            if args.leaks_each:
                leaks(proc, env)
        time.sleep(3)
        start = usage(proc)
        time.sleep(15)
        sample(proc, "idle again", start)
        if args.leaks or args.leaks_each:
            leaks(proc, env)
    finally:
        if proc.poll() is None:
            proc.terminate()
            proc.wait(timeout=10)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--blocks", type=int, default=6,
                        help="number of 30-second change bursts")
    parser.add_argument("--leaks", action="store_true", help="run leaks before and after")
    parser.add_argument("--leaks-each", action="store_true",
                        help="also sample leaks after every block")
    options = parser.parse_args()
    if not 1 <= options.blocks <= 120:
        parser.error("--blocks must be between 1 and 120")
    with tempfile.TemporaryDirectory(prefix="rove-bench-") as directory:
        run(Path(directory).resolve(), options)
