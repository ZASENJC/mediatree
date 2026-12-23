#!/usr/bin/env python3.11
"""B5 golden generator: Bangumi and Javdatabase data sources.

Runs the **frozen** Python implementation of

  * ``backend/app/bangumi.py``                     (178 lines)
  * ``backend/app/javdb.py``                       (385 lines)
  * ``backend/app/scrapers/bangumi_scraper.py``    (249 lines)
  * ``backend/app/scrapers/javdatabase_scraper.py``(165 lines)
  * ``backend/app/scrapers/utils.py`` (``scrape_result_to_legacy``)

entirely offline against ``fixtures/upstream/`` (A7 recordings, replayed through
``tools/golden/upstream_replay.py``) and writes deterministic JSON per section
plus a ``MANIFEST.json``.

Usage
-----
    MT_PARITY_PYTHON=../mediatree-python MT_NET_OFFLINE=1 TZ=UTC python3.11 -I \
        tools/golden/bangumi_javdb.py --out fixtures/golden/bangumi_javdb/

Design rules (08-verification.md §3):

* **no network**: ``MT_NET_OFFLINE=1`` is required; ``guard_offline()`` replaces
  ``socket.connect`` and ``install_on_httpx()`` routes every client through the
  tape. A request that is not in the tape raises ``OfflineMissError``; the
  frozen modules swallow it with their broad ``except Exception`` handlers, so
  the *attempt* is recorded in the scenario's ``requests`` array and the call
  degrades to ``None`` / ``[]`` exactly as it would on a flaky upstream. That
  array is part of the golden: the Rust port must issue the same requests in
  the same order.
* **no wall clock in the output**: ``datetime('now')`` derived columns are
  reduced to booleans, shapes or sha256; the rate-limiter section drives
  ``javdb._rate_limit`` with a fake monotonic clock so the *algorithm* is
  goldened instead of real timings.
* **no dependence on iteration order**: every collection that reaches the JSON
  is either an ordered source (upstream JSON arrays, document order) or sorted.
* output written with ``sort_keys=True``, UTF-8, ``\\n``, so two runs are
  byte-identical.

Every scenario starts from a cold scraper cache (``scraper_cache`` and
``javdb_cache`` are emptied) so the recorded request sequence does not depend on
scenario order; warm-cache behaviour has its own dedicated section.
"""

from __future__ import annotations

import argparse
import asyncio
import hashlib
import json
import os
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
GOLDEN_TOOLS = REPO_ROOT / "tools" / "golden"
UPSTREAM_DIR = REPO_ROOT / "fixtures" / "upstream"

SCHEMA_VERSION = "mediatree.golden.bangumi_javdb/1"
TOPIC = "bangumi_javdb"
TASK_CARD = "B5"

# Source files whose sha256 goes into MANIFEST.json: a python-drift change to any
# of them invalidates the golden files.
SOURCE_FILES = [
    "backend/app/bangumi.py",
    "backend/app/javdb.py",
    "backend/app/scrapers/base.py",
    "backend/app/scrapers/utils.py",
    "backend/app/scrapers/bangumi_scraper.py",
    "backend/app/scrapers/javdatabase_scraper.py",
    "backend/app/scraper_cache_policy.py",
    "backend/app/config.py",
    "backend/app/db/migrations.py",
    "tools/golden/upstream_replay.py",
]

# The 31 fields of the WIT ``apply-fields`` record (03-contracts.md §8), in
# declaration order. Kept here so the projection below cannot silently drift.
APPLY_FIELDS = [
    "title",
    "original-title",
    "overview",
    "actress",
    "release-date",
    "duration",
    "javdb-url",
    "javdb-score",
    "javdb-likes",
    "javdb-thumbnails",
    "cover-remote",
    "backdrop-url",
    "tmdb-id",
    "tmdb-type",
    "tmdb-season",
    "tmdb-episode",
    "episode-title",
    "episode-still",
    "scraper-source",
    "source-id",
    "bangumi-id",
    "javdb-id",
    "scraper-raw",
    "cast",
    "crew",
    "genre",
    "keywords",
    "studios",
    "tagline",
    "status",
    "content-rating",
]


# ── small helpers ───────────────────────────────────────────────────────────


def _sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def _sha256_file(path: Path) -> str:
    return _sha256_bytes(path.read_bytes())


def _sha256_json(payload) -> str:
    """sha256 of the canonical JSON encoding used for embedded raw payloads."""
    text = json.dumps(payload, ensure_ascii=False, sort_keys=True, separators=(",", ":"))
    return _sha256_bytes(text.encode("utf-8"))


def _write_json(path: Path, payload) -> str:
    text = json.dumps(payload, ensure_ascii=False, indent=1, sort_keys=True)
    data = (text + "\n").encode("utf-8")
    path.parent.mkdir(parents=True, exist_ok=True)
    with open(path, "wb") as handle:
        handle.write(data)
    return _sha256_bytes(data)


def _opt(value):
    """Normalise "" / [] / {} to None so the golden distinguishes "absent" from
    "present but empty" the same way the WIT ``option<...>`` fields do.

    ``cast`` / ``crew`` / ``studios`` are lists in the WIT record, so they keep
    their (possibly empty) list identity and are handled separately.
    """
    if value is None:
        return None
    if isinstance(value, str) and value == "":
        return None
    return value


def _requests_snapshot(requests):
    """Strip nothing: the method + URL + status is already deterministic."""
    return list(requests)


# ── apply-fields projection ─────────────────────────────────────────────────
#
# The projection below is the *only* place B5 decides what a plugin returns
# across the WIT boundary. It is a pure relabeling of
# ``scrapers/utils.py:scrape_result_to_legacy`` (the dict that
# ``scanner._apply_scraped_data`` consumes) onto the 31 ``apply-fields`` names,
# with exactly three documented transformations:
#
#   1. snake_case → kebab-case for the staff record (``person_id`` →
#      ``person-id``, ``profile_path`` → ``profile-path``).
#   2. ``studios``: the legacy dict stores ``", ".join(result.studios)``
#      (utils.py:105). The WIT record is ``list<string>``, so the golden records
#      the *list* from the ScrapeResult and asserts that re-joining it with
#      ``", "`` reproduces the legacy string byte for byte.
#   3. ``""`` / missing → ``null`` (``option<...>``), except for the three
#      list-typed fields which stay ``[]``.
#
# Everything else is a straight rename, so the Rust plugin can be written against
# the legacy values without guessing.


def _project_staff(items):
    out = []
    for item in items or []:
        out.append(
            {
                "name": item.get("name") or "",
                "role": _opt(item.get("role")),
                "job": _opt(item.get("job")),
                "department": _opt(item.get("department")),
                "person-id": _opt(item.get("person_id")),
                "profile-path": _opt(item.get("profile_path")),
                "source": _opt(item.get("source")),
            }
        )
    return out


def apply_fields_from_legacy(legacy: dict, studios_list: list[str]) -> dict:
    joined = ", ".join(studios_list) if studios_list else ""
    assert joined == (legacy.get("studios") or ""), (
        "studios round-trip mismatch: "
        f"list={studios_list!r} joined={joined!r} legacy={legacy.get('studios')!r}"
    )
    fields = {
        "title": _opt(legacy.get("title")),
        "original-title": _opt(legacy.get("original_title")),
        "overview": _opt(legacy.get("overview")),
        "actress": _opt(legacy.get("actress")),
        "release-date": _opt(legacy.get("release_date")),
        "duration": legacy.get("duration"),
        "javdb-url": _opt(legacy.get("javdb_url")),
        "javdb-score": legacy.get("javdb_score"),
        "javdb-likes": legacy.get("javdb_likes"),
        "javdb-thumbnails": _opt(legacy.get("javdb_thumbnails")),
        "cover-remote": _opt(legacy.get("cover_remote")),
        "backdrop-url": _opt(legacy.get("backdrop_url")),
        "tmdb-id": legacy.get("tmdb_id"),
        "tmdb-type": _opt(legacy.get("tmdb_type")),
        "tmdb-season": legacy.get("tmdb_season"),
        "tmdb-episode": legacy.get("tmdb_episode"),
        "episode-title": _opt(legacy.get("episode_title")),
        "episode-still": _opt(legacy.get("episode_still")),
        "scraper-source": _opt(legacy.get("scraper_source")),
        "source-id": _opt(legacy.get("source_id")),
        "bangumi-id": _opt(legacy.get("bangumi_id")),
        "javdb-id": _opt(legacy.get("javdb_id")),
        "scraper-raw": _opt(legacy.get("scraper_raw")),
        "cast": _project_staff(legacy.get("cast")),
        "crew": _project_staff(legacy.get("crew")),
        "genre": _opt(legacy.get("genre")),
        "keywords": _opt(legacy.get("keywords")),
        "studios": list(studios_list),
        "tagline": _opt(legacy.get("tagline")),
        "status": _opt(legacy.get("status")),
        "content-rating": _opt(legacy.get("content_rating")),
    }
    assert list(fields) == APPLY_FIELDS, "apply-fields projection drifted"
    return fields


def filled_field_summary(fields: dict) -> dict:
    """Which of the 31 slots actually carry data (implementers' checklist)."""
    filled = []
    empty = []
    for name in APPLY_FIELDS:
        value = fields.get(name)
        has_value = False
        if isinstance(value, list):
            has_value = len(value) > 0
        elif value is not None:
            has_value = True
        (filled if has_value else empty).append(name)
    return {
        "filled": filled,
        "filled_count": len(filled),
        "empty": empty,
        "empty_count": len(empty),
        "total": len(APPLY_FIELDS),
    }


# ── frozen-environment bootstrap ────────────────────────────────────────────


