#!/usr/bin/env python3
"""Focused synthetic contract test for the Sequel Ace importer."""

from __future__ import annotations

import importlib.util
import plistlib
import sqlite3
import tempfile
from pathlib import Path


def load_importer():
    path = Path(__file__).with_name("import-sequelace.py")
    spec = importlib.util.spec_from_file_location("sequelace_importer", path)
    if spec is None or spec.loader is None:
        raise RuntimeError("could not load importer")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def main() -> int:
    importer = load_importer()
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        plist_path = root / "favorites.plist"
        state_path = root / "state.sqlite"
        plist = {
            "Favorites Root": {
                "Children": {
                    "Stage": [
                        {
                            "favoriteName": "Tunnel A",
                            "host": "127.0.0.1",
                            "port": 10009,
                            "user": "",
                            "password": "secret-not-printed",
                            "database": "tenant_a",
                        },
                        {
                            "favoriteName": "Tunnel A",
                            "host": "127.0.0.1",
                            "port": 10009,
                            "user": "",
                            "password": "secret-not-printed",
                            "database": "tenant_a",
                        },
                    ]
                }
            }
        }
        with plist_path.open("wb") as handle:
            plistlib.dump(plist, handle)
        connection = sqlite3.connect(state_path)
        connection.executescript(
            """
            PRAGMA user_version = 7;
            CREATE TABLE connection_profiles(
              profile_id TEXT PRIMARY KEY, name TEXT NOT NULL, host TEXT NOT NULL,
              port INTEGER NOT NULL, username TEXT NOT NULL, access_mode TEXT NOT NULL,
              tls_mode TEXT NOT NULL, default_database TEXT, folder TEXT
            );
            CREATE TABLE credentials(
              credential_id TEXT PRIMARY KEY, profile_id TEXT NOT NULL UNIQUE,
              cleartext_password TEXT NOT NULL
            );
            """
        )
        connection.commit()
        connection.close()
        count, folders = importer.import_records(plist_path, state_path)
        assert (count, folders) == (1, 1)
        connection = sqlite3.connect(state_path)
        assert connection.execute("SELECT COUNT(*) FROM connection_profiles").fetchone()[0] == 1
        assert connection.execute("SELECT folder FROM connection_profiles").fetchone()[0] == "Stage"
        assert connection.execute("SELECT COUNT(*) FROM credentials").fetchone()[0] == 1
        connection.close()
    print("Sequel Ace importer synthetic contract: passed")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
