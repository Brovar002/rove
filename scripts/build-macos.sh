#!/bin/sh
set -eu

project_dir=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
cd "$project_dir"

if command -v cargo >/dev/null 2>&1; then
    cargo_bin=$(command -v cargo)
elif [ -x "$HOME/.cargo/bin/cargo" ]; then
    cargo_bin="$HOME/.cargo/bin/cargo"
else
    printf '%s\n' 'Cargo was not found. Install Rust and try again.' >&2
    exit 1
fi

/usr/bin/plutil -lint macos/Info.plist
. "$project_dir/scripts/release-env.sh"
"$cargo_bin" build --locked --release --bin rove --target-dir "$project_dir/target"

package_id=$("$cargo_bin" pkgid --locked --offline --package rove)
version=${package_id##*#}
version=${version##*@}
mkdir -p "$project_dir/dist"
stage=$(mktemp -d "$project_dir/dist/.build.XXXXXXXX")
trap 'rm -rf "$stage"' EXIT
bundle_path="$stage/Rove.app"
mkdir -p "$bundle_path/Contents/MacOS" "$bundle_path/Contents/Resources"
install -m 755 target/release/rove "$bundle_path/Contents/MacOS/rove"
install -m 644 macos/Info.plist "$bundle_path/Contents/Info.plist"
install -m 644 macos/Rove.icns "$bundle_path/Contents/Resources/Rove.icns"
install -m 644 macos/rove.gitignore "$bundle_path/Contents/Resources/rove.gitignore"
install -m 644 LICENSE macos/THIRD_PARTY_NOTICES.txt "$bundle_path/Contents/Resources/"
for license_file in macos/LICENSE-*; do
    install -m 644 "$license_file" "$bundle_path/Contents/Resources/$(basename "$license_file")"
done

/usr/bin/codesign --force --sign - --timestamp=none "$bundle_path"
/usr/bin/codesign --verify --strict "$bundle_path"
python3 scripts/release.py install "$bundle_path" "$version"
printf 'Built %s\n' "$project_dir/dist/Rove.app"
