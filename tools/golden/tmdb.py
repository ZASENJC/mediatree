#!/usr/bin/env python3.11
"""Golden generator for task card B4 (TMDB data source).

Runs the **frozen** Python implementation of

  * ``backend/app/tmdb.py``                          (1167 lines)
  * ``backend/app/scrapers/tmdb_scraper.py``         (395 lines)
  * ``backend/app/scrapers/tmdb_collection_scraper.py``
  * ``backend/app/scrapers/auto_scraper.py``
  * ``backend/app/scrapers/base.py`` / ``utils.py``  (the legacy-dict bridge)
  * ``backend/app/scrapers/registry.py``             (fallback chains)

against the **A7 upstream recordings** (``fixtures/upstream/``) and writes a
deterministic JSON document per section plus a ``MANIFEST.json``.

Usage
-----
    MT_NET_OFFLINE=1 MT_PARITY_PYTHON=../mediatree-python TZ=UTC python3.11 -I tools/golden/tmdb.py \
        --out fixtures/golden/tmdb/

Design rules (see ``docs/rust-refactor/08-verification.md`` §3 and red line 13
in ``06-collaboration.md``):

* **no real network**. ``MT_NET_OFFLINE=1`` is asserted, ``guard_offline()``
  patches ``socket`` and ``install_on_httpx()`` routes every ``httpx.Client``
  / ``httpx.AsyncClient`` through the A7 replay tape. An unrecorded URL raises
  ``OfflineMissError`` instead of falling back to the network; every such miss
  is recorded in the output under ``replay.misses_total`` so the hit rate is
  visible instead of being hidden.
* **no local timezone**. ``TZ=UTC`` is asserted; the only clock the code reads
  is ``datetime('now')`` inside SQLite, which is compared only through
  ``updated_at``.
* **no dependence on mtimes**: the golden DB is created inside a fresh
  ``tempfile.mkdtemp()``; the only media path that reaches the output is the
  synthetic ``/media/golden/...`` tree built by this script.
* every write goes through ``try/finally await close_db_pool()`` so a failing
  section cannot leak the aiosqlite connection (and the temp dir is removed).
* output files use ``json.dumps(..., sort_keys=True)`` + UTF-8 + ``\\n``, so two
  runs produce byte-identical files.

What is *not* covered by the replay (reported honestly, never fabricated)
-------------------------------------------------------------------------
``fixtures/upstream/tape.jsonl`` records 30 TMDB responses against a fixed set
of ids (movie/603, tv/1399, collection/2344, person/6384, season 1 of 1399).
The A4 fixture tree derives different search queries (folder names) and
different season numbers, so *title search* and *season 2+* have **no**
recordings. Those sections therefore record the deterministic empty/None
result that the frozen code produces, plus the exact miss keys.
"""

from __future__ import annotations

import argparse
import asyncio
import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

BASELINE_COMMIT = "7975fff6be395f3505728a189ac67b1c86ff1b74"
sys.path.insert(0, str(Path(__file__).resolve().parent))
import python_source  # noqa: E402

REPO_ROOT = Path(__file__).resolve().parents[2]
PYTHON_SOURCE = python_source.root()
BACKEND_DIR = PYTHON_SOURCE / "backend"
GOLDEN_DIR = REPO_ROOT / "fixtures" / "golden" / "tmdb"

SCHEMA_VERSION = "mediatree.golden.tmdb/1"

#: Source files whose sha256 goes into MANIFEST.json. A python-drift change to
#: any of them invalidates every golden file in this directory.
SOURCE_FILES = [
    "backend/app/tmdb.py",
    "backend/app/scrapers/tmdb_scraper.py",
    "backend/app/scrapers/tmdb_collection_scraper.py",
    "backend/app/scrapers/auto_scraper.py",
    "backend/app/scrapers/base.py",
    "backend/app/scrapers/utils.py",
    "backend/app/scrapers/registry.py",
    "backend/app/title_match.py",
    "backend/app/scraper_cache_policy.py",
    "backend/app/database.py",
    "backend/app/db/migrations.py",
    "backend/app/config.py",
]

#: The 10 TMDB passthrough capabilities of 03-contracts §8 ``extras`` plus the
#: three detail-level fetch helpers that feed ``apply-fields``.
PASSTHROUGH_CASES = [
    # (kind, args, call description, upstream URL shape)
    ("images", {"tmdb_id": 603, "media_type": "movie"}, "movie images"),
    ("images", {"tmdb_id": 1399, "media_type": "tv"}, "tv images"),
    ("videos", {"tmdb_id": 603, "media_type": "movie"}, "movie videos"),
    ("videos", {"tmdb_id": 1399, "media_type": "tv"}, "tv videos"),
    ("person", {"person_id": 6384}, "person detail"),
    ("person-credits", {"person_id": 6384}, "person combined credits"),
    ("person-images", {"person_id": 6384}, "person profile images"),
    ("reviews", {"tmdb_id": 603, "media_type": "movie", "page": 1}, "movie reviews"),
    ("reviews", {"tmdb_id": 1399, "media_type": "tv", "page": 1}, "tv reviews"),
    ("keywords", {"tmdb_id": 603, "media_type": "movie"}, "movie keywords"),
    ("keywords", {"tmdb_id": 1399, "media_type": "tv"}, "tv keywords"),
    ("release-dates", {"tmdb_id": 603}, "movie release dates"),
    ("season-images", {"series_id": 1399, "season_num": 1}, "season 1 posters"),
    ("episode-images", {"series_id": 1399, "season_num": 1, "ep_num": 1}, "episode 1 stills"),
]

#: Camera-ready folder rows used by the season-merge / apply-fields sections.
#: Paths are synthetic (``/media/golden/...``) so nothing depends on the
#: fixture mtimes; only ``Path(...).stem`` is read.
#:
#: The shape mirrors the production log line
#: ``TMDB: season-merge matched 12 episodes in 'ShowName/S02' → S1 (offset 12)``:
#: the local folder ``Show/Season 2`` restarts its numbering at 01 while TMDB
#: only has a single season, so episode *n* has to be matched as *n + offset*.
MERGE_TREE = [
    # path, folder_levels, media_root, tmdb_id, tmdb_type, tmdb_season, tmdb_episode
    ("/media/golden/Show/Season 1/Show.S01E01.mkv", "Show/Season 1", "/media/golden", 1399, "tv", 1, 1),
    ("/media/golden/Show/Season 1/Show.S01E02.mkv", "Show/Season 1", "/media/golden", 1399, "tv", 1, 2),
    ("/media/golden/Show/Season 1/Show.S01E03.mkv", "Show/Season 1", "/media/golden", 1399, "tv", 1, 3),
    ("/media/golden/Show/Season 2/Show.S02E01.mkv", "Show/Season 2", "/media/golden", None, None, None, None),
    ("/media/golden/Show/Season 2/Show.S02E02.mkv", "Show/Season 2", "/media/golden", None, None, None, None),
    ("/media/golden/Show/Season 2/Show.S02E03.mkv", "Show/Season 2", "/media/golden", None, None, None, None),
    ("/media/golden/Show/sp/Show.OVA01.mkv", "Show/sp", "/media/golden", None, None, None, None),
]

#: Episode-number extraction matrix for the two duplicated regexes in
#: ``tmdb.py`` (``match_episodes_in_folder:575`` and ``_try_season_merge_auto:750``).
EPISODE_PATTERN_CASES = [
    "[VCB-Studio] Show [01][Ma10p_1080p][x265_flac].mkv",
    "Show EP01.mkv",
    "Show e01.mkv",
    "Show - 01.mkv",
    "Show_01.mkv",
    "Show.01.mkv",
    "Show 第01集.mkv",
    "01.mkv",
    "#01.mkv",
    "＃01.mkv",
    "No.01.mkv",
    "no01.mkv",
    "Show.S01E05.mkv",
    "Show 1x05.mkv",
    "Show 第5话.mkv",
    "[ANi] Sousou no Frieren - 01 [1080P][Baha][WEB-DL][AAC AVC][CHT].mkv",
    "葬送的芙莉莲 S01E02.mkv",
    "Movie [tmdbid=603].mkv",
    "ABP123.mp4",
    "Show.Name.1080p.mkv",
    "Show [01][02].mkv",
    "Show [1][2][3][4].mkv",
    "Show ＃０１.mkv",
    "Show",
]


# ── import the frozen implementation ────────────────────────────────────────


def _load_environment() -> None:
    if os.environ.get("MT_NET_OFFLINE") != "1":
        raise SystemExit("MT_NET_OFFLINE=1 is required (red line 13: no real network)")
    if os.environ.get("TZ") != "UTC":
        raise SystemExit("TZ must be UTC; run with `TZ=UTC python3.11 -I`")
    # A throw-away DATA_DIR keeps the scraper cache / stills / logs out of the
    # repository and makes every run start from an empty ``scraper_cache``.
    os.environ.setdefault("DATA_DIR", tempfile.mkdtemp(prefix="mt-golden-tmdb-"))
    # The replay tape stores the credential as REDACTED, so any non-empty token
    # makes ``_has_tmdb_auth()`` true without leaking anything.
    os.environ.setdefault("TMDB_ACCESS_TOKEN", "golden-offline-token")
    os.environ.pop("TMDB_API_KEY", None)
    if str(BACKEND_DIR) not in sys.path:
        sys.path.insert(0, str(BACKEND_DIR))
    if str(REPO_ROOT / "tools" / "golden") not in sys.path:
        sys.path.insert(0, str(REPO_ROOT / "tools" / "golden"))


# ── helpers ─────────────────────────────────────────────────────────────────


def _sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def _sha256_file(path: Path) -> str:
    return _sha256_bytes(path.read_bytes())


