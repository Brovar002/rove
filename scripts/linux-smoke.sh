#!/bin/sh
# Isolated graphical acceptance test for the packaged Linux executable.
set -eu
[ "$(id -u)" -ne 0 ] || { echo "Run the desktop smoke test as a regular user." >&2; exit 1; }
scratch=$(mktemp -d)
cleanup() {
    for pid in ${app:-} ${weston:-} ${wm:-} ${display:-}; do
        kill "$pid" 2>/dev/null || :
        wait "$pid" 2>/dev/null || :
    done
    rm -rf -- "${scratch:?}"
}
trap cleanup EXIT
trap 'exit 1' INT TERM HUP
tar -xzf "$1" -C "$scratch"
set -- "$scratch"/Rove-*-linux-*/bin/rove
test "$#" = 1 && test -x "$1"
binary=$1
export HOME="$scratch/home" XDG_RUNTIME_DIR="$scratch/runtime" LANG=C.UTF-8 SHELL=/bin/bash
export XDG_DATA_HOME="$HOME/data" XDG_CONFIG_HOME="$HOME/config" LP_NUM_THREADS=3
mkdir -m 700 "$HOME" "$XDG_RUNTIME_DIR"
unset WAYLAND_DISPLAY
Xvfb -displayfd 3 -screen 0 1480x940x24 -nolisten tcp 3>"$scratch/display" >"$scratch/xvfb.log" 2>&1 &
display=$!
for _ in $(seq 1 80); do [ ! -s "$scratch/display" ] || break; sleep .1; done
DISPLAY=:$(cat "$scratch/display")
export DISPLAY
openbox >"$scratch/wm.log" 2>&1 &
wm=$!
sleep 1
await_window() {
    for _ in $(seq 1 120); do
        id=$(xdotool search --onlyvisible "$1" "$2" 2>/dev/null | head -1)
        if [ -n "$id" ]; then
            timeout 6s xdotool windowactivate --sync "$id"
            return
        fi
        sleep .15
    done
    if [ -f "$base/weston.log" ]; then tail -20 "$base/weston.log" >&2; fi
    echo "Missing desktop window: $1" >&2
    exit 1
}
for desktop in x11 wayland; do
    base=$scratch/$desktop
    mkdir -p "$base/input" "$base/output" "$base/state" "$base/tasks"
    export ROVE_STATE_DIR="$base/state" ROVE_TASKS_DIR="$base/tasks"
    echo '{"version":1,"window":{"width":970,"height":602}}' >"$base/state/session.json"
    name="Мой файл.txt"
    printf 'Rove %s\n' "$desktop" >"$base/input/$name"
    if [ "$desktop" = x11 ]; then
        timeout 150s dbus-run-session -- "$binary" "$base/input" "$base/output" >"$base/launch.log" 2>&1 &
        app=$!
        await_window --name '^Rove$'
    else
        weston --backend=x11-backend.so --use-pixman --socket=wayland-window --width=1120 --height=750 --idle-time=0 >"$base/weston.log" 2>&1 &
        weston=$!
        await_window --class 'Weston Compositor'
        for _ in $(seq 1 80); do [ ! -S "$XDG_RUNTIME_DIR/wayland-window" ] || break; sleep .1; done
        env -u DISPLAY WAYLAND_DISPLAY=wayland-window timeout 150s dbus-run-session -- "$binary" "$base/input" "$base/output" >"$base/launch.log" 2>&1 &
        app=$!
    fi
    # Wait for the text and both panes, not just a mapped or black surface.
    for _ in $(seq 1 60); do
        kill -0 "$app"
        sleep .35
        timeout 5s import -window "$id" "$base/frame.png"
        colors=$(convert "$base/frame.png" -gravity center -crop 740x400+0+0 +repage -format '%k' info:)
        if [ "$colors" -gt 75 ]; then break; fi
    done
    test "$colors" -gt 75
    sleep .8
    # Exercise the actual transfer dialog on both display backends. F5 and
    # F6 share a mask, but only the latter may remove the selected source.
    mkdir -p "$base/input/atlas/target"
    printf 'source' >"$base/input/atlas/app.rs"
    printf 'cache' >"$base/input/atlas/target/cache.rs"
    printf 'notes' >"$base/input/atlas/notes.md"
    sleep 1
    # The terminal shares a window with a selected folder. A click on the
    # empty title bar must not route Return to that folder. The marker is
    # outside the pane so the original directory listing stays unchanged.
    xdotool key --delay 100 Home Down ctrl+shift+t
    sleep .8
    if [ "$desktop" = x11 ]; then
        printf 'printf sent >> ../terminal-enter' | xclip -selection clipboard >"$base/xclip.log" 2>&1
        xdotool key ctrl+shift+v
        sleep .35
        xdotool mousemove --window "$id" 285 20 click 1
    else
        # The nested compositor controls the window position.
        xdotool type --delay 25 'touch ../terminal-enter'
    fi
    sleep .25
    xdotool key Return
    for _ in $(seq 1 50); do
        if [ -f "$base/terminal-enter" ]; then break; fi
        sleep .15
    done
    test -f "$base/terminal-enter" || { echo "$desktop: terminal lost Return" >&2; exit 1; }
    if [ "$desktop" = x11 ]; then test "$(cat "$base/terminal-enter")" = sent; fi
    xdotool key ctrl+shift+w
    sleep .55
    echo "$desktop: terminal input stayed in the PTY"
    for action in F5 F6; do
        xdotool key --delay 100 Home Down "$action"
        sleep .35
        xdotool key alt+o
        sleep .25
        xdotool type --delay 35 '*.rs'
        xdotool key Tab
        sleep .2
        xdotool type --delay 35 target
        xdotool key --delay 120 alt+i alt+r Return
        for _ in $(seq 1 60); do
            if [ -f "$base/output/atlas/app.rs" ]; then break; fi
            sleep .15
        done
        sleep .45
        test "$(cat "$base/output/atlas/app.rs")" = source
        test ! -e "$base/output/atlas/target"
        test ! -e "$base/output/atlas/notes.md"
        test "$(cat "$base/input/atlas/target/cache.rs")" = cache
        test "$(cat "$base/input/atlas/notes.md")" = notes
        if [ "$action" = F6 ]; then
            test ! -e "$base/input/atlas/app.rs"
        else
            cmp "$base/input/atlas/app.rs" "$base/output/atlas/app.rs"
        fi
        xdotool key ctrl+z
        for _ in $(seq 1 60); do [ -d "$base/output/atlas" ] || break; sleep .15; done
        test ! -d "$base/output/atlas"
        test "$(cat "$base/input/atlas/app.rs")" = source
        sleep .45
    done
    echo "$desktop: filtered F5 and F6 with undo passed"
    mv "$base/input/atlas" "$base/tested-atlas"
    sleep .7
    xdotool key End
    sleep .2
    xdotool key ctrl+c
    sleep .15
    xdotool key Tab
    sleep .15
    xdotool key ctrl+v
    for _ in $(seq 1 60); do
        if cmp -s "$base/input/$name" "$base/output/$name"; then break; fi
        sleep .15
    done
    cmp "$base/input/$name" "$base/output/$name" || { tail -12 "$base/launch.log" >&2; exit 1; }
    # Repeat without changing keyboard focus to a clipboard helper.
    # A stale serial could otherwise paste the old filename a second time.
    sleep .55
    xdotool key ctrl+z
    for _ in $(seq 1 60); do [ -f "$base/output/$name" ] || break; sleep .15; done
    test ! -e "$base/output/$name"
    name="000 Second.txt"
    printf second > "$base/input/$name"
    sleep .9
    xdotool key Tab
    sleep .25
    xdotool key Home Down
    sleep .3
    xdotool key --delay 35 ctrl+c Tab ctrl+v
    for _ in $(seq 1 60); do
        if cmp -s "$base/input/$name" "$base/output/$name"; then break; fi
        sleep .15
    done
    cmp "$base/input/$name" "$base/output/$name"
    # A separate process must also be able to consume the URI list.
    if [ "$desktop" = wayland ]; then
        env -u DISPLAY WAYLAND_DISPLAY=wayland-window timeout 6s wl-paste --type text/uri-list --no-newline >"$base/uris"
    else
        timeout 6s xclip -selection clipboard -target text/uri-list -out >"$base/uris"
    fi
    python3 - "$base/uris" "$base/input/$name" <<'URIS'
