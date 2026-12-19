#!/bin/sh
set -eu

# Rune-only gate. The Swift app, its tests and its generated bindings were
# removed from this branch; running Swift tests here caused regressions to be
# inferred from a codebase that is no longer part of this product.

project_root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$project_root"

python3 "$project_root/scripts/test-import-sequelace.py"

command -v cargo >/dev/null 2>&1 || {
    echo "error: Rust is required; install it with the command in README.md" >&2
    exit 1
}

cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
cargo build --locked --workspace

"$project_root/scripts/check-rune.sh"