def _write_json(path: Path, payload) -> str:
    """Write canonical JSON and return the sha256 of the written bytes."""
    text = json.dumps(payload, ensure_ascii=False, indent=1, sort_keys=True)
    data = (text + "\n").encode("utf-8")
    path.parent.mkdir(parents=True, exist_ok=True)
    with open(path, "wb") as handle:
        handle.write(data)
    return _sha256_bytes(data)


def _truncate(value, *, head: int = 0, limit: int = 0):
    """Deterministic preview of a long string (``head`` chars + sha256)."""
    if not isinstance(value, str):
        return value
    if limit and len(value) <= limit:
        return value
    return {
        "head": value[:head] if head else "",
        "length": len(value),
        "sha256": _sha256_bytes(value.encode("utf-8")),
    }


# ── section: transport / cache policy (no HTTP involved) ────────────────────


def build_transport_section(tmdb: dict) -> dict:
    """Header building, auth detection, cache keys, TTL and concurrency."""
    from app.config import settings

    header_cases = []
    original_token = settings.tmdb_access_token
    original_key = settings.tmdb_api_key
    try:
        for token, api_key in [("", ""), ("tok", ""), ("", "key"), ("tok", "key")]:
            settings.tmdb_access_token = token
            settings.tmdb_api_key = api_key
            header_cases.append(
                {
                    "tmdb_access_token_set": bool(token),
                    "tmdb_api_key_set": bool(api_key),
                    "headers": tmdb["_get_tmdb_headers"](),
                    "has_auth": tmdb["_has_tmdb_auth"](),
                }
            )
    finally:
        settings.tmdb_access_token = original_token
        settings.tmdb_api_key = original_key

    return {
        "schema": SCHEMA_VERSION,
        "base_urls": {"TMDB_BASE": tmdb["TMDB_BASE"], "IMAGE_BASE": tmdb["IMAGE_BASE"]},
        "image_sizes": {
            "poster": "w500",
            "backdrop": "w1280",
            "still": "w300",
            "profile_or_season_poster_or_logo": "w500",
            "person_credit_poster": "w300",
            "cast_profile": "w185",
        },
        "append_to_response": {
            "detail": "credits,external_ids,keywords,release_dates,content_ratings",
            "episode": "credits",
            "person": "external_ids",
        },
        "auth_headers": header_cases,
        "cache": {
            "source_key": "tmdb",
            "ttl_hours": settings.tmdb_cache_hours,
            "ttl_is_internal_policy": True,
            "cache_keys": {
                "search_movie": "tmdb_search:movie:{query}",
                "search_tv": "tmdb_search:tv:{query}",
                "search_multi": "tmdb_search:multi:{query}",
                "search_collection": "tmdb_search:collection:{query}",
                "detail": "tmdb_id:v3:{media_type}:{source_id}",
                "imdb": "tmdb_imdb:{imdb_id}",
                "collection": "tmdb_collection:v1:{source_id}",
                "season": "season:{series_id}:{season_number}",
                "episode": "episode:{series_id}:{season_number}:{episode_number}",
                "images": "images:v2:{media_type}:{tmdb_id}:{lang}",
                "videos": "videos:{media_type}:{tmdb_id}",
                "person": "person:{person_id}",
                "person_credits": "person_credits:{person_id}",
                "person_images": "person_images:{person_id}",
                "reviews": "reviews:{media_type}:{tmdb_id}:{page}",
                "keywords": "keywords:{media_type}:{tmdb_id}",
                "release_dates": "release_dates:{tmdb_id}",
                "season_images": "season_images:{series_id}:{season_num}",
                "episode_images": "episode_images:{series_id}:{season_num}:{ep_num}",
            },
            "empty_payload_policy": "set_scraper_cache deletes the row instead of storing {} / [] / None",
        },
        "concurrency": {
            "scraper_api_concurrency": settings.scraper_api_concurrency,
            "scraper_http_timeout": settings.scraper_http_timeout,
        },
    }


# ── section: scrape cache semantics ─────────────────────────────────────────


async def build_cache_section(tmdb: dict, database: dict) -> dict:
    """``get_scraper_cache`` / ``set_scraper_cache`` / ``bypass_scraper_cache``."""
    from app.database import get_scraper_cache, get_db, set_scraper_cache
    from app.scraper_cache_policy import bypass_scraper_cache, should_bypass_scraper_cache

    db = await get_db()
    ttl = 168
    rows = []

    def _row(label: str, **kw) -> None:
        rows.append({"case": label, **kw})

    # 1. empty payload is deleted, never stored
    for label, payload in [
        ("none", None),
        ("empty_dict", {}),
        ("empty_list", []),
        ("empty_string", ""),
        ("zero", 0),
        ("false", False),
    ]:
        await set_scraper_cache("tmdb", f"golden:{label}", payload)
        cur = await db.execute("SELECT COUNT(*) AS c FROM scraper_cache WHERE source='tmdb' AND query=?", (f"golden:{label}",))
        row = await cur.fetchone()
        _row("set_" + label, payload=payload, rows_after_set=int(row["c"]), is_empty=database["_is_empty_scraper_cache_payload"](payload))

    # 2. non-empty payload is stored and read back
    await set_scraper_cache("tmdb", "golden:payload", {"a": 1, "b": [2, 3]})
    _row("set_payload", read=await get_scraper_cache("tmdb", "golden:payload", ttl))

    # 3. expired row: fetched_at moved 200 hours back
    await db.execute("UPDATE scraper_cache SET fetched_at=datetime('now', '-200 hours') WHERE source='tmdb' AND query='golden:payload'")
    await db.commit()
    _row("expired_200h", read=await get_scraper_cache("tmdb", "golden:payload", ttl))

    # 4. fresh row again
    await set_scraper_cache("tmdb", "golden:payload", {"a": 1, "b": [2, 3]})
    _row("fresh", read=await get_scraper_cache("tmdb", "golden:payload", ttl))

    # 5. bypass_cache: reads None and leaves the row untouched
    with bypass_scraper_cache():
        _row("bypass_read", should_bypass=should_bypass_scraper_cache(), read=await get_scraper_cache("tmdb", "golden:payload", ttl))
    _row("after_bypass_read", read=await get_scraper_cache("tmdb", "golden:payload", ttl))

    # 6. a stored empty payload that slipped in (legacy row) is deleted on read
    await db.execute(
        "INSERT OR REPLACE INTO scraper_cache (source, query, data, fetched_at) VALUES ('tmdb','golden:legacy_empty','[]',datetime('now'))"
    )
    await db.commit()
    _row("legacy_empty_read", read=await get_scraper_cache("tmdb", "golden:legacy_empty", ttl))
    cur = await db.execute("SELECT COUNT(*) AS c FROM scraper_cache WHERE query='golden:legacy_empty'")
    _row("legacy_empty_rows_after_read", rows=int((await cur.fetchone())["c"]))

    # 7. invalid JSON is ignored (returns None, row kept)
    await db.execute(
        "INSERT OR REPLACE INTO scraper_cache (source, query, data, fetched_at) VALUES ('tmdb','golden:bad_json','{not json',datetime('now'))"
    )
    await db.commit()
    _row("bad_json_read", read=await get_scraper_cache("tmdb", "golden:bad_json", ttl))
    cur = await db.execute("SELECT COUNT(*) AS c FROM scraper_cache WHERE query='golden:bad_json'")
    _row("bad_json_rows_after_read", rows=int((await cur.fetchone())["c"]))

    await db.commit()
    return {
        "schema": SCHEMA_VERSION,
        "ttl_hours": ttl,
        "ttl_is_internal_policy": True,
        "bypass_semantics": {
            "read": "get_scraper_cache returns None before touching the DB",
            "write": "set_scraper_cache still writes (bypass is read-only)",
            "in_process_dedup": "BaseScraper.cached_task skips the single-flight cache too",
            "call_sites": [
                "scanner.run_scan_for_root:908-913 (trigger=manual)",
                "scanner.rescrape_movie:1015-1017",
                "scanner.rescrape_movie_manual:1189",
                "scanner.rescrape_folder:1371",
                "scanner.rescrape_folder_manual:1550",
                "scanner.apply_folder_scrape_result:1658",
            ],
        },
        "cases": rows,
    }


# ── section: search ─────────────────────────────────────────────────────────


async def build_search_section(tmdb: dict) -> dict:
    cases = [
        ("movie_en", {"query": "Dune", "media_type": "movie"}),
        ("tv_en", {"query": "Dune", "media_type": "tv"}),
        ("movie_cjk", {"query": "千与千寻", "media_type": "movie"}),
        ("collection", {"query": "The Matrix", "media_type": "collection"}),
    ]
    results = []
    for label, params in cases:
        if params.get("media_type") == "collection":
            rows = await tmdb["search_tmdb_collections"](params["query"])
        else:
            rows = await tmdb["search_tmdb"](params["query"], media_type=params.get("media_type"))
        results.append(
            {
                "case": label,
                "query": params["query"],
                "media_type": params.get("media_type"),
                "count": len(rows),
                "results": rows,
            }
        )

    # guard branches that never reach the network
    guards = [
        {"case": "empty_query", "result": await tmdb["search_tmdb"]("")},
        {"case": "whitespace_query", "result": await tmdb["search_tmdb"]("   ")},
        {"case": "invalid_media_type", "result": await tmdb["search_tmdb"]("Dune", media_type="anime")},
        {"case": "collection_empty_query", "result": await tmdb["search_tmdb_collections"]("")},
    ]
    return {"schema": SCHEMA_VERSION, "cases": results, "guards": guards}


# ── section: detail → apply-fields ──────────────────────────────────────────


