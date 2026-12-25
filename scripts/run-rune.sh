#!/bin/sh
set -eu

project_root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
app_bundle="$project_root/.build/rune/MyDBMS Rune.app"
contents="$app_bundle/Contents"
app_executable="$contents/MacOS/MyDBMSRune"
bundle_id="dev.mydbms.rune"
manifest="$project_root/apps/rune-dbms/Cargo.toml"
binary="$project_root/apps/rune-dbms/target/aarch64-apple-darwin/release/rune-dbms"
mode=${1:-reopen}

open_existing() {
    if [ ! -x "$app_executable" ]; then
        echo "No built MyDBMS Rune.app found. Run 'make reopen-rune' once to build it." >&2
        exit 1
    fi
    open "$app_bundle"
}

close_previous_rune() {
    # Ask LaunchServices to quit this bundle by its unique identifier. Never
    # signal a process based on a broad name such as "rune" or "MyDBMS".
    osascript -e "tell application id \"$bundle_id\" to quit" >/dev/null 2>&1 || true
    attempt=0
    while [ "$(osascript -e "tell application id \"$bundle_id\" to get running" 2>/dev/null || true)" = "true" ]; do
        attempt=$((attempt + 1))
        if [ "$attempt" -ge 50 ]; then
            echo "MyDBMS Rune.app did not quit after the close request." >&2
            exit 1
        fi
        sleep 0.1
    done
}

build_bundle() {
    cd "$project_root"
    sh "$project_root/scripts/prepare-rune.sh"
    # Release binaries are published, so keep local paths out of panic messages.
    RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$HOME=/home --remap-path-prefix=$project_root=/src" \
    cargo +stable build --locked --release --target aarch64-apple-darwin --manifest-path "$manifest"

    mkdir -p "$contents/MacOS"
    cp "$binary" "$app_executable"
    cat > "$contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleDevelopmentRegion</key>
	<string>en</string>
	<key>CFBundleExecutable</key>
	<string>MyDBMSRune</string>
	<key>CFBundleIdentifier</key>
	<string>dev.mydbms.rune</string>
	<key>CFBundleInfoDictionaryVersion</key>
	<string>6.0</string>
	<key>CFBundleName</key>
	<string>MyDBMS Rune</string>
	<key>CFBundlePackageType</key>
	<string>APPL</string>
	<key>CFBundleShortVersionString</key>
	<string>0.2.0</string>
	<key>CFBundleVersion</key>
	<string>1</string>
	<key>LSMinimumSystemVersion</key>
	<string>13.0</string>
</dict>
</plist>
PLIST
    chmod 755 "$app_executable"
    # The copied executable keeps its linker signature, sealed over the old
    # bundle resources; re-sign so launchd accepts the rewritten Info.plist.
    codesign --force --sign - "$app_bundle" >/dev/null
}

case "$mode" in
    open)
        open_existing
        ;;
    reopen)
        close_previous_rune
        build_bundle
        open -n "$app_bundle"
        ;;
    package)
        build_bundle
        ditto -c -k --keepParent "$app_bundle" "$project_root/.build/dbmx-macos-arm64.zip"
        ;;
    *)
        echo "Usage: $0 [open|reopen|package]" >&2
        exit 2
        ;;
esac
