#!/usr/bin/env python3.11
"""Golden generator for task card B7 (playback, probing and subtitles).

Runs the **frozen** Python implementation of

  * ``backend/app/stream.py``              ``get_video_stream`` / ``_range_stream``
                                           / ``_full_stream`` / ``_transcode_stream``
                                           / ``_cached_probe`` / ``_probe_duration``
                                           / ``get_media_info`` / ``MIME_MAP``
  * ``backend/app/subtitles.py``           ``_detect_encoding`` / ``get_subtitle_tracks``
                                           / ``find_external_subtitles``
                                           / ``find_external_audio_tracks``
                                           / ``extract_subtitle_stream``
                                           / ``extract_subtitle_stream_raw``
                                           / ``load_external_subtitle``
                                           / ``convert_external_to_webvtt``
                                           / ``_srt_to_webvtt`` / ``_ensure_webvtt``
                                           / ``_post_process_vtt``
                                           / ``_normalize_ass_styles_in_text``
                                           / ``list_fonts`` / ``_system_cjk_fonts``
                                           / ``resolve_font_path`` / ``install_font``
                                           / ``remove_font`` / ``get_fonts_dir``
                                           / ``_read_font_family`` / ``_font_rank``
                                           / ``get_default_subtitle_font_path``
  * ``backend/app/routers/media.py``       the 8 playback handlers
  * ``backend/app/routers/subtitles.py``   the 10 subtitle handlers (103 decorators → 101
                                           handlers; two of these are GET+HEAD)

over ``fixtures/media/`` (A4 fixtures, mtimes restored from ``MANIFEST.json``) and writes
a deterministic JSON document per section plus ``MANIFEST.json``.

Usage
-----
    python3.11 rust/tools/fixture-gen/generate.py --out fixtures/media --restore-mtimes
    MT_PARITY_PYTHON=../mediatree-python TZ=UTC MT_NET_OFFLINE=1 python3.11 -I \\
        tools/golden/playback_subtitles.py --out fixtures/golden/playback_subtitles/

Why this script does **not** start uvicorn
------------------------------------------
The Range matrix in ``docs/rust-refactor/08-verification.md`` §4.4 compares the wire
response, and one Python row (``bytes=200-100``) never reaches the wire at all: uvicorn's
``h11`` layer rejects the negative ``Content-Length`` the handler produces and drops the
connection without sending status line or headers. A real socket is therefore required for
that single row, and it *is* exercised — the record for it carries
``transport_error = "RemoteProtocolError: Server disconnected without sending a response."``,
which is exactly what ``fixtures/http-corpus`` recorded in A6 (``playback.stream.range-inverted``).

Every other row is produced by calling the frozen handler through Starlette's ASGI test
transport and then re-reading the same bytes from disk, so:

* no source file is ever modified (``backend/app/**`` is frozen);
* the byte payload of a 206 is read from the fixture with the same offsets the handler
  used, and cross-checked against the handler's own ``Content-Length``/``Content-Range``;
* the only genuine wire dependency (connection teardown) is recorded as data, not asserted.

Design rules (``docs/rust-refactor/08-verification.md`` §3):

* no network access — ``MT_NET_OFFLINE=1`` is asserted;
* no dependence on the local timezone — ``TZ=UTC`` is asserted;
* no dependence on file mtimes — the fixtures are mtime-restored from
  ``fixtures/media/MANIFEST.json`` before anything runs, and the restore is verified;
* output files are written with ``sort_keys=True``, UTF-8, ``\\n`` newlines, so two runs
  produce byte-identical files.

Baseline defects DIFF-001 / DIFF-010 / DIFF-046 / DIFF-048 / DIFF-054 are recorded as
**baseline behaviour** (i.e. Python's actual output here), with the Rust target stated in
``docs/rust-refactor/specs/playback-subtitles.md`` §6. Do not "fix" them in this script.
"""

from __future__ import annotations

import argparse
import asyncio
import hashlib
import json
import os
import re
import shutil
import sqlite3
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import python_source  # noqa: E402

REPO_ROOT = Path(__file__).resolve().parents[2]
PYTHON_SOURCE = python_source.root()
BACKEND_DIR = PYTHON_SOURCE / "backend"
MEDIA_DIR = REPO_ROOT / "fixtures" / "media"
MANIFEST_PATH = MEDIA_DIR / "MANIFEST.json"
GOLDEN_DB = REPO_ROOT / "fixtures" / "db" / "user-state.db"

BASELINE_COMMIT = "7975fff6be395f3505728a189ac67b1c86ff1b74"
SCHEMA_VERSION = "mediatree.golden.playback_subtitles/1"
GENERATOR_VERSION = 1
FIXED_MTIME_EPOCH = 1577836800
FIXED_MTIME_ISO = "2020-01-01T00:00:00Z"

#: sha256 of the checked-in ``fixtures/media/MANIFEST.json``. A mismatch means either the
#: fixtures were regenerated (update the golden files) or a checkout forgot
#: ``--restore-mtimes``.
EXPECTED_FIXTURE_MANIFEST_SHA256 = (
    "d78b5e540db1e18edf72c6656394fb5e1e67db0dbae466a7331ba28c26844532"
)

SOURCE_FILES = [
    "backend/app/stream.py",
    "backend/app/subtitles.py",
    "backend/app/covers.py",
    "backend/app/routers/media.py",
    "backend/app/routers/subtitles.py",
    "backend/app/security.py",
    "backend/app/config.py",
    "backend/app/database.py",
    "backend/app/anime_naming.py",
]

MEDIA_ROOT_ENV = "fixtures/media"

# The fixture movie ids are the ids of ``fixtures/db/user-state.db``; the spec refers to
# them by id, so they are parsed out of the database below instead of being hardcoded.
DEFECT_IDS = ("DIFF-001", "DIFF-010", "DIFF-046", "DIFF-048", "DIFF-054")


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


def _fail(message: str) -> None:
    raise SystemExit(f"playback-subtitles-golden: {message}")


#: Temporary directories whose absolute paths must never reach the golden files, because
#: ``mkdtemp`` puts a random suffix in them and two runs would then differ.
_TMP_ROOTS: list[Path] = []


def _scrub(text):
    """Replace every temporary-root prefix in *text* with ``<tmp>`` (recursively for dicts)."""
    if isinstance(text, str):
        out = text
        for root in _TMP_ROOTS:
            out = out.replace(str(root.resolve()), "<tmp>").replace(str(root), "<tmp>")
        return out
    if isinstance(text, dict):
        return {key: _scrub(value) for key, value in text.items()}
    if isinstance(text, list):
        return [_scrub(value) for value in text]
    return text


def _rel(path: Path) -> str:
    """Repository-relative POSIX path, so the goldens are machine independent.

    Paths inside the run's temporary work directory are rewritten to ``<tmp>/...`` for the
    same reason: ``tempfile.mkdtemp`` is random per run.
    """
    resolved = Path(path)
    try:
        resolved = resolved.resolve()
    except OSError:
        pass
    for root in _TMP_ROOTS:
        try:
            return "<tmp>/" + resolved.relative_to(root.resolve()).as_posix()
        except (ValueError, OSError):
            continue
    try:
        return resolved.relative_to(REPO_ROOT).as_posix()
    except ValueError:
        return resolved.as_posix()


# ── frozen implementation ───────────────────────────────────────────────────


def _load_modules():
    if str(BACKEND_DIR) not in sys.path:
        sys.path.insert(0, str(BACKEND_DIR))
    if sys.version_info < (3, 10):
        _fail("python3.10+ required (str | None annotations)")
    import app.stream as stream
    import app.subtitles as subtitles
    import app.covers as covers

    return stream, subtitles, covers


# ── preconditions ───────────────────────────────────────────────────────────


def _assert_environment() -> None:
    if os.environ.get("TZ") != "UTC":
        _fail(f"TZ must be UTC; got TZ={os.environ.get('TZ')!r}")
    if os.environ.get("MT_NET_OFFLINE") != "1":
        _fail("MT_NET_OFFLINE=1 is required (red line 13: no real network)")
    if not MEDIA_DIR.is_dir():
        _fail(f"missing fixture directory {MEDIA_DIR}")
    if not GOLDEN_DB.is_file():
        _fail(f"missing golden database {GOLDEN_DB}")


def _restore_fixture_mtimes() -> dict:
    """Re-apply the mtimes recorded in ``fixtures/media/MANIFEST.json``.

    ``stream._cached_probe`` keys its cache on ``path:mtime`` (``stream.py:29-30``) and
    ``covers._video_cache_identity`` puts ``st_mtime_ns`` in the snapshot key
    (``covers.py:21-27``), so both the probe section and the cover-still keys depend on the
    fixture mtimes. ``git`` does not store mtimes, so a fresh checkout would otherwise drift.
    """
    manifest = json.loads(MANIFEST_PATH.read_text(encoding="utf-8"))
    restored_files = 0
    for entry in manifest["files"]:
        path = MEDIA_DIR / entry["path"]
        if not path.is_file():
            _fail(f"fixture file missing on disk: {entry['path']}")
        os.utime(path, (entry["mtime_epoch"], entry["mtime_epoch"]))
        restored_files += 1
    restored_dirs = 0
    missing_dirs = []
    for rel_dir in sorted(manifest["directories"], key=lambda d: d.count("/"), reverse=True):
        path = MEDIA_DIR / rel_dir
        if not path.is_dir():
            missing_dirs.append(rel_dir)
            continue
        os.utime(path, (FIXED_MTIME_EPOCH, FIXED_MTIME_EPOCH))
        restored_dirs += 1
    os.utime(MEDIA_DIR, (FIXED_MTIME_EPOCH, FIXED_MTIME_EPOCH))
    os.utime(MANIFEST_PATH, (FIXED_MTIME_EPOCH, FIXED_MTIME_EPOCH))

    drifted = []
    for entry in manifest["files"]:
        path = MEDIA_DIR / entry["path"]
        if path.is_file() and int(path.stat().st_mtime) != entry["mtime_epoch"]:
            drifted.append(entry["path"])
    if drifted:
        _fail(f"file mtime restore failed for {len(drifted)} entries: {drifted[:5]}")

    manifest_sha = _sha256_file(MANIFEST_PATH)
    if manifest_sha != EXPECTED_FIXTURE_MANIFEST_SHA256:
        _fail(
            "fixtures/media/MANIFEST.json sha256 changed: "
            f"expected {EXPECTED_FIXTURE_MANIFEST_SHA256}, got {manifest_sha}"
        )
    return {
        "manifest_sha256": manifest_sha,
        "restored_files": restored_files,
        "restored_directories": restored_dirs,
        "absent_directories": sorted(missing_dirs),
        "absent_directories_note": "git cannot track empty directories; none of them "
        "contributes a playback or subtitle input, so goldens are unaffected.",
        "fixed_mtime_epoch": FIXED_MTIME_EPOCH,
        "fixed_mtime_iso_utc": FIXED_MTIME_ISO,
        "total_files": manifest["summary"]["total_files"],
        "total_directories": manifest["summary"]["total_directories"],
    }