def _fields_subset(legacy: dict) -> dict:
    """Keep the part of the legacy dict that ``_apply_scraped_data`` reads."""
    return {
        "title": legacy.get("title"),
        "original_title": legacy.get("original_title"),
        "overview": legacy.get("overview"),
        "actress": legacy.get("actress"),
        "release_date": legacy.get("release_date"),
        "duration": legacy.get("duration"),
        "javdb_url": legacy.get("javdb_url"),
        "javdb_score": legacy.get("javdb_score"),
        "javdb_likes": legacy.get("javdb_likes"),
        "javdb_thumbnails": legacy.get("javdb_thumbnails"),
        "cover_remote": legacy.get("cover_remote"),
        "backdrop_url": legacy.get("backdrop_url"),
        "tmdb_id": legacy.get("tmdb_id"),
        "tmdb_type": legacy.get("tmdb_type"),
        "tmdb_season": legacy.get("tmdb_season"),
        "tmdb_episode": legacy.get("tmdb_episode"),
        "episode_title": legacy.get("episode_title"),
        "episode_still": legacy.get("episode_still"),
        "scraper_source": legacy.get("scraper_source"),
        "source_id": legacy.get("source_id"),
        "bangumi_id": legacy.get("bangumi_id"),
        "javdb_id": legacy.get("javdb_id"),
        "cast": legacy.get("cast"),
        "crew": legacy.get("crew"),
        "genre": legacy.get("genre"),
        "keywords": legacy.get("keywords"),
        "studios": legacy.get("studios"),
        "tagline": legacy.get("tagline"),
        "status": legacy.get("status"),
        "content_rating": legacy.get("content_rating"),
        "imdb_id": legacy.get("imdb_id"),
        "seasons": legacy.get("seasons"),
        "_exact_match": legacy.get("_exact_match"),
        "_search_match_passed": legacy.get("_search_match_passed"),
        "scraper_raw": _truncate(legacy.get("scraper_raw")),
    }


async def build_detail_section(tmdb: dict, scrapers: dict, utils: dict) -> dict:
    cases = []

    # movie detail through the tmdb_movie scraper (exact match path)
    movie_detail = await tmdb["fetch_tmdb_detail"]("603", "movie")
    movie_result = scrapers["TMDBScraper"]("movie").normalize_result(movie_detail)
    movie_legacy = utils["scrape_result_to_legacy"](movie_result, exact=True)
    cases.append(
        {
            "case": "movie_603_exact",
            "upstream": "GET /movie/603?language=zh-CN&append_to_response=credits,external_ids,keywords,release_dates,content_ratings",
            "raw_keys": sorted(movie_detail.keys()),
            "raw": {k: movie_detail[k] for k in ("title", "original_title", "release_date", "runtime", "genre", "keywords", "tagline", "status", "content_rating", "imdb_id", "number_of_seasons", "number_of_episodes")},
            "cast_count": len(movie_detail["cast"]),
            "crew_count": len(movie_detail["crew"]),
            "cast_head": movie_detail["cast"][:2],
            "crew_head": movie_detail["crew"][:2],
            "scrape_result": _scrape_result_to_json(movie_result),
            "apply_fields": _fields_subset(movie_legacy),
        }
    )

    # tv detail
    tv_detail = await tmdb["fetch_tmdb_detail"]("1399", "tv")
    tv_result = scrapers["TMDBScraper"]("tv").normalize_result(tv_detail)
    tv_legacy = utils["scrape_result_to_legacy"](tv_result, exact=True)
    cases.append(
        {
            "case": "tv_1399_exact",
            "upstream": "GET /tv/1399?language=zh-CN&append_to_response=...",
            "raw_keys": sorted(tv_detail.keys()),
            "raw": {k: tv_detail[k] for k in ("title", "original_title", "release_date", "runtime", "genre", "keywords", "tagline", "status", "content_rating", "imdb_id", "number_of_seasons", "number_of_episodes")},
            "cast_count": len(tv_detail["cast"]),
            "crew_count": len(tv_detail["crew"]),
            "seasons": tv_detail["seasons"],
            "scrape_result": _scrape_result_to_json(tv_result),
            "apply_fields": _fields_subset(tv_legacy),
        }
    )

    # 404 path
    missing = await tmdb["fetch_tmdb_detail"]("999999999", "movie")
    cases.append({"case": "movie_404", "result": missing})

    # auth guard (empty credentials short-circuit before any HTTP)
    from app.config import settings

    token, key = settings.tmdb_access_token, settings.tmdb_api_key
    try:
        settings.tmdb_access_token = ""
        settings.tmdb_api_key = ""
        guards = {
            "detail": await tmdb["fetch_tmdb_detail"]("603", "movie"),
            "search": await tmdb["search_tmdb"]("Dune", media_type="movie"),
            "collection": await tmdb["fetch_tmdb_collection_detail"]("2344"),
            "images": await tmdb["fetch_tmdb_images"](603, "movie"),
            "has_auth": tmdb["_has_tmdb_auth"](),
        }
    finally:
        settings.tmdb_access_token = token
        settings.tmdb_api_key = key

    return {"schema": SCHEMA_VERSION, "cases": cases, "no_auth_guards": guards}


def _scrape_result_to_json(result) -> dict:
    return {
        "source": result.source,
        "source_id": result.source_id,
        "title": result.title,
        "original_title": result.original_title,
        "sort_title": result.sort_title,
        "year": result.year,
        "media_type": result.media_type,
        "overview": result.overview,
        "cover_url": result.cover_url,
        "poster_url": result.poster_url,
        "backdrop_url": result.backdrop_url,
        "thumbnail_url": result.thumbnail_url,
        "still_url": result.still_url,
        "cast_count": len(result.cast),
        "crew_count": len(result.crew),
        "studios": result.studios,
        "genres": result.genres,
        "tags": result.tags,
        "tmdb_id": result.tmdb_id,
        "bangumi_id": result.bangumi_id,
        "javdb_id": result.javdb_id,
        "season": result.season,
        "episode": result.episode,
        "episode_title": result.episode_title,
        "episode_still_url": result.episode_still_url,
    }


# ── section: collection ─────────────────────────────────────────────────────


async def build_collection_section(tmdb: dict, scrapers: dict, utils: dict) -> dict:
    detail = await tmdb["fetch_tmdb_collection_detail"]("2344")
    scraper = scrapers["TMDBCollectionScraper"]()
    result = scraper.normalize_result(detail)
    legacy = utils["scrape_result_to_legacy"](result, exact=True)
    search_rows = await tmdb["search_tmdb_collections"]("The Matrix")
    return {
        "schema": SCHEMA_VERSION,
        "detail_keys": sorted(detail.keys()),
        "title": detail["title"],
        "original_title": detail["original_title"],
        "release_date": detail["release_date"],
        "part_count": len(detail["parts"]),
        "parts_head": [
            {k: part.get(k) for k in ("id", "title", "release_date", "poster_url", "backdrop_url", "vote_average")}
            for part in detail["parts"][:2]
        ],
        "part_release_dates": [str(p.get("release_date") or "") for p in detail["parts"] if p.get("release_date")],
        "scrape_result": _scrape_result_to_json(result),
        "apply_fields": _fields_subset(legacy),
        "search_candidates": search_rows,
        "notes": {
            "source_field": "source='tmdb_collection' (not 'tmdb')",
            "tmdb_id": "scrape_result_to_legacy only fills tmdb_id when source=='tmdb'; a collection therefore leaves tmdb_id=None",
            "tmdb_type": "'' because source != 'tmdb'",
            "duration": "None: /collection/{id} has no runtime field",
            "parts": "collection parts never reach apply-fields; only the collection cover/backdrop do",
        },
    }


# ── section: seasons and episodes ───────────────────────────────────────────


async def build_season_section(tmdb: dict) -> dict:
    season = await tmdb["fetch_tv_season"]("1399", 1)
    episode = await tmdb["fetch_tv_episode"]("1399", 1, 1)
    missing_season = await tmdb["fetch_tv_season"]("1399", 2)
    return {
        "schema": SCHEMA_VERSION,
        "season_1": {
            "season_number": season["season_number"],
            "name": season["name"],
            "poster_path": season["poster_path"],
            "air_date": season["air_date"],
            "episode_count": season["episode_count"],
            "episodes": [
                {
                    "episode_number": ep["episode_number"],
                    "name": ep["name"],
                    "still_path": ep["still_path"],
                    "air_date": ep["air_date"],
                    "vote_average": ep["vote_average"],
                    "vote_count": ep["vote_count"],
                    "runtime": ep["runtime"],
                    "overview_length": len(ep["overview"]),
                }
                for ep in season["episodes"]
            ],
        },
        "episode_1_1": episode,
        "season_2_missing": missing_season,
        "infer_season_number": _season_inference_matrix(),
    }


def _season_inference_matrix() -> list[dict]:
    from app.title_match import infer_season_number

    tv_data = {"tmdb_type": "tv", "seasons": [{"season_number": 0}, {"season_number": 1}, {"season_number": 2}]}
    one_season = {"tmdb_type": "tv", "seasons": [{"season_number": 1}]}
    movie_data = {"tmdb_type": "movie", "seasons": []}
    cases = [
        ("Season 1", tv_data, None, "Show/Season 1"),
        ("Specials", tv_data, None, "Show/Specials"),
        ("Special", tv_data, None, "Show/Special"),
        ("第二季", tv_data, None, "剧/第二季"),
        ("S02", tv_data, None, "Show/S02"),
        ("Show", tv_data, None, "Show"),
        ("Show", tv_data, 3, "Show"),
        ("Show", one_season, None, "Show"),
        ("Show", movie_data, None, "Show"),
        ("Show", {"tmdb_type": "tv", "seasons": []}, None, "Show"),
        ("Show", {"tmdb_type": "tv", "seasons": []}, 7, "Show"),
        ("Show", {"tmdb_type": "tv", "seasons": [{"season_number": 0}]}, None, "Show"),
        ("Season 1", movie_data, None, "Show/Season 1"),
    ]
    out = []
    for folder_name, data, existing, folder_path in cases:
        out.append(
            {
                "folder_name": folder_name,
                "folder_path": folder_path,
                "existing_season": existing,
                "data": data,
                "result": infer_season_number(folder_name, data, existing_season=existing, folder_path=folder_path),
            }
        )
    return out


