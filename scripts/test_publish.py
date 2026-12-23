"""Exercise the release workflow offline with fake assets and a local gh stub."""

import hashlib
import io
import re
import subprocess
import sys
import tarfile
import tempfile
import textwrap
import unittest
import zipfile
from pathlib import Path
from unittest.mock import patch

import release_linux

ROOT = Path(__file__).resolve().parents[1]
WORKFLOW = (ROOT / ".github/workflows/macos.yml").read_text()
LINUX = (ROOT / ".github/workflows/linux-build.yml").read_text()


def step(name, workflow=WORKFLOW):
    """Read one literal run block so the tests execute the same commands as CI."""
    body = workflow.split(f"        id: {name}\n", 1)[1].split("        run: |\n", 1)[1]
    lines = []
    for line in body.splitlines():
        if line.strip() and not line.startswith(" " * 10):
            break
        lines.append(line)
    return textwrap.dedent("\n".join(lines))


def job(name):
    """Keep policy checks scoped to one job and its steps."""
    body = WORKFLOW.split(f"\n  {name}:\n", 1)[1]
    return re.split(r"^  \S", body, maxsplit=1, flags=re.MULTILINE)[0]


class SigningPolicyTests(unittest.TestCase):
    def test_only_live_version_tag_pushes_can_sign_or_publish(self):
        bundle = next(block for block in job("verify").split("\n      - ") if "id: bundle" in block)
        for name, body in [("bundle", bundle), ("sign", job("sign")), ("publish", job("publish")),
                           ("linux_aarch64", job("linux_aarch64")), ("linux_x86_64", job("linux_x86_64"))]:
            with self.subTest(section=name):
                guard = re.search(r"^ +if: (.+)$", body, re.MULTILINE)
                self.assertIsNotNone(guard)
                self.assertCountEqual([part.strip() for part in guard[1].split("&&")], [
                    "github.event_name == 'push'", "startsWith(github.ref, 'refs/tags/v')",
                    "!github.event.deleted",
                ])

    def test_credentials_are_scoped_to_their_steps(self):
        signing = job("sign")
        self.assertIn("environment: macos-release", signing)
        self.assertNotIn("secrets.", WORKFLOW.replace(signing, ""))
        certificate = {"MACOS_CERTIFICATE_P12", "MACOS_CERTIFICATE_PASSWORD"}
        notary = {"APPLE_ID", "APPLE_APP_PASSWORD"}
        phases = []
        for block in re.split(r"^      - ", signing, flags=re.MULTILINE):
            command = re.search(r"sign_macos\.py\s+([\w-]+)", block)
            phase = command[1] if command else None
            if phase:
                phases.append(phase)
            if "actions/upload-artifact@" in block:
                phases.append("upload")
            secrets = set(re.findall(r"\bsecrets\.(\w+)", block))
            if phase in ("sign-app", "sign-image"):
                self.assertEqual(secrets, certificate | {"APPLE_TEAM_ID"})
            elif phase == "notarize":
                self.assertEqual(secrets, notary | {"APPLE_TEAM_ID"})
            else:
                self.assertEqual(secrets, set(), phase)
        self.assertEqual(phases, [
            "sign-app", "build-image", "sign-image", "notarize", "finalize", "upload",
        ])

    def test_only_finalized_packages_can_reach_publication(self):
        signing, publish = job("sign"), job("publish")
        self.assertIn("needs.verify.outputs.digest", signing)
        self.assertNotIn("continue-on-error: true", signing)
        self.assertIn("steps.packages.outputs.artifact-id", signing)
        self.assertIn("needs.verify.outputs.commit", publish)
        self.assertIn("needs: [verify, linux_aarch64, linux_x86_64]", signing)
        self.assertLess(signing.index("id: preflight"), signing.index("secrets."))
        self.assertNotIn("actions/checkout", publish)
        self.assertNotIn("secrets.", LINUX)
        self.assertNotIn("contents: write", LINUX)
        self.assertEqual(WORKFLOW.count("contents: write"), 1)
        self.assertIn("contents: write", publish)
        self.assertIn("steps.package.outputs.manifest", LINUX)
        self.assertNotIn("tags:", (ROOT / ".github/workflows/linux.yml").read_text())
        self.assertLess(LINUX.index("scripts/release_linux.py"), LINUX.index("scripts/linux-smoke.sh"))
        self.assertLess(LINUX.index("scripts/linux-smoke.sh"), LINUX.index("actions/upload-artifact"))
        for arch in ("aarch64", "x86_64"):
            build = job("linux_" + arch)
            self.assertIn("uses: ./.github/workflows/linux-build.yml", build)
            self.assertIn("arch: " + arch, build)
            for output in ("artifact", "manifest", "commit"):
                self.assertIn(f"needs.linux_{arch}.outputs.{output}", signing)
            self.assertIn(f"needs.linux_{arch}.outputs.manifest", publish)
        for job_body, sources in [(signing, ["verify.outputs.application"]),
                                  (publish, ["sign.outputs.artifact", "linux_aarch64.outputs.artifact",
                                             "linux_x86_64.outputs.artifact"])]:
            downloads = re.findall(r"artifact-ids:\s*\$\{\{\s*needs\.([\w.]+)\s*\}\}", job_body)
            self.assertCountEqual(downloads, sources)