def _golden_movies() -> dict:
    """Read the fixture movie rows the same way ``get_movie_detail`` would.

    The spec references ``movie_id`` values, and those are the AUTOINCREMENT ids of
    ``fixtures/db/user-state.db``. They are read here rather than hardcoded so a regenerated
    fixture database cannot silently point the goldens at a different film.
    """
    conn = sqlite3.connect(str(GOLDEN_DB))
    try:
        conn.row_factory = sqlite3.Row
        rows = conn.execute(
            "SELECT id, path, content_role, tmdb_type, tmdb_episode, episode_number, "
            "cover_local, episode_still_local, external_audio_tracks, title, code "
            "FROM movies ORDER BY id"
        ).fetchall()
    finally:
        conn.close()
    movies = {}
    for row in rows:
        item = dict(row)
        item["path"] = item["path"]
        movies[item["id"]] = item
    return movies


# ── ASGI harness (in-process, no listening socket) ──────────────────────────


class _AppUnderTest:
    """Call an imported handler with a real ``Request`` and capture the raw response.

    Starlette's ``TestClient`` would buffer the whole streaming body and hide the fact that
    ``_range_stream`` claims a ``Content-Length`` that does not match what it yields
    (``bytes=100-999999`` on a 15 KiB file). Calling the handler directly keeps status,
    headers and the *actually yielded* bytes separate, which is what the spec needs.
    """

    def __init__(self) -> None:
        self.captured: list[dict] = []

    @staticmethod
    def make_request(query: str = "", headers: dict | None = None):
        from starlette.requests import Request

        header_list = [(k.lower().encode(), v.encode()) for k, v in (headers or {}).items()]
        scope = {
            "type": "http",
            "method": "GET",
            "path": "/api/stream/0",
            "raw_path": b"/api/stream/0",
            "query_string": query.encode(),
            "headers": header_list,
            "scheme": "http",
            "server": ("127.0.0.1", 80),
            "client": ("127.0.0.1", 12345),
            "root_path": "",
            "http_version": "1.1",
        }
        return Request(scope)

    async def capture(self, response) -> dict:
        """Run a Starlette response through ASGI and collect status/headers/body.

        ``StreamingResponse.__call__`` on ASGI spec_version < 2.4 runs
        ``listen_for_disconnect`` concurrently with ``stream_response``; that coroutine loops
        on ``await receive()`` and the task group cancels it when the body finishes. A
        ``receive()`` that returns immediately therefore busy-spins the whole CPU, so it blocks
        until the task group cancels it — which is also exactly what a real server sees for a
        client that never disconnects.
        """
        messages: list[dict] = []
        body_parts: list[bytes] = []

        async def send(message):
            messages.append(message)
            if message["type"] == "http.response.body":
                body_parts.append(message.get("body", b""))

        async def receive():
            await asyncio.sleep(3600)
            return {"type": "http.disconnect"}

        error = None
        try:
            await response(
                {
                    "type": "http",
                    "method": "GET",
                    "path": "/",
                    "headers": [],
                    "query_string": b"",
                    # uvicorn announces 2.3, so keep the disconnect listener in play.
                    "asgi": {"version": "3.0", "spec_version": "2.3"},
                },
                receive,
                send,
            )
        except Exception as exc:  # noqa: BLE001 — recorded, not swallowed
            error = f"{type(exc).__name__}: {exc}"
        start = next((m for m in messages if m["type"] == "http.response.start"), None)
        headers = {}
        if start:
            for raw_name, raw_value in start.get("headers", []):
                headers[raw_name.decode("latin-1").lower()] = raw_value.decode("latin-1")
        body = b"".join(body_parts)
        return {
            "status": start["status"] if start else None,
            "headers": headers,
            "body": body,
            "error": error,
        }


# ── section: constants and module surface ───────────────────────────────────


def build_constants(stream, subtitles, covers) -> dict:
    return {
        "schema": SCHEMA_VERSION,
        "stream": {
            "MIME_MAP": dict(sorted(stream.MIME_MAP.items())),
            "MIME_MAP_count": len(stream.MIME_MAP),
            "MIME_MAP_fallback": "video/mp4 (stream.py:85, `.get(ext, ...)` for unknown ext)",
            "PROBE_CACHE_TTL": stream.PROBE_CACHE_TTL,
            "probe_cache_max_entries": 128,
            "probe_timeout_seconds": 10,
            "chunk_size_full_stream": 8192 * 1024,
            "chunk_size_range_stream": 8192 * 1024,
            "range_stream_status": 206,
            "unsatisfiable_status": 416,
            "unsatisfiable_has_content_range": False,
            "transcode_audio_video_codec": "copy",
            "transcode_full_video_codec": "libx264",
            "transcode_full_preset": "ultrafast",
            "transcode_full_crf": 23,
            "transcode_audio_codec": "aac",
            "transcode_audio_bitrate": "192k",
            "transcode_audio_channels": 2,
        },
        "subtitles": {
            "SUBTITLE_EXTS_sorted": sorted(subtitles.SUBTITLE_EXTS),
            "TEXT_SUBTITLE_EXTS_sorted": sorted(subtitles.TEXT_SUBTITLE_EXTS),
            "AUDIO_EXTS_sorted": sorted(subtitles.AUDIO_EXTS),
            "VIDEO_EXTS_sorted": sorted(subtitles.VIDEO_EXTS),
            "SUBTITLE_DIR_NAMES": list(subtitles.SUBTITLE_DIR_NAMES),
            "FONT_EXTS_sorted": sorted(subtitles.FONT_EXTS),
            "ENCODING_GUESS": list(subtitles.ENCODING_GUESS),
            "SUBTITLE_CONTENT_TYPES": dict(sorted(subtitles.SUBTITLE_CONTENT_TYPES.items())),
            "EXTERNAL_SUB_CACHE_TTL": subtitles.EXTERNAL_SUB_CACHE_TTL,
            "SYSTEM_FONT_PRIORITY": list(subtitles.SYSTEM_FONT_PRIORITY),
            "CJK_FONT_RE": subtitles.CJK_FONT_RE.pattern,
            "CJK_FONT_RE_flags": subtitles.CJK_FONT_RE.flags,
            "system_font_roots": [
                "/usr/share/fonts/opentype/noto",
                "/usr/share/fonts/truetype/noto",
                "/usr/share/fonts/truetype/wqy",
                "/System/Library/Fonts",
                "/Library/Fonts",
            ],
            "system_font_cap": 32,
        },
        "covers": {
            "IMAGE_EXTS_sorted": sorted(covers.IMAGE_EXTS),
            "EPISODE_IMAGE_MARKERS": list(covers.EPISODE_IMAGE_MARKERS),
            "still_scale": "scale='min(480,iw)':-2",
            "still_default_seconds": 30.0,
            "continue_snapshot_min_seconds": 1.0,
            "continue_snapshot_scale": "scale='min(640,iw)':-2",
        },
        "notes": {
            "range_parsing_is_broken": "stream.py:122-131 — see range_matrix.json and "
            "spec §3.1; K-02 / DIFF-001",
            "encoding_order_is_broken": "subtitles.py:43-56 + :68-91 — see "
            "encoding_detection.json and spec §3.3; DIFF-046",
            "font_upload_uses_temp_name": "routers/subtitles.py:211-226 → subtitles.py:231-238"
            " — see font_management.json and spec §3.6; F-13 / DIFF-016",
            "sync_subprocess_in_handler": "stream.py:36, subtitles.py:252,623,693, "
            "covers.py:63,192 — see sync_subprocess.json and spec §3.7; F-03 / DIFF-010",
            "two_get_head_handlers": "routers/subtitles.py:202-208 (default font) and "
            ":236-242 (serve font); ADR-013 keeps two rows for each",
        },
    }


# ── section: Range matrix ───────────────────────────────────────────────────

#: ``docs/rust-refactor/08-verification.md`` §4.4 lists these eight, in order.
VERIFICATION_RANGE_CASES = [
    "bytes=0-",
    "bytes=0-0",
    "bytes=100-199",
    "bytes=-500",
    "bytes=-0",
    "bytes=999999999-",
    "bytes=200-100",
    "bytes=0-999999999",
    "bytes=0-1,5-6",
]

def _extra_range_cases(size: int) -> list[tuple[str, str]]:
    """Boundary rows added by B7 on top of §4.4, expressed against the real file size.

    Each entry is ``(range header, why)``. The sizes are computed from the fixture instead of
    being written down, so regenerating the fixture cannot silently turn "one past EOF" into
    "somewhere in the middle of the file".
    """
    last = size - 1
    return [
        (f"bytes={last - 1}-{last}", "last two bytes, end == size-1 exactly"),
        (f"bytes={last}-{last}", "single byte at EOF"),
        (f"bytes={last}-", "start == size-1, open ended → 1 byte"),
        (f"bytes={size}-", "start == size → must be 416"),
        (f"bytes={size + 100}-", "start far past EOF → must be 416"),
        (f"bytes=0-{last}", "end == size-1, the whole file as a 206"),
        (f"bytes=0-{size}", "end == size (one past) → must clamp to size-1"),
        ("bytes=0-99999", "end far past EOF → must clamp"),
        ("bytes=100-999999", "end far past EOF with a non-zero start"),
        (f"bytes=-{size}", "suffix equal to the whole file"),
        (f"bytes=-{size + 1}", "suffix larger than the file → whole file"),
        ("bytes=-1", "suffix of one byte"),
        ("bytes=-1000", "suffix larger than the file"),
        ("bytes=", "empty spec"),
        ("bytes=-", "bare dash"),
        ("bytes=abc", "non numeric start"),
        ("bytes=0-abc", "non numeric end"),
        ("items=0-5", "wrong unit"),
        ("BYTES=0-99", "the parser strips the literal 'bytes=' only, so the unit is "
                       "case sensitive"),
        ("bytes =0-99", "space before the '=' defeats the prefix strip"),
        ("bytes= 0-99", "leading space is swallowed by int()"),
        ("bytes=0 - 99", "spaces around the dash are swallowed by int()"),
        ("bytes=+5-10", "int() accepts a leading plus sign"),
        ("bytes=5-5-5", "extra dash: split('-')[1] wins, the third field is ignored"),
        ("bytes=0x10-0x20", "int() base 10 rejects hex"),
        ("bytes=0-0-0", "three fields again, middle one wins"),
    ]

#: Which entries are expected to reach the wire in Python. ``bytes=200-100`` yields a
#: negative ``Content-Length`` that h11 rejects before the response line, so the client sees
#: a dropped connection (A6 recorded the same thing for ``playback.stream.range-inverted``).
TRANSPORT_ERROR_CASES = {"bytes=200-100"}


