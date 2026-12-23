#!/usr/bin/env python3.11
"""Golden generator for task card **B3a** (metadata orchestration).

Scope of this golden (see ``docs/rust-refactor/specs/metadata-orchestration.md``):
the **decision** half of the scraping pipeline — which data source is called,
in what order, on which condition the chain stops, whether a returned candidate
is accepted ("放行"), whether the scraper cache was used, whether a special
(``content_role='special'``) row participates, and how the three concurrency
knobs interact.  **Field merging into ``movies`` is B3b and is deliberately not
recorded here** beyond "was ``_apply_scraped_data`` reached at all".

Frozen Python under test
------------------------
* ``backend/app/scanner.py``   ``normalize_scraper_name`` / ``build_fallback_chain`` /
                               ``build_configured_rescrape_chain`` /
                               ``ensure_javdatabase_allowed`` / ``scrape_for_library``
                               (incl. the ``process_folder`` closure and the
                               accept predicate) / ``run_scan_for_root`` /
                               ``clear_library_scraped_data`` / ``request_cancel_scan``
                               / ``build_configured_rescrape_chain`` /
                               ``search_for_scrape`` / ``_AUTO_MANUAL_SEARCH_CHAIN``
* ``backend/app/scraper_plugins.py``  ``is_builtin_scraper_available_sync`` /
                               ``is_enabled_plugin_name_sync`` /
                               ``default_scraper_name_sync`` /
                               ``builtin_plugin_control_rows_sync`` /
                               ``list_enabled_plugin_rows_sync`` (read-only halves)
* ``backend/app/scrapers/registry.py`` ``get_scraper`` / ``list_scrapers`` /
                               ``refresh_scraper_plugins`` / ``_normalize_name``
* ``backend/app/scraper_cache_policy.py`` the ``ContextVar``
* ``backend/app/scrapers/base.py`` ``cached_task``
* ``backend/app/scrapers/{tmdb_scraper,auto_scraper,javdatabase_scraper,bangumi_scraper}.py``
* ``backend/app/tmdb.py`` / ``bangumi.py`` / ``javdb.py`` (only the request shapes
                               and cache keys that the orchestration depends on)

Offline contract (red line 13)
------------------------------
``MT_NET_OFFLINE=1`` is asserted **and** ``upstream_replay.guard_offline()`` kills
native sockets, so a request that is not in ``fixtures/upstream/tape.jsonl``
raises ``OfflineMissError`` instead of reaching the network.  Every miss is
recorded in ``replay_coverage.json`` — the script **reports** the hit rate, it
never fabricates a response to make a case pass.

Design rules (``08-verification.md`` §3)
----------------------------------------
* deterministic: all datasets are sorted, ``sort_keys=True``, UTF-8, ``\\n``;
  timestamps that the Python code writes with ``datetime('now')`` are normalised
  to ``<now>``; the only randomness (set iteration) is recorded sorted;
* fakes are *only* used to drive branches the recordings cannot reach
  (``fixture_ladder.json`` and the plugin/registry sections).  Where a real
  recording exists, the real code path is exercised and the observed request is
  compared against the tape;
* every fake is installed **by patching the module attribute the production
  code reads**, never by editing ``backend/app`` (frozen).

Usage
-----
    python3.11 rust/tools/fixture-gen/generate.py --out fixtures/media --restore-mtimes
    MT_PARITY_PYTHON=../mediatree-python TZ=UTC MT_NET_OFFLINE=1 python3.11 -I \\
        tools/golden/metadata_orchestration.py --out fixtures/golden/metadata_orchestration/
"""

from __future__ import annotations

import argparse
import asyncio
import hashlib
import json
import os
import sys
import tempfile
from pathlib import Path
from typing import Any, Iterable

sys.path.insert(0, str(Path(__file__).resolve().parent))
import python_source  # noqa: E402

REPO_ROOT = Path(__file__).resolve().parents[2]
PYTHON_SOURCE = python_source.root()
BACKEND_DIR = PYTHON_SOURCE / "backend"
GOLDEN_TOOLS = REPO_ROOT / "tools" / "golden"
UPSTREAM_DIR = REPO_ROOT / "fixtures" / "upstream"
MEDIA_DIR = REPO_ROOT / "fixtures" / "media"
MEDIA_MANIFEST = MEDIA_DIR / "MANIFEST.json"

BASELINE_COMMIT = "7975fff6be395f3505728a189ac67b1c86ff1b74"
SCHEMA_VERSION = "mediatree.golden.metadata_orchestration/1"
GENERATOR_VERSION = 1
FIXED_MTIME_EPOCH = 1577836800

SOURCE_FILES = [
    "backend/app/scanner.py",
    "backend/app/scraper_plugins.py",
    "backend/app/scraper_cache_policy.py",
    "backend/app/scrapers/base.py",
    "backend/app/scrapers/registry.py",
    "backend/app/scrapers/utils.py",
    "backend/app/scrapers/tmdb_scraper.py",
    "backend/app/scrapers/auto_scraper.py",
    "backend/app/scrapers/javdatabase_scraper.py",
    "backend/app/scrapers/bangumi_scraper.py",
    "backend/app/scrapers/none_scraper.py",
    "backend/app/tmdb.py",
    "backend/app/bangumi.py",
    "backend/app/javdb.py",
    "backend/app/database.py",
    "backend/app/title_match.py",
    "backend/app/config.py",
]

# A media root that never touches the real media directory: every DB-facing case
# writes its own rows, so the fixtures' on-disk files are irrelevant here.
SYNTH_ROOT = "/media/library"

# The TMDB token used during replay.  ``upstream_replay.canonical_url`` replaces
# the *value* of ``access_token`` / ``api_key`` with ``REDACTED``, so any value
# works and none is written to the golden output.
REPLAY_TMDB_TOKEN = "replay-token-not-a-secret"


# ── small helpers ───────────────────────────────────────────────────────────


def _sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def _sha256_file(path: Path) -> str:
    return _sha256_bytes(path.read_bytes())


def _write_json(path: Path, payload) -> str:
    text = json.dumps(payload, ensure_ascii=False, indent=1, sort_keys=True)
    data = (text + "\n").encode("utf-8")
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)
    return _sha256_bytes(data)


def _fail(message: str) -> None:
    raise SystemExit(f"metadata-orchestration-golden: {message}")


def _sorted_unique(values: Iterable[Any]) -> list:
    return sorted(set(values))


# ── frozen implementation loading ───────────────────────────────────────────


def _load_modules():
    if str(GOLDEN_TOOLS) not in sys.path:
        sys.path.insert(0, str(GOLDEN_TOOLS))
    if str(BACKEND_DIR) not in sys.path:
        sys.path.insert(0, str(BACKEND_DIR))
    if sys.version_info < (3, 10):
        _fail("python3.11 is required (str | None annotations)")
    import upstream_replay  # noqa: F401  (import kept for the offline guard)
    import app.scanner as scanner
    import app.scraper_plugins as scraper_plugins
    import app.scraper_cache_policy as cache_policy
    import app.scrapers.registry as registry
    import app.scrapers.base as scraper_base
    import app.scrapers.utils as scraper_utils
    import app.scrapers.auto_scraper as auto_scraper
    import app.scrapers.javdatabase_scraper as javdatabase_scraper
    import app.scrapers.tmdb_scraper as tmdb_scraper
    import app.scrapers.bangumi_scraper as bangumi_scraper
    import app.database as database
    import app.title_match as title_match
    import app.config as config
    import app.auto_scrape as auto_scrape

    return {
        "upstream_replay": upstream_replay,
        "scanner": scanner,
        "scraper_plugins": scraper_plugins,
        "cache_policy": cache_policy,
        "registry": registry,
        "scraper_base": scraper_base,
        "scraper_utils": scraper_utils,
        "auto_scraper": auto_scraper,
        "javdatabase_scraper": javdatabase_scraper,
        "tmdb_scraper": tmdb_scraper,
        "bangumi_scraper": bangumi_scraper,
        "database": database,
        "title_match": title_match,
        "config": config,
        "auto_scrape": auto_scrape,
    }


def _assert_environment() -> None:
    if os.environ.get("TZ") != "UTC":
        _fail(f"TZ must be UTC (got TZ={os.environ.get('TZ')!r})")
    if os.environ.get("MT_NET_OFFLINE") != "1":
        _fail("MT_NET_OFFLINE=1 is required (red line 13: no real network)")
    if not UPSTREAM_DIR.is_dir():
        _fail(f"missing upstream recordings at {UPSTREAM_DIR}")
    if not MEDIA_MANIFEST.is_file():
        _fail(f"missing fixture manifest at {MEDIA_MANIFEST}")


# ── replay plumbing ─────────────────────────────────────────────────────────


class ReplayProbe:
    """Thin wrapper over ``upstream_replay.Tape`` that records per-case deltas."""

    def __init__(self, tape):
        self.tape = tape
        self._hit_mark = 0
        self._miss_mark = 0
        self.cases: list[dict] = []

    def reset(self) -> None:
        self._hit_mark = len(self.tape.hits)
        self._miss_mark = len(self.tape.misses)

    def delta(self) -> tuple[list[str], list[str]]:
        return (
            list(self.tape.hits[self._hit_mark:]),
            list(self.tape.misses[self._miss_mark:]),
        )

    def snapshot(self, case: str, *, extra: dict | None = None) -> dict:
        hits, misses = self.delta()
        record = {
            "case": case,
            "hits": hits,
            "hit_count": len(hits),
            "misses": misses,
            "miss_count": len(misses),
            "hit_rate": round(len(hits) / (len(hits) + len(misses)), 6)
            if (hits or misses)
            else None,
        }
        if extra:
            record.update(extra)
        self.cases.append(record)
        return record


