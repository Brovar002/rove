"""Build a local preview and share packaging and verification with signed releases."""

import ctypes
import hashlib
import os
import plistlib
import re
import subprocess
import sys
import tempfile
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
DIST = ROOT / "dist"
APP = DIST / "Rove.app"
DISK = "/usr/bin/hdiutil"
WINDOW = ((180, 160), (680, 420))
POSITIONS = {"Rove.app": (175, 161), "Applications": (505, 161)}
# Keep Finder's optional hidden-file view clear of the installer artwork.
SUPPORT = {".VolumeIcon.icns": (175, 620), ".background.tiff": (505, 620)}
ICON_SIZE = 110


def require(condition, message):
    if not condition:
        raise SystemExit(message)


def run(*args):
    subprocess.run(args, cwd=ROOT, check=True)


def private_command(*args, operation, diagnostics=False):
    """Keep signing credentials and tool diagnostics out of the public job log."""
    env = {k: os.environ[k] for k in ("HOME", "TMPDIR", "DEVELOPER_DIR") if k in os.environ}
    env.update(PATH="/usr/bin:/bin:/usr/sbin:/sbin", LC_ALL="C")
    try:
        # Never render an exception with its argv. Apple tools take passwords
        # on the command line and can include account details on either stream.
        result = subprocess.run(args, env=env, stdin=subprocess.DEVNULL,
                                capture_output=True, check=False)
    except (OSError, ValueError, subprocess.SubprocessError):
        raise SystemExit(f"{operation} could not run") from None
    require(result.returncode == 0, f"{operation} failed (exit {result.returncode})")
    data = result.stderr if diagnostics else result.stdout
    return data.decode("utf-8", errors="replace")


def bundle_resources():
    paths = [ROOT / "LICENSE", ROOT / "macos/Rove.icns", ROOT / "macos/rove.gitignore",
             ROOT / "macos/THIRD_PARTY_NOTICES.txt", *(ROOT / "macos").glob("LICENSE-*")]
    for path in paths:
        check_public_file(path)
    return paths


def check_public_file(path):
    private = {".p12", ".pfx", ".p8", ".cer", ".pem", ".key", ".keychain", ".keychain-db",
               ".certsigningrequest"}
    require(path.is_file() and path.resolve() == path and path.suffix.lower() not in private,
            f"Unexpected release file: {path.name}")


def check_app(app, version):
    info = plistlib.loads((app / "Contents/Info.plist").read_bytes())
    require(re.fullmatch(r"\d+\.\d+\.\d+(-[a-z0-9.-]+)?", version), "Invalid version")
    require(info["CFBundleShortVersionString"] == version.split("-")[0]
            and info["CFBundleGetInfoString"] == f"Rove {version}",
            "Cargo and macOS versions differ")
    require(info["CFBundleIdentifier"] == "dev.rove.desktop"
            and info["CFBundleExecutable"] == "rove"
            and info["CFBundleIconFile"] == "Rove.icns", "Incorrect bundle metadata")
    exe = app / "Contents/MacOS/rove"
    resources = app / "Contents/Resources"
    for src in bundle_resources():
        require((resources / src.name).read_bytes() == src.read_bytes(),
                f"Missing or modified resource: {src.name}")
    binary = exe.read_bytes()
    require(f"ROVE_BUILD_VERSION[{version}]".encode() in binary, "Wrong executable version")
    for marker in (b"/Users/", b"/private/var/folders/", b"/private/tmp/", os.fsencode(ROOT)):
        require(marker not in binary, "A machine-specific build path remains in the binary")
    private_command("/usr/bin/codesign", "--verify", "--strict", app,
                    operation="Verify application signature")
    arch = private_command("/usr/bin/lipo", "-archs", exe, operation="Read architecture").strip()
    require(arch in ("arm64", "x86_64"), "Unexpected application architecture")
    return arch


