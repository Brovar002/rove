"""Exercise artifact selection without a compiler or network."""
import json
import plistlib
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import release

from cargo_binary import executable


class BinaryTests(unittest.TestCase):
    def test_only_the_current_target_is_packaged(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder).resolve()
            old = root / "release" / "rove"
            new = root / "aarch64-unknown-linux-gnu" / "release" / "rove"
            for path in (old, new):
                path.parent.mkdir(parents=True)
                path.touch()

            def record(path, test=False):
                return json.dumps(dict(reason="compiler-artifact", target=dict(kind=["bin"], name="rove"),
                                       manifest_path=str(root / "Cargo.toml"), executable=str(path),
                                       profile=dict(test=test))) + "\n"
            self.assertEqual(executable(record(old, True) + record(new), root), new)
            for log in ("", record(old, True), record(old) + record(new), record(root / "missing")):
                with self.assertRaises(ValueError):
                    executable(log, root)

    def test_macos_rejects_an_undelimited_version_and_a_different_prerelease(self):
        with tempfile.TemporaryDirectory() as folder:
            app = Path(folder)
            binary = app / "Contents/MacOS/rove"
            binary.parent.mkdir(parents=True)
            (app / "Contents/Info.plist").write_bytes(plistlib.dumps(dict(
                CFBundleShortVersionString="0.1.1", CFBundleGetInfoString="Rove 0.1.1",
                CFBundleIdentifier="dev.rove.desktop", CFBundleExecutable="rove",
                CFBundleIconFile="Rove.icns")))
            with patch.object(release, "bundle_resources", return_value=[]), \
                    patch.object(release, "private_command", return_value="arm64"):
                for marker in (b"0.1.1", b"ROVE_BUILD_VERSION[0.1.1-alpha]"):
                    binary.write_bytes(marker)
                    with self.assertRaises(SystemExit):
                        release.check_app(app, "0.1.1")
                binary.write_bytes(b"ROVE_BUILD_VERSION[0.1.1]")
                self.assertEqual(release.check_app(app, "0.1.1"), "arm64")

    @unittest.skipUnless(sys.platform == "linux", "the Linux installer uses GNU coreutils")
    def test_linux_rejects_mismatched_target_notices_and_binary_version(self):
        import tomllib
        root = Path(__file__).resolve().parents[1]
        version = tomllib.loads((root / "Cargo.toml").read_text())["package"]["version"]
        with tempfile.TemporaryDirectory() as folder:
            temp = Path(folder)
            binary = temp / "input"
            notices = temp / "notices"
            command = ["/bin/sh", str(root / "scripts/build-linux.sh"), "--install",
                       "--binary", str(binary), "--notices", str(notices)]
            prefix = temp / "prefix"
            for machine, arch, other in [(62, "x86_64", "aarch64"), (183, "aarch64", "x86_64")]:
                target = arch + "-unknown-linux-gnu"
                wrong = other + "-unknown-linux-gnu"
                header = b"\x7fELF\x02\x01" + bytes(12) + machine.to_bytes(2, "little")
                for requested, covered, marker in [(wrong, target, version),
                                                   (target, wrong, version),
                                                   (target, target, version + ".1"),
                                                   (target, target, version)]:
                    payload = header + f"ROVE_BUILD_VERSION[{marker}]".encode()
                    binary.write_bytes(payload)
                    notices.write_text(f"This inventory covers normal Cargo dependencies for {covered}.\n")
                    destination = prefix / arch
                    result = subprocess.run(command, env={
                        "PATH": "/usr/bin:/bin", "HOME": str(temp), "PREFIX": str(destination),
                        "CARGO_BUILD_TARGET": requested,
                    }, capture_output=True)
                    if (requested, covered, marker) == (target, target, version):
                        self.assertEqual(result.returncode, 0, result.stderr)
                        self.assertEqual((destination / "bin/rove").read_bytes(), payload)
                    else:
                        self.assertNotEqual(result.returncode, 0)
                        self.assertFalse(destination.exists())
