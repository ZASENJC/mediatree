#!/usr/bin/env python3.11
"""Golden generator for task card B2 (scan + local metadata + cleanup guards).

Runs the **frozen** Python implementation of

  * ``backend/app/scanner.py``            ``scan_media`` / ``cleanup_deleted_files``
                                          / ``_probe_media_root`` / ``_missing_movie_ids``
                                          / ``run_scan_for_root``
  * ``backend/app/services/folders.py``   the whole module
  * ``backend/app/covers.py``             ``find_local_episode_still``
  * ``backend/app/subtitles.py``          ``find_external_audio_tracks``

over ``fixtures/media/`` (A4 fixtures, mtimes restored from ``MANIFEST.json``)
and writes a deterministic JSON document per section plus ``MANIFEST.json``.

Usage
-----
    python3.11 rust/tools/fixture-gen/generate.py --out fixtures/media --restore-mtimes
    MT_PARITY_PYTHON=../mediatree-python TZ=UTC MT_NET_OFFLINE=1 python3.11 -I \\
        tools/golden/scan.py --out fixtures/golden/scan/

Design rules (``docs/rust-refactor/08-verification.md`` §3):

* no network access — ``MT_NET_OFFLINE=1`` is asserted and the scan runs with
  the library scraper forced to ``none``, so ``run_scan_for_root`` never
  reaches a scraper;
* no dependence on the local timezone — ``TZ=UTC`` is asserted. The one place
  where the real local timezone matters (``created_at`` from the folder mtime,
  ``scanner.py:181``) is recorded **twice**: once under ``TZ=UTC`` (the golden
  value) and once through explicit POSIX ``TZ`` probes, so the Rust port can be
  tested against several zones from a single UTC run;
* no dependence on file mtimes — the fixtures are mtime-restored from
  ``fixtures/media/MANIFEST.json`` before scanning, and the restore is verified;
* every set/dict that reaches the JSON is sorted: ``COVER_NAMES`` and
  ``SPECIAL_DIR_NAMES`` are ``set`` objects whose iteration order is
  hash-seeded, so the script records their **sorted** content and the observed
  order only as evidence of the instability;
* output files are written with ``sort_keys=True``, UTF-8, ``\\n`` newlines, so
  two runs produce byte-identical files.

Baseline defects DIFF-045 / DIFF-046 / DIFF-047 are recorded as **baseline
behaviour** (i.e. Python's actual output here), with the Rust target stated in
``docs/rust-refactor/specs/scan.md`` §6. Do not "fix" them in this script.
"""

from __future__ import annotations

import argparse
import asyncio
import hashlib
import json
import os
import shutil
import sqlite3
import sys
import tempfile
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import python_source  # noqa: E402

REPO_ROOT = Path(__file__).resolve().parents[2]
PYTHON_SOURCE = python_source.root()
BACKEND_DIR = PYTHON_SOURCE / "backend"
MEDIA_DIR = REPO_ROOT / "fixtures" / "media"
MANIFEST_PATH = MEDIA_DIR / "MANIFEST.json"
FIXTURE_GEN = REPO_ROOT / "rust" / "tools" / "fixture-gen" / "generate.py"

BASELINE_COMMIT = "7975fff6be395f3505728a189ac67b1c86ff1b74"
SCHEMA_VERSION = "mediatree.golden.scan/1"
GENERATOR_VERSION = 1
FIXED_MTIME_EPOCH = 1577836800
FIXED_MTIME_ISO = "2020-01-01T00:00:00Z"

# The fixture manifest sha256 that the checked-in fixtures must produce. A
# mismatch means either the fixtures were regenerated (update the golden files)
# or a checkout forgot ``--restore-mtimes``.
EXPECTED_FIXTURE_MANIFEST_SHA256 = (
    "d78b5e540db1e18edf72c6656394fb5e1e67db0dbae466a7331ba28c26844532"
)

SOURCE_FILES = [
    "backend/app/scanner.py",
    "backend/app/services/folders.py",
    "backend/app/covers.py",
    "backend/app/subtitles.py",
    "backend/app/anime_naming.py",
    "backend/app/title_match.py",
    "backend/app/database.py",
]

# Media root used for the scan sections. Relative so the golden files stay
# machine-independent; ``scan_media`` stores it verbatim in every item.
SCAN_ROOT = "fixtures/media"

# ---- cleanup guard constants (scanner.py:812-813) ---------------------------
# Duplicated here on purpose: the sweep asserts that the live module still has
# these values, so a python-drift change breaks golden generation loudly.
CLEANUP_RATIO_GUARD_MIN_ROWS = 20
CLEANUP_MAX_REMOVAL_RATIO = 0.5


# ── small helpers ───────────────────────────────────────────────────────────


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


def _sorted_unique(values):
    """Deterministic set → list (Python set iteration order is hash-seeded)."""
    return sorted(set(values))


def _fail(message: str) -> None:
    raise SystemExit(f"scan-golden: {message}")


# ── frozen implementation ───────────────────────────────────────────────────


def _load_modules():
    if str(BACKEND_DIR) not in sys.path:
        sys.path.insert(0, str(BACKEND_DIR))
    if sys.version_info < (3, 10):
        _fail("python3.10+ required (str | None annotations)")
    import app.scanner as scanner
    import app.services.folders as folders
    import app.covers as covers
    import app.subtitles as subtitles

    return scanner, folders, covers, subtitles


# ── preconditions ───────────────────────────────────────────────────────────


def _assert_environment() -> None:
    if os.environ.get("TZ") != "UTC":
        _fail(
            "TZ must be UTC (golden values for created_at depend on it); "
            f"got TZ={os.environ.get('TZ')!r}"
        )
    if os.environ.get("MT_NET_OFFLINE") != "1":
        _fail("MT_NET_OFFLINE=1 is required (red line 13: no real network)")
    if not MEDIA_DIR.is_dir():
        _fail(f"missing fixture directory {MEDIA_DIR}")


def _restore_fixture_mtimes() -> dict:
    """Re-apply the mtimes recorded in ``fixtures/media/MANIFEST.json``.

    ``git`` does not store mtimes, and ``scanner.py:181`` derives ``created_at``
    from the *folder* mtime, so a fresh checkout would otherwise produce a
    golden file that drifts with the checkout time. This mirrors
    ``rust/tools/fixture-gen/generate.py --restore-mtimes`` and then asserts
    every file/directory really came back to ``FIXED_MTIME_EPOCH``.
    """
    manifest = json.loads(MANIFEST_PATH.read_text(encoding="utf-8"))
    restored_files = 0
    for entry in manifest["files"]:
        path = MEDIA_DIR / entry["path"]
        if not path.is_file():
            _fail(f"fixture file missing on disk: {entry['path']}")
        os.utime(path, (entry["mtime_epoch"], entry["mtime_epoch"]))
        restored_files += 1
    # Deepest first: writing a child refreshes the parent directory mtime.
    restored_dirs = 0
    missing_dirs = []
    for rel_dir in sorted(manifest["directories"], key=lambda d: len(d.split("/")), reverse=True):
        path = MEDIA_DIR / rel_dir
        if not path.is_dir():
            # `Edge Cases/空目录` is intentionally empty and git cannot track an
            # empty directory, so it is present only in a freshly generated
            # tree. It produces no scan item either way; the "empty directory
            # yields nothing" behaviour is covered synthetically instead
            # (see scan_edge_cases.json).
            missing_dirs.append(rel_dir)
            continue
        os.utime(path, (FIXED_MTIME_EPOCH, FIXED_MTIME_EPOCH))
        restored_dirs += 1
    os.utime(MEDIA_DIR, (FIXED_MTIME_EPOCH, FIXED_MTIME_EPOCH))
    os.utime(MANIFEST_PATH, (FIXED_MTIME_EPOCH, FIXED_MTIME_EPOCH))

    # Verify: any directory whose mtime is not the fixed epoch would make
    # created_at unstable.
    drifted = []
    for rel_dir in manifest["directories"]:
        path = MEDIA_DIR / rel_dir
        if not path.is_dir():
            continue
        actual = int(path.stat().st_mtime)
        if actual != FIXED_MTIME_EPOCH:
            drifted.append({"path": rel_dir, "mtime_epoch": actual})
    if drifted:
        _fail(f"directory mtime restore failed for {len(drifted)} entries: {drifted[:5]}")

    manifest_sha = _sha256_file(MANIFEST_PATH)
    if manifest_sha != EXPECTED_FIXTURE_MANIFEST_SHA256:
        _fail(
            "fixtures/media/MANIFEST.json sha256 changed: "
            f"expected {EXPECTED_FIXTURE_MANIFEST_SHA256}, got {manifest_sha}. "
            "Regenerate the golden data and update the constant in this script."
        )
    return {
        "manifest_sha256": manifest_sha,
        "restored_files": restored_files,
        "restored_directories": restored_dirs,
        "absent_directories": sorted(missing_dirs),
        "absent_directories_note": "git cannot track empty directories; "
        "'Edge Cases/空目录' exists only right after fixture-gen. It contributes no scan "
        "item, so goldens are unaffected (empty-directory behaviour is covered synthetically).",
        "fixed_mtime_epoch": FIXED_MTIME_EPOCH,
        "fixed_mtime_iso_utc": FIXED_MTIME_ISO,
        "total_files": manifest["summary"]["total_files"],
        "total_directories": manifest["summary"]["total_directories"],
    }


def _assert_cleanup_constants(scanner) -> dict:
    rows = scanner.CLEANUP_RATIO_GUARD_MIN_ROWS
    ratio = scanner.CLEANUP_MAX_REMOVAL_RATIO
    if rows != CLEANUP_RATIO_GUARD_MIN_ROWS:
        _fail(f"scanner.CLEANUP_RATIO_GUARD_MIN_ROWS changed to {rows!r}")
    if ratio != CLEANUP_MAX_REMOVAL_RATIO:
        _fail(f"scanner.CLEANUP_MAX_REMOVAL_RATIO changed to {ratio!r}")
    return {
        "CLEANUP_RATIO_GUARD_MIN_ROWS": rows,
        "CLEANUP_MAX_REMOVAL_RATIO": ratio,
        "cleanup_result_fields": list(scanner.CleanupResult._fields),
    }


# ── section: constants ──────────────────────────────────────────────────────


