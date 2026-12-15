#!/usr/bin/env python3
"""Refresh the bundled Rust dependency notices from a populated Cargo cache."""

import argparse
import json
import os
import re
import shutil
import subprocess
from collections import defaultdict
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
MACOS = ROOT / "macos"
OUTPUT = MACOS / "THIRD_PARTY_NOTICES.txt"
TARGETS = ("aarch64-apple-darwin", "x86_64-apple-darwin")
NOTICE = re.compile(r"^(?:licen[cs]e|unlicense|copying|notice|copyright)(?:[._-]|$)", re.I)


def packages(target):
    cargo = os.environ.get("CARGO") or shutil.which("cargo") or Path.home() / ".cargo/bin/cargo"
    data = json.loads(subprocess.check_output(
        [cargo, "metadata", "--frozen", "--format-version", "1", "--filter-platform", target],
        cwd=ROOT,
    ))
    # Metadata alone can include optional edges enabled only by a build
    # dependency. Use the actual target feature resolution for the index.
    # CI forces color in logs. Keep the duplicate marker "(*)" plain for parsing.
    tree = subprocess.check_output(
        [cargo, "tree", "--frozen", "--color", "never", "--target", target,
         "--edges", "normal,no-proc-macro", "--prefix", "none", "--format", "{p}"],
        cwd=ROOT, text=True,
    )
    registry = {
        f"{p['name']} v{p['version']}": p for p in data["packages"]
        if p["source"] == "registry+https://github.com/rust-lang/crates.io-index"
    }
    # The first line is Rove itself. Fail on unfamiliar sources instead of
    # accidentally attributing a local or patched crate to crates.io.
    for line in sorted(set(tree.splitlines()[1:])):
        key = line.removesuffix(" (*)")
        if key not in registry:
            raise ValueError(f"Review source attribution for {key}")
        yield registry[key]


def read(path):
    if path.is_symlink() or not path.is_file():
        raise ValueError(f"Expected a regular notice file at {path}")
    return path.read_text(encoding="utf-8").strip()


def notice_texts(package):
    directory = Path(package["manifest_path"]).parent
    files = sorted(f for f in directory.iterdir() if f.is_file() and NOTICE.match(f.name))
    if files:
        return [read(path) for path in files]

    # Some crates omit standalone notices from their published archives.
    # Preserve upstream project notices and use a shared text only where the
    # manifest offers that license. Review new exceptions during upgrades.
    name, version = package["name"], package["version"]
    license_id = package["license"]
    extra = MACOS / "notices"
    if (name, version) in {("blade-graphics", "0.7.1"), ("blade-util", "0.3.0")}:
        return [read(extra / "LICENSE-BLADE-MIT")]
    if (name, version) == ("taffy", "0.9.0"):
        return [read(extra / "LICENSE-TAFFY-MIT")]
    if package["repository"] == "https://github.com/madsmtm/objc2" and "MIT" in license_id:
        return [read(extra / "LICENSE-OBJC2-NOTICE"), read(MACOS / "LICENSE-IMAGE-MIT")]
    if (name, version) in {
        ("block", "0.1.6"), ("malloc_buf", "0.0.6"),
        ("objc_exception", "0.1.2"), ("seahash", "4.1.0"),
    } and license_id == "MIT":
        return [read(MACOS / "LICENSE-IMAGE-MIT")]
    if license_id == "CC0-1.0":
        return [read(extra / "LICENSE-CC0")]
    if license_id in {
        "Apache-2.0", "Apache-2.0 OR MIT", "MIT OR Apache-2.0", "MIT/Apache-2.0",
        "MIT / Apache-2.0", "MIT OR Apache-2.0 OR Zlib",
    }:
        return [read(MACOS / "LICENSE-IMAGE-APACHE")]
    raise ValueError(f"Review missing license text for {name} {version} ({license_id})")


def generate():
    crates = {(p["name"], p["version"]): p for target in TARGETS for p in packages(target)}
    lines = [
        "Rove for macOS — third-party notices",
        "===================================",
        "",
        "These components retain their own licenses. The Rove license applies",
        "only to Rove's original work. The GPUI input example was adapted for",
        "Rove's event handling, styling, scrolling and text input support.",
        "See the gpui entry for its Apache 2.0 license and attribution.",
        "",
        "This inventory covers normal Cargo dependencies for Apple Silicon and",
        "Intel Macs. It excludes build-only tools, proc macros and dev dependencies.",
        "Some entries apply to only one architecture or may be optimized out.",
        "The index lists the license options declared in each Cargo manifest.",
        "Identical texts are grouped below. For crates with no bundled license",
        "file, a shared text for one available license or a project notice is used.",
        "",
        "The source for each unmodified crate, including MPL-licensed code,",
        "is available at its versioned URL below.",
        "",
        "Dependency index",
        "----------------",
    ]
    notices = defaultdict(list)
    for (name, version), package in sorted(crates.items()):
        title = f"{name} {version}"
        lines.extend(["", f"{title} — {package['license']}",
                      f"https://crates.io/crates/{name}/{version}"])
        # Cargo author metadata can include email addresses. Only add the
        # names here. Leave the actual upstream notice text intact.
        authors = [re.sub(r"\s*<[^>]*>", "", person).strip() for person in package["authors"]]
        names = [name for name in authors if name and "@" not in name]
        if names:
            lines.append("Authors: " + ", ".join(names))
        for text in dict.fromkeys(notice_texts(package)):
            notices[text].append(title)

    lines.extend(["", "License texts and acknowledgments", "---------------------------------"])
    for text, projects in notices.items():
        lines.extend(["", "=" * 72, *projects, "-" * 72, text])
    return "\n".join(lines) + "\n", len(crates), len(notices)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", help="fail if the committed notices are stale")
    args = parser.parse_args()
    content, count, texts = generate()
    if args.check:
        if not OUTPUT.is_file() or OUTPUT.read_text(encoding="utf-8") != content:
            raise SystemExit("Stale third-party notices. Run python3 scripts/update-notices.py")
    else:
        OUTPUT.write_text(content, encoding="utf-8")
    print(f"{count} packages, {texts} distinct notice texts")


if __name__ == "__main__":
    main()
