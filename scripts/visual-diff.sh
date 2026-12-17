#!/bin/sh
# List the capture PNGs that differ between two visual-QA folders.
#
# Usage: sh scripts/visual-diff.sh <before> <after>
#
# Files are matched by name. Each differing PNG prints one line:
#   REMOVED <name>             present before, gone after
#   ADDED <name>               present after, not before
#   CHANGED <name> (<px> px)    same name, different bytes (pixel count when
#                              ImageMagick's compare is installed)
# The last line always summarizes: "<changed> changed, <added> added, <removed> removed".
set -u

if [ "$#" -ne 2 ]; then
    echo "usage: $0 <before> <after>" >&2
    exit 2
fi

before=$1
after=$2

for dir in "$before" "$after"; do
    if [ ! -d "$dir" ]; then
        echo "not a directory: $dir" >&2
        exit 2
    fi
done

work=$(mktemp -d) || exit 2
trap 'rm -rf "$work"' EXIT HUP INT TERM

# Sorted bare file names, one per line, so names with spaces stay intact.
list_pngs() {
    (
        cd "$1" || exit 2
        for file in *.png; do
            [ -f "$file" ] && printf '%s\n' "$file"
        done
    ) | sort
}

list_pngs "$before" > "$work/before"
list_pngs "$after" > "$work/after"

if command -v compare > /dev/null 2>&1; then
    can_compare=1
else
    can_compare=0
fi

changed=0
added=0
removed=0

while IFS= read -r name; do
    if [ ! -f "$after/$name" ]; then
        printf 'REMOVED %s\n' "$name"
        removed=$((removed + 1))
    elif ! cmp -s "$before/$name" "$after/$name"; then
        if [ "$can_compare" -eq 1 ]; then
            pixels=$(compare -metric AE "$before/$name" "$after/$name" null: 2>&1 || true)
            printf 'CHANGED %s (%s px)\n' "$name" "$pixels"
        else
            printf 'CHANGED %s\n' "$name"
        fi
        changed=$((changed + 1))
    fi
done < "$work/before"

while IFS= read -r name; do
    if [ ! -f "$before/$name" ]; then
        printf 'ADDED %s\n' "$name"
        added=$((added + 1))
    fi
done < "$work/after"

printf '%s changed, %s added, %s removed\n' "$changed" "$added" "$removed"
