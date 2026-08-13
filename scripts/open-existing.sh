#!/bin/sh
set -eu

project_root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
app_bundle="$project_root/.build/MyDBMS.app"

if [ ! -x "$app_bundle/Contents/MacOS/MyDBMS" ]; then
    echo "No built MyDBMS.app found. Run 'make run' once to build it." >&2
    exit 1
fi

pkill -x MyDBMS 2>/dev/null || true
for _ in 1 2 3 4 5 6 7 8 9 10; do
    if ! pgrep -x MyDBMS >/dev/null 2>&1; then
        break
    fi
    sleep 0.1
done
open -n "$app_bundle"