# ── section: season-merge (offset matching) ─────────────────────────────────


async def build_season_merge_section(tmdb: dict, database: dict) -> dict:
    """Seed a synthetic library tree, then run ``match_episodes_in_folder``.

    The synthetic tree mirrors the production log line
    ``TMDB: season-merge matched 12 episodes in 'ShowName/S02' → S1 (offset 12)``:
    the local folder ``Show/Season 2`` restarts numbering at 01 while TMDB only
    has season 1 for this series, so local episode *n* must be matched as
    *n + offset*, where ``offset`` is the number of episodes already matched in
    the earlier sibling folders.

    Season 1 is recorded upstream, season 2 is **not** (the tape only contains
    ``/tv/1399/season/1``), which is exactly the condition that triggers the
    auto-merge: ``fetch_tv_season(2)`` returns None, so the code falls through
    to ``_try_season_merge_auto``, discovers ``offset=3`` from the already
    matched sibling, and matches against the *recorded* season 1 instead.
    """
    db = await database["get_db"]()
    for path, folder_levels, media_root, tmdb_id, tmdb_type, season, episode in MERGE_TREE:
        await db.execute(
            """INSERT OR REPLACE INTO movies
               (path, code, folder_levels, media_root, tmdb_id, tmdb_type, tmdb_season, tmdb_episode, title, clean_title)
               VALUES (?,?,?,?,?,?,?,?,?,?)""",
            (path, "", folder_levels, media_root, tmdb_id, tmdb_type, season, episode, "x", "x"),
        )
    await db.commit()

    # direct match on season 1 (fully recorded upstream), no merge involved
    direct = await tmdb["match_episodes_in_folder"]("1399", 1, "Show/Season 1", "/media/golden")
    rows_after_direct = await _dump_rows(db)

    # season 2: /tv/1399/season/2 is not recorded → auto season-merge path,
    # which then reuses the recorded season 1 episode list with offset=3
    merged = await tmdb["match_episodes_in_folder"]("1399", 2, "Show/Season 2", "/media/golden")
    rows_after_merge = await _dump_rows(db)

    # season 0 (specials): the merge branch is skipped because it requires > 0
    special = await tmdb["match_episodes_in_folder"]("1399", 0, "Show/sp", "/media/golden")

    return {
        "schema": SCHEMA_VERSION,
        "seed_rows": [
            {"path": p, "folder_levels": fl, "media_root": mr, "tmdb_id": tid, "tmdb_type": tt, "tmdb_season": s, "tmdb_episode": e}
            for p, fl, mr, tid, tt, s, e in MERGE_TREE
        ],
        "direct_season_1": {"updated": direct, "rows": rows_after_direct},
        "auto_season_merge_season_2": {
            "updated": merged,
            "rows": rows_after_merge,
            "expected_log": f"  TMDB: season-merge matched {merged} episodes in 'Show/Season 2' → S1 (offset 3)",
            "offset_proof": "the matched rows carry tmdb_episode 4/5/6 (local 1/2/3 + offset 3) and tmdb_season=1",
        },
        "specials_season_0": {"updated": special},
        "algorithm": {
            "entry": "tmdb.match_episodes_in_folder:540 — only when fetch_tv_season returns no episodes and season_number > 0 (tmdb.py:549-563)",
            "step_1_parse_parent": "Path(folder_levels).parent; bail out when it is '.', '' or equal to folder_levels (tmdb.py:661-663)",
            "step_2_siblings": "SELECT DISTINCT folder_levels LIKE '<parent>/%' AND media_root=? AND not special ORDER BY folder_levels (tmdb.py:668-675); kept only at depth parent_slashes+1 (tmdb.py:677-682)",
            "step_3_sort": "sibling folders sorted by the first integer found in the folder name, missing → 9999 (tmdb.py:689-694)",
            "step_4_offset": "for each sibling whose number < current season: COUNT(*) of rows with tmdb_episode NOT NULL; cnt>0 adds to cumulative_offset and the FIRST matched sibling's tmdb_season becomes target_season (tmdb.py:700-730)",
            "step_5_bail": "target_season is None or cumulative_offset == 0 → return 0 (tmdb.py:732-733)",
            "step_6_match": "adjusted_ep = local_ep + cumulative_offset, matched against the TARGET season's episode list (tmdb.py:771-774)",
            "step_7_write": "UPDATE movies SET tmdb_id, tmdb_type='tv', tmdb_season=target_season, tmdb_episode=adjusted_ep, episode_* COALESCE(NULLIF(...)) (tmdb.py:785-798)",
            "commit": "commit only when updated > 0 (tmdb.py:802-803); the direct path commits unconditionally (tmdb.py:635)",
            "local_episode_extraction": "extract_episode_number(stem) first, then the inline ep_pattern as a fallback (tmdb.py:763-766 / 587-590)",
            "credits": "the merge path never re-fetches episode credits; only the direct path does (tmdb.py:621-632 vs 773-801)",
        },
        "episode_number_regex_cases": _episode_regex_matrix(),
    }


async def _dump_rows(db) -> list[dict]:
    cur = await db.execute(
        """SELECT path, folder_levels, tmdb_id, tmdb_type, tmdb_season, tmdb_episode,
                  episode_title, episode_still, "cast", crew
           FROM movies WHERE media_root='/media/golden' ORDER BY folder_levels, path"""
    )
    rows = []
    for row in await cur.fetchall():
        rows.append(
            {
                "path": row["path"],
                "folder_levels": row["folder_levels"],
                "tmdb_id": row["tmdb_id"],
                "tmdb_type": row["tmdb_type"],
                "tmdb_season": row["tmdb_season"],
                "tmdb_episode": row["tmdb_episode"],
                "episode_title": row["episode_title"],
                "episode_still": row["episode_still"],
                "cast_count": len(json.loads(row["cast"] or "[]")),
                "crew_count": len(json.loads(row["crew"] or "[]")),
            }
        )
    return rows


def _episode_regex_matrix() -> list[dict]:
    """The two copies of ``ep_pattern`` in ``tmdb.py`` are literal duplicates.

    This matrix pins ``extract_episode_number`` (anime_naming) and the inline
    regex side by side so the Rust port cannot accidentally use the
    ``match_episodes_in_folder`` order in the merge path or vice versa.
    """
    import re
    from pathlib import Path

    from app.anime_naming import extract_episode_number

    pattern = re.compile(
        r"\[(\d{1,4})\](?=\[[^\]]+\])"
        r"|[eE][pP]?\s*(\d{1,4})"
        r"|[-_. ](\d{1,4})(?:[\.\-_\s]|$)"
        r"|第\s*(\d{1,4})\s*[集話话]"
        r"|^(\d{1,4})[\s._-]"
        r"|[#＃](\d{1,4})"
        r"|[Nn]o\.?\s*(\d{1,4})"
    )
    out = []
    for name in EPISODE_PATTERN_CASES:
        stem = Path(name).stem
        anime = extract_episode_number(stem)
        match = pattern.search(stem)
        groups = list(match.groups()) if match else None
        fallback = int(next(g for g in match.groups() if g)) if match else None
        out.append(
            {
                "input": name,
                "stem": stem,
                "extract_episode_number": anime,
                "tmdb_pattern_groups": groups,
                "tmdb_pattern_fallback": fallback,
                "effective": anime if anime is not None else fallback,
            }
        )
    return out


# ── section: passthrough extras (10 capabilities) ───────────────────────────


async def build_extras_section(tmdb: dict) -> dict:
    results = []
    for kind, args, note in PASSTHROUGH_CASES:
        if kind == "images":
            payload = await tmdb["fetch_tmdb_images"](args["tmdb_id"], args["media_type"])
            summary = _image_summary(payload)
        elif kind == "videos":
            payload = await tmdb["fetch_tmdb_videos"](args["tmdb_id"], args["media_type"])
            summary = {
                "keys": sorted(payload.keys()) if payload else None,
                "count": len(payload["results"]) if payload else 0,
                "results": payload["results"] if payload else None,
            }
        elif kind == "person":
            payload = await tmdb["fetch_person_detail"](args["person_id"])
            summary = payload
        elif kind == "person-credits":
            payload = await tmdb["fetch_person_credits"](args["person_id"])
            summary = {
                "keys": sorted(payload.keys()) if payload else None,
                "cast_count": len(payload["cast"]) if payload else 0,
                "crew_count": len(payload["crew"]) if payload else 0,
                "cast_head": payload["cast"][:3] if payload else None,
                "crew_head": payload["crew"][:3] if payload else None,
            }
        elif kind == "person-images":
            payload = await tmdb["fetch_person_images"](args["person_id"])
            summary = _image_summary(payload, key="profiles")
        elif kind == "reviews":
            payload = await tmdb["fetch_tmdb_reviews"](args["tmdb_id"], args["media_type"], page=args["page"])
            summary = {
                "keys": sorted(payload.keys()) if payload else None,
                "page": payload["page"] if payload else None,
                "total_pages": payload["total_pages"] if payload else None,
                "total_results": payload["total_results"] if payload else None,
                "review_count": len(payload["results"]) if payload else 0,
                "review_head": payload["results"][:1] if payload else None,
            }
        elif kind == "keywords":
            payload = await tmdb["fetch_tmdb_keywords"](args["tmdb_id"], args["media_type"])
            summary = {
                "count": len(payload["keywords"]) if payload else 0,
                "keywords": payload["keywords"][:10] if payload else None,
            }
        elif kind == "release-dates":
            payload = await tmdb["fetch_release_dates"](args["tmdb_id"])
            summary = {
                "country_count": len(payload["results"]) if payload else 0,
                "us": next((r for r in (payload["results"] if payload else []) if r["iso_3166_1"] == "US"), None),
            }
        elif kind == "season-images":
            payload = await tmdb["fetch_season_images"](args["series_id"], args["season_num"])
            summary = _image_summary(payload, key="posters")
        elif kind == "episode-images":
            payload = await tmdb["fetch_episode_images"](args["series_id"], args["season_num"], args["ep_num"])
            summary = _image_summary(payload, key="stills")
        else:  # pragma: no cover - defensive
            raise AssertionError(kind)
        results.append(
            {
                "kind": kind,
                "args": args,
                "note": note,
                "empty_result": payload is None,
                "response": summary,
            }
        )

    # invalid media_type guards: never reach the network
    guards = []
    for kind, fn, call_args in [
        ("images", tmdb["fetch_tmdb_images"], (603, "anime")),
        ("videos", tmdb["fetch_tmdb_videos"], (603, "anime")),
        ("reviews", tmdb["fetch_tmdb_reviews"], (603, "anime")),
        ("keywords", tmdb["fetch_tmdb_keywords"], (603, "anime")),
    ]:
        guards.append({"kind": kind, "media_type": "anime", "result": await fn(*call_args)})

    return {
        "schema": SCHEMA_VERSION,
        "capabilities": [k for k, _, _ in PASSTHROUGH_CASES],
        "results": results,
        "invalid_media_type_guards": guards,
    }


