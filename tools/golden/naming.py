#!/usr/bin/env python3.11
"""Golden generator for task card B1 (naming resolution).

Runs the **frozen** Python implementation of

  * ``backend/app/anime_naming.py``   (217 lines)
  * ``backend/app/title_match.py``    (622 lines)

over ``fixtures/golden/naming/inputs.json`` and writes a deterministic JSON
document per section plus a ``MANIFEST.json``.

Usage
-----
    MT_PARITY_PYTHON=../mediatree-python TZ=UTC python3.11 -I tools/golden/naming.py \
        --out fixtures/golden/naming/

``-I`` (isolated mode) implies ``-E -s`` and does **not** add the working
directory to ``sys.path``, so this script inserts ``<repo>/backend`` itself and
also pins ``PYTHONHASHSEED``-independent behaviour (no set/dict iteration order
leaks into the output: every collection that reaches the JSON is sorted or
comes from an ordered source).

Design rules (see ``docs/rust-refactor/08-verification.md`` §3):

* no network access;
* no dependence on the local timezone (``TZ=UTC`` is asserted);
* no dependence on file mtimes (``_count_video_files_in_dir`` is exercised
  against a temporary directory created with fixed names, and the result only
  records the *number* of files);
* output files are written with ``sort_keys=True``, UTF-8, ``\\n`` newlines,
  so two runs produce byte-identical files.

The script deliberately records the *whole* black-box surface of both modules,
including patterns that are used indirectly by the callers.
"""

from __future__ import annotations

import argparse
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

SCHEMA_VERSION = "mediatree.golden.naming/1"

# Source files whose sha256 goes into MANIFEST.json. Keeping this list explicit
# means a python-drift change to either module invalidates the golden files.
SOURCE_FILES = [
    "backend/app/anime_naming.py",
    "backend/app/title_match.py",
    "backend/app/scrapers/base.py",
    "backend/app/scraper_cache_policy.py",
]


# ── import the frozen implementation ────────────────────────────────────────


def _load_modules():
    if str(BACKEND_DIR) not in sys.path:
        sys.path.insert(0, str(BACKEND_DIR))
    if sys.version_info < (3, 10):  # ``str | None`` annotations need 3.10+
        raise SystemExit("python3.10+ required")
    import app.anime_naming as anime_naming
    import app.title_match as title_match

    return anime_naming, title_match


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


def _sorted_unique(values):
    """Deterministic set → list (Python set iteration order is hash-seeded)."""
    return sorted(set(values))


# ── section: filename parsing (anime_naming) ────────────────────────────────


def build_filename_section(an: dict, cases: list) -> dict:
    results = []
    for case in cases:
        name = case["name"]
        info = an["parse_anime_filename"](name)
        results.append(
            {
                "input": name,
                "origin": case.get("origin", ""),
                "note": case.get("note", ""),
                "clean_title": info.clean_title,
                "episode": info.episode,
                "episode_label": info.episode_label,
                "display_title": info.display_title,
                "is_episode": info.is_episode,
                "as_dict": info.as_dict(),
                # intermediate stages, so the Rust port can be debugged stage by
                # stage instead of only through the composed result
                "stages": {
                    "strip_known_extension": an["strip_known_extension"](name),
                    "strip_language_suffix": an["strip_language_suffix"](
                        an["strip_known_extension"](name)
                    ),
                    "strip_release_group": an["strip_release_group"](
                        an["strip_language_suffix"](an["strip_known_extension"](name))
                    ),
                    "clean_anime_title": an["clean_anime_title"](name),
                    "normalize_title_key": an["normalize_title_key"](name),
                    "extract_episode_number": an["extract_episode_number"](name),
                },
            }
        )
    return {"schema": SCHEMA_VERSION, "count": len(results), "results": results}


def build_token_section(an: dict, tokens: list, tags: list, years: list, langs: list) -> dict:
    return {
        "schema": SCHEMA_VERSION,
        "episode_tokens": [
            {"input": token, "parse_episode_token": an["_parse_episode_token"](token)}
            for token in tokens
        ],
        "technical_tags": [
            {
                "input": tag,
                "is_technical_tag": an["is_technical_tag"](tag),
                "compact_tag": an["_compact_tag"](tag),
            }
            for tag in tags
        ],
        "year_tokens": [
            {"input": token, "is_year_token": an["is_year_token"](token)} for token in years
        ],
        "language_tags": [
            {
                "input": tag,
                "is_language_tag": an["is_language_tag"](tag),
                "strip_language_suffix": an["strip_language_suffix"](tag),
            }
            for tag in langs
        ],
        "episode_label": [
            {"input": value, "label": an["episode_label"](value)}
            for value in [None, 0, 1, 9, 12, 99, 100, 999, 1000, 9999]
        ],
    }