def build_constants(folders, covers, subtitles, scanner) -> dict:
    return {
        "schema": SCHEMA_VERSION,
        "folders": {
            "COVER_NAMES_sorted": sorted(folders.COVER_NAMES),
            "COVER_NAMES_count": len(folders.COVER_NAMES),
            "NFO_NAMES_sorted": sorted(folders.NFO_NAMES),
            "SKIP_DIRS_sorted": sorted(folders.SKIP_DIRS),
            "SPECIAL_DIR_NAMES_sorted": sorted(folders.SPECIAL_DIR_NAMES),
            "SPECIAL_DIR_NAMES_count": len(folders.SPECIAL_DIR_NAMES),
        },
        "covers": {
            "IMAGE_EXTS_sorted": sorted(covers.IMAGE_EXTS),
            "EPISODE_IMAGE_MARKERS": list(covers.EPISODE_IMAGE_MARKERS),
        },
        "subtitles": {
            "AUDIO_EXTS_sorted": sorted(subtitles.AUDIO_EXTS),
            "SUBTITLE_DIR_NAMES": list(subtitles.SUBTITLE_DIR_NAMES),
            "VIDEO_EXTS_sorted": sorted(subtitles.VIDEO_EXTS),
        },
        "scanner": {
            "VIDEO_EXTS_sorted": sorted(scanner.VIDEO_EXTS),
            "cleanup": {
                "CLEANUP_RATIO_GUARD_MIN_ROWS": scanner.CLEANUP_RATIO_GUARD_MIN_ROWS,
                "CLEANUP_MAX_REMOVAL_RATIO": scanner.CLEANUP_MAX_REMOVAL_RATIO,
            },
        },
        "notes": {
            "cover_names_is_set": "COVER_NAMES is a set; iteration order is hash-seeded "
            "(folders.py:5-7) and find_cover depends on it.",
            "special_dir_names_is_set": "SPECIAL_DIR_NAMES is a set; detect_special_parent_levels "
            "only does membership tests, so order does not matter.",
            "video_exts_two_definitions": "scanner.Video exts come from title_match.VIDEO_EXTS "
            "(11 entries); subtitles.py redefines its own 16-entry set "
            "(adds .rm/.rmvb/.m2ts/.mts/.ogv).",
        },
    }


# ── section: traversal order ────────────────────────────────────────────────


def build_walk_order(scan_results) -> dict:
    """Record the exact order ``scan_media`` emitted items in.

    ``os.walk`` does not sort (scanner.py:100) so the order is the filesystem's
    ``readdir`` order. ``sorted()`` is applied only to ``media_files``
    (scanner.py:110), i.e. the files inside one directory, before they are
    appended in that order.
    """
    return {
        "schema": SCHEMA_VERSION,
        "root": SCAN_ROOT,
        "count": len(scan_results),
        "item_order": [item["path"] for item in scan_results],
        "folder_order": _folder_visit_order(scan_results),
        "notes": {
            "os_walk_sorted": False,
            "os_walk_source": "scanner.py:100 `for dirpath, dirnames, filenames in os.walk(base)`",
            "media_files_sorted": "scanner.py:110 `sorted({folder / f for f in filenames ...})` "
            "— Path comparison, i.e. byte-wise component sort",
            "dirnames_mutation": "scanner.py:106 `dirnames[:] = []` (root-level sp) and "
            "scanner.py:183 `dirnames[:] = [d for d in dirnames if not should_skip_dir(d)]`",
        },
    }


def _folder_visit_order(scan_results) -> list:
    seen = []
    for item in scan_results:
        if item["folder_levels"] not in seen:
            seen.append(item["folder_levels"])
    return seen


def build_raw_readdir_order() -> dict:
    """Capture the raw ``os.walk`` order independently of scanner filtering.

    This is the input the Rust port has to reproduce byte-for-byte if it wants
    identical ``movies.id`` allocation: the upsert loop (scanner.py:947-949)
    inserts in exactly this order.
    """
    entries = []
    for dirpath, dirnames, filenames in os.walk(MEDIA_DIR):
        rel = os.path.relpath(dirpath, MEDIA_DIR)
        entries.append(
            {
                "dir": "." if rel == "." else rel.replace(os.sep, "/"),
                "dirnames": list(dirnames),
                "filenames": list(filenames),
            }
        )
    return {
        "schema": SCHEMA_VERSION,
        "count": len(entries),
        "entries": entries,
        "notes": {
            "source": "os.walk(MEDIA_DIR) with no sorting; recorder order == scanner.py:100 order",
            "portability": "readdir order is filesystem-defined. macOS APFS and Linux ext4/overlayfs "
            "do not guarantee the same order for the same set of names; the Rust port must "
            "therefore either (a) reproduce the host filesystem order, or (b) sort and accept "
            "a documented id-allocation difference (see spec §3.1).",
        },
    }


# ── section: scan items ─────────────────────────────────────────────────────


ITEM_KEYS = [
    "path",
    "code",
    "title",
    "folder_levels",
    "cover_local",
    "media_root",
    "local_metadata",
    "clean_title",
    "episode_number",
    "display_title",
    "external_audio_tracks",
    "content_role",
    "special_parent_levels",
    "tmdb_type",
    "tmdb_episode",
    "tmdb_season",
    "episode_still",
    "episode_still_local",
    "release_date",
    "duration",
    "created_at",
]


def build_scan_items(scan_results) -> dict:
    """One record per emitted item, all keys the dict can carry.

    Keys that ``scan_media`` sets conditionally are recorded as ``null`` here so
    the Rust DTO is a fixed shape; the *presence* set is recorded separately in
    ``key_presence`` because ``upsert_movie`` uses ``data.get(...)`` and therefore
    cannot tell ``None`` from a missing key — but a golden diff can.
    """
    items = []
    key_presence = {}
    for index, raw in enumerate(scan_results):
        record = {key: raw.get(key) for key in ITEM_KEYS}
        record["index"] = index
        record["present_keys"] = sorted(raw.keys())
        record["absent_keys"] = sorted(set(ITEM_KEYS) - set(raw.keys()))
        record["extra_keys"] = sorted(set(raw.keys()) - set(ITEM_KEYS))
        items.append(record)
        for key in raw.keys():
            key_presence.setdefault(key, 0)
            key_presence[key] += 1
    return {
        "schema": SCHEMA_VERSION,
        "root": SCAN_ROOT,
        "count": len(items),
        "item_keys": ITEM_KEYS,
        "key_presence": key_presence,
        "items": items,
    }


def build_special_roles(scan_results) -> dict:
    """Root-level ``sp`` skip vs nested ``sp`` → content_role='special'."""
    specials = [item for item in scan_results if item.get("content_role") == "special"]
    mains = [item for item in scan_results if item.get("content_role") != "special"]
    return {
        "schema": SCHEMA_VERSION,
        "count_special": len(specials),
        "count_main": len(mains),
        "specials": [
            {
                "path": item["path"],
                "folder_levels": item["folder_levels"],
                "special_parent_levels": item.get("special_parent_levels"),
                "code": item["code"],
                "title": item["title"],
                "clean_title": item.get("clean_title"),
                "display_title": item.get("display_title"),
                "episode_number": item.get("episode_number"),
                "tmdb_type": item.get("tmdb_type"),
                "tmdb_season": item.get("tmdb_season"),
                "tmdb_episode": item.get("tmdb_episode"),
            }
            for item in specials
        ],
        "root_level_sp_skipped": "sp/根本不应被扫描-01.mkv and sp/根本不应被扫描-02.mkv are "
        "absent from every scan section (scanner.py:104-109)",
        "detect_special_parent_levels": build_detect_special_parent_levels(_load_folders_module()),
    }


def _load_folders_module():
    import app.services.folders as folders

    return folders


# ── section: services/folders.py ────────────────────────────────────────────


SHOULD_SKIP_DIR_CASES = [
    ".hidden",
    ".DS_Store",
    "__MACOSX",
    "__macosx",
    "Thumbs.db",
    ".Trashes",
    ".trashes",
    "sp",
    "SP",
    ".",
    "..",
    "",
    "Subs",
    "..hidden",
    " DS_Store",
    "node_modules",
    "@eaDir",
    "#recycle",
    "lost+found",
    "normal",
    "中文目录",
]

DETECT_SPECIAL_CASES = [
    "",
    ".",
    "./",
    "sp",
    "SP",
    "Sp",
    "sp/",
    "A",
    "A/sp",
    "A/SP",
    "A/Sp",
    "A/sp/deep",
    "A/sp/deep/deeper",
    "A/Specials",
    "A/Special",
    "A/Extra",
    "A/Extras",
    "A/bonus",
    "A/extras",
    "A/featurette",
    "A/featurettes",
    "A/behind the scenes",
    "A/behind",
    "A/cm",
    "A/cms",
    "A/menu",
    "A/ncop",
    "A/nced",
    "A/pv",
    "A/特典",
    "A/映像特典",
    "A/花絮",
    "sp/A",
    "sp/sp",
    "A//sp",
    " A / sp ",
    "A\\sp",
    "A\\sp\\deep",
    "A/Special/Deep",
    "Show/Season 1/sp",
    "Show/sp/Season 1",
    "Anime/葬送的芙莉莲/sp",
    "Anime/葬送的芙莉莲/Specials",
    "   ",
    "/",
    "//",
    "./sp",
    "sp/.",
]

YEAR_NAME_CASES = [
    "The.Matrix.1999.1080p",
    "The.Matrix.1999.1080p.BluRay",
    "沙丘 Dune (2021)",
    "Movie [tmdbid=603]",
    "[VCB-Studio] Sword Art Online [Ma10p_1080p]",
    "Show.2160p",
    "Show.1080p.2019",
    "Show.720p.2019",
    "1888.Trip",
    "1887.Trip",
    "2030.X",
    "2031.X",
    "no year",
    "2019",
    "2019.x",
    "x.2019",
    "x_2019_y",
    "x-2019-y",
    "x 2019 y",
    "[2019] Show",
    "(2019) Show",
    "Show (2019) [1080p]",
    "Show.1080p",
    "Show.9999p",
    "Show.2019p",
    "12.3456",
    "0.2019",
    "2019年",
    "x1920x1080p",
    "1080p",
    "2160p",
]


def build_should_skip_dir(folders) -> dict:
    return {
        "schema": SCHEMA_VERSION,
        "count": len(SHOULD_SKIP_DIR_CASES),
        "results": [
            {"input": name, "should_skip": folders.should_skip_dir(name)}
            for name in SHOULD_SKIP_DIR_CASES
        ],
        "notes": {
            "source": "services/folders.py:37-38",
            "rule": "name in SKIP_DIRS or name.startswith('.') — case sensitive, "
            "no strip(), no normcase",
            "empty_string": "'' does not start with '.' and is not in SKIP_DIRS → False",
        },
    }


