#!/bin/sh
# Install into PREFIX or make a relocatable Linux archive from the same layout.
set -eu

usage() {
    cat <<'HELP'
Usage: scripts/build-linux.sh (--install | --archive) [options]
  --install         Install to ${DESTDIR}${PREFIX} (default PREFIX=$HOME/.local)
  --archive         Write Rove-VERSION-linux-ARCH.tar.gz under dist/
  --binary FILE     Package an existing Linux rove executable without rebuilding
  --notices FILE    Use an existing Linux THIRD_PARTY_NOTICES.txt
  --output-dir DIR  Choose a destination for --archive
  -h, --help        Show this help

Archives require GNU tar and GNU readelf (binutils). Build for glibc 2.36 or
earlier. Generating notices requires Python 3 and a populated Cargo cache.
Provide --binary and --notices to package a verified build without Cargo.
HELP
}

die() {
    printf '%s\n' "$*" >&2
    exit 1
}

mode=
binary=
notices=
output=
while [ "$#" -gt 0 ]; do
    case "$1" in
        --install|--archive)
            [ -z "$mode" ] || die 'Choose either --install or --archive.'
            mode=$1
            ;;
        --binary|--notices|--output-dir)
            [ "$#" -ge 2 ] && [ -n "$2" ] || die "Missing value for $1."
            case "$1" in
                --binary) binary=$2 ;;
                --notices) notices=$2 ;;
                --output-dir) output=$2 ;;
            esac
            shift
            ;;
        -h|--help) usage; exit 0 ;;
        *) die "Unknown option: $1" ;;
    esac
    shift
done
[ -n "$mode" ] || { usage >&2; exit 1; }
project_dir=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
if [ "$mode" = --install ]; then
    [ -z "$output" ] || die '--output-dir applies only to --archive.'
    prefix=${PREFIX:-"$HOME/.local"}
    case "$prefix" in /*) ;; *) die 'PREFIX must be absolute.' ;; esac
    case "${DESTDIR:-}" in ''|/*) ;; *) die 'DESTDIR must be absolute.' ;; esac
    root=${DESTDIR:-}$prefix
    case "$root/" in */../*) die 'Parent traversal is not allowed in an installation path.' ;; esac
fi

if [ -z "$binary" ]; then
    target=${CARGO_TARGET_DIR:-"$project_dir/target"}
    case "$target" in /*) ;; *) target="$PWD/$target" ;; esac
    (
        cd "$project_dir"
        . ./scripts/release-env.sh
        cargo build --release --locked --bin rove --target-dir "$target"
    )
    binary="$target/release/rove"
fi

[ -f "$binary" ] && [ -s "$binary" ] || die 'Expected a Linux rove binary.'
# Read e_machine instead of labelling a cross-built archive with the host CPU.
header=$(od -An -tx1 -N20 -- "$binary" | tr -d '[:space:]')
case "$header" in
    7f454c460201*3e00) arch=x86_64 ;;
    7f454c460201*b700) arch=aarch64 ;;
    *) die 'Expected a little-endian 64-bit Linux ELF binary for x86_64 or aarch64.' ;;
esac
version=$(awk -F '"' '/^version *= *"/ { print $2; exit }' "$project_dir/Cargo.toml")
case "$version" in ''|*[!0-9A-Za-z.+-]*) die 'Invalid Cargo version.' ;; esac
LC_ALL=C grep -aFq -- "$version" "$binary" || die 'The binary does not match the Cargo version.'

# Stage only in a unique private directory. Never remove the install prefix.
if [ "$mode" = --archive ]; then
    output=${output:-"$project_dir/dist"}
    # Even weak imports can add a loader requirement. Inspect the packaged
    # ELF itself, including when a cross-built executable was supplied.
    baseline=2.36
    versions=$(LC_ALL=C readelf --wide --version-info -- "$binary") ||
        die 'Cannot inspect the Linux executable. Install binutils.'
    required=$(printf '%s\n' "$versions" |
        sed -n 's/.*Name: GLIBC_\([0-9][0-9.]*\)[[:space:]].*/\1/p' |
        LC_ALL=C sort -V | tail -n 1)
    [ -n "$required" ] || die 'Missing glibc version requirements in the Linux executable.'
    highest=$(printf '%s\n' "$baseline" "$required" | LC_ALL=C sort -V | tail -n 1)
    [ "$highest" = "$baseline" ] ||
        die "This binary requires glibc $required. Build preview archives on Debian 12 (glibc $baseline) or use --install for this computer."
    printf 'Highest glibc version required by %s: %s\n' "$arch" "$required"
    mkdir -p -- "$output"
    stem="Rove-$version-linux-$arch"
    archive="$output/$stem.tar.gz"
    [ ! -e "$archive" ] || die "Archive already exists: $archive"
    stage=$(mktemp -d -- "$output/.rove-package.XXXXXXXX")
    root="$stage/$stem"
else
    stage=$(mktemp -d -- "${TMPDIR:-/tmp}/rove-install.XXXXXXXX")
fi
trap 'rm -r -- "${stage:?}"' EXIT
trap 'exit 1' HUP INT TERM

if [ -z "$notices" ]; then
    notices="$stage/THIRD_PARTY_NOTICES.txt"
    python3 "$project_dir/scripts/update-notices.py" --linux --output "$notices"
fi
[ -f "$notices" ] && [ -s "$notices" ] || die 'Expected a Linux dependency notice file.'

umask 022
install -Dm644 -T -- "$project_dir/macos/rove.gitignore" "$root/share/rove/rove.gitignore"
install -Dm644 -T -- "$project_dir/linux/dev.rove.desktop.desktop" "$root/share/applications/dev.rove.desktop.desktop"
install -Dm644 -T -- "$project_dir/docs/images/icon.png" "$root/share/icons/hicolor/512x512/apps/dev.rove.desktop.png"
install -Dm644 -T -- "$project_dir/LICENSE" "$root/share/doc/rove/LICENSE"
install -Dm644 -T -- "$notices" "$root/share/doc/rove/THIRD_PARTY_NOTICES.txt"
install -Dm755 -T -- "$binary" "$root/bin/rove"

if [ "$mode" = --archive ]; then
    tar --sort=name --owner=0 --group=0 --numeric-owner --mtime="@${SOURCE_DATE_EPOCH:-0}" \
        -czf "$stage/package.tar.gz" -C "$stage" "$stem"
    tar -tzf "$stage/package.tar.gz" >/dev/null
    # The stage shares a filesystem with the destination. Never clobber a
    # concurrently published archive or expose an incomplete gzip stream.
    ln -T -- "$stage/package.tar.gz" "$archive"
    printf 'Packaged %s\n' "$archive"
else
    printf 'Installed %s\n' "$root/bin/rove"
fi