async def _fresh_db(modules, *, data_dir: Path):
    """Point settings at a throwaway data dir and (re)create the schema."""
    from app.config import settings

    settings.data_dir = str(data_dir)
    await modules["database"].close_db_pool()
    await modules["database"].init_db()
    return await modules["database"].get_db()


async def _insert_movie(db, *, folder: str, code: str = "X-01", local_metadata: str = "{}",
                         content_role: str = "main", title=None, media_root: str = SYNTH_ROOT,
                         path_name: str = "movie.mkv", tmdb_id=None, tmdb_type=None,
                         scraper_source=None, source_id=None, cover_local=None,
                         cover_remote=None, javdb_url=None) -> None:
    await db.execute(
        """INSERT INTO movies (path, code, title, folder_levels, media_root, local_metadata,
                               content_role, tmdb_id, tmdb_type, scraper_source, source_id,
                               cover_local, cover_remote, javdb_url, clean_title, display_title)
           VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)""",
        (
            f"{media_root}/{folder}/{path_name}", code, title, folder, media_root,
            local_metadata, content_role, tmdb_id, tmdb_type, scraper_source, source_id,
            cover_local, cover_remote, javdb_url, None, None,
        ),
    )


# ── dataset 1: chain structure (pure functions) ─────────────────────────────


CHAIN_INPUTS = [
    None, "", "auto", "AUTO", "  auto  ", "tmdb", "TMDB", "tmdb_movie", "tmdb_tv",
    "tmdb_collection", "bangumi", "javdatabase", "none", "None", "  none  ",
    "bogus", "plugin_x", "tmdb_tv_search", "tmdb_movie_search",
]


def build_chain_structure(modules) -> dict:
    """``normalize_scraper_name`` + ``build_fallback_chain`` on a pristine registry."""
    scanner = modules["scanner"]
    scraper_plugins = modules["scraper_plugins"]
    rows = []
    for value in CHAIN_INPUTS:
        normalized = scanner.normalize_scraper_name(value)
        rows.append({
            "input": value,
            "normalized": normalized,
            "chain": scanner.build_fallback_chain(value),
            "rescrape_chain": scanner.build_configured_rescrape_chain(value),
        })
    return {
        "schema": SCHEMA_VERSION,
        "builtin_scraper_names_sorted": sorted(scraper_plugins.BUILTIN_SCRAPER_PLUGIN_NAMES),
        "reserved_scraper_aliases_sorted": sorted(scraper_plugins.RESERVED_SCRAPER_ALIASES),
        "default_scraper_name": scraper_plugins.default_scraper_name_sync(),
        "auto_manual_search_chain": [list(item) for item in scanner._AUTO_MANUAL_SEARCH_CHAIN],
        "rows": rows,
        "notes": {
            "source": "scanner.py:187-232 (normalize_scraper_name / build_fallback_chain / "
            "build_configured_rescrape_chain), scraper_plugins.py:23-36 (name sets)",
            "auto_is_opaque": "build_fallback_chain('auto') == ['auto']; the real cross-source "
            "order lives inside AutoScraper.full_scrape (auto_scraper.py:19-101), not in the chain.",
            "tmdb_collection": "defaults to [] in the library chain (scanner.py:210-211) but is a "
            "one-element chain in the rescrape chain (scanner.py:228-229).",
            "bangumi_tail": "bangumi appends tmdb_tv_search / tmdb_movie_search only when the "
            "builtin tmdb_tv / tmdb_movie plugins are available (scanner.py:212-218).",
            "unknown_names": "an unknown name normalizes to default_scraper_name_sync(), which is "
            "'auto' while the auto builtin row is enabled (scraper_plugins.py:126-141).",
        },
    }


async def build_chain_under_plugin_states(modules, workdir: Path) -> dict:
    """Re-run the chain builder with individual built-in scrapers disabled/hidden.

    ``is_builtin_scraper_available_sync`` reads ``scraper_plugins`` rows with a
    **new sync sqlite3 connection per call** (F-02); flipping ``enabled`` /
    ``deleted`` in the table therefore changes the chain and is observable.
    """
    scanner = modules["scanner"]
    scraper_plugins = modules["scraper_plugins"]
    database = modules["database"]
    from app.config import settings

    settings.data_dir = str(workdir / "plugins")
    await database.close_db_pool()
    await database.init_db()
    await scraper_plugins.sync_builtin_plugin_rows()
    db = await database.get_db()

    names = ["auto", "tmdb_movie", "tmdb_tv", "tmdb_collection", "bangumi",
             "javdatabase", "none"]
    probes = ["auto", "tmdb", "tmdb_movie", "tmdb_tv", "tmdb_collection",
              "bangumi", "javdatabase", "none", "bogus"]

    def observe(label: str) -> dict:
        return {
            "state": label,
            "available": {
                name: scraper_plugins.is_builtin_scraper_available_sync(name)
                for name in names
            },
            "control_rows": {
                key: {
                    "enabled": bool(value.get("enabled")),
                    "deleted": bool(value.get("deleted")),
                    "builtin": bool(value.get("builtin")),
                }
                for key, value in sorted(
                    scraper_plugins.builtin_plugin_control_rows_sync().items()
                )
            },
            "default_scraper_name": scraper_plugins.default_scraper_name_sync(),
            "chains": {
                probe: {
                    "normalized": scanner.normalize_scraper_name(probe),
                    "chain": scanner.build_fallback_chain(probe),
                }
                for probe in probes
            },
        }

    states = [observe("all_enabled")]
    mutations = [
        ("tmdb_movie_disabled", "UPDATE scraper_plugins SET enabled=0 WHERE name='tmdb_movie'"),
        ("bangumi_disabled", "UPDATE scraper_plugins SET enabled=0 WHERE name='bangumi'"),
        ("auto_deleted", "UPDATE scraper_plugins SET deleted=1 WHERE name='auto'"),
        ("tmdb_tv_disabled", "UPDATE scraper_plugins SET enabled=0 WHERE name='tmdb_tv'"),
        ("none_deleted", "UPDATE scraper_plugins SET deleted=1 WHERE name='none'"),
        ("all_disabled", "UPDATE scraper_plugins SET enabled=0"),
    ]
    for label, sql in mutations:
        await db.execute(sql)
        await db.commit()
        states.append(observe(label))
    await database.close_db_pool()

    return {
        "schema": SCHEMA_VERSION,
        "states": states,
        "notes": {
            "source": "scanner.py:187-221 + scraper_plugins.py:114-141",
            "why_it_matters": "each availability probe opens a new sync sqlite3 connection "
            "(F-02: scraper_plugins.py:323-348); build_fallback_chain('bangumi') makes 3 of "
            "them, normalize_scraper_name 1, so a single folder costs several blocking "
            "connections inside the event loop.",
            "deleted_builtin": "deleted=1 makes the row invisible AND falls back to the next "
            "built-in in default_scraper_name_sync (scraper_plugins.py:126-141).",
            "none_is_not_special_cased_in_valid_scraper": "database._valid_scraper "
            "(database.py:99-104) resolves an invalid library value through the same "
            "default_scraper_name_sync, so hiding the 'none' row turns a library that was "
            "explicitly set to 'none' back into 'auto'.",
        },
    }


# ── dataset 2: registry semantics ───────────────────────────────────────────


def build_registry_snapshot(modules) -> dict:
    registry = modules["registry"]
    infos = []
    for info in registry.list_scrapers():
        infos.append({
            "name": info.name,
            "label": info.label,
            "supported_media_types": list(info.supported_media_types),
            "requires_api_key": bool(info.requires_api_key),
            "enabled": bool(info.enabled),
        })
    infos.sort(key=lambda item: item["name"])

    normalize = {}
    for value in [None, "", "tmdb", "TMDB", " tmdb ", "tmdb_movie", "auto", "bogus"]:
        normalize[repr(value)] = registry._normalize_name(value)

    errors = {}
    for value in [None, "", "tmdb", "bogus", "none", "tmdb_collection", "javdatabase"]:
        try:
            scraper = registry.get_scraper(value)
            errors[repr(value)] = {"ok": True, "name": getattr(scraper, "name", None)}
        except KeyError as exc:
            errors[repr(value)] = {"ok": False, "error_type": "KeyError", "message": str(exc)}
        except Exception as exc:  # pragma: no cover - defensive
            errors[repr(value)] = {"ok": False, "error_type": type(exc).__name__, "message": str(exc)}

    return {
        "schema": SCHEMA_VERSION,
        "scrapers": infos,
        "count": len(infos),
        "normalize_name": normalize,
        "get_scraper": errors,
        "notes": {
            "source": "scrapers/registry.py:41-63,178-185",
            "alias": "_normalize_name maps 'tmdb' -> 'tmdb_movie' (registry.py:178-182) and is "
            "the only alias; 'tmdb_tv_search' / 'tmdb_movie_search' are chain pseudo-steps, "
            "not registered scrapers, so get_scraper() raises KeyError for them.",
            "module_level_init": "registry.py:185 calls ensure_builtin_scrapers() at import "
            "time, so the registry is populated before any route runs; refresh_scraper_plugins "
            "clears and rebuilds it (registry.py:81-86).",
            "enabled_flag": "ScraperInfo.enabled comes from the plugin.json manifest "
            "(registry.load_builtin_scraper:142), not from the DB control row; a built-in that "
            "is disabled in the DB is not in this list at all.",
        },
    }