def build_detect_special_parent_levels(folders) -> dict:
    return {
        "schema": SCHEMA_VERSION,
        "count": len(DETECT_SPECIAL_CASES),
        "results": [
            {
                "input": value,
                "result": folders.detect_special_parent_levels(value),
                "is_root_level": folders.detect_special_parent_levels(value) == "",
                "is_nested": folders.detect_special_parent_levels(value) not in (None, ""),
            }
            for value in DETECT_SPECIAL_CASES
        ],
        "notes": {
            "source": "services/folders.py:147-152",
            "return_semantics": "None → path has no special segment; '' (empty string) → the "
            "special segment is at depth 0, i.e. the folder is a root-level sp folder and "
            "scanner.py:105-109 skips it entirely; non-empty string → the ancestor prefix "
            "before the first special segment, written to special_parent_levels.",
            "first_segment_wins": "returns on the FIRST matching segment, so "
            "'sp/A' → '' (root level) and 'A/sp/B/Specials' → 'A'",
            "case_insensitive_segment": "part.lower() in SPECIAL_DIR_NAMES",
            "normalisation": "split on '/' after replacing '\\\\' with '/'; each part is "
            "stripped and empty parts and '.' are dropped",
        },
    }


def build_extract_year(folders, media_dirs: list) -> dict:
    return {
        "schema": SCHEMA_VERSION,
        "count": len(YEAR_NAME_CASES),
        "results": [
            {"input": name, "year": folders.extract_year_from_name(name)}
            for name in YEAR_NAME_CASES
        ],
        "fixture_directories": [
            {"input": name, "year": folders.extract_year_from_name(name)} for name in media_dirs
        ],
        "notes": {
            "source": "services/folders.py:126-133",
            "first_pattern": r"[\(\[](\d{4})[\)\]] → any 4-digit run inside brackets/parens, "
            "no range check",
            "second_pattern": r"(?:^|[._\-\s])(\d{4})(?:[._\-\s]|$) after removing the literal "
            "substrings '1080p'/'2160p'/'720p', then range-gated to 1888..2030 inclusive",
            "no_year_removal": "'2019' alone matches the second pattern via ^ and $",
        },
    }


def build_cover_and_nfo(folders) -> dict:
    """``find_cover`` / ``find_cover_recursive`` / ``find_nfo_file`` on the fixtures.

    ``find_cover`` iterates ``COVER_NAMES`` (a ``set``) before falling back to
    ``sorted(glob('*.jpg'))``. The fixtures were built to hold at most one
    ``COVER_NAMES`` candidate per directory (A4 §1.2-3) precisely because that
    iteration order is hash-seeded. This section records the observed order and
    the discovered candidate counts as evidence, plus the deterministic glob
    fallback behaviour.
    """
    directories = []
    for dirpath, dirnames, filenames in sorted(os.walk(MEDIA_DIR)):
        path = Path(dirpath)
        rel = path.relative_to(MEDIA_DIR).as_posix()
        rel = "." if rel == "." else rel
        candidates = sorted(name for name in filenames if name in folders.COVER_NAMES)
        nfo_named = sorted(name for name in filenames if name in folders.NFO_NAMES)
        directories.append(
            {
                "dir": rel,
                "cover_name_candidates": candidates,
                "cover_name_candidate_count": len(candidates),
                "nfo_name_candidates": nfo_named,
                "jpg_glob": sorted(p.name for p in path.glob("*.jpg")),
                "png_glob": sorted(p.name for p in path.glob("*.png")),
                "nfo_glob": sorted(p.name for p in path.glob("*.nfo")),
                "find_cover": _rel(MEDIA_DIR, folders.find_cover(path)),
                "find_nfo_file": _rel(MEDIA_DIR, folders.find_nfo_file(path)),
            }
        )
    recursive = []
    for dirpath in sorted(os.walk(MEDIA_DIR)):
        pass
    for dirpath, dirnames, filenames in sorted(os.walk(MEDIA_DIR)):
        path = Path(dirpath)
        rel = path.relative_to(MEDIA_DIR).as_posix()
        rel = "." if rel == "." else rel
        recursive.append(
            {
                "dir": rel,
                "find_cover_recursive": _rel(
                    MEDIA_DIR, folders.find_cover_recursive(path, str(MEDIA_DIR))
                ),
            }
        )
    return {
        "schema": SCHEMA_VERSION,
        "directories": directories,
        "recursive_from_each_dir": recursive,
        "notes": {
            "find_cover_source": "services/folders.py:41-50",
            "find_cover_order": "1) iterate the COVER_NAMES set and return the first existing "
            "candidate → hash-seeded, unstable; 2) sorted(glob('*.jpg')) first hit; "
            "3) sorted(glob('*.png')) first hit",
            "find_nfo_file_source": "services/folders.py:66-73",
            "find_nfo_file_order": "1) iterate the NFO_NAMES set (2 entries) → hash-seeded; "
            "2) sorted(glob('*.nfo')) first hit",
            "find_cover_recursive_source": "services/folders.py:53-63",
            "find_cover_recursive_semantics": "walks current → parent until `current >= root` "
            "Path comparison (component-wise), so it stops AT the media root and never escapes "
            "it; every ancestor gets find_cover applied, i.e. the same unstable set iteration",
            "fixture_guarantee": "A4 built the fixtures so each directory holds at most one "
            "COVER_NAMES candidate; cover_name_candidate_count > 1 anywhere is a fixture bug",
            "legacy_style": "Python's dict/list order is preserved in the JSON via sort_keys but "
            "the underlying list order here is sorted explicitly",
        },
    }


def _rel(base: Path, value) -> str | None:
    if not value:
        return None
    try:
        return Path(value).relative_to(base).as_posix()
    except ValueError:
        return str(value)


def build_parse_nfo(folders, nfo_paths: list) -> dict:
    """DIFF-045: the baseline returns ``{}`` for **every** NFO.

    The section records the baseline (empty) result and, separately, what the
    document would parse to with a working parser. The Rust target is the
    ``expected_after_diff_045`` document; the golden comparison must allow both
    (see spec §6).
    """
    results = []
    for rel_path in nfo_paths:
        absolute = MEDIA_DIR / rel_path
        baseline = folders.parse_nfo(str(absolute))
        results.append(
            {
                "file": rel_path,
                "baseline_parse_nfo": baseline,
                "baseline_is_empty": baseline == {},
                "expected_after_diff_045": _parse_nfo_intent(absolute),
            }
        )
    return {
        "schema": SCHEMA_VERSION,
        "count": len(results),
        "results": results,
        "diff": "DIFF-045",
        "notes": {
            "source": "services/folders.py:76-123",
            "baseline_defect": "folders.py:78 calls ET.XMLParser(resolve_entities=False); "
            "the stdlib ElementTree parser does not accept that keyword, so it raises "
            "TypeError, caught by `except Exception: return {}`. Every NFO therefore "
            "yields {} — title/year/premiered/runtime are never applied.",
            "rust_target": "parse successfully and return the same field set the Python "
            "body intends: nfo_type, title, original_title, plot, year(int), premiered, "
            "rating(float), runtime(int), genre(joined), actors(list), director, studio. "
            "Failure (missing/unparsable) still returns an empty dict, never raises.",
            "expected_after_diff_045_source": "computed with xml.etree.ElementTree.parse "
            "and the field extraction copied verbatim from folders.py:83-123",
        },
    }


def _parse_nfo_intent(path: Path) -> dict:
    """Re-implement folders.py:83-123 without the broken parser.

    This is *evidence for the Rust target*, not the baseline value.
    """
    import re as _re
    from xml.etree import ElementTree as ET

    try:
        root = ET.parse(str(path)).getroot()
    except Exception:
        return {}
    result = {"nfo_type": (root.tag or "").lower()}

    def _text(tag: str):
        el = root.find(tag)
        return el.text.strip() if el is not None and el.text else None

    title = _text("title")
    if title:
        result["title"] = title
    original_title = _text("originaltitle")
    if original_title:
        result["original_title"] = original_title
    plot = _text("plot")
    if plot:
        result["plot"] = plot
    year = _text("year")
    if year:
        try:
            result["year"] = int(year)
        except ValueError:
            pass
    premiered = _text("premiered") or _text("release_date")
    if premiered:
        date_match = _re.search(r"\d{4}-\d{2}-\d{2}", premiered)
        if date_match:
            result["premiered"] = date_match.group()
    rating = _text("rating")
    if rating:
        try:
            result["rating"] = float(rating)
        except ValueError:
            pass
    runtime = _text("runtime")
    if runtime:
        try:
            result["runtime"] = int(runtime)
        except ValueError:
            pass
    genres = [g.text.strip() for g in root.findall("genre") if g.text]
    if genres:
        result["genre"] = ", ".join(genres)
    actors = []
    for actor_el in root.findall("actor"):
        name_el = actor_el.find("name")
        if name_el is not None and name_el.text:
            actors.append(name_el.text.strip())
    if actors:
        result["actors"] = actors
    director = _text("director")
    if director:
        result["director"] = director
    studio = _text("studio")
    if studio:
        result["studio"] = studio
    return result


def build_local_metadata(folders, media_dirs: list) -> dict:
    """``build_local_metadata`` over every fixture directory.

    With DIFF-045 unfixed this is ``{'detected_year': <year>}`` at best: the
    ``nfo`` key can never appear because ``parse_nfo`` always returns ``{}`` and
    ``build_local_metadata`` only adds the key when the dict is truthy
    (folders.py:139-141).
    """
    results = []
    for rel_dir in media_dirs:
        path = MEDIA_DIR if rel_dir in ("", ".") else MEDIA_DIR / rel_dir
        name = "media" if rel_dir in ("", ".") else path.name
        nfo_path = folders.find_nfo_file(path)
        nfo_data = folders.parse_nfo(nfo_path) if nfo_path else {}
        intent = _parse_nfo_intent(Path(nfo_path)) if nfo_path else {}
        baseline = folders.build_local_metadata(path, name, "")
        expected = {}
        if intent:
            expected["nfo"] = intent
        year = folders.extract_year_from_name(name)
        if year:
            expected["detected_year"] = year
        results.append(
            {
                "dir": "." if rel_dir in ("", ".") else rel_dir,
                "folder_name": name,
                "nfo_path": _rel(MEDIA_DIR, nfo_path),
                "baseline_nfo": nfo_data,
                "baseline_local_metadata": baseline,
                "expected_after_diff_045": expected,
            }
        )
    return {
        "schema": SCHEMA_VERSION,
        "count": len(results),
        "results": results,
        "diff": "DIFF-045",
        "notes": {
            "source": "services/folders.py:136-144",
            "shape": "{'nfo': <parse_nfo result>, 'detected_year': int} — each key present "
            "only when truthy; the dict can be empty",
            "baseline_effect": "since parse_nfo always returns {}, 'nfo' is never present "
            "and local_metadata degrades to {'detected_year': N} or {}",
        },
    }


