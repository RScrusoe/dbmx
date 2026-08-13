#!/bin/sh
set -eu

if ! pgrep -x MyDBMS >/dev/null 2>&1; then
    echo "MyDBMS is not running. Start it with: make run"
    exit 0
fi

process_id=$(pgrep -x MyDBMS | head -n 1)
echo "MyDBMS process memory (RSS/VSZ are KiB; cache estimates appear in make logs):"
ps -p "$process_id" -o pid=,rss=,vsz=,etime=,command=
