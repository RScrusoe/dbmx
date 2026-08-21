#!/bin/sh
set -eu

project_root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
app_bundle="$project_root/.build/MyDBMS.app"

if [ ! -x "$app_bundle/Contents/MacOS/MyDBMS" ]; then
    echo "No built MyDBMS.app found. Run 'make reopen' once to build it." >&2
    exit 1
fi

# LaunchServices activates the existing instance for this bundle identifier;
# it only creates a process when the app is not already running.
open "$app_bundle"
