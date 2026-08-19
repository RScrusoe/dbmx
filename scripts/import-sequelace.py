#!/usr/bin/env python3
"""Import Sequel Ace favorites into the local MyDBMS prototype state.

The importer intentionally prints only counts. Connection values and passwords
are read into the designated private SQLite credential/profile tables and are
never echoed, logged, or written to a fixture.
"""

from __future__ import annotations

import os
import plistlib
import sqlite3
import sys
import uuid
from pathlib import Path
from typing import Any


PROFILE_NAMESPACE = uuid.UUID("1e5a1c67-9e62-4b20-b0d6-1c4b9f7753e6")
GENERIC_GROUP_NAMES = {
    "favorites",
    "favoritefolders",
    "favoritesroot",
    "connections",
    "folders",
    "sequelacefavorites",
    "sequelprofavorites",
}


def text(value: Any) -> str:
    if value is None:
        return ""
    if isinstance(value, bool):
        return "1" if value else "0"
    return str(value).strip()


def first(node: dict[str, Any], *keys: str) -> str:
    lowered = {str(key).lower(): value for key, value in node.items()}
    for key in keys:
        value = text(lowered.get(key.lower()))
        if value:
            return value
    return ""


def port_value(node: dict[str, Any]) -> int:
    raw = first(node, "port", "portNumber", "portnumber")
    try:
        port = int(raw)
    except ValueError:
        return 3306
    return port if 1 <= port <= 65535 else 3306


def folder_name(node: dict[str, Any]) -> str:
    return first(node, "folder", "folderName", "group", "groupName", "title", "name")


def child_values(node: dict[str, Any]) -> list[Any]:
    values: list[Any] = []
    child_keys = {"children", "items", "favorites", "connections", "folders", "favoritefolders"}
    for key, value in node.items():
        if str(key).lower() in child_keys and isinstance(value, (list, dict)):
            values.extend(value if isinstance(value, list) else [value])
    return values


def connection_record(node: dict[str, Any], inherited_folder: str) -> dict[str, Any] | None:
    host = first(node, "host", "hostname", "server", "address")
    if not host:
        return None
    name = first(node, "favoriteName", "connectionName", "displayName", "name", "title")
    name = name or f"{host}:{port_value(node)}"
    username = first(node, "username", "user", "login")
    password = first(node, "password", "pass")
    database = first(node, "defaultDatabase", "database", "db", "schema")
    folder = first(node, "folder", "folderName", "group", "groupName") or inherited_folder

    ssl = first(node, "sslMode", "tlsMode", "useSSL", "ssl")
    ssl_lower = ssl.lower()
    if ssl_lower in {"0", "false", "no", "disabled", "none"}:
        tls_mode = "disabled"
    elif ssl_lower in {"required", "verifyca", "verifyidentity"}:
        tls_mode = "required"
    else:
        tls_mode = "preferred"

    access = first(node, "accessMode", "readOnly", "readonly").lower()
    access_mode = "read_write" if access in {"readwrite", "read_write", "false", "0"} else "read_only"
    return {
        "name": name[:256],
        "host": host[:255],
        "port": port_value(node),
        "username": username[:256],
        "password": password,
        "database": database[:64] or None,
        "folder": folder[:128] or None,
        "tls_mode": tls_mode,
        "access_mode": access_mode,
    }


def walk(value: Any, inherited_folder: str = "", seen: set[tuple[str, int, str]] | None = None) -> list[dict[str, Any]]:
    if seen is None:
        seen = set()
    records: list[dict[str, Any]] = []
    if isinstance(value, dict):
        record = connection_record(value, inherited_folder)
        if record:
            key = (record["host"].lower(), record["port"], record["name"].lower())
            if key not in seen:
                seen.add(key)
                records.append(record)
            # A connection's other fields can contain unrelated dictionaries;
            # still walk explicit child arrays for exports that nest folders.
            child_folder = record["folder"] or inherited_folder
        else:
            candidate = folder_name(value)
            normalized_candidate = candidate.lower().replace(" ", "")
            child_folder = candidate if candidate and normalized_candidate not in GENERIC_GROUP_NAMES else inherited_folder
        for child in child_values(value):
            records.extend(walk(child, child_folder, seen))
        for key, child in value.items():
            if str(key).lower() not in {"children", "items", "favorites", "connections", "folders", "favoritefolders"}:
                if isinstance(child, (dict, list)):
                    # A few Sequel Ace/Sequel Pro exports represent folders as
                    # dictionary keys rather than explicit folderName fields.
                    # Preserve that key as the flat group, while ignoring
                    # well-known synthetic roots such as "Favorites Root".
                    candidate = text(key)
                    normalized_candidate = candidate.lower().replace(" ", "")
                    child_folder = (
                        candidate
                        if candidate and normalized_candidate not in GENERIC_GROUP_NAMES
                        else inherited_folder
                    )
                    records.extend(walk(child, child_folder, seen))
    elif isinstance(value, list):
        for item in value:
            records.extend(walk(item, inherited_folder, seen))
    return records


