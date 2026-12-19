#!/bin/sh
set -eu

# Portable gate for the standalone Rune UI migration workspace. This script is
# intentionally rooted at the project directory so it can be invoked from any
# current working directory (e.g. `make check-rune` or `sh scripts/check-rune.sh`).
project_root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$project_root"

# Verify the pin and install the checked-in core fixes before invoking Cargo.
python3 "$project_root/scripts/test-prepare-rune.py"
sh "$project_root/scripts/prepare-rune.sh"

# Require Rust toolchain with stable available via rustup.
command -v cargo >/dev/null 2>&1 || {
    echo "error: cargo is required; install Rust via rustup (see README.md)" >&2
    exit 1
}
command -v rustup >/dev/null 2>&1 || {
    echo "error: rustup is required to select the stable toolchain (see README.md)" >&2
    exit 1
}
rustup run stable cargo --version >/dev/null 2>&1 || {
    echo "error: stable Rust toolchain is not installed; run 'rustup toolchain install stable'" >&2
    exit 1
}

manifest="apps/rune-dbms/Cargo.toml"

cargo +stable fmt --manifest-path "$manifest" -- --check
cargo +stable test --locked --manifest-path "$manifest"
cargo +stable build --locked --manifest-path "$manifest"