async def build_none_and_cache_policy(modules, workdir: Path) -> dict:
    """``none`` scraper semantics + the ``bypass_cache`` ContextVar."""
    cache_policy = modules["cache_policy"]
    database = modules["database"]
    scanner = modules["scanner"]
    from app.config import settings

    settings.data_dir = str(workdir / "cachepolicy")
    await database.close_db_pool()
    await database.init_db()

    db = await database.get_db()
    await database.set_scraper_cache("tmdb", "probe-key", {"v": 1})
    fresh = await database.get_scraper_cache("tmdb", "probe-key", 168)
    with cache_policy.bypass_scraper_cache():
        inside_flag = cache_policy.should_bypass_scraper_cache()
        inside_read = await database.get_scraper_cache("tmdb", "probe-key", 168)
        await database.set_scraper_cache("tmdb", "written-under-bypass", {"v": 2})
        with cache_policy.bypass_scraper_cache():
            nested_flag = cache_policy.should_bypass_scraper_cache()
    after_flag = cache_policy.should_bypass_scraper_cache()
    bypass_written = await database.get_scraper_cache("tmdb", "written-under-bypass", 168)
    await database.set_scraper_cache("tmdb", "probe-key", [])
    empty_read = await database.get_scraper_cache("tmdb", "probe-key", 168)
    cur = await db.execute("SELECT source, query FROM scraper_cache ORDER BY source, query")
    remaining = [dict(row) for row in await cur.fetchall()]
    cache_sequence = {
        "read_without_bypass": fresh,
        "flag_inside_bypass": inside_flag,
        "read_inside_bypass": inside_read,
        "nested_bypass_flag": nested_flag,
        "flag_after_context": after_flag,
        "write_under_bypass_is_persisted": bypass_written,
        "read_after_empty_payload_write": empty_read,
        "cache_rows_after_empty_write": remaining,
    }

    # cached_task: single-flight only while the task is still in flight
    calls = {"count": 0}

    class ProbeScraper(modules["scraper_base"].BaseScraper):
        name = "probe_scraper"

        async def factory(self):
            calls["count"] += 1
            await asyncio.sleep(0.01)
            return "value"

    scraper = ProbeScraper()
    first = await scraper.cached_task(("seq",), scraper.factory)
    second = await scraper.cached_task(("seq",), scraper.factory)
    sequential_calls = calls["count"]

    calls["count"] = 0
    concurrent_values = await asyncio.gather(
        scraper.cached_task(("par",), scraper.factory),
        scraper.cached_task(("par",), scraper.factory),
        scraper.cached_task(("par",), scraper.factory),
    )
    concurrent_calls = calls["count"]

    with cache_policy.bypass_scraper_cache():
        calls["count"] = 0
        under_bypass = await scraper.cached_task(("seq",), scraper.factory)
        bypass_calls = calls["count"]

    cached_task_sequence = {
        "two_sequential_same_key": {
            "factory_calls": sequential_calls,
            "first": first,
            "second": second,
            "conclusion": "the entry is popped as soon as the task is done "
            "(base.py:173-179), so sequential callers do NOT dedupe.",
        },
        "three_concurrent_same_key": {
            "factory_calls": concurrent_calls,
            "values": list(concurrent_values),
            "conclusion": "concurrent callers of the same key share one task "
            "(base.py:164-172) - this is the per-process de-duplication of duplicate "
            "requests, not a result cache.",
        },
        "under_bypass": {
            "factory_calls": bypass_calls,
            "value": under_bypass,
            "conclusion": "cached_task bypasses the task cache entirely when the ContextVar is "
            "set (base.py:161-162).",
        },
    }

    # `none` library: scrape_for_library must short-circuit with status=disabled
    root = SYNTH_ROOT + "-none"
    await _insert_movie(db, folder="Show", media_root=root, title="Old")
    await db.execute(
        "INSERT INTO library_settings (media_root, scraper, enabled) VALUES (?,?,?)",
        (root, "none", 1),
    )
    await db.commit()
    progress: dict = {}
    original = scanner._set_scan_progress

    def spy(media_root, **fields):
        progress.update(fields)
        original(media_root, **fields)

    scanner._set_scan_progress = spy
    try:
        await scanner.scrape_for_library(root)
    finally:
        scanner._set_scan_progress = original
        scanner._scan_progress.pop(root, None)
    lib = await database.get_library_settings(root)
    none_sequence = {
        "get_library_settings_scraper": lib.get("scraper") if lib else None,
        "progress_after_call": progress,
    }
    await database.close_db_pool()

    return {
        "schema": SCHEMA_VERSION,
        "cache_policy": {
            "source": "scraper_cache_policy.py:8-21 + database.py:1401-1441",
            "context_var_type": repr(type(cache_policy._bypass_scraper_cache)).split(".")[-1],
            "sequence": cache_sequence,
        },
        "cached_task": {
            "source": "scrapers/base.py:81-83,156-179",
            "sequence": cached_task_sequence,
        },
        "none_library": {
            "source": "scanner.py:503-513",
            "sequence": none_sequence,
        },
        "notes": {
            "bypass_read_only": "bypass_scraper_cache() only skips the *read* "
            "(database.get_scraper_cache returns None at database.py:1406-1407); writes still "
            "go through set_scraper_cache because that function has no bypass check "
            "(database.py:1430-1441).",
            "contextvar_leaks_across_tasks": "ContextVar is per-asyncio-task; an entry point "
            "that wraps a *recursive call* (run_scan_for_root / rescrape_movie / "
            "rescrape_folder / apply_folder_scrape_result / rescrape_movie_manual / "
            "rescrape_folder_manual) relies on the recursion happening in the same task, which "
            "holds because it is a plain `await`, but NOT for children spawned with "
            "asyncio.create_task.",
            "empty_payload": "set_scraper_cache deletes the row for {} / [] / None "
            "(database.py:1401-1403,1430-1437); get_scraper_cache also deletes a stale empty "
            "row it finds (database.py:1422-1425).",
        },
    }


# ── dataset 3: accept predicate ─────────────────────────────────────────────


ACCEPT_CASES = [
    # (chain_step, payload overrides, folder, expected note)
    ("tmdb_movie", {"title": "Show", "original_title": ""}, "Show", "title exact"),
    ("tmdb_movie", {"title": "SHOW (2019)", "original_title": ""}, "Show", "title cleaned"),
    ("tmdb_movie", {"title": "Completely Different", "original_title": ""}, "Show", "title mismatch"),
    ("tmdb_movie", {"title": "Completely Different", "original_title": "Show"}, "Show",
     "original_title match"),
    ("tmdb_movie", {"title": "Completely Different", "_exact_match": True}, "Show", "exact flag"),
    ("tmdb_movie", {"title": "Completely Different", "_search_match_passed": True}, "Show",
     "search flag"),
    ("tmdb_movie", {"title": "Completely Different", "_exact_match": True, "_search_match_passed": True},
     "Show", "both flags"),
    ("auto", {"title": "Completely Different", "_exact_match": True}, "Show", "auto + exact"),
    ("bangumi", {"title": "Completely Different", "_search_match_passed": True}, "Show",
     "bangumi + search flag"),
    ("javdatabase", {"title": "Completely Different"}, "Show", "javdatabase bypasses title match"),
    ("plugin_x", {"title": "Completely Different", "_search_match_passed": True}, "Show",
     "plugin + search flag"),
    ("plugin_x", {"title": "Completely Different"}, "Show", "plugin, no flag"),
    ("tmdb_tv_search", {"title": "Show", "original_title": ""}, "Show", "tmdb_tv_search step"),
    ("tmdb_movie_search", {"title": "Show", "original_title": ""}, "Show", "tmdb_movie_search step"),
    ("tmdb_movie", {"title": "", "original_title": "Show"}, "Show", "empty title is rejected before the predicate"),
    ("tmdb_movie", {"title": "Show", "code": "ABC-123"}, "Show", "code substring match"),
    ("tmdb_movie", {"title": "其他名字", "original_title": ""}, "Show", "CJK/romaji strategies"),
]


