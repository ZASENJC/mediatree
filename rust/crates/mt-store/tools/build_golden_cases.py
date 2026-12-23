#!/usr/bin/env python3.11
"""Renders the B6 golden datasets into one normalization-friendly transcript.

`fixtures/golden/catalog_queries/*.json` store the *预期* responses, one file per
dataset, pretty-printed and key-sorted. A Rust test comparing against them would
have to re-implement the golden generator's normalisation (relative timestamps,
`random` seeding) to be fair. This script does that once, on the Python side,
and writes:

  * `expected.json` — every dataset, with the two non-deterministic parts already
    resolved: timestamps inside the relative window are kept as the original
    `<now>`-style tokens (they never appear in the datasets this suite compares,
    which all use fixed `created_at` values), and `random_cover` is taken from
    the golden as-is.
  * `cases.json` — the *call* each dataset corresponds to, so the Rust side has a
    single source of truth for "which Rust function reproduces dataset X".

Only datasets whose inputs are fully defined by the fixture database are listed.
The two matrices that rewrite the database (`recent_watched_matrix`,
`save_progress_matrix`) are excluded: they need a mutable copy and a `datetime('now')`
baseline, and `save_progress` is a write path owned by E2, not D2.

Usage:
    python3.11 rust/crates/mt-store/tools/build_golden_cases.py \
        --golden fixtures/golden/catalog_queries \
        --db fixtures/golden/catalog_queries/catalog_queries.db \
        --out rust/crates/mt-store/tests/fixtures/catalog
"""

from __future__ import annotations

import argparse
import hashlib
import json
import sqlite3
from pathlib import Path