def install(app, version):
    check_app(app, version)
    require(app.name == APP.name and app.parent.parent == DIST, "Unexpected staging path")
    require(not APP.is_symlink(), "Refusing to overwrite a symlink")
    if not APP.exists():
        app.rename(APP)
        return
    info = plistlib.loads((APP / "Contents/Info.plist").read_bytes())
    require(info.get("CFBundleIdentifier") == "dev.rove.desktop", "Unexpected existing app")
    # Swap the complete bundles on the same volume. A failed build never
    # replaces the previous app or mutates a running executable in place.
    libc = ctypes.CDLL("/usr/lib/libSystem.B.dylib", use_errno=True)
    swap = libc.renamex_np
    swap.argtypes = [ctypes.c_char_p, ctypes.c_char_p, ctypes.c_uint]
    swap.restype = ctypes.c_int
    if swap(os.fsencode(app), os.fsencode(APP), 2) != 0:  # RENAME_SWAP
        code = ctypes.get_errno()
        raise OSError(code, os.strerror(code))


def check_layout(mount):
    from ds_store import DSStore
    from mac_alias import Alias

    visible = {p.name for p in mount.iterdir() if not p.name.startswith(".")}
    require(visible == set(POSITIONS), f"Unexpected Finder items: {visible}")
    with DSStore.open(str(mount / ".DS_Store"), "r") as store:
        window, view = store["."]["bwsp"], store["."]["icvp"]
        require(store["."]["icvl"] == (b"type", b"icnv"), "Expected Finder icon view")
        require(not window["ShowToolbar"] and not window["ShowSidebar"], "Unexpected Finder chrome")
        bounds = tuple(map(int, re.findall(r"\d+", window["WindowBounds"])))
        require(bounds == WINDOW[0] + WINDOW[1], "Incorrect Finder window bounds")
        require(view["iconSize"] == ICON_SIZE and view["arrangeBy"] == "none", "Incorrect icon layout")
        for name, point in (POSITIONS | SUPPORT).items():
            require(store[name]["Iloc"] == point, f"Wrong position for {name}")
        background = mount / ".background.tiff"
        alias = Alias.from_bytes(view["backgroundImageAlias"])
        require(view["backgroundType"] == 2 and alias.target.cnid == background.stat().st_ino,
                "The Finder background alias points at the wrong file")
    require((mount / ".VolumeIcon.icns").read_bytes() == (ROOT / "macos/Rove.icns").read_bytes(),
            "The volume icon is missing or stale")


def disk_image(work, version, arch):
    import dmgbuild

    # Keep both resolutions beside each other so dmgbuild can assemble a
    # single multi-resolution TIFF. Finder draws the real draggable icons.
    # The dedicated signing runner has no Cargo build directory.
    cache = ROOT / "target/dmg-swift-cache"
    cache.mkdir(parents=True, exist_ok=True)
    run("/usr/bin/swift", "-module-cache-path", cache,
        ROOT / "scripts/dmg-background.swift", work, version, arch)
    dest = work / f"Rove-{version}-macos-{arch}.dmg"
    dmgbuild.build_dmg(str(dest), "Rove Installer", settings={
        "format": "UDZO",
        "filesystem": "HFS+",
        "files": [str(APP)],
        "symlinks": {"Applications": "/Applications"},
        "icon": str(ROOT / "macos/Rove.icns"),
        # SetFile -a E would attach FinderInfo to the signed application.
        # Let Finder use the user's normal extension visibility setting.
        "background": str(work / "install.png"),
        "window_rect": WINDOW,
        "icon_locations": POSITIONS | SUPPORT,
        "icon_size": ICON_SIZE,
        "text_size": 13,
        "default_view": "icon-view",
        "show_toolbar": False,
        "show_sidebar": False,
        "show_status_bar": False,
        "show_pathbar": False,
    })
    verify_image(work, dest, version, arch)
    return dest