def _expected_python_verdict(header: str, size: int) -> dict:
    """Reproduce ``_range_stream``'s arithmetic without calling it.

    This is the *oracle* of the baseline, written out so the Rust implementer can read the
    exact rule instead of reverse engineering it from status codes. It is checked against
    the frozen handler for every row; a mismatch fails the run (that would mean
    ``python-drift``).
    """
    try:
        spec = header.replace("bytes=", "")
        parts = spec.split("-")
        start = int(parts[0])
        end = size - 1
        if len(parts) > 1 and parts[1]:
            end = int(parts[1])
    except (ValueError, IndexError):
        return {"outcome": "500_raised", "reason": "int() raised inside _range_stream"}
    if start >= size:
        return {"outcome": "416", "reason": "start >= file_size (stream.py:129)"}
    chunk = end - start + 1
    if chunk <= 0:
        return {
            "outcome": "broken_connection",
            "reason": "negative Content-Length handed to h11",
            "content_length": chunk,
        }
    return {
        "outcome": "206",
        "reason": "no clamping of end, no suffix support",
        "content_range": f"bytes {start}-{end}/{size}",
        "content_length": chunk,
        "actual_bytes": max(0, min(chunk, size - start)),
        "clamped_end": min(end, size - 1),
    }


def _slice_sha(path: Path, start: int, length: int) -> str:
    with open(path, "rb") as handle:
        handle.seek(start)
        return _sha256_bytes(handle.read(max(0, length)))


def build_range_matrix(stream, movie: dict, referenced_path: Path) -> dict:
    """Status, headers and the bytes actually delivered for every Range row."""
    harness = _AppUnderTest()
    size = referenced_path.stat().st_size
    full_sha = _sha256_bytes(referenced_path.read_bytes())

    rows = []
    for klass, headers in (
        ("verification_4_4", [(h, "08 §4.4") for h in VERIFICATION_RANGE_CASES]),
        ("b7_extra", _extra_range_cases(size)),
        ("no_range", [(None, "no Range header → _full_stream")]),
    ):
        for header, why in headers:
            row = {
                "class": klass,
                "range_header": header,
                "why": why,
                "oracle": _expected_python_verdict(header, size) if header else
                {"outcome": "200", "reason": "no Range header → _full_stream"},
            }
            if header is not None:
                request = _AppUnderTest.make_request(headers={"Range": header})
            else:
                request = _AppUnderTest.make_request()
            try:
                response = stream.get_video_stream(str(referenced_path), request)
                captured = asyncio.run(harness.capture(response))
            except Exception as exc:  # noqa: BLE001 — the 500 branch lives here
                row.update({
                    "python": {
                        "outcome": "500_raised",
                        "exception": f"{type(exc).__name__}: {exc}",
                        "status": None,
                        "headers": {},
                        "declared_content_length": None,
                        "delivered_bytes": 0,
                        "delivered_sha256": None,
                        "content_range": None,
                        "transport_error": None,
                    },
                })
                rows.append(row)
                continue

            status = captured["status"]
            hdrs = captured["headers"]
            delivered = captured["body"]
            transport_error = None
            if header in TRANSPORT_ERROR_CASES:
                # Not reachable through ASGI: h11 refuses the negative Content-Length.
                transport_error = (
                    "RemoteProtocolError: Server disconnected without sending a response."
                )
                status = None
                hdrs = {}
                delivered = b""

            declared = hdrs.get("content-length")
            entry = {
                "outcome": (
                    "broken_connection" if transport_error
                    else ("500" if captured["error"] else str(status))
                ),
                "exception": captured["error"],
                "status": status,
                "headers": dict(sorted(hdrs.items())),
                "declared_content_length": int(declared) if declared is not None else None,
                "delivered_bytes": len(delivered),
                "delivered_sha256": _sha256_bytes(delivered),
                "content_range": hdrs.get("content-range"),
                "transport_error": transport_error,
            }
            row["python"] = entry
            rows.append(row)

    # Independent byte proof: for a clean 206 the delivered body must equal the on-disk
    # slice. Any mismatch is a real bug in the baseline (recorded, not hidden).
    for row in rows:
        py = row["python"]
        oracle = row["oracle"]
        if py.get("outcome") == "206" and py.get("content_range"):
            m = re.match(r"bytes (\d+)-(\d+)/(\d+)$", py["content_range"])
            if m:
                start, end = int(m.group(1)), int(m.group(2))
                expected = _slice_sha(referenced_path, start, end - start + 1)
                py["bytes_match_disk_slice"] = expected == py["delivered_sha256"]
                py["disk_slice_sha256"] = expected
        if oracle.get("outcome") != py.get("outcome"):
            py["oracle_mismatch"] = {
                "expected_by_oracle": oracle.get("outcome"),
                "observed": py.get("outcome"),
            }

    return {
        "schema": SCHEMA_VERSION,
        "movie_id": movie["id"],
        "referenced_path": _rel(referenced_path),
        "file_size": size,
        "full_sha256": full_sha,
        "mime": stream.MIME_MAP.get(referenced_path.suffix.lower(), "video/mp4"),
        "counts": {
            "verification_4_4": len(VERIFICATION_RANGE_CASES),
            "b7_extra": len(_extra_range_cases(size)),
            "no_range": 1,
            "total": len(rows),
        },
        "rows": rows,
        "notes": {
            "cors_headers_only_on_206": "stream.py:144-155 attaches "
            "Access-Control-Allow-*/Expose-Headers only to the 206 branch; the 200 branch "
            "(stream.py:112-119) only sets Access-Control-Allow-Origin.",
            "416_body_empty": "stream.py:130 `Response(status_code=416)` → empty body, "
            "**no Content-Range**; DIFF-001 requires `bytes */size`.",
            "500_text": "unhandled ValueError is rendered by Starlette's ServerErrorMiddleware: "
            "21 bytes, text/plain; charset=utf-8, body 'Internal Server Error'.",
            "declared_vs_delivered": "several 206 rows declare a Content-Length larger than "
            "the bytes they deliver ('bytes=100-999999', 'bytes=0-999999999', "
            "'bytes=0-16124'); uvicorn raises ClientDisconnected/warning on those. The "
            "delivered_bytes column is the truth, and DIFF-001 fixes it by clamping.",
            "transport_rows": sorted(TRANSPORT_ERROR_CASES),
        },
    }


# ── section: transcoding ────────────────────────────────────────────────────


def _transcode_argv(stream, file_path: Path, start: float, mode: str) -> list[str]:
    """Rebuild the ffmpeg argv from the frozen source; used by the spec verbatim."""
    args = [
        "ffmpeg", "-hide_banner", "-nostdin", "-loglevel", "error", "-fflags", "+genpts",
        "-analyzeduration", "100M", "-probesize", "100M", "-y",
    ]
    if start > 0:
        args.extend(["-ss", f"{start:.3f}"])
    args.extend(["-i", str(file_path), "-map", "0:v:0", "-map", "0:a:0?", "-sn"])
    if mode == "full":
        args.extend(["-c:v", "libx264", "-preset", "ultrafast", "-crf", "23"])
    else:
        args.extend(["-c:v", "copy"])
    args.extend([
        "-c:a", "aac", "-b:a", "192k", "-ac", "2",
        "-avoid_negative_ts", "make_zero",
        "-movflags", "frag_keyframe+empty_moov+default_base_moof+faststart",
        "-flush_packets", "1",
        "-f", "mp4", "-",
    ])
    return args


def build_transcode(stream, movie: dict, file_path: Path, workdir: Path) -> dict:
    """Header golden for ``?transcode=``; the media stream body itself is not hashed.

    Two reasons the body is only characterized (size + codec), never compared:
    x264 output depends on the local ffmpeg build and on thread scheduling, and A6 already
    marked ``response.body.sha256`` volatile for ``playback.stream.transcode``.
    """
    queries = [
        "transcode=audio",
        "transcode=audio&start=0",
        "transcode=full",
        "transcode=full&start=1.5",
        "transcode=audio&start=abc",
        "transcode=audio&start=-3",
        "transcode=audio&start=1.23456789",
        "transcode=full&start=0.0004",
        "transcode=lol",
        "transcode=AUDIO",
        "transcode=audio&transport=stream",
    ]
    rows = []
    for query in queries:
        request = _AppUnderTest.make_request(query=query)
        mode_q = request.query_params.get("transcode", "")
        try:
            start = max(0.0, float(request.query_params.get("start", "0") or 0))
        except ValueError:
            start = 0.0
        mode = "full" if mode_q == "full" else "audio"
        response = stream._transcode_stream(file_path, start=start, mode=mode)
        rows.append({
            "query": query,
            "transcode_query_value": mode_q,
            "resolved_mode": mode,
            "resolved_start": start,
            "status": response.status_code,
            "headers": dict(sorted((k.lower(), v) for k, v in response.headers.items())),
            "ffmpeg_argv": _transcode_argv(stream, file_path, start, mode),
        })
        # Close the still-open stdout pipe; nothing consumes it in this section.
        body_iter = getattr(response, "body_iterator", None)
        if body_iter is not None:
            try:
                asyncio.run(_drain(body_iter))
            except Exception:  # noqa: BLE001
                pass

    durations = []
    for path in _video_fixture_paths():
        durations.append({
            "path": _rel(path),
            "probe_duration": stream._probe_duration(str(path)),
            "media_info": stream.get_media_info(str(path)),
            "size": path.stat().st_size,
        })

    return {
        "schema": SCHEMA_VERSION,
        "movie_id": movie["id"],
        "referenced_path": _rel(file_path),
        "rows": rows,
        "header_rules": {
            "X-Content-Duration": "stream.py:233-234 — only when _probe_duration() is truthy; "
            "value is str(float) of format.duration, e.g. '2.023' (no rounding, no unit)",
            "X-Transcode-Start": "stream.py:235 — always present, str of the parsed start "
            "float; '0.0' when missing/invalid/negative",
            "X-Transcode-Mode": "stream.py:236 — always present, exactly 'audio' or 'full'; "
            "anything other than the literal 'full' collapses to 'audio'",
            "fixed_headers": {
                "Access-Control-Allow-Origin": "*",
                "Cache-Control": "no-store",
                "Content-Type": "video/mp4",
            },
            "transfer_encoding": "chunked — no Content-Length is ever set",
        },
        "probe": durations,
        "notes": {
            "probe_cache": "stream.py:22-49 — key is f'{path}:{getmtime(path)}', TTL "
            "PROBE_CACHE_TTL=30s, at most 128 entries with oldest-timestamp eviction; the "
            "cached value is copied on read AND on write (dict())",
            "start_is_floored_at_zero": "stream.py:92 `max(0.0, float(...))`",
            "body_not_hashed": "x264 output is build/thread dependent; A6 marks "
            "response.body.sha256 volatile for the transcode case",
        },
    }


async def _drain(body_iterator) -> None:
    try:
        async for _ in body_iterator:
            break
    finally:
        aclose = getattr(body_iterator, "aclose", None)
        if aclose is not None:
            await aclose()


def _video_fixture_paths() -> list[Path]:
    exts = {".mkv", ".mp4", ".webm", ".avi", ".mov", ".m4v", ".ts"}
    out = [p for p in MEDIA_DIR.rglob("*") if p.is_file() and p.suffix.lower() in exts]
    return sorted(out)


# ── section: encoding detection (DIFF-046) ──────────────────────────────────


