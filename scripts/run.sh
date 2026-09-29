#!/bin/sh
set -eu

project_root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
app_bundle="$project_root/.build/MyDBMS.app"
contents="$app_bundle/Contents"
build_config="${MYDBMS_BUILD_CONFIG:-release}"
executable="$project_root/.build/arm64-apple-macosx/$build_config/MyDBMS"

cd "$project_root"

# Reopen is intentionally a clean app-session boundary: close every MyDBMS
# instance before compiling so no old process can remain attached to the
# bundle that is about to be launched.
pkill -x MyDBMS 2>/dev/null || true
for _ in 1 2 3 4 5 6 7 8 9 10; do
    if ! pgrep -x MyDBMS >/dev/null 2>&1; then
        break
    fi
    sleep 0.1
done

export CLANG_MODULE_CACHE_PATH="$project_root/.build/clang-module-cache"
export SWIFTPM_MODULECACHE_OVERRIDE="$CLANG_MODULE_CACHE_PATH"

"$project_root/scripts/build-rust-ffi.sh"
"$project_root/scripts/generate-ffi.sh"
swift build -c "$build_config" --disable-sandbox -Xswiftc -warnings-as-errors

mkdir -p "$contents/MacOS" "$contents/Resources"
cp "$executable" "$contents/MacOS/MyDBMS"
cp "$project_root/support/Info.plist" "$contents/Info.plist"
chmod +x "$contents/MacOS/MyDBMS"
xattr -cr "$app_bundle"
codesign --force --deep --sign - "$app_bundle"

open -n "$app_bundle"
