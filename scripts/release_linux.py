"""Verify the assembled Linux release before smoke testing or signing."""

import argparse
import hashlib
from pathlib import Path, PurePosixPath
import tarfile
import tomllib

ROOT = Path(__file__).resolve().parents[1]
MACHINES = {"aarch64": 183, "x86_64": 62}
RESOURCES = {
    "share/rove/rove.gitignore": ROOT / "macos/rove.gitignore",
    "share/applications/dev.rove.desktop.desktop": ROOT / "linux/dev.rove.desktop.desktop",
    "share/icons/hicolor/512x512/apps/dev.rove.desktop.png": ROOT / "docs/images/icon.png",
    "share/doc/rove/LICENSE": ROOT / "LICENSE",
}
NOTICES = "share/doc/rove/THIRD_PARTY_NOTICES.txt"


def verify_archive(path, arch, version):
    """Check members in place. Never extract paths supplied by the tar file."""
    stem = f"Rove-{version}-linux-{arch}"
    if path.name != stem + ".tar.gz" or path.is_symlink() or not path.is_file():
        raise ValueError("Unexpected Linux archive name or type")
    files = {f"{stem}/{name}" for name in (*RESOURCES, NOTICES, "bin/rove")}
    directories = {str(d) for f in files for d in PurePosixPath(f).parents if d.parts}
    with tarfile.open(path, "r:gz") as archive:
        for member in archive:
            if member.isdir() and member.name in directories:
                directories.remove(member.name)
                continue
            if member.name not in files or member.type not in (tarfile.REGTYPE, tarfile.AREGTYPE):
                raise ValueError("Unexpected, duplicate or linked Linux archive member")
            files.remove(member.name)
            relative = member.name[len(stem) + 1:]
            mode = 0o755 if relative == "bin/rove" else 0o644
            if member.mode != mode or not 0 < member.size <= 256 * 1024 * 1024:
                raise ValueError("Invalid Linux archive file size or permissions")
            with archive.extractfile(member) as file:
                data = file.read()
            if relative == "bin/rove":
                # ELF64 little-endian e_machine identifies the target independently
                # of the name of the asset and the CPU running this verifier.
                if (len(data) < 64 or not data.startswith(b"\x7fELF\x02\x01\x01")
                        or int.from_bytes(data[18:20], "little") != MACHINES[arch]):
                    raise ValueError("Linux archive contains the wrong executable architecture")
                if f"ROVE_BUILD_VERSION[{version}]".encode() not in data:
                    raise ValueError("Linux archive contains the wrong executable version")
            elif relative == NOTICES:
                header = f"This inventory covers normal Cargo dependencies for {arch}-unknown-linux-gnu."
                if header.encode() not in data.splitlines():
                    raise ValueError("Linux dependency inventory is for another platform")
            elif data != RESOURCES[relative].read_bytes():
                raise ValueError("Linux archive resources differ from the checkout")
    if files or directories:
        raise ValueError("Linux archive is incomplete")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("arch", choices=MACHINES)
    parser.add_argument("--dist", default=ROOT / "dist", type=Path)
    args = parser.parse_args()
    with (ROOT / "Cargo.toml").open("rb") as cargo:
        version = tomllib.load(cargo)["package"]["version"]
    archive = args.dist / f"Rove-{version}-linux-{args.arch}.tar.gz"
    if set(args.dist.iterdir()) != {archive}:
        raise SystemExit("Expected exactly one newly built Linux archive")
    verify_archive(archive, args.arch, version)
    with archive.open("rb") as file:
        digest = hashlib.file_digest(file, "sha256").hexdigest()
    with (args.dist / "SHA256SUMS").open("x", encoding="utf-8") as sums:
        sums.write(f"{digest}  {archive.name}\n")


if __name__ == "__main__":
    main()