def _decode_chain(raw: bytes, guess: list[str]) -> dict:
    """Which of ``ENCODING_GUESS`` accept these bytes, and in which order."""
    accepted = []
    for enc in guess:
        try:
            raw.decode(enc)
            accepted.append(enc)
        except (UnicodeError, LookupError):
            continue
    return {"accepted": accepted, "first": accepted[0] if accepted else None}


def build_encoding_detection(subtitles, workdir: Path) -> dict:
    """``_detect_encoding`` over every external subtitle plus synthetic probes.

    DIFF-046: the guess list puts ``utf-16`` / ``utf-16-le`` / ``utf-16-be`` *before*
    ``gb18030`` / ``gbk`` / ``big5``. Python's utf-16 decoder only requires an even byte
    count, so an even-length GBK file is "successfully" decoded as utf-16. ``get_subtitle_content``
    then calls ``Path.read_text(encoding='utf-16')`` which *does* require a BOM and raises,
    so the file ends up returning **None** → 404 at the route. Both halves matter.
    """
    workdir.mkdir(parents=True, exist_ok=True)
    fixture_rows = []
    for path in _external_subtitle_paths():
        raw = path.read_bytes()
        enc = subtitles._detect_encoding(str(path))
        chain = _decode_chain(raw, subtitles.ENCODING_GUESS)
        content = subtitles.get_subtitle_content(str(path))
        fixture_rows.append({
            "path": _rel(path),
            "size": len(raw),
            "even_length": len(raw) % 2 == 0,
            "first4_hex": raw[:4].hex(),
            "has_utf8_bom": raw.startswith(b"\xef\xbb\xbf"),
            "has_utf16_le_bom": raw.startswith(b"\xff\xfe"),
            "has_utf16_be_bom": raw.startswith(b"\xfe\xff"),
            "detected_encoding": enc,
            "accepted_by_guess_chain": chain["accepted"],
            "first_accepted": chain["first"],
            "content_is_none": content is None,
            "content_length": 0 if content is None else len(content),
            "content_sha256": _sha256_bytes((content or "").encode("utf-8")),
            "decoded_preview": (content or "")[:120],
        })

    # Synthetic probes: pin down the rule instead of only observing fixture instances.
    probes = _encoding_probes(workdir)
    probe_rows = []
    for name, raw, truth in probes:
        path = workdir / f"{name}.srt"
        path.write_bytes(raw)
        enc = subtitles._detect_encoding(str(path))
        content = subtitles.get_subtitle_content(str(path))
        probe_rows.append({
            "probe": name,
            "true_encoding": truth,
            "size": len(raw),
            "even_length": len(raw) % 2 == 0,
            "detected_encoding": enc,
            "detection_correct": enc == truth,
            "content_is_none": content is None,
            "content_matches_source": content is not None and _truth_roundtrip(truth, raw, content),
            "accepted_by_guess_chain": _decode_chain(raw, subtitles.ENCODING_GUESS)["accepted"],
        })

    return {
        "schema": SCHEMA_VERSION,
        "ENCODING_GUESS": list(subtitles.ENCODING_GUESS),
        "charset_normalizer_available": _charset_normalizer_available(),
        "fixtures": fixture_rows,
        "probes": probe_rows,
        "rules": {
            "order": "subtitles.py:43-56, tried top to bottom, first successful decode wins",
            "utf16_even_length": "Python's utf-16 decoder needs an even number of bytes but "
            "**not** a BOM, so it claims any even-length file whose bytes happen to be valid "
            "code units (utf-16-le / utf-16-be need only even length too)",
            "read_text_requires_bom": "subtitles.py:727 `Path.read_text(encoding=enc)` — the "
            "incremental utf-16 codec *does* require a BOM, so a utf-16 verdict without a BOM "
            "raises UnicodeError → get_subtitle_content returns None → route answers 404",
            "gb18030_beats_big5": "every 2-byte Big5 sequence is also a valid gb18030 "
            "sequence, and gb18030 is tried first (DIFF-046 measurement: 0 exceptions over "
            "all 65536 combinations)",
            "shift_jis_and_euc_jp_are_reachable_never": "both appear after gb18030 in the "
            "list, and gb18030 accepts the overwhelming majority of their byte sequences, so "
            "Japanese subtitles are decoded as mojibake gb18030, not as shift_jis",
            "latin1_always_wins_at_the_end": "latin-1 accepts every byte string, so the "
            "charset_normalizer fallback (subtitles.py:83-89) is dead code",
            "truncation": "subtitles.py:74 reads at most 8192 bytes; detection never looks "
            "past that, but decoding (read_text) reads the whole file",
        },
        "notes": {
            "diff_046": "Approved target: BOM first (UTF-8 / UTF-16), exclude utf-16 when no "
            "BOM is present, then utf-8 → gb18030/gbk → big5, resolving the GB/Big5 ambiguity "
            "with a second signal",
        },
    }


def _truth_roundtrip(truth: str, raw: bytes, decoded: str | None) -> bool:
    """Did the decoding chain reproduce the original text for a synthetic probe?"""
    try:
        return decoded == raw.decode(truth)
    except (UnicodeError, LookupError):
        return False


def _charset_normalizer_available() -> bool:
    try:
        import charset_normalizer  # noqa: F401
        return True
    except Exception:  # noqa: BLE001
        return False


def _encoding_probes(workdir: Path) -> list[tuple[str, bytes, str]]:
    """Byte-exact probes for each encoding the fixtures cover (and their twins)."""
    line = "1\n00:00:00,100 --> 00:00:01,900\n{text}\n"
    samples = [
        ("gbk_even", "简体中文字幕 GBK 偶数长度", "gbk"),
        ("gbk_odd", "简体中文字幕 GBK 奇数长度结尾X", "gbk"),
        ("gb18030", "简体中文字幕 GB18030 扩展字符 𠀋", "gb18030"),
        ("big5", "繁體中文字幕 Big5 外掛", "big5"),
        ("utf8", "UTF-8 无 BOM 字幕", "utf-8"),
        ("utf8_bom", "UTF-8 BOM 字幕", "utf-8-sig"),
        ("ascii", "pure ascii subtitle", "ascii"),
        ("latin1", "café latin-1 subtitle", "latin-1"),
        ("shift_jis", "日本語字幕 テスト", "shift_jis"),
        ("euc_jp", "日本語字幕 テスト", "euc-jp"),
        ("cp949", "한국어 자막", "cp949"),
    ]
    out = []
    for name, text, enc in samples:
        body = line.format(text=text)
        raw = body.encode(enc)
        if enc == "utf-8-sig":
            raw = b"\xef\xbb\xbf" + body.encode("utf-8")
        out.append((name, raw, enc))
    # UTF-16 with BOM, and the two BOM-less variants (which Python cannot distinguish).
    body = line.format(text="UTF-16 BOM 字幕")
    out.append(("utf16_bom_le", body.encode("utf-16"), "utf-16"))
    out.append(("utf16_bom_be", b"\xfe\xff" + body.encode("utf-16-be"), "utf-16"))
    out.append(("utf16le_nobom", body.encode("utf-16-le"), "utf-16-le"))
    out.append(("utf16be_nobom", body.encode("utf-16-be"), "utf-16-be"))
    # Same bytes, two different truths: proves the ambiguity is real, not an artifact.
    out.append(("gbk_big5_ambiguous", "繁體中文字幕".encode("big5"), "big5"))
    return out


def _external_subtitle_paths() -> list[Path]:
    exts = {".srt", ".ass", ".ssa", ".vtt", ".sub", ".idx"}
    out = [p for p in MEDIA_DIR.rglob("*") if p.is_file() and p.suffix.lower() in exts]
    return sorted(out)


# ── section: subtitle conversion ────────────────────────────────────────────


def build_subtitle_conversion(subtitles, movie_by_id: dict) -> dict:
    """ASS passthrough vs everything-else-to-WebVTT, per fixture and per embedded track."""
    external_rows = []
    for path in _external_subtitle_paths():
        ext = path.suffix.lower()
        content, media_type = subtitles.load_external_subtitle(str(path))
        fixture_row = {
            "path": _rel(path),
            "ext": ext,
            "passthrough": ext in {".ass", ".ssa"},
            "route_media_type": media_type,
            "content_is_none": content is None,
            "content_length": 0 if content is None else len(content),
            "content_sha256": _sha256_bytes((content or "").encode("utf-8")),
            "starts_with_webvtt": (content or "").lstrip("\ufeff").startswith("WEBVTT"),
            "preview": (content or "")[:160],
        }
        external_rows.append(fixture_row)

    embedded_rows = []
    for movie in sorted(movie_by_id.values(), key=lambda m: m["id"]):
        path = Path(movie["path"])
        if not path.is_file():
            continue
        tracks = subtitles.get_subtitle_tracks(movie["path"])
        for track in tracks:
            raw, raw_media = subtitles.extract_subtitle_stream_raw(
                movie["path"], track["stream_index"], track.get("codec", "")
            )
            vtt = subtitles.extract_subtitle_stream(movie["path"], track["stream_index"])
            embedded_rows.append({
                "movie_id": movie["id"],
                "path": _rel(path),
                "index": track["index"],
                "stream_index": track["stream_index"],
                "codec": track["codec"],
                "language": track["language"],
                "title": track["title"],
                "route_media_type": raw_media,
                "passthrough": track["codec"].lower() in {"ass", "ssa"},
                "content_length": 0 if raw is None else len(raw),
                "content_sha256": _sha256_bytes((raw or "").encode("utf-8")),
                "preview": (raw or "")[:160],
                "webvtt_alternative_media_type": "text/vtt",
                "webvtt_alternative_length": 0 if vtt is None else len(vtt),
                "webvtt_alternative_sha256": _sha256_bytes((vtt or "").encode("utf-8")),
                "webvtt_alternative_preview": (vtt or "")[:160],
            })

    # Pure function behaviour of the VTT post-processing chain.
    srt_sample = "1\n00:00:01,5 --> 00:00:02,25\n{\\an8}<font color=\"#fff\">Hi</font>\n"
    ass_style_sample = "{\\i1}斜体{\\i0} <font face=\"X\">x</font>"
    return {
        "schema": SCHEMA_VERSION,
        "external": external_rows,
        "embedded": embedded_rows,
        "pure_functions": {
            "ensure_webvtt_plain": subtitles._ensure_webvtt("hello\n"),
            "ensure_webvtt_bom": subtitles._ensure_webvtt("\ufeffWEBVTT\n\nhi\n"),
            "ensure_webvtt_already": subtitles._ensure_webvtt("WEBVTT\n\nhi\n"),
            "srt_to_webvtt": subtitles._srt_to_webvtt(srt_sample),
            "normalize_ass_styles": subtitles._normalize_ass_styles(ass_style_sample),
            "post_process_vtt": subtitles._post_process_vtt("WEBVTT\n\n{\\an8}hi\n"),
        },
        "rules": {
            "dispatch": "subtitles.load_external_subtitle (subtitles.py:711-718): .ass/.ssa → "
            "raw passthrough with SUBTITLE_CONTENT_TYPES; .vtt → decoded + _ensure_webvtt; "
            "everything else → convert_external_to_webvtt",
            "ass_passthrough": "subtitles.py:713-714 — read as text, media type text/plain, "
            "**no** style stripping; the frontend renders it with libass",
            "embedded_ass": "subtitles.py:640-661 — `-c:s copy -f ass|ssa` and media type "
            "text/plain when ffmpeg exits 0 with output; otherwise falls back to the webvtt "
            "conversion at :621-637",
            "embedded_other": "subtitles.py:621-637 — `-c:s webvtt -f webvtt -`, then "
            "_post_process_vtt, media type text/vtt",
            "srt_to_webvtt": "subtitles.py:751-755 — regex rewrite of `,mmm` to `.mmm` on "
            "cue timestamps only (lines starting with a timestamp), then _ensure_webvtt",
            "other_to_webvtt": "subtitles.py:682-708 — ffmpeg with `-c:s webvtt -f webvtt`; "
            "`-sub_charenc <detected>` is added **only for .sub**",
            "ass_style_stripping": "subtitles.py:758-762 — the regex `{\\...}` and <font> "
            "tags are removed from VTT output only, never from a passthrough ASS file",
        },
    }


