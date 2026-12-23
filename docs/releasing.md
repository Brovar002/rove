# Packaging Rove for macOS and Linux

[README](../README.md) · [Changelog](../CHANGELOG.md) · [Reliability checks](performance.md)

The app build uses Cargo, Python 3.9 or later and the macOS developer tools. To package a disk image, use Python 3.11 or later and Swift. The local build targets the host architecture. The GitHub workflow builds the Apple Silicon image.

## Check a release

Keep the package version in `Cargo.toml` and `Cargo.lock` in sync. In [Info.plist](../macos/Info.plist), use a numeric short version, a build number and the full version in `CFBundleGetInfoString`. Update the README and add exactly one changelog section headed `## <version> · YYYY-MM-DD`. The workflow extracts that section for GitHub.

```sh
python3 -m venv target/packaging
. target/packaging/bin/activate
python -m pip install --only-binary=:all: --require-hashes -r scripts/requirements-dmg.txt
cargo fetch --locked --target aarch64-apple-darwin --target x86_64-apple-darwin
cargo fmt --all -- --check
cargo clippy --locked --release --all-targets --no-deps -- -D warnings
cargo test --locked --release
python3 -m unittest discover -s scripts -p 'test_*.py'
python3 scripts/update-notices.py --check
CARGO_NET_OFFLINE=true python3 scripts/release.py
(cd dist && shasum -a 256 -c SHA256SUMS)
```

The two macOS targets populate the cache used by the notices check. After a dependency change, regenerate the file with `python3 scripts/update-notices.py` and inspect the differences. Running the default tests does not require accounts. The [optional measurements](performance.md) use separate temporary files.

## Artifacts

- `dist/Rove.app` contains the executable, icon, license, third-party notices and Git exclusion rules. Run `./scripts/build-macos.sh` to build just the app. It checks Cargo and bundle versions, remaps build paths and verifies the ad hoc signature before installing the bundle into `dist`.
- `dist/Rove-<version>-macos-<arch>.dmg` contains the signed app and a link to Applications. [The artwork generator](../scripts/dmg-background.swift) renders a 680 × 420 point mountain panorama at 1× and 2× with the version and architecture. Finder supplies both draggable icons and their labels. The packager mounts the image read-only and checks the window, icon positions, background alias, volume icon, Applications link, bundle resources and signature before detaching it.
- `dist/Rove-<version>-source.zip` contains the source tree, build scripts, workflow, documentation, icon and license files. The packager uses an allowlist and checks the archive. Add new source types to the list when needed. Review the contents before sharing, since matching files can include uncommitted changes.
- Each Linux build produces a portable `Rove-<version>-linux-<arch>.tar.gz` with resources and notices for that architecture. See [Linux packaging](linux.md#build-and-install).
- The local Mac build writes `dist/SHA256SUMS` for the DMG and source ZIP. Each Linux job creates its own manifest. The release includes a single `SHA256SUMS` covering all four downloads.

Local builds and manual previews use an ad hoc signature and keep all files local to the build machine or Actions run. macOS can block downloaded previews. The [signed release path](signing.md) uses Apple Developer ID and notarizes the DMG before publication. For a local build, follow the [source instructions](../README.md#build-on-macos).

## Rehearse a release locally

Build the macOS packages as above. On each Debian 12 build host run the following in a fresh output directory with the matching native Rust toolchain. The verifier checks the archive layout, binary marker, architecture, resources and notices. Run the desktop smoke test as an ordinary user with the [CI dependencies](../.github/workflows/linux-build.yml).

```sh
arch=$(uname -m)
./scripts/build-linux.sh --archive --output-dir "target/$arch"
python3 -I scripts/release_linux.py "$arch" --dist "target/$arch"
sh scripts/linux-smoke.sh "target/$arch"/Rove-*-linux-*.tar.gz
```

Collect the three directories on one machine. Each must contain only its own packages and `SHA256SUMS`. Put the DMG, ZIP and their checksum file in `target/macos`. Choose an unused path for the output directory.

```sh
python3 -I scripts/assemble-preview.py --macos target/macos \
  --aarch64 target/aarch64 --x86-64 target/x86_64 --output target/rehearsal
(cd target/rehearsal/packages && shasum -a 256 -c SHA256SUMS)
```

Review `target/rehearsal/notes.md`. This offline rehearsal runs the asset validation code from the current workflow against local copies. It checks consistency only. Local previews have no Apple notarization ticket or GitHub provenance.

## Icon

The checked-in [ICNS](../macos/Rove.icns) is used for every build. Run `swift scripts/make-icon.swift` to regenerate the size variants and [README icon](images/icon.png) from the Core Graphics artwork. Review the icon at both 16 and 512 pixels.

## GitHub Actions

The [Rust lint workflow](../.github/workflows/rust-lint.yml) runs rustfmt and Clippy on macOS. Run it independently with **Actions → Rust lint → Run workflow** to check Rust code without packaging or publishing.

The [macOS workflow](../.github/workflows/macos.yml) calls Rust lint once per run. It waits for both checks to pass before running the [offline release tests](../scripts/test_publish.py), checking dependency notices, testing the Rust code and building the application. The [signing tests](../scripts/test_sign_macos.py) use simulated Apple responses and temporary files.

| Trigger | Result |
| --- | --- |
| Pull request or push to `main` or `master` | Lint, test, build and verify |
| Manual Rust lint run | Check Rust formatting and run Clippy |
| Manual macOS run | Verify and retain an ad hoc preview for 14 days |
| Manual Linux run | Test both Linux archives in X11 and Wayland and retain the previews for 14 days |
| Push a matching prerelease tag such as `v0.2.0-alpha` | Verify all three builds, sign and notarize the DMG and publish one GitHub prerelease |
| Push a matching stable tag such as `v0.2.0` | Verify all three builds, sign and notarize the DMG and publish one stable GitHub Release |

**Configure the [macos-release environment](signing.md) before pushing a version tag.** Only a tag push triggers signing and publication. Use a manual run to preview the layout first. The tag must be `v` followed by the exact Cargo version. Tags with a prerelease suffix do not replace the latest stable release.

On a tag, the macOS workflow calls the [Linux build](../.github/workflows/linux-build.yml) separately for each architecture. Signing waits for the Mac build and both tested Linux archives from the same commit. Linux jobs have read-only access and receive no Apple credentials.

Only the publish job receives repository write permission. It downloads three artifacts by ID without checking out the repository, verifies their manifests and the changelog against the earlier checks and confirms the tag still refers to the tested commit. [GitHub CLI](https://cli.github.com/manual/gh_release_create) publishes the DMG, two Linux archives, ZIP and `SHA256SUMS`. A rerun leaves a published release untouched. An existing draft stops publication for manual review.

For local checks, use the commands in [Check a release](#check-a-release).