class Harness:
    """Offline harness: tape + tracer + temp database."""

    def __init__(self):
        self.tmpdir = tempfile.mkdtemp(prefix="b5-golden-")
        os.environ["DATA_DIR"] = self.tmpdir
        os.environ["MT_NET_OFFLINE"] = "1"
        if str(BACKEND_DIR) not in sys.path:
            sys.path.insert(0, str(BACKEND_DIR))
        if str(GOLDEN_TOOLS) not in sys.path:
            sys.path.insert(0, str(GOLDEN_TOOLS))

        import upstream_replay  # noqa: PLC0415 - after sys.path setup

        self.upstream_replay = upstream_replay
        self.tape = upstream_replay.Tape()
        upstream_replay.guard_offline()

        # Trace every replay lookup *before* installing the transport wrapper so
        # the recorded list is per-scenario resettable.
        self.requests: list[dict] = []
        tracer = self

        original = upstream_replay.ReplayTransport.handle_request

        def traced(transport_self, request):
            url = str(request.url)
            rec = tracer.tape.lookup(request.method, url)
            tracer.requests.append(
                {
                    "method": request.method,
                    "url": url,
                    "status": None if rec is None else rec.status,
                    "hit": rec is not None,
                }
            )
            return original(transport_self, request)

        upstream_replay.ReplayTransport.handle_request = traced
        upstream_replay.install_on_httpx(self.tape, allow_live=False)

        import app.bangumi as bangumi  # noqa: PLC0415
        import app.javdb as javdb  # noqa: PLC0415
        import app.scrapers.bangumi_scraper as bangumi_scraper  # noqa: PLC0415
        import app.scrapers.javdatabase_scraper as javdb_scraper  # noqa: PLC0415
        import app.scrapers.utils as scraper_utils  # noqa: PLC0415
        import app.scrapers.registry as registry  # noqa: PLC0415

        self.bangumi = bangumi
        self.javdb = javdb
        self.bangumi_scraper = bangumi_scraper
        self.javdb_scraper = javdb_scraper
        self.scraper_utils = scraper_utils
        self.registry = registry
        self.db = None

    async def start(self):
        from app.database import init_db  # noqa: PLC0415

        await init_db()
        from app.database import get_db  # noqa: PLC0415

        self.db = await get_db()

    async def close(self):
        from app.database import close_db_pool  # noqa: PLC0415

        await close_db_pool()

    async def reset_caches(self):
        for table in ("scraper_cache", "javdb_cache"):
            await self.db.execute(f"DELETE FROM {table}")
        await self.db.commit()
        self.requests = []
        self.tape.hits = []
        self.tape.misses = []

    def begin(self):
        self.requests = []
        self.tape.hits = []
        self.tape.misses = []

    async def scraper_cache_rows(self):
        cur = await self.db.execute(
            "SELECT source, query, data FROM scraper_cache ORDER BY source, query"
        )
        rows = await cur.fetchall()
        return [
            {
                "source": row["source"],
                "query": row["query"],
                "data_sha256": _sha256_bytes(row["data"].encode("utf-8")),
                "data_bytes": len(row["data"].encode("utf-8")),
                "is_empty_payload": row["data"] in ("{}", "[]", "null"),
            }
            for row in rows
        ]

    async def junk_cache_rows(self):
        cur = await self.db.execute(
            "SELECT code, data, fetched_at FROM javdb_cache ORDER BY code"
        )
        rows = await cur.fetchall()
        return [
            {
                "code": row["code"],
                "data_sha256": _sha256_bytes(row["data"].encode("utf-8")),
                "data_bytes": len(row["data"].encode("utf-8")),
                # fetched_at is datetime('now') in UTC; record only its shape so
                # the golden stays byte-stable across runs.
                "fetched_at_shape": _shape_of_timestamp(row["fetched_at"]),
            }
            for row in rows
        ]


def _shape_of_timestamp(value) -> str:
    import re

    if value is None:
        return "null"
    text = str(value)
    if re.fullmatch(r"\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}", text):
        return "YYYY-MM-DD HH:MM:SS"
    return "other"


def _scenario(harness: Harness, name: str, note: str, result) -> dict:
    hits = sum(1 for item in harness.requests if item["hit"])
    total = len(harness.requests)
    return {
        "scenario": name,
        "note": note,
        "requests": _requests_snapshot(harness.requests),
        "request_count": total,
        "hit_count": hits,
        "miss_count": total - hits,
        "result": result,
    }


def _shape_scrape_result(result) -> dict:
    """Dataclass → JSON of the fields B5 owns (``raw`` is hashed, not inlined)."""
    if result is None:
        return None
    raw = result.raw or {}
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
        "cast": [
            {
                "name": item.name,
                "role": item.role,
                "job": item.job,
                "department": item.department,
                "person_id": item.person_id,
                "profile_path": item.profile_path,
                "source": item.source,
            }
            for item in result.cast
        ],
        "crew": [
            {
                "name": item.name,
                "role": item.role,
                "job": item.job,
                "department": item.department,
                "person_id": item.person_id,
                "profile_path": item.profile_path,
                "source": item.source,
            }
            for item in result.crew
        ],
        "studios": list(result.studios),
        "genres": list(result.genres),
        "tags": list(result.tags),
        "tmdb_id": result.tmdb_id,
        "bangumi_id": result.bangumi_id,
        "javdb_id": result.javdb_id,
        "season": result.season,
        "episode": result.episode,
        "episode_title": result.episode_title,
        "episode_still_url": result.episode_still_url,
        "raw_sha256": _sha256_json(raw),
        "raw_bytes": len(json.dumps(raw, ensure_ascii=False).encode("utf-8")),
        "raw_keys": sorted(raw.keys()),
    }


def _legacy_shape(legacy: dict) -> dict:
    """The legacy dict minus the two members the WIT boundary collapses.

    ``_raw`` duplicates ``scraper_raw`` (utils.py:101-102) and ``_exact_match``
    becomes ``resolved.exact-match`` in the WIT record, so both are listed
    separately rather than inlined.
    """
    if legacy is None:
        return None
    out = {key: value for key, value in legacy.items() if key not in ("_raw", "_exact_match")}
    out["_exact_match"] = bool(legacy.get("_exact_match"))
    out["_raw_sha256"] = _sha256_json(legacy.get("_raw") or {})
    return out


# ── section 1: Bangumi raw API layer ────────────────────────────────────────


async def bangumi_api_section(h: Harness):
    scenarios = []

    async def run(name, note, coro_factory):
        await h.reset_caches()
        h.begin()
        result = await coro_factory()
        entry = _scenario(h, name, note, result)
        # Every scenario records the cache ledger: this is how "empty results are
        # not cached" (database.py:1401-1402,1423-1426,1432-1435) is proven.
        entry["scraper_cache_rows"] = await h.scraper_cache_rows()
        return entry

    async def search_gki():
        return await h.bangumi.search_bangumi("攻壳机动队")

    async def search_gki_t2():
        return await h.bangumi.search_bangumi("攻壳机动队", bangumi_type="2")

    async def search_shirobako():
        return await h.bangumi.search_bangumi("白箱")

    async def search_miss():
        return await h.bangumi.search_bangumi("zzzz-no-such-anime-zzzz")

    async def detail_8():
        return await h.bangumi.fetch_bangumi_detail("8")

    async def detail_253():
        return await h.bangumi.fetch_bangumi_detail("253")

    async def detail_404():
        return await h.bangumi.fetch_bangumi_detail("999999999")

    for name, note, factory in [
        ("bangumi.search.攻壳机动队", "no type filter → ?responseGroup=large", search_gki),
        (
            "bangumi.search.攻壳机动队.type=2",
            "bangumi_type maps to the ?type= query key (bangumi.py:92-93)",
            search_gki_t2,
        ),
        ("bangumi.search.白箱", "first hit is a type=4 game, not the anime", search_shirobako),
        (
            "bangumi.search.zzzz-no-such-anime-zzzz",
            "upstream returns an empty list; empty results are not cached",
            search_miss,
        ),
        ("bangumi.detail.8", "Code Geass R2", detail_8),
        ("bangumi.detail.253", "攻壳机动队 1995", detail_253),
        (
            "bangumi.detail.999999999",
            "404 → HTTPStatusError branch logs and falls through to None; nothing is cached",
            detail_404,
        ),
    ]:
        scenarios.append(await run(name, note, factory))

    return {
        "schema": SCHEMA_VERSION,
        "source": "bangumi",
        "layer": "app.bangumi (raw API adapters)",
        "scenarios": scenarios,
    }


# ── section 2: Bangumi scraper layer (normalize_result → apply-fields) ───────


async def bangumi_apply_section(h: Harness):
    cases = []
    for source_id in ("8", "253"):
        await h.reset_caches()
        h.begin()
        scraper = h.registry.get_scraper("bangumi")
        result = await scraper.get_detail(source_id)
        legacy = h.scraper_utils.scrape_result_to_legacy(result, exact=False) if result else None
        studios_list = list(result.studios) if result else []
        fields = apply_fields_from_legacy(legacy, studios_list) if legacy else None
        entry = _scenario(h, f"bangumi.apply_fields.{source_id}", "detail → normalize_result → legacy → apply-fields", None)
        entry["scrape_result"] = _shape_scrape_result(result)
        entry["legacy"] = _legacy_shape(legacy)
        entry["apply_fields"] = fields
        entry["field_summary"] = filled_field_summary(fields) if fields else None
        cases.append(entry)

    # A candidate row (search layer) is what `/api/search-scrape` returns.
    await h.reset_caches()
    h.begin()
    scraper = h.registry.get_scraper("bangumi")
    candidates = await scraper.search("攻壳机动队", limit=5)
    candidate_rows = [
        {
            "source": c.source,
            "source_id": c.source_id,
            "title": c.title,
            "original_title": c.original_title,
            "year": c.year,
            "media_type": c.media_type,
            "poster_url": c.poster_url,
            "backdrop_url": c.backdrop_url,
            "overview": c.overview,
            "score": c.score,
            "raw_sha256": _sha256_json(c.raw or {}),
        }
        for c in candidates
    ]
    search_entry = _scenario(
        h,
        "bangumi.candidates.攻壳机动队",
        "ScrapeCandidate list returned by /api/search-scrape",
        candidate_rows,
    )
    search_entry["limit_hint"] = "bangumi.search returns at most 5 rows (bangumi.py:99)"

    return {
        "schema": SCHEMA_VERSION,
        "source": "bangumi",
        "layer": "app.scrapers.bangumi_scraper",
        "detail_cases": cases,
        "candidate_case": search_entry,
    }


# ── section 3: Bangumi full_scrape (within-source fallback only) ────────────