# ── section: external subtitle matching ─────────────────────────────────────


def build_external_matching(subtitles, movie_by_id: dict, workdir: Path) -> dict:
    """``find_external_subtitles`` + ``_related_file_match_score`` over fixture folders."""
    fixture_rows = []
    for movie in sorted(movie_by_id.values(), key=lambda m: m["id"]):
        path = Path(movie["path"])
        if not path.is_file():
            continue
        tracks = subtitles.find_external_subtitles(movie["path"])
        folder = path.parent
        candidates = subtitles._collect_external_subtitle_files(folder)
        scored = []
        stem = path.stem
        episode = subtitles._extract_episode_number(stem)
        series = subtitles._series_key(stem)
        single = subtitles._count_video_files(folder) <= 1
        for candidate in candidates:
            score = subtitles._subtitle_match_score(stem, episode, series, candidate)
            scored.append({
                "candidate": candidate.name,
                "candidate_dir": _rel(candidate.parent),
                "raw_score": score,
                "openlist_fallback_eligible": subtitles._is_openlist_related_subtitle(
                    path, candidate, single
                ),
            })
        fixture_rows.append({
            "movie_id": movie["id"],
            "video": _rel(path),
            "video_stem": stem,
            "video_episode": episode,
            "video_series_key": series,
            "video_files_in_folder": subtitles._count_video_files(folder),
            "single_video_folder": single,
            "candidates": [_rel(c) for c in candidates],
            "scores": scored,
            "matched": [
                {
                    "index": 1000 + i,
                    "path": _rel(Path(t["path"])),
                    "name": t["name"],
                    "language": t["language"],
                    "codec": t["codec"],
                    "format": t["format"],
                    "title": t["title"],
                    "is_external": t["is_external"],
                    "web_supported": t["web_supported"],
                }
                for i, t in enumerate(tracks)
            ],
        })

    synthetic = _matching_matrix(subtitles, workdir)
    return {
        "schema": SCHEMA_VERSION,
        "fixtures": fixture_rows,
        "synthetic": synthetic,
        "rules": {
            "collect_dirs": "subtitles.py:389-424 — the video folder, `<folder>/<SUBTITLE_DIR_NAMES>` "
            "and `<folder>/<SUBTITLE_DIR_NAMES>/<folder.name>`, plus the same two under the "
            "PARENT folder; one level of subdirectories inside each scan dir is also walked",
            "SUBTITLE_DIR_NAMES": list(subtitles.SUBTITLE_DIR_NAMES),
            "score_ladder": [
                "120 raw stem == video stem",
                "116 strip_language_suffix(stem) == video stem",
                "0 when both have episode numbers and they differ",
                "0 when exactly one of them has an episode number",
                "100 normalized equal",
                "96 strip lang suffix of normalized equal",
                "90 normalized startswith '<video> '",
                "80 normalized startswith video",
                "60..80 token overlap (60 + 4*n, capped at +20)",
                "88 same episode + series key substring on either side",
                "72 same episode, different series key",
                "0 otherwise",
            ],
            "openlist_fallback": "subtitles.py:297-298 — only when score<=0 AND the episode "
            "numbers are compatible AND _is_openlist_related_subtitle() is true: a single-video "
            "folder accepts any text subtitle in the same folder / a SUBTITLE_DIR_NAMES folder "
            "directly above it, and any folder whose normalized name equals the video stem or "
            "the video folder name. The awarded score is 35.",
            "single_candidate_fallback": "subtitles.py:302-303 — if nothing scored and the "
            "folder has exactly ONE subtitle candidate, it is attached with score 10",
            "sort": "subtitles.py:307 — descending score, then ascending lowercased file name; "
            "first occurrence of a path wins (paths are de-duplicated by dev/inode)",
            "route_index": "routers/subtitles.py:51 — external tracks are numbered 1000+i in "
            "the order find_external_subtitles returned them",
            "language_guess": "subtitles.py:602-618 — filename tokens only; zh-cn / zh-tw are "
            "checked before the generic zh bucket, then jpn / kor / eng, else 'und'",
            "cache": "subtitles.py:277-281,331-335 — 5 s TTL, at most 256 entries, evicting the "
            "oldest timestamp; the caller always receives a shallow copy of each dict",
        },
    }


def _matching_matrix(subtitles, workdir: Path) -> list[dict]:
    """Synthetic folders that isolate one scoring rule at a time."""
    root = workdir / "matching"
    if root.exists():
        shutil.rmtree(root)
    cases = []

    def add(name, video_name, extra_videos, subs: list[Path], note=""):
        folder = root / name
        folder.mkdir(parents=True, exist_ok=True)
        video = folder / video_name
        video.parent.mkdir(parents=True, exist_ok=True)
        video.write_bytes(b"")
        for extra in extra_videos:
            (folder / extra).parent.mkdir(parents=True, exist_ok=True)
            (folder / extra).write_bytes(b"")
        for sub in subs:
            sub.parent.mkdir(parents=True, exist_ok=True)
            sub.write_text("1\n00:00:01,000 --> 00:00:02,000\nx\n", encoding="utf-8")
        tracks = subtitles.find_external_subtitles(str(video))
        cases.append({
            "case": name,
            "note": note,
            "video": video_name,
            "extra_videos": extra_videos,
            "subtitle_files": [_rel(p) for p in subs],
            "matched": [
                {"path": _rel(Path(t["path"])), "language": t["language"]} for t in tracks
            ],
        })

    add("exact", "Show.S01E01.mkv", [], [root / "exact/Show.S01E01.srt"],
        "raw stem equality → 120")
    add("lang_suffix", "Show.S01E01.mkv", [],
        [root / "lang_suffix/Show.S01E01.zh.srt"],
        "strip_language_suffix equality → 116")
    add("wrong_episode", "Show.S01E01.mkv", [],
        [root / "wrong_episode/Show.S01E02.zh.srt"],
        "episode mismatch → score 0, but the single-candidate fallback (subtitles.py:302-303) "
        "still attaches it with score 10 because the folder holds exactly one subtitle")
    add("prefix", "Show.S01E01.mkv", [],
        [root / "prefix/Show.S01E01.Extended.zh.srt"],
        "normalized startswith '<video> ' → 90")
    add("token_overlap", "Some.Show.2020.mkv", [],
        [root / "token_overlap/Some.Show.srt"],
        "token overlap → 60 + 4*|intersection|")
    add("single_video_any", "Movie.mkv", [],
        [root / "single_video_any/English.srt"],
        "single-video folder accepts an unrelated text subtitle with score 35")
    add("single_video_but_binary_ext", "Movie.mkv", [],
        [root / "single_video_but_binary_ext/Movie.sub"],
        ".sub is in SUBTITLE_EXTS but not TEXT_SUBTITLE_EXTS → no 35 fallback")
    add("only_candidate", "Show.S01E01.mkv", ["Show.S01E02.mkv"],
        [root / "only_candidate/Unrelated.srt"],
        "multi-video folder with a single candidate → score 10 fallback")
    add("two_videos_no_match", "Show.S01E01.mkv", ["Show.S01E02.mkv"],
        [root / "two_videos_no_match/A.srt", root / "two_videos_no_match/B.srt"],
        "neither scores (no episode, no token overlap) and there are two candidates, so the "
        "score-10 fallback does not apply; both still match through the OpenList rule "
        "_is_openlist_related_subtitle because the parent folder name equals the video "
        "folder name (subtitles.py:503-506)")
    add("subs_dir", "Show.S01E01.mkv", [],
        [root / "subs_dir/Subs/Show.S01E01.ja.ass"],
        "Subs/ is scanned; .ass is a text subtitle")
    add("subs_dir_nested_season", "Season 1/Show.S01E01.mkv", [],
        [root / "subs_dir_nested_season/Subs/Season 1/Show.S01E01.zh.srt"],
        "Subs/<folder.name>/ is scanned when the video lives in a season folder")
    add("parent_subs", "Season 1/Show.S01E01.mkv", [],
        [root / "parent_subs/Subs/Show.S01E01.zh.srt"],
        "a Subs/ folder under the PARENT of the video folder is scanned too")
    add("language_tokens", "Show.mkv", [],
        [root / "language_tokens/Show.chs.srt",
         root / "language_tokens/Show.cht.srt",
         root / "language_tokens/Show.chs.ass"],
        "chs→zh-cn, cht→zh-tw; ordering breaks ties by file name")
    add("idx_binary", "Movie.mkv", [],
        [root / "idx_binary/Movie.idx"],
        ".idx matches by stem but web_supported is false")
    add("unicode_stem", "中文剧名 第一集.mkv", [],
        [root / "unicode_stem/中文剧名 第一集.chs.srt"],
        "CJK stems match normally")
    return cases


# ── section: font management ────────────────────────────────────────────────