async def build_accept_predicate(modules, workdir: Path) -> dict:
    """Drive ``scrape_for_library`` with a recording fake and observe the accept branch.

    The predicate itself (``scanner.py:664-670``) is **also** evaluated inline so
    the golden carries the boolean expression, not just its effect.
    """
    scanner = modules["scanner"]
    database = modules["database"]
    title_match = modules["title_match"]
    from app.config import settings

    class RecordingScraper:
        def __init__(self, name, payload):
            self.name = name
            self.payload = payload
            self.calls: list[dict] = []

        async def full_scrape(self, search_name, *, code="", candidate_names=None, movie=None):
            self.calls.append({
                "search_name": search_name,
                "code": code,
                "candidate_names": list(candidate_names or []),
                "movie_keys": sorted((movie or {}).keys()),
            })
            return dict(self.payload) if self.payload is not None else None

    cases = []
    # one DB + one root per case keeps the state isolation trivial
    for index, (step, overrides, folder, note) in enumerate(ACCEPT_CASES):
        root = f"{SYNTH_ROOT}-accept-{index}"
        await database.close_db_pool()
        settings.data_dir = str(workdir / "accept" / f"db{index}")
        await database.init_db()

        payload = {
            "source": "tmdb" if step.startswith("tmdb") else step,
            "scraper_source": step,
            "source_id": "999",
            "title": "Show",
            "original_title": "",
            "_exact_match": False,
            "_search_match_passed": False,
        }
        payload.update(overrides)
        payload.setdefault("code", "X-01")

        applied: list[dict] = []
        fake = RecordingScraper(step, payload)
        original_apply = scanner._apply_scraped_data
        original_get_scraper = scanner.get_scraper
        original_chain = scanner.build_fallback_chain

        async def spy_apply(folder_levels, data, media_root="", replace=False):
            applied.append({
                "folder_levels": folder_levels,
                "media_root": media_root,
                "replace": replace,
                "title": data.get("title"),
                "source": data.get("source"),
                "source_id": data.get("source_id"),
            })
            return 0

        scanner.get_scraper = lambda name, _f=fake: _f
        scanner.build_fallback_chain = lambda preferred, _s=step: [_s]
        scanner._apply_scraped_data = spy_apply
        try:
            db = await database.get_db()
            await _insert_movie(db, folder=folder, media_root=root,
                                code=payload.get("code") or "X-01")
            await db.execute(
                "INSERT INTO library_settings (media_root, scraper, enabled) VALUES (?,?,?)",
                (root, "auto", 1),
            )
            await db.commit()
            await scanner.scrape_for_library(root)
            cur = await db.execute(
                "SELECT title, pending_review, review_candidates, scraper_source "
                "FROM movies WHERE media_root=? ORDER BY id",
                (root,),
            )
            rows = [dict(row) for row in await cur.fetchall()]
        finally:
            scanner._apply_scraped_data = original_apply
            scanner.get_scraper = original_get_scraper
            scanner.build_fallback_chain = original_chain
            scanner._scan_progress.pop(root, None)

        data = dict(payload)
        expression = {
            "step_is_javdatabase": step == "javdatabase",
            "_exact_match": bool(data.get("_exact_match")),
            "_search_match_passed": bool(data.get("_search_match_passed")),
            "title_matches_title": title_match.title_matches(
                data.get("title", ""), folder, data.get("code")
            ),
            "title_matches_original_title": title_match.title_matches(
                data.get("original_title", ""), folder, data.get("code")
            ),
        }
        accepted = bool(
            expression["step_is_javdatabase"]
            or expression["_exact_match"]
            or expression["_search_match_passed"]
            or expression["title_matches_title"]
            or expression["title_matches_original_title"]
        )
        row = rows[0] if rows else {}
        cases.append({
            "case": step,
            "note": note,
            "folder_name": folder,
            "payload": {
                key: data.get(key)
                for key in ("source", "scraper_source", "source_id", "title",
                            "original_title", "_exact_match", "_search_match_passed")
            },
            "expression": expression,
            "predicate_result": accepted,
            "scraper_calls": fake.calls,
            "applied": applied,
            "apply_reached": bool(applied),
            "db_title_after": row.get("title"),
            "pending_review_after": row.get("pending_review"),
            "review_candidates_after": row.get("review_candidates"),
            "scraper_source_after": row.get("scraper_source"),
            "relaxed_accept_marked": bool(row.get("pending_review")),
        })

    await database.close_db_pool()
    return {
        "schema": SCHEMA_VERSION,
        "cases": cases,
        "predicate_source": "scanner.py:664-670 (library scrape) / scanner.py:1104-1110 (single movie rescrape)",
        "relaxed_accept_source": "scanner.py:712-736 (library scrape) / scanner.py:1126-1150 (rescrape)",
        "notes": {
            "short_circuit_order": "`sb == 'javdatabase'` is first and therefore accepts ANY "
            "javdatabase payload that has a non-empty title; the other four terms are ORed "
            "with short-circuit, so the order only matters for logging, not for the result.",
            "empty_title_precedes_predicate": "`if not data or not data.get('title'): continue` "
            "(scanner.py:661-663) runs BEFORE the predicate, so a payload with title='' is "
            "treated as 'no result' and logged as such.",
            "relaxed_accept": "a payload that passes only through _search_match_passed while "
            "title_matches() is false is still applied AND flagged pending_review=1 with a JSON "
            "review_candidates blob (scanner.py:712-736).",
            "javdatabase_extra_gate": "javdatabase is additionally gated upstream by "
            "JavdatabaseScraper.full_scrape returning None when the row's local_metadata has "
            "jav_code_explicit=false (javdatabase_scraper.py:71-72,151-165), and libraries must "
            "have scraper='javdatabase' (scanner.py:235-242).",
        },
    }


async def build_scan_skip_rules(modules, workdir: Path) -> dict:
    """Which rows ``scrape_for_library`` even considers (the skip ladder)."""
    scanner = modules["scanner"]
    database = modules["database"]
    title_match = modules["title_match"]
    from app.config import settings

    cases = [
        ("plain", {}),
        ("special_content_role", {"content_role": "special"}),
        ("empty_folder_levels", {"folder": ""}),
        ("local_data_present", {"local_metadata": json.dumps({"title": "Local"}),
                                "cover_local": "abc123.jpg"}),
        ("local_metadata_only", {"local_metadata": json.dumps({"title": "Local"})}),
        ("complete_scraped_data", {"title": "Title", "cover_local": "abc.jpg", "tmdb_id": 603}),
        ("complete_via_source_id", {"title": "Title", "cover_remote": "http://x/y.jpg",
                                    "source_id": "9"}),
        ("season_folder", {"folder": "Show/Season 1"}),
    ]
    rows = []
    for index, (label, kwargs) in enumerate(cases):
        root = f"{SYNTH_ROOT}-skip-{index}"
        await database.close_db_pool()
        settings.data_dir = str(workdir / "skip" / f"db{index}")
        await database.init_db()

        options = dict(kwargs)
        folder = options.pop("folder", "Show")
        calls: list[dict] = []

        class Fake:
            name = "tmdb_movie"

            async def full_scrape(self, search_name, *, code="", candidate_names=None, movie=None):
                calls.append({"search_name": search_name})
                return None

        fake = Fake()
        applied: list = []
        original_apply = scanner._apply_scraped_data
        original_get_scraper = scanner.get_scraper
        original_chain = scanner.build_fallback_chain
        original_progress = scanner._set_scan_progress
        progress: dict = {}

        def spy_progress(media_root, **fields):
            progress.update(fields)
            original_progress(media_root, **fields)

        async def fake_apply(*args, **kwargs):
            applied.append(args)
            return 0

        scanner.get_scraper = lambda name, _f=fake: _f
        scanner.build_fallback_chain = lambda preferred: ["tmdb_movie"]
        scanner._apply_scraped_data = fake_apply
        scanner._set_scan_progress = spy_progress
        try:
            db = await database.get_db()
            await _insert_movie(db, folder=folder, media_root=root, **options)
            await db.execute(
                "INSERT INTO library_settings (media_root, scraper, enabled) VALUES (?,?,?)",
                (root, "auto", 1),
            )
            await db.commit()
            cur = await db.execute(
                """SELECT id, code, folder_levels, path, title, cover_local, cover_remote,
                          javdb_url, local_metadata, tmdb_id, tmdb_type, tmdb_season,
                          tmdb_episode, clean_title, episode_number, display_title,
                          source_id, bangumi_id, javdb_id, content_role
                   FROM movies WHERE media_root=?""",
                (root,),
            )
            row = dict(await cur.fetchone())
            await scanner.scrape_for_library(root)
        finally:
            scanner._apply_scraped_data = original_apply
            scanner.get_scraper = original_get_scraper
            scanner.build_fallback_chain = original_chain
            scanner._set_scan_progress = original_progress
            scanner._scan_progress.pop(root, None)

        rows.append({
            "case": label,
            "row_folder_levels": row["folder_levels"],
            "row_content_role": row["content_role"],
            "has_local_data": title_match.has_local_data(row),
            "has_complete_scraped_data": title_match.has_complete_scraped_data(row),
            "folder_name": Path(row["folder_levels"]).name if row["folder_levels"] else "",
            "scraper_calls": calls,
            "scraper_called": bool(calls),
            "apply_called": bool(applied),
            "progress": {
                key: progress.get(key)
                for key in ("status", "total", "skipped", "success", "failed")
            },
        })
    await database.close_db_pool()

    return {
        "schema": SCHEMA_VERSION,
        "cases": rows,
        "notes": {
            "sql_filter": "scrape_for_library selects only "
            "`COALESCE(content_role, 'main') != 'special'` (scanner.py:519-525), so a special "
            "row never reaches the per-folder loop at all.",
            "dedupe": "rows are collapsed by folder_levels keeping the first row in SELECT "
            "order (scanner.py:531-538); DISTINCT is in the SQL but the dedupe is per folder.",
            "skip_ladder": "cancel flag (scanner.py:572-577) -> empty folder name (:585-590) -> "
            "has_local_data (:592-598) -> has_complete_scraped_data (:600-606). Each skip "
            "increments skipped and done without incrementing failed.",
            "has_local_data": "title_match.py:504-508 — needs meaningful local_metadata AND a "
            "cover_local whose string length is <= 64 or whose file exists.",
            "has_complete_scraped_data": "title_match.py:511-521 — title AND (cover_local OR "
            "cover_remote) AND one of tmdb_id/source_id/bangumi_id/javdb_id/javdb_url.",
            "season_folder": "a season-looking folder is searched under its parent name "
            "(scanner.py:608-619) but the DB update covers folder_levels + descendants "
            "(scanner.py:422-428).",
        },
    }


# ── dataset 4: fixture ladder (recorded upstream, real code) ────────────────