async def bangumi_full_scrape_section(h: Harness):
    """``full_scrape`` is the *within-source* chain (queries → type=6 → alias).

    The cross-source fallback (bangumi → tmdb_tv_search → tmdb_movie_search)
    lives in ``scanner.build_fallback_chain`` and is **out of B5's scope**
    (B3a). This section therefore stops at a single plugin call.
    """
    rows = []
    for name in ("攻壳机动队", "白箱", "zzzz-no-such-anime-zzzz"):
        await h.reset_caches()
        h.begin()
        scraper = h.registry.get_scraper("bangumi")
        data = await scraper.full_scrape(name, code="", candidate_names=[name], movie=None)
        entry = _scenario(h, f"bangumi.full_scrape.{name}", "within-source fallback chain", None)
        entry["legacy"] = _legacy_shape(data)
        entry["returned_none"] = data is None
        rows.append(entry)
    return {
        "schema": SCHEMA_VERSION,
        "source": "bangumi",
        "layer": "app.scrapers.bangumi_scraper.full_scrape",
        "scope_note": (
            "cross-source fallback (bangumi → tmdb_tv_search → tmdb_movie_search) is "
            "scanner.build_fallback_chain (scanner.py:212-218) and belongs to B3a"
        ),
        "scenarios": rows,
    }


# ── section 4: Javdatabase search chain ─────────────────────────────────────


async def javdb_search_section(h: Harness):
    rows = []
    for code, note in [
        ("SSIS-001", "search page → direct /movies/ssis-001/ ; 2 requests, page reused as detail"),
        (
            "ZZZZ-999",
            "end-to-end fuzzy chain: search, direct, fuzzy-direct, fuzzy-search, fuzzy-direct, fuzzy-search",
        ),
        ("ZZZZ999", "no dash → only the letter prefix variant is produced"),
        ("ZZZZ", "letters only → no variants at all"),
    ]:
        await h.reset_caches()
        h.begin()
        data = await h.javdb.search_javdb(code)
        rows.append(_scenario(h, f"javdb.search.{code}", note, data))

    # Explicit 404 probes: these are the three detail slugs A7 recorded.
    direct = []
    for slug in ("zzzz-999", "zzzz999", "zzzz"):
        h.begin()
        client = await h.javdb._get_client()
        resp = await h.javdb._limited_get(client, f"{h.javdb.settings.javdb_base_url}/movies/{slug}/")
        direct.append(
            _scenario(
                h,
                f"javdb.direct.{slug}",
                "detail page probe used by the fuzzy fallback (status + size gate)",
                {
                    "status": resp.status_code,
                    "body_len": len(resp.text),
                    "passes_size_gate": bool(resp.status_code == 200 and len(resp.text) > 5000),
                },
            )
        )

    return {
        "schema": SCHEMA_VERSION,
        "source": "javdatabase",
        "layer": "app.javdb.search_javdb",
        "scenarios": rows,
        "direct_probes": direct,
    }


# ── section 5: Javdatabase scraper layer + apply-fields ─────────────────────


async def javdb_apply_section(h: Harness):
    cases = []
    for source_id in ("SSIS-001",):
        await h.reset_caches()
        h.begin()
        scraper = h.registry.get_scraper("javdatabase")
        result = await scraper.get_detail(source_id)
        legacy = h.scraper_utils.scrape_result_to_legacy(result, exact=True) if result else None
        studios_list = list(result.studios) if result else []
        fields = apply_fields_from_legacy(legacy, studios_list) if legacy else None
        entry = _scenario(h, f"javdb.apply_fields.{source_id}", "detail → normalize_result → legacy → apply-fields", None)
        entry["scrape_result"] = _shape_scrape_result(result)
        entry["legacy"] = _legacy_shape(legacy)
        entry["apply_fields"] = fields
        entry["field_summary"] = filled_field_summary(fields) if fields else None
        cases.append(entry)

    # Missing title → normalize_result is not reached at all.
    await h.reset_caches()
    h.begin()
    scraper = h.registry.get_scraper("javdatabase")
    missing = await scraper.get_detail("ZZZZ-999")
    cases.append(
        _scenario(
            h,
            "javdb.apply_fields.ZZZZ-999",
            "no detail page → get_detail returns None, so no apply-fields are produced",
            {"scrape_result": _shape_scrape_result(missing), "apply_fields": None},
        )
    )

    # The candidate row (one row at most: the scraper never returns a list).
    await h.reset_caches()
    h.begin()
    candidates = await scraper.search("SSIS-001")
    candidate_rows = [
        {
            "source": c.source,
            "source_id": c.source_id,
            "title": c.title,
            "original_title": c.original_title,
            "year": c.year,
            "media_type": c.media_type,
            "poster_url": c.poster_url,
            "backdrop_url": c.backdrop_url,
            "overview": c.overview,
            "score": c.score,
            "raw_keys": sorted((c.raw or {}).keys()),
        }
        for c in candidates
    ]
    search_entry = _scenario(
        h,
        "javdb.candidates.SSIS-001",
        "search() wraps get_detail() and yields exactly one candidate (javdatabase_scraper.py:26-42)",
        candidate_rows,
    )

    return {
        "schema": SCHEMA_VERSION,
        "source": "javdatabase",
        "layer": "app.scrapers.javdatabase_scraper",
        "detail_cases": cases,
        "candidate_case": search_entry,
    }


# ── section 6: Javdatabase full_scrape + explicit-code gate ─────────────────


def _local_metadata(**kwargs) -> str:
    return json.dumps(kwargs, ensure_ascii=False)


async def javdb_full_scrape_section(h: Harness):
    rows = []

    async def run(name, note, code, movie):
        await h.reset_caches()
        h.begin()
        scraper = h.registry.get_scraper("javdatabase")
        raised = None
        try:
            data = await scraper.full_scrape(
                code or name, code=code, candidate_names=[code or name], movie=movie
            )
        except Exception as exc:  # noqa: BLE001 - the golden records the defect
            data = None
            raised = f"{type(exc).__name__}: {exc}"
        entry = _scenario(h, name, note, None)
        entry["legacy"] = _legacy_shape(data)
        entry["returned_none"] = data is None
        entry["raised"] = raised
        rows.append(entry)

    await run(
        "javdb.full_scrape.SSIS-001",
        "movie=None → _explicit_jav_code_flag is None → the gate passes",
        "SSIS-001",
        None,
    )
    await run(
        "javdb.full_scrape.ZZZZ-999",
        "no page anywhere → None after the whole fuzzy chain",
        "ZZZZ-999",
        None,
    )
    await run(
        "javdb.full_scrape.gate.explicit_true",
        "local_metadata.jav_code_explicit=true → gate passes",
        "SSIS-001",
        {"local_metadata": _local_metadata(jav_code_explicit=True)},
    )
    await run(
        "javdb.full_scrape.gate.explicit_false",
        "local_metadata.jav_code_explicit=false → returns None with ZERO requests",
        "SSIS-001",
        {"local_metadata": _local_metadata(jav_code_explicit=False)},
    )
    await run(
        "javdb.full_scrape.gate.missing_key",
        "local_metadata present but no jav_code_explicit → flag None → gate passes",
        "SSIS-001",
        {"local_metadata": _local_metadata(nfo={"title": "x"})},
    )
    await run(
        "javdb.full_scrape.gate.not_a_bool",
        "jav_code_explicit='yes' (not a bool) → flag None → gate passes",
        "SSIS-001",
        {"local_metadata": _local_metadata(jav_code_explicit="yes")},
    )
    await run(
        "javdb.full_scrape.gate.corrupt_json",
        "local_metadata is not valid JSON → flag None → gate passes",
        "SSIS-001",
        {"local_metadata": "{not-json"},
    )
    await run(
        "javdb.full_scrape.gate.dict_metadata",
        "local_metadata already a dict → same extraction path",
        "SSIS-001",
        {"local_metadata": {"jav_code_explicit": False}},
    )
    await run(
        "javdb.full_scrape.gate.non_object_json",
        "local_metadata parses to a list/number/null → AttributeError propagates out of "
        "full_scrape (scanner.process_folder catches it, so the folder is silently failed)",
        "SSIS-001",
        {"local_metadata": "[]"},
    )

    return {
        "schema": SCHEMA_VERSION,
        "source": "javdatabase",
        "layer": "app.scrapers.javdatabase_scraper.full_scrape",
        "gate_source": "javdatabase_scraper.py:71-72,151-165",
        "scenarios": rows,
    }


# ── section 7: Javdatabase pure helpers ─────────────────────────────────────


VARIANT_CORPUS = [
    "SSIS-001",
    "ssis-001",
    "SSIS001",
    "SSIS",
    "ZZZZ-999",
    "ZZZZ999",
    "ABP-123",
    "A-1",
    "A1-2",
    "AB-12",
    "ABCD-1234",
    "IPX-001-C",
    "ABP--123",
    "ABP-123-456",
    "-123",
    "123",
    "  SSIS-001  ",
    "ssis‐001",  # U+2010 hyphen, not ASCII '-'
    "MIDE-001",
    "x264",
    "",
]


def javdb_pure_section(h: Harness):
    variants = []
    for code in VARIANT_CORPUS:
        variants.append({"input": code, "variants": h.javdb._jav_code_variants(code)})

    clean_html = []
    for fragment in [
        "",
        "plain text",
        "a &amp; b",
        "<b>bold</b> and <i>italic</i>",
        "<a href='/x'>link</a>  text",
        "line1<br>line2",
        "   spaced   out   ",
        "中文 <span>混排</span> 结束",
        "&lt;not-a-tag&gt;",
        "a\n\nb\tc",
    ]:
        clean_html.append(
            {
                "input": fragment,
                "bangumi._clean_html": h.bangumi._clean_html(fragment),
                "javdb._clean_html_text": h.javdb._clean_html_text(fragment),
            }
        )

    return {
        "schema": SCHEMA_VERSION,
        "variants": {
            "function": "javdb._jav_code_variants (javdb.py:211-232)",
            "rule": (
                "normalized = code.upper().strip(); "
                "v1 = normalized.replace('-','') when '-' in normalized and != normalized; "
                "v2 = re.match(r'^([A-Z]+)', normalized) prefix when len>=2 and != normalized; "
                "order = [v1, v2]"
            ),
            "corpus": variants,
        },
        "clean_html": {
            "note": "bangumi._clean_html (bangumi.py:31-37) unescapes FIRST then strips tags; "
            "javdb._clean_html_text (javdb.py:18-21) strips tags FIRST then unescapes.",
            "corpus": clean_html,
        },
    }


# ── section 8: Javdatabase page parser ──────────────────────────────────────