# ── section: title_match ────────────────────────────────────────────────────


def build_title_match_section(tm: dict, pairs: list) -> dict:
    results = []
    for pair in pairs:
        scraped, folder, code = pair["scraped"], pair["folder"], pair["code"]
        results.append(
            {
                "scraped": scraped,
                "folder": folder,
                "code": code,
                "title_matches": tm["title_matches"](scraped, folder, code),
                "clean_scraped": tm["clean_folder_name"](scraped),
                "clean_folder": tm["clean_folder_name"](folder),
                "cjk_scraped": tm["extract_cjk"](scraped),
                "cjk_folder": tm["extract_cjk"](folder),
                "romaji_scraped": tm["extract_romaji"](scraped),
                "romaji_folder": tm["extract_romaji"](folder),
                "alpha_scraped": tm["extract_alpha"](scraped),
                "alpha_folder": tm["extract_alpha"](folder),
            }
        )
    return {"schema": SCHEMA_VERSION, "count": len(results), "results": results}


def build_tmdb_section(tm: dict, names: list) -> dict:
    results = []
    for name in names:
        token = tm["extract_tmdb_token_from_name"](name)
        results.append(
            {
                "input": name,
                "token": None
                if token is None
                else {
                    "id": token.id,
                    "media_type": token.media_type,
                    "raw": token.raw,
                    "source_name": token.source_name,
                    "confidence": token.confidence,
                },
                "extract_tmdb_ref": tm["extract_tmdb_ref"](name),
                "extract_tmdb_id": tm["extract_tmdb_id_from_name"](name),
                "extract_imdb_id": tm["extract_imdb_id_from_name"](name),
                "remove_tmdb_id_token": tm["remove_tmdb_id_token"](name),
            }
        )
    return {"schema": SCHEMA_VERSION, "count": len(results), "results": results}


def build_code_section(tm: dict, names: list) -> dict:
    results = []
    for name in names:
        results.append(
            {
                "input": name,
                "extract_code": tm["extract_code"](name),
                "extract_code_no_clean": tm["extract_code"](name, clean_jav_prefix=False),
                "extract_jav_code": tm["extract_jav_code"](name),
                "extract_code_raw": tm["_extract_code_raw"](name),
                "extract_explicit_jav_raw": tm["_extract_explicit_jav_code_raw"](name),
                "clean_jav_title": tm["clean_jav_title"](name),
            }
        )
    return {"schema": SCHEMA_VERSION, "count": len(results), "results": results}


def build_name_cleaning_section(tm: dict, names: list) -> dict:
    results = []
    for name in names:
        results.append(
            {
                "input": name,
                "clean_folder_name": tm["clean_folder_name"](name),
                "generate_folder_identifier": tm["generate_folder_identifier"](name),
                "remove_tmdb_id_token": tm["remove_tmdb_id_token"](name),
                "extract_cjk": tm["extract_cjk"](name),
                "extract_alpha": tm["extract_alpha"](name),
                "extract_romaji": tm["extract_romaji"](name),
            }
        )
    return {"schema": SCHEMA_VERSION, "count": len(results), "results": results}


def build_search_section(tm: dict, cases: list) -> dict:
    results = []
    for case in cases:
        raw = case["raw_title"]
        fallbacks = case.get("fallback_names") or []
        aliases = case.get("extra_aliases") or []
        results.append(
            {
                "raw_title": raw,
                "fallback_names": fallbacks,
                "extra_aliases": aliases,
                "_strip_search_noise": tm["_strip_search_noise"](raw),
                "generate_keyword_queries": tm["generate_keyword_queries"](raw),
                "is_useful_search_query": tm["_is_useful_search_query"](raw),
                "is_specific_search_query": tm["_is_specific_search_query"](raw),
                "build_search_queries": tm["build_search_queries"](raw, fallbacks, aliases),
                "clean_search_title": tm["clean_search_title"](raw, fallbacks),
            }
        )
    return {"schema": SCHEMA_VERSION, "count": len(results), "results": results}