# ── section: covers.find_local_episode_still ────────────────────────────────

STILL_CASES = [
    # (relative directory, video basename) — built inside a temp dir
    ("plain", "movie.mkv"),
    ("with_jpg", "movie.mkv"),
    ("with_png", "movie.mkv"),
    ("with_webp", "movie.mkv"),
    ("with_jpeg", "movie.mkv"),
    ("with_cover", "movie.mkv"),
    ("with_still", "movie.mkv"),
    ("with_thumb", "movie.mkv"),
    ("with_all_markers", "movie.mkv"),
    ("with_all_exts", "movie.mkv"),
    ("only_other_stem", "movie.mkv"),
    ("multi_ext_same_marker", "movie.mkv"),
    ("video_missing", "ghost.mkv"),
    ("cjk_stem", "中文剧名 第一集.mkv"),
]

STILL_FIXTURE_CASES = [
    "Anime/葬送的芙莉莲/Season 1/葬送的芙莉莲 S01E01.mkv",
    "Anime/葬送的芙莉莲/Season 1/葬送的芙莉莲 S01E02.mkv",
    "Movies/2019/The.Matrix.1999.1080p.BluRay.x264/The.Matrix.1999.1080p.BluRay.x264.mkv",
    "中文目录/电视剧/第一季/中文剧名 第一集.mkv",
    "中文目录/电视剧/第一季/中文剧名 第二集.mkv",
    "Edge Cases/单视频目录/单视频.mkv",
    "Movies/2021/沙丘 Dune (2021)/沙丘 Dune (2021) - 2160p.mkv",
]


def build_find_local_episode_still(covers, workdir: Path) -> dict:
    """``covers.find_local_episode_still`` (covers.py:156-173).

    ``IMAGE_EXTS`` is a ``set`` (covers.py:9), so when a video has stills in
    more than one extension the winner depends on ``PYTHONHASHSEED``. The
    fixtures hold at most one still per video, so ``fixture_cases`` is stable
    and is the part the Rust port must match. Synthetic cases whose directory
    holds more than one extension for the same marker are recorded as
    ``ambiguous`` with the full candidate set and a **null** result — they are
    evidence of a defect, not a golden value (see spec §6, DIFF candidate
    S-05).
    """
    cases = []
    for rel_dir, video_name in STILL_CASES:
        directory = workdir / rel_dir
        directory.mkdir(parents=True, exist_ok=True)
        video = directory / video_name
        stem = video.stem
        created = []
        write = {
            "with_jpg": [f"{stem}.jpg"],
            "with_png": [f"{stem}.png"],
            "with_webp": [f"{stem}.webp"],
            "with_jpeg": [f"{stem}.jpeg"],
            "with_cover": [f"{stem}.cover.jpg"],
            "with_still": [f"{stem}.still.jpg"],
            "with_thumb": [f"{stem}.thumb.jpg"],
            "with_all_markers": [
                f"{stem}.cover.jpg",
                f"{stem}.still.jpg",
                f"{stem}.thumb.jpg",
            ],
            "with_all_exts": [
                f"{stem}.jpg",
                f"{stem}.png",
                f"{stem}.webp",
                f"{stem}.jpeg",
            ],
            "only_other_stem": ["other.jpg"],
            "multi_ext_same_marker": [f"{stem}.still.jpg", f"{stem}.still.png"],
        }.get(rel_dir, [])
        if rel_dir != "video_missing":
            video.write_bytes(b"")
        for name in write:
            (directory / name).write_bytes(b"")
            created.append(name)
        # Group existing candidates by which dependency step found them; a group
        # with >1 member is where the set iteration order decides the winner.
        ambiguous = _still_candidates_ambiguous(covers, video)
        cases.append(
            {
                "dir": rel_dir,
                "video": video_name,
                "created_files": sorted(created),
                "existing_candidates_sorted": _episode_still_candidates(covers, video),
                "candidate_count": len(_episode_still_candidates(covers, video)),
                "ambiguous": ambiguous,
                "result": None
                if ambiguous
                else _rel(workdir, covers.find_local_episode_still(str(video))),
            }
        )
    fixture_cases = []
    for rel_path in STILL_FIXTURE_CASES:
        absolute = MEDIA_DIR / rel_path
        fixture_cases.append(
            {
                "video": rel_path,
                "result": _rel(MEDIA_DIR, covers.find_local_episode_still(str(absolute))),
            }
        )
    return {
        "schema": SCHEMA_VERSION,
        "synthetic_cases": cases,
        "fixture_cases": fixture_cases,
        "notes": {
            "source": "covers.py:156-173",
            "candidate_order": "for ext in IMAGE_EXTS (a set → hash-seeded): "
            "{stem}{ext}; then for marker in EPISODE_IMAGE_MARKERS ('cover','still','thumb'): "
            "for ext in IMAGE_EXTS: {stem}.{marker}{ext}",
            "winner": "first candidate where exists() and is_file()",
            "stability": "the fixtures hold ONE still per video, so fixture_cases is stable "
            "and is the golden value. Where several extensions/markers exist the winner "
            "depends on PYTHONHASHSEED; those synthetic cases carry ambiguous=true and "
            "result=null on purpose. The Rust port should sort IMAGE_EXTS (and iterate a "
            "sorted marker list) so the choice becomes deterministic — see spec §6 S-05.",
        },
    }


def _episode_still_candidates(covers, video: Path) -> list:
    folder = video.parent
    stem = video.stem
    candidates = []
    for ext in covers.IMAGE_EXTS:
        candidates.append(f"{stem}{ext}")
    for marker in covers.EPISODE_IMAGE_MARKERS:
        for ext in covers.IMAGE_EXTS:
            candidates.append(f"{stem}.{marker}{ext}")
    return sorted(name for name in candidates if (folder / name).is_file())


def _still_candidates_ambiguous(covers, video: Path) -> bool:
    """True when the winner depends on ``IMAGE_EXTS`` set iteration order.

    Step 1 is ``{stem}{ext}`` for every ext; step 2 is ``{stem}.{marker}{ext}``
    for every (marker, ext). The first existing candidate wins, and within a
    step that ordering comes from the ``IMAGE_EXTS`` **set**, so a step with two
    existing files makes the result hash-seed dependent. Across steps the order
    is fixed (step 1 before step 2, markers in tuple order), so several markers
    with one hit each is still deterministic — unless two hits share a marker.
    """
    folder = video.parent
    stem = video.stem
    plain = [f"{stem}{ext}" for ext in covers.IMAGE_EXTS if (folder / f"{stem}{ext}").is_file()]
    if len(plain) > 1:
        return True
    if plain:
        return False
    for marker in covers.EPISODE_IMAGE_MARKERS:
        hits = [
            f"{stem}.{marker}{ext}"
            for ext in covers.IMAGE_EXTS
            if (folder / f"{stem}.{marker}{ext}").is_file()
        ]
        if len(hits) > 1:
            return True
        if hits:
            # This marker wins step 2 outright (tuple order), so no later
            # marker can change the result.
            return False
    return False


# ── section: subtitles.find_external_audio_tracks ───────────────────────────

AUDIO_STEM_CASES = [
    # (dir, video name, sibling audio files)
    ("none", "movie.mkv", []),
    ("exact", "movie.mkv", ["movie.mka"]),
    ("exact_multi", "movie.mkv", ["movie.mka", "movie.flac", "movie.aac"]),
    ("lang_suffix", "movie.mkv", ["movie.eng.mka", "movie.chs.flac"]),
    ("episode_match", "Show.S01E01.mkv", ["Show.S01E01.mka"]),
    ("episode_mismatch", "Show.S01E01.mkv", ["Show.S01E02.mka"]),
    ("no_episode_video", "movie.mkv", ["movie.02.mka"]),
    ("single_video_any", "movie.mkv", ["other.mka"]),
    ("double_video_any", "movie.mkv", ["other.mka"]),
    ("subs_dir", "movie.mkv", []),
    ("subs_dir_nested", "Season 1/Show.S01E01.mkv", []),
    ("video_ext_not_audio", "movie.mkv", ["movie.ac3"]),
    ("rmvb_not_video", "movie.mkv", []),
]

SUBS_DIR_CASES = [
    # (dir, video name, files to create) — exercises _collect_external_audio_files dirs
    ("Subs_sibling", "Show.S01E01.mkv", ["Subs/track.mka"]),
    ("subs_lower", "Show.S01E01.mkv", ["subs/track.mka"]),
    ("Subtitles_cjk", "Show.S01E01.mkv", ["字幕/track.mka"]),
    ("Subs_in_parent", "Season 1/Show.S01E01.mkv", ["Subs/track.mka"]),
    ("Subs_nested_by_folder", "Season 1/Show.S01E01.mkv", ["Subs/Season 1/track.mka"]),
]