STUBS = """
git() {
  case "$*" in
    "rev-parse HEAD"|"rev-parse --verify tested^{commit}"|"rev-parse --verify annotated^{commit}") echo tested ;;
    *) return 99 ;;
  esac
}
gh() {
  echo "diagnostic fixture-only-token" >&2
  if [[ -n "$GH_DEBUG" || "$1" == "$FAIL_COMMAND" ]]; then
    echo "error fixture-only-token"
    return 1
  fi
  case "$1 $2" in
    "api "*) echo "$HEAD_COMMIT" ;;
    "release view") [[ "$STATE" != missing ]] && echo "$STATE" ;;
    "release create")
      printf '%s\\n' "$@" > "$RUNNER_TEMP/arguments"
      echo "response fixture-only-token"
      if [[ "$FAIL_COMMAND" == create ]]; then return 1; fi
      ;;
    *) exit 99 ;;
  esac
}
"""


class LinuxArchiveTests(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)
        self.version = "0.2.0-alpha"

    def package(self, arch, *, machine=None, binary_version=None, notices_arch=None,
                omit=None, mode=0o755, extra=None, symlink=False, corrupt=None):
        stem = f"Rove-{self.version}-linux-{arch}"
        package = self.root / (stem + ".tar.gz")
        data = bytearray(64)
        data[:7] = b"\x7fELF\x02\x01\x01"
        data[18:20] = (machine or release_linux.MACHINES[arch]).to_bytes(2, "little")
        data.extend(f"ROVE_BUILD_VERSION[{binary_version or self.version}]".encode())
        notice = f"This inventory covers normal Cargo dependencies for {notices_arch or arch}-unknown-linux-gnu."
        files = {key: p.read_bytes() for key, p in release_linux.RESOURCES.items()}
        files.update({"bin/rove": data, release_linux.NOTICES: notice.encode()})
        if corrupt:
            files[corrupt] = b"invalid"
        with tarfile.open(package, "w:gz") as archive:
            dirs = {str(d) for f in files for d in Path(stem, f).parents if d.parts}
            for folder in sorted(dirs):
                item = tarfile.TarInfo(folder)
                item.type = tarfile.DIRTYPE
                archive.addfile(item)
            for name in list(files) + ([extra] if extra else []):
                if name == omit:
                    continue
                item = tarfile.TarInfo(stem + "/" + name)
                item.mode = mode if name == "bin/rove" else 0o644
                if symlink and name == "bin/rove":
                    item.type = tarfile.SYMTYPE
                    item.linkname = "/outside"
                    archive.addfile(item)
                else:
                    content = files.get(name, b"unexpected")
                    item.size = len(content)
                    archive.addfile(item, io.BytesIO(content))
        return package

    def test_manifest_covers_only_the_verified_distribution(self):
        (self.root / "Cargo.toml").write_text(f'[package]\nversion = "{self.version}"\n')
        directory = self.root / "dist"
        directory.mkdir()
        archive = self.package("x86_64")
        archive = archive.rename(directory / archive.name)
        argv = ["release_linux.py", "x86_64", "--dist", str(directory)]
        with patch.object(release_linux, "ROOT", self.root), patch.object(sys, "argv", argv):
            release_linux.main()
            digest = hashlib.sha256(archive.read_bytes()).hexdigest()
            self.assertEqual((directory / "SHA256SUMS").read_text(), f"{digest}  {archive.name}\n")
            with self.assertRaisesRegex(SystemExit, "exactly one"):
                release_linux.main()

    def test_exact_native_distribution(self):
        for arch in ("aarch64", "x86_64"):
            release_linux.verify_archive(self.package(arch), arch, self.version)

    def test_mislabeled_incomplete_and_unexpected_archive_contents_fail(self):
        for defect in [dict(machine=62), dict(binary_version="0.2.0-alpha2"), dict(notices_arch="x86_64"),
                       dict(omit="bin/rove"), dict(mode=0o644), dict(extra="../outside"), dict(extra="bin/rove"),
                       dict(symlink=True), dict(corrupt="share/doc/rove/LICENSE")]:
            with self.subTest(defect=defect), self.assertRaises(ValueError):
                release_linux.verify_archive(self.package("aarch64", **defect), "aarch64", self.version)
        self.assertFalse((self.root / "outside").exists())