def _image_summary(payload: dict | None, key: str = "posters") -> dict:
    if not payload:
        return {"keys": None, "empty": True}
    out = {"keys": sorted(payload.keys()), "empty": False}
    for name in ("posters", "backdrops", "logos", "profiles", "stills"):
        if name in payload:
            items = payload[name]
            out[name] = {
                "count": len(items),
                "head": items[:2],
                "languages": _language_histogram(items),
            }
    return out


def _language_histogram(items: list[dict]) -> dict:
    hist: dict[str, int] = {}
    for item in items:
        lang = item.get("language")
        key = "null" if lang is None else str(lang)
        hist[key] = hist.get(key, 0) + 1
    return dict(sorted(hist.items()))


# ── section: logo priority ──────────────────────────────────────────────────


async def build_logo_section(tmdb: dict) -> dict:
    """The logo selection is a frontend concern; this pins the data feeding it.

    ``frontend/features/folder/folderTitle.tsx:18-34`` (baseline
    ``frontend/src/pages/folder/folderTitle.tsx``) keeps only ``zh*`` and
    ``en*`` logos, orders by language priority then by pixel area descending,
    de-duplicates by URL and walks the queue on ``onError`` until it falls back
    to the plain ``<h1>`` text.
    """
    movie_images = await tmdb["fetch_tmdb_images"](603, "movie")
    tv_images = await tmdb["fetch_tmdb_images"](1399, "tv")

    def _queue(payload):
        logos = payload["logos"]
        priority = {"zh": 0, "en": 1}
        kept = []
        for logo in logos:
            lang = (logo.get("language") or "").lower().split("-")[0]
            if not logo.get("url") or lang not in priority:
                continue
            kept.append({**logo, "_lang": lang})
        kept.sort(key=lambda l: (priority[l["_lang"]], -((l.get("width") or 0) * (l.get("height") or 0))))
        seen = set()
        queue = []
        for logo in kept:
            if logo["url"] in seen:
                continue
            seen.add(logo["url"])
            queue.append({"url": logo["url"], "language": logo.get("language"), "width": logo.get("width"), "height": logo.get("height")})
        return queue

    return {
        "schema": SCHEMA_VERSION,
        "problem": "folder pages prefer a TMDB Chinese title logo, then English, then the plain text title",
        "implementation": {
            "file": "frontend/src/pages/folder/folderTitle.tsx:18-34 (baseline) / frontend/features/folder/folderTitle.tsx:18-34 (current tree)",
            "buildFolderLogoQueue": "filter(url truthy AND primary subtag in {zh, en}) -> stable sort by (language_priority, -pixel_area) -> de-dup by url",
            "language_priority": {"zh": 0, "en": 1},
            "area_order": "descending (larger artwork wins inside the same language)",
            "fallback_chain": "zh logo -> next zh logo -> en logo -> ... -> plain <h1> text (findAvailableFolderLogo skips urls that already failed to load)",
            "failed_url_reset": "useEffect resets failedUrls whenever the queue key changes",
        },
        "backend_data_source": {
            "route": "GET /api/folder-backdrops?path=&media_root= -> {backdrops, logos}",
            "handler": "backend/app/main.py:941-987",
            "upstream": "GET /movie/{id}/images or GET /tv/{id}/images with include_image_language='zh,en,null'",
            "logo_url_size": "w500 (tmdb.py:841)",
            "logo_fields": ["url", "width", "height", "language"],
        },
        "movie_603": {
            "logo_count": len(movie_images["logos"]),
            "language_histogram": _language_histogram(movie_images["logos"]),
            "queue": _queue(movie_images),
        },
        "tv_1399": {
            "logo_count": len(tv_images["logos"]),
            "language_histogram": _language_histogram(tv_images["logos"]),
            "queue": _queue(tv_images),
        },
    }


# ── section: fallback chains ────────────────────────────────────────────────


def build_chain_section() -> dict:
    from app.scanner import (
        build_configured_rescrape_chain,
        build_fallback_chain,
        normalize_scraper_name,
    )
    from app.scrapers.registry import _normalize_name

    names = ["auto", "tmdb", "tmdb_movie", "tmdb_tv", "tmdb_collection", "bangumi", "javdatabase", "none", "", None]
    return {
        "schema": SCHEMA_VERSION,
        "scraper_name_normalization": [
            {"input": name, "normalize_scraper_name": normalize_scraper_name(name), "registry_normalize": _normalize_name(name)}
            for name in names
        ],
        "fallback_chain": [{"input": name, "chain": build_fallback_chain(name)} for name in names],
        "configured_rescrape_chain": [{"input": name, "chain": build_configured_rescrape_chain(name)} for name in names],
        "tmdb_scraper_full_scrape_steps": [
            "step 0 — IMDB id in any candidate name → fetch_tmdb_by_imdb_id (tmdb_scraper.py:81-100); only the FIRST imdb id is tried",
            "step 1 — [tmdbid=] token (or the stored movies.tmdb_id when the type is compatible) → fetch_tmdb_detail (tmdb_scraper.py:102-133)",
            "step 2 — TMDB title search over build_search_queries (tmdb_scraper.py:139-146 → 218-395)",
            "step 3 — Bangumi fallback, only when bangumi is available (tmdb_scraper.py:148-160)",
        ],
        "tmdb_title_search_rules": {
            "primary_query": "queries[0] if queries else clean_title",
            "per_query_candidates": 5,
            "evaluated_candidates": "results[:3]",
            "relaxed_accept": "not matched AND query == primary_query AND len(results) <= 2 AND _is_specific_search_query(query) -> matched (tmdb_scraper.py:266-276)",
            "parallel_types": "when media_type is None both tmdb_movie and tmdb_tv run concurrently and the FIRST non-None wins in scraper_names order (tmdb_scraper.py:290-306)",
            "alias_fallback": "unmatched original_title values from the primary pass are re-searched, max 5 aliases, first 3 new queries (tmdb_scraper.py:319-372)",
            "result_flag": "data['_search_match_passed'] = True on the title-search path (tmdb_scraper.py:394)",
        },
        "auto_scraper_rules": {
            "imdb_first": True,
            "tmdb_id_type_inference": "infer_tmdb_media_type scores; explicit token type short-circuits; tv_score>=movie_score+4 → tv only, movie_score>=tv_score+4 → movie only, else both requested concurrently (auto_scraper.py:117-177)",
            "both_exist_tie_break": "tv if tv_score >= movie_score + 2, movie if movie_score >= tv_score + 2, otherwise give up (auto_scraper.py:171-177)",
            "bangumi_last": True,
        },
        "acceptance_rule": {
            "code": "scanner.py:664-670",
            "rule": "sb == 'javdatabase' OR data['_exact_match'] OR data['_search_match_passed'] OR title_matches(title) OR title_matches(original_title)",
            "pending_review": "when accepted only through _search_match_passed and neither title matches → pending_review=1 + review_candidates (scanner.py:713-736)",
        },
    }


# ── section: apply-fields mapping table ─────────────────────────────────────