def javdb_parse_section(h: Harness):
    tape = h.upstream_replay.Tape()
    detail_url = "https://www.javdatabase.com/movies/ssis-001/"
    rec = tape.require("GET", detail_url)
    html = rec.text()
    parsed = h.javdb._parse_movie_page(html, detail_url)

    # The same parser applied to a search page shows why the card-selection
    # loop is dead against the live markup (absolute hrefs, truncated blocks).
    search_url = "https://www.javdatabase.com/?post_type=movies%2Cuncensored&s=SSIS-001"
    search_rec = tape.require("GET", search_url)
    search_html = search_rec.text()
    parsed_search = h.javdb._parse_movie_page(search_html, search_url)

    import re

    card_pat = re.compile(
        r"(?is)<div[^>]+class=\"[^\"]*\bcard\b[^\"]*\bborderlesscard\b[^\"]*\"[^>]*>(.*?)</div>"
    )
    relative_link_pat = re.compile(r"(?is)<a[^>]+href=\"(/movies/[^\"]+)\"[^>]*>(.*?)</a>")
    absolute_link_pat = re.compile(r"(?is)<a[^>]+href=\"(https?://[^\"]*/movies/[^\"]+)\"")

    def card_stats(body):
        cards = card_pat.findall(body)
        return {
            "card_blocks": len(cards),
            "relative_movie_anchors_inside_cards": sum(
                len(relative_link_pat.findall(block)) for block in cards
            ),
            "absolute_movie_anchors_in_document": len(absolute_link_pat.findall(body)),
            "rating_on_png": body.count("rating_on.png"),
            "rating_half_png": body.count("rating_half.png"),
            "post_ratings_block": 'id="post-ratings' in body,
            "no_ratings_yet": "(No Ratings Yet)" in body,
            "poster_container": 'id="poster-container"' in body,
            "data_image_src": body.count("data-image-src"),
            "about_h4": bool(re.search(r"(?i)<h4[^>]*>\s*About .*? JAV Movie", body)),
        }

    return {
        "schema": SCHEMA_VERSION,
        "parser": "javdb._parse_movie_page (javdb.py:92-208)",
        "detail_page": {
            "url": detail_url,
            "body_sha256": rec.body_sha256,
            "body_bytes": len(rec.body),
            "markers": card_stats(html),
            "parsed": parsed,
            "parsed_keys": sorted(parsed.keys()),
            "javdb_thumbnails_is_json_string": isinstance(parsed.get("javdb_thumbnails"), str),
            "javdb_thumbnails_count": len(json.loads(parsed["javdb_thumbnails"])) if parsed.get("javdb_thumbnails") else 0,
        },
        "search_page": {
            "url": search_url,
            "body_sha256": search_rec.body_sha256,
            "body_bytes": len(search_rec.body),
            "markers": card_stats(search_html),
            "parsed": parsed_search,
            "parsed_keys": sorted(parsed_search.keys()),
        },
    }


# ── section 9: javdb_cache behaviour matrix ─────────────────────────────────

CACHE_SCENARIO_CODE = "SSIS-001"


async def _insert_javdb_cache(h: Harness, code: str, data: dict, fetched_at_sql: str):
    await h.db.execute(
        "INSERT OR REPLACE INTO javdb_cache (code, data, fetched_at) VALUES (?, ?, "
        + fetched_at_sql
        + ")",
        (code, json.dumps(data, ensure_ascii=False)),
    )
    await h.db.commit()


async def javdb_cache_section(h: Harness):
    rows = []

    # 9.1 cold read → miss → 2 upstream requests → row written
    await h.reset_caches()
    h.begin()
    first = await h.javdb.search_javdb(CACHE_SCENARIO_CODE)
    entry = _scenario(h, "javdb.cache.cold", "cold read: miss, fetch, INSERT OR REPLACE", None)
    entry["result_title"] = None if first is None else first.get("title")
    entry["rows"] = await h.junk_cache_rows()
    rows.append(entry)

    # 9.2 warm read → zero requests
    h.begin()
    second = await h.javdb.search_javdb(CACHE_SCENARIO_CODE)
    entry = _scenario(h, "javdb.cache.warm", "warm read: hit, ZERO upstream requests", None)
    entry["result_title"] = None if second is None else second.get("title")
    entry["identical_to_cold_result"] = first == second
    rows.append(entry)

    # 9.3 expired row (25h old) → re-fetch
    await h.reset_caches()
    await _insert_javdb_cache(
        h,
        CACHE_SCENARIO_CODE,
        {"title": "STALE-SENTINEL"},
        "datetime('now','-25 hours')",
    )
    h.begin()
    third = await h.javdb.search_javdb(CACHE_SCENARIO_CODE)
    entry = _scenario(h, "javdb.cache.expired_25h", "TTL is javdb_cache_hours=24 → stale row ignored", None)
    entry["result_title"] = None if third is None else third.get("title")
    entry["stale_sentinel_survived"] = bool(third and third.get("title") == "STALE-SENTINEL")
    entry["rows"] = await h.junk_cache_rows()
    rows.append(entry)

    # 9.4 empty dict row → deleted, then re-fetched
    await h.reset_caches()
    await _insert_javdb_cache(h, CACHE_SCENARIO_CODE, {}, "datetime('now')")
    h.begin()
    fourth = await h.javdb.search_javdb(CACHE_SCENARIO_CODE)
    entry = _scenario(h, "javdb.cache.empty_dict", "data=={} → DELETE then re-fetch (javdb.py:72-75)", None)
    entry["result_title"] = None if fourth is None else fourth.get("title")
    entry["rows"] = await h.junk_cache_rows()
    rows.append(entry)

    # 9.5 corrupted JSON row → treated as a miss but NOT deleted
    await h.reset_caches()
    await h.db.execute(
        "INSERT OR REPLACE INTO javdb_cache (code, data, fetched_at) VALUES (?, ?, datetime('now'))",
        (CACHE_SCENARIO_CODE, "{not-json"),
    )
    await h.db.commit()
    h.begin()
    fifth = await h.javdb.search_javdb(CACHE_SCENARIO_CODE)
    entry = _scenario(
        h,
        "javdb.cache.corrupt_json",
        "json.loads failure returns None WITHOUT deleting the row (javdb.py:68-71)",
        None,
    )
    entry["result_title"] = None if fifth is None else fifth.get("title")
    entry["rows_after"] = await h.junk_cache_rows()
    rows.append(entry)

    # 9.6 negative TTL / clock comparison basis
    entry = {
        "scenario": "javdb.cache.clock_basis",
        "note": (
            "fetched_at is written with SQLite datetime('now') (UTC) but compared with "
            "Python datetime.now() (local, naive) at javdb.py:65-66 — the comparison is "
            "only correct when TZ=UTC."
        ),
        "stored_format": "YYYY-MM-DD HH:MM:SS (UTC, no timezone suffix)",
        "compared_with": "datetime.fromisoformat(row['fetched_at']) vs datetime.now()",
        "ttl_hours_setting": h.javdb.settings.javdb_cache_hours,
    }
    rows.append(entry)

    # 9.7 bypass flag: should_bypass_scraper_cache() short-circuits the read
    from app.scraper_cache_policy import bypass_scraper_cache  # noqa: PLC0415

    await h.reset_caches()
    h.begin()
    await h.javdb.search_javdb(CACHE_SCENARIO_CODE)  # prime the cache
    h.begin()
    with bypass_scraper_cache():
        bypassed = await h.javdb.search_javdb(CACHE_SCENARIO_CODE)
    entry = _scenario(
        h,
        "javdb.cache.bypass",
        "bypass_scraper_cache() forces a miss and still writes the row back",
        None,
    )
    entry["result_title"] = None if bypassed is None else bypassed.get("title")
    entry["rows"] = await h.junk_cache_rows()
    rows.append(entry)

    return {
        "schema": SCHEMA_VERSION,
        "source": "javdatabase",
        "table": "javdb_cache",
        "schema_source": "backend/app/db/migrations.py:138-145",
        "rows_written_by": "javdb._set_cache (javdb.py:79-89)",
        "rows_read_by": "javdb._get_cached (javdb.py:57-76) and database.get_movie_detail (database.py:1087-1122)",
        "scenarios": rows,
    }


# ── section 9b: the fuzzy search decision table ─────────────────────────────
#
# ``javdb.search_javdb``'s fuzzy block is inlined (javdb.py:276-331) rather than
# factored into a helper, so the only way to golden its *decision rule* is to
# drive the real function against canned HTTP responses. ``_limited_get`` is the
# single choke point every javdb request goes through (see rate_limit.json), so
# stubbing it keeps ``search_javdb`` itself untouched while staying fully
# offline.

def fuzzy_detail_html(code: str) -> str:
    """A synthetic detail page in the exact shape the real one uses.

    Every label the parser sniffs for is present, so the golden can show which
    keys a fully populated parse produces, independent of which fixture page the
    live site happens to serve.
    """
    slug = code.lower().replace("-", "")
    return (
        f"<html><body><h1>{code} Synthetic Title</h1>"
        f"<p><b>DVD ID:</b> {code}</p>"
        "<p><b>Release Date:</b> 2020-01-02</p>"
        "<p><b>Runtime:</b> 120 Minutes</p>"
        "<p><b>Studio:</b> Synthetic Studio</p>"
        "<p><b>Director:</b> Synthetic Director</p>"
        "<p><b>Series:</b> </p>"
        "<p><b>Genre:</b> <a href='/genres/drama'>Drama</a></p>"
        "<p><b>Idol:</b> <a href='/idols/a'>Idol A</a></p>"
        '<div id="poster-container">'
        f'<img src="https://www.javdatabase.com/covers/full/{slug[:2]}/{slug}pl.webp"></div>'
        f'<h4 class="subhead">About {code} JAV Movie</h4>'
        f"<p>{code} is a synthetic JAV movie used only by the B5 golden generator, "
        "long enough to clear the ten character minimum on the About block.</p>"
        "</body></html>"
    )


# > 5000 characters, so the "direct URL" size gate is decided purely by the
# status code — that is exactly what the real 404 responses prove.
FUZZY_404_HTML = "<html><body><h1>404 Not Found</h1>" + ("<p>no such page</p>" * 400) + "</body></html>"