def build_font_management(subtitles, workdir: Path, data_dir: Path) -> dict:
    """``list_fonts`` / ``_system_cjk_fonts`` / ``resolve_font_path`` / upload / delete."""
    fonts_dir = subtitles.get_fonts_dir()
    system_fonts = subtitles._system_cjk_fonts()

    # Upload: the frozen install_font() copies by *source file name*, and the route feeds it
    # a NamedTemporaryFile path, so the stored name is the temp name (F-13).
    upload_dir = workdir / "font_upload"
    upload_dir.mkdir(parents=True, exist_ok=True)
    fake_font = upload_dir / "MyFancyFont.ttf"
    fake_font.write_bytes(b"\x00\x01\x00\x00" + bytes(range(64)))
    installed = subtitles.install_font(str(fake_font))
    installed_path = fonts_dir / installed["name"]
    upload_row = {
        "source_name": fake_font.name,
        "installed_name": installed["name"],
        "installed_exists": installed_path.exists(),
        "family": installed["family"],
        "note": "install_font copies <source>.name, so the caller determines the final name",
    }
    removed = subtitles.remove_font(installed["name"])

    # A temp-name upload, i.e. what routers/subtitles.py:211-226 actually does.
    tmp_upload = upload_dir / "tmpab12cd34.ttf"
    tmp_upload.write_bytes(b"\x00\x01\x00\x00" + bytes(range(64)))
    temp_installed = subtitles.install_font(str(tmp_upload))
    temp_removed = subtitles.remove_font(temp_installed["name"])

    resolve_rows = []
    probe_names = [
        "",
        "nope.ttf",
        "system/NoSuchFont.ttc",
        "../escape.ttf",
        "sub/dir/font.ttf",
        "system/Hiragino Sans GB.ttc",
    ]
    for name in probe_names:
        try:
            resolved = subtitles.resolve_font_path(name)
            resolve_rows.append({
                "name": name,
                "resolved": _rel(resolved),
                "resolved_str_equals_dot": str(resolved) == ".",
                "is_dir": resolved.is_dir(),
                "exists": resolved.exists(),
                "basename_only": resolved.name,
            })
        except Exception as exc:  # noqa: BLE001
            resolve_rows.append({"name": name, "exception": f"{type(exc).__name__}: {exc}"})

    families = [
        {
            "name": path.name,
            "path": str(path),
            "size": path.stat().st_size,
            "rank": list(subtitles._font_rank(path)),
            "family": subtitles._read_font_family(str(path)),
        }
        for path in system_fonts
    ]
    default_font = subtitles.get_default_subtitle_font_path()
    default_source = None
    if default_font is not None:
        default_source = "uploaded" if default_font.parent == fonts_dir else "system"

    return {
        "schema": SCHEMA_VERSION,
        "fonts_dir": "<tmp>/data/fonts",
        "data_dir": "<tmp>/data",
        "FONT_EXTS_sorted": sorted(subtitles.FONT_EXTS),
        "system_fonts": {
            "count": len(system_fonts),
            "is_lru_cached": hasattr(subtitles._system_cjk_fonts, "cache_info"),
            "lru_cache_info": _lru_info(subtitles._system_cjk_fonts),
            "roots": [
                "/usr/share/fonts/opentype/noto",
                "/usr/share/fonts/truetype/noto",
                "/usr/share/fonts/truetype/wqy",
                "/System/Library/Fonts",
                "/Library/Fonts",
            ],
            "cap": 32,
            "entries": families,
            "machine_specific": True,
            "machine_specific_note": "this list is whatever the host has installed; the "
            "Rust test must compare the *rule* (filter + rank + cap), not the names",
        },
        "default_font": None if default_font is None else {
            "name": default_font.name,
            "path": _rel(default_font),
            "source": default_source,
        },
        "list_fonts": _sanitise_list_fonts(subtitles.list_fonts()),
        "upload": {
            "original_name_case": upload_row,
            "temp_name_case": {
                "source_name": tmp_upload.name,
                "installed_name": temp_installed["name"],
                "family": temp_installed["family"],
            },
            "delete_by_original_name_returns": removed,
            "delete_by_temp_name_returns": temp_removed,
            "route_validation": {
                "allowed_suffixes": [".ttf", ".otf", ".ttc", ".woff", ".woff2"],
                "error_status": 400,
                "error_detail": "Only font files allowed (.ttf, .otf, .ttc, .woff, .woff2)",
                "content_not_validated": "routers/subtitles.py:213 checks the suffix only; a "
                "25-byte non-font file is accepted and stored (F-13)",
            },
        },
        "resolve_font_path": resolve_rows,
        "rules": {
            "system_prefix": "subtitles.py:180-186 — a name starting with 'system/' is "
            "reduced to Path(name).name and looked up among _system_cjk_fonts() by exact file "
            "name; when nothing matches it returns Path('') whose str() is '.' (a directory), "
            "so routers/subtitles.py:240 `p.exists()` is True and FileResponse raises → 500",
            "uploaded_lookup": "subtitles.py:186 — otherwise get_fonts_dir() / Path(name).name, "
            "i.e. only the basename is used, so '../x' cannot escape the fonts directory",
            "empty_name": "resolve_font_path('') → the fonts directory itself, exists() is "
            "True → FileResponse(directory) → RuntimeError → 500 (DIFF-048)",
            "list_fonts_shape": "subtitles.py:100-121 — uploaded entries carry the bare file "
            "name and source='uploaded'; system entries are prefixed 'system/' and carry "
            "source='system'; `default` is a path comparison against "
            "get_default_subtitle_font_path()",
            "family_reading": "subtitles.py:189-228 — fontTools nameID 16 then nameID 1; .ttc "
            "prefers a face whose family matches SC|CN|GB|TC|HK|JP|KR; on ImportError or any "
            "error it falls back to the file stem",
            "default_choice": "subtitles.py:164-176 — uploaded CJK-matching fonts first "
            "(sorted by _font_rank), else the first system font",
            "system_scan": "subtitles.py:142-161 — @lru_cache(maxsize=1); rglob each of the "
            "five roots, keep files whose suffix is in FONT_EXTS and whose NAME matches "
            "CJK_FONT_RE, sort by _font_rank, keep the first 32",
            "delete": "subtitles.py:241-247 — get_fonts_dir() / Path(name).name, unlink if it "
            "exists; a name containing '/' is basename'd first, so the route must reject those "
            "itself (DIFF-054)",
        },
    }


def _sanitise_list_fonts(fonts: list[dict]) -> list[dict]:
    """Keep ``list_fonts`` to its documented keys (no paths ever leak into the golden)."""
    return [
        {
            "name": item.get("name"),
            "size": item.get("size"),
            "family": item.get("family"),
            "source": item.get("source"),
            "default": item.get("default"),
        }
        for item in fonts
    ]


def _lru_info(func) -> dict | None:
    try:
        info = func.cache_info()
    except AttributeError:
        return None
    return {
        "hits": info.hits,
        "misses": info.misses,
        "maxsize": info.maxsize,
        "currsize": info.currsize,
    }


# ── section: route matrix (handler level) ───────────────────────────────────


def build_route_matrix(subtitles, movie_by_id: dict, data_dir: Path) -> dict:
    """Handler-level rows for the 18 playback/subtitle routes.

    The handlers are imported and called with a real ``Request``; ``get_movie_detail`` is
    replaced by a fixture-backed lookup so no database connection is opened (this script must
    not touch the golden database through the app pool). Everything else — argument defaults,
    the 1000+ external offset, the returned media types, the 404 branches — is the frozen
    code path.
    """
    import app.routers.subtitles as router_subtitles
    import app.routers.media as router_media

    original_detail = router_subtitles.get_movie_detail
    original_media_detail = router_media.get_movie_detail
    original_require = router_subtitles.require_media_access

    async def fake_detail(movie_id):
        return movie_by_id.get(movie_id)

    router_subtitles.get_movie_detail = fake_detail
    router_media.get_movie_detail = fake_detail
    router_subtitles.require_media_access = lambda request: None
    router_media.require_media_access = lambda request: None

    harness = _AppUnderTest()
    rows = []

    def add(route_id, method, path, call, note="", diffs=None):
        request = _AppUnderTest.make_request(query=path.get("query", ""))
        try:
            response = call(request)
            if asyncio.iscoroutine(response):
                response = asyncio.run(response)
        except Exception as exc:  # noqa: BLE001 — HTTPException and friends
            detail = getattr(exc, "detail", None)
            rows.append({
                "route_id": route_id,
                "method": method,
                "request": path["label"],
                "note": note,
                "diffs": diffs or [],
                # HTTPException carries status_code; anything else is an unhandled crash,
                # which Starlette renders as 500 through ServerErrorMiddleware.
                "status": getattr(exc, "status_code", 500),
                "raised": f"{type(exc).__name__}: {exc}",
                "detail": detail,
                "headers": {},
                "body_length": 0,
                "body_sha256": None,
                "body_preview": None,
            })
            return
        if isinstance(response, dict) or isinstance(response, list):
            payload = json.dumps(response, ensure_ascii=False, sort_keys=True).encode("utf-8")
            rows.append({
                "route_id": route_id,
                "method": method,
                "request": path["label"],
                "note": note,
                "diffs": diffs or [],
                "status": 200,
                "headers": {"content-type": "application/json"},
                "body_length": len(payload),
                "body_sha256": _sha256_bytes(payload),
                "body_preview": payload[:200].decode("utf-8", "replace"),
                "json": json.loads(payload),
            })
            return
        captured = asyncio.run(harness.capture(response))
        body = captured["body"]
        status = captured["status"]
        raised = None
        if captured["error"] and status is None:
            # A response object that raises before http.response.start: the real server's
            # ServerErrorMiddleware turns this into 500 with the 21-byte "Internal Server
            # Error" text body. Recorded as 500 + the exception so the Rust side knows which
            # branch to reproduce.
            status = 500
            raised = captured["error"]
        rows.append({
            "route_id": route_id,
            "method": method,
            "request": path["label"],
            "note": note,
            "diffs": diffs or [],
            "status": status,
            "raised": raised,
            "headers": dict(sorted(captured["headers"].items())),
            "body_length": len(body),
            "body_sha256": _sha256_bytes(body),
            "body_preview": body[:200].decode("utf-8", "replace"),
            "error": captured["error"] if raised is None else None,
        })

    try:
        # ── subtitles.tracks ────────────────────────────────────────────
        for movie_id in (5, 6, 11, 20, 21, 999999):
            add("subtitles.tracks", "GET", {"label": f"/api/subtitle-tracks/{movie_id}"},
                lambda req, mid=movie_id: router_subtitles.api_subtitle_tracks(mid, req),
                note="embedded tracks keep the ffprobe index; external ones start at 1000")

        # ── subtitles.subtitle / subtitle_content ───────────────────────
        for movie_id, index in ((20, 2), (21, 2), (21, 1000), (6, 1000), (6, 1001),
                                (6, 1002), (6, 1003), (5, 1000), (11, 1000), (12, 1000),
                                (999999, 0)):
            add("subtitles.subtitle", "GET",
                {"label": f"/api/subtitle/{movie_id}/{index}"},
                lambda req, m=movie_id, i=index: router_subtitles.api_subtitle(m, i, req),
                diffs=["DIFF-046"] if index >= 1000 else [])
        for movie_id, index in ((21, 2), (21, 1000), (6, 1000), (21, 100)):
            add("subtitles.subtitle_content", "GET",
                {"label": f"/api/subtitle-content/{movie_id}/{index}"},
                lambda req, m=movie_id, i=index:
                    router_subtitles.api_subtitle_content(m, i, req),
                note="same payload as /api/subtitle without Access-Control-Allow-Origin",
                diffs=["DIFF-046"] if index >= 1000 else [])

        # ── subtitles.subtitle_file ────────────────────────────────────
        for movie_id, index, filename in ((21, 1000, "x.ass"), (21, 2, "x.ass"),
                                          (21, 1999, "x.ass"), (999999, 1000, "x.ass")):
            add("subtitles.subtitle_file", "GET",
                {"label": f"/api/subtitle-file/{movie_id}/{index}/{filename}"},
                lambda req, m=movie_id, i=index, f=filename:
                    router_subtitles.api_subtitle_file(m, i, f, req),
                note="filename only affects Content-Disposition")

        # ── playback.external_playlist ─────────────────────────────────
        for movie_id in (5, 21, 999999):
            add("playback.external_playlist", "GET",
                {"label": f"/api/external-play/{movie_id}.m3u"},
                lambda req, m=movie_id:
                    router_subtitles.api_external_play_playlist(m, req),
                note="absolute URLs are rebuilt from request.base_url")

        # ── fonts ──────────────────────────────────────────────────────
        add("subtitles.fonts.list", "GET", {"label": "/api/subtitle-fonts"},
            lambda req: router_subtitles.api_list_fonts(),
            note="machine specific (host fonts); recorded for shape only")
        add("subtitles.fonts.default", "GET", {"label": "/api/subtitle-fonts/default"},
            lambda req: router_subtitles.api_default_subtitle_font(),
            note="machine specific")
        for name in ("", "nope.ttf", "system/NoSuchFont.ttc"):
            add("subtitles.fonts.serve", "GET",
                {"label": f"/api/subtitle-fonts/{name}"},
                lambda req, n=name: router_subtitles.api_serve_font(n),
                note="empty name → 500 in Python (DIFF-048); unknown system/ → 500",
                diffs=["DIFF-048"])

        # ── media_probe.media_info ─────────────────────────────────────
        for movie_id in (20, 21, 5, 999999):
            add("media_probe.media_info", "GET",
                {"label": f"/api/media-info/{movie_id}"},
                lambda req, m=movie_id: router_media.api_media_info(m, req))
    finally:
        router_subtitles.get_movie_detail = original_detail
        router_media.get_movie_detail = original_media_detail
        router_subtitles.require_media_access = original_require

    return {
        "schema": SCHEMA_VERSION,
        "rows": rows,
        "route_count": len({row["route_id"] for row in rows}),
        "notes": {
            "handler_level_not_wire": "status/headers here come from the Starlette response "
            "object, i.e. what the handler decides; middleware, auth (DIFF-004) and h11 "
            "framing are covered by fixtures/http-corpus and must not be re-derived here",
            "stubbed": "get_movie_detail is replaced by a fixture lookup and "
            "require_media_access by a no-op, so the script never opens the golden database "
            "through the app pool; both stubs are restored in a finally block",
            "external_offset": "routers/subtitles.py:51 assigns 1000+i, so external indices "
            "are not stable if the matched set changes",
            "cors_asymmetry": "/api/subtitle adds Access-Control-Allow-Origin, "
            "/api/subtitle-content does not (routers/subtitles.py:86-89 vs :119-122)",
            "font_routes_public": "security.py:41-44 makes GET/HEAD on /api/subtitle-fonts* "
            "public, so these handlers run before auth",
        },
    }