# Datasets this card's queries can reproduce, and the call that produces them.
# `kind` is what the Rust harness dispatches on; `args` are the call arguments.
CASES: list[dict] = [
    # ── get_movies: sorting and paging ────────────────────────────────────
    {"name": "movies_default", "kind": "movies", "args": {"limit": 100}},
    {"name": "movies_first_page", "kind": "movies", "args": {"limit": 3, "offset": 0}},
    {"name": "movies_second_page", "kind": "movies", "args": {"limit": 3, "offset": 3}},
    {"name": "movies_offset_past_end", "kind": "movies", "args": {"limit": 3, "offset": 999}},
    {"name": "movies_limit_zero", "kind": "movies", "args": {"limit": 0}},
    {"name": "movies_negative_limit", "kind": "movies", "args": {"limit": -1}},
    {"name": "movies_negative_offset", "kind": "movies", "args": {"limit": 5, "offset": -3}},
    {"name": "movies_created_asc", "kind": "movies", "args": {"sort": "created_asc", "limit": 100}},
    {"name": "movies_release_date_desc", "kind": "movies", "args": {"sort": "release_date_desc", "limit": 100}},
    {"name": "movies_release_date_asc", "kind": "movies", "args": {"sort": "release_date_asc", "limit": 100}},
    {"name": "movies_name", "kind": "movies", "args": {"sort": "name", "limit": 100}},
    {"name": "movies_unknown_sort", "kind": "movies", "args": {"sort": "not_a_sort", "limit": 100}},
    {"name": "movies_sort_empty", "kind": "movies", "args": {"sort": "", "limit": 100}},
    # ── get_movies: filters ───────────────────────────────────────────────
    {"name": "movies_folder_exact", "kind": "movies", "args": {"folder": "Show", "limit": 100}},
    {"name": "movies_folder_descendant", "kind": "movies", "args": {"folder": "Show/S01", "limit": 100}},
    {"name": "movies_folder_no_match", "kind": "movies", "args": {"folder": "Nope", "limit": 100}},
    {"name": "movies_folder_likeness", "kind": "movies", "args": {"folder": "Likeness", "limit": 100}},
    {"name": "movies_folder_likeness_underscore", "kind": "movies", "args": {"folder": "Likeness_Extra", "limit": 100}},
    {"name": "movies_folder_like_percent", "kind": "movies", "args": {"folder": "100%", "limit": 100}},
    {"name": "movies_folder_root_empty", "kind": "movies", "args": {"folder": "", "limit": 100}},
    {"name": "movies_tag_favorite", "kind": "movies", "args": {"tag": "favorite", "limit": 100}},
    {"name": "movies_tag_watched", "kind": "movies", "args": {"tag": "watched", "limit": 100}},
    {"name": "movies_tag_missing", "kind": "movies", "args": {"tag": "no-such-tag", "limit": 100}},
    {"name": "movies_code_like", "kind": "movies", "args": {"code": "ALPHA", "limit": 100}},
    {"name": "movies_code_percent", "kind": "movies", "args": {"code": "%", "limit": 100}},
    {"name": "movies_code_underscore", "kind": "movies", "args": {"code": "_", "limit": 100}},
    {"name": "movies_code_backslash", "kind": "movies", "args": {"code": "\\", "limit": 100}},
    {"name": "movies_actress_like", "kind": "movies", "args": {"actress": "Actress A", "limit": 100}},
    {"name": "movies_actress_underscore", "kind": "movies", "args": {"actress": "Name_With", "limit": 100}},
    {"name": "movies_staff_like", "kind": "movies", "args": {"staff": "Cast A", "limit": 100}},
    {"name": "movies_staff_backslash", "kind": "movies", "args": {"staff": "\\", "limit": 100}},
    {"name": "movies_media_root_other", "kind": "movies", "args": {"media_root": "/media/library2", "limit": 100}},
    {"name": "movies_category_with_ids", "kind": "movies", "args": {"category_id": 1, "limit": 100}},
    {"name": "movies_category_empty_ids", "kind": "movies", "args": {"category_id": 2, "limit": 100}},
    {"name": "movies_category_missing", "kind": "movies", "args": {"category_id": 9999, "limit": 100}},
    {
        "name": "movies_multi_filter",
        "kind": "movies",
        "args": {
            "folder": "Show",
            "tag": "watched",
            "media_root": "/media/library",
            "sort": "name",
            "limit": 50,
        },
    },
    # ── search_movies ─────────────────────────────────────────────────────
    {"name": "search_default", "kind": "search", "args": {"q": "Show"}},
    {"name": "search_staff", "kind": "search", "args": {"q": "Cast A", "field": "staff"}},
    {"name": "search_no_match", "kind": "search", "args": {"q": "zzzz-not-found"}},
    {"name": "search_percent", "kind": "search", "args": {"q": "%"}},
    {"name": "search_underscore", "kind": "search", "args": {"q": "_"}},
    {"name": "search_backslash", "kind": "search", "args": {"q": "\\"}},
    {"name": "search_media_root", "kind": "search", "args": {"q": "Show", "media_root": "/media/library2"}},
    {"name": "search_paging", "kind": "search", "args": {"q": "Show", "limit": 2, "offset": 1}},
    {"name": "search_empty_q", "kind": "search", "args": {"q": ""}},
    {"name": "search_field_ignored", "kind": "search", "args": {"q": "Show", "field": "unknown"}},
    # ── folder tree ───────────────────────────────────────────────────────
    {"name": "folder_tree_all", "kind": "tree", "args": {}},
    {"name": "folder_tree_root", "kind": "tree", "args": {"media_root": "/media/library"}},
    {"name": "folder_tree_other", "kind": "tree", "args": {"media_root": "/media/library2"}},
    {"name": "folder_tree_missing_root", "kind": "tree", "args": {"media_root": "/media/none"}},
    # ── specials ──────────────────────────────────────────────────────────
    {"name": "specials_show_visible", "kind": "specials", "args": {"folder": "Show", "media_root": "/media/library"}},
    {
        "name": "specials_show_include",
        "kind": "specials",
        "args": {"folder": "Show", "media_root": "/media/library", "include_movies": True},
    },
    {"name": "specials_likeness_hidden", "kind": "specials", "args": {"folder": "Likeness", "media_root": "/media/library"}},
    {"name": "specials_s01", "kind": "specials", "args": {"folder": "Show/S01", "media_root": "/media/library"}},
    {"name": "specials_no_such_folder", "kind": "specials", "args": {"folder": "Nope", "media_root": "/media/library"}},
    {"name": "specials_other_root", "kind": "specials", "args": {"folder": "Show", "media_root": "/media/library2"}},
    {
        "name": "specials_prefix_escape",
        "kind": "specials",
        "args": {"folder": "Likeness", "media_root": "/media/library", "include_movies": True},
    },
    # ── detail / progress ─────────────────────────────────────────────────
    {"name": "detail_alpha", "kind": "detail", "args": {"path": "/media/library/Alpha/alpha.mkv"}},
    {"name": "detail_special", "kind": "detail", "args": {"path": "/media/library/Show/S01/Extras/making-of.mkv"}},
    {"name": "detail_missing", "kind": "detail", "args": {"id": 999999}},
    {"name": "progress_alpha", "kind": "progress", "args": {"path": "/media/library/Alpha/alpha.mkv"}},
    {"name": "progress_beta", "kind": "progress", "args": {"path": "/media/library/Beta/beta.mkv"}},
    {"name": "progress_special", "kind": "progress", "args": {"path": "/media/library/Show/S01/Extras/making-of.mkv"}},
    {"name": "progress_missing", "kind": "progress", "args": {"id": 999999}},
    # ── categories / libraries / review ───────────────────────────────────
    {"name": "categories", "kind": "categories", "args": {}},
    {"name": "media_roots", "kind": "media_roots", "args": {}},
    {"name": "library_passwords", "kind": "library_passwords", "args": {}},
    {"name": "library_settings_all", "kind": "library_settings_all", "args": {}},
    {"name": "library_settings_media_root", "kind": "library_settings", "args": {"media_root": "/media/library"}},
    {"name": "library_settings_other", "kind": "library_settings", "args": {"media_root": "/media/library2"}},
    {"name": "library_settings_missing", "kind": "library_settings", "args": {"media_root": "/media/none"}},
    {"name": "library_settings_empty", "kind": "library_settings", "args": {"media_root": ""}},
    {"name": "has_any_library_setting", "kind": "has_any_library_setting", "args": {}},
    {"name": "review_queue", "kind": "review_queue", "args": {}},
    # ── recent-watched (14-day window depends on the fixture's fixed dates) ─
    {"name": "recent_default", "kind": "recent", "args": {}},
    {"name": "recent_other_root", "kind": "recent", "args": {"media_root": "/media/library2"}},
    {"name": "recent_limit_1", "kind": "recent", "args": {"limit": 1}},
    {"name": "recent_offset_1", "kind": "recent", "args": {"offset": 1}},
    {"name": "recent_limit_zero", "kind": "recent", "args": {"limit": 0}},
    # ── pure functions and constants ──────────────────────────────────────
    {"name": "expr_display_media_count", "kind": "expr_display_media_count", "args": {}},
    {"name": "expr_main_content_where", "kind": "expr_main_content_where", "args": {}},
    {"name": "like_escape", "kind": "like_escape", "args": {}},
    {"name": "file_title_from_path", "kind": "file_title_from_path", "args": {}},
    {"name": "episode_label", "kind": "episode_label", "args": {}},
    {"name": "decode_json_list", "kind": "decode_json_list", "args": {}},
]


