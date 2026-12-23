"""Measure a separate copy of the macOS Rove release on synthetic folders."""

from contextlib import contextmanager
import ctypes
from pathlib import Path
import plistlib
import shutil
import subprocess
import time

from measure_gui import MIB, ROOT, arguments, measure


SYSTEM = ctypes.CDLL("/usr/lib/libSystem.B.dylib", use_errno=True)
SCALE = (ctypes.c_uint32 * 2)()
if SYSTEM.mach_timebase_info(ctypes.byref(SCALE)) != 0:
    raise RuntimeError("Cannot read the Mach clock scale")


def usage(proc):
    # rusage_info_v0 in sys/resource.h starts with a 16-byte UUID.
    data = (ctypes.c_uint64 * 12)()
    if SYSTEM.proc_pid_rusage(proc.pid, 0, ctypes.byref(data)) != 0:
        raise OSError(ctypes.get_errno(), "proc_pid_rusage failed")
    cpu = (data[2] + data[3]) * SCALE[0] / SCALE[1] / 1e9
    memory = {"rss_mib": data[8] / MIB, "footprint_mib": data[9] / MIB}
    return time.monotonic(), cpu, memory


def leaks(proc, env):
    check = subprocess.run(
        ["/usr/bin/leaks", "--noContent", "--quiet", str(proc.pid)], env=env,
        capture_output=True, text=True, timeout=30,
    )
    summary = [line for line in check.stdout.splitlines() if "leaks for" in line]
    if not summary or check.returncode not in (0, 1):
        raise RuntimeError(f"leaks failed ({check.returncode}) {check.stderr[:300]}")
    return " ".join(summary)


@contextmanager
def macos(root, args):
    # A separate bundle ID keeps macOS from reusing a running Rove instance.
    bundle = root / "Rove Bench.app"
    shutil.copytree(args.bundle, bundle, symlinks=True)
    plist = bundle / "Contents/Info.plist"
    if plist.is_symlink() or plist.parent.is_symlink():
        raise ValueError("Expected a regular Info.plist")
    metadata = plistlib.loads(plist.read_bytes())
    metadata.update(CFBundleName="Rove Bench", CFBundleDisplayName="Rove Bench",
                    CFBundleIdentifier="dev.rove.localbench")
    plist.write_bytes(plistlib.dumps(metadata))
    subprocess.run(["/usr/bin/codesign", "--force", "--sign", "-", "--timestamp=none",
                    bundle], check=True)
    env = dict(HOME=str(root), CFFIXED_USER_HOME=str(root), TMPDIR=str(root),
               PATH="/usr/bin:/bin", LANG="en_US.UTF-8")
    yield bundle / "Contents/MacOS/rove", env


if __name__ == "__main__":
    parser = arguments(__doc__)
    parser.add_argument("--bundle", type=Path, default=ROOT / "dist/Rove.app")
    parser.add_argument("--leaks", action="store_true", help="run leaks before and after")
    parser.add_argument("--leaks-each", action="store_true",
                        help="also sample leaks after every block")
    options = parser.parse_args()
    measure(options, "macos", macos, usage, leaks if options.leaks or options.leaks_each else None)