def _fuzzy_card(href: str, text: str) -> str:
    return (
        '<div class="col-4"><div class="card h-100 borderlesscard"><div class="card-body">'
        f'<p class="display-6 pcard"><a href="{href}" class="cut-text">{text}</a></p>'
        "</div></div></div>"
    )


def _fuzzy_search_page(cards) -> str:
    return (
        "<html><body><h1>Search Results</h1><div class=\"row\">"
        + "".join(_fuzzy_card(href, text) for href, text in cards)
        + "</div></body></html>"
    )


FUZZY_CASES = [
    {
        "label": "closest-number",
        "code": "ABP-123",
        "note": "three cards; |124-123|=1 beats |121-123|=|125-123|=2 → abp-124",
        "routes": {
            "search:ABP-123": (200, _fuzzy_search_page([])),
            "direct:abp-123": (404, FUZZY_404_HTML),
            "direct:abp123": (404, FUZZY_404_HTML),
            "search:ABP123": (
                200,
                _fuzzy_search_page(
                    [
                        ("/movies/abp-121/", "ABP-121"),
                        ("/movies/abp-125/", "ABP-125"),
                        ("/movies/abp-124/", "ABP-124"),
                    ]
                ),
            ),
            "direct:abp-124": (200, fuzzy_detail_html("ABP-124")),
        },
    },
    {
        "label": "tie-keeps-first",
        "code": "ABP-123",
        "note": "`diff < best_diff` is strict, so the first of two equidistant cards wins",
        "routes": {
            "search:ABP-123": (200, _fuzzy_search_page([])),
            "direct:abp-123": (404, FUZZY_404_HTML),
            "direct:abp123": (404, FUZZY_404_HTML),
            "search:ABP123": (
                200,
                _fuzzy_search_page(
                    [
                        ("/movies/abp-121/", "ABP-121"),
                        ("/movies/abp-125/", "ABP-125"),
                    ]
                ),
            ),
            "direct:abp-121": (200, fuzzy_detail_html("ABP-121")),
        },
    },
    {
        "label": "no-numeric-card-text",
        "code": "ABP-123",
        "note": "a card whose text has no 2-6 digit run is skipped; with no candidate the next "
        "variant is tried, and the last variant's empty page ends the loop with None",
        "routes": {
            "search:ABP-123": (200, _fuzzy_search_page([])),
            "direct:abp-123": (404, FUZZY_404_HTML),
            "direct:abp123": (404, FUZZY_404_HTML),
            "search:ABP123": (200, _fuzzy_search_page([("/movies/nodigits/", "NO DIGITS HERE")])),
            "direct:abp": (404, FUZZY_404_HTML),
            "search:ABP": (200, _fuzzy_search_page([])),
        },
    },
    {
        "label": "absolute-anchors-never-match",
        "code": "ABP-123",
        "note": "the card regex requires a RELATIVE href (/movies/...); the live site emits "
        "absolute ones, so every real fuzzy candidate is discarded → None",
        "routes": {
            "search:ABP-123": (200, _fuzzy_search_page([])),
            "direct:abp-123": (404, FUZZY_404_HTML),
            "direct:abp123": (404, FUZZY_404_HTML),
            "search:ABP123": (
                200,
                _fuzzy_search_page(
                    [
                        ("https://www.javdatabase.com/movies/abp-124/", "ABP-124"),
                        ("https://www.javdatabase.com/movies/abp-121/", "ABP-121"),
                    ]
                ),
            ),
            "direct:abp": (404, FUZZY_404_HTML),
            "search:ABP": (200, _fuzzy_search_page([])),
        },
    },
    {
        "label": "fuzzy-search-5xx-aborts",
        "code": "ABP-123",
        "note": "raise_for_status() on the fuzzy search page throws, and the outer "
        "except httpx.HTTPStatusError returns None immediately — the ABP variant is never tried",
        "routes": {
            "search:ABP-123": (200, _fuzzy_search_page([])),
            "direct:abp-123": (404, FUZZY_404_HTML),
            "direct:abp123": (404, FUZZY_404_HTML),
            "search:ABP123": (500, FUZZY_404_HTML),
        },
    },
    {
        "label": "fuzzy-direct-200-wins",
        "code": "ABP-123",
        "note": "a 200 direct page longer than 5000 chars short-circuits to that URL; because "
        "the body also contains /movies/ the extra detail fetch is skipped and the page is "
        "parsed as-is (so the code is cached from a slug that does not match the request)",
        "routes": {
            "search:ABP-123": (200, _fuzzy_search_page([])),
            "direct:abp-123": (404, FUZZY_404_HTML),
            "direct:abp123": (
                200,
                fuzzy_detail_html("ABP123")
                + "<a href='/movies/abp123/'>self</a><!-- "
                + ("pad " * 1400)
                + "-->",
            ),
        },
    },
    {
        "label": "variant-cache-hit-copies-row",
        "code": "ABP-123",
        "note": "a cached variant short-circuits the loop and re-keys the payload under the "
        "requested code (javdb.py:281-285) — the ABP123 direct/search requests never happen",
        "routes": {
            "search:ABP-123": (200, _fuzzy_search_page([])),
            "direct:abp-123": (404, FUZZY_404_HTML),
        },
        "seed_variant_cache": ("ABP123", {"title": "VARIANT-CACHED", "javdb_url": "https://x/"}),
    },
]


async def javdb_fuzzy_section(h: Harness):
    import httpx  # noqa: PLC0415

    class FakeResponse:
        def __init__(self, status: int, text: str):
            self.status_code = status
            self.text = text

        def raise_for_status(self):
            if self.status_code >= 400:
                request = httpx.Request("GET", "https://www.javdatabase.com/")
                raise httpx.HTTPStatusError(
                    f"{self.status_code}", request=request, response=httpx.Response(self.status_code)
                )

    real_limited_get = h.javdb._limited_get
    rows = []

    for case in FUZZY_CASES:
        await h.reset_caches()
        requests: list[dict] = []

        def resolve(url: str):
            base = h.javdb.settings.javdb_base_url
            rest = url[len(base):]
            if rest.startswith("/?post_type="):
                key = "search:" + rest.split("&s=", 1)[1]
            elif rest.startswith("/movies/"):
                key = "direct:" + rest[len("/movies/"):].rstrip("/")
            else:
                return None, key
            return case["routes"].get(key), key

        async def fake_limited_get(_client, url, **_kwargs):
            response, key = resolve(url)
            requests.append({"url": url, "key": key, "routed": response is not None})
            if response is None:
                # Anything not scripted is a 404, mirroring an unknown slug.
                return FakeResponse(404, FUZZY_404_HTML)
            return FakeResponse(*response)

        h.javdb._limited_get = fake_limited_get
        if case.get("seed_variant_cache"):
            code, payload = case["seed_variant_cache"]
            await _insert_javdb_cache(h, code, payload, "datetime('now')")
        try:
            result = await h.javdb.search_javdb(case["code"])
        finally:
            h.javdb._limited_get = real_limited_get

        rows.append(
            {
                "label": case["label"],
                "note": case["note"],
                "code": case["code"],
                "requests": requests,
                "request_keys": [item["key"] for item in requests],
                "result_title": None if result is None else result.get("title"),
                "result_javdb_url": None if result is None else result.get("javdb_url"),
                "returned_none": result is None,
                "cache_rows": await h.junk_cache_rows(),
            }
        )

    return {
        "schema": SCHEMA_VERSION,
        "source": "javdatabase",
        "function": "javdb.search_javdb fuzzy block (javdb.py:276-331)",
        "method": "_limited_get is stubbed; the real search_javdb decision code runs",
        "detail_size_gate": "direct URLs must be status 200 AND len(text) > 5000 (javdb.py:272,290)",
        "card_rule": (
            "for each borderlesscard block, take the first <a href=\"/movies/...\"> (RELATIVE only), "
            "read the first 2-6 digit run from its text, keep the card whose number is strictly "
            "closest to the first 2-6 digit run of the requested code"
        ),
        "cases": rows,
    }


# ── section 10: the 3 s request interval ────────────────────────────────────