# Each rung is a *single folder* with a library scraper value, taken from the
# recordings under fixtures/upstream.  The point is to prove which data source
# answers, in which step, and whether the answer is accepted.
FIXTURE_LADDER = [
    {
        "case": "tmdb_id_exact_movie",
        "folder_levels": "Anime/Movie [tmdbid=603]",
        "code": "X-01",
        "library_scraper": "tmdb_movie",
        "local_metadata": "{}",
        "expected_source": "tmdb",
    },
    {
        "case": "tmdb_id_exact_tv",
        "folder_levels": "Movies/TV [tmdbid=tv:1399]",
        "code": "X-01",
        "library_scraper": "tmdb_tv",
        "local_metadata": "{}",
        "expected_source": "tmdb",
    },
    {
        "case": "auto_imdb_id",
        "folder_levels": "The Matrix tt0133093",
        "code": "X-01",
        "library_scraper": "auto",
        "local_metadata": "{}",
        "expected_source": "tmdb",
    },
    {
        "case": "javdatabase_explicit_code",
        "folder_levels": "SSIS-001",
        "code": "SSIS-001",
        "library_scraper": "javdatabase",
        "local_metadata": json.dumps({"jav_code_explicit": True}),
        "expected_source": "javdatabase",
    },
    {
        "case": "javdatabase_no_such_code",
        "folder_levels": "ZZZZ-999",
        "code": "ZZZZ-999",
        "library_scraper": "javdatabase",
        "local_metadata": json.dumps({"jav_code_explicit": True}),
        "expected_source": None,
    },
    {
        "case": "tmdb_title_search_has_candidates",
        "folder_levels": "Dune",
        "code": "X-01",
        "library_scraper": "auto",
        "local_metadata": "{}",
        "expected_source": "tmdb",
    },
    {
        "case": "tmdb_title_search_no_candidates",
        "folder_levels": "The.Matrix.1999.1080p.BluRay.x264",
        "code": "X-01",
        "library_scraper": "auto",
        "local_metadata": "{}",
        "expected_source": None,
    },
    {
        "case": "bangumi_search_has_candidates",
        "folder_levels": "白箱",
        "code": "X-01",
        "library_scraper": "bangumi",
        "local_metadata": "{}",
        "expected_source": None,
    },
    {
        "case": "bangumi_search_empty",
        "folder_levels": "zzzz-no-such-anime-zzzz",
        "code": "X-01",
        "library_scraper": "bangumi",
        "local_metadata": "{}",
        "expected_source": None,
    },
    {
        "case": "tmdb_collection_library",
        "folder_levels": "The Matrix",
        "code": "X-01",
        "library_scraper": "tmdb_collection",
        "local_metadata": "{}",
        "expected_source": None,
    },
]


async def build_fixture_ladder(modules, probe: ReplayProbe, workdir: Path) -> dict:
    """Run the real ``scrape_for_library`` against the real A7 recordings."""
    scanner = modules["scanner"]
    database = modules["database"]
    from app.config import settings

    results = []
    for index, rung in enumerate(FIXTURE_LADDER):
        root = f"{SYNTH_ROOT}-ladder-{index}"
        await database.close_db_pool()
        settings.data_dir = str(workdir / "ladder" / f"db{index}")
        await database.init_db()

        db = await database.get_db()
        await _insert_movie(
            db,
            folder=rung["folder_levels"],
            code=rung["code"],
            local_metadata=rung["local_metadata"],
            media_root=root,
        )
        await db.execute(
            "INSERT INTO library_settings (media_root, scraper, enabled) VALUES (?,?,?)",
            (root, rung["library_scraper"], 1),
        )
        await db.commit()
        chain = scanner.build_fallback_chain(rung["library_scraper"])
        probe.reset()
        await scanner.scrape_for_library(root)
        snapshot = probe.snapshot(
            f"fixture_ladder/{rung['case']}",
            extra={"section": "fixture_ladder", "library_scraper": rung["library_scraper"]},
        )
        hits, misses = snapshot["hits"], snapshot["misses"]
        cur = await db.execute(
            """SELECT title, scraper_source, source_id, tmdb_id, tmdb_type,
                      bangumi_id, javdb_id, pending_review, cover_local
               FROM movies WHERE media_root=?""",
            (root,),
        )
        after = dict(await cur.fetchone())
        results.append({
            "case": rung["case"],
            "folder_levels": rung["folder_levels"],
            "code": rung["code"],
            "library_scraper": rung["library_scraper"],
            "local_metadata": rung["local_metadata"],
            "chain": chain,
            "expected_source": rung["expected_source"],
            "source_matched_expectation": (after["scraper_source"] == rung["expected_source"]),
            "observed": {
                "title": after["title"],
                "scraper_source": after["scraper_source"],
                "source_id": after["source_id"],
                "tmdb_id": after["tmdb_id"],
                "tmdb_type": after["tmdb_type"],
                "bangumi_id": after["bangumi_id"],
                "javdb_id": after["javdb_id"],
                "pending_review": after["pending_review"],
                "cover_local": after["cover_local"],
            },
            "replay": {"hits": hits, "misses": misses},
        })
    await database.close_db_pool()

    return {
        "schema": SCHEMA_VERSION,
        "rungs": results,
        "notes": {
            "why_real": "these rungs run the real ``scrape_for_library`` against the real "
            "recordings; nothing is faked, so a rung whose outcome is empty reflects a gap in "
            "``fixtures/upstream`` (see replay_coverage.json) rather than a behaviour choice.",
            "special_excluded": "a row with content_role='special' is filtered by SQL and never "
            "reaches a data source (see scan_skip_rules.json).",
            "cover_download": "the expected cover-cache request is "
            "image.tmdb.org/t/p/w500/<poster>; only the two posters that A7 recorded are in the "
            "tape, so a rung can miss on the image CDN even when its metadata request hit.",
            "source_matched_expectation": "expected_source is what the chain *should* answer "
            "with given the recordings; a False value is a replay gap, not a rule difference. "
            "The Rust port must reproduce the observed column values, and replay_coverage.json "
            "must be consulted before treating a rung as a behavioural assertion.",
        },
    }


# ── dataset 5: concurrency ──────────────────────────────────────────────────


CONCURRENCY_MATRIX = [
    (8, 16),
    (2, 3),
    (4, 2),
    (1, 100),
    (100, 1),
    (0, 0),
    (None, 8),
    ("abc", 8),
]


def build_replay_coverage(modules, probe: ReplayProbe) -> dict:
    """The honest hit-rate report: what hit, what missed, and why each rung stopped."""
    total_hits = len(probe.tape.hits)
    total_misses = len(probe.tape.misses)
    return {
        "schema": SCHEMA_VERSION,
        "tape": {
            "path": "fixtures/upstream/tape.jsonl",
            "recordings": len(probe.tape),
            "capabilities": probe.tape.capabilities(),
        },
        "totals": {
            "hits": total_hits,
            "misses": total_misses,
            "hit_rate": round(total_hits / (total_hits + total_misses), 6)
            if (total_hits + total_misses)
            else None,
        },
        "per_case": probe.cases,
        "distinct_misses": _sorted_unique(probe.tape.misses),
        "distinct_hits": _sorted_unique(probe.tape.hits),
        "notes": {
            "a5_lesson": "A7 recorded a fixed set of URLs (48 recordings); scan-derived search "
            "queries are produced by title_match.build_search_queries, so a recorded search for "
            "'Dune' only hits if the fixture folder name cleans to exactly 'Dune'. This golden "
            "therefore uses folder names taken from the recordings where a rule needs a real "
            "answer, and reports every miss instead of substituting a response.",
            "no_fabrication": "a miss is recorded as a miss. The script never patches a "
            "response in to make a rung pass.",
            "search_never_hits_by_accident": "a query that does not exist in the tape is "
            "answered with OfflineMissError, which the scrapers' broad ``except Exception`` "
            "turns into an empty result; that is why a miss looks identical to 'no candidates' "
            "in the ladder's observed columns.",
        },
    }