def build_find_external_audio_tracks(subtitles, workdir: Path) -> dict:
    """``subtitles.find_external_audio_tracks`` (subtitles.py:339-386).

    The function caches by path for ``EXTERNAL_SUB_CACHE_TTL`` seconds
    (subtitles.py:65, 341-343); every synthetic case gets a unique path so the
    cache cannot mask a difference.
    """
    cases = []
    for rel_dir, video_name, siblings in AUDIO_STEM_CASES:
        directory = workdir / "audio" / rel_dir
        directory.mkdir(parents=True, exist_ok=True)
        video = directory / video_name
        video.parent.mkdir(parents=True, exist_ok=True)
        video.write_bytes(b"")
        if rel_dir == "double_video_any":
            (directory / "second.mkv").write_bytes(b"")
        for name in siblings:
            (directory / name).write_bytes(b"")
        collected = subtitles._collect_external_audio_files(video.parent)
        tracks = subtitles.find_external_audio_tracks(str(video))
        cases.append(
            {
                "dir": rel_dir,
                "video": video_name,
                "siblings": sorted(siblings),
                "collected_paths": sorted(p.name for p in collected),
                "collected_count": len(collected),
                "video_episode_number": subtitles._extract_episode_number(video.stem),
                "video_series_key": subtitles._series_key(video.stem),
                "single_video_folder": subtitles._count_video_files(video.parent) <= 1,
                "track_count": len(tracks),
                "tracks": [
                    {
                        "name": track["name"],
                        "language": track["language"],
                        "codec": track["codec"],
                        "format": track["format"],
                        "title": track["title"],
                        "source": track["source"],
                        "is_external": track["is_external"],
                    }
                    for track in tracks
                ],
            }
        )
    subs_cases = []
    for rel_dir, video_name, files in SUBS_DIR_CASES:
        directory = workdir / "subs" / rel_dir
        directory.mkdir(parents=True, exist_ok=True)
        video = directory / video_name
        video.parent.mkdir(parents=True, exist_ok=True)
        video.write_bytes(b"")
        for name in files:
            target = directory / name
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes(b"")
        collected = subtitles._collect_external_audio_files(video.parent)
        subs_cases.append(
            {
                "dir": rel_dir,
                "video": video_name,
                "created": sorted(files),
                "collected_paths": sorted(str(p.relative_to(directory)) for p in collected),
                "track_count": len(subtitles.find_external_audio_tracks(str(video))),
            }
        )
    fixture_cases = []
    for dirpath, dirnames, filenames in sorted(os.walk(MEDIA_DIR)):
        for name in sorted(filenames):
            if Path(name).suffix.lower() not in subtitles.VIDEO_EXTS:
                continue
            absolute = Path(dirpath) / name
            tracks = subtitles.find_external_audio_tracks(str(absolute))
            fixture_cases.append(
                {
                    "video": absolute.relative_to(MEDIA_DIR).as_posix(),
                    "collected_count": len(subtitles._collect_external_audio_files(Path(dirpath))),
                    "track_count": len(tracks),
                    "tracks": [
                        {
                            "name": track["name"],
                            "language": track["language"],
                            "codec": track["codec"],
                        }
                        for track in tracks
                    ],
                }
            )
    return {
        "schema": SCHEMA_VERSION,
        "synthetic_cases": cases,
        "subtitle_dir_cases": subs_cases,
        "fixture_cases": fixture_cases,
        "notes": {
            "source": "subtitles.py:339-386",
            "scan_dirs": "folder, then for base in (folder, folder.parent): each "
            "SUBTITLE_DIR_NAMES child, plus <that dir>/<folder.name> when it is a directory "
            "(subtitles.py:427-446). Deduplicated by (st_dev, st_ino) via _path_identity.",
            "candidate_order": "sorted by (parent.name.lower(), name.lower()) "
            "(subtitles.py:455)",
            "scoring": "subtitles.py:513-547 — 120 exact stem, 116 language-suffix-stripped "
            "stem, 100 normalised equal, 96 normalised strip-lang equal, 90 prefix+space, "
            "80 prefix, 60+4*n token overlap, 88/72 same episode, else 0. Episode mismatch "
            "in either direction short-circuits to 0.",
            "single_video_fallback": "when the folder holds <= 1 video, a sibling audio file "
            "pointing at no episode at all gets score 20 (subtitles.py:357-358)",
            "ordering": "output sorted by (-score, name.lower()); equal keys keep collection "
            "order because Python's sort is stable (subtitles.py:364)",
            "cache": "path-keyed, 5 second TTL, 256-entry cap (subtitles.py:63-65, 382-385) — "
            "synthetic cases use distinct paths",
            "rmvb_gap": "subtitles.VIDEO_EXTS contains .rmvb/.rm/.m2ts/.mts/.ogv but "
            "scanner.VIDEO_EXTS (title_match) does not, so those files are never scanned "
            "while still counting as 'a video in the folder' here",
        },
    }


# ── section: timezone behaviour of created_at ───────────────────────────────

TZ_PROBES = [
    # POSIX TZ strings so the probe works without tzdata being installed.
    ("UTC", "UTC0", 0),
    ("UTC+8 (Asia/Shanghai)", "XXX-8", 8 * 3600),
    ("UTC-5 (America/New_York, EST)", "XXX+5", -5 * 3600),
    ("UTC+5:30 (Asia/Kolkata)", "XXX-5:30", 5 * 3600 + 1800),
    ("UTC-3 (America/Sao_Paulo)", "XXX+3", -3 * 3600),
    ("UTC+14 (Pacific/Kiritimati)", "XXX-14", 14 * 3600),
    ("UTC-12 (Etc/GMT+12)", "XXX+12", -12 * 3600),
]


def build_created_at_timezone(scan_results) -> dict:
    """``created_at`` derivation and its dependency on the process timezone.

    ``scanner.py:180-181``::

        if folder_mtime:
            item["created_at"] = datetime.fromtimestamp(folder_mtime).strftime("%Y-%m-%d %H:%M:%S")

    ``datetime.fromtimestamp`` is a **local-time** conversion (no tzinfo), so the
    stored string is the folder mtime rendered in the host timezone. Under
    ``TZ=UTC`` (the golden run) that equals the UTC wall clock. The container
    runs with ``TZ`` unset → UTC; a developer's macOS shell does not.
    """
    utc_strings = sorted({item["created_at"] for item in scan_results if item.get("created_at")})
    probes = []
    original_tz = os.environ.get("TZ")
    try:
        for label, posix_tz, offset_seconds in TZ_PROBES:
            os.environ["TZ"] = posix_tz
            time.tzset()
            rendered = time.strftime("%Y-%m-%d %H:%M:%S", time.localtime(FIXED_MTIME_EPOCH))
            probes.append(
                {
                    "label": label,
                    "posix_tz": posix_tz,
                    "utc_offset_seconds": offset_seconds,
                    "localtime_rendering": rendered,
                }
            )
    finally:
        if original_tz is None:
            os.environ.pop("TZ", None)
        else:
            os.environ["TZ"] = original_tz
        time.tzset()

    return {
        "schema": SCHEMA_VERSION,
        "source": "scanner.py:126-129 (folder mtime) and scanner.py:180-181 (formatting)",
        "folder_mtime_epoch": FIXED_MTIME_EPOCH,
        "folder_mtime_iso_utc": FIXED_MTIME_ISO,
        "golden_run_tz": "UTC",
        "distinct_created_at_values": utc_strings,
        "all_items_have_created_at": all(bool(item.get("created_at")) for item in scan_results),
        "tz_probes": probes,
        "conclusion": {
            "rust_must_reproduce_local_time": True,
            "why": "datetime.fromtimestamp(ts) renders in the process-local timezone. "
            "Under TZ=UTC the result is the UTC wall clock; with TZ=Asia/Shanghai the same "
            "mtime renders 8 hours later (see tz_probes). created_at is TEXT and is compared "
            "by the data-compat export, so the Rust port must use the same local-time rule.",
            "container_behaviour": "the Docker image does not set TZ, so the container is UTC "
            "and the value equals the UTC clock — but a native/desktop deployment or a "
            "docker run with -e TZ=Asia/Shanghai is not.",
            "failure_mode_if_ignored": "rows created by Rust would be 8h (or whatever the "
            "offset is) away from rows created by Python on a non-UTC host, and "
            "created_at ordering / folder created_max sorting would shift.",
        },
        "notes": {
            "format": "%Y-%m-%d %H:%M:%S — no timezone suffix, no fractional seconds",
            "zero_mtime": "`if folder_mtime:` is truthiness, not `is not None`; an mtime of "
            "exactly 0 is falsy and the key is omitted entirely (scanner.py:180)",
            "getmtime_failure": "OSError → folder_mtime = None → key omitted (scanner.py:126-129)",
            "rescan_behaviour": "upsert_movie runs a separate "
            "`UPDATE movies SET created_at=?` only when data['created_at'] is truthy "
            "(database.py:246-248), so created_at follows the folder mtime on every scan",
        },
    }


# ── section: upsert semantics ───────────────────────────────────────────────


UPSERT_SCENARIOS = [
    {
        "name": "main_rescan_keeps_scraped_title",
        "existing": {
            "code": "OLD-CODE",
            "title": "Scraped Title",
            "clean_title": "Scraped Clean",
            "display_title": "Scraped Display",
            "actress": "Scraped Actress",
            "release_date": "2021-01-01",
            "duration": 7200,
            "cover_local": "cover-existing",
            "cover_remote": "https://example.invalid/remote.jpg",
            "tmdb_type": "movie",
            "tmdb_season": 2,
            "tmdb_episode": 7,
            "episode_title": "Scraped Episode",
            "episode_still": "still-existing",
            "content_role": "main",
        },
        "incoming": {
            "code": "NEW-CODE",
            "title": "Local Title",
            "clean_title": "Local Clean",
            "display_title": "Local Display",
            "actress": None,
            "release_date": None,
            "duration": 1440,
            "cover_local": None,
            "cover_remote": None,
            "tmdb_type": None,
            "tmdb_season": None,
            "tmdb_episode": None,
            "episode_title": None,
            "episode_still": None,
            "local_metadata": '{"detected_year": 1999}',
            "content_role": "main",
            "created_at": "2020-01-01 00:00:00",
        },
    },
    {
        "name": "main_rescan_empty_title_keeps_scraped",
        "existing": {"code": "OLD", "title": "Scraped", "clean_title": "Scraped Clean"},
        "incoming": {
            "code": "NEW",
            "title": "",
            "clean_title": "",
            "display_title": "",
            "local_metadata": "{}",
            "created_at": "2020-01-01 00:00:00",
        },
    },
    {
        "name": "main_rescan_fills_missing",
        "existing": {"code": "OLD", "title": None, "tmdb_type": None},
        "incoming": {
            "code": "NEW",
            "title": "Local Title",
            "tmdb_type": "tv",
            "tmdb_season": 3,
            "local_metadata": "{}",
            "created_at": "2020-01-01 00:00:00",
        },
    },
    {
        "name": "special_rescan_clears_scraped",
        "existing": {
            "code": "OLD",
            "title": "Scraped",
            "overview": "Scraped overview",
            "tmdb_id": 999,
            "tmdb_type": "tv",
            "cast": '[{"name":"x"}]',
            "pending_review": 1,
            "review_candidates": '{"a":1}',
            "content_role": "special",
            "special_parent_levels": "Show",
        },
        "incoming": {
            "code": "NCED",
            "title": "NCED",
            "clean_title": "NCED",
            "display_title": "NCED",
            "content_role": "special",
            "special_parent_levels": "Show",
            "local_metadata": "{}",
            "created_at": "2020-01-01 00:00:00",
        },
    },
    {
        "name": "main_to_special_transition",
        "existing": {"code": "MAIN", "title": "Main Title", "content_role": "main"},
        "incoming": {
            "code": "SP",
            "title": "SP",
            "content_role": "special",
            "special_parent_levels": "Show",
            "local_metadata": "{}",
            "created_at": "2020-01-01 00:00:00",
        },
    },
    {
        "name": "special_to_main_transition",
        "existing": {"code": "SP", "title": "SP", "content_role": "special", "special_parent_levels": "Show"},
        "incoming": {
            "code": "MAIN",
            "title": "Main Title",
            "clean_title": "Main Title",
            "content_role": "main",
            "local_metadata": "{}",
            "created_at": "2020-01-01 00:00:00",
        },
    },
    {
        "name": "insert_new_main",
        "existing": None,
        "incoming": {
            "code": "ALPHA-001",
            "title": "Alpha",
            "clean_title": "Alpha",
            "display_title": "Alpha",
            "folder_levels": "Alpha",
            "media_root": "/media/library",
            "local_metadata": '{"detected_year": 2019}',
            "content_role": "main",
            "created_at": "2020-01-01 00:00:00",
        },
    },
    {
        "name": "insert_new_special",
        "existing": None,
        "incoming": {
            "code": "NCED",
            "title": "NCED",
            "content_role": "special",
            "special_parent_levels": "Show",
            "folder_levels": "Show/sp",
            "media_root": "/media/library",
            "local_metadata": "{}",
            "created_at": "2020-01-01 00:00:00",
        },
    },
]