async def rate_limit_section(h: Harness):
    """Golden the *algorithm* of ``javdb._rate_limit`` with a fake clock.

    ``_rate_limit`` reads ``time.monotonic()`` and sleeps under a single
    ``asyncio.Lock``; replacing both makes the wait computation deterministic,
    so the golden can pin "start-to-start spacing" without recording timings.
    """
    import types  # noqa: PLC0415

    real_time = h.javdb.time
    real_asyncio = h.javdb.asyncio
    real_last = h.javdb._last_request

    class FakeClock:
        def __init__(self, start: float):
            self.now = start

        def monotonic(self) -> float:
            return self.now

    interval = h.javdb.settings.javdb_request_interval

    async def drive(start_clock: float, start_last: float, arrivals: list[float], concurrent: bool):
        """``arrivals`` are fake-clock instants at which each caller shows up."""
        clock = FakeClock(start_clock)
        sleeps: list[float] = []
        log: list[dict] = []

        async def fake_sleep(delay: float):
            sleeps.append(delay)
            clock.now += delay

        h.javdb.time = types.SimpleNamespace(monotonic=clock.monotonic)
        h.javdb.asyncio = types.SimpleNamespace(sleep=fake_sleep, Lock=real_asyncio.Lock)
        h.javdb._last_request = start_last
        try:
            for _index, instant in enumerate(arrivals):
                # Each caller observes its own arrival instant.
                clock.now = max(clock.now, instant)
                before = clock.now
                last_before = h.javdb._last_request
                wait = interval - (before - last_before)
                await h.javdb._rate_limit()
                log.append(
                    {
                        "arrival": instant,
                        "now_before": before,
                        "last_request_before": last_before,
                        "predicted_wait": max(0.0, wait),
                        "slept": max(0.0, wait),
                        "last_request_after": h.javdb._last_request,
                    }
                )
            sleeps_total = list(sleeps)
        finally:
            h.javdb.time = real_time
            h.javdb.asyncio = real_asyncio
            h.javdb._last_request = real_last
        return {
            "concurrent": concurrent,
            "start_clock": start_clock,
            "start_last_request": start_last,
            "seconds_actually_slept": sleeps_total,
            "calls": log,
        }

    # 10.1 first call ever: _last_request starts at 0.0 → no sleep
    sequential = await drive(1000.0, 0.0, [1000.0, 1000.0, 1000.0], concurrent=False)
    # 10.2 a caller arriving 10 s after the last request → no sleep
    relaxed = await drive(1000.0, 990.0, [1000.0], concurrent=False)

    # 10.3 real concurrency: three coroutines racing on the same lock.
    clock = FakeClock(1000.0)
    sleeps: list[float] = []

    async def fake_sleep(delay: float):
        sleeps.append(delay)
        clock.now += delay

    import types as _types  # noqa: PLC0415

    h.javdb.time = _types.SimpleNamespace(monotonic=clock.monotonic)
    h.javdb.asyncio = _types.SimpleNamespace(sleep=fake_sleep, Lock=real_asyncio.Lock)
    h.javdb._last_request = 0.0
    try:
        await asyncio.gather(*(h.javdb._rate_limit() for _ in range(3)))
        concurrent_sleeps = list(sleeps)
        concurrent_end = clock.now
        concurrent_last = h.javdb._last_request
    finally:
        h.javdb.time = real_time
        h.javdb.asyncio = real_asyncio
        h.javdb._last_request = real_last

    # 10.4 every javdb HTTP call funnels through _limited_get
    import inspect  # noqa: PLC0415

    limited_src = inspect.getsource(h.javdb._limited_get)
    rate_src = inspect.getsource(h.javdb._rate_limit)
    callers = []
    for name, obj in sorted(vars(h.javdb).items()):
        if not inspect.iscoroutinefunction(obj):
            continue
        try:
            src = inspect.getsource(obj)
        except (OSError, TypeError):
            continue
        if "_limited_get(" in src:
            callers.append(name)

    return {
        "schema": SCHEMA_VERSION,
        "source": "javdatabase",
        "setting": "settings.javdb_request_interval",
        "value": interval,
        "declared_in": "backend/app/config.py:19 (policy default) and :59 (field default)",
        "enforcement": {
            "mechanism": "single asyncio.Lock + monotonic timestamp",
            "timestamp_semantics": "start-to-start (the timestamp is written before the request is sent)",
            "state": "_last_request (module global, javdb.py:12) + _req_lock (asyncio.Lock, javdb.py:13)",
            "choke_point": "_limited_get (javdb.py:34-37) awaits _rate_limit() before _javdb_semaphore",
            "rate_limit_source": rate_src,
            "limited_get_source": limited_src,
            "http_callers": callers,
        },
        "sequential": sequential,
        "relaxed": relaxed,
        "concurrent": {
            "calls": 3,
            "seconds_actually_slept": concurrent_sleeps,
            "fake_clock_end": concurrent_end,
            "last_request_after": concurrent_last,
            "note": (
                "three coroutines racing on the same lock still end up 3 s apart: the "
                "timestamp is read and written while the lock is held"
            ),
        },
    }


# ── section 11: policy constants + cache keys ───────────────────────────────


def constants_section(h: Harness):
    import app.config as app_config  # noqa: PLC0415

    settings = app_config.settings
    return {
        "schema": SCHEMA_VERSION,
        "policy_defaults": dict(app_config._INTERNAL_SCRAPER_POLICY_DEFAULTS),
        "policy_keys": sorted(app_config._INTERNAL_SCRAPER_POLICY_KEYS),
        "env_only_keys": sorted(app_config._ENV_ONLY_KEYS),
        "effective": {
            "javdb_request_interval": settings.javdb_request_interval,
            "javdb_cache_hours": settings.javdb_cache_hours,
            "bangumi_cache_hours": settings.bangumi_cache_hours,
            "tmdb_cache_hours": settings.tmdb_cache_hours,
            "scraper_http_timeout": settings.scraper_http_timeout,
            "scraper_api_concurrency": settings.scraper_api_concurrency,
            "javdb_base_url": settings.javdb_base_url,
        },
        "exposure": {
            "config_api_get_fields": sorted(
                [
                    "javdb_base_url",
                    "tmdb_access_token",
                    "tmdb_configured",
                    "scrape_concurrency_per_library",
                    "scrape_global_concurrency",
                    "scraper_api_concurrency",
                    "scraper_http_timeout",
                    "media_root",
                    "update_check_enabled",
                    "update_check_interval_hours",
                ]
            ),
            "note": "javdb_request_interval / *_cache_hours / tmdb_api_key never appear in /api/config",
            "save_config_keys": sorted(
                [
                    "javdb_base_url",
                    "tmdb_access_token",
                    "scrape_concurrency_per_library",
                    "scrape_global_concurrency",
                    "scraper_api_concurrency",
                    "scraper_http_timeout",
                    "update_check_enabled",
                    "update_check_interval_hours",
                    "auth_user",
                    "auth_password_hash",
                ]
            ),
        },
        "endpoints": {
            "bangumi_base": h.bangumi.BANGUMI_BASE,
            "bangumi_requests": {
                "search": "GET {base}/search/subject/{query}?responseGroup=large[&type=N]",
                "detail": "GET {base}/v0/subjects/{id}",
            },
            "bangumi_bgm_tv_usage": {
                "detail_synthesises": 'https://bgm.tv/subject/{id}  (bangumi.py:166)',
                "search_uses": "the upstream `url` field verbatim (bangumi.py:116), e.g. http://bgm.tv/subject/132471",
                "host_requested": False,
                "note": "bgm.tv is display-only; the frozen Python only requests api.bgm.tv / lain.bgm.tv",
            },
            "javdb_requests": {
                "search": "GET {base}/?post_type=movies%2Cuncensored&s={code}",
                "direct": "GET {base}/movies/{code-lowercased}/",
            },
        },
        "headers": {
            "bangumi_user_agent": "MediaTree/1.5 (https://github.com/mediatree)",
            "bangumi_accept": "application/json",
            "javdb_user_agent": h.javdb._get_client.__doc__ or "",
            "javdb_accept": "text/html,application/xhtml+xml",
            "javdb_accept_language": "zh-CN,zh;q=0.9,en;q=0.8",
            "follow_redirects": True,
        },
        "cache_keys": {
            "bangumi_search": "bangumi_search:type{bangumi_type or 'all'}:{query}  (source='bangumi')",
            "bangumi_detail": "bangumi_detail:anime:{source_id}  (source='bangumi')",
            "javdatabase_scraper": "javdb_search:code:{code}  (source='javdatabase')",
            "javdb_cache_table": "code  (javdb_cache.code)",
            "in_process_dedupe": "BaseScraper.cached_task key = (scraper name, *parts)",
        },
    }


# ── section 12: bangumi infobox → cast/crew ─────────────────────────────────


INFOBOX_CORPUS = [
    {
        "label": "voice actors as list of dicts",
        "infobox": [
            {"key": "声优", "value": [{"v": "田中敦子"}, {"v": "大塚明夫"}]},
            {"key": "导演", "value": "押井守"},
        ],
    },
    {
        "label": "voice actors as plain string list",
        "infobox": [{"key": "声优", "value": ["A", "B"]}],
    },
    {
        "label": "single string value",
        "infobox": [{"key": "主演", "value": "某人"}],
    },
    {
        "label": "crew keys map",
        "infobox": [
            {"key": "监督", "value": "新海誠"},
            {"key": "脚本", "value": "新海誠"},
            {"key": "原作", "value": "某原作"},
            {"key": "动画制作", "value": "CoMix Wave"},
            {"key": "制作", "value": "東宝"},
            {"key": "系列导演", "value": "某人"},
            {"key": "动画监督", "value": "某人2"},
            {"key": "编剧", "value": "某人3"},
        ],
    },
    {
        "label": "unmapped keys are ignored",
        "infobox": [{"key": "中文名", "value": "某"}, {"key": "话数", "value": "12"}],
    },
    {
        "label": "dict value with name key",
        "infobox": [{"key": "声优", "value": [{"name": "命名形式"}]}],
    },
    {
        "label": "empty name values dropped",
        "infobox": [{"key": "声优", "value": [{"v": "  "}, {"v": ""}]}],
    },
    {
        "label": "non-list infobox",
        "infobox": {"key": "声优", "value": "x"},
    },
    {
        "label": "infobox with non-dict members",
        "infobox": ["junk", 42, {"key": "声优", "value": "OK"}],
    },
    {
        "label": "missing key / missing value",
        "infobox": [{"value": "无键"}, {"key": "声优"}],
    },
    {
        "label": "value is None",
        "infobox": [{"key": "声优", "value": None}],
    },
    {
        "label": "Cast is an English key",
        "infobox": [{"key": "Cast", "value": "English Cast"}],
    },
]


def bangumi_infobox_section(h: Harness):
    corpus = []
    for case in INFOBOX_CORPUS:
        cast, crew = h.bangumi._bangumi_staff_from_infobox(case["infobox"])
        corpus.append(
            {
                "label": case["label"],
                "infobox": case["infobox"],
                "cast": cast,
                "crew": crew,
            }
        )
    return {
        "schema": SCHEMA_VERSION,
        "function": "bangumi._bangumi_staff_from_infobox (bangumi.py:40-76)",
        "cast_keys": ["声优", "主演", "演员", "Cast"],
        "crew_map": {
            "导演": "Director",
            "监督": "Supervisor",
            "系列导演": "Series Director",
            "动画监督": "Animation Director",
            "脚本": "Writer",
            "编剧": "Writer",
            "原作": "Original Creator",
            "制作": "Studio",
            "动画制作": "Studio",
        },
        "corpus": corpus,
    }


# ── section 13: which of the 31 apply-fields each source fills ──────────────


def coverage_section(bangumi_fields, javdb_fields):
    def classify(fields):
        if not fields:
            return {"filled": [], "empty": [], "filled_count": 0}
        return filled_field_summary(fields)

    bgm = classify(bangumi_fields)
    jav = classify(javdb_fields)
    both = sorted(set(bgm["filled"]) & set(jav["filled"]), key=APPLY_FIELDS.index)
    only_bgm = sorted(set(bgm["filled"]) - set(jav["filled"]), key=APPLY_FIELDS.index)
    only_jav = sorted(set(jav["filled"]) - set(bgm["filled"]), key=APPLY_FIELDS.index)
    neither = sorted(set(APPLY_FIELDS) - set(bgm["filled"]) - set(jav["filled"]), key=APPLY_FIELDS.index)
    return {
        "schema": SCHEMA_VERSION,
        "total_fields": len(APPLY_FIELDS),
        "fields": APPLY_FIELDS,
        "bangumi": bgm,
        "javdatabase": jav,
        "both": both,
        "bangumi_only": only_bgm,
        "javdatabase_only": only_jav,
        "neither": neither,
        "union_filled_count": len(set(bgm["filled"]) | set(jav["filled"])),
        "note": (
            "counts are for the A7 recorded samples (bangumi subject 8, javdatabase "
            "SSIS-001); `cast` for bangumi is empty in this sample because subject 8's "
            "infobox has no 声优/主演 key — see the infobox section for a non-empty case"
        ),
    }