async def build_concurrency(modules, workdir: Path) -> dict:
    """Measure the effective concurrency for each (per-library, global) pair.

    A fake scraper records how many calls are in flight simultaneously; the
    ``active_concurrency`` progress field is sampled through
    ``_set_scan_progress``.
    """
    scanner = modules["scanner"]
    database = modules["database"]
    from app.config import settings

    rows = []
    for index, (per_lib, glob) in enumerate(CONCURRENCY_MATRIX):
        root = f"{SYNTH_ROOT}-conc-{index}"
        await database.close_db_pool()
        settings.data_dir = str(workdir / "conc" / f"db{index}")
        await database.init_db()
        settings.scrape_concurrency_per_library = per_lib
        settings.scrape_global_concurrency = glob
        scanner._global_scrape_semaphore = None
        scanner._global_scrape_limit = 0

        state = {"in_flight": 0, "max_in_flight": 0}
        active_samples: list[int] = []

        class SlowScraper:
            name = "tmdb_movie"

            async def full_scrape(self, search_name, *, code="", candidate_names=None, movie=None):
                state["in_flight"] += 1
                state["max_in_flight"] = max(state["max_in_flight"], state["in_flight"])
                await asyncio.sleep(0.01)
                state["in_flight"] -= 1
                return None

        fake = SlowScraper()
        original_get_scraper = scanner.get_scraper
        original_chain = scanner.build_fallback_chain
        original_progress = scanner._set_scan_progress
        scanner.get_scraper = lambda name, _f=fake: _f
        scanner.build_fallback_chain = lambda preferred: ["tmdb_movie"]

        def spy_progress(media_root, **fields):
            if "active_concurrency" in fields and fields["active_concurrency"] is not None:
                active_samples.append(fields["active_concurrency"])
            original_progress(media_root, **fields)

        scanner._set_scan_progress = spy_progress
        try:
            db = await database.get_db()
            for i in range(10):
                await _insert_movie(db, folder=f"f{i:02d}", media_root=root,
                                    path_name=f"e{i:02d}.mkv")
            await db.execute(
                "INSERT INTO library_settings (media_root, scraper, enabled) VALUES (?,?,?)",
                (root, "auto", 1),
            )
            await db.commit()
            await scanner.scrape_for_library(root)
            progress = dict(scanner._scan_progress.get(root) or {})
        finally:
            scanner.get_scraper = original_get_scraper
            scanner.build_fallback_chain = original_chain
            scanner._set_scan_progress = original_progress
            scanner._scan_progress.pop(root, None)

        rows.append({
            "per_library_setting": per_lib,
            "global_setting": glob,
            "effective_per_library": progress.get("per_library_concurrency"),
            "effective_global": progress.get("global_concurrency"),
            "max_scrapers_in_flight": state["max_in_flight"],
            "max_active_concurrency_reported": max(active_samples or [0]),
            "total_folders": 10,
        })

    settings.scrape_concurrency_per_library = 8
    settings.scrape_global_concurrency = 16
    scanner._global_scrape_semaphore = None
    scanner._global_scrape_limit = 0
    await database.close_db_pool()

    return {
        "schema": SCHEMA_VERSION,
        "rows": rows,
        "notes": {
            "source": "scanner.py:50-64 (_bounded_int / _get_global_scrape_semaphore), "
            "scanner.py:545-547 (two live semaphores), scanner.py:641-645 (nested acquisition)",
            "effective": "min(per_library, global) — the two semaphores are acquired nested "
            "(scanner.py:641-642), so the tighter one wins.",
            "bounded_int": "both values go through _bounded_int(value, default, minimum=1): a "
            "non-int falls back to the default (4 / 8) and anything <= 0 becomes 1 "
            "(scanner.py:50-55,545,60).",
            "global_semaphore_identity": "_get_global_scrape_semaphore rebuilds the semaphore "
            "whenever the configured limit changes (scanner.py:61-63); the object is process-wide "
            "and shared by every library in the same process.",
            "scraper_api_concurrency": "separate, per-upstream-module semaphores captured at "
            "import time: tmdb.py:12, bangumi.py:10, javdb.py:15 — all "
            "max(1, settings.scraper_api_concurrency) evaluated once, so a runtime change to the "
            "setting does NOT resize them.",
            "serialisation": "per-library serialisation is the asyncio.Lock in "
            "scanner._scan_locks (scanner.py:799-804, 917-927); it guards the whole "
            "scan+scrape run for one media_root, and a second call sets _scan_pending "
            "(scanner.py:918-921). A re-entrant _scan_pending triggers exactly one more loop "
            "iteration (scanner.py:966-969).",
            "write_serialisation": "_sqlite_write_semaphore (scanner.py:47) is held around "
            "_apply_scraped_data and cleanup, so writes are serial across libraries.",
            "javdatabase_spacing": "javdb._rate_limit (javdb.py:24-32) serialises requests per "
            "process with a monotonic clock and the internal javdb_request_interval (3.0 s "
            "default, config.py:59); it is not user-configurable (config.py:17-23).",
        },
    }


# ── dataset 6: auto-scrape scheduling and none/rescrape entry points ────────


def build_entry_points(modules) -> dict:
    scanner = modules["scanner"]
    auto_scrape = modules["auto_scrape"]
    database = modules["database"]

    auto_chain = [list(item) for item in scanner._AUTO_MANUAL_SEARCH_CHAIN]
    return {
        "schema": SCHEMA_VERSION,
        "entry_points": [
            {
                "caller": "main.run_startup_scan",
                "python": "main.py:75-101",
                "trigger": "startup",
                "bypass_cache": False,
                "reason": "run_scan_for_root defaults bypass_cache to trigger == 'manual' "
                          "(scanner.py:909-910); 'startup' is not 'manual'.",
                "scrape_entry": "scanner.scrape_for_library (scanner.py:957)",
            },
            {
                "caller": "main.api_scan",
                "python": "main.py:178-186",
                "trigger": "manual",
                "bypass_cache": True,
                "reason": "trigger == 'manual' -> recovers into bypass_scraper_cache() and "
                          "re-enters with bypass_cache=False (scanner.py:911-913).",
                "scrape_entry": "scanner.scrape_for_library",
            },
            {
                "caller": "watcher -> auto_scrape.AutoScrapeScheduler.schedule_roots",
                "python": "watcher.py:98,127,135 -> auto_scrape.py:122-145",
                "trigger": "watcher",
                "bypass_cache": False,
                "reason": "same default rule; the scheduler only drops roots when more than "
                          "MAX_CONCURRENT_AUTO_SCRAPES (=3, auto_scrape.py:15) tasks are active.",
                "scrape_entry": "scanner.scrape_for_library",
            },
            {
                "caller": "main.api_movie_rescrape -> scanner.rescrape_movie",
                "python": "main.py:428-433 -> scanner.py:1015-1018",
                "trigger": "manual",
                "bypass_cache": True,
                "reason": "rescrape_movie(bypass_cache=True) wraps the recursive call "
                          "(scanner.py:1015-1018); the chain is "
                          "build_configured_rescrape_chain (one source only).",
                "scrape_entry": "scanner.rescrape_movie loop (scanner.py:1083-1176)",
            },
            {
                "caller": "main.api_movie_manual_scrape -> scanner.rescrape_movie_manual",
                "python": "main.py:436-447 -> scanner.py:1179-1197",
                "trigger": "manual",
                "bypass_cache": True,
                "reason": "bypass_cache=True default; a source_id + preferred_scraper pair skips "
                          "the chain entirely (scanner.py:1220-1251).",
                "scrape_entry": "scanner.rescrape_movie_manual",
            },
            {
                "caller": "main.api_rescrape_folder -> scanner.rescrape_folder",
                "python": "main.py:452-465 -> scanner.py:1369-1372",
                "trigger": "manual",
                "bypass_cache": True,
                "reason": "delegates to rescrape_movie for a representative id, so the "
                          "single-source chain applies to every row in the folder.",
                "scrape_entry": "scanner.rescrape_movie",
            },
            {
                "caller": "main.api_rescrape_folder_manual -> scanner.rescrape_folder_manual",
                "python": "main.py:486-503 -> scanner.py:1541-1557",
                "trigger": "manual",
                "bypass_cache": True,
                "reason": "bypass_cache=True default; uses build_fallback_chain (library value) "
                          "or ['tmdb_movie', 'bangumi'] when the library is 'none' "
                          "(scanner.py:1585-1588).",
                "scrape_entry": "scanner.rescrape_folder_manual",
            },
            {
                "caller": "main.api_apply_folder_scrape -> scanner.apply_folder_scrape_result",
                "python": "main.py:507-523 -> scanner.py:1648-1666",
                "trigger": "manual",
                "bypass_cache": True,
                "reason": "bypass_cache=True default; detail fetch only, no title search.",
                "scrape_entry": "scanner._fetch_detail_legacy",
            },
            {
                "caller": "main.api_search_scrape -> scanner.search_for_scrape",
                "python": "main.py:468-483 -> scanner.py:1468-1497",
                "trigger": "manual",
                "bypass_cache": False,
                "reason": "search_for_scrape has no cache wrapper; it relies on whichever "
                          "ContextVar state the request task inherited, and a route task starts "
                          "with the default False.",
                "scrape_entry": "registry.get_scraper(...).search",
            },
        ],
        "auto_manual_search_chain": auto_chain,
        "auto_scrape_limits": {
            "max_concurrent_auto_scrapes": auto_scrape.MAX_CONCURRENT_AUTO_SCRAPES,
            "auto_scrape_exts_sorted": sorted(auto_scrape.AUTO_SCRAPE_EXTS),
            "structure_change_types_sorted": sorted(auto_scrape.STRUCTURE_CHANGE_TYPES),
            "default_watch_poll_delay_ms": auto_scrape.DEFAULT_WATCH_POLL_DELAY_MS,
        },
        "library_settings_roundtrip": {
            "note": "save_library_settings / get_library_settings both run _valid_scraper "
                    "(database.py:99-104,1303-1313,1278-1288), so an invalid stored value is "
                    "silently rewritten to default_scraper_name_sync().",
            "source": "database.py:99-104,1278-1313",
        },
    }


