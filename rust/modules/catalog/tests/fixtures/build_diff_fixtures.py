#!/usr/bin/env python3.11
"""Builds the two fixture databases the DIFF tests need.

Both start from `fixtures/golden/catalog_queries/catalog_queries.db` — the B6 golden
database, which is the authoritative shape — and change only the rows the specific
DIFF needs. Keeping the generator here (next to the fixtures it produces) means a
reviewer can see exactly what was changed instead of diffing two binary files.

Usage (from `rust/modules/catalog/tests/fixtures/`):

    python3.11 build_diff_fixtures.py

Outputs (both derived from `fixtures/golden/catalog_queries/catalog_queries.db`, which is
*not* copied here — the tests read it in place):
    diff_019.db — `catalog_queries.db` with `pending_review=1` set on the two special
                  rows (id 12 `Show/sp`, id 14 `library2/Show/sp`) in addition to the
                  main row id 2. Python's `/api/review-queue` would return all three
                  (and `total=3`); DIFF-019 drops the specials, so the expected answer
                  is `total=1` and a single row.
    diff_021.db — `catalog_queries.db` with a third library (`/media/library3`) whose
                  folder is also named `Show`, holding one main film. It exists so the
                  per-library split can be checked with three roots rather than two,
                  which is what makes "one wrapper per library" distinguishable from
                  "two halves of a merge". That library also has a password stored in
                  the old unsalted sha256 format (`libpass123`), one film stored twice
                  (folder `Dune`) and a season without episodes 3 and 4 (folder `Gap`).
"""

from __future__ import annotations

import hashlib
import shutil
import sqlite3
from pathlib import Path

HERE = Path(__file__).resolve().parent
# The B6 golden database is the only copy kept in the repository; these two fixtures
# are deltas on top of it, so a golden regeneration is a `git diff` away from telling
# us they went stale (`tests/reads.rs` asserts the row counts).
SOURCE = HERE.parents[4] / "fixtures" / "golden" / "catalog_queries" / "catalog_queries.db"


def finalise(connection: sqlite3.Connection) -> None:
    """Folds the WAL back into the database file and closes it.

    The source golden database is in WAL mode, so a copy carries the WAL header and
    would leave `-shm`/`-wal` sidecars next to the fixture every time it is opened.
    Switching the fixture to rollback-journal mode makes it a single self-contained
    file, which is what a checked-in fixture should be.
    """
    connection.execute("PRAGMA wal_checkpoint(TRUNCATE)")
    connection.execute("PRAGMA journal_mode=DELETE")
    connection.commit()
    connection.close()


def build_diff_019() -> None:
    target = HERE / "diff_019.db"
    shutil.copy2(SOURCE, target)
    connection = sqlite3.connect(target)
    connection.execute("UPDATE movies SET pending_review=1 WHERE id IN (2, 12, 14)")
    connection.commit()
    rows = connection.execute(
        "SELECT id, folder_levels, COALESCE(content_role,'main'), pending_review "
        "FROM movies WHERE pending_review=1 ORDER BY id"
    ).fetchall()
    finalise(connection)
    print(f"diff_019.db: {len(rows)} pending rows -> {rows}")


def build_diff_021() -> None:
    target = HERE / "diff_021.db"
    shutil.copy2(SOURCE, target)
    connection = sqlite3.connect(target)
    # The same `Show` folder name as the other two libraries, with one main film, so a
    # merge would report four nodes' worth of counts on one node.
    connection.execute(
        """
        INSERT INTO movies (
            id, path, code, title, clean_title, display_title, folder_levels, media_root,
            content_role, duration, created_at, updated_at
        ) VALUES (
            101, '/media/library3/Show/s03e01.mkv', 'SHOW3-S03E01', 'Show Three',
            'Show Three', 'Show Three - EP01', 'Show', '/media/library3', 'main', 1440,
            '2025-03-01 00:00:00', '2025-03-01 00:00:00'
        )
        """
    )
    connection.execute(
        """
        INSERT INTO movies (
            id, path, code, title, clean_title, display_title, folder_levels, media_root,
            content_role, special_parent_levels, duration, created_at, updated_at
        ) VALUES (
            102, '/media/library3/Show/sp/extra.mkv', 'SHOW3-EXTRA', 'Extra', 'Extra',
            'Extra', 'Show/sp', '/media/library3', 'special', 'Show', 30,
            '2025-03-01 00:00:00', '2025-03-01 00:00:00'
        )
        """
    )
    connection.executemany(
        """
        INSERT INTO movies (
            id, path, code, title, clean_title, display_title, folder_levels, media_root,
            content_role, tmdb_id, tmdb_type, tmdb_season, tmdb_episode, created_at, updated_at
        ) VALUES (
            ?, ?, ?, ?, ?, ?, ?, '/media/library3', 'main', ?, ?, ?, ?,
            '2025-03-01 00:00:00', '2025-03-01 00:00:00'
        )
        """,
        [
            (103, "/media/library3/Dune/1080p.mkv", "DUNE", *["Dune"] * 4, 438631, "movie", None, None),
            (104, "/media/library3/Dune/2160p.mkv", "DUNE", *["Dune"] * 4, 438631, "movie", None, None),
            *(
                (110 + episode, f"/media/library3/Gap/e{episode}.mkv", f"GAP-{episode}",
                 *["Gap"] * 4, 7, "tv", 1, episode)
                for episode in (1, 2, 5)
            ),
        ],
    )
    connection.execute(
        "INSERT INTO library_passwords (media_root, password_hash) VALUES (?, ?)",
        ("/media/library3", hashlib.sha256(b"libpass123").hexdigest()),
    )
    connection.commit()
    per_root = connection.execute(
        "SELECT media_root, COUNT(*) FROM movies WHERE folder_levels LIKE 'Show%' "
        "GROUP BY media_root ORDER BY media_root"
    ).fetchall()
    finalise(connection)
    print(f"diff_021.db: Show rows per library -> {per_root}")


if __name__ == "__main__":
    assert SOURCE.is_file(), f"missing source database: {SOURCE}"
    build_diff_019()
    build_diff_021()