# ── section 15: exact applicability gate (where B5 ends and B3a begins) ─────


async def applicability_section(h: Harness):
    """The precise conditions under which Javdatabase may run at all.

    Two of the four gates are *inside* B5's Python range
    (``javdatabase_scraper._explicit_jav_code_flag`` and the scraper's own
    ``supported_media_types``); two are orchestration and therefore belong to
    **B3a** — they are recorded here only so the boundary is unambiguous and the
    Rust metadata module cannot implement a different rule.
    """
    import inspect  # noqa: PLC0415

    import app.scanner as scanner  # noqa: PLC0415
    import app.title_match as title_match  # noqa: PLC0415

    # 15.1 _explicit_jav_code_flag matrix (pure function, B5 owns it)
    gate_matrix = []
    for label, movie in [
        ("movie=None", None),
        ("movie={}", {}),
        ("local_metadata missing", {"path": "/x"}),
        ("local_metadata=None", {"local_metadata": None}),
        ("local_metadata=''", {"local_metadata": ""}),
        ("local_metadata=123", {"local_metadata": 123}),
        ("local_metadata='[]'", {"local_metadata": "[]"}),
        ("local_metadata='not-json'", {"local_metadata": "{oops"}),
        ("local_metadata={}", {"local_metadata": {}}),
        ("jav_code_explicit=True", {"local_metadata": _local_metadata(jav_code_explicit=True)}),
        ("jav_code_explicit=False", {"local_metadata": _local_metadata(jav_code_explicit=False)}),
        ("jav_code_explicit=1", {"local_metadata": _local_metadata(jav_code_explicit=1)}),
        ("jav_code_explicit=0", {"local_metadata": _local_metadata(jav_code_explicit=0)}),
        ("jav_code_explicit='true'", {"local_metadata": _local_metadata(jav_code_explicit="true")}),
        ("jav_code_explicit=null", {"local_metadata": _local_metadata(jav_code_explicit=None)}),
        ("dict local_metadata True", {"local_metadata": {"jav_code_explicit": True}}),
        ("dict local_metadata False", {"local_metadata": {"jav_code_explicit": False}}),
    ]:
        try:
            flag = h.javdb_scraper._explicit_jav_code_flag(movie)
            raised = None
        except Exception as exc:  # noqa: BLE001 - the golden records the defect
            flag = None
            raised = f"{type(exc).__name__}: {exc}"
        gate_matrix.append(
            {
                "label": label,
                "movie": movie,
                "flag": flag,
                "raised": raised,
                "full_scrape_would_run": flag is not False,
            }
        )

    # 15.2 ensure_javdatabase_allowed matrix (B3a — recorded for the boundary)
    await h.db.execute("DELETE FROM library_settings")
    await h.db.commit()
    root = "/media/library"
    allowed_rows = []
    for label, row in [
        ("no library_settings row", None),
        ("scraper=javdatabase enabled=1", ("javdatabase", 1)),
        ("scraper=javdatabase enabled=0", ("javdatabase", 0)),
        ("scraper=auto enabled=1", ("auto", 1)),
        ("scraper=bangumi enabled=1", ("bangumi", 1)),
        ("scraper=javdatabase enabled=NULL", ("javdatabase", "NULL")),
    ]:
        await h.db.execute("DELETE FROM library_settings")
        if row is not None:
            await h.db.execute(
                "INSERT INTO library_settings (media_root, scraper, enabled) VALUES (?,?,"
                + ("NULL" if row[1] == "NULL" else "?")
                + ")",
                (root, row[0]) if row[1] == "NULL" else (root, row[0], row[1]),
            )
        await h.db.commit()
        allowed_rows.append(
            {
                "label": label,
                "allowed": await scanner.ensure_javdatabase_allowed(root),
            }
        )
    allowed_rows.append(
        {"label": "media_root=''", "allowed": await scanner.ensure_javdatabase_allowed("")}
    )
    await h.db.execute("DELETE FROM library_settings")
    await h.db.commit()

    # 15.3 build_fallback_chain (B3a — the cross-source fallback lives here)
    chain_rows = []
    for name in (
        "none",
        "javdatabase",
        "auto",
        "tmdb_movie",
        "tmdb_tv",
        "tmdb_collection",
        "bangumi",
        "tmdb",
        "unknown_plugin",
    ):
        chain_rows.append({"preferred": name, "chain": scanner.build_fallback_chain(name)})

    # 15.4 the specials guard, quoted from the SQL of every writer that B5 feeds
    def sql_has_specials_guard(source: str) -> dict:
        return {
            "has_content_role_guard": "content_role" in source and "special" in source,
            "guard_snippet": next(
                (line.strip() for line in source.splitlines() if "content_role" in line),
                None,
            ),
        }

    javdb_batch_src = inspect.getsource(h.javdb.batch_fetch_metadata)
    apply_src = inspect.getsource(scanner._apply_scraped_data)
    scrape_lib_src = inspect.getsource(scanner.scrape_for_library)
    specials = {
        "javdb.batch_fetch_metadata": sql_has_specials_guard(javdb_batch_src),
        "scanner._apply_scraped_data": sql_has_specials_guard(apply_src),
        "scanner.scrape_for_library.select": sql_has_specials_guard(scrape_lib_src),
        "scanner.scan_media.javdatabase_roots": {
            "note": (
                "scan_media only extracts an explicit JAV code when the media root is in "
                "javdatabase_roots (scanner.py:97,113,118,148-149), and scrape_for_library "
                "passes {media_root} exactly when the library scraper is javdatabase "
                "(scanner.py:945)."
            ),
            "gate_snippet": next(
                (
                    line.strip()
                    for line in inspect.getsource(scanner.scan_media).splitlines()
                    if "use_javdatabase_policy" in line
                ),
                None,
            ),
        },
        "special_role_comes_from": (
            "scanner.py:136 sets content_role='special' for files under an `sp` segment "
            "(detect_special_parent_levels, services/folders.py:147-152)"
        ),
        "net_effect": (
            "Javdatabase never sees a special: scan never extracts a JAV code for special "
            "folders' files beyond the folder code path, scrape_for_library filters "
            "content_role!='special' out of its SELECT, and both the plugin-side write "
            "(batch_fetch_metadata) and the orchestrator-side write (_apply_scraped_data) "
            "carry the same guard."
        ),
    }

    # 15.5 title_matches relaxation that lets Javdatabase skip the放行 judgement
    pass_rule = {
        "source": "scanner.py:664-670",
        "expression": (
            "passed = sb == 'javdatabase' or data['_exact_match'] or "
            "data['_search_match_passed'] or title_matches(title, search_name, code) or "
            "title_matches(original_title, search_name, code)"
        ),
        "javdatabase_effect": (
            "short-circuits to True: Javdatabase results are never subjected to the title "
            "match gate, and are therefore never marked for pending_review "
            "(scanner.py:713-718 requires _exact_match and _search_match_passed to be falsy)"
        ),
        "probe": {
            "title_matches('SSIS-001 - After Abstaining...', 'SSIS-001', 'SSIS-001')": title_match.title_matches(
                "SSIS-001 - After Abstaining From Sex For A Month",
                "SSIS-001",
                "SSIS-001",
            ),
            "title_matches('Some unrelated title', 'SSIS-001', 'SSIS-001')": title_match.title_matches(
                "Some unrelated title", "SSIS-001", "SSIS-001"
            ),
            "note": "both would be True anyway (the code token forces a match), so the "
            "short-circuit only matters when the local code is empty",
            "title_matches('Some unrelated title', 'Some Folder', ''): ": title_match.title_matches(
                "Some unrelated title", "Some Folder", ""
            ),
        },
    }

    return {
        "schema": SCHEMA_VERSION,
        "headline": (
            "Javdatabase runs only when the library's scraper is exactly 'javdatabase' AND the "
            "library is enabled AND the movie carries an explicit local JAV code; it never runs "
            "for specials and never falls back to another source."
        ),
        "gates": [
            {
                "order": 1,
                "where": "B3a (scanner) / library settings",
                "condition": "library_settings.scraper == 'javdatabase' AND enabled != 0",
                "function": "scanner.ensure_javdatabase_allowed (scanner.py:235-242)",
                "matrix": allowed_rows,
            },
            {
                "order": 2,
                "where": "B3a (scanner)",
                "condition": "the fallback chain for 'javdatabase' is exactly ['javdatabase']",
                "function": "scanner.build_fallback_chain (scanner.py:198-221)",
                "matrix": chain_rows,
                "note": "every other preference yields either its own source or the bangumi → "
                "tmdb_tv_search → tmdb_movie_search chain; 'javdatabase' is the only entry that "
                "never appends a fallback",
            },
            {
                "order": 3,
                "where": "B5 (javdatabase_scraper.full_scrape)",
                "condition": "local_metadata.jav_code_explicit is not exactly False",
                "function": "javdatabase_scraper._explicit_jav_code_flag (javdatabase_scraper.py:151-165)",
                "matrix": gate_matrix,
            },
            {
                "order": 4,
                "where": "B3a (scanner.scan_media)",
                "condition": "media root is in javdatabase_roots → extract_jav_code() is used and "
                "jav_code_explicit is stamped into local_metadata",
                "matrix": specials["scanner.scan_media.javdatabase_roots"],
            },
        ],
        "specials": specials,
        "title_match_pass_rule": pass_rule,
        "manual_entries": {
            "POST /api/javdb/fetch": "main.py:814-819 — ensure_javdatabase_allowed → 400 with the "
            "literal detail 'Javdatabase is only available for libraries using the javdatabase "
            "scraper'; the hit/miss body is 200 either way",
            "POST /api/search-scrape (scraper=javdatabase)": "scanner.search_for_scrape "
            "(scanner.py:1489-1493) raises ValueError with the same text; 'auto' skips "
            "javdatabase unless the library allows it (_AUTO_MANUAL_SEARCH_CHAIN, scanner.py:257-263)",
            "POST /api/rescrape-folder / -manual": "scanner.py:1217-1218 and 1577-1578 return "
            "{\"ok\": false, \"error\": <same text>} instead of raising",
        },
    }


