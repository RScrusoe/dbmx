#!/bin/sh
set -eu

project_root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
version=${1:-$(git -C "$project_root" describe --tags --exact-match 2>/dev/null || echo dev)}
app_bundle="$project_root/.build/MyDBMS.app"
contents="$app_bundle/Contents"
executable="$project_root/.build/arm64-apple-macosx/release/MyDBMS"
dmg="$project_root/.build/dbmx-$version.dmg"

cd "$project_root"

export CLANG_MODULE_CACHE_PATH="$project_root/.build/clang-module-cache"
export SWIFTPM_MODULECACHE_OVERRIDE="$CLANG_MODULE_CACHE_PATH"

"$project_root/scripts/build-rust-ffi.sh"
"$project_root/scripts/generate-ffi.sh"
swift build -c release --disable-sandbox -Xswiftc -warnings-as-errors

mkdir -p "$contents/MacOS" "$contents/Resources"
cp "$executable" "$contents/MacOS/MyDBMS"
cp "$project_root/support/Info.plist" "$contents/Info.plist"
chmod +x "$contents/MacOS/MyDBMS"
xattr -cr "$app_bundle"
codesign --force --deep --sign - "$app_bundle"

rm -f "$dmg"
hdiutil create -volname "dbmx-$version" -srcfolder "$app_bundle" -ov -format UDZO "$dmg"

echo "Created $dmg"