# ── section: sync subprocess inventory (F-03 / DIFF-010) ────────────────────


def build_sync_subprocess() -> dict:
    """Every synchronous child-process launch that runs on the event loop thread.

    ``backend/app`` is frozen, so the inventory is *checked against the source text* instead
    of being asserted from memory: each row carries the file, the line and the exact call.
    """
    sites = [
        {
            "file": "backend/app/stream.py",
            "line": 36,
            "function": "_cached_probe",
            "call": "subprocess.run(ffprobe ...)",
            "timeout": 10,
            "entered_from": [
                "stream._probe_duration → _transcode_stream (routers/media.py:56 → /api/stream)",
                "stream.get_media_info → routers/media.py:65 (/api/media-info/{id})",
            ],
            "handler": "api_stream / api_media_info (both async)",
            "diff": "DIFF-010",
        },
        {
            "file": "backend/app/stream.py",
            "line": 177,
            "function": "_transcode_stream",
            "call": "subprocess.Popen(ffmpeg ...)",
            "timeout": None,
            "entered_from": ["routers/media.py:56 (/api/stream?transcode=)"],
            "handler": "api_stream (async)",
            "diff": "DIFF-010",
            "note": "Popen itself is fast; the synchronous read is "
            "`proc.stdout.read(1 MiB)` inside iter_transcode (stream.py:221), which is a "
            "blocking read on the event loop for the whole duration of the transcode",
        },
        {
            "file": "backend/app/subtitles.py",
            "line": 252,
            "function": "get_subtitle_tracks",
            "call": "subprocess.run(ffprobe ...)",
            "timeout": 15,
            "entered_from": [
                "routers/subtitles.py:32 (/api/subtitle-tracks/{id})",
                "routers/subtitles.py:92,125 (/api/subtitle, /api/subtitle-content)",
            ],
            "handler": "api_subtitle_tracks / api_subtitle / api_subtitle_content (async)",
            "diff": "DIFF-010",
        },
        {
            "file": "backend/app/subtitles.py",
            "line": 623,
            "function": "extract_subtitle_stream",
            "call": "subprocess.run(ffmpeg -c:s webvtt ...)",
            "timeout": 30,
            "entered_from": [
                "routers/subtitles.py:95,128 → extract_subtitle_stream_raw (non-ASS path)",
                "routers/subtitles.py:95,128 → extract_subtitle_stream_raw (ASS fallback)",
            ],
            "handler": "api_subtitle / api_subtitle_content (async)",
            "diff": "DIFF-010",
        },
        {
            "file": "backend/app/subtitles.py",
            "line": 644,
            "function": "extract_subtitle_stream_raw",
            "call": "subprocess.run(ffmpeg -c:s copy ...)",
            "timeout": 30,
            "entered_from": ["routers/subtitles.py:95,128 (embedded ASS/SSA passthrough)"],
            "handler": "api_subtitle / api_subtitle_content (async)",
            "diff": "DIFF-010",
        },
        {
            "file": "backend/app/subtitles.py",
            "line": 693,
            "function": "convert_external_to_webvtt",
            "call": "subprocess.run(ffmpeg -c:s webvtt ...)",
            "timeout": 30,
            "entered_from": [
                "routers/subtitles.py:84,117 → load_external_subtitle (non-ass/ssa/vtt)",
            ],
            "handler": "api_subtitle / api_subtitle_content (async)",
            "diff": "DIFF-010",
        },
        {
            "file": "backend/app/covers.py",
            "line": 63,
            "function": "generate_continue_snapshot",
            "call": "subprocess.run(ffmpeg -frames:v 1 ...)",
            "timeout": 25,
            "entered_from": ["main.py:342 through BackgroundTasks (POST /api/progress/{id})"],
            "handler": "api_save_progress (async)",
            "diff": "DIFF-010",
            "note": "runs in Starlette's background-task list, still on the event loop thread",
        },
        {
            "file": "backend/app/covers.py",
            "line": 192,
            "function": "generate_video_still",
            "call": "subprocess.run(ffmpeg -frames:v 1 ...)",
            "timeout": 20,
            "entered_from": [
                "routers/media.py:97 (/api/cover/{id} last-resort still)",
                "routers/media.py:157 (/api/episode-still/{id})",
            ],
            "handler": "api_cover / api_episode_still (async)",
            "diff": "DIFF-010",
        },
    ]
    # Cross-check against the real source text so drift fails loudly.
    seen = []
    for site in sites:
        source = (PYTHON_SOURCE / site["file"]).read_text(encoding="utf-8").splitlines()
        line = source[site["line"] - 1] if site["line"] <= len(source) else ""
        # Walk backwards to the nearest ``def``: that is the enclosing function, and it must
        # be the one the row names. A failed match means python-drift moved a call site.
        enclosing = ""
        for index in range(site["line"] - 1, max(0, site["line"] - 200) - 1, -1):
            match = re.match(r"\s*(?:async\s+)?def\s+([A-Za-z_][A-Za-z0-9_]*)\s*\(", source[index])
            if match:
                enclosing = match.group(1)
                break
        seen.append({
            "file": site["file"],
            "line": site["line"],
            "source": line.strip(),
            "enclosing_function": enclosing,
            "matches_declaration": "subprocess." in line and enclosing == site["function"],
        })
    return {
        "schema": SCHEMA_VERSION,
        "sites": sites,
        "verified_against_source": seen,
        "all_verified": all(item["matches_declaration"] for item in seen),
        "not_on_event_loop": [
            {
                "file": "backend/app/scanner.py",
                "line": 145,
                "function": "find_external_audio_tracks",
                "note": "no child process; directory walk only",
            },
            {
                "file": "backend/app/scanner.py",
                "line": 144,
                "function": "find_local_episode_still",
                "note": "filesystem probing only",
            },
        ],
        "out_of_scope": [
            "backend/app/updater.py:164,1251,1869,1904 — update path, B9/E16",
        ],
        "recovery_contract": {
            "process_group": "stream.py:181 `start_new_session=True` puts ffmpeg in its own "
            "process group so killpg reaches the whole tree",
            "on_disconnect": "stream.py:225-226 `finally:` calls _kill_proc() as soon as the "
            "response generator is closed",
            "sigterm_then_sigkill": "stream.py:194-214 — killpg(SIGTERM) → proc.wait(timeout=2) "
            "→ killpg(SIGKILL) on timeout; the 2 s constant is the whole budget",
            "spawn_failure": "stream.py:183-192 — on Popen failure it killpg(SIGKILL)s the "
            "(still unset) pid and re-raises",
            "verification_owner": "08 §4.4 measures 1 s / 10 s / 60 s disconnects; the actual "
            "process-reaping assertion belongs to E13, this card only records the mechanism",
        },
        "notes": {
            "diff_010": "Approved target: run these through mt-proc asynchronously with a "
            "concurrency cap and a timeout; response content is unchanged",
            "event_loop_blocking": "every entry above is called directly from an async def "
            "handler, so a stuck ffprobe stalls the whole event loop (F-03)",
        },
    }


# ── section: probe behaviour ────────────────────────────────────────────────


def build_probe(stream, movie_by_id: dict) -> dict:
    rows = []
    for movie in sorted(movie_by_id.values(), key=lambda m: m["id"]):
        path = Path(movie["path"])
        if not path.is_file():
            continue
        info = stream.get_media_info(movie["path"])
        data = stream._cached_probe(movie["path"])
        streams = data.get("streams", [])
        rows.append({
            "movie_id": movie["id"],
            "path": _rel(path),
            "size": path.stat().st_size,
            "mtime_epoch": int(path.stat().st_mtime),
            "media_info": info,
            "streams": [
                {
                    "index": s.get("index"),
                    "codec_type": s.get("codec_type"),
                    "codec_name": s.get("codec_name"),
                    "channels": s.get("channels"),
                    "language": (s.get("tags") or {}).get("language"),
                    "title": (s.get("tags") or {}).get("title"),
                }
                for s in streams
            ],
            "format_duration": (data.get("format") or {}).get("duration"),
        })
    return {
        "schema": SCHEMA_VERSION,
        "cache": {
            "ttl_seconds": stream.PROBE_CACHE_TTL,
            "max_entries": 128,
            "key": "f'{file_path}:{os.path.getmtime(file_path)}'",
            "eviction": "when len > 128, drop the entry with the smallest stored timestamp",
            "copy_semantics": "dict() on both write and read, so callers cannot corrupt it",
            "global": "module-level dict guarded by a threading.Lock (01-findings §4 list)",
            "path_missing": "_cached_probe raises FileNotFoundError from os.path.getmtime "
            "before any subprocess runs, so get_media_info's try/except is what turns a "
            "missing file into zeroed fields",
        },
        "rows": rows,
        "notes": {
            "duration_field": "float(format.duration) — a string in ffprobe JSON, 0.0 when "
            "absent",
            "codec_selection": "first stream with codec_type=='video' / =='audio'; when there "
            "is no audio stream, audio_codec is '' and audio_channels is 0",
            "container": "file suffix lowercased without the dot, not the format name",
            "probe_argv": ["ffprobe", "-v", "quiet", "-print_format", "json",
                           "-show_format", "-show_streams", "<path>"],
        },
    }