def _path_to_id(db: Path) -> dict[str, int]:
    """Reads `path -> id` from a **temporary copy** of the fixture database.

    Opening a WAL database read-only still creates `-shm`/`-wal` side files next
    to it, and `fixtures/golden/` is B lane-owned: this script must not leave
    anything there. The copy is deleted with its temporary directory.
    """
    import shutil
    import tempfile

    with tempfile.TemporaryDirectory() as workdir:
        copy = Path(workdir) / "catalog_queries.db"
        shutil.copy2(db, copy)
        conn = sqlite3.connect(str(copy))
        try:
            return {path: movie_id for path, movie_id in conn.execute("SELECT path, id FROM movies")}
        finally:
            conn.close()


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--golden", default="fixtures/golden/catalog_queries")
    parser.add_argument("--db", default="fixtures/golden/catalog_queries/catalog_queries.db")
    parser.add_argument("--out", default="rust/crates/mt-store/tests/fixtures/catalog")
    args = parser.parse_args()

    golden = Path(args.golden)
    db = Path(args.db)
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)

    path_to_id = _path_to_id(db)
    expected: dict[str, object] = {}
    cases: list[dict] = []
    missing: list[str] = []
    for case in CASES:
        name = case["name"]
        source = golden / f"{name}.json"
        if not source.exists():
            missing.append(name)
            continue
        payload = json.loads(source.read_text(encoding="utf-8"))
        # `null` is a real expectation for `detail_missing` and for
        # `library_settings_{empty,missing}`; a dataset that is absent entirely is
        # the only real failure.
        expected[name] = payload
        resolved = dict(case)
        resolved["args"] = dict(case["args"])
        # `detail`/`progress` cases may name a movie by path so the fixture ids
        # do not have to be hard-coded twice.
        if "path" in resolved["args"]:
            resolved["args"]["id"] = path_to_id[resolved["args"].pop("path")]
        cases.append(resolved)

    if missing:
        print(f"missing golden datasets: {sorted(set(missing))}")
        return 1

    (out / "cases.json").write_text(
        json.dumps({"cases": cases}, ensure_ascii=False, sort_keys=True, indent=2) + "\n",
        encoding="utf-8",
    )
    (out / "expected.json").write_text(
        json.dumps(expected, ensure_ascii=False, sort_keys=True, indent=2) + "\n",
        encoding="utf-8",
    )

    aggregate = hashlib.sha256()
    aggregate.update((out / "cases.json").read_bytes())
    aggregate.update((out / "expected.json").read_bytes())
    print(f"wrote {len(cases)} cases and {len(expected)} expected datasets to {out}")
    print(f"aggregate_sha256={aggregate.hexdigest()}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