def build_season_section(tm: dict, cases: list) -> dict:
    results = []
    for case in cases:
        folder_name = case["folder_name"]
        results.append(
            {
                "folder_name": folder_name,
                "folder_path": case.get("folder_path", ""),
                "data": case.get("data", {}),
                "existing_season": case.get("existing_season"),
                "is_season_folder": tm["is_season_folder"](folder_name),
                "infer_season_number": tm["infer_season_number"](
                    folder_name,
                    case.get("data", {}),
                    case.get("existing_season"),
                    case.get("folder_path", ""),
                ),
            }
        )
    return {"schema": SCHEMA_VERSION, "count": len(results), "results": results}


def build_predicates_section(tm: dict, local_data_cases: list) -> dict:
    results = []
    for case in local_data_cases:
        movie = case["movie"]
        results.append(
            {
                "movie": movie,
                "has_local_data": tm["has_local_data"](movie),
                "has_complete_scraped_data": tm["has_complete_scraped_data"](movie),
                "_meaningful_local_metadata": tm["_meaningful_local_metadata"](
                    movie.get("local_metadata")
                ),
            }
        )
    return {"schema": SCHEMA_VERSION, "count": len(results), "results": results}


def build_media_type_section(tm: dict, cases: list) -> dict:
    results = []
    for case in cases:
        movie = case["movie"]
        names = case.get("candidate_names") or []
        inferred, debug = tm["infer_tmdb_media_type"](movie, names)
        results.append(
            {
                "movie": movie,
                "candidate_names": names,
                "inferred": inferred,
                "debug": debug,
            }
        )
    return {"schema": SCHEMA_VERSION, "count": len(results), "results": results}


def build_hint_pattern_section(tm: dict, names: list) -> dict:
    """Direct evidence for the regex-port: search + sub() for the five patterns
    that carry lookaround, plus the hint patterns used by the callers.

    Every pattern is applied to a deterministic every-third-name subset of the
    corpus (``names[::3]``) instead of all 477 names: the full cross product
    would push this single fixture file past the 1 MB per-file cap in
    ``06-collaboration.md`` §3 rule 12. The same patterns are additionally
    exercised end-to-end by ``title_match.cleaning.json`` (all 477 names) and
    ``title_match.search.json``.
    """
    patterns = {
        "EPISODE_HINT_PATTERN": tm["EPISODE_HINT_PATTERN"],
        "SEASON_HINT_PATTERN": tm["SEASON_HINT_PATTERN"],
        "DISC_HINT_PATTERN": tm["DISC_HINT_PATTERN"],
        "YEAR_HINT_PATTERN": tm["YEAR_HINT_PATTERN"],
        "SEASON_PATTERN": tm["SEASON_PATTERN"],
        "STANDALONE_EPISODE_NUMBER_PATTERN": tm["STANDALONE_EPISODE_NUMBER_PATTERN"],
        "TMDB_MALFORMED_PATTERN": tm["TMDB_MALFORMED_PATTERN"],
        "TMDB_TYPED_PATTERN": tm["TMDB_TYPED_PATTERN"],
        "TMDB_ID_PATTERN": tm["TMDB_ID_PATTERN"],
        "TMDB_BRACKET_PATTERN": tm["TMDB_BRACKET_PATTERN"],
        "IMDB_ID_PATTERN": tm["IMDB_ID_PATTERN"],
        "JAV_EXPLICIT_CODE_PATTERN": tm["JAV_EXPLICIT_CODE_PATTERN"],
        "JAV_EXPLICIT_COMPACT_CODE_PATTERN": tm["JAV_EXPLICIT_COMPACT_CODE_PATTERN"],
        "CODE_PATTERN": tm["CODE_PATTERN"],
        "CODE_PATTERN_UNDERSCORE": tm["CODE_PATTERN_UNDERSCORE"],
        "LANGUAGE_COMBO_PATTERN": tm["LANGUAGE_COMBO_PATTERN"],
        "GENERIC_SEARCH_QUERY_PATTERN": tm["GENERIC_SEARCH_QUERY_PATTERN"],
        "LEADING_BRACKET_GROUP_PATTERN": tm["LEADING_BRACKET_GROUP_PATTERN"],
        "TRAILING_RELEASE_GROUP_PATTERN": tm["TRAILING_RELEASE_GROUP_PATTERN"],
        "MEDIA_NOISE_PATTERN": tm["MEDIA_NOISE_PATTERN"],
    }
    results = []
    for name in names[::3]:
        entry = {"input": name}
        for label, pattern in patterns.items():
            match = pattern.search(name)
            entry[label] = {
                "search": None if match is None else {"span": list(match.span()), "text": match.group(0)},
                "sub_space": pattern.sub(" ", name),
            }
        results.append(entry)
    return {"schema": SCHEMA_VERSION, "count": len(results), "results": results}