from pathlib import Path
import sys
import urllib.parse
urls = [line for line in Path(sys.argv[1]).read_text().splitlines() if line and not line.startswith("#")]
if [urllib.parse.unquote(u) for u in urls] != ["file://" + sys.argv[2]]:
    raise SystemExit("Incorrect external file offer")
URIS
    sleep 1.3
    xdotool key ctrl+z
    for _ in $(seq 1 60); do [ -f "$base/output/$name" ] || break; sleep .15; done
    test ! -e "$base/output/$name"
    test -f "$base/input/$name"
    # Compare one file per pane. Opening a preview or pressing plain Enter
    # at a merge prompt must never change the target.
    left="$base/input/$name"
    right="$base/output/$name"
    printf 'first\nshared\nsecond\n' >"$left"
    printf 'old\nshared\nthird\n' >"$right"
    cp "$right" "$base/original"
    printf 'first\nshared\nthird\n' >"$base/merged"
    sleep 1
    xdotool key --delay 110 Home Down ctrl+q
    sleep .55
    xdotool key --delay 120 Escape Tab Home Down alt+d
    sleep .9
    xdotool key --delay 150 alt+Right Return
    sleep .45
    cmp "$base/original" "$right"
    xdotool key --delay 180 Escape alt+Right ctrl+Return
    for _ in $(seq 1 50); do cmp -s "$base/merged" "$right" && break; sleep .15; done
    cmp "$base/merged" "$right"
    sleep .55
    xdotool key --delay 180 ctrl+z ctrl+Return
    for _ in $(seq 1 50); do cmp -s "$base/original" "$right" && break; sleep .15; done
    cmp "$base/original" "$right"
    sleep .55
    xdotool key --delay 200 Escape Tab
    mv "$right" "$base/restored"
    echo "$desktop: file comparison, confirmation and undo passed"

    # Reopen the edited member without navigating back to it. Losing the
    # cursor after a save would send the second F4 to the parent row.
    archive="$base/output/project.zip"
    (cd "$base" && zip -q "$archive" original)
    cp "$archive" "$base/original.zip"
    sleep 1
    xdotool key --delay 140 Home Down Return
    sleep .9
    xdotool key Down
    for value in draft revised; do
        xdotool key F4
        sleep .9
        xdotool key ctrl+a
        xdotool type --delay 50 "$value"
        xdotool key ctrl+s
        for _ in $(seq 1 50); do
            [ "$(unzip -p "$archive" original)" != "$value" ] || break
            sleep .15
        done
        test "$(unzip -p "$archive" original)" = "$value"
        sleep .45
        xdotool key Escape
        sleep .4
    done
    xdotool key ctrl+z
    for _ in $(seq 1 50); do
        [ "$(unzip -p "$archive" original)" != draft ] || break
        sleep .15
    done
    test "$(unzip -p "$archive" original)" = draft
    sleep .45
    xdotool key ctrl+z
    for _ in $(seq 1 50); do cmp -s "$archive" "$base/original.zip" && break; sleep .15; done
    cmp "$archive" "$base/original.zip"
    echo "$desktop: ZIP F4 retained the cursor and two undos restored the original bytes"
    sleep .45
    xdotool key F7
    sleep .5
    xdotool type --delay 50 docs
    xdotool key Return
    for _ in $(seq 1 50); do
        if unzip -Z1 "$archive" | grep -Fxq 'docs/'; then break; fi
        sleep .15
    done
    unzip -Z1 "$archive" | grep -Fxq 'docs/'
    sleep .5
    xdotool key ctrl+z
    for _ in $(seq 1 50); do cmp -s "$archive" "$base/original.zip" && break; sleep .15; done
    cmp "$archive" "$base/original.zip"
    sleep .5
    xdotool key ctrl+w
    sleep .45
    mv "$archive" "$base/restored.zip"
    echo "$desktop: quick view, ZIP folder creation, undo and closing the archive passed"
    # The right pane is active. A plan must keep that direction
    # and keep replacements unchecked. Escape may never commit the plan.
    mkdir "$base/input/.git" "$base/output/.git"
    for path in changed .git/HEAD; do
        printf original >"$base/input/$path"
        printf replacement >"$base/output/$path"
    done
    printf selected >"$base/output/added"
    sleep 1
    xdotool key ctrl+shift+y
    sleep 1
    xdotool key ctrl+Return
    sleep .4
    xdotool key Escape
    sleep .4
    test ! -e "$base/input/added"
    xdotool key ctrl+Return
    sleep .4
    xdotool key Return
    for _ in $(seq 1 50); do
        [ ! -f "$base/input/added" ] || break
        sleep .15
    done
    cmp "$base/input/added" "$base/output/added"
    test "$(cat "$base/input/changed")" = original
    test "$(cat "$base/input/.git/HEAD")" = original
    sleep .6
    xdotool key Escape
    sleep .5
    # Search across a page boundary. Keep the results tab in the right pane,
    # edit the second of two equal basenames, and verify an undo and a redo.
    mkdir "$base/output/alpha" "$base/output/beta"
    python3 - "$base" <<'FAR'
