#!/usr/bin/env python3.11
"""Build the legacy ("historical version") databases used by the D1 acceptance.

The fixtures are generated from the **real** historical schema, read straight
out of git with `ast` so no hand transcription happens:

| fixture | source commit | what is old about it |
|---|---|---|
| `legacy_2_4_0` | `598affc` (v2.4.0) | 27-column `movies`, no `user_data`, no `scraper_plugins`, no `content_role` |
| `legacy_3_0` | `019fa24` (v3.0) | 33-column `movies`, `user_data` exists, no `tagline`/`status`/`content_rating` |
| `legacy_3_0_1` | `29db56f` (v3.0.1) | 37-column `movies`, no `pending_review`/`review_candidates`/`genre`/`keywords`/`studios` |
| `legacy_pre_plugin_deleted` | `9bc63b0` | current `movies`, `scraper_plugins` without `deleted` |

Each fixture gets a few rows so the migration is exercised on non-empty tables,
and `tags.created_at` is left without values so the DIFF-free backfill in
`init_schema` has something to do.

Usage:
    python3.11 make_legacy_db.py --out-dir ../../tests/fixtures/legacy
"""

from __future__ import annotations

import argparse
import ast
import pathlib
import sqlite3
import subprocess
import sys

PRAGMAS = ["PRAGMA journal_mode=WAL", "PRAGMA foreign_keys=ON", "PRAGMA busy_timeout=5000"]

# commit -> path of the module that carried `executescript` at that commit
SOURCES = {
    "legacy_2_4_0": ("598affc", "backend/app/database.py"),
    "legacy_3_0": ("019fa24", "backend/app/database.py"),
    "legacy_3_0_1": ("29db56f", "backend/app/database.py"),
    "legacy_pre_plugin_deleted": ("9bc63b0", "backend/app/db/migrations.py"),
}

DESCRIPTIONS = {
    "legacy_2_4_0": "v2.4.0 schema: no user_data, no scraper_plugins, 27 movies columns",
    "legacy_3_0": "v3.0 schema: 33 movies columns, user_data present",
    "legacy_3_0_1": "v3.0.1 schema: 37 movies columns, no pending_review/genre/...",
    "legacy_pre_plugin_deleted": "1.1.x schema without scraper_plugins.deleted",
}

SEED = """
INSERT INTO movies (path, code, title, folder_levels) VALUES
    ('/media/library/Show/Show.S01E01.mkv', 'SHOW-1', 'Show E01', '/media/library/Show'),
    ('/media/library/Movie/Movie.2020.mkv', 'MOV-2020', 'Movie', '/media/library/Movie');
INSERT INTO tags (movie_id, tag) VALUES (1, 'favorite'), (1, 'watched');
INSERT INTO scraper_cache (source, query, data) VALUES ('tmdb', 'Show', '{}');
INSERT INTO javdb_cache (code, data) VALUES ('SHOW-1', '{}');
INSERT INTO categories (name, movie_ids) VALUES ('Favourites', '[1]');
INSERT INTO library_passwords (media_root, password_hash) VALUES ('/media/library', 'pbkdf2:00:11');
INSERT INTO config (key, value) VALUES ('k', 'v');
INSERT INTO library_settings (media_root, scraper) VALUES ('/media/library', 'auto');
"""

SEED_AFTER_V3_0 = """
INSERT INTO user_data (user_id, item_id, playback_position_ticks, played) VALUES ('web', '1', 120, 0);
"""


def repo_root(start: pathlib.Path) -> pathlib.Path:
    for candidate in (start, *start.parents):
        if (candidate / ".git").exists():
            return candidate
    raise SystemExit(f"cannot find the git root above {start}")


def executescript_of(root: pathlib.Path, commit: str, path: str) -> str:
    result = subprocess.run(
        ["git", "show", f"{commit}:{path}"],
        cwd=root,
        capture_output=True,
        text=True,
        check=False,
    )
    if result.returncode != 0:
        raise SystemExit(f"git show {commit}:{path} failed: {result.stderr.strip()}")
    tree = ast.parse(result.stdout)
    scripts = [
        ast.literal_eval(node.args[0])
        for node in ast.walk(tree)
        if isinstance(node, ast.Call)
        and getattr(node.func, "attr", "") == "executescript"
        and node.args
        and isinstance(node.args[0], ast.Constant)
    ]
    if len(scripts) != 1:
        raise SystemExit(f"{commit}:{path} has {len(scripts)} executescript literals, expected 1")
    return scripts[0]


def build(root: pathlib.Path, target: pathlib.Path, fixture: str) -> None:
    commit, path = SOURCES[fixture]
    script = executescript_of(root, commit, path)
    for suffix in ("", "-wal", "-shm"):
        candidate = pathlib.Path(str(target) + suffix)
        if candidate.exists():
            candidate.unlink()
    conn = sqlite3.connect(target)
    try:
        for pragma in PRAGMAS:
            conn.execute(pragma)
        conn.executescript(script)
        conn.executescript(SEED)
        has_user_data = conn.execute(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='user_data'"
        ).fetchone()[0]
        if has_user_data:
            conn.executescript(SEED_AFTER_V3_0)
        conn.commit()
    finally:
        conn.close()


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out-dir", required=True)
    args = parser.parse_args(argv)

    root = repo_root(pathlib.Path(__file__).resolve())
    out_dir = pathlib.Path(args.out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)
    for fixture in SOURCES:
        target = out_dir / f"{fixture}.db"
        build(root, target, fixture)
        print(f"built {target}  [{SOURCES[fixture][0]}]  {DESCRIPTIONS[fixture]}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
