#!/bin/sh
set -eu

# Provision the documented checkout separately; builds never clone or fetch it.
project_root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
rune_source="$project_root/rune"
expected_revision=f73f72cdc563534e4f7de9f5a79bed007ac42384
if ! actual_revision=$(git -C "$rune_source" rev-parse HEAD 2>/dev/null); then
    echo "error: missing Rune checkout at $rune_source; see apps/rune-dbms/vendor/README.md" >&2
    exit 1
fi
if [ "$actual_revision" != "$expected_revision" ]; then
    echo "error: Rune must be at $expected_revision (found $actual_revision)" >&2
    exit 1
fi

for patch_name in native-quit-loop.patch sql-gutter-fragments.patch header-selection.patch flat-buttons.patch filter-select-width.patch double-press-modal.patch wheel-chain.patch visual-tweaks.patch; do
    patch_file="$project_root/apps/rune-dbms/patches/$patch_name"
    if git -C "$rune_source" apply --reverse --check "$patch_file" 2>/dev/null; then
        continue
    fi
    # Upgrade checkouts that already have the earlier table patch applied.
    if [ "$patch_name" = header-selection.patch ]; then
        upgrade="$project_root/apps/rune-dbms/patches/row-highlight-upgrade.patch"
        if git -C "$rune_source" apply --check "$upgrade" 2>/dev/null; then
            git -C "$rune_source" apply "$upgrade"
            if git -C "$rune_source" apply --reverse --check "$patch_file" 2>/dev/null; then
                continue
            fi
            git -C "$rune_source" apply --reverse "$upgrade"
        fi
    fi
    if ! git -C "$rune_source" apply --check "$patch_file"; then
        echo "error: Rune patch $patch_name is missing or conflicts with local edits; checkout preserved" >&2
        exit 1
    fi
    git -C "$rune_source" apply "$patch_file"
done
