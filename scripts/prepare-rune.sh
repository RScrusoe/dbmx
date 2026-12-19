#!/bin/sh
set -eu

# Verify the documented checkout separately; builds never clone, fetch, or patch it.
project_root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
rune_source="$project_root/rune"
expected_revision=cca5df6fafb4721d96fe105f126ebfd2ec351bb6
if ! actual_revision=$(git -C "$rune_source" rev-parse HEAD 2>/dev/null); then
    echo "error: missing Rune checkout at $rune_source; see apps/rune-dbms/vendor/README.md" >&2
    exit 1
fi
if [ "$actual_revision" != "$expected_revision" ]; then
    echo "error: Rune must be at $expected_revision (found $actual_revision)" >&2
    exit 1
fi
