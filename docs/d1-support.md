# Cloudflare D1 support

MyDBMS can browse a Cloudflare D1 database as a connection profile, read-only or read-write. This note covers how a D1 profile is added, what runs underneath, and what is intentionally left out.

## Adding a D1 connection

1. Log in once with wrangler: `wrangler login`.
2. In the app, open the connection editor and set **Engine** to **Cloudflare D1**.
3. Enter the **D1 database name** (for example `shop1-prod`). The account ID is optional; leave it blank to use the account wrangler is logged into.
4. Pick the **Access** mode: read-only or read-write. Content previews and SQL console remain read-only in both modes; read-write allows the grid's cell edits and row deletes (they always confirm first and show the exact SQL). TLS does not apply to D1 and stays hidden.

No secrets are stored for D1. Authentication lives in wrangler's own login, so the credential row for a D1 profile is empty.

## How queries run

Every D1 operation shells out to wrangler:

```bash
wrangler d1 execute <database> --remote --json --command "<sql>"
```

- Wrangler is resolved from absolute candidate paths first (`~/.bun/bin`, Homebrew, and similar) because a GUI-launched macOS app does not inherit the shell `PATH`. `MYDBMS_D1_WRANGLER` overrides the lookup.
- The wrangler shim starts with `#!/usr/bin/env node`, so the child process gets an explicit `PATH`: the nvm node directory (the default alias, else the highest installed version), then Homebrew, `/usr/local/bin`, `/usr/bin`, and `/bin`. Without this, every D1 call fails with `env: node: No such file or directory` in the app.
- The child also runs in `~/Library/Caches/MyDBMS/wrangler`. A Finder-launched app starts in `/`, where wrangler cannot create its `.wrangler` cache, so it exits 1 before reaching Cloudflare.
- Each command has a 60-second timeout. A statement is capped at 64 KiB; a multi-row delete batch is one statement string with the same cap.
- D1 has no parameter binding for this path, so literals and identifiers are escaped inline: `'` is doubled and identifiers are double-quoted.
- Content reads stay read-only. `execute_query` rejects write keywords, multiple statements, and writes hidden in comments or CTEs. Quotes and comments are handled by a scanner, so a semicolon inside a string literal is allowed.
- Rejected statements return an invalid-query error before wrangler runs. Tests in `rust/connectors/src/d1.rs` and `rust/ffi/src/lib.rs` cover this.

## How writes run (read-write profiles)

Confirmed cell edits and row deletes run through the same wrangler `execute` call, but as a write batch with `--yes` (the child stdin is null, so nothing can stall on a remote prompt):

```bash
wrangler d1 execute <database> --remote --json --yes --command "<sql>"
```

- A cell update is one `UPDATE` statement. The result's remote `meta.changes` must equal exactly 1: a 0-row update is an error (the row changed or vanished) rather than a guessed success.
- A row delete is one `DELETE` per targeted row inside a single `--command` batch, and D1 executes a batch as one SQL transaction — a failing statement rolls back the whole batch, mirroring the MySQL delete semantics.
- Every write result must carry `meta.changes`. A missing value is a parse error, never silent success, and the number of reported statements must match the batch; a disagreement is rejected instead of half-applied.
- Write SQL is built by the same functions that render the confirmation-sheet preview, so what the sheet shows is exactly what wrangler runs. Each confirm first copies the affected rows' INSERT SQL to the clipboard (F-033), so a delete is reversible by hand.
- Write statements are only produced inside MyDBMS: the SQL console and content preview still reject write keywords in both modes.

## Wrangler now, `cf` later

`wrangler` remains the backend. Cloudflare has announced a new CLI, `cf`, as its successor. Once it is stable, the D1 backend should move to `cf`. The change is contained in `rust/connectors/src/d1.rs` (the command builder and the JSON parser) and `locate_wrangler` in the same file. The rest of the app talks to the `DatabaseExplorer` trait and does not change.

## Limitations

- **`WITHOUT ROWID` tables are not supported.** Browse orders by `rowid`, and those tables have none, so browsing them fails. Nothing detects them ahead of time.
- **Counts are exact** and run as `SELECT COUNT(*)`. On very large tables this can be slow.
- **Export is unsupported** for D1 in this version.
- **Results are truncated to `row_limit`** as a whole. Paging re-runs the query with `LIMIT`/`OFFSET` and `ORDER BY rowid` for stable order.
- **Table listing is capped at 500 tables**, and tables with the `_cf_` prefix (Cloudflare internal tables) are excluded.
- **Connection checks run on first use.** Creating the explorer does not contact Cloudflare, so a bad login or database name appears when you first open the profile.

## Tests

- `cargo test -p my-dbms-connectors --lib` covers the SQL escaping, read-only validation, statement parsing, and the write batch tests (a fake wrangler script captures the exact command line).
- `cargo test -p my-dbms-ffi --lib` covers the D1 profile input rules, including the stored access mode, and that read-only profiles reject writes before wrangler runs.
- A live check reads metadata and rows from a real database. It runs only when you pass the database name:

```bash
MYDBMS_D1_DATABASE=shop1-staging cargo test -p my-dbms-connectors --lib d1::tests::live_d1 -- --ignored --nocapture
```

Without `MYDBMS_D1_DATABASE` the live check skips, so `make test-integration` stays green. The MySQL harness never targets D1.