UPSERT_COLUMNS = [
    "code",
    "title",
    "original_title",
    "overview",
    "actress",
    "release_date",
    "duration",
    "cover_local",
    "cover_remote",
    "fanart_local",
    "javdb_url",
    "javdb_score",
    "javdb_likes",
    "javdb_thumbnails",
    "folder_levels",
    "local_metadata",
    "media_root",
    "tmdb_id",
    "tmdb_type",
    "tmdb_season",
    "tmdb_episode",
    "episode_title",
    "episode_overview",
    "episode_still",
    "episode_still_local",
    "clean_title",
    "episode_number",
    "display_title",
    "external_audio_tracks",
    "cast",
    "crew",
    "scraper_source",
    "source_id",
    "bangumi_id",
    "javdb_id",
    "scraper_raw",
    "pending_review",
    "review_candidates",
    "genre",
    "keywords",
    "studios",
    "tagline",
    "status",
    "content_rating",
    "content_role",
    "special_parent_levels",
    "created_at",
]


async def _upsert_scenario(scenario: dict, storage_root: Path) -> dict:
    """Run one ``upsert_movie`` scenario against a throwaway database."""
    from app import database
    from app.config import settings

    data_dir = storage_root / scenario["name"]
    data_dir.mkdir(parents=True, exist_ok=True)
    settings.data_dir = str(data_dir)
    await database.close_db_pool()
    await database.init_db()
    db = await database.get_db()
    try:
        path = f"/media/upsert/{scenario['name']}/movie.mkv"
        existing_id = None
        if scenario["existing"] is not None:
            row = {"path": path, "code": scenario["existing"].get("code") or "CODE"}
            row.update(scenario["existing"])
            columns = ", ".join(f'"{c}"' for c in row)
            placeholders = ",".join("?" * len(row))
            await db.execute(
                f"INSERT INTO movies ({columns}) VALUES ({placeholders})", tuple(row.values())
            )
            await db.commit()
            cur = await db.execute("SELECT id FROM movies WHERE path=?", (path,))
            existing_id = (await cur.fetchone())["id"]

        incoming = dict(scenario["incoming"])
        incoming["path"] = path
        returned_id = await database.upsert_movie(incoming)

        cur = await db.execute("SELECT * FROM movies WHERE path=?", (path,))
        row = await cur.fetchone()
        record = {}
        for column in UPSERT_COLUMNS:
            record[column] = row[column] if column in row.keys() else None
        cur = await db.execute("SELECT COUNT(*) FROM movies")
        total = (await cur.fetchone())[0]
        return {
            "name": scenario["name"],
            "existing": scenario["existing"],
            "incoming": {k: v for k, v in scenario["incoming"].items()},
            "existing_id": existing_id,
            "returned_id": returned_id,
            "id_preserved": existing_id is None or existing_id == returned_id,
            "row_count": total,
            "result_row": record,
            "changed_columns": sorted(
                column
                for column in UPSERT_COLUMNS
                if column != "created_at"
                and _normalise(scenario["existing"], column) != record[column]
            ),
        }
    finally:
        await database.close_db_pool()


def _normalise(existing: dict | None, column: str):
    if not existing:
        return None
    return existing.get(column)


async def build_upsert_semantics(workdir: Path) -> dict:
    storage = workdir / "upsert"
    storage.mkdir(parents=True, exist_ok=True)
    results = []
    for scenario in UPSERT_SCENARIOS:
        results.append(await _upsert_scenario(scenario, storage))
    return {
        "schema": SCHEMA_VERSION,
        "count": len(results),
        "results": results,
        "columns": UPSERT_COLUMNS,
        "notes": {
            "source": "database.py:181-279 with _normalize_special_movie_data (database.py:127-178)",
            "lookup": "SELECT id FROM movies WHERE path = ? (database.py:184) — path is UNIQUE, "
            "so identity is the path string and never the inode or the file name",
            "main_update": "database.py:213-245. COALESCE keeps the existing value when the "
            "incoming value is NULL — this is what stops a rescan from wiping scraped data. "
            "`title=COALESCE(NULLIF(title,''), ?)` is the only NULLIF: an existing empty-string "
            "title is replaced, a NULL one is not.",
            "main_update_unconditionally_overwritten": [
                "code (NOT NULL; scanner always passes something)",
                "folder_levels",
                "local_metadata",
                "media_root (defaults to '')",
                "content_role (defaults to 'main')",
                "special_parent_levels (may be set to NULL)",
                "updated_at = datetime('now')",
            ],
            "main_update_coalesced": [
                "title (via NULLIF)",
                "actress",
                "release_date",
                "duration",
                "cover_local",
                "cover_remote",
                "fanart_local",
                "javdb_url",
                "javdb_score",
                "javdb_likes",
                "javdb_thumbnails",
                "tmdb_type",
                "tmdb_season",
                "tmdb_episode",
                "episode_title",
                "episode_still",
                "episode_still_local",
                "clean_title",
                "episode_number",
                "display_title",
                "external_audio_tracks",
            ],
            "special_update": "database.py:188-211 — no COALESCE except duration, cover_local "
            "and external_audio_tracks; every scraped column is set to NULL outright. "
            "This is intentional: specials must never keep scraped metadata.",
            "insert": "database.py:251-277 — all 29 columns, external_audio_tracks defaults to "
            "'[]', created_at gets whatever scan_media passed (or NULL).",
            "created_at_writeback": "database.py:246-248 — a second UPDATE runs only when the "
            "incoming dict carries a truthy created_at; it runs on both the main and the "
            "special branch.",
            "never_deletes": "upsert_movie never DELETEs, so movies.id is stable across "
            "rescans and user_data.item_id cannot be orphaned (05-data-compat.md §1).",
        },
    }


# ── section: cleanup guard matrix ───────────────────────────────────────────


CLEANUP_SCENARIOS = [
    # Every scenario is materialised on disk and run through the real function.
    {"name": "root_missing_all_rows", "rows": 5, "missing": 5, "root": "missing", "scanned": 0},
    {"name": "root_missing_scanned_none", "rows": 5, "missing": 5, "root": "missing", "scanned": None},
    {"name": "root_is_a_file", "rows": 5, "missing": 5, "root": "file", "scanned": 0},
    {"name": "root_empty_dir", "rows": 5, "missing": 5, "root": "empty", "scanned": 0},
    {"name": "root_empty_dir_scanned_positive", "rows": 5, "missing": 5, "root": "empty", "scanned": 3},
    {"name": "no_rows", "rows": 0, "missing": 0, "root": "ok", "scanned": 0},
    {"name": "nothing_missing", "rows": 5, "missing": 0, "root": "ok", "scanned": 5},
    {"name": "single_deletion", "rows": 5, "missing": 1, "root": "ok", "scanned": 4},
    {"name": "below_min_rows_19", "rows": 19, "missing": 19, "root": "ok", "scanned": 1},
    {"name": "below_min_rows_19_half", "rows": 19, "missing": 10, "root": "ok", "scanned": 9},
    {"name": "at_min_rows_20_half", "rows": 20, "missing": 10, "root": "ok", "scanned": 10},
    {"name": "at_min_rows_20_over_half", "rows": 20, "missing": 11, "root": "ok", "scanned": 9},
    {"name": "at_min_rows_20_all", "rows": 20, "missing": 20, "root": "ok", "scanned": 1},
    {"name": "ratio_49_of_100", "rows": 100, "missing": 49, "root": "ok", "scanned": 51},
    {"name": "ratio_exactly_50_of_100", "rows": 100, "missing": 50, "root": "ok", "scanned": 50},
    {"name": "ratio_51_of_100", "rows": 100, "missing": 51, "root": "ok", "scanned": 49},
    {"name": "ratio_19_of_20", "rows": 20, "missing": 19, "root": "ok", "scanned": 1},
    {"name": "scanned_zero_with_rows", "rows": 20, "missing": 0, "root": "ok", "scanned": 0},
    {"name": "scanned_zero_with_rows_and_missing", "rows": 20, "missing": 20, "root": "ok", "scanned": 0},
    {"name": "scanned_none_with_rows", "rows": 20, "missing": 0, "root": "ok", "scanned": None},
    {"name": "unmount_then_remount", "rows": 20, "missing": 0, "root": "missing", "scanned": 0},
]


