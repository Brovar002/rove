# Sourced by the macOS packager. Apply the same flags to every Rust crate,
# including runtime panic locations in code compiled from the Cargo cache.
: "${project_dir:?must be set by the build script}"
unit_separator=$(printf '\037')
flags=${CARGO_ENCODED_RUSTFLAGS:-}
if [ -z "$flags" ] && [ -n "${RUSTFLAGS:-}" ]; then
    flags=$(printf '%s' "$RUSTFLAGS" | tr ' ' '\037')
fi
add_mapping() {
    flags="${flags:+$flags$unit_separator}--remap-path-prefix=$1=$2"
}
add_mapping "$HOME" /home/build
add_mapping "${CARGO_HOME:-$HOME/.cargo}" /cargo
add_mapping "${RUSTUP_HOME:-$HOME/.rustup}" /rustup
add_mapping "$project_dir" .
export CARGO_ENCODED_RUSTFLAGS="$flags"
