"""Assemble an offline preview from existing build artifacts using the CI assets step.

Each input directory must contain only the packages for that platform and
SHA256SUMS. The combined --linux option takes both tarballs and one checksum
list. No credentials, Apple services, Git installation or GitHub CLI are needed.
"""

import argparse
import hashlib
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import zipfile

ROOT = Path(__file__).resolve().parents[1]
# Use only the verifier shipped with this trusted checkout, including under -I.
sys.path.insert(0, str(ROOT / "scripts"))
from release_linux import verify_archive


def assets_program():
    """Fail closed if the trusted workflow no longer contains one Python-only step."""
    workflow = (ROOT / ".github/workflows/macos.yml").read_text(encoding="utf-8")
    marker = "\n        id: assets\n"
    if workflow.count(marker) != 1:
        raise ValueError("Expected one assets step")
    step = workflow.split(marker)[1].split("\n      - ", 1)[0].rstrip()
    run = step.partition("\n        run: |\n")[2].splitlines()
    if not run or run[0] != "          python3 -I -S - <<'PY'" or run[-1] != "          PY":
        raise ValueError("The workflow assets step changed. Review it before assembling a preview.")
    if any(line and not line.startswith("          ") for line in run):
        raise ValueError("Unexpected workflow indentation")
    return "\n".join(line[10:] for line in run[1:-1]) + "\n"


def manifest(directory, names):
    if directory.is_symlink() or not directory.is_dir():
        raise ValueError(f"Expected an artifact directory at {directory}")
    files = list(directory.iterdir())
    if ({p.name for p in files} != {*names, "SHA256SUMS"}
            or any(p.is_symlink() or not p.is_file() for p in files)):
        raise ValueError(f"Unexpected files or missing packages in {directory}")
    return (directory / "SHA256SUMS").read_bytes()


def assemble(args):
    with (ROOT / "Cargo.toml").open("rb") as cargo:
        version = tomllib.load(cargo)["package"]["version"]
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+(?:-[a-z0-9.-]+)?", version):
        raise ValueError("Invalid Cargo version")
    stem = "Rove-" + version
    mac = [stem + "-macos-arm64.dmg", stem + "-source.zip"]
    linux = {arch: f"{stem}-linux-{arch}.tar.gz" for arch in ("aarch64", "x86_64")}
    inputs = {"macos": (args.macos, mac, manifest(args.macos, mac))}
    if args.linux:
        # Keep the supplied hashes. Recomputing them here could mask a changed archive.
        lines = manifest(args.linux, linux.values()).splitlines()
        for arch, name in linux.items():
            matches = [line for line in lines if line.endswith(b"  " + name.encode())]
            if len(lines) != 2 or len(matches) != 1:
                raise ValueError("Expected one checksum per Linux package")
            inputs[arch] = args.linux, [name], matches[0] + b"\n"
    else:
        for arch, name in linux.items():
            directory = getattr(args, arch)
            inputs[arch] = directory, [name], manifest(directory, [name])

    output = args.output.absolute()
    if os.path.lexists(output):
        raise ValueError("Use a new preview output directory")
    if any(output.resolve().is_relative_to(d.resolve()) for d, _, _ in inputs.values()):
        raise ValueError("Keep the preview output separate from all inputs")
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output.parent) as scratch:
        work = Path(scratch)
        changelog = (ROOT / "CHANGELOG.md").read_bytes()
        # The URL is used only to format links in the local notes.
        env = {
            "GITHUB_REF_NAME": "v" + version,
            "GITHUB_SERVER_URL": "https://github.com",
            "GITHUB_REPOSITORY": "Brovar002/rove",
            "VERIFIED_CHANGELOG": hashlib.sha256(changelog).hexdigest(),
            "RUNNER_TEMP": str(work),
        }
        for platform, (directory, names, sums) in inputs.items():
            target = work / platform
            target.mkdir()
            for name in names:
                shutil.copyfile(directory / name, target / name)
            (target / "SHA256SUMS").write_bytes(sums)
            env[platform.upper() + "_MANIFEST"] = hashlib.sha256(sums).hexdigest()
        for arch, name in linux.items():
            verify_archive(work / arch / name, arch, version)
        with zipfile.ZipFile(work / "macos" / mac[1]) as archive:
            if archive.getinfo(stem + "/CHANGELOG.md").file_size != len(changelog):
                raise ValueError("Changelog length differs from the checkout")
        # No shell, no imported artifact code, and no inherited credentials.
        subprocess.run([sys.executable, "-I", "-S", "-"], cwd=work, env=env,
                       text=True, input=assets_program(), check=True, timeout=120)
        output.mkdir()
        (work / "packages").rename(output / "packages")
        (work / "notes.md").rename(output / "notes.md")
    print(f"Offline preview in {output}. No signing, notarization or publication performed.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--macos", type=Path, required=True, help="DMG, source ZIP and SHA256SUMS")
    parser.add_argument("--linux", type=Path, help="both Linux archives and SHA256SUMS")
    parser.add_argument("--aarch64", type=Path, help="Linux ARM64 artifact directory")
    parser.add_argument("--x86-64", type=Path, help="Linux x86-64 artifact directory")
    parser.add_argument("--output", type=Path, required=True, help="new directory for packages/ and notes.md")
    args = parser.parse_args()
    if (args.linux and (args.aarch64 or args.x86_64)) or (not args.linux and not (args.aarch64 and args.x86_64)):
        parser.error("Choose either --linux or both --aarch64 and --x86-64")
    try:
        assemble(args)
    except (OSError, ValueError, KeyError, tarfile.TarError, zipfile.BadZipFile, subprocess.SubprocessError) as error:
        parser.exit(1, f"Preview assembly failed. {error}\n")


if __name__ == "__main__":
    main()
