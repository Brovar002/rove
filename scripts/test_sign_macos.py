"""Offline release checks. No real signing identities or Apple requests."""

import hashlib
import io
import json
import os
import subprocess
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from unittest.mock import patch

import release
import sign_macos as signing

TEAM = "AB12CD34EF"
FINGERPRINT = "A" * 40
IDENTITY = f'  1) {FINGERPRINT} "Developer ID Application: Example ({TEAM})"'
SUBMISSION = "00000000-0000-0000-0000-000000000001"


class SigningTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(dir=release.ROOT)
        self.addCleanup(temporary.cleanup)
        self.work = Path(temporary.name)
        self.enterContext(patch.dict(os.environ, {"RUNNER_TEMP": str(self.work)}, clear=True))
        # Fail immediately if a test accidentally tries to start a real system tool.
        self.process = self.enterContext(patch.object(subprocess, "run",
                                                      side_effect=AssertionError("real subprocess")))

    def test_only_matching_version_on_hosted_mac(self):
        manifest = self.work / "Cargo.toml"
        manifest.write_text('[package]\nversion="1.2.3-alpha"\n')
        self.enterContext(patch.object(signing, "ROOT", self.work))
        self.enterContext(patch.object(signing.sys, "platform", "darwin"))
        os.environ.update(GITHUB_EVENT_NAME="push", GITHUB_REF="refs/tags/v1.2.3-alpha",
                          RUNNER_ENVIRONMENT="github-hosted")
        self.assertEqual(signing.release_version(), "1.2.3-alpha")
        for variable, value in (("GITHUB_REF", "refs/heads/main"), ("GITHUB_REF", "refs/tags/v1.2.2"),
                                ("GITHUB_EVENT_NAME", "pull_request"), ("GITHUB_EVENT_NAME", "workflow_dispatch"),
                                ("RUNNER_ENVIRONMENT", "self-hosted")):
            with patch.dict(os.environ, {variable: value}), self.assertRaises(SystemExit):
                signing.release_version()

    def test_identity_must_be_unique_and_match_the_team(self):
        self.assertEqual(signing.signing_identity(IDENTITY, TEAM), FINGERPRINT)
        for text in ("", IDENTITY.replace(TEAM, "BADTEAM000"), IDENTITY + "\n" + IDENTITY,
                     IDENTITY.replace("Developer ID Application", "Apple Development"),
                     IDENTITY.replace("Application", "Installer")):
            with self.assertRaises(SystemExit):
                signing.signing_identity(text, TEAM)

    def test_signature_requires_the_right_product_and_secure_timestamp(self):
        image = self.work / "release.dmg"
        cases = [
            (signing.APP, "Timestamp=fixture\nCodeDirectory flags=0x10000(runtime)", True),
            (signing.APP, "Timestamp=fixture\nCodeDirectory flags=0x0(none)", False),
            (signing.APP, "CodeDirectory flags=0x10000(runtime)", False),
            (image, "Timestamp=fixture", True),
            (image, "Signature=adhoc", False),
        ]
        for path, output, valid in cases:
            with self.subTest(path=path, output=output), patch.object(
                    signing, "private_command", side_effect=["", output]) as command:
                if valid:
                    signing.verify_signature(path, TEAM)
                else:
                    with self.assertRaises(SystemExit):
                        signing.verify_signature(path, TEAM)
                requirement = command.call_args_list[0].args[-2]
                expected = "dev.rove.desktop" if path == signing.APP else "dev.rove.desktop.dmg"
                self.assertIn(f'identifier "{expected}"', requirement)
                self.assertIn(f'certificate leaf[subject.OU] = "{TEAM}"', requirement)
                self.assertIn("1.2.840.113635.100.6.1.13", requirement)

    def test_input_rejects_tampering_and_unexpected_files(self):
        app = self.work / "Rove.app"
        exe = app / "Contents/MacOS/rove"
        self.enterContext(patch.object(signing, "APP", app))
        self.enterContext(patch.object(signing, "EXECUTABLE", exe))
        for source in release.bundle_resources() + [release.ROOT / "macos/Info.plist"]:
            folder = "Contents" if source.name == "Info.plist" else "Contents/Resources"
            path = app / folder / source.name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(source.read_bytes())
        for path in (exe, app / "Contents/_CodeSignature/CodeResources"):
            path.parent.mkdir(parents=True)
            path.write_bytes(b"fixture")
        os.environ["ROVE_EXECUTABLE_SHA256"] = hashlib.sha256(exe.read_bytes()).hexdigest()
        check = self.enterContext(patch.object(release, "check_app", return_value="arm64"))
        signing.check_input("1.2.3")
        self.assertEqual(exe.stat().st_mode & 0o777, 0o755)
        extra = exe.parent / "extra"
        extra.symlink_to(exe)
        with self.assertRaisesRegex(SystemExit, "link"):
            signing.check_input("1.2.3")
        extra.unlink()
        exe.write_bytes(b"other")
        with self.assertRaisesRegex(SystemExit, "differs"):
            signing.check_input("1.2.3")
        check.assert_called_once()

    def test_release_file_patterns_cannot_package_a_key(self):
        for suffix in (".P12", ".p8", ".key", ".keychain-db", ".certSigningRequest"):
            export = self.work / ("LICENSE-backup" + suffix)
            export.write_bytes(b"fixture")
            with self.assertRaisesRegex(SystemExit, "Unexpected release file"):
                release.check_public_file(export)

    def test_missing_and_malformed_credentials_fail_before_import(self):
        for value in (None, "invalid!", "YWJj"):
            if value:
                os.environ["MACOS_CERTIFICATE_P12"] = value
            with self.assertRaises(SystemExit):
                signing.sign(signing.APP, TEAM)
        self.process.assert_not_called()

    def test_temporary_keychain_cleanup_on_success_and_failure(self):
        for failure in ("import", "sign", None):
            seen = []

            def command(program, *args, failure=failure, seen=seen, **kwargs):
                seen.append((program, *args))
                if args[0] == "list-keychains" and "-s" not in args:
                    return '"/example/login keychain"'
                if args[0] == "import":
                    self.assertEqual(args[1].read_bytes(), b"abc")
                    self.assertEqual(args[1].stat().st_mode & 0o777, 0o600)
                    self.assertNotIn("-A", args)
                    if failure == "import":
                        raise SystemExit("import failed")
                if args[0] == "find-identity":
                    return IDENTITY
                if program == signing.CODESIGN:
                    self.assertIn("--timestamp", args)
                    self.assertIn(FINGERPRINT, args)
                    self.assertIn("runtime", args)
                    if failure == "sign":
                        raise SystemExit("sign failed")
                return ""

            os.environ.update(MACOS_CERTIFICATE_P12="YWJj", MACOS_CERTIFICATE_PASSWORD="dummy")
            with patch.object(signing, "private_command", side_effect=command), \
                    patch.object(signing, "verify_signature") as verify:
                if failure:
                    with self.assertRaisesRegex(SystemExit, failure):
                        signing.sign(signing.APP, TEAM)
                    verify.assert_not_called()
                else:
                    signing.sign(signing.APP, TEAM)
                    verify.assert_called_once_with(signing.APP, TEAM)
            self.assertEqual(seen[-2][1:], ("list-keychains", "-d", "user", "-s", "/example/login keychain"))
            self.assertEqual(seen[-1][1], "delete-keychain")
            self.assertFalse(list(self.work.iterdir()))

    def test_no_credential_or_tool_diagnostics_in_failures(self):
        self.process.side_effect = None
        self.process.return_value = subprocess.CompletedProcess([], 1, b"private-out", b"private-err")
        os.environ["APPLE_APP_PASSWORD"] = "private-pass"
        with self.assertRaises(SystemExit) as failure:
            signing.private_command("tool", "private-arg", operation="Fixture")
        self.assertNotIn("private", str(failure.exception))
        self.assertNotIn("APPLE_APP_PASSWORD", self.process.call_args.kwargs["env"])

    def test_signing_does_not_log_credentials_or_certificate_details(self):
        for failure in ("import", "--force", None):
            def tool(args, failure=failure, **kwargs):
                self.assertTrue(kwargs["capture_output"])
                self.assertNotIn("MACOS_CERTIFICATE_P12", kwargs["env"])
                self.assertNotIn("MACOS_CERTIFICATE_PASSWORD", kwargs["env"])
                # Model a very noisy CLI that even repeats its own arguments.
                diagnostic = (IDENTITY + " " + " ".join(map(str, args))).encode()
                output = diagnostic
                if args[1] == "list-keychains":
                    output = b'"/example/login keychain"'
                if args[1] == "find-identity":
                    output = IDENTITY.encode()
                if args[1] == "--display":
                    diagnostic += b" Timestamp=fixture flags=0x10000(runtime)"
                return subprocess.CompletedProcess(args, int(args[1] == failure), output, diagnostic)

            os.environ.update(MACOS_CERTIFICATE_P12="ZmFrZQ==", MACOS_CERTIFICATE_PASSWORD="dummy-pass")
            self.process.side_effect = tool
            output = io.StringIO()
            with redirect_stdout(output), redirect_stderr(output):
                if failure:
                    with self.assertRaises(SystemExit) as result:
                        signing.sign(signing.APP, TEAM)
                    operation = "Keychain import" if failure == "import" else "Sign Rove.app"
                    self.assertEqual(str(result.exception), f"{operation} failed (exit 1)")
                else:
                    signing.sign(signing.APP, TEAM)
            self.assertEqual(output.getvalue(), "")

    def test_launch_errors_cannot_print_arguments_or_output(self):
        for error in (OSError("private"), ValueError("private"),
                      subprocess.CalledProcessError(1, ["tool", "private"])):
            self.process.side_effect = error
            with self.assertRaises(SystemExit) as failure:
                signing.private_command("tool", "private", operation="Fixture")
            self.assertEqual(str(failure.exception), "Fixture could not run")
            self.assertTrue(failure.exception.__suppress_context__)

    def test_apple_responses_and_transformed_secrets_stay_private(self):
        self.enterContext(patch.object(signing, "verify_signature"))
        self.process.side_effect = None
        for code, status in ((0, "Accepted"), (0, "Invalid"), (1, "Rejected"), (1, "Accepted")):
            with self.subTest(code=code, status=status):
                os.environ.update(APPLE_ID="test@example.invalid", APPLE_APP_PASSWORD="dummy-pass",
                                  MACOS_CERTIFICATE_P12="ZmFrZQ==", MACOS_CERTIFICATE_PASSWORD="dummy",
                                  APPLE_TEAM_ID=TEAM, GITHUB_TOKEN="dummy-token")
                body = json.dumps({"id": SUBMISSION, "status": status, "message": "test%40example.invalid"})
                self.process.return_value = subprocess.CompletedProcess(
                    [], code, body.encode(), b"private tool output: dummy-pass")
                output = io.StringIO()
                with redirect_stdout(output), redirect_stderr(output):
                    if code or status != "Accepted":
                        with self.assertRaises(SystemExit) as failure:
                            signing.notarize(self.work / "file.dmg", TEAM)
                        error = str(failure.exception)
                        self.assertTrue(error.startswith(("Apple notarization.", "Apple did not accept")))
                        for sensitive in (SUBMISSION, TEAM, "example.invalid", "dummy", "private"):
                            self.assertNotIn(sensitive, error)
                    else:
                        signing.notarize(self.work / "file.dmg", TEAM)
                self.assertEqual(output.getvalue(), "")
                kwargs = self.process.call_args.kwargs
                self.assertTrue(kwargs["capture_output"])
                self.assertFalse(kwargs["check"])
                self.assertLessEqual(set(kwargs["env"]), {"HOME", "TMPDIR", "DEVELOPER_DIR", "PATH", "LC_ALL"})

    def test_notary_must_explicitly_accept_the_signed_image(self):
        image = self.work / "file.dmg"
        verify = self.enterContext(patch.object(signing, "verify_signature"))
        for status in ("Invalid", "In Progress", "Rejected", None, "Accepted"):
            os.environ.update(APPLE_ID="test@example.invalid", APPLE_APP_PASSWORD="dummy")
            result = json.dumps({"id": SUBMISSION, "status": status})
            with patch.object(signing, "private_command", return_value=result) as invoke:
                if status == "Accepted":
                    signing.notarize(image, TEAM)
                else:
                    with self.assertRaises(SystemExit):
                        signing.notarize(image, TEAM)
                args = invoke.call_args.args
                self.assertEqual(args[:4], (signing.XCRUN, "notarytool", "submit", image))
                self.assertIn("--wait", args)
                self.assertIn("--team-id", args)
                verify.assert_any_call(image, TEAM)

    def test_only_stapled_verified_image_is_checksummed(self):
        self.enterContext(patch("builtins.print"))
        self.enterContext(patch.object(signing, "DIST", self.work))
        self.enterContext(patch.object(release, "DIST", self.work))
        self.enterContext(patch.object(signing, "verify_signature"))
        image = self.work / "test.dmg"

        def source(folder, version):
            archive = folder / "test.zip"
            archive.write_bytes(b"source")
            return archive

        def inspect(folder, dmg, version, arch, inspect_app):
            inspect_app(folder / "Rove.app")

        for failed in ("staple", "validate", "open", "execute", None):
            def command(*args, operation, failed=failed):
                if failed in args:
                    raise SystemExit("failed")
                if "staple" in args:
                    image.write_bytes(b"with ticket")

            image.write_bytes(b"before")
            checksums = self.work / "SHA256SUMS"
            with patch.object(signing, "private_command", side_effect=command), \
                    patch.object(release, "verify_image", side_effect=inspect), \
                    patch.object(release, "source_archive", side_effect=source):
                if failed:
                    with self.assertRaises(SystemExit):
                        signing.finalize(image, "1.2.3", "arm64")
                    self.assertFalse(checksums.exists())
                else:
                    signing.finalize(image, "1.2.3", "arm64")
                    self.assertIn(hashlib.sha256(b"with ticket").hexdigest(), checksums.read_text())


if __name__ == "__main__":
    unittest.main()
