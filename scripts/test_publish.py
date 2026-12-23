"""Exercise the release workflow offline with fake assets and a local gh stub."""

import hashlib
import re
import subprocess
import sys
import tempfile
import textwrap
import unittest
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
WORKFLOW = (ROOT / ".github/workflows/macos.yml").read_text()


def step(name):
    """Read one literal run block so the tests execute the same commands as CI."""
    body = WORKFLOW.split(f"        id: {name}\n", 1)[1].split("        run: |\n", 1)[1]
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
        for name, body in [("bundle", bundle), ("sign", job("sign")), ("publish", job("publish"))]:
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
        for job_body, source in [(signing, "verify.outputs.application"),
                                 (publish, "sign.outputs.artifact")]:
            downloads = re.findall(r"artifact-ids:\s*\$\{\{\s*needs\.([\w.]+)\s*\}\}", job_body)
            self.assertEqual(downloads, [source])


STUBS = """
git() { echo tested; }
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


class ReleaseTests(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory(dir=ROOT)
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)
        self.packages = self.root / "packages"
        self.packages.mkdir()

    def fixture(self, version, eol="\n"):
        self.tag = "v" + version
        stem = "Rove-" + version
        (self.root / "Cargo.toml").write_text(f'[package]\nversion = "{version}"\n')
        source = self.packages / f"{stem}-source.zip"
        notes = f"## {version} · 2026-01-01\n\n[Guide](docs/guide.md)\n\n## older\n\nEarlier"
        notes = notes.replace("\n", eol)
        (self.root / "CHANGELOG.md").write_bytes(notes.encode())
        with zipfile.ZipFile(source, "w") as archive:
            archive.writestr(stem + "/CHANGELOG.md", notes)
        self.dmg = self.packages / f"{stem}-macos-arm64.dmg"
        self.dmg.write_bytes(b"fixture")
        (self.packages / "SHA256SUMS").write_text("".join(
            f"{hashlib.sha256(p.read_bytes()).hexdigest()}  {p.name}\n" for p in (source, self.dmg)
        ))

    def execute(self, name, ok=True, **extra):
        outputs = self.root / "outputs"
        values = dict(line.split("=", 1) for line in outputs.read_text().splitlines()) if outputs.exists() else {}
        env = {
            "VERIFIED_CHANGELOG": values.get("changelog", ""),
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
            cwd=self.root if name == "version" else self.packages,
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
        for version in ("0.1.0-alpha", "0.1.0"):
            self.fixture(version)
            self.execute("version")
            self.execute("assets")
            body = (self.root / "notes.md").read_text()
            self.assertIn(f"/blob/{self.tag}/docs/guide.md", body)
            self.assertNotIn("Earlier", body)
            args = self.execute("publish")
            self.assertEqual(args[:3], ["release", "create", self.tag])
            self.assertIn("--verify-tag", args)
            self.assertEqual("--prerelease" in args, "-" in version)
            self.assertEqual("--latest=false" in args, "-" in version)
            self.assertEqual(set(args[-3:]), {f.name for f in self.packages.iterdir()})
            for file in self.packages.iterdir():
                file.unlink()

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
        source = next(self.packages.glob("*.zip"))
        with zipfile.ZipFile(source, "w") as archive:
            archive.writestr("Rove-0.1.1-alpha/CHANGELOG.md", "## 0.1.1-alpha · 2026-01-01\n\nChanged")
        (self.packages / "SHA256SUMS").write_text("".join(
            f"{hashlib.sha256(p.read_bytes()).hexdigest()}  {p.name}\n" for p in (source, self.dmg)
        ))
        self.execute("assets", ok=False)
        self.assertFalse((self.root / "notes.md").exists())

    def test_mismatch_and_changed_files(self):
        self.fixture("0.1.0-alpha")
        self.execute("version", ok=False, GITHUB_REF_NAME="v0.1.0")
        self.execute("assets", ok=False, GITHUB_REF_NAME="v0.1.0")
        self.dmg.write_bytes(b"modified")
        self.execute("assets", ok=False)

    def test_unexpected_files_and_non_version_tags_are_rejected(self):
        self.fixture("0.1.0-alpha")
        self.execute("assets", ok=False, GITHUB_REF_NAME="vlatest")
        (self.packages / "unexpected.txt").write_text("extra")
        self.execute("assets", ok=False)

    def test_moved_tags_drafts_and_reruns(self):
        self.fixture("0.1.0-alpha")
        self.execute("publish", ok=False, HEAD_COMMIT="changed")
        self.execute("publish", ok=False, STATE="true")
        self.assertNotIn("create", self.execute("publish", STATE="false"))


if __name__ == "__main__":
    unittest.main()
