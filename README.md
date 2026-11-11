# dbmx

Blazingly fast, obsessively convenient, full of aha moments — yet another database explorer for Mac, except this one actually feels good to use.

dbmx is a native Apple-Silicon macOS database workstation built with SwiftUI/AppKit and a Rust engine. It is designed for quick navigation, table browsing, filtering, and repeated movement through an active data-investigation context without unnecessary refetching or state loss.

## Features

See [FEATURES.html](FEATURES.html) for the complete user-visible feature list with acceptance criteria (`F-###` IDs). The implementation plan and task status live in [TECH_TASKS.html](TECH_TASKS.html); the test suite inventory and progress are tracked in [TEST_PLAN.md](TEST_PLAN.md).

Highlights:

- Native Mac app (SwiftUI shell, AppKit grid), no installed runtime or driver
- Rust domain engine with MySQL 8+ support (SQLite planned next)
- Connection profiles with explicit read-only/read-write access modes
- Bounded pagination, persistent filter bar, sortable columns
- Retained table sessions: returning to a visited table restores its snapshot and UI state without refetching
- In-memory database/table catalogs with search and explicit refresh
- Cell inspector with JSON formatting, find/highlight navigation, and safe editing for read/write profiles
- Export selected rows as JSON/CSV/INSERT SQL; Sequel Ace favorites import

## Requirements

- Apple Silicon Mac running macOS 15 or newer
- Full Xcode selected with `xcode-select`
- Rust stable toolchain with `rustfmt` and `clippy`

Install Rust:

```sh
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile default
source "$HOME/.cargo/env"
```

After installing Xcode from the App Store, select and initialize it:

```sh
sudo xcode-select --switch /Applications/Xcode.app/Contents/Developer
sudo xcodebuild -license accept
sudo xcodebuild -runFirstLaunch
```

## Build and run

```sh
make run      # rebuild and launch .build/MyDBMS.app
make reopen   # close running instances, rebuild, relaunch
make open     # launch the last built app without rebuilding
```

The first build compiles the Rust engine (`aarch64-apple-darwin`, release), regenerates the pinned UniFFI Swift bindings, statically links them into the Swift executable, and assembles `.build/MyDBMS.app`. Open `Package.swift` in Xcode only after one successful command-line build so the generated bindings exist.

## Test

```sh
make check    # fast gate (~2 min, no Docker): fmt/clippy/unit tests, UniFFI regen, swift test
```

Live MySQL integration tests require Docker Desktop:

```sh
make test-integration             # ephemeral mysql:8.0 container on 127.0.0.1:13306
make test-integration --keep      # keep the container running while iterating
```

Scoped iteration:

```sh
cargo test -p my-dbms-connectors --lib
cargo test -p my-dbms-ffi --lib
swift test --filter <Name>
```

## Release DMG

Build an optimized, ad-hoc-signed `.app` and package it as a compressed DMG (uses the current git tag as the version when HEAD is exactly on one):

```sh
./scripts/make-dmg.sh            # -> .build/dbmx-<version>.dmg
./scripts/make-dmg.sh 0.1        # force an explicit version suffix
```

The resulting DMG contains `MyDBMS.app`; drag it to `/Applications` to install. The bundle is ad-hoc signed and not notarized, so Gatekeeper requires right-click > Open on first launch (or `xattr -cr /Applications/MyDBMS.app`).

To publish a release with the DMG attached:

```sh
git tag 0.1 && git push origin 0.1
gh release create 0.1 .build/dbmx-0.1.dmg --title "dbmx 0.1" --notes "..."
```

## Development logs and metrics

```sh
make logs      # stream secret-safe app events from Unified Logging
make metrics   # report RSS/VSZ for the running app
```

The app writes telemetry to macOS Unified Logging rather than a live text file. In Diagnostics, **Open Logs…** creates a secret-safe snapshot of the last hour at `~/Library/Logs/MyDBMS/` and opens it in the default app or an app you choose. Snapshots retain at most 10 files and 25 MiB. This is separate from the in-memory SQL/parameter trace, which is never exported.

Events report only fixed event names, outcomes, phase durations, safe connection-failure categories, pool/cache use, schema version, estimated cache bytes, and bounded counts; they never log connection details, database/table names, SQL, credentials, or row values.

## Usage analytics (temporary, 1–2 weeks)

```sh
make usage-report   # read-only flow report (7/30/90-day windows) from the local store
```

Store: `~/Library/Application Support/MyDBMS/state.sqlite`, table `usage_events` (90-day / 20 MiB cap, idle-only cleanup). Columns: `recorded_at`, `event_kind` (`browse_page|table_open|filter_apply|filter_clear|sort_apply|session_probe|session_restore|inspector_open|query_run|session_summary`), `offset_bucket` (0 first page / 1 page 2 / 2 deeper), `page_size`, `filter_count`, `has_explicit_sort`, `refresh`, `cache_hit`, `tab_count`, `duration_ms`, `profile_name`, `database_name`, `table_name`, `sort_column`, `sort_indexed`, `limit_value`, `offset_value`, `filter_summary` (JSON column/operator descriptors, no values), `sql_text` (only while `USAGE_LOG_RAW_SQL=true` in `rust/ffi/src/lib.rs`; flip off after the window). Never stored: credentials, hosts, ports, filter/cell values in structured fields. Key query — pagination shares: `SELECT offset_bucket, COUNT(*) FROM usage_events WHERE event_kind='browse_page' AND recorded_at >= strftime('%s','now','-7 days') GROUP BY offset_bucket;` (swap `-7 days` for 30/90).

## Toolchain baseline

Verified on 2026-08-13:

- Apple Silicon (`arm64`), macOS 26.6
- Xcode 26.6 (build 17F113), Apple Swift 6.3.3
- Rust 1.97.1 and Cargo 1.97.1

## Running Swift main alongside Rune migration

The working Swift app and experimental Rune app have separate bundles. While
working on `rune-migration`, reopen the already-built Swift app without rebuilding:

```sh
open "/Users/developer/workspace/my/my_dbms/.build/MyDBMS.app"
```

Use `make reopen-rune` to rebuild and launch Rune, or `make open-rune` to open its
existing build. These commands target only `MyDBMS Rune.app` and never close the
Swift app. Do not run `make reopen` on the migration branch: it rebuilds the Swift
bundle from that branch. To rebuild Swift main, first switch to `main`, then run
`make reopen`.

Rune uses `~/Library/Application Support/MyDBMS Rune/state.sqlite`, its own
`dev.mydbms.rune` accent preferences, and `~/Library/Logs/MyDBMS Rune` snapshots.
It does not import or modify the main app's profiles, settings, or saved sessions.
Synthetic fixtures and disposable integration databases remain the migration
verification sources.
