#!/usr/bin/env python3.11
"""Run the Python version's `init_schema()` and dump the resulting schema.

This is the Python half of the D1 acceptance. It imports the backend package
read-only (no FastAPI app, no startup scan) and runs the exact `init_schema`
coroutine against a fresh connection configured like `database.py:77-80`.

Usage:
    PYTHONPATH=$MT_PARITY_PYTHON/backend DATA_DIR=/tmp/... \\
        python3.11 make_python_baseline.py --db /tmp/py.db --source python-1.1.01
"""

from __future__ import annotations

import argparse
import asyncio
import os
import sys

sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "..", "..", ".."))

import aiosqlite  # noqa: E402

from app.db.migrations import init_schema  # noqa: E402


async def run(db_path: str) -> None:
    conn = await aiosqlite.connect(db_path)
    try:
        await conn.execute("PRAGMA journal_mode=WAL")
        await conn.execute("PRAGMA foreign_keys=ON")
        await conn.execute("PRAGMA busy_timeout=5000")
        conn.row_factory = aiosqlite.Row

        async def get_db():
            return conn

        await init_schema(get_db)
    finally:
        await conn.close()


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--db", required=True, help="database path to create")
    parser.add_argument("--runs", type=int, default=1, help="how many times to run init_schema")
    parser.add_argument(
        "--keep",
        action="store_true",
        help="migrate the existing database instead of recreating it (legacy fixtures)",
    )
    args = parser.parse_args(argv)

    if not args.keep:
        for suffix in ("", "-wal", "-shm"):
            candidate = args.db + suffix
            if os.path.exists(candidate):
                os.remove(candidate)
    for _ in range(args.runs):
        asyncio.run(run(args.db))
    print(f"python init_schema ran {args.runs}x on {args.db}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