async def build_cleanup_matrix(scanner, workdir: Path) -> dict:
    """Five guard levels, exercised with real files on disk.

    Scenarios are built so that ``rows`` movie rows exist in the database and
    exactly ``missing`` of them no longer have a file. ``scanned`` is passed
    straight to ``cleanup_deleted_files(scanned_count=...)``, mirroring
    ``run_scan_for_root`` (scanner.py:951).
    """
    storage = workdir / "cleanup"
    storage.mkdir(parents=True, exist_ok=True)
    from app import database
    from app.config import settings

    results = []
    for index, scenario in enumerate(CLEANUP_SCENARIOS):
        data_dir = storage / f"{index:02d}_{scenario['name']}"
        data_dir.mkdir(parents=True, exist_ok=True)
        settings.data_dir = str(data_dir)
        await database.close_db_pool()
        await database.init_db()
        try:
            db = await database.get_db()

            root = data_dir / "media"
            if scenario["root"] == "missing":
                pass  # never created: simulates an unmounted bind mount
            elif scenario["root"] == "file":
                root.write_bytes(b"")  # a regular file where a directory is expected
            else:
                root.mkdir(parents=True, exist_ok=True)

            rows = scenario["rows"]
            missing = scenario["missing"]
            created = 0
            for i in range(rows):
                path = root / f"file_{i:03d}.mkv"
                if scenario["root"] == "ok" and i >= missing:
                    path.write_bytes(b"")
                    created += 1
                await db.execute(
                    "INSERT INTO movies (path, code, media_root, folder_levels) VALUES (?,?,?,?)",
                    (str(path), f"CODE-{i}", str(root), ""),
                )
            # A second library that must never be touched by this cleanup.
            other_root = data_dir / "other"
            other_root.mkdir(parents=True, exist_ok=True)
            other_path = other_root / "keep.mkv"
            other_path.write_bytes(b"")
            await db.execute(
                "INSERT INTO movies (path, code, media_root, folder_levels) VALUES (?,?,?,?)",
                (str(other_path), "OTHER", str(other_root), ""),
            )
            await db.commit()

            probe = scanner._probe_media_root(str(root))
            result = await scanner.cleanup_deleted_files(
                str(root), scanned_count=scenario["scanned"]
            )
            cur = await db.execute(
                "SELECT COUNT(*) FROM movies WHERE media_root=?", (str(root),)
            )
            remaining = (await cur.fetchone())[0]
            cur = await db.execute("SELECT path FROM movies WHERE media_root=?", (str(root),))
            remaining_paths = sorted(Path(r["path"]).name for r in await cur.fetchall())
            cur = await db.execute(
                "SELECT COUNT(*) FROM movies WHERE media_root=?", (str(other_root),)
            )
            other_remaining = (await cur.fetchone())[0]

            results.append(
                {
                    "name": scenario["name"],
                    "rows": rows,
                    "missing": missing,
                    "missing_ratio": (missing / rows) if rows else None,
                    "scanned_count_argument": scenario["scanned"],
                    "root_state": scenario["root"],
                    "probe_media_root": probe,
                    "files_on_disk": created,
                    "removed": result.removed,
                    "skipped_reason": result.skipped_reason,
                    "remaining_rows": remaining,
                    "remaining_paths": remaining_paths,
                    "other_library_rows": other_remaining,
                }
            )
        finally:
            # aiosqlite keeps a thread per connection: leaking one hangs
            # interpreter exit, so the pool must be closed on every path.
            await database.close_db_pool()
        await database.close_db_pool()
    await database.close_db_pool()
    return {
        "schema": SCHEMA_VERSION,
        "count": len(results),
        "results": results,
        "guards": [
            {
                "level": 1,
                "condition": "no rows for this media_root → CleanupResult(0)",
                "source": "scanner.py:865-868",
            },
            {
                "level": 2,
                "condition": "_probe_media_root() returns a reason (missing / not a directory / "
                "OSError while stat-ing) → CleanupResult(0, reason)",
                "source": "scanner.py:821-831, 870-876",
            },
            {
                "level": 3,
                "condition": "`not scanned_count` (0 or None) while rows exist → "
                "CleanupResult(0, reason)",
                "source": "scanner.py:878-884",
            },
            {
                "level": 4,
                "condition": "len(rows) >= 20 AND len(missing)/len(rows) > 0.5 → "
                "CleanupResult(0, reason)",
                "source": "scanner.py:890-899",
            },
            {
                "level": 5,
                "condition": "otherwise DELETE FROM movies WHERE id=? for each missing row, "
                "then commit",
                "source": "scanner.py:901-905",
            },
        ],
        "notes": {
            "source": "scanner.py:812-905",
            "ratio_comparison": "STRICTLY greater than 0.5: 50 of 100 rows missing (exactly "
            "0.5) is still deleted; 51 of 100 is skipped. The min-rows gate is >= 20, so 19 "
            "rows never reach the ratio check regardless of the ratio.",
            "scanned_count_truthiness": "`if not scanned_count` catches 0 and None but not 1. "
            "run_scan_for_root passes len(results) (scanner.py:951), so a mount that resolves "
            "to an empty directory yields 0 and hits guard 3.",
            "per_row_probe": "the level-5 deletion path probes each path with Path(...).exists() "
            "in _missing_movie_ids (scanner.py:834-843); OSError means 'unreadable, not proof of "
            "deletion' and the row is kept.",
            "delete_scope": "DELETE FROM movies WHERE id=? — no media_root re-check, but the id "
            "came from the media_root-filtered SELECT. tags cascade (FOREIGN KEY ... ON DELETE "
            "CASCADE); user_data has NO foreign key and is orphaned by any delete.",
            "warning_text": "every skip logs `Scan cleanup skipped for <root>: <reason>. <N> "
            "existing records were preserved — verify the mount, then rescan.` "
            "(scanner.py:872-875, 880-883, 895-898)",
            "result_shape": "CleanupResult(removed, skipped_reason); run_scan_for_root surfaces "
            "skipped_reason as cleanup_skipped (scanner.py:953-954, 978)",
        },
    }


# ── section: synthetic scan layouts (root sp, empty dirs, pruning) ──────────

# Each layout is a dict of relative path → kind ("file" | "dir"). "file" entries
# are zero-byte .mkv placeholders unless the name has another extension.
SYNTHETIC_LAYOUTS = [
    {
        "name": "root_sp_only",
        "desc": "a media root containing only sp/ → nothing is scanned",
        "entries": {"sp/a.mkv": "file", "sp/deep/b.mkv": "file"},
    },
    {
        "name": "root_sp_plus_main",
        "desc": "root-level sp/ is skipped entirely, siblings are scanned",
        "entries": {"sp/a.mkv": "file", "main.mkv": "file"},
    },
    {
        "name": "nested_sp",
        "desc": "nested sp/ becomes content_role='special' with the ancestor prefix",
        "entries": {"Show/Show.S01E01.mkv": "file", "Show/sp/bonus.mkv": "file"},
    },
    {
        "name": "nested_sp_deep",
        "desc": "everything under a nested sp/ stays special, at any depth",
        "entries": {"Show/sp/a/b/c.mkv": "file"},
    },
    {
        "name": "sp_named_twice",
        "desc": "the first special segment wins → parent is the prefix before it",
        "entries": {"A/sp/B/sp/c.mkv": "file"},
    },
    {
        "name": "empty_directories",
        "desc": "empty directories produce no item ('Edge Cases/空目录' equivalent)",
        "entries": {"empty": "dir", "empty/nested": "dir", "Show/Show.E01.mkv": "file"},
    },
    {
        "name": "skip_dir_bypassed",
        "desc": "DIFF-047 baseline: parent has NO video, so pruning never runs and "
        ".hidden/__MACOSX leak in",
        "entries": {
            "Edge Cases/.hidden/leak.mkv": "file",
            "Edge Cases/__MACOSX/leak.mkv": "file",
            "Edge Cases/正常子目录/ok.mkv": "file",
        },
    },
    {
        "name": "skip_dir_effective",
        "desc": "DIFF-047 baseline: parent HAS a video, so pruning runs and "
        ".hidden/__MACOSX are excluded",
        "entries": {
            "Edge Cases/父目录视频.mkv": "file",
            "Edge Cases/.hidden/skip.mkv": "file",
            "Edge Cases/__MACOSX/skip.mkv": "file",
            "Edge Cases/正常子目录/ok.mkv": "file",
        },
    },
    {
        "name": "skip_dir_parent_has_video_only_in_subdir",
        "desc": "a video two levels down still does not enable pruning at the parent",
        "entries": {
            "Top/Sub/video.mkv": "file",
            "Top/.hidden/leak.mkv": "file",
        },
    },
    {
        "name": "video_ext_case",
        "desc": "extensions are matched case-insensitively and .rmvb/.iso etc. are not "
        "in scanner VIDEO_EXTS",
        "entries": {
            "A/upper.MKV": "file",
            "A/mixed.Mp4": "file",
            "A/rmvb.rmvb": "file",
            "A/iso.iso": "file",
            "A/srt.srt": "file",
        },
    },
    {
        "name": "root_level_files",
        "desc": "files directly in the media root get folder_levels='.' and role main",
        "entries": {"root.mkv": "file", "Sub/child.mkv": "file"},
    },
    {
        "name": "special_dir_names",
        "desc": "every SPECIAL_DIR_NAMES member creates a special; a near-miss does not",
        "entries": {
            "Show/Specials/a.mkv": "file",
            "Show/Extras/b.mkv": "file",
            "Show/特典/c.mkv": "file",
            "Show/NCED/d.mkv": "file",
            "Show/behind the scenes/e.mkv": "file",
            "Show/Extras2/f.mkv": "file",
            "Show/g.mkv": "file",
        },
    },
]


def build_scan_edge_cases(scanner, workdir: Path) -> dict:
    """``scan_media`` over synthetic layouts covering the awkward branches.

    These exist because the checked-in fixtures cannot express every shape (an
    empty directory does not survive git, and the pruning asymmetry needs
    matched pairs), and because the golden comparison must be able to tell a
    DIFF-047 fix apart from a regression.
    """
    results = []
    for index, layout in enumerate(SYNTHETIC_LAYOUTS):
        root = workdir / "layouts" / f"{index:02d}_{layout['name']}"
        root.mkdir(parents=True, exist_ok=True)
        for relative, kind in layout["entries"].items():
            target = root / relative
            if kind == "dir":
                target.mkdir(parents=True, exist_ok=True)
            else:
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_bytes(b"")
        items = scanner.scan_media(root=str(root))
        results.append(
            {
                "name": layout["name"],
                "desc": layout["desc"],
                "entries": layout["entries"],
                "item_count": len(items),
                "items": [
                    {
                        "relative_path": Path(item["path"]).relative_to(root).as_posix(),
                        "folder_levels": item["folder_levels"],
                        "content_role": item.get("content_role"),
                        "special_parent_levels": item.get("special_parent_levels"),
                        "code": item["code"],
                        "title": item["title"],
                        "clean_title": item.get("clean_title"),
                    }
                    for item in items
                ],
            }
        )
    return {
        "schema": SCHEMA_VERSION,
        "count": len(results),
        "results": results,
        "notes": {
            "root_level_sp": "detect_special_parent_levels('sp') == '' → dirnames cleared and "
            "the whole subtree skipped (scanner.py:104-109); a media root that is *only* sp/ "
            "therefore yields an empty list, which run_scan_for_root turns into "
            "scanned_count=0 → cleanup guard 3",
            "empty_dir": "scan_media emits nothing for a directory without video files "
            "(scanner.py:110-111) and nothing for a directory with no files at all",
            "diff_047": "skip_dir_bypassed vs skip_dir_effective are the matched pair: the "
            "same .hidden/__MACOSX names are scanned in the first and pruned in the second, "
            "purely because the parent directory happens to hold a video file. The Rust "
            "target prunes in both (DIFF-047); the harness must expect extra items in the "
            "bypassed layout for Python and none for Rust.",
            "extensions": "Path(f).suffix.lower() in VIDEO_EXTS where VIDEO_EXTS comes from "
            "title_match.py:79 (11 entries, no .rmvb/.rm/.m2ts/.mts/.ogv)",
            "root_level_files": "folder_levels is str(folder.relative_to(base)) → '.' for the "
            "root itself; detect_special_parent_levels('.') == None so the items are main",
        },
    }