def build_apply_fields_section() -> dict:
    """The 30-field ``apply-fields`` record of 03-contracts §8, one row each.

    ``apply-fields`` field -> upstream TMDB field -> derivation -> nullable
    policy. Values marked ``—`` are never filled by the TMDB source.
    """
    rows = [
        {
            "field": "title",
            "upstream": "title (movie) / name (tv)",
            "python": "tmdb.py:287 -> ScrapeResult.title -> utils.py:72",
            "nullable": "NULLIF(?, '')",
            "tmdb_filled": True,
        },
        {
            "field": "original-title",
            "upstream": "original_title / original_name",
            "python": "tmdb.py:288 -> utils.py:73",
            "nullable": "NULLIF(?, '')",
            "tmdb_filled": True,
        },
        {
            "field": "overview",
            "upstream": "overview",
            "python": "tmdb.py:289 -> utils.py:74",
            "nullable": "NULLIF(?, '')",
            "tmdb_filled": True,
        },
        {
            "field": "actress",
            "upstream": "—",
            "python": "utils.py:64-66 only fills it for source=='javdatabase'",
            "nullable": "NULLIF(?, '')",
            "tmdb_filled": False,
            "value_for_tmdb": "",
        },
        {
            "field": "release-date",
            "upstream": "release_date / first_air_date",
            "python": "tmdb.py:292 -> utils.py:60",
            "nullable": "NULLIF(?, '')",
            "tmdb_filled": True,
        },
        {
            "field": "duration",
            "upstream": "runtime, else episode_run_time[0], else 0",
            "python": "tmdb.py:259-263 -> utils.py:61",
            "nullable": "COALESCE(?, duration) — 0 is stored as 0, not NULL",
            "tmdb_filled": True,
            "note": "movie/603 → 136; tv/1399 → 0 because runtime is absent and episode_run_time is []",
        },
        {
            "field": "javdb-url",
            "upstream": "—",
            "python": "utils.py:80 falls back to raw bgm_url",
            "nullable": "NULLIF(?, '')",
            "tmdb_filled": False,
            "value_for_tmdb": "",
        },
        {
            "field": "javdb-score",
            "upstream": "vote_average",
            "python": "tmdb.py:293 (score) -> utils.py:81 (raw score)",
            "nullable": "COALESCE(?, javdb_score)",
            "tmdb_filled": True,
            "note": "TMDB reuses the javdb_* columns for its own score/votes",
        },
        {
            "field": "javdb-likes",
            "upstream": "vote_count",
            "python": "tmdb.py:294 (votes) -> utils.py:82",
            "nullable": "COALESCE(?, javdb_likes)",
            "tmdb_filled": True,
        },
        {
            "field": "javdb-thumbnails",
            "upstream": "thumbnail_url / still_url / episode_still_url as a JSON array",
            "python": "utils.py:41-50 (_thumbnail_json)",
            "nullable": "NULLIF(?, '')",
            "tmdb_filled": True,
            "note": "thumbnail_url = backdrop_url or poster_url (tmdb_scraper.py:185)",
        },
        {
            "field": "cover-remote",
            "upstream": "poster_path at w500",
            "python": "tmdb.py:232 -> tmdb_scraper.py:182-183 -> utils.py:57",
            "nullable": "NULLIF(?, '')",
            "tmdb_filled": True,
        },
        {
            "field": "backdrop-url",
            "upstream": "backdrop_path at w1280",
            "python": "tmdb.py:233 -> utils.py:79",
            "nullable": "NULLIF(?, '')",
            "tmdb_filled": True,
            "note": "_apply_scraped_data writes it into fanart_local (scanner.py:318)",
        },
        {
            "field": "tmdb-id",
            "upstream": "id (stringified)",
            "python": "utils.py:84 — int(result.tmdb_id) only when the source is tmdb",
            "nullable": "COALESCE(?, tmdb_id)",
            "tmdb_filled": True,
            "note": "collections leave it None (source='tmdb_collection')",
        },
        {
            "field": "tmdb-type",
            "upstream": "media_type passed to fetch_tmdb_detail",
            "python": "utils.py:85 — '' unless source=='tmdb'",
            "nullable": "NULLIF(?, '')",
            "tmdb_filled": True,
        },
        {
            "field": "tmdb-season",
            "upstream": "— (set later by match_episodes_in_folder)",
            "python": "utils.py:109-110 only when ScrapeResult.season is not None; TMDBScraper never sets it",
            "nullable": "COALESCE(?, tmdb_season)",
            "tmdb_filled": False,
        },
        {
            "field": "tmdb-episode",
            "upstream": "— (set later by match_episodes_in_folder)",
            "python": "utils.py:111-112",
            "nullable": "COALESCE(?, tmdb_episode)",
            "tmdb_filled": False,
        },
        {
            "field": "episode-title",
            "upstream": "episode name (only on the episode path)",
            "python": "utils.py:92; match_episodes_in_folder writes it directly (tmdb.py:610)",
            "nullable": "NULLIF(?, '')",
            "tmdb_filled": False,
            "note": "the folder-level detail never carries an episode title",
        },
        {
            "field": "episode-still",
            "upstream": "still_path at w300",
            "python": "utils.py:93; the episode matcher writes it directly (tmdb.py:612)",
            "nullable": "NULLIF(?, '')",
            "tmdb_filled": False,
        },
        {
            "field": "scraper-source",
            "upstream": "constant 'tmdb' / 'tmdb_collection'",
            "python": "utils.py:69-70",
            "nullable": "NULLIF(?, '')",
            "tmdb_filled": True,
        },
        {
            "field": "source-id",
            "upstream": "id as string",
            "python": "utils.py:59,71",
            "nullable": "NULLIF(?, '')",
            "tmdb_filled": True,
        },
        {
            "field": "bangumi-id",
            "upstream": "—",
            "python": "utils.py:86 (result.bangumi_id, always None for TMDB)",
            "nullable": "NULLIF(?, '')",
            "tmdb_filled": False,
        },
        {
            "field": "javdb-id",
            "upstream": "—",
            "python": "utils.py:87",
            "nullable": "NULLIF(?, '')",
            "tmdb_filled": False,
        },
        {
            "field": "scraper-raw",
            "upstream": "the whole normalised detail dict, json.dumps(ensure_ascii=False)",
            "python": "utils.py:102",
            "nullable": "NULLIF(?, '')",
            "tmdb_filled": True,
            "note": "~110 KB for movie/603; the golden stores head+length+sha256 instead of the payload",
        },
        {
            "field": "cast",
            "upstream": "credits.cast[] (episode path: credits.cast + guest_stars, name-deduped)",
            "python": "tmdb.py:235-239 / 502-512 -> compact_staff -> utils.py:62",
            "nullable": "NULLIF(?, '[]')",
            "tmdb_filled": True,
            "shape": ["name", "role", "job", "department", "person_id", "profile_path", "source"],
            "note": "compact_staff drops entries without a name; profile_path is w185",
        },
        {
            "field": "crew",
            "upstream": "credits.crew[]",
            "python": "tmdb.py:240-244 -> compact_staff -> utils.py:63",
            "nullable": "NULLIF(?, '[]')",
            "tmdb_filled": True,
        },
        {
            "field": "genre",
            "upstream": "genres[].name joined with ', '",
            "python": "tmdb.py:228,296 -> tmdb_scraper.py:169-171 -> utils.py:103",
            "nullable": "NULLIF(?, '')",
            "tmdb_filled": True,
        },
        {
            "field": "keywords",
            "upstream": "keywords.keywords[] / keywords.results[].name joined with ', '",
            "python": "tmdb.py:229-231 -> tmdb_scraper.py:190 (only when raw keywords is a list) -> utils.py:104",
            "nullable": "NULLIF(?, '')",
            "tmdb_filled": False,
            "value_for_tmdb": "",
            "note": "fetch_tmdb_detail builds a STRING; ScrapeResult.tags only accepts a list, so the keywords are always dropped",
        },
        {
            "field": "studios",
            "upstream": "production_companies[].name",
            "python": "tmdb.py:247 -> tmdb_scraper.py:188-189 -> utils.py:105",
            "nullable": "NULLIF(?, '')",
            "tmdb_filled": True,
            "note": "joined with ', ' — the contract type is list<string>, the DB column is TEXT",
        },
        {
            "field": "tagline",
            "upstream": "tagline",
            "python": "tmdb.py:298 -> utils.py:95/106",
            "nullable": "NULLIF(?, '')",
            "tmdb_filled": True,
        },
        {
            "field": "status",
            "upstream": "status",
            "python": "tmdb.py:299 -> utils.py:96/107",
            "nullable": "NULLIF(?, '')",
            "tmdb_filled": True,
        },
        {
            "field": "content-rating",
            "upstream": "movie: release_dates.results[US].release_dates[0].certification; tv: content_ratings.results[US].rating",
            "python": "tmdb.py:265-281 -> utils.py:97",
            "nullable": "NULLIF(?, '')",
            "tmdb_filled": True,
            "note": "'' when no US entry carries a certification",
        },
    ]
    return {
        "schema": SCHEMA_VERSION,
        "contract": "docs/rust-refactor/03-contracts.md §8 apply-fields",
        "field_count_in_contract": len(rows),
        "rows": rows,
        "filled_by_tmdb": sum(1 for r in rows if r.get("tmdb_filled")),
        "not_filled_by_tmdb": [r["field"] for r in rows if not r.get("tmdb_filled")],
        "extra_keys_beyond_contract": {
            "imdb_id": "utils.py:91 — carried in the legacy dict but not in apply-fields",
            "seasons": "utils.py:88 — used by infer_season_number, not persisted",
            "_exact_match": "utils.py:100 — scanner acceptance flag",
            "_search_match_passed": "tmdb_scraper.py:394 — scanner acceptance flag",
            "_raw": "utils.py:101 — the whole normalised dict, same content as scraper_raw",
        },
        "write_path": {
            "insert": "scanner._apply_scraped_data:306-338 builds the field dict",
            "replace_sql": "scanner.py:340-375 (replace=True: every column is overwritten, episode_overview/episode_still_local forced to NULL)",
            "merge_sql": "scanner.py:377-410 (replace=False: COALESCE(NULLIF(?, ''), col))",
            "where": "scanner.py:422-435 — (folder_levels=? OR folder_levels LIKE ?) AND media_root=? AND COALESCE(content_role,'main') != 'special'",
            "commit": "scanner.py:500 — one commit at the end; the cover download at :477-498 happens inside the same transaction (DIFF-008)",
        },
    }


# ── section: apply-fields → actual DB write ────────────────────────────────


