# Packaging Rove for macOS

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
- `dist/SHA256SUMS` covers the disk image and source archive. Checksums let readers compare their downloads with the release files.

Local builds and manual previews use an ad hoc signature and keep all files local to the build machine or Actions run. macOS can block downloaded previews. The [signed release path](signing.md) uses Apple Developer ID and notarizes the DMG before publication. For a local build, follow the [source instructions](../README.md#build-on-macos).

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
| Push a matching prerelease tag such as `v0.1.1-alpha` | Verify, sign and notarize the DMG, then publish a GitHub prerelease |
| Push a matching stable tag such as `v0.1.1` | Verify, sign and notarize the DMG, then publish a stable GitHub Release |

**Configure the [macos-release environment](signing.md) before pushing a version tag.** Only a tag push triggers signing and publication. Use a manual run to preview the layout first. The tag must be `v` followed by the exact Cargo version. Tags with a prerelease suffix do not replace the latest stable release.

Only the publish job receives repository write permission. It downloads the verified artifact by ID without checking out the repository. It validates the filenames, both SHA-256 digests and the changelog section, then confirms the tag still refers to the tested commit. [GitHub CLI](https://cli.github.com/manual/gh_release_create) publishes the DMG, ZIP and `SHA256SUMS`. A rerun leaves a published release untouched. An existing draft stops publication for manual review.

For local checks, use the commands in [Check a release](#check-a-release).
