#!/bin/sh
set -eu

project_root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
target_triple=aarch64-apple-darwin
library="$project_root/target/$target_triple/release/libmy_dbms_ffi.dylib"
temporary_output="$project_root/.build/generated-ffi"
ffi_output="$project_root/Generated/FFI"
swift_output="$project_root/Generated/Swift"

cd "$project_root"

"$project_root/scripts/build-rust-ffi.sh"

rm -rf "$temporary_output"
mkdir -p "$temporary_output" "$ffi_output/include" "$swift_output"
rm -f \
    "$ffi_output/my_dbms_ffi.swift" \
    "$ffi_output/my_dbms_ffiFFI.h" \
    "$ffi_output/my_dbms_ffiFFI.modulemap"
cargo run \
    --locked \
    --package my-dbms-ffi \
    --features bindgen \
    --bin uniffi-bindgen \
    -- generate \
    --library "$library" \
    --language swift \
    --out-dir "$temporary_output" \
    --no-format

cp "$temporary_output/my_dbms_ffi.swift" "$swift_output/my_dbms_ffi.swift"
cp "$temporary_output/my_dbms_ffiFFI.h" "$ffi_output/include/my_dbms_ffiFFI.h"
sed 's/header "my_dbms_ffiFFI.h"/header "include\/my_dbms_ffiFFI.h"/' \
    "$temporary_output/my_dbms_ffiFFI.modulemap" > "$ffi_output/module.modulemap"

echo "Generated Swift FFI bindings in Generated/Swift and Generated/FFI"
