"""Developer ID signing and notarization on an ephemeral GitHub-hosted Mac."""

import base64
import binascii
import hashlib
import json
import os
import re
import secrets
import shlex
import subprocess
import sys
import tempfile
import tomllib
from pathlib import Path

# Secret-bearing steps use python -I -S, so only load the adjacent release helper.
sys.path.insert(0, str(Path(__file__).resolve().parent))
import release
from release import APP, DIST, ROOT, require, run

SECURITY = "/usr/bin/security"
CODESIGN = "/usr/bin/codesign"
SPCTL = "/usr/sbin/spctl"
XCRUN = "/usr/bin/xcrun"
BUNDLE_ID = "dev.rove.desktop"
EXECUTABLE = APP / "Contents/MacOS/rove"


def release_version():
    with (ROOT / "Cargo.toml").open("rb") as manifest:
        version = tomllib.load(manifest)["package"]["version"]
    require(re.fullmatch(r"\d+\.\d+\.\d+(?:-[a-z0-9.-]+)?", version), "Invalid release version")
    require(os.getenv("GITHUB_EVENT_NAME") == "push"
            and os.getenv("GITHUB_REF") == f"refs/tags/v{version}"
            and os.getenv("RUNNER_ENVIRONMENT") == "github-hosted"
            and sys.platform == "darwin",
            "Signing requires a matching release tag on a hosted Mac")
    return version


def secret(name):
    value = os.environ.pop(name, "")
    require(value.strip(), f"Missing {name} in the macos-release environment")
    return value


def team_id():
    team = secret("APPLE_TEAM_ID")
    require(re.fullmatch("[A-Z0-9]{10}", team), "Invalid APPLE_TEAM_ID")
    return team


def private_command(*args, operation, diagnostics=False):
    # security and notarytool accept passwords as arguments. A CalledProcessError
    # or unfiltered diagnostics could expose them in a public job log.
    env = {k: os.environ[k] for k in ("HOME", "TMPDIR", "DEVELOPER_DIR") if k in os.environ}
    env.update(PATH="/usr/bin:/bin:/usr/sbin:/sbin", LC_ALL="C")
    result = subprocess.run(args, env=env, stdin=subprocess.DEVNULL, capture_output=True, check=False)
    if result.returncode and args[:3] == (XCRUN, "notarytool", "submit"):
        # A rejected submission may still have an ID for fetching its private log.
        try:
            print_submission_id(json.loads(result.stdout))
        except (ValueError, SystemExit):
            pass
    require(result.returncode == 0, f"{operation} failed (exit {result.returncode})")
    data = result.stderr if diagnostics else result.stdout
    return data.decode("utf-8", errors="replace")


def check_input(version):
    # Artifact transport discards execute bits. Restore only the known binary.
    resources = {f"Contents/Resources/{source.name}" for source in release.bundle_resources()}
    expected = resources | {"Contents/MacOS/rove", "Contents/Info.plist",
                            "Contents/_CodeSignature/CodeResources"}
    require(APP.resolve() == APP, "Unexpected application path")
    files = set()
    for path in APP.rglob("*"):
        require(not path.is_symlink(), "Unexpected link in the signing input")
        if not path.is_dir():
            require(path.is_file(), "Unexpected item in the signing input")
            files.add(path.relative_to(APP).as_posix())
    require(files == expected, "Unexpected application contents")
    require((APP / "Contents/Info.plist").read_bytes() == (ROOT / "macos/Info.plist").read_bytes(),
            "Bundle metadata differs from the verified commit")
    require(hashlib.sha256(EXECUTABLE.read_bytes()).hexdigest() == os.getenv("ROVE_EXECUTABLE_SHA256"),
            "The application differs from the verified build")
    EXECUTABLE.chmod(0o755)
    require(release.check_app(APP, version) == "arm64", "Expected an Apple Silicon app")


def signing_identity(output, team):
    matches = re.findall(r'^\s*\d+\)\s+([A-Fa-f0-9]{40})\s+"Developer ID Application: '
                         r'.+ \(([A-Z0-9]{10})\)"\s*$', output, re.MULTILINE)
    require(len(matches) == 1 and matches[0][1] == team,
            "Expected one valid Developer ID Application identity for APPLE_TEAM_ID")
    return matches[0][0]


def verify_signature(path, team=None):
    # Apple TN3127 identifies the Developer ID Application extension by this OID.
    is_app = path.suffix == ".app"
    identifier = BUNDLE_ID if is_app else BUNDLE_ID + ".dmg"
    requirement = (f'identifier "{identifier}" and anchor apple generic and '
                   'certificate leaf[field.1.2.840.113635.100.6.1.13] exists')
    if team:
        requirement += f' and certificate leaf[subject.OU] = "{team}"'
    private_command(CODESIGN, "--verify", "--strict", "-R=" + requirement, path,
                    operation=f"Developer ID verification for {path.name}")
    details = private_command(CODESIGN, "--display", "--verbose=4", path,
                              operation="Inspect signature", diagnostics=True)
    require("Timestamp=" in details, "Missing secure timestamp")
    if is_app:
        require(re.search(r"flags=0x[0-9a-f]+\([^)]*\bruntime\b", details),
                "Missing Hardened Runtime")