# ── section: run_scan_for_root ──────────────────────────────────────────────


async def build_scan_run(workdir: Path) -> dict:
    """Full ``run_scan_for_root`` against the fixtures with the scraper disabled.

    The library's scraper is set to ``none`` so ``scrape_for_library`` returns
    immediately (scanner.py:510-513) and no network is touched.
    """
    from app import database
    from app.config import settings
    import app.scanner as scanner

    data_dir = workdir / "scanrun"
    data_dir.mkdir(parents=True, exist_ok=True)
    settings.data_dir = str(data_dir)
    await database.close_db_pool()
    await database.init_db()
    try:
        db = await database.get_db()
        await db.execute(
            "INSERT INTO library_settings (media_root, scraper, enabled) VALUES (?,?,?)",
            (str(REPO_ROOT / SCAN_ROOT), "none", 1),
        )
        await db.commit()

        result = await scanner.run_scan_for_root(str(REPO_ROOT / SCAN_ROOT), trigger="manual")
        cur = await db.execute(
            "SELECT path, code, title, folder_levels, content_role, special_parent_levels, "
            "local_metadata, clean_title, episode_number, display_title, external_audio_tracks, "
            "created_at, updated_at FROM movies ORDER BY id"
        )
        rows = [dict(row) for row in await cur.fetchall()]
    finally:
        await database.close_db_pool()

    normalized_rows = []
    for row in rows:
        entry = dict(row)
        entry["path"] = Path(entry["path"]).relative_to(REPO_ROOT).as_posix()
        # updated_at is datetime('now') — not reproducible, recorded as a marker.
        entry["updated_at"] = "<now>"
        normalized_rows.append(entry)

    return {
        "schema": SCHEMA_VERSION,
        "result": {
            "media_root": "<fixtures/media>",
            "queued": result["queued"],
            "trigger": result["trigger"],
            "runs": result["runs"],
            "total": result["total"],
            "removed": result["removed"],
            "cleanup_skipped": result["cleanup_skipped"],
        },
        "result_keys": sorted(result.keys()),
        "row_count": len(normalized_rows),
        "rows_in_insert_order": normalized_rows,
        "auto_assigned_ids": list(range(1, len(normalized_rows) + 1)),
        "notes": {
            "source": "scanner.py:908-979",
            "bypass_cache": "trigger == 'manual' → bypass_cache defaults to True and the "
            "function re-enters itself with bypass_cache=False inside bypass_scraper_cache() "
            "(scanner.py:909-913)",
            "lock": "per-root asyncio.Lock; if already locked, _scan_pending.add(root) and an "
            "immediate {'queued': True, ...} return (scanner.py:917-921)",
            "loop": "`while True`: scan → upsert each item under the sqlite write semaphore → "
            "cleanup under the same semaphore → scrape → break unless the root was re-queued "
            "or cancelled (scanner.py:928-969)",
            "queued_trigger": "a follow-up run rewrites trigger to 'queued' (scanner.py:969) "
            "and the final result reports that value",
            "cancel": "request_cancel_scan() sets a flag; the loop breaks after scrape and "
            "drops both the cancel flag and any pending marker (scanner.py:959-963)",
            "id_allocation": "ids are AUTOINCREMENT in upsert order, i.e. os.walk order then "
            "the sorted media_files order inside each directory. Reproducing the order is what "
            "makes ids identical between Python and Rust.",
            "scrape_disabled": "library scraper='none' → scrape_for_library logs and returns "
            "(scanner.py:510-513); no network access",
            "updated_at": "written as datetime('now') by upsert_movie, recorded as '<now>'",
            "removed": "0 on a fresh database; run twice and the second run also reports 0",
        },
    }


# ── driver ──────────────────────────────────────────────────────────────────


def _collect_media_dirs() -> list:
    """Every directory under fixtures/media, relative to it, sorted."""
    dirs = []
    for dirpath, dirnames, filenames in os.walk(MEDIA_DIR):
        rel = os.path.relpath(dirpath, MEDIA_DIR)
        dirs.append("" if rel == "." else rel.replace(os.sep, "/"))
    return sorted(dirs)


def _collect_nfo_paths() -> list:
    paths = []
    for dirpath, dirnames, filenames in sorted(os.walk(MEDIA_DIR)):
        for name in sorted(filenames):
            if Path(name).suffix.lower() == ".nfo":
                paths.append((Path(dirpath) / name).relative_to(MEDIA_DIR).as_posix())
    return sorted(paths)


async def _run(out_dir: Path) -> int:
    _assert_environment()
    fixture_state = _restore_fixture_mtimes()

    scanner, folders, covers, subtitles = _load_modules()
    cleanup_constants = _assert_cleanup_constants(scanner)

    workdir = Path(tempfile.mkdtemp(prefix="mediatree-b2-golden."))
    try:
        # ── scan sections ────────────────────────────────────────────────
        previous_root = str(REPO_ROOT / SCAN_ROOT)
        results = scanner.scan_media(root=previous_root)
        results = _relativise_items(results, SCAN_ROOT)

        datasets: dict[str, object] = {}
        datasets["constants"] = build_constants(folders, covers, subtitles, scanner)
        datasets["cleanup_constants"] = cleanup_constants
        datasets["walk_order"] = build_walk_order(results)
        datasets["raw_readdir_order"] = build_raw_readdir_order()
        datasets["scan_items"] = build_scan_items(results)
        datasets["special_roles"] = build_special_roles(results)
        datasets["created_at_timezone"] = build_created_at_timezone(results)

        # ── services/folders.py ──────────────────────────────────────────
        media_dirs = _collect_media_dirs()
        datasets["should_skip_dir"] = build_should_skip_dir(folders)
        datasets["detect_special_parent_levels"] = build_detect_special_parent_levels(folders)
        datasets["extract_year_from_name"] = build_extract_year(folders, media_dirs)
        datasets["cover_and_nfo_lookup"] = build_cover_and_nfo(folders)
        datasets["parse_nfo"] = build_parse_nfo(folders, _collect_nfo_paths())
        datasets["local_metadata"] = build_local_metadata(folders, media_dirs)

        # ── covers / subtitles ───────────────────────────────────────────
        datasets["find_local_episode_still"] = build_find_local_episode_still(
            covers, workdir / "stills"
        )
        datasets["find_external_audio_tracks"] = build_find_external_audio_tracks(
            subtitles, workdir / "audio_cases"
        )

        # ── database-facing sections ─────────────────────────────────────
        datasets["upsert_semantics"] = await build_upsert_semantics(workdir)
        datasets["cleanup_matrix"] = await build_cleanup_matrix(scanner, workdir)
        datasets["scan_edge_cases"] = build_scan_edge_cases(scanner, workdir)
        datasets["scan_run"] = await build_scan_run(workdir)
    finally:
        shutil.rmtree(workdir, ignore_errors=True)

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
        "topic": "scan",
        "task_card": "B2",
        "schema": SCHEMA_VERSION,
        "generator": "tools/golden/scan.py",
        "generator_version": GENERATOR_VERSION,
        "generator_sha256": _sha256_file(Path(__file__).resolve()),
        "baseline_commit": BASELINE_COMMIT,
        "generation_command": (
            "python3.11 rust/tools/fixture-gen/generate.py --out fixtures/media "
            "--restore-mtimes && PYTHONPATH=backend TZ=UTC MT_NET_OFFLINE=1 "
            "python3.11 -I tools/golden/scan.py --out fixtures/golden/scan/"
        ),
        "python_version": sys.version.split()[0],
        "python_implementation": sys.implementation.name,
        "python_isolated": True,
        "tz": os.environ.get("TZ"),
        "offline": os.environ.get("MT_NET_OFFLINE"),
        "fixtures": fixture_state,
        "source_sha256": {
            relative: _sha256_file(python_source.file(relative)) for relative in SOURCE_FILES
        },
        "dataset_count": len(datasets),
        "datasets": sorted(datasets),
        "output_sha256": output_hashes,
        "aggregate_sha256": aggregate,
        "diffs_recorded": {
            "DIFF-045": "parse_nfo returns {} for every NFO in the baseline; see "
            "parse_nfo.json / local_metadata.json (expected_after_diff_045)",
            "DIFF-046": "subtitle encoding detection is out of scope for B2 and is recorded by "
            "B7; find_external_audio_tracks does not decode content",
            "DIFF-047": "should_skip_dir pruning runs after `if not media_files: continue`; see "
            "walk_order.json + raw_readdir_order.json + special_roles.json",
        },
    }
    _write_json(out_dir / "MANIFEST.json", manifest)

    print(f"wrote {len(datasets)} datasets to {out_dir}")
    for name in sorted(output_hashes):
        print(f"  {name}  {output_hashes[name]}")
    print(f"aggregate_sha256={aggregate}")
    return 0


def _relativise_items(items: list, root_name: str) -> list:
    """Rewrite absolute paths to ``<root_name>/...`` so goldens are portable."""
    prefix = str(REPO_ROOT / root_name)
    out = []
    for item in items:
        copy = dict(item)
        for key in ("path", "cover_local", "episode_still", "episode_still_local", "media_root"):
            value = copy.get(key)
            if isinstance(value, str) and value.startswith(prefix):
                suffix = value[len(prefix):].lstrip("/")
                copy[key] = f"{root_name}/{suffix}" if suffix else root_name
        out.append(copy)
    return out


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", required=True, help="output directory for the golden JSON")
    args = parser.parse_args(argv)
    out_dir = Path(args.out).resolve()
    out_dir.mkdir(parents=True, exist_ok=True)
    return asyncio.run(_run(out_dir))


if __name__ == "__main__":
    raise SystemExit(main())
