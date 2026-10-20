#!/usr/bin/env python3.11
"""Canonical schema dump, shared by the Python baseline and the golden files.

The dump is the D1 acceptance artefact: it has to be **byte-identical** between
the frozen Python `init_schema()` and `mt_store::migrate`. The Rust side
(`rust/crates/mt-store/examples/dump_schema.rs`) mirrors this format exactly.

Format (all sections are mandatory and sorted deterministically so that the
output never depends on SQLite version or creation order):

    # mt-store schema dump v1
    # source: <label>
    [objects]
    --- <type> <name>
    <sqlite_master.sql verbatim, or <NULL> for auto-indexes>
    [columns]
    --- <table>
    cid=<n> name=<name> type=<decltype> notnull=<0|1> dflt=<text|NULL> pk=<n>
    [indexes]
    --- <table>
    name=<index> unique=<0|1> origin=<c|u|pk> partial=<0|1>
    [foreign_keys]
    --- <table>
    id=<n> seq=<n> table=<t> from=<c> to=<c> on_update=<a> on_delete=<a> match=<m>

Usage:
    python3.11 dump_schema.py <database.db> [--source label]
"""

from __future__ import annotations

import argparse
import sqlite3
import sys

HEADER = "# mt-store schema dump v1"


def table_names(conn: sqlite3.Connection) -> list[str]:
    return [
        name
        for (name,) in conn.execute(
            "SELECT name FROM sqlite_master WHERE type='table' ORDER BY name"
        )
    ]


def dump(conn: sqlite3.Connection, source: str) -> str:
    out: list[str] = [HEADER, f"# source: {source}"]

    out.append("[objects]")
    for kind, name, sql in conn.execute(
        "SELECT type, name, sql FROM sqlite_master ORDER BY type, name"
    ):
        out.append(f"--- {kind} {name}")
        out.append("<NULL>" if sql is None else sql)

    out.append("[columns]")
    for table in table_names(conn):
        out.append(f"--- {table}")
        for cid, col, decl, notnull, dflt, pk in conn.execute(
            f'PRAGMA table_info("{table}")'
        ):
            out.append(
                f"cid={cid} name={col} type={decl} notnull={notnull} "
                f"dflt={'<NULL>' if dflt is None else dflt} pk={pk}"
            )

    out.append("[indexes]")
    for table in table_names(conn):
        out.append(f"--- {table}")
        rows = sorted(
            (name, unique, origin, partial)
            for (_, name, unique, origin, partial) in conn.execute(
                f'PRAGMA index_list("{table}")'
            )
        )
        for name, unique, origin, partial in rows:
            out.append(
                f"name={name} unique={unique} origin={origin} partial={partial}"
            )

    out.append("[foreign_keys]")
    for table in table_names(conn):
        out.append(f"--- {table}")
        rows = sorted(
            conn.execute(f'PRAGMA foreign_key_list("{table}")').fetchall(),
            key=lambda row: row[0],
        )
        for ident, seq, ref, frm, to, on_update, on_delete, match in rows:
            out.append(
                f"id={ident} seq={seq} table={ref} from={frm} to={to} "
                f"on_update={on_update} on_delete={on_delete} match={match}"
            )

    return "\n".join(out) + "\n"


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("database")
    parser.add_argument("--source", default="?")
    args = parser.parse_args(argv)

    conn = sqlite3.connect(args.database)
    try:
        sys.stdout.write(dump(conn, args.source))
    finally:
        conn.close()
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
