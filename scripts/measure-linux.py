"""Measure an isolated Linux Rove release under Xvfb or nested Weston."""

from contextlib import contextmanager, ExitStack
import os
from pathlib import Path
import select
import subprocess
import time

from measure_gui import MIB, arguments, measure, process, require_running


TICKS = os.sysconf("SC_CLK_TCK")
PAGE_SIZE = os.sysconf("SC_PAGE_SIZE")


def usage(proc):
    # The comm field in /proc/PID/stat can contain spaces and parentheses.
    stat = Path(f"/proc/{proc.pid}/stat").read_text().rsplit(") ", 1)[1].split()
    cpu = (int(stat[11]) + int(stat[12])) / TICKS
    rss = int(stat[21]) * PAGE_SIZE / MIB
    return time.monotonic(), cpu, {"rss_mib": rss}


def service(stack, command, env, root):
    return stack.enter_context(process(command, env, root, stdout=subprocess.PIPE,
                                       stderr=subprocess.DEVNULL))


def announcement(child):
    if not select.select([child.stdout], [], [], 10)[0]:
        raise RuntimeError(f"No startup announcement from {child.args[0]}")
    value = child.stdout.readline().decode().strip()
    require_running(child)
    if not value:
        raise RuntimeError(f"Empty startup announcement from {child.args[0]}")
    return value


@contextmanager
def linux(root, args):
    binary = args.binary.resolve(strict=True)
    if not binary.is_file() or not os.access(binary, os.X_OK):
        raise ValueError("Expected a Linux Rove executable")
    runtime = root / "runtime"
    runtime.mkdir(mode=0o700)
    env = dict(HOME=str(root), XDG_DATA_HOME=str(root / "data"),
               XDG_CONFIG_HOME=str(root / "config"), XDG_CACHE_HOME=str(root / "cache"),
               XDG_RUNTIME_DIR=str(runtime), TMPDIR=str(root), PATH="/usr/bin:/bin",
               LANG="C.UTF-8", SHELL="/bin/bash", LP_NUM_THREADS="3")
    with ExitStack() as stack:
        # Keep Rove as the direct child so /proc samples exclude D-Bus and
        # the compositor. Never inherit a user's desktop or clipboard.
        bus = service(stack, ["dbus-daemon", "--session", "--nofork", "--print-address=1"],
                      env, root)
        env["DBUS_SESSION_BUS_ADDRESS"] = announcement(bus)
        # GPUI needs a Wayland seat. A nested Weston receives a virtual
        # keyboard from Xvfb, unlike the headless backend on Debian 12.
        display = service(stack, ["Xvfb", "-displayfd", "1", "-screen", "0",
                                  "1480x940x24", "-nolisten", "tcp"], env, root)
        env["DISPLAY"] = f":{int(announcement(display))}"
        wm = service(stack, ["openbox"], env, root)
        time.sleep(.5)
        require_running(wm)
        if args.display == "wayland":
            socket = "wayland-bench"
            weston = service(stack, ["weston", "--backend=x11-backend.so", "--use-pixman",
                                     f"--socket={socket}", "--width=1440", "--height=900",
                                     "--idle-time=0"], env, root)
            deadline = time.monotonic() + 10
            while not (runtime / socket).is_socket():
                require_running(weston)
                if time.monotonic() >= deadline:
                    raise RuntimeError("Weston socket did not appear")
                time.sleep(.025)
            time.sleep(.5)
            require_running(weston)
            del env["DISPLAY"]
            env["WAYLAND_DISPLAY"] = socket
        yield binary, env


if __name__ == "__main__":
    parser = arguments(__doc__)
    parser.add_argument("--binary", type=Path, required=True, help="path to the release executable")
    parser.add_argument("--display", choices=["x11", "wayland"], default="x11")
    options = parser.parse_args()
    if os.geteuid() == 0:
        parser.error("Use an ordinary desktop user")
    measure(options, options.display, linux, usage)