def verify_image(work, dest, version, arch, inspect_app=None):
    private_command(DISK, "verify", "-quiet", dest, operation="Verify disk image")
    mount = work / "verify"
    mount.mkdir()
    private_command(DISK, "attach", "-quiet", "-readonly", "-nobrowse", "-noautoopen",
                    "-mountpoint", mount, dest, operation="Mount disk image")
    try:
        require(os.readlink(mount / "Applications") == "/Applications", "Bad Applications link")
        check_layout(mount)
        installed = mount / APP.name
        require(check_app(installed, version) == arch, "Wrong app in disk image")
        executable = "Contents/MacOS/rove"
        require((installed / executable).read_bytes() == (APP / executable).read_bytes(),
                "The installer contains a different executable")
        if inspect_app:
            inspect_app(installed)
    finally:
        private_command(DISK, "detach", "-quiet", mount, operation="Unmount disk image")


def source_archive(work, version):
    # Allowlist the source tree. Never package a whole working directory,
    # Cargo output, VCS state, local test data or unpublished recovery files.
    patterns = (
        "Cargo.toml", "Cargo.lock", "LICENSE", "README.md", "CHANGELOG.md", "build.rs",
        ".gitignore", ".github/workflows/*.yml", "src/**/*.rs", "tests/**/*.rs",
        "locales/*.json", "docs/*.md", "docs/images/*.png", "macos/Info.plist",
        "macos/Rove.icns", "macos/rove.gitignore", "macos/LICENSE-*", "macos/notices/LICENSE-*",
        "linux/dev.rove.desktop.desktop",
        "macos/notices/README.md",
        "macos/THIRD_PARTY_NOTICES.txt", "scripts/*.py", "scripts/*.sh", "scripts/*.swift",
        "scripts/requirements-dmg.txt",
    )
    dest = work / f"Rove-{version}-source.zip"
    paths = set()
    for pattern in patterns:
        files = list(ROOT.glob(pattern))
        require(files, f"No release files for {pattern}")
        paths.update(files)
    with zipfile.ZipFile(dest, "x", compression=zipfile.ZIP_DEFLATED) as archive:
        for path in sorted(paths):
            rel = path.relative_to(ROOT)
            check_public_file(path)
            require(not any(p.startswith(".") and p not in (".github", ".gitignore")
                            for p in rel.parts), f"Private path in source tree: {rel}")
            archive.write(path, f"Rove-{version}/{rel}")
    with zipfile.ZipFile(dest) as archive:
        require(archive.testzip() is None, "Source archive failed verification")
    return dest


def release():
    if sys.version_info < (3, 11):
        raise SystemExit("Packaging requires Python 3.11 or later. See docs/releasing.md.")
    from importlib.util import find_spec
    require(all(find_spec(module) for module in ("dmgbuild", "ds_store", "mac_alias")),
            "Install the pinned tools in scripts/requirements-dmg.txt. See docs/releasing.md.")
    run(ROOT / "scripts/build-macos.sh")
    run(sys.executable, ROOT / "scripts/update-notices.py", "--check")
    info = plistlib.loads((APP / "Contents/Info.plist").read_bytes())
    version = info["CFBundleGetInfoString"].removeprefix("Rove ")
    arch = check_app(APP, version)
    with tempfile.TemporaryDirectory(dir=DIST) as directory:
        work = Path(directory)
        save_packages(work, version, disk_image(work, version, arch))


def save_packages(work, version, image):
    # A stapled DMG has different bytes. Always digest the final deliverables.
    items = [source_archive(work, version), image]
    checksums = work / "SHA256SUMS"
    checksums.write_text("".join(
        f"{hashlib.sha256(path.read_bytes()).hexdigest()}  {path.name}\n" for path in items
    ), encoding="utf-8")
    for path in [*items, checksums]:
        if path.parent != DIST:
            path.replace(DIST / path.name)
        print(f"Verified {DIST / path.name}")


if __name__ == "__main__":
    if len(sys.argv) == 1:
        release()
    elif len(sys.argv) == 4 and sys.argv[1] == "install":
        install(Path(sys.argv[2]), sys.argv[3])
    else:
        raise SystemExit("Usage: python3 scripts/release.py")