def sign(path, team):
    try:
        p12 = base64.b64decode("".join(secret("MACOS_CERTIFICATE_P12").split()), validate=True)
    except (ValueError, binascii.Error):
        raise SystemExit("MACOS_CERTIFICATE_P12 must be Base64") from None
    password = secret("MACOS_CERTIFICATE_PASSWORD")
    keychain_password = secrets.token_hex(32)

    def security(action, *args):
        return private_command(SECURITY, action, *args, operation=f"Keychain {action}")

    # Never leave the key available to the packager or the notary client.
    with tempfile.TemporaryDirectory(dir=os.environ["RUNNER_TEMP"]) as folder:
        chain = Path(folder) / "rove.keychain-db"
        archive = Path(folder) / "developer.p12"
        old = shlex.split(security("list-keychains", "-d", "user"))
        require(old, "Cannot preserve the runner keychain list")
        security("create-keychain", "-p", keychain_password, chain)
        try:
            security("set-keychain-settings", "-lut", "900", chain)
            security("unlock-keychain", "-p", keychain_password, chain)
            with archive.open("xb") as file:
                os.fchmod(file.fileno(), 0o600)
                file.write(p12)
            security("import", archive, "-k", chain, "-f", "pkcs12", "-P", password,
                     "-x", "-T", CODESIGN)
            archive.unlink()
            security("set-key-partition-list", "-S", "apple-tool:,apple:,codesign:",
                     "-s", "-k", keychain_password, chain)
            security("list-keychains", "-d", "user", "-s", chain, *old)
            identities = security("find-identity", "-v", "-p", "codesigning", chain)
            fingerprint = signing_identity(identities, team)
            options = ("--options", "runtime") if path == APP else ("--identifier", BUNDLE_ID + ".dmg")
            private_command(CODESIGN, "--force", "--timestamp", "--sign", fingerprint,
                            "--keychain", chain, *options, path, operation=f"Sign {path.name}")
        finally:
            try:
                security("list-keychains", "-d", "user", "-s", *old)
            finally:
                security("delete-keychain", chain)
    verify_signature(path, team)


def print_submission_id(response):
    require(isinstance(response, dict), "Invalid notarization response")
    submission = response.get("id")
    require(isinstance(submission, str) and re.fullmatch(
        r"[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}", submission, re.IGNORECASE),
        "Missing Apple submission ID")
    print(f"Apple submission ID: {submission}", flush=True)


def notarize(image, team):
    account = secret("APPLE_ID")
    password = secret("APPLE_APP_PASSWORD")
    verify_signature(APP, team)
    verify_signature(image, team)
    result = private_command(
        XCRUN, "notarytool", "submit", image, "--apple-id", account, "--team-id", team,
        "--password", password, "--wait", "--timeout", "90m", "--output-format", "json",
        operation="Apple notarization. Check the Apple account, team and app-specific password",
    )
    try:
        response = json.loads(result)
    except ValueError:
        raise SystemExit("Unreadable notarization response") from None
    print_submission_id(response)
    require(response.get("status") == "Accepted",
            "Apple did not accept the disk image. Check the submission log in notarytool.")


def assess_app(installed):
    verify_signature(installed)
    run(SPCTL, "--assess", "--type", "execute", installed)


def finalize(image, version, arch):
    run(XCRUN, "stapler", "staple", image)
    run(XCRUN, "stapler", "validate", image)
    verify_signature(image)
    run(SPCTL, "--assess", "--type", "open", "--context", "context:primary-signature", image)
    with tempfile.TemporaryDirectory(dir=DIST) as folder:
        work = Path(folder)
        release.verify_image(work, image, version, arch, inspect_app=assess_app)
        release.save_packages(work, version, image)


def main(action):
    version = release_version()
    if action == "sign-app":
        check_input(version)
        sign(APP, team_id())
        return

    arch = release.check_app(APP, version)
    require(arch == "arm64", "Expected an Apple Silicon app")
    image = DIST / f"Rove-{version}-macos-{arch}.dmg"
    if action == "build-image":
        verify_signature(APP)
        with tempfile.TemporaryDirectory(dir=DIST) as folder:
            release.disk_image(Path(folder), version, arch).replace(image)
        return

    require(image.is_file() and image.resolve() == image, "Missing release disk image")
    if action == "sign-image":
        team = team_id()
        verify_signature(APP, team)
        sign(image, team)
    elif action == "notarize":
        notarize(image, team_id())
    elif action == "finalize":
        finalize(image, version, arch)
    else:
        raise SystemExit("Unknown signing step")


if __name__ == "__main__":
    require(len(sys.argv) == 2, "Expected a signing step")
    main(sys.argv[1])