async def build_none_entry(modules, workdir: Path) -> dict:
    """The exact effect of flipping a library to ``none`` (``main.py:277-281``)."""
    scanner = modules["scanner"]
    database = modules["database"]
    from app.config import settings

    settings.data_dir = str(workdir / "none-entry")
    root = SYNTH_ROOT + "-none-entry"
    await database.close_db_pool()
    await database.init_db()
    try:
        db = await database.get_db()
        await _insert_movie(db, folder="Show", media_root=root, title="Scraped",
                            tmdb_id=603, tmdb_type="movie", scraper_source="tmdb",
                            source_id="603")
        await _insert_movie(db, folder="Show/Extra", media_root=root, title="Scraped2",
                            tmdb_id=603, tmdb_type="movie", scraper_source="tmdb",
                            source_id="603")
        await _insert_movie(db, folder="Show/sp", media_root=root, title="Special",
                            content_role="special")
        await db.execute(
            "INSERT INTO library_settings (media_root, scraper, enabled) VALUES (?,?,?)",
            (root, "auto", 1),
        )
        await db.execute(
            "UPDATE movies SET pending_review=1, review_candidates='{\"k\":1}', "
            "cover_remote='http://x/y.jpg', duration=90 WHERE media_root=?",
            (root,),
        )
        await db.commit()
        # simulate the route: request_cancel_scan + clear_library_scraped_data
        scanner.request_cancel_scan(root)
        cancelled_before = root in scanner._cancel_scans
        await database.save_library_settings({"media_root": root, "scraper": "none",
                                              "enabled": 1})
        await scanner.clear_library_scraped_data(root)
        cancelled_after = root in scanner._cancel_scans
        progress_after = root in scanner._scan_progress
        cur = await db.execute(
            """SELECT folder_levels, content_role, title, cover_local, cover_remote,
                      tmdb_id, tmdb_type, scraper_source, source_id, duration,
                      pending_review, review_candidates
               FROM movies WHERE media_root=? ORDER BY id""",
            (root,),
        )
        rows = [dict(row) for row in await cur.fetchall()]
        lib = await database.get_library_settings(root)
        outcome = {
            "cancel_flag_after_request": cancelled_before,
            "cancel_flag_after_clear": cancelled_after,
            "progress_present_after_clear": progress_after,
            "rows": rows,
            "library_scraper": lib.get("scraper") if lib else None,
        }
    finally:
        scanner._cancel_scans.discard(root)
        await database.close_db_pool()

    return {
        "schema": SCHEMA_VERSION,
        "route": "main.py:268-283 (api_save_library_setting)",
        "clear_function": "scanner.py:982-1012 (clear_library_scraped_data)",
        "cancel_function": "scanner.py:807-809 (request_cancel_scan)",
        "observed": outcome,
        "notes": {
            "cleared_columns": "title/actress/release_date/duration/cover_local/cover_remote/"
            "fanart_local/javdb_*/tmdb_*/scraper_source/source_id/bangumi_id/javdb_id/"
            "original_title/overview/scraper_raw/episode_*/cast/crew (scanner.py:991-1003).",
            "not_cleared": "pending_review and review_candidates are NOT in the UPDATE, and "
            "neither are clean_title / display_title / episode_number / genre / keywords / "
            "studios / tagline / status / content_rating. A row cleared from 'none' therefore "
            "keeps its review flag and any non-scraped metadata.",
            "special_untouched": "the UPDATE carries COALESCE(content_role,'main') != 'special', "
            "so special rows keep everything.",
            "double_channel": "the flag-and-clear is triggered ONLY in the route; "
            "database.save_library_settings itself does nothing (database.py:1303-1313), so an "
            "internal caller that writes scraper='none' does not cancel anything.",
            "cancel_is_cooperative": "request_cancel_scan only adds to a set; the running "
            "scrape_for_library checks it at the START of each folder (scanner.py:572-577) and "
            "_cancel_scans.discard() in clear_library_scraped_data (scanner.py:1007) removes the "
            "flag again — so folders already past the check keep scraping, and once the route's "
            "clear has run the flag is gone, letting the run finish as 'done' rather than "
            "'cancelled'.",
        },
    }


# ── dataset 7: search_for_scrape fan-out ────────────────────────────────────


async def build_search_fanout(modules, probe: ReplayProbe, workdir: Path) -> dict:
    """``search_for_scrape`` fan-out per scraper value (offline, real code).

    Each case gets its own data dir so the scraper cache never leaks between
    cases; ``cache_reuse.json`` demonstrates reuse explicitly.
    """
    scanner = modules["scanner"]
    database = modules["database"]
    from app.config import settings

    values = ["auto", "tmdb", "tmdb_movie", "tmdb_tv", "tmdb_collection", "bangumi",
              "javdatabase", "none", "bogus"]
    queries = ["Dune", "白箱", "攻壳机动队", "SSIS-001"]
    cases = []
    for index, (scraper, query) in enumerate(
        (s, q) for s in values for q in queries
    ):
        await database.close_db_pool()
        settings.data_dir = str(workdir / "fanout" / f"db{index}")
        await database.init_db()
        probe.reset()
        try:
            results = await scanner.search_for_scrape(query, scraper, SYNTH_ROOT)
            error = None
        except Exception as exc:
            results = []
            error = {"type": type(exc).__name__, "message": str(exc)}
        snapshot = probe.snapshot(
            f"search_fanout/{scraper}/{query}", extra={"section": "search_fanout"}
        )
        hits, misses = snapshot["hits"], snapshot["misses"]
        cases.append({
            "scraper": scraper,
            "query": query,
            "normalized": scanner.normalize_scraper_name(scraper),
            "result_count": len(results),
            "results": results,
            "error": error,
            "requests_issued": len(hits) + len(misses),
            "hits": hits,
            "misses": misses,
        })
    await database.close_db_pool()

    return {
        "schema": SCHEMA_VERSION,
        "cases": cases,
        "notes": {
            "source": "scanner.py:1468-1497",
            "isolation": "one data dir per case, so a result with 0 requests means the chain "
            "short-circuited (none / invalid) rather than that it read another case's cache.",
            "auto_fanout": "for 'auto' every entry of _AUTO_MANUAL_SEARCH_CHAIN is queried and "
            "the results are concatenated in that order (tmdb_movie -> tmdb_tv -> "
            "tmdb_collection -> bangumi -> javdatabase); javdatabase is skipped unless the "
            "library uses it (scanner.py:1472-1475).",
            "javdatabase_gate": "asking for javdatabase explicitly raises "
            "ValueError('Javdatabase is only available for libraries using the javdatabase "
            "scraper') when the library is not on it (scanner.py:1489-1493); the route turns "
            "that into HTTP 400 (main.py:474-476).",
            "no_cache_wrapper": "search_for_scrape does not enter bypass_scraper_cache, so it "
            "runs with whatever the task's ContextVar holds (False for a fresh route task).",
            "tmdb_alias": "scraper='tmdb' is normalized to tmdb_movie, so the tmdb and "
            "tmdb_movie rows must be identical.",
        },
    }


async def build_cache_reuse(modules, probe: ReplayProbe, workdir: Path) -> dict:
    """Second run of the same folder: the scraper cache answers, zero requests.

    The scraped columns are reset between runs but ``scraper_cache`` is left
    alone, which is exactly the automatic-scan / watcher situation.
    """
    scanner = modules["scanner"]
    database = modules["database"]
    from app.config import settings

    settings.data_dir = str(workdir / "cache-reuse")
    await database.close_db_pool()
    await database.init_db()
    db = await database.get_db()
    root = SYNTH_ROOT + "-cache-reuse"
    for folder in ("Anime/Movie [tmdbid=603]", "Movies/TV [tmdbid=tv:1399]"):
        await _insert_movie(db, folder=folder, media_root=root)
    await db.execute(
        "INSERT INTO library_settings (media_root, scraper, enabled) VALUES (?,?,?)",
        (root, "auto", 1),
    )
    await db.commit()

    runs = []
    for label in ("run1", "run2", "run3"):
        if label != "run1":
            await db.execute(
                "UPDATE movies SET title=NULL, tmdb_id=NULL, tmdb_type=NULL, tmdb_season=NULL, "
                "tmdb_episode=NULL, source_id=NULL, scraper_source=NULL, cover_local=NULL, "
                "cover_remote=NULL WHERE media_root=?",
                (root,),
            )
            await db.commit()
        probe.reset()
        await scanner.scrape_for_library(root)
        snapshot = probe.snapshot(f"cache_reuse/{label}", extra={"section": "cache_reuse"})
        hits, misses = snapshot["hits"], snapshot["misses"]
        cur = await db.execute(
            "SELECT COUNT(*) AS scraped FROM movies WHERE media_root=? AND title IS NOT NULL",
            (root,),
        )
        scraped = (await cur.fetchone())["scraped"]
        runs.append({
            "run": label,
            "requests": len(hits) + len(misses),
            "hits": hits,
            "misses": misses,
            "scraped_rows": scraped,
        })

    cur = await db.execute(
        "SELECT source, query FROM scraper_cache ORDER BY source, query"
    )
    cache_rows = [dict(row) for row in await cur.fetchall()]
    await database.close_db_pool()

    return {
        "schema": SCHEMA_VERSION,
        "media_root": "<synthetic>",
        "runs": runs,
        "cache_rows_after": cache_rows,
        "notes": {
            "source": "database.get_scraper_cache (database.py:1405-1427) + tmdb.py:59-67",
            "conclusion": "an automatic scan (trigger != 'manual') re-uses the scraper cache: "
            "run2 issues ZERO upstream requests while still writing the same rows, which is why "
            "run_scan_for_root only bypasses the cache for trigger == 'manual' "
            "(scanner.py:909-913).",
            "per_upstream_cache": "TMDB / Bangumi detail endpoints also cache separately "
            "(tmdb_id:v3:*, bangumi_detail:anime:*), so even a cache-missed search can be "
            "answered by a cached detail.",
            "run3": "run3 is identical to run2, proving the cache is not consumed by being read.",
        },
    }


# ── dataset 8: constants and cache keys ────────────────────────────────────


