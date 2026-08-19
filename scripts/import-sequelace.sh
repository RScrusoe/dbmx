#!/bin/sh
set -eu

project_root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
python3 "$project_root/scripts/import-sequelace.py" "${1:-$HOME/Downloads/SequelAceFavorites.plist}"