def build_pattern_inventory_section(tm: dict, an: dict) -> dict:
    """The regex inventory that the Rust port has to reproduce.

    ``pattern`` is the *raw* Python pattern text. Patterns carrying lookaround
    are flagged so that the port cannot silently drop the constraint.
    """
    import re as _re

    patterns = {
        # anime_naming.py
        "anime_naming._LANGUAGE_SUFFIX_RE": an["_LANGUAGE_SUFFIX_RE"],
        "anime_naming._LEADING_GROUP_RE": an["_LEADING_GROUP_RE"],
        "anime_naming._BRACKET_RE": an["_BRACKET_RE"],
        "anime_naming._SXXEXX_RE": an["_SXXEXX_RE"],
        "anime_naming._ONE_X_RE": an["_ONE_X_RE"],
        "anime_naming._EP_RE": an["_EP_RE"],
        "anime_naming._E_RE": an["_E_RE"],
        "anime_naming._E_DOUBLE_RE": an["_E_DOUBLE_RE"],
        "anime_naming._CN_EP_RE": an["_CN_EP_RE"],
        "anime_naming._HASH_EP_RE": an["_HASH_EP_RE"],
        "anime_naming._VOL_RE": an["_VOL_RE"],
        # title_match.py
        "title_match.CODE_PATTERN": tm["CODE_PATTERN"],
        "title_match.CODE_PATTERN_UNDERSCORE": tm["CODE_PATTERN_UNDERSCORE"],
        "title_match.JAV_EXPLICIT_CODE_PATTERN": tm["JAV_EXPLICIT_CODE_PATTERN"],
        "title_match.JAV_EXPLICIT_COMPACT_CODE_PATTERN": tm["JAV_EXPLICIT_COMPACT_CODE_PATTERN"],
        "title_match.TMDB_TYPED_PATTERN": tm["TMDB_TYPED_PATTERN"],
        "title_match.TMDB_ID_PATTERN": tm["TMDB_ID_PATTERN"],
        "title_match.TMDB_BRACKET_PATTERN": tm["TMDB_BRACKET_PATTERN"],
        "title_match.TMDB_MALFORMED_PATTERN": tm["TMDB_MALFORMED_PATTERN"],
        "title_match.IMDB_ID_PATTERN": tm["IMDB_ID_PATTERN"],
        "title_match.EPISODE_HINT_PATTERN": tm["EPISODE_HINT_PATTERN"],
        "title_match.SEASON_HINT_PATTERN": tm["SEASON_HINT_PATTERN"],
        "title_match.DISC_HINT_PATTERN": tm["DISC_HINT_PATTERN"],
        "title_match.YEAR_HINT_PATTERN": tm["YEAR_HINT_PATTERN"],
        "title_match.SEASON_PATTERN": tm["SEASON_PATTERN"],
        "title_match.LEADING_BRACKET_GROUP_PATTERN": tm["LEADING_BRACKET_GROUP_PATTERN"],
        "title_match.MEDIA_NOISE_PATTERN": tm["MEDIA_NOISE_PATTERN"],
        "title_match.LANGUAGE_COMBO_PATTERN": tm["LANGUAGE_COMBO_PATTERN"],
        "title_match.STANDALONE_EPISODE_NUMBER_PATTERN": tm["STANDALONE_EPISODE_NUMBER_PATTERN"],
        "title_match.GENERIC_SEARCH_QUERY_PATTERN": tm["GENERIC_SEARCH_QUERY_PATTERN"],
        "title_match.TRAILING_RELEASE_GROUP_PATTERN": tm["TRAILING_RELEASE_GROUP_PATTERN"],
    }
    inventory = []
    for label, pattern in patterns.items():
        raw = pattern.pattern
        inventory.append(
            {
                "name": label,
                "pattern": raw,
                "flags": {
                    "ignorecase": bool(pattern.flags & _re.IGNORECASE),
                    "multiline": bool(pattern.flags & _re.MULTILINE),
                    "dotall": bool(pattern.flags & _re.DOTALL),
                    "verbose": bool(pattern.flags & _re.VERBOSE),
                    "ascii": bool(pattern.flags & _re.ASCII),
                },
                "has_lookaround": bool(_re.search(r"\(\?[=!<]", raw)),
            }
        )
    return {
        "schema": SCHEMA_VERSION,
        "count": len(inventory),
        "lookaround_count": sum(1 for item in inventory if item["has_lookaround"]),
        "patterns": inventory,
    }