# ── section 16: replay hit-rate ledger ──────────────────────────────────────


def hit_rate_section(all_scenarios):
    total = sum(item.get("request_count", 0) for item in all_scenarios)
    hits = sum(item.get("hit_count", 0) for item in all_scenarios)
    per_scenario = [
        {
            "scenario": item["scenario"],
            "requests": item.get("request_count", 0),
            "hits": item.get("hit_count", 0),
            "misses": item.get("miss_count", 0),
            "miss_urls": [r["url"] for r in item.get("requests", []) if not r["hit"]],
        }
        for item in all_scenarios
        if item.get("request_count")
    ]
    return {
        "schema": SCHEMA_VERSION,
        "tape": "fixtures/upstream/tape.jsonl",
        "tape_recordings_total": 48,
        "tape_recordings_bangumi": 8,
        "tape_recordings_javdatabase": 8,
        "requests_attempted": total,
        "requests_hit": hits,
        "requests_missed": total - hits,
        "hit_rate": round(hits / total, 6) if total else None,
        "per_scenario": per_scenario,
    }


# ── main ────────────────────────────────────────────────────────────────────


async def build_all(h: Harness):
    await h.start()

    bangumi_api = await bangumi_api_section(h)
    bangumi_apply = await bangumi_apply_section(h)
    bangumi_full = await bangumi_full_scrape_section(h)
    javdb_search = await javdb_search_section(h)
    javdb_apply = await javdb_apply_section(h)
    javdb_full = await javdb_full_scrape_section(h)
    javdb_pure = javdb_pure_section(h)
    javdb_parse = javdb_parse_section(h)
    javdb_cache = await javdb_cache_section(h)
    javdb_fuzzy = await javdb_fuzzy_section(h)
    rate_limit = await rate_limit_section(h)
    constants = constants_section(h)
    infobox = bangumi_infobox_section(h)
    applicability = await applicability_section(h)

    all_scenarios = []
    for section in (bangumi_api, javdb_search):
        all_scenarios.extend(section["scenarios"])
    for section in (bangumi_apply, javdb_apply):
        all_scenarios.extend(section["detail_cases"])
        all_scenarios.append(section["candidate_case"])
    for section in (bangumi_full, javdb_full):
        all_scenarios.extend(section["scenarios"])
    hit_rate = hit_rate_section(all_scenarios)

    bangumi_sample = bangumi_apply["detail_cases"][0]["apply_fields"]
    javdb_sample = next(
        (case["apply_fields"] for case in javdb_apply["detail_cases"] if case["apply_fields"]),
        None,
    )
    coverage = coverage_section(bangumi_sample, javdb_sample)

    return {
        "bangumi.api.json": bangumi_api,
        "bangumi.apply_fields.json": bangumi_apply,
        "bangumi.full_scrape.json": bangumi_full,
        "bangumi.infobox.json": infobox,
        "javdb.search.json": javdb_search,
        "javdb.apply_fields.json": javdb_apply,
        "javdb.full_scrape.json": javdb_full,
        "javdb.pure.json": javdb_pure,
        "javdb.parse.json": javdb_parse,
        "javdb.cache.json": javdb_cache,
        "javdb.fuzzy.json": javdb_fuzzy,
        "rate_limit.json": rate_limit,
        "constants.json": constants,
        "apply_fields.coverage.json": coverage,
        "applicability.json": applicability,
        "replay_hit_rate.json": hit_rate,
    }


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", required=True, help="output directory")
    args = parser.parse_args(argv)

    if os.environ.get("TZ") != "UTC":
        raise SystemExit("TZ must be UTC; run with `TZ=UTC python3.11 -I`")
    if os.environ.get("MT_NET_OFFLINE") != "1":
        raise SystemExit("MT_NET_OFFLINE=1 is required (06-collaboration.md red line 13)")

    h = Harness()

    async def runner():
        try:
            return await build_all(h)
        finally:
            await h.close()

    sections = asyncio.run(runner())

    out_dir = Path(args.out)
    out_dir.mkdir(parents=True, exist_ok=True)
    outputs = {}
    for file_name in sorted(sections):
        digest = _write_json(out_dir / file_name, sections[file_name])
        outputs[file_name] = digest

    source_hashes = {}
    for rel_path in SOURCE_FILES:
        path = python_source.file(rel_path)
        source_hashes[rel_path] = _sha256_file(path)

    upstream_files = {}
    for fixture in ("fixtures/upstream/tape.jsonl", "fixtures/upstream/MANIFEST.json"):
        path = REPO_ROOT / fixture
        if path.exists():
            upstream_files[fixture] = _sha256_file(path)
    source_hashes.update(upstream_files)

    try:
        python_version = subprocess.run(
            [sys.executable, "--version"], capture_output=True, text=True, check=False
        ).stdout.strip()
    except OSError:  # pragma: no cover - defensive
        python_version = f"{sys.version_info.major}.{sys.version_info.minor}"

    hit_rate = sections["replay_hit_rate.json"]
    coverage = sections["apply_fields.coverage.json"]
    # Same aggregate convention as B1's naming.py / B2's scan.py: one line per
    # dataset plus the MANIFEST itself, hashed in one go.
    combined = "".join(f"{name} {digest}\n" for name, digest in sorted(outputs.items()))
    manifest = {
        "schema": SCHEMA_VERSION,
        "topic": TOPIC,
        "task_card": TASK_CARD,
        "baseline_commit": BASELINE_COMMIT,
        "generator": "tools/golden/bangumi_javdb.py",
        "generator_sha256": _sha256_file(Path(__file__).resolve()),
        "generation_command": (
            "PYTHONPATH=backend MT_NET_OFFLINE=1 TZ=UTC python3.11 -I "
            "tools/golden/bangumi_javdb.py --out fixtures/golden/bangumi_javdb/"
        ),
        "python_version": python_version,
        "python_implementation": sys.implementation.name,
        "python_isolated": bool(sys.flags.isolated),
        "tz": os.environ.get("TZ"),
        "offline": os.environ.get("MT_NET_OFFLINE"),
        "upstream": {
            "tape": "fixtures/upstream/tape.jsonl",
            "recordings_used": {
                "bangumi": 8,
                "javdatabase": 8,
                "lain.bgm.tv(image_cdn, referenced only)": 1,
            },
            "source_sha256": upstream_files,
        },
        "source_sha256": source_hashes,
        "dataset_count": len(outputs),
        "datasets": sorted(outputs),
        "output_sha256": outputs,
        "aggregate_sha256": _sha256_bytes(combined.encode("utf-8")),
        "replay": {
            "requests_attempted": hit_rate["requests_attempted"],
            "requests_hit": hit_rate["requests_hit"],
            "requests_missed": hit_rate["requests_missed"],
            "hit_rate": hit_rate["hit_rate"],
            "missed_urls": sorted(
                {
                    url
                    for scenario in hit_rate["per_scenario"]
                    for url in scenario["miss_urls"]
                }
            ),
        },
        "apply_fields": {
            "total": coverage["total_fields"],
            "bangumi_filled": coverage["bangumi"]["filled_count"],
            "javdatabase_filled": coverage["javdatabase"]["filled_count"],
            "union_filled": coverage["union_filled_count"],
            "neither": coverage["neither"],
        },
        "synthetic_scenarios": {
            "javdb.fuzzy.json": (
                "7 decision-table cases driven by a stubbed _limited_get; the HTML is "
                "generated by fuzzy_detail_html()/FUZZY_CASES and is NOT upstream data"
            ),
            "javdb.pure.json": "_jav_code_variants / _clean_html corpora (pure functions)",
            "bangumi.infobox.json": "_bangumi_staff_from_infobox corpora (pure function)",
            "applicability.json": "gate matrices against a temp library_settings table",
            "rate_limit.json": "_rate_limit driven by a fake monotonic clock",
        },
        "diffs_recorded": {
            "D-01": "Bangumi also fills javdb-url/javdb-score/javdb-likes/javdb-thumbnails "
            "(utils.py:80-83); see apply_fields.coverage.json and bangumi.apply_fields.json",
            "D-03": "javdb_score/javdb_likes are None on the recorded page (rating_on.png=0, "
            "no id=post-ratings); see javdb.parse.json.detail_page.markers",
            "D-04": "the card regex only matches relative /movies/ hrefs while the live search "
            "page uses absolute ones; see javdb.parse.json.search_page.markers and "
            "javdb.fuzzy.json.absolute-anchors-never-match",
            "D-05": "the 3 s interval is start-to-start and process-local; see rate_limit.json",
            "D-06": "javdb_cache and scraper_cache both hold the same payload; see javdb.cache.json",
            "D-08": "_explicit_jav_code_flag raises AttributeError on non-object local_metadata; "
            "see applicability.json.gates[2].matrix and javdb.full_scrape.json",
            "D-14": "the 404 page is ~56 KB, so len>5000 is decided by the status code; see "
            "javdb.search.json.direct_probes",
        },
    }
    _write_json(out_dir / "MANIFEST.json", manifest)
    manifest_sha = _sha256_file(out_dir / "MANIFEST.json")

    print(f"outputs: {len(outputs)} files in {out_dir}")
    print(f"aggregate_sha256={manifest['aggregate_sha256']}   # datasets only, reproducible")
    print(f"manifest_sha256={manifest_sha}")
    print(
        "replay: {hit}/{total} hit ({rate}) · missed {miss}".format(
            hit=hit_rate["requests_hit"],
            total=hit_rate["requests_attempted"],
            rate=hit_rate["hit_rate"],
            miss=hit_rate["requests_missed"],
        )
    )
    print(
        "apply-fields: bangumi {b}/31 · javdatabase {j}/31 · union {u}/31".format(
            b=manifest["apply_fields"]["bangumi_filled"],
            j=manifest["apply_fields"]["javdatabase_filled"],
            u=manifest["apply_fields"]["union_filled"],
        )
    )
    for name, digest in sorted(outputs.items()):
        print(f"  {digest}  {name}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