def state_path() -> Path:
    return Path.home() / "Library" / "Application Support" / "MyDBMS" / "state.sqlite"


def deterministic_id(record: dict[str, Any]) -> str:
    stable = "\x1f".join(
        [
            str(record["folder"] or ""),
            record["name"],
            record["host"].lower(),
            str(record["port"]),
            record["username"],
        ]
    )
    return str(uuid.uuid5(PROFILE_NAMESPACE, stable))


def import_records(plist_path: Path, database_path: Path) -> tuple[int, int]:
    with plist_path.open("rb") as handle:
        records = walk(plistlib.load(handle))
    if not records:
        raise RuntimeError("no connection favorites were recognized")
    database_path.parent.mkdir(parents=True, exist_ok=True)
    connection = sqlite3.connect(database_path)
    try:
        version = int(connection.execute("PRAGMA user_version").fetchone()[0])
        if version < 7:
            raise RuntimeError("MyDBMS state is not migrated yet; run 'make run' once, then retry")
        columns = {row[1] for row in connection.execute("PRAGMA table_info(connection_profiles)")}
        if "folder" not in columns:
            raise RuntimeError("MyDBMS state has no folder column; rebuild once with 'make run'")
        connection.execute("PRAGMA foreign_keys = ON")
        connection.execute("BEGIN IMMEDIATE")
        folders: set[str] = set()
        for record in records:
            profile_id = deterministic_id(record)
            connection.execute(
                """INSERT INTO connection_profiles(
                    profile_id, name, host, port, username, access_mode,
                    tls_mode, default_database, folder
                ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
                ON CONFLICT(profile_id) DO UPDATE SET
                    name=excluded.name, host=excluded.host, port=excluded.port,
                    username=excluded.username, access_mode=excluded.access_mode,
                    tls_mode=excluded.tls_mode, default_database=excluded.default_database,
                    folder=excluded.folder""",
                (
                    profile_id,
                    record["name"],
                    record["host"],
                    record["port"],
                    record["username"],
                    record["access_mode"],
                    record["tls_mode"],
                    record["database"],
                    record["folder"],
                ),
            )
            connection.execute(
                """INSERT INTO credentials(credential_id, profile_id, cleartext_password)
                   VALUES (?, ?, ?)
                   ON CONFLICT(profile_id) DO UPDATE SET
                     cleartext_password=excluded.cleartext_password""",
                (f"credential:{profile_id}", profile_id, record["password"]),
            )
            if record["folder"]:
                folders.add(record["folder"])
        connection.commit()
    except Exception:
        connection.rollback()
        raise
    finally:
        connection.close()
    os.chmod(database_path, 0o600)
    return len(records), len(folders)


def main() -> int:
    if len(sys.argv) > 2:
        print("usage: import-sequelace.sh [path-to-SequelAceFavorites.plist]", file=sys.stderr)
        return 2
    plist_path = Path(sys.argv[1]).expanduser() if len(sys.argv) == 2 else Path.home() / "Downloads" / "SequelAceFavorites.plist"
    if not plist_path.is_file():
        print("Sequel Ace export was not found at the requested path.", file=sys.stderr)
        return 2
    try:
        count, folders = import_records(plist_path, state_path())
    except (OSError, plistlib.InvalidFileException, sqlite3.Error, RuntimeError) as error:
        print(f"Sequel Ace import failed: {error}", file=sys.stderr)
        return 1
    print(f"Imported {count} connections into {folders} folders.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