# ── section: constant tables ────────────────────────────────────────────────


def build_constants_section(an: dict, tm: dict) -> dict:
    return {
        "schema": SCHEMA_VERSION,
        "anime_naming.LANGUAGE_TAGS": _sorted_unique(an["LANGUAGE_TAGS"]),
        "anime_naming._TECH_EXACT": _sorted_unique(an["_TECH_EXACT"]),
        "title_match.RELEASE_GROUP_TOKENS": _sorted_unique(tm["RELEASE_GROUP_TOKENS"]),
        "title_match.SKIP_DIRS": _sorted_unique(tm["SKIP_DIRS"]),
        "title_match.VIDEO_EXTS": _sorted_unique(tm["VIDEO_EXTS"]),
    }


# ── section: media-root directory probe ─────────────────────────────────────


def build_dir_probe_section(tm: dict) -> dict:
    """``_count_video_files_in_dir`` reads the *parent* directory of a file
    path. Fixtures are created with fixed names in a throw-away temp dir so the
    only variable part of the result (the path) never reaches the output."""
    cases = [
        {"files": ["main.mkv"], "probe": "main.mkv"},
        {"files": ["E01.mkv", "E02.mkv"], "probe": "E01.mkv"},
        {"files": ["Show.S01E01.mkv", "Show.S01E02.mkv"], "probe": "Show.S01E01.mkv"},
        {"files": ["movie.mp4"], "probe": "movie.mp4"},
        {"files": ["a.txt", "b.mkv"], "probe": "b.mkv"},
        {"files": ["a.MKV", "b.MP4"], "probe": "a.MKV"},
        {"files": ["ep.mkv", "ep.ass"], "probe": "ep.mkv"},
        {"files": [], "probe": "missing.mkv"},
    ]
    results = []
    for case in cases:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for file_name in case["files"]:
                (root / file_name).write_bytes(b"")
            count, has_episode = tm["_count_video_files_in_dir"](str(root / case["probe"]))
            results.append(
                {
                    "files": case["files"],
                    "probe": case["probe"],
                    "file_count": count,
                    "has_episode_pattern": has_episode,
                }
            )
    return {"schema": SCHEMA_VERSION, "count": len(results), "results": results}