async def build_apply_write_section(tmdb: dict, database: dict, scrapers: dict, utils: dict) -> dict:
    """Run ``_apply_scraped_data`` for real and dump the resulting row.

    This is the part of the spec that 01-findings F-11 calls out: the scraper
    does not write, it returns a dict, and ``scanner._apply_scraped_data``
    performs the UPDATE. The golden therefore pins both the pre-image (the
    legacy dict from the plugin boundary) and the post-image (the row).
    """
    from app.scanner import _apply_scraped_data

    db = await database["get_db"]()
    media_root = "/media/golden-apply"

    seeds = [
        ("/media/golden-apply/The Matrix (1999)/The.Matrix.1999.mkv", "The Matrix (1999)"),
        ("/media/golden-apply/Show/Season 1/Show.S01E01.mkv", "Show/Season 1"),
    ]
    for path, folder_levels in seeds:
        await db.execute(
            """INSERT OR REPLACE INTO movies (path, code, folder_levels, media_root, title, clean_title)
               VALUES (?,?,?,?,?,?)""",
            (path, "", folder_levels, media_root, "placeholder", "placeholder"),
        )
    await db.commit()

    movie_detail = await tmdb["fetch_tmdb_detail"]("603", "movie")
    movie_legacy = utils["scrape_result_to_legacy"](
        scrapers["TMDBScraper"]("movie").normalize_result(movie_detail), exact=True
    )
    affected_movie = await _apply_scraped_data("The Matrix (1999)", movie_legacy, media_root)
    movie_row = await _dump_apply_row(db, "/media/golden-apply/The Matrix (1999)/The.Matrix.1999.mkv")

    tv_detail = await tmdb["fetch_tmdb_detail"]("1399", "tv")
    tv_legacy = utils["scrape_result_to_legacy"](
        scrapers["TMDBScraper"]("tv").normalize_result(tv_detail), exact=True
    )
    affected_tv = await _apply_scraped_data("Show", tv_legacy, media_root)
    tv_row = await _dump_apply_row(db, "/media/golden-apply/Show/Season 1/Show.S01E01.mkv")

    # replace=True wipes episode_overview / episode_still_local and every column
    await db.execute(
        "UPDATE movies SET episode_overview='old overview', episode_still_local='/x.jpg', pending_review=1 WHERE path=?",
        ("/media/golden-apply/The Matrix (1999)/The.Matrix.1999.mkv",),
    )
    await db.commit()
    affected_replace = await _apply_scraped_data("The Matrix (1999)", movie_legacy, media_root, replace=True)
    replaced_row = await _dump_apply_row(db, "/media/golden-apply/The Matrix (1999)/The.Matrix.1999.mkv")

    # merge (replace=False) must not clear anything
    await _apply_scraped_data("The Matrix (1999)", {"title": "", "cast": [], "crew": []}, media_root, replace=False)
    merged_row = await _dump_apply_row(db, "/media/golden-apply/The Matrix (1999)/The.Matrix.1999.mkv")

    return {
        "schema": SCHEMA_VERSION,
        "media_root": media_root,
        "movie": {"affected": affected_movie, "row": movie_row},
        "tv": {"affected": affected_tv, "row": tv_row},
        "replace_true": {"affected": affected_replace, "row": replaced_row},
        "merge_empty_payload": {"row": merged_row},
        "notes": {
            "fanart_local": "backdrop_url lands in fanart_local, not in a backdrop column (scanner.py:318)",
            "cover_local": "downloaded inside the same transaction (scanner.py:477-498) -> DIFF-008 moves it out",
            "cover_local_key": "md5(url)[:16] (scanner.py:480)",
            "episode_columns": "replace=True forces episode_overview and episode_still_local to NULL (scanner.py:365-367)",
            "pending_review": "replace=True does not touch pending_review; only the relaxed-accept branch sets it",
            "row_scope": "(folder_levels=? OR folder_levels LIKE ?) AND media_root=? AND NOT special (scanner.py:422-435)",
        },
    }


async def _dump_apply_row(db, path: str) -> dict:
    cur = await db.execute("SELECT * FROM movies WHERE path=?", (path,))
    row = await cur.fetchone()
    if row is None:
        return {}
    keys = [
        "title", "original_title", "overview", "actress", "release_date", "duration",
        "javdb_url", "javdb_score", "javdb_likes", "javdb_thumbnails",
        "cover_local", "cover_remote", "fanart_local",
        "tmdb_id", "tmdb_type", "tmdb_season", "tmdb_episode",
        "episode_title", "episode_overview", "episode_still", "episode_still_local",
        "scraper_source", "source_id", "bangumi_id", "javdb_id",
        "genre", "keywords", "studios", "tagline", "status", "content_rating",
        "pending_review",
    ]
    out = {}
    for key in keys:
        value = row[key]
        if key in ("cast", "crew", "scraper_raw"):
            continue
        out[key] = value
    out["cast_count"] = len(json.loads(row["cast"] or "[]"))
    out["crew_count"] = len(json.loads(row["crew"] or "[]"))
    out["scraper_raw"] = _truncate(row["scraper_raw"] or "")
    out["cover_local"] = _truncate(row["cover_local"] or "", limit=64)
    return out


# ── section: two legacy-dict producers ─────────────────────────────────────


async def build_auto_path_section(tmdb: dict, scrapers: dict, utils: dict) -> dict:
    """``scrape_result_to_legacy`` vs ``_tmdb_scrape_data`` — two different field sets.

    ``tmdb_movie`` / ``tmdb_tv`` produce their legacy dict through
    ``scrape_result_to_legacy`` (13 more keys), while the ``auto`` scraper's
    IMDB-id and ``[tmdbid=]`` paths produce it through
    ``auto_scraper._tmdb_scrape_data``. With ``replace=True`` the missing keys
    become ``""`` in ``_apply_scraped_data`` and therefore **clear** those
    columns.
    """
    from app.scrapers.auto_scraper import _tmdb_scrape_data

    cases = []
    for label, source_id, media_type in [("movie_603", "603", "movie"), ("tv_1399", "1399", "tv")]:
        detail = await tmdb["fetch_tmdb_detail"](source_id, media_type)
        via_utils = utils["scrape_result_to_legacy"](
            scrapers["TMDBScraper"](media_type).normalize_result(detail), exact=True
        )
        via_auto = _tmdb_scrape_data(detail, source_id, media_type, exact=True)
        missing = sorted(set(via_utils) - set(via_auto))
        extra = sorted(set(via_auto) - set(via_utils))
        # keys whose value is non-empty in utils -> cleared when auto is used with replace=True
        cleared = sorted(k for k in missing if via_utils.get(k) not in (None, "", [], {}))
        cases.append(
            {
                "case": label,
                "keys_only_in_utils": missing,
                "keys_only_in_auto": extra,
                "missing_key_count": len(missing),
                "cleared_on_replace": [{"field": k, "utils_value": via_utils[k]} for k in cleared],
                "cleared_field_count": len(cleared),
                "shared_values": {
                    k: _truncate(via_utils[k]) if k == "scraper_raw" else via_utils[k]
                    for k in sorted(set(via_utils) & set(via_auto))
                    if k not in ("_raw", "cast", "crew")
                },
                "cast_count": {"utils": len(via_utils.get("cast") or []), "auto": len(via_auto.get("cast") or [])},
                "crew_count": {"utils": len(via_utils.get("crew") or []), "auto": len(via_auto.get("crew") or [])},
            }
        )

    return {
        "schema": SCHEMA_VERSION,
        "paths": {
            "scrape_result_to_legacy": "backend/app/scrapers/utils.py:53 — used by tmdb_movie / tmdb_tv / tmdb_collection / bangumi",
            "auto_tmdb_scrape_data": "backend/app/scrapers/auto_scraper.py:180 — used by the auto scraper's IMDB-id and [tmdbid=] paths",
        },
        "cases": cases,
        "consequence": "with replace=True (rescrape / manual apply) every key absent from the auto dict is written as '' by _apply_scraped_data, i.e. genre/studios/tagline/status/content_rating/javdb_thumbnails get cleared",
    }


# ── section: replay coverage report ─────────────────────────────────────────


def _classify_miss(key: str) -> str:
    if "image.tmdb.org" in key:
        return "image_cdn_soft"  # swallowed by fetch_safe_image -> returns None
    if "/season/" in key and "/episode/" in key:
        return "api_hard_episode"
    if "/season/" in key:
        return "api_hard_season"
    if "/search/" in key:
        return "api_hard_search"
    return "api_hard_other"


def build_a4_query_hit_rate() -> dict:
    """How many TMDB requests the A4 fixture tree would derive, and how many hit.

    A5's lesson: the A7 recordings were captured against a fixed id set, while
    the A4 fixture tree derives *search queries from folder names* and *season
    numbers from directory names*. This section measures that gap instead of
    assuming it away.
    """
    from app.title_match import build_search_queries, clean_search_title, is_season_folder

    from upstream_replay import Tape, replay_key

    tape = Tape()
    manifest = json.loads((REPO_ROOT / "fixtures" / "media" / "MANIFEST.json").read_text(encoding="utf-8"))
    files = list(manifest["coverage"]["encode:h264+aac"])

    folders: dict[str, str] = {}
    for rel in files:
        parts = rel.split("/")
        folder = parts[-2] if len(parts) >= 2 else ""
        name = folder
        if is_season_folder(folder) and len(parts) >= 3:
            name = parts[-3]
        folders[folder] = name

    attempts = []
    for folder, search_name in sorted(folders.items()):
        if not search_name:
            continue
        clean = clean_search_title(search_name, [search_name, folder])
        queries = build_search_queries(clean, [search_name, folder, "", ""])
        query = queries[0] if queries else clean
        for media_type in ("movie", "tv"):
            key = replay_key(
                "GET",
                f"https://api.themoviedb.org/3/search/{media_type}",
                {"query": query, "language": "zh-CN"},
            )
            attempts.append(
                {
                    "folder_levels": folder,
                    "search_name": search_name,
                    "clean_title": clean,
                    "query": query,
                    "media_type": media_type,
                    "replay_key": key,
                    "hit": key in tape,
                }
            )

    hits = sum(1 for a in attempts if a["hit"])
    return {
        "schema": SCHEMA_VERSION,
        "method": "derive clean_search_title + build_search_queries exactly like scanner.process_folder, then look the URL up in the tape",
        "fixture_tree": "fixtures/media/MANIFEST.json coverage['encode:h264+aac'] (A4)",
        "folders": len(folders),
        "attempts": len(attempts),
        "hits": hits,
        "hit_rate": (hits / len(attempts)) if attempts else None,
        "misses": sorted({a["replay_key"] for a in attempts if not a["hit"]}),
        "verdict": (
            "0% — the A7 tape has no recording for any folder-name-derived search. "
            "The TMDB golden therefore pins the *search pipeline* (query building, matching, "
            "relaxed accept, alias fallback) through unit-level drivers, and pins the "
            "*network surface* only for the recorded ids (movie/603, tv/1399, collection/2344, person/6384)."
        ),
    }