def build_constants(modules) -> dict:
    from app.config import settings

    return {
        "schema": SCHEMA_VERSION,
        "config_defaults": {
            "scrape_concurrency_per_library": 8,
            "scrape_global_concurrency": 16,
            "scraper_api_concurrency": 8,
            "scraper_http_timeout": 10.0,
            "javdb_request_interval": 3.0,
            "javdb_cache_hours": 24,
            "tmdb_cache_hours": 168,
            "bangumi_cache_hours": 168,
            "enable_builtin_scraper_plugins": True,
        },
        "internal_policy_keys": sorted(modules["config"]._INTERNAL_SCRAPER_POLICY_KEYS),
        "env_only_keys": sorted(modules["config"]._ENV_ONLY_KEYS),
        "runtime_values_after_reset": {
            "scrape_concurrency_per_library": settings.scrape_concurrency_per_library,
            "scrape_global_concurrency": settings.scrape_global_concurrency,
            "scraper_api_concurrency": settings.scraper_api_concurrency,
            "javdb_request_interval": settings.javdb_request_interval,
            "tmdb_cache_hours": settings.tmdb_cache_hours,
            "bangumi_cache_hours": settings.bangumi_cache_hours,
            "javdb_cache_hours": settings.javdb_cache_hours,
        },
        "cache_keys": {
            "tmdb_search": "tmdb_search:{media_type|multi}:{query}",
            "tmdb_search_collection": "tmdb_search:collection:{query}",
            "tmdb_detail": "tmdb_id:v3:{media_type}:{source_id}",
            "tmdb_imdb": "tmdb_imdb:{imdb_id}",
            "tmdb_collection": "tmdb_collection:v1:{source_id}",
            "bangumi_search": "bangumi_search:type{type|all}:{query}",
            "bangumi_detail": "bangumi_detail:anime:{source_id}",
            "javdatabase": "javdb_search:code:{code}",
            "source_names": ["tmdb", "bangumi", "javdatabase"],
        },
        "cache_key_sources": {
            "tmdb_search": "tmdb.py:58-60",
            "tmdb_search_collection": "tmdb.py:158-159",
            "tmdb_detail": "tmdb.py:214-215",
            "tmdb_imdb": "tmdb.py:378",
            "tmdb_collection": "tmdb.py:193",
            "bangumi_search": "bangumi.py:81-82",
            "bangumi_detail": "bangumi.py:130",
            "javdatabase": "scrapers/javdatabase_scraper.py:122",
        },
        "defaults_sources": {
            "config_defaults": "config.py:53-73",
            "internal_policy": "config.py:17-24,83-85 (every Settings.__init__ overwrites these "
                              "four keys with the hard-coded defaults, so neither .env nor "
                              "config.json can change them)",
            "concurrency_bounds": "scanner.py:50-64,545-547",
            "javdb_spacing": "javdb.py:24-32, settings.javdb_request_interval",
        },
        "replay_env": {
            "MT_NET_OFFLINE": os.environ.get("MT_NET_OFFLINE"),
            "TZ": os.environ.get("TZ"),
        },
    }


# ── driver ──────────────────────────────────────────────────────────────────


def _relativise(paths: Iterable[str]) -> list[str]:
    out = []
    for raw in paths:
        text = str(raw)
        prefix = str(REPO_ROOT)
        if text.startswith(prefix):
            text = text[len(prefix):].lstrip("/")
        out.append(text)
    return out


async def _run(out_dir: Path) -> int:
    _assert_environment()
    modules = _load_modules()
    upstream_replay = modules["upstream_replay"]
    database = modules["database"]

    tape = upstream_replay.Tape()
    upstream_replay.guard_offline()
    upstream_replay.install_on_httpx(tape, allow_live=False)
    probe = ReplayProbe(tape)

    from app.config import settings

    original_data_dir = settings.data_dir
    original_token = settings.tmdb_access_token
    original_api_key = settings.tmdb_api_key
    settings.tmdb_access_token = REPLAY_TMDB_TOKEN
    settings.tmdb_api_key = ""

    workdir = Path(tempfile.mkdtemp(prefix="mediatree-b3a-golden."))
    try:
        datasets: dict[str, Any] = {}
        datasets["chain_structure"] = build_chain_structure(modules)
        datasets["chain_under_plugin_states"] = await build_chain_under_plugin_states(
            modules, workdir
        )
        datasets["registry"] = build_registry_snapshot(modules)
        datasets["none_and_cache_policy"] = await build_none_and_cache_policy(modules, workdir)
        datasets["accept_predicate"] = await build_accept_predicate(modules, workdir)
        datasets["scan_skip_rules"] = await build_scan_skip_rules(modules, workdir)
        datasets["fixture_ladder"] = await build_fixture_ladder(modules, probe, workdir)
        datasets["concurrency"] = await build_concurrency(modules, workdir)
        datasets["entry_points"] = build_entry_points(modules)
        datasets["none_entry"] = await build_none_entry(modules, workdir)
        datasets["search_fanout"] = await build_search_fanout(modules, probe, workdir)
        datasets["cache_reuse"] = await build_cache_reuse(modules, probe, workdir)
        datasets["constants"] = build_constants(modules)
        # last: it aggregates every per-case snapshot recorded above
        datasets["replay_coverage"] = build_replay_coverage(modules, probe)
    finally:
        settings.data_dir = original_data_dir
        settings.tmdb_access_token = original_token
        settings.tmdb_api_key = original_api_key
        await database.close_db_pool()
        import shutil

        shutil.rmtree(workdir, ignore_errors=True)
        upstream_replay.uninstall_from_httpx()

    for key in sorted(datasets):
        _write_json(out_dir / f"{key}.json", datasets[key])

    output_hashes = {}
    for path in sorted(out_dir.glob("*.json")):
        if path.name == "MANIFEST.json":
            continue
        output_hashes[path.name] = _sha256_file(path)

    aggregate = _sha256_bytes(
        "".join(f"{name}:{sha}\n" for name, sha in sorted(output_hashes.items())).encode()
    )

    manifest = {
        "topic": "metadata_orchestration",
        "task_card": "B3a",
        "schema": SCHEMA_VERSION,
        "generator": "tools/golden/metadata_orchestration.py",
        "generator_version": GENERATOR_VERSION,
        "generator_sha256": _sha256_file(Path(__file__).resolve()),
        "baseline_commit": BASELINE_COMMIT,
        "generation_command": (
            "python3.11 rust/tools/fixture-gen/generate.py --out fixtures/media "
            "--restore-mtimes && PYTHONPATH=backend TZ=UTC MT_NET_OFFLINE=1 "
            "python3.11 -I tools/golden/metadata_orchestration.py "
            "--out fixtures/golden/metadata_orchestration/"
        ),
        "python_version": sys.version.split()[0],
        "python_implementation": sys.implementation.name,
        "python_isolated": True,
        "tz": os.environ.get("TZ"),
        "offline": os.environ.get("MT_NET_OFFLINE"),
        "fixtures": {
            "upstream_tape": "fixtures/upstream/tape.jsonl",
            "upstream_recordings": len(tape),
            "media_manifest_sha256": _sha256_file(MEDIA_MANIFEST)
            if MEDIA_MANIFEST.is_file()
            else None,
            "media_mtime_restored": _restore_media_mtimes(),
        },
        "source_sha256": {
            relative: _sha256_file(python_source.file(relative)) for relative in SOURCE_FILES
        },
        "dataset_count": len(datasets),
        "datasets": sorted(datasets),
        "output_sha256": output_hashes,
        "aggregate_sha256": aggregate,
        "replay_hit_rate": {
            "hits": len(tape.hits),
            "misses": len(tape.misses),
            "hit_rate": round(len(tape.hits) / (len(tape.hits) + len(tape.misses)), 6)
            if (tape.hits or tape.misses)
            else None,
        },
        "diffs_recorded": {
            "DIFF-008": "cover download happens inside _apply_scraped_data (scanner.py:477-498) "
            "while the write semaphore is held; this golden records that the orchestration "
            "reaches that call in order to prove the sequencing, not to bless it.",
            "DIFF-014": "legacy Python plugins are loaded dynamically (registry.py:160-171, "
            "scraper_plugins.py:533-569); wasm-only Rust keeps them visible but unmigratable.",
        },
    }
    _write_json(out_dir / "MANIFEST.json", manifest)

    print(f"wrote {len(datasets)} datasets to {out_dir}")
    for name in sorted(output_hashes):
        print(f"  {name}  {output_hashes[name]}")
    print(f"aggregate_sha256={aggregate}")
    print(f"replay hits={len(tape.hits)} misses={len(tape.misses)}")
    return 0


def _restore_media_mtimes() -> dict:
    """Re-apply the fixture mtimes so the manifest sha256 is stable.

    This golden does not scan the media tree (that is B2), but it records the
    manifest sha256, so it restores mtimes first to keep that value reproducible
    after a fresh checkout (git does not store mtimes).
    """
    if not MEDIA_MANIFEST.is_file():
        return {"applied": False}
    manifest = json.loads(MEDIA_MANIFEST.read_text(encoding="utf-8"))
    for entry in manifest.get("files", []):
        path = MEDIA_DIR / entry["path"]
        if path.is_file():
            os.utime(path, (entry["mtime_epoch"], entry["mtime_epoch"]))
    for rel_dir in sorted(manifest.get("directories", []), key=lambda d: len(d.split("/")), reverse=True):
        path = MEDIA_DIR / rel_dir
        if path.is_dir():
            os.utime(path, (FIXED_MTIME_EPOCH, FIXED_MTIME_EPOCH))
    return {"applied": True, "files": len(manifest.get("files", []))}


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", required=True, help="output directory for the golden JSON")
    args = parser.parse_args(argv)
    out_dir = Path(args.out).resolve()
    out_dir.mkdir(parents=True, exist_ok=True)
    return asyncio.run(_run(out_dir))


if __name__ == "__main__":
    raise SystemExit(main())
