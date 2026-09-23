#!/usr/bin/env python3
"""Privacy-scoped usage report for MyDBMS.

Reads the local `state.sqlite` read-only and prints flow rankings from the
bounded `usage_events` table: the pagination-depth histogram that settles the
OFFSET-vs-keyset debate, top flows by count, hot-switch/restore hit rates,
and the temporary-analysis context (profiles, tables, sorts, filters, SQL).

Usage:
    python3 scripts/usage-report.py [--db PATH] [--days 7|30|90]

Defaults to ~/Library/Application Support/MyDBMS/state.sqlite and all three
windows. Never writes; opens the database in read-only mode.
"""

import argparse
import json
import os
import sqlite3
import sys
import time
from collections import Counter

DAY = 86_400
WINDOWS = (7, 30, 90)
BUCKET_NAMES = {0: "first page", 1: "page 2", 2: "deeper than page 2"}

DEFAULT_DB = os.path.expanduser(
    "~/Library/Application Support/MyDBMS/state.sqlite"
)


def connect(path):
    if not os.path.exists(path):
        print(f"error: no state database at {path}", file=sys.stderr)
        sys.exit(1)
    return sqlite3.connect(f"file:{path}?mode=ro", uri=True)


def histogram(conn, cutoff):
    rows = conn.execute(
        "SELECT offset_bucket, COUNT(*) FROM usage_events "
        "WHERE event_kind = 'browse_page' AND recorded_at >= ? "
        "GROUP BY offset_bucket",
        (cutoff,),
    ).fetchall()
    counts = {bucket: count for bucket, count in rows}
    total = sum(counts.values())
    return counts, total


def top_flows(conn, cutoff):
    return conn.execute(
        "SELECT event_kind, COUNT(*) FROM usage_events "
        "WHERE recorded_at >= ? GROUP BY event_kind "
        "ORDER BY COUNT(*) DESC, event_kind ASC",
        (cutoff,),
    ).fetchall()


def hit_rate(conn, kind, cutoff):
    hits, total = conn.execute(
        "SELECT COUNT(CASE WHEN cache_hit = 1 THEN 1 END), COUNT(*) "
        "FROM usage_events WHERE event_kind = ? AND recorded_at >= ?",
        (kind, cutoff),
    ).fetchone()
    return hits, total


def top_tables(conn, cutoff, limit=15):
    return conn.execute(
        "SELECT COALESCE(profile_name, '(unknown)'), "
        "COALESCE(database_name, '(unknown)'), "
        "COALESCE(table_name, '(unknown)'), COUNT(*) "
        "FROM usage_events WHERE event_kind = 'browse_page' AND recorded_at >= ? "
        "GROUP BY 1, 2, 3 ORDER BY COUNT(*) DESC LIMIT ?",
        (cutoff, limit),
    ).fetchall()


def top_sorts(conn, cutoff, limit=15):
    return conn.execute(
        "SELECT sort_column, COALESCE(sort_indexed, -1), COUNT(*) "
        "FROM usage_events WHERE event_kind = 'browse_page' "
        "AND sort_column IS NOT NULL AND recorded_at >= ? "
        "GROUP BY 1, 2 ORDER BY COUNT(*) DESC LIMIT ?",
        (cutoff, limit),
    ).fetchall()


def filter_breakdown(conn, cutoff, limit=15):
    rows = conn.execute(
        "SELECT filter_summary FROM usage_events "
        "WHERE event_kind = 'browse_page' AND filter_summary IS NOT NULL "
        "AND filter_summary != '[]' AND recorded_at >= ?",
        (cutoff,),
    ).fetchall()
    columns: Counter = Counter()
    operators: Counter = Counter()
    browses_with_filters = 0
    for (summary,) in rows:
        try:
            filters = json.loads(summary)
        except (ValueError, TypeError):
            continue
        if not filters:
            continue
        browses_with_filters += 1
        for entry in filters:
            columns[entry.get("c", "?")] += 1
            operators[entry.get("o", "?")] += 1
    return browses_with_filters, columns.most_common(limit), operators.most_common(limit)