class LinuxCheckoutTests(unittest.TestCase):
    def test_package_verifies_foreign_checkout_without_trusting_other_repositories(self):
        # Exercise the actual POSIX shell commands, including the annotated tag case.
        commands, boundary, _ = step("package", LINUX).partition("./scripts/build-linux.sh --archive")
        self.assertTrue(boundary)
        with tempfile.TemporaryDirectory(prefix="rove checkout ") as folder:
            root = Path(folder).resolve()
            repo = root / "repo"
            env = {"HOME": str(root), "GIT_CONFIG_NOSYSTEM": "1", "PATH": "/usr/bin:/bin",
                   "GIT_AUTHOR_NAME": "Fixture", "GIT_AUTHOR_EMAIL": "test@example.invalid",
                   "GIT_COMMITTER_NAME": "Fixture", "GIT_COMMITTER_EMAIL": "test@example.invalid"}
            subprocess.run(["git", "init", "-q", str(repo)], env=env, check=True)

            def git(*args):
                return subprocess.check_output(["git", *args], cwd=repo, env=env, text=True).strip()

            git("commit", "-qm", "base", "--allow-empty")
            old = git("rev-parse", "HEAD")
            git("commit", "-qm", "release", "--allow-empty")
            head = git("rev-parse", "HEAD")
            git("tag", "-a", "v1", "-m", "annotated")
            tag = git("rev-parse", "refs/tags/v1")
            # Git's test switch models a runner-owned checkout without sudo or chown.
            env.update(GIT_TEST_ASSUME_DIFFERENT_OWNER="1",
                       EXPECTED_ARCH=subprocess.check_output(["uname", "-m"], text=True).strip())

            def verify(sha, workspace=repo):
                return subprocess.run(
                    ["/bin/sh", "-ec", commands + 'printf "%s" "$commit"'], cwd=repo,
                    env=dict(env, GITHUB_SHA=sha, GITHUB_WORKSPACE=str(workspace)),
                    capture_output=True, text=True,
                )

            for sha in (head, tag):
                result = verify(sha)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(result.stdout, head)
            self.assertNotEqual(verify(old).returncode, 0)
            self.assertNotEqual(verify("0" * 40).returncode, 0)
            self.assertNotEqual(verify(head, root).returncode, 0)
            self.assertFalse((root / ".gitconfig").exists())