# ── main ────────────────────────────────────────────────────────────────────


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", required=True, help="output directory")
    parser.add_argument(
        "--inputs",
        default=str(REPO_ROOT / "fixtures/golden/naming/inputs.json"),
        help="input corpus (default: fixtures/golden/naming/inputs.json)",
    )
    args = parser.parse_args(argv)

    if os.environ.get("TZ") != "UTC":
        raise SystemExit("TZ must be UTC; run with `TZ=UTC python3.11 -I`")

    anime_naming, title_match = _load_modules()
    an = {
        "parse_anime_filename": anime_naming.parse_anime_filename,
        "clean_anime_title": anime_naming.clean_anime_title,
        "extract_episode_number": anime_naming.extract_episode_number,
        "episode_label": anime_naming.episode_label,
        "normalize_title_key": anime_naming.normalize_title_key,
        "strip_known_extension": anime_naming.strip_known_extension,
        "strip_language_suffix": anime_naming.strip_language_suffix,
        "strip_release_group": anime_naming.strip_release_group,
        "is_language_tag": anime_naming.is_language_tag,
        "is_year_token": anime_naming.is_year_token,
        "is_technical_tag": anime_naming.is_technical_tag,
        "_parse_episode_token": anime_naming._parse_episode_token,
        "_compact_tag": anime_naming._compact_tag,
        "LANGUAGE_TAGS": anime_naming.LANGUAGE_TAGS,
        "_TECH_EXACT": anime_naming._TECH_EXACT,
        "_LANGUAGE_SUFFIX_RE": anime_naming._LANGUAGE_SUFFIX_RE,
        "_LEADING_GROUP_RE": anime_naming._LEADING_GROUP_RE,
        "_BRACKET_RE": anime_naming._BRACKET_RE,
        "_SXXEXX_RE": anime_naming._SXXEXX_RE,
        "_ONE_X_RE": anime_naming._ONE_X_RE,
        "_EP_RE": anime_naming._EP_RE,
        "_E_RE": anime_naming._E_RE,
        "_E_DOUBLE_RE": anime_naming._E_DOUBLE_RE,
        "_CN_EP_RE": anime_naming._CN_EP_RE,
        "_HASH_EP_RE": anime_naming._HASH_EP_RE,
        "_VOL_RE": anime_naming._VOL_RE,
    }
    tm = {name: getattr(title_match, name) for name in dir(title_match)}
    tm = {key: value for key, value in tm.items() if not key.startswith("__")}

    inputs_path = Path(args.inputs)
    inputs_bytes = inputs_path.read_bytes()
    inputs = json.loads(inputs_bytes.decode("utf-8"))

    filename_cases = inputs["filename_cases"]
    filename_names = [case["name"] for case in filename_cases]

    sections = {
        "anime_naming.parse.json": build_filename_section(an, filename_cases),
        "anime_naming.tokens.json": build_token_section(
            an,
            inputs["episode_token_cases"],
            inputs["technical_tag_cases"],
            inputs["year_token_cases"],
            inputs["language_tag_cases"],
        ),
        "anime_naming.patterns.json": build_pattern_inventory_section(tm, an),
        "title_match.matching.json": build_title_match_section(tm, inputs["title_match_pairs"]),
        "title_match.tmdb.json": build_tmdb_section(tm, filename_names),
        "title_match.code.json": build_code_section(tm, filename_names),
        "title_match.cleaning.json": build_name_cleaning_section(tm, filename_names),
        "title_match.search.json": build_search_section(tm, inputs["search_query_cases"]),
        "title_match.season.json": build_season_section(tm, inputs["season_cases"]),
        "title_match.predicates.json": build_predicates_section(tm, inputs["local_data_cases"]),
        "title_match.media_type.json": build_media_type_section(tm, inputs["media_type_cases"]),
        "title_match.hint_patterns.json": build_hint_pattern_section(tm, filename_names),
        "naming.constants.json": build_constants_section(an, tm),
        "title_match.dir_probe.json": build_dir_probe_section(tm),
    }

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

    try:
        python_version = subprocess.run(
            [sys.executable, "--version"], capture_output=True, text=True, check=False
        ).stdout.strip()
    except OSError:  # pragma: no cover - defensive
        python_version = f"{sys.version_info.major}.{sys.version_info.minor}"

    manifest = {
        "schema": SCHEMA_VERSION,
        "topic": "naming",
        "task_card": "B1",
        "baseline_commit": BASELINE_COMMIT,
        "generator": "tools/golden/naming.py",
        "python_version": python_version,
        "python_isolated": bool(sys.flags.isolated),
        "tz": os.environ.get("TZ"),
        "inputs": {
            "path": str(inputs_path.relative_to(REPO_ROOT)),
            "sha256": _sha256_bytes(inputs_bytes),
            "filename_cases": len(filename_cases),
            "title_match_pairs": len(inputs["title_match_pairs"]),
            "search_query_cases": len(inputs["search_query_cases"]),
            "season_cases": len(inputs["season_cases"]),
            "media_type_cases": len(inputs["media_type_cases"]),
            "local_data_cases": len(inputs["local_data_cases"]),
        },
        "source_sha256": source_hashes,
        "outputs": outputs,
    }
    _write_json(out_dir / "MANIFEST.json", manifest)

    # machine-readable line so the CI/STATUS paste is easy to copy verbatim
    combined = "".join(f"{name} {digest}\n" for name, digest in sorted(outputs.items()))
    combined += f"MANIFEST.json {_sha256_file(out_dir / 'MANIFEST.json')}\n"
    print(f"outputs: {len(outputs)} files in {out_dir}")
    print(f"aggregate-sha256 {_sha256_bytes(combined.encode('utf-8'))}")
    for name, digest in sorted(outputs.items()):
        print(f"  {digest}  {name}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