def sql_stats(conn, cutoff):
    return conn.execute(
        "SELECT COUNT(CASE WHEN sql_text IS NOT NULL THEN 1 END), "
        "COUNT(*), COALESCE(AVG(LENGTH(sql_text)), 0) "
        "FROM usage_events WHERE recorded_at >= ?",
        (cutoff,),
    ).fetchone()


def restore_summaries(conn, cutoff):
    return conn.execute(
        "SELECT COUNT(*), COALESCE(AVG(tab_count), 0), "
        "COALESCE(AVG(duration_ms), 0), COALESCE(MAX(duration_ms), 0) "
        "FROM usage_events WHERE event_kind = 'session_summary' "
        "AND recorded_at >= ?",
        (cutoff,),
    ).fetchone()


def pct(part, total):
    return 100.0 * part / total if total else 0.0


def report(conn, days):
    now = int(time.time())
    cutoff = now - days * DAY
    print(f"=== usage report: last {days} days ===")

    counts, total = histogram(conn, cutoff)
    print(f"\nbrowse events: {total}")
    for bucket in (0, 1, 2):
        count = counts.get(bucket, 0)
        print(f"  {BUCKET_NAMES[bucket]:>22}: {count:>8} ({pct(count, total):5.1f}%)")
    deeper = pct(counts.get(2, 0), total)
    if total > 0:
        verdict = (
            "deeper-than-page-2 is ~0%: keyset pagination stays deprioritized, "
            "first-page latency stays P0."
            if deeper < 1.0
            else "deep pagination is material: revisit the keyset decision."
        )
        print(f"  decision: {verdict}")

    print("\ntop flows by count:")
    for kind, count in top_flows(conn, cutoff):
        print(f"  {kind:>20}: {count:>8}")

    for kind, label in (
        ("session_probe", "hot-switch probe"),
        ("session_restore", "session restore"),
        ("browse_page", "browse cache"),
    ):
        hits, total_events = hit_rate(conn, kind, cutoff)
        if total_events:
            print(
                f"{label} hit rate: {hits}/{total_events} "
                f"({pct(hits, total_events):.1f}%)"
            )

    print("\ntop browsed tables (profile / database / table):")
    for profile, database, table, count in top_tables(conn, cutoff):
        print(f"  {count:>6}  {profile} / {database} / {table}")

    print("\ntop sort columns (indexed: 1 yes / 0 no / -1 unknown):")
    for column, indexed, count in top_sorts(conn, cutoff):
        print(f"  {count:>6}  {column} (indexed={indexed})")

    with_filters, top_columns, top_operators = filter_breakdown(conn, cutoff)
    print(f"\nbrowses with filters: {with_filters}")
    print("top filter columns:")
    for column, count in top_columns:
        print(f"  {count:>6}  {column}")
    print("top filter operators:")
    for operator, count in top_operators:
        print(f"  {count:>6}  {operator}")

    with_sql, total_events, avg_len = sql_stats(conn, cutoff)
    print(f"\nevents with raw SQL text: {with_sql}/{total_events} "
          f"(avg {avg_len:.0f} chars; flag-gated, temporary)")

    restores, avg_tabs, avg_ms, max_ms = restore_summaries(conn, cutoff)
    if restores:
        print(f"\nsession restores: {restores}, avg tabs {avg_tabs:.1f}, "
              f"avg duration {avg_ms:.0f} ms, max {max_ms:.0f} ms")


def main():
    parser = argparse.ArgumentParser(description="MyDBMS privacy-scoped usage report")
    parser.add_argument("--db", default=DEFAULT_DB)
    parser.add_argument("--days", type=int, choices=[7, 30, 90], default=None)
    args = parser.parse_args()
    conn = connect(args.db)
    try:
        windows = (args.days,) if args.days else WINDOWS
        for index, days in enumerate(windows):
            if index:
                print()
            report(conn, days)
    finally:
        conn.close()


if __name__ == "__main__":
    main()