class ReleaseTests(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory(dir=ROOT)
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)
        self.packages = self.root / "packages"
        self.platforms = ("macos", "aarch64", "x86_64")
        self.mac = self.root / "macos"
        for name in self.platforms:
            (self.root / name).mkdir()
        self.manifests = {}

    def seal(self, platform):
        directory = self.root / platform
        sums = directory / "SHA256SUMS"
        sums.write_text("".join(
            f"{hashlib.sha256(p.read_bytes()).hexdigest()}  {p.name}\n"
            for p in sorted(directory.iterdir()) if p != sums
        ))
        self.manifests[platform.upper() + "_MANIFEST"] = hashlib.sha256(sums.read_bytes()).hexdigest()

    def fixture(self, version, eol="\n"):
        self.tag = "v" + version
        stem = "Rove-" + version
        (self.root / "Cargo.toml").write_text(f'[package]\nversion = "{version}"\n')
        source = self.mac / f"{stem}-source.zip"
        notes = f"## {version} · 2026-01-01\n\n[Guide](docs/guide.md)\n\n## older\n\nEarlier"
        notes = notes.replace("\n", eol)
        (self.root / "CHANGELOG.md").write_bytes(notes.encode())
        with zipfile.ZipFile(source, "w") as archive:
            archive.writestr(stem + "/CHANGELOG.md", notes)
        self.dmg = self.mac / f"{stem}-macos-arm64.dmg"
        self.dmg.write_bytes(b"fixture")
        self.seal("macos")
        for arch in ("aarch64", "x86_64"):
            (self.root / arch / f"{stem}-linux-{arch}.tar.gz").write_bytes(arch.encode())
            self.seal(arch)

    def execute(self, name, ok=True, **extra):
        outputs = self.root / "outputs"
        values = dict(line.split("=", 1) for line in outputs.read_text().splitlines()) if outputs.exists() else {}
        env = {
            "VERIFIED_CHANGELOG": values.get("changelog", ""),
            "GITHUB_SHA": "tested", "BUILD_COMMIT": "tested",
            "AARCH64_ARTIFACT": "101", "X86_64_ARTIFACT": "102",
            "AARCH64_COMMIT": "tested", "X86_64_COMMIT": "tested",
            "APP_ARTIFACT": "103", "RELEASE_ARTIFACT": "104",
            **self.manifests,
            "PATH": f"{Path(sys.executable).parent}:/usr/bin:/bin",
            "HOME": str(self.root), "RUNNER_TEMP": str(self.root),
            "GITHUB_OUTPUT": str(self.root / "outputs"),
            "GITHUB_REF_TYPE": "tag", "GITHUB_REF_NAME": self.tag,
            "GITHUB_REPOSITORY": "example/rove", "GITHUB_SERVER_URL": "https://example.invalid",
            "BUILT_COMMIT": "tested", "HEAD_COMMIT": "tested", "STATE": "missing",
            "GH_DEBUG": "api", "GH_TOKEN": "fixture-only-token", **extra,
        }
        arguments = self.root / "arguments"
        arguments.unlink(missing_ok=True)
        run = subprocess.run(
            ["/bin/bash", "-e", "-c", STUBS + step(name)],
            cwd=self.packages if name == "publish" and self.packages.is_dir() else self.root,
            env=env, text=True, capture_output=True, check=False,
        )
        self.assertNotIn(env["GH_TOKEN"], run.stdout + run.stderr)
        self.assertEqual(run.returncode == 0, ok, run.stderr)
        return arguments.read_text().splitlines() if arguments.exists() else []

    def test_publish_suppresses_cli_responses_and_propagates_errors(self):
        self.fixture("0.1.1-alpha")
        self.assertEqual(self.execute("publish", ok=False, FAIL_COMMAND="api"), [])
        self.assertIn("create", self.execute("publish", ok=False, FAIL_COMMAND="create"))

    def test_alpha_and_stable(self):
        for version in ("0.2.0-alpha", "0.2.0"):
            self.fixture(version)
            self.execute("version")
            self.execute("preflight")
            self.execute("inputs")
            self.execute("assets")
            body = (self.root / "notes.md").read_text()
            self.assertIn(f"/blob/{self.tag}/docs/guide.md", body)
            self.assertNotIn("Earlier", body)
            args = self.execute("publish")
            self.assertEqual(args[:3], ["release", "create", self.tag])
            self.assertIn("--verify-tag", args)
            self.assertEqual("--prerelease" in args, "-" in version)
            self.assertEqual("--latest=false" in args, "-" in version)
            stem = "Rove-" + version
            files = [stem + suffix for suffix in (
                "-macos-arm64.dmg", "-linux-aarch64.tar.gz", "-linux-x86_64.tar.gz", "-source.zip",
            )]
            self.assertEqual(args[-5:], files + ["SHA256SUMS"])
            self.assertCountEqual([p.name for p in self.packages.iterdir()], args[-5:])
            self.assertCountEqual((self.packages / "SHA256SUMS").read_text().splitlines(), [
                hashlib.sha256((self.packages / f).read_bytes()).hexdigest() + "  " + f for f in files
            ])
            for file in self.packages.iterdir():
                file.unlink()
            self.packages.rmdir()

    def test_invalid_notes_cannot_reach_the_signing_job(self):
        self.fixture("0.1.1-alpha")
        heading = "## 0.1.1-alpha · 2026-01-01\n"
        for text in ("", heading, heading[3:] + "no heading", heading + "a\n" + heading + "b",
                     "## 0.1.1-alpha · 2026-02-31\nbad", "## 0.1.1-alpha\nundated"):
            with self.subTest(text=text):
                (self.root / "CHANGELOG.md").write_text(text)
                self.execute("version", ok=False)
        self.execute("version", GITHUB_REF_TYPE="branch", GITHUB_REF_NAME="main")

    def test_crlf_release_notes_are_parsed_consistently(self):
        self.fixture("0.1.1-alpha", eol="\r\n")
        self.execute("version")
        self.execute("assets")
        self.assertIn("[Guide]", (self.root / "notes.md").read_text())

    def test_different_valid_notes_cannot_pass_with_new_artifact_checksums(self):
        self.fixture("0.1.1-alpha")
        self.execute("version")
        source = next(self.mac.glob("*.zip"))
        with zipfile.ZipFile(source, "w") as archive:
            archive.writestr("Rove-0.1.1-alpha/CHANGELOG.md", "## 0.1.1-alpha · 2026-01-01\n\nChanged")
        self.seal("macos")
        self.execute("assets", ok=False)
        self.assertFalse((self.root / "notes.md").exists())

    def test_preflight_rejects_missing_or_mixed_runs_before_signing(self):
        self.fixture("0.2.0-alpha")
        self.execute("preflight", GITHUB_SHA="annotated")
        for name, value in [("GITHUB_SHA", "stale"), ("BUILD_COMMIT", "stale"),
                            ("AARCH64_COMMIT", "other"), ("X86_64_COMMIT", ""),
                            ("AARCH64_ARTIFACT", ""), ("X86_64_ARTIFACT", "103"),
                            ("AARCH64_ARTIFACT", "102"), ("X86_64_MANIFEST", "wrong"),
                            ("AARCH64_MANIFEST", self.manifests["X86_64_MANIFEST"])]:
            with self.subTest(field=name):
                self.execute("preflight", ok=False, **{name: value})
        for name, value in [("RELEASE_ARTIFACT", ""), ("AARCH64_ARTIFACT", "102"),
                            ("X86_64_ARTIFACT", "104"), ("RELEASE_ARTIFACT", "101,102")]:
            with self.subTest(field=name):
                self.execute("inputs", ok=False, **{name: value})

    def test_both_linux_archives_must_be_present_unchanged_and_correctly_named(self):
        self.fixture("0.2.0-alpha")
        self.execute("version")
        for arch in self.platforms:
            with self.subTest(platform=arch):
                package = next((self.root / arch).glob("Rove-*"))
                data = package.read_bytes()
                package.unlink()
                self.execute("assets", ok=False)
                package.write_bytes(b"replaced")
                self.execute("assets", ok=False)
                original = self.manifests.copy()
                self.seal(arch)
                self.execute("assets", ok=False, **original)
                package.unlink()
                package.symlink_to(self.root / "CHANGELOG.md")
                self.execute("assets", ok=False)
                package.unlink()
                package.write_bytes(data)
                self.seal(arch)
        self.assertFalse(self.packages.exists())

    def test_mismatch_and_changed_files(self):
        self.fixture("0.1.0-alpha")
        self.execute("version", ok=False, GITHUB_REF_NAME="v0.1.0")
        self.execute("version")
        self.execute("assets", ok=False, GITHUB_REF_NAME="v0.1.0")
        self.dmg.write_bytes(b"modified")
        self.execute("assets", ok=False)

    def test_unexpected_files_and_non_version_tags_are_rejected(self):
        self.fixture("0.1.0-alpha")
        self.execute("version")
        self.execute("assets", ok=False, GITHUB_REF_NAME="vlatest")
        (self.mac / "unexpected.txt").write_text("extra")
        self.execute("assets", ok=False)

    def test_moved_tags_drafts_and_reruns(self):
        self.fixture("0.1.0-alpha")
        self.execute("publish", ok=False, HEAD_COMMIT="changed")
        self.execute("publish", ok=False, STATE="true")
        self.assertNotIn("create", self.execute("publish", STATE="false"))


if __name__ == "__main__":
    unittest.main()
