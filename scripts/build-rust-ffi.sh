#!/bin/sh
set -eu

project_root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
target_triple=aarch64-apple-darwin

cd "$project_root"

command -v cargo >/dev/null 2>&1 || {
    echo "error: Rust/Cargo is required" >&2
    exit 1
}

rustup target add "$target_triple"

MACOSX_DEPLOYMENT_TARGET=15.0 cargo build \
    --locked \
    --package my-dbms-ffi \
    --release \
    --target "$target_triple"