from pathlib import Path
import sys
base = Path(sys.argv[1])
data = b"head\r\n" + b"content line\r\n" * 5500 + b"needle 42\r\nneedle 43\r\n"
(base / "output/alpha/report.rs").write_bytes(data)
(base / "output/beta/report.rs").write_bytes(data)
(base / "original").write_bytes(data)
(base / "updated").write_bytes(data.replace(b"needle", b"tested"))
FAR
    sleep .8
    xdotool key ctrl+shift+f
    sleep .5
    xdotool type --delay 35 'report.rs'
    xdotool key Tab
    xdotool type --delay 35 'needle'
    xdotool key Return
    sleep .7
    xdotool key alt+p
    sleep .6
    xdotool key End
    sleep .35
    xdotool key F3
    sleep 1.25
    xdotool key F4
    sleep 1.25
    xdotool key ctrl+h
    sleep .4
    xdotool type --delay 35 'needle'
    sleep .3
    xdotool key Tab
    xdotool type --delay 35 'tested'
    sleep .4
    xdotool key ctrl+Return
    sleep .5
    edited=$base/output/beta/report.rs
    for cmd in apply ctrl+z ctrl+y; do
        expected=$base/updated
        if [ "$cmd" != apply ]; then
            xdotool key "$cmd"
            sleep .4
        fi
        if [ "$cmd" = ctrl+z ]; then expected=$base/original; fi
        xdotool key ctrl+s
        for _ in $(seq 1 50); do
            if cmp -s "$expected" "$edited"; then break; fi
            sleep .15
        done
        cmp "$expected" "$edited"
        cmp "$base/original" "$base/output/alpha/report.rs"
        sleep .4
    done
    xdotool key Escape
    sleep .35
    xdotool key Escape
    sleep .8
    xdotool key End
    sleep .35
    xdotool key F5
    sleep .5
    xdotool key Return
    for _ in $(seq 1 50); do
        if cmp -s "$base/original" "$base/input/report.rs"; then break; fi
        sleep .15
    done
    cmp "$base/original" "$base/input/report.rs"
    echo "$desktop: results tab, F3 to F4, replace all, undo, redo and copy passed"
    xdotool key F10
    wait "$app"
    app=
    echo "$desktop: rendered $colors colors, pasted two distinct files, undid both copies and confirmed a right-to-left sync"
done