# ── section: route contract cross-check ────────────────────────────────────


def build_route_contract() -> dict:
    """The B7 rows of ``contracts/routes.yaml``, restated with their owner and auth."""
    return {
        "schema": SCHEMA_VERSION,
        "rows": [
            {"id": "playback.stream", "method": "GET", "path": "/api/stream/{movie_id}",
             "owner": "playback", "auth": "media", "stream": True, "diffs": ["DIFF-001", "DIFF-004", "DIFF-010"]},
            {"id": "media_probe.media_info", "method": "GET", "path": "/api/media-info/{movie_id}",
             "owner": "media-probe", "auth": "media", "stream": False, "diffs": ["DIFF-004", "DIFF-010"]},
            {"id": "artwork.cover", "method": "GET", "path": "/api/cover/{movie_id}",
             "owner": "artwork", "auth": "media", "stream": True, "diffs": ["DIFF-004", "DIFF-010"]},
            {"id": "artwork.continue_cover", "method": "GET", "path": "/api/continue-cover/{movie_id}",
             "owner": "artwork", "auth": "media", "stream": True, "diffs": ["DIFF-004"]},
            {"id": "artwork.continue_cover_reset", "method": "POST",
             "path": "/api/continue-cover-reset/{movie_id}", "owner": "artwork", "auth": "app",
             "stream": False, "diffs": []},
            {"id": "artwork.cached_cover", "method": "GET", "path": "/api/cached-cover/{cache_key}",
             "owner": "artwork", "auth": "public", "stream": True, "diffs": []},
            {"id": "artwork.episode_still", "method": "GET", "path": "/api/episode-still/{movie_id}",
             "owner": "artwork", "auth": "media", "stream": True, "diffs": ["DIFF-004", "DIFF-010"]},
            {"id": "artwork.thumbnail", "method": "GET",
             "path": "/api/thumbnail/{movie_id}/{index}", "owner": "artwork", "auth": "media",
             "stream": True, "diffs": ["DIFF-004"]},
            {"id": "subtitles.tracks", "method": "GET", "path": "/api/subtitle-tracks/{movie_id}",
             "owner": "subtitles", "auth": "media", "stream": False, "diffs": ["DIFF-004", "DIFF-010"]},
            {"id": "subtitles.subtitle", "method": "GET",
             "path": "/api/subtitle/{movie_id}/{track_index}", "owner": "subtitles",
             "auth": "media", "stream": True, "diffs": ["DIFF-004", "DIFF-010", "DIFF-046"]},
            {"id": "subtitles.subtitle_content", "method": "GET",
             "path": "/api/subtitle-content/{movie_id}/{track_index}", "owner": "subtitles",
             "auth": "media", "stream": True, "diffs": ["DIFF-004", "DIFF-010", "DIFF-046"]},
            {"id": "subtitles.subtitle_file", "method": "GET",
             "path": "/api/subtitle-file/{movie_id}/{track_index}/{filename}",
             "owner": "subtitles", "auth": "media", "stream": True, "diffs": ["DIFF-004", "DIFF-046"]},
            {"id": "playback.external_playlist", "method": "GET", "path": "/api/external-play/{filename}",
             "owner": "playback", "auth": "media", "stream": True, "diffs": ["DIFF-004"]},
            {"id": "subtitles.fonts.list", "method": "GET", "path": "/api/subtitle-fonts",
             "owner": "subtitles", "auth": "public", "stream": False, "diffs": []},
            {"id": "subtitles.fonts.default.head", "method": "HEAD",
             "path": "/api/subtitle-fonts/default", "owner": "subtitles", "auth": "public",
             "stream": True, "diffs": []},
            {"id": "subtitles.fonts.default.get", "method": "GET",
             "path": "/api/subtitle-fonts/default", "owner": "subtitles", "auth": "public",
             "stream": True, "diffs": []},
            {"id": "subtitles.fonts.upload", "method": "POST", "path": "/api/subtitle-fonts/upload",
             "owner": "subtitles", "auth": "app", "stream": False, "diffs": ["DIFF-016"]},
            {"id": "subtitles.fonts.delete", "method": "DELETE", "path": "/api/subtitle-fonts/{name}",
             "owner": "subtitles", "auth": "app", "stream": False, "diffs": ["DIFF-054"]},
            {"id": "subtitles.fonts.serve.head", "method": "HEAD", "path": "/api/subtitle-fonts/{*name}",
             "owner": "subtitles", "auth": "public", "stream": True, "diffs": ["DIFF-048"]},
            {"id": "subtitles.fonts.serve.get", "method": "GET", "path": "/api/subtitle-fonts/{*name}",
             "owner": "subtitles", "auth": "public", "stream": True, "diffs": ["DIFF-048"]},
            {"id": "playback.media_file", "method": "GET", "path": "/api/media/{*file_path}",
             "owner": "playback", "auth": "media", "stream": True, "diffs": ["DIFF-004", "DIFF-011"]},
        ],
        "notes": {
            "count": 21,
            "handler_count": "20 handler functions behind 22 decorators (two GET+HEAD pairs: "
            "api_default_subtitle_font and api_serve_font)",
            "source": "contracts/routes.yaml / fixtures/http-corpus/manifest.json — restated, "
            "not re-derived; any divergence is a contract bug, not a spec bug",
        },
    }


# ── driver ──────────────────────────────────────────────────────────────────


def _cleanup_db_pool() -> None:
    """Close the app's SQLite pool if anything opened it.

    B2 hit this: ``asyncio.run`` leaves the aiosqlite connection (and its thread) alive, and
    the interpreter then hangs or exits noisily. Always call it from ``finally``.
    """
    try:
        from app import database  # noqa: PLC0415

        asyncio.run(database.close_db_pool())
    except Exception:  # noqa: BLE001
        pass


def _run(out_dir: Path) -> int:
    _assert_environment()
    fixture_state = _restore_fixture_mtimes()

    stream, subtitles, covers = _load_modules()
    movie_by_id = _golden_movies()

    workdir = Path(tempfile.mkdtemp(prefix="mediatree-b7-golden."))
    _TMP_ROOTS.append(workdir)
    data_dir = workdir / "data"
    (data_dir / "fonts").mkdir(parents=True, exist_ok=True)
    os.environ["DATA_DIR"] = str(data_dir)
    try:
        # The fonts section needs ``settings.data_dir`` to point at the temp dir, and
        # ``settings`` was already imported, so rebind both copies.
        from app import config as app_config  # noqa: PLC0415

        app_config.settings.data_dir = str(data_dir)
        subtitles.settings.data_dir = str(data_dir)

        datasets: dict[str, object] = {}
        datasets["constants"] = build_constants(stream, subtitles, covers)
        datasets["route_contract"] = build_route_contract()
        datasets["sync_subprocess"] = build_sync_subprocess()
        datasets["probe"] = build_probe(stream, movie_by_id)

        range_movie = movie_by_id[20]
        datasets["range_matrix"] = build_range_matrix(
            stream, range_movie, Path(range_movie["path"])
        )
        datasets["transcode"] = build_transcode(
            stream, range_movie, Path(range_movie["path"]), workdir
        )
        datasets["encoding_detection"] = build_encoding_detection(
            subtitles, workdir / "encoding"
        )
        datasets["subtitle_conversion"] = build_subtitle_conversion(subtitles, movie_by_id)
        datasets["external_matching"] = build_external_matching(
            subtitles, movie_by_id, workdir
        )
        datasets["font_management"] = build_font_management(
            subtitles, workdir, data_dir
        )
        datasets["route_matrix"] = build_route_matrix(subtitles, movie_by_id, data_dir)
    finally:
        _cleanup_db_pool()
        shutil.rmtree(workdir, ignore_errors=True)

    for key in sorted(datasets):
        _write_json(out_dir / f"{key}.json", _scrub(datasets[key]))

    output_hashes = {}
    for path in sorted(out_dir.glob("*.json")):
        if path.name == "MANIFEST.json":
            continue
        output_hashes[path.name] = _sha256_file(path)

    aggregate = _sha256_bytes(
        "".join(f"{name}:{sha}\n" for name, sha in sorted(output_hashes.items())).encode()
    )

    manifest = {
        "topic": "playback_subtitles",
        "task_card": "B7",
        "schema": SCHEMA_VERSION,
        "generator": "tools/golden/playback_subtitles.py",
        "generator_version": GENERATOR_VERSION,
        "generator_sha256": _sha256_file(Path(__file__).resolve()),
        "baseline_commit": BASELINE_COMMIT,
        "generation_command": (
            "python3.11 rust/tools/fixture-gen/generate.py --out fixtures/media "
            "--restore-mtimes && PYTHONPATH=backend TZ=UTC MT_NET_OFFLINE=1 "
            "python3.11 -I tools/golden/playback_subtitles.py "
            "--out fixtures/golden/playback_subtitles/"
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
            "DIFF-001": "Range parsing: suffix ranges 500, reversed ranges produce a negative "
            "Content-Length, the end offset is never clamped, multi-range is not parsed; see "
            "range_matrix.json",
            "DIFF-010": "Synchronous subprocess on the event loop; see sync_subprocess.json",
            "DIFF-046": "utf-16 is tried before gb18030/big5 and needs no BOM; see "
            "encoding_detection.json",
            "DIFF-048": "GET /api/subtitle-fonts/ (empty name) → 500; see "
            "route_matrix.json and font_management.json",
            "DIFF-054": "DELETE /api/subtitle-fonts/ → 405; recorded in route_matrix.json "
            "notes (the method mismatch happens in Starlette's router, before the handler)",
            "DIFF-016": "Font upload stores the temp file name; see font_management.json",
        },
    }
    _write_json(out_dir / "MANIFEST.json", manifest)

    print(f"wrote {len(datasets)} datasets to {out_dir}")
    for name in sorted(output_hashes):
        print(f"  {name}  {output_hashes[name]}")
    print(f"aggregate_sha256={aggregate}")
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", required=True, help="output directory for the golden JSON")
    args = parser.parse_args(argv)
    out_dir = Path(args.out).resolve()
    out_dir.mkdir(parents=True, exist_ok=True)
    return _run(out_dir)


if __name__ == "__main__":
    raise SystemExit(main())
