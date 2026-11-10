#!/bin/sh
set -eu

project_root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$project_root"

python3 "$project_root/scripts/test-import-sequelace.py"

export CLANG_MODULE_CACHE_PATH="$project_root/.build/clang-module-cache"
export SWIFTPM_MODULECACHE_OVERRIDE="$CLANG_MODULE_CACHE_PATH"

command -v cargo >/dev/null 2>&1 || {
    echo "error: Rust is required; install it with the command in README.md" >&2
    exit 1
}

cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
cargo build --locked --workspace

"$project_root/scripts/generate-ffi.sh"

swift test --disable-sandbox -Xswiftc -warnings-as-errors
swift build --disable-sandbox -Xswiftc -warnings-as-errors

"$project_root/scripts/check-rune.sh"