def build_replay_section(tape, misses: list[str], hits: list[str]) -> dict:
    manifest = json.loads((REPO_ROOT / "fixtures" / "upstream" / "MANIFEST.json").read_text(encoding="utf-8"))
    tmdb_source = manifest["sources"]["tmdb"]
    unique_misses = sorted(set(misses))
    # sorted() everywhere a set reaches the output: Python set iteration order
    # is hash-seeded and would make two runs differ.
    api_hits = sorted(h for h in set(hits) if "api.themoviedb.org" in h)
    api_misses = [m for m in unique_misses if "api.themoviedb.org" in m]
    return {
        "schema": SCHEMA_VERSION,
        "tape_records_total": len(tape),
        "tmdb_recordings": tmdb_source["recordings"],
        "tmdb_capabilities": tmdb_source["capabilities"],
        "hits": len(hits),
        "unique_hits": len(set(hits)),
        "unique_api_hits": len(api_hits),
        "misses_total": len(misses),
        "unique_misses": unique_misses,
        "miss_classification": {m: _classify_miss(m) for m in unique_misses},
        "api_hit_rate": (len(api_hits) / (len(api_hits) + len(api_misses))) if (api_hits or api_misses) else None,
        "api_hits": api_hits,
        "coverage_notes": [
            "movie/603, tv/1399, collection/2344, person/6384 and tv/1399/season/1 are fully recorded",
            "tv/1399/season/2 and /season/0 are NOT recorded → these are the exact misses that drive the auto season-merge path",
            "tv/1399/season/1/episode/2 and /episode/3 are NOT recorded → the direct matcher writes episode fields but not per-episode credits for them",
            "image.tmdb.org only records w500/w1280/w185; the w300 stills are soft misses swallowed by fetch_safe_image (episode_still_local stays NULL)",
            "movie/999999999 404 is recorded with the bare URL (no append_to_response), so the frozen code misses it and returns None through its own exception handler",
            "title search for the A4 fixture folder names is NOT recorded (the tape only has Dune / 千与千寻 / The Matrix collection)",
        ],
    }


# ── main ────────────────────────────────────────────────────────────────────


async def _run_async(args) -> dict:
    _load_environment()

    import upstream_replay
    from app.database import close_db_pool, init_db

    # the tape is loaded before installing the transport so a broken recording
    # fails loudly instead of silently degrading to the network
    tape = upstream_replay.Tape()
    upstream_replay.guard_offline()
    upstream_replay.install_on_httpx(tape, allow_live=False)

    import app.tmdb as tmdb_mod
    import app.database as database_mod
    from app.scrapers import utils as utils_mod
    from app.scrapers.tmdb_scraper import TMDBScraper
    from app.scrapers.tmdb_collection_scraper import TMDBCollectionScraper

    tmdb = {
        "TMDB_BASE": tmdb_mod.TMDB_BASE,
        "IMAGE_BASE": tmdb_mod.IMAGE_BASE,
        "_get_tmdb_headers": tmdb_mod._get_tmdb_headers,
        "_has_tmdb_auth": tmdb_mod._has_tmdb_auth,
        "search_tmdb": tmdb_mod.search_tmdb,
        "search_tmdb_collections": tmdb_mod.search_tmdb_collections,
        "fetch_tmdb_detail": tmdb_mod.fetch_tmdb_detail,
        "fetch_tmdb_collection_detail": tmdb_mod.fetch_tmdb_collection_detail,
        "fetch_tmdb_by_id": tmdb_mod.fetch_tmdb_by_id,
        "fetch_tmdb_by_imdb_id": tmdb_mod.fetch_tmdb_by_imdb_id,
        "fetch_tv_season": tmdb_mod.fetch_tv_season,
        "fetch_tv_episode": tmdb_mod.fetch_tv_episode,
        "fetch_tmdb_images": tmdb_mod.fetch_tmdb_images,
        "fetch_tmdb_videos": tmdb_mod.fetch_tmdb_videos,
        "fetch_person_detail": tmdb_mod.fetch_person_detail,
        "fetch_person_credits": tmdb_mod.fetch_person_credits,
        "fetch_person_images": tmdb_mod.fetch_person_images,
        "fetch_tmdb_reviews": tmdb_mod.fetch_tmdb_reviews,
        "fetch_tmdb_keywords": tmdb_mod.fetch_tmdb_keywords,
        "fetch_release_dates": tmdb_mod.fetch_release_dates,
        "fetch_season_images": tmdb_mod.fetch_season_images,
        "fetch_episode_images": tmdb_mod.fetch_episode_images,
        "match_episodes_in_folder": tmdb_mod.match_episodes_in_folder,
    }
    database = {
        "get_db": database_mod.get_db,
        "_is_empty_scraper_cache_payload": database_mod._is_empty_scraper_cache_payload,
    }
    scrapers = {"TMDBScraper": TMDBScraper, "TMDBCollectionScraper": TMDBCollectionScraper}
    utils = {"scrape_result_to_legacy": utils_mod.scrape_result_to_legacy}

    await init_db()
    try:
        sections = {}
        sections["tmdb.transport.json"] = build_transport_section(tmdb)
        sections["tmdb.cache.json"] = await build_cache_section(tmdb, database)
        sections["tmdb.search.json"] = await build_search_section(tmdb)
        sections["tmdb.detail.json"] = await build_detail_section(tmdb, scrapers, utils)
        sections["tmdb.collection.json"] = await build_collection_section(tmdb, scrapers, utils)
        sections["tmdb.season.json"] = await build_season_section(tmdb)
        sections["tmdb.season_merge.json"] = await build_season_merge_section(tmdb, database)
        sections["tmdb.extras.json"] = await build_extras_section(tmdb)
        sections["tmdb.logo.json"] = await build_logo_section(tmdb)
        sections["tmdb.chain.json"] = build_chain_section()
        sections["tmdb.apply_fields.json"] = build_apply_fields_section()
        sections["tmdb.auto_path.json"] = await build_auto_path_section(tmdb, scrapers, utils)
        sections["tmdb.apply_write.json"] = await build_apply_write_section(tmdb, database, scrapers, utils)
        sections["tmdb.replay.json"] = build_replay_section(tape, list(tape.misses), list(tape.hits))
        sections["tmdb.a4_query_hitrate.json"] = build_a4_query_hit_rate()
    finally:
        # mandatory: the aiosqlite connection must never leak (B 车道验收要求)
        await close_db_pool()

    return sections


def _write_outputs(sections: dict, out_dir: Path) -> tuple[dict[str, str], str]:
    outputs = {}
    for file_name in sorted(sections):
        outputs[file_name] = _write_json(out_dir / file_name, sections[file_name])
    combined = "".join(f"{name} {digest}\n" for name, digest in sorted(outputs.items()))
    return outputs, _sha256_bytes(combined.encode("utf-8"))


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", required=True, help="output directory")
    parser.add_argument("--keep-data-dir", action="store_true", help="keep the temporary DATA_DIR for debugging")
    args = parser.parse_args(argv)

    data_dir = os.environ.get("DATA_DIR")
    created_data_dir = data_dir
    if not data_dir:
        created_data_dir = None
    try:
        sections = asyncio.run(_run_async(args))
    finally:
        if created_data_dir and not args.keep_data_dir:
            shutil.rmtree(created_data_dir, ignore_errors=True)

    out_dir = Path(args.out)
    out_dir.mkdir(parents=True, exist_ok=True)
    outputs, aggregate = _write_outputs(sections, out_dir)

    source_hashes = {rel: _sha256_file(python_source.file(rel)) for rel in SOURCE_FILES}
    try:
        python_version = subprocess.run(
            [sys.executable, "--version"], capture_output=True, text=True, check=False
        ).stdout.strip()
    except OSError:  # pragma: no cover - defensive
        python_version = f"{sys.version_info.major}.{sys.version_info.minor}"

    replay = sections["tmdb.replay.json"]
    manifest = {
        "schema": SCHEMA_VERSION,
        "topic": "tmdb",
        "task_card": "B4",
        "baseline_commit": BASELINE_COMMIT,
        "generator": "tools/golden/tmdb.py",
        "python_version": python_version,
        "python_isolated": bool(sys.flags.isolated),
        "tz": os.environ.get("TZ"),
        "offline": os.environ.get("MT_NET_OFFLINE"),
        "upstream_tape": "fixtures/upstream/tape.jsonl",
        "replay": {
            "hits": replay["hits"],
            "unique_hits": replay["unique_hits"],
            "misses_total": replay["misses_total"],
            "unique_misses": replay["unique_misses"],
        },
        "source_sha256": source_hashes,
        "outputs": outputs,
        "aggregate_sha256": aggregate,
    }
    _write_json(out_dir / "MANIFEST.json", manifest)

    print(f"outputs: {len(outputs)} files in {out_dir}")
    print(f"aggregate-sha256 {aggregate}")
    for name, digest in sorted(outputs.items()):
        print(f"  {digest}  {name}")
    print(f"replay hits={replay['hits']} unique_misses={replay['misses_total']}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
