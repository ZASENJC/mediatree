"""B3c. Capture manual metadata and artwork operations on the frozen ASGI app.

TZ=UTC MT_NET_OFFLINE=1 python3.11 -I tools/golden/metadata_manual.py \
    --out fixtures/golden/metadata_manual/

Each dataset starts from a fresh copy of golden.db with common and per-dataset
SQL from setup.json. Within a dataset requests run in the listed order. SQLite
TEXT stays TEXT, including serialized JSON. Large strings shared among rows
are stored verbatim in text_values.json under their UTF-8 SHA-256.
"""

from __future__ import annotations

import argparse
import asyncio
import hashlib
import json
import logging
import os
import secrets
import shutil
import sqlite3
import subprocess
import sys
import tempfile
from collections.abc import Callable
from contextlib import chdir
from importlib.metadata import version
from pathlib import Path
from typing import Any
from unittest.mock import AsyncMock, patch

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
import python_source  # noqa: E402

ROOT = Path(__file__).resolve().parents[2]
TOOLS = ROOT / "tools/golden"
UPSTREAM = ROOT / "fixtures/upstream"
GOLDEN_DB = ROOT / "fixtures/db/golden.db"
BASELINE = "7975fff6be395f3505728a189ac67b1c86ff1b74"
COMMAND = "TZ=UTC MT_NET_OFFLINE=1 python3.11 -I tools/golden/metadata_manual.py --out fixtures/golden/metadata_manual/"
LIB = "fixtures/media"
DISABLED = "fixtures/disabled"
FOLDER = "Anime/Movie [tmdbid=603]"
MOVIE_PATH = f"{LIB}/{FOLDER}/Movie [tmdbid=603].mkv"
RECURSIVE = f"{FOLDER}/Parts"
A = f"{RECURSIVE}/A [tmdbid=603]"
B = f"{RECURSIVE}/B"
MAIN_A = f"{LIB}/{A}/part-a.mkv"
MAIN_B = f"{LIB}/{B}/part-b.mkv"
SPECIAL_PATH = f"{LIB}/{FOLDER}/sp/bonus.mkv"
QUERY_PATH = f"{LIB}/Edge Cases/单视频目录/单视频.mkv"
ZERO_PARENT = "TV [tmdbid=tv:1399]"
ZERO_FOLDERS = {kind: f"{ZERO_PARENT}/{kind}/Season 0" for kind in ("movie", "manual", "apply")}
SEASON_ZERO_HIT = "GET https://api.themoviedb.org/3/tv/1399/season/0?language=zh-CN"
METADATA_PATHS = [MOVIE_PATH, MAIN_A, MAIN_B]
ARTWORK_PATHS = [*METADATA_PATHS, SPECIAL_PATH]
FOLDER_BODY = {"media_root": LIB, "folder": FOLDER}
POSTER = "https://image.tmdb.org/t/p/w500/eMurN09rDC2qeEv3npkUbcJfIXN.jpg"
WIDE_IMAGE = "https://image.tmdb.org/t/p/w1280/tlm8UkiQsitc8rSuIAscQDCnP8d.jpg"
# An ordinary allowed source with an actual recorded HTTP 404.
MISSING_ART = "https://www.javdatabase.com/movies/zzzz-999/"
SETUP_FILE = ROOT / "fixtures/golden/metadata_manual/setup.json"
SEARCH_REQUEST = "GET https://api.themoviedb.org/3/search/movie?language=zh-CN&query=The%20Matrix"
DETAIL_REQUEST = (
    "GET https://api.themoviedb.org/3/movie/603?append_to_response="
    "credits%2Cexternal_ids%2Ckeywords%2Crelease_dates%2Ccontent_ratings&language=zh-CN"
)
PACKAGES = ("aiosqlite", "fastapi", "httpx", "Pillow", "pydantic", "pydantic-settings", "python-multipart", "starlette")
Json = dict[str, Any]


def sha(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def image_key(data: bytes) -> str:
    return hashlib.md5(data).hexdigest()[:16]


def check(condition: bool, message: str) -> None:
    if not condition:
        raise RuntimeError(message)


def offline_audit(event: str, args: tuple) -> None:
    # getaddrinfo/gethostbyname can use the OS resolver without socket.connect.
    if event in {
        "socket.getaddrinfo",
        "socket.gethostbyname",
        "socket.gethostbyaddr",
        "socket.getnameinfo",
        "socket.connect",
        "socket.sendto",
        "socket.sendmsg",
    }:
        # Frozen scrapers catch Exception and sometimes translate it to an empty result.
        # A process-level network violation must still abort the generator.
        raise SystemExit(f"Offline guard blocked {event}")


def prepare_db(directory: Path, setup: Json) -> None:
    directory.mkdir()
    dest = directory / "browser.db"
    shutil.copyfile(GOLDEN_DB, dest)
    with sqlite3.connect(dest) as db:
        for sql, args in [*setup["sql_in_order"], *setup["dataset_sql"].get(directory.name, [])]:
            db.execute(sql, args)
        check(
            db.execute("SELECT count(*) FROM movies WHERE path=?", (MOVIE_PATH,)).fetchone() == (1,),
            "golden.db must contain the Matrix fixture",
        )


def file_state(directory: Path) -> Json:
    from PIL import Image

    files = {}
    for path in sorted((directory / "covers").glob("*")):
        with Image.open(path) as image:
            files[str(path.relative_to(directory))] = {
                "key": path.stem,
                "format": image.format,
                "width": image.width,
                "height": image.height,
            }
    return files


class Observer:
    def __init__(
        self,
        db: sqlite3.Connection,
        directory: Path,
        client: Any,
        tape: Any,
        upload: Any,
        text_values: dict[str, str],
        paths: list[str],
    ) -> None:
        self.db = db
        self.directory = directory
        self.client = client
        self.tape = tape
        self.upload = upload
        self.text_values = text_values
        self.artwork_paths = paths
        self.steps: list[Json] = []
        self.dates = {
            row[0]
            for row in db.execute(
                "SELECT created_at FROM movies UNION SELECT updated_at FROM movies "
                "UNION SELECT fetched_at FROM scraper_cache"
            )
        }
        self.movie_ids = dict(db.execute("SELECT path,id FROM movies"))

    def movie_url(self, endpoint: str, path: str = MOVIE_PATH) -> str:
        return f"/api/movies/{self.movie_ids[path]}/{endpoint}"

    def normalize(self, value: Any, column: str = "") -> Any:
        if isinstance(value, str):
            if column in {"created_at", "updated_at", "fetched_at"} and value not in self.dates:
                return "<now>"
            if value.startswith(str(self.directory) + "/"):
                return "<data_dir>/" + value[len(str(self.directory)) + 1 :]
        return value

    def rows(self, table: str) -> Json:
        records = {}
        for row in self.db.execute(f"SELECT * FROM {table}"):
            key = row["path"] if table == "movies" else f"{row['source']}/{row['query']}"
            records[key] = {field: self.normalize(value, field) for field, value in dict(row).items()}
        return records

    def literal(self, value: Any) -> Any:
        if isinstance(value, str) and len(value.encode()) > 4096:
            key = sha(value.encode())
            self.text_values[key] = value
            return {"text_sha256": key}
        return value

    def delta(self, before: Json, after: Json) -> Json:
        changes = {}
        for key in sorted(before.keys() | after.keys()):
            old, new = before.get(key), after.get(key)
            if old == new:
                continue
            if old is None or new is None:
                changes[key] = {
                    "inserted" if old is None else "deleted": {
                        k: self.literal(v) for k, v in (new if old is None else old).items()
                    }
                }
            else:
                changes[key] = {
                    k: {"before": self.literal(old[k]), "after": self.literal(v)} for k, v in new.items() if old[k] != v
                }
        return changes

    async def case(
        self,
        name: str,
        url: str,
        *,
        body: Json | list | None = None,
        wire: Json | None = None,
        method: str = "POST",
        status: int = 200,
        changed: tuple | list = (),
        hits: tuple = (),
        upload: bool = False,
        direct: bool = False,
    ) -> Any:
        movies, cache, files = self.rows("movies"), self.rows("scraper_cache"), file_state(self.directory)
        h, m = len(self.tape.hits), len(self.tape.misses)
        request: Json = {"method": method, "path": url, **(wire or {})}
        kwargs = dict(wire or {})
        if body is not None:
            request["json"] = body
            kwargs["json"] = body
        if upload:
            request["multipart"] = {
                "file": {
                    "filename": "landscape.jpg",
                    "type": self.upload.content_type,
                    "body_path": f"fixtures/upstream/{self.upload.body_path}",
                    "sha256": sha(self.upload.body),
                }
            }
            kwargs["files"] = {"file": ("landscape.jpg", self.upload.body, self.upload.content_type)}
        if direct:
            from app.main import api_movie_change_cover

            movie_id = self.movie_ids[MOVIE_PATH]
            request = {
                "handler": "app.main.api_movie_change_cover",
                "args": {"movie_id": movie_id, "data": body, "file": None},
            }
            payload = await api_movie_change_cover(movie_id, body, file=None)
            response = {"return": {k: self.normalize(v) for k, v in payload.items()}}
        else:
            res = await self.client.request(method, url, **kwargs)
            check(res.status_code == status, f"{name}: expected {status}, got {res.status_code}: {res.text[:200]}")
            content_type = res.headers["content-type"]
            is_json = content_type.partition(";")[0] == "application/json"
            payload = res.json() if is_json else res.text
            response = {"status": res.status_code, "content_type": content_type, "json" if is_json else "text": payload}
        after = self.rows("movies")
        rows = self.delta(movies, after)
        check(set(rows) == set(changed), f"{name}: changed movie paths {list(rows)}, expected {changed}")
        used = self.tape.hits[h:]
        check(not self.tape.misses[m:], f"{name}: unrecorded requests {self.tape.misses[m:]}")
        check(all(key in used for key in hits), f"{name}: missing expected hits {hits}, observed {used}")
        self.steps.append(
            {
                "case": name,
                "entry": "handler" if direct else "asgi",
                "request": request,
                "response": response,
                "upstream_hits": used,
                "upstream_misses": self.tape.misses[m:],
                "movie_delta_by_path": rows,
                "scraper_cache_delta": self.delta(cache, self.rows("scraper_cache")),
                "files_before": files,
                "files_after": file_state(self.directory),
                "artwork_after_by_path": {
                    path: {k: after[path][k] for k in ("content_role", "cover_local", "cover_remote", "fanart_local")}
                    for path in self.artwork_paths
                },
            }
        )
        return payload

    def assert_cover(
        self,
        paths: list[str],
        local: str | None,
        remote: str | None,
        key: str | None = None,
        size: tuple[int, int] | None = None,
    ) -> None:
        after = self.rows("movies")
        for path in paths:
            check(
                (after[path]["cover_local"], after[path]["cover_remote"]) == (local, remote),
                f"{path}: unexpected stored cover representation",
            )
        if key is not None:
            file = file_state(self.directory).get(f"covers/{key}.jpg")
            if size is None:
                check(file is None, f"unexpected cached file {key}")
            else:
                check(
                    file is not None and (file["format"], file["width"], file["height"]) == ("JPEG", *size),
                    f"{key}: unexpected cached file {file}",
                )


async def movie_rescrape(o: Observer) -> None:
    await o.case("movie_rescrape_missing", "/api/movies/999999/rescrape", status=400)
    await o.case("movie_rescrape_special", o.movie_url("rescrape", SPECIAL_PATH), status=400)
    await o.case(
        "movie_rescrape_exact_id",
        o.movie_url("rescrape"),
        changed=METADATA_PATHS,
        hits=(DETAIL_REQUEST, "GET " + POSTER),
    )


async def movie_manual(o: Observer) -> None:
    url = o.movie_url("manual-scrape")
    await o.case("movie_manual_missing_input", url, body={}, status=400)
    await o.case(
        "movie_manual_special",
        o.movie_url("manual-scrape", SPECIAL_PATH),
        body={"scraper": "tmdb_movie", "source_id": "603"},
        status=400,
    )
    await o.case(
        "movie_manual_detail_not_found", url, body={"scraper": "tmdb_movie", "source_id": "999999999"}, status=400
    )
    await o.case(
        "movie_manual_explicit_id",
        url,
        body={"scraper": "tmdb_movie", "source_id": "603", "media_type": "tv"},
        changed=METADATA_PATHS,
        hits=(DETAIL_REQUEST, "GET " + POSTER),
    )
    await o.case(
        "movie_manual_keyword",
        o.movie_url("manual-scrape", QUERY_PATH),
        body={"query": "The Matrix", "scraper": "tmdb_movie"},
        changed=[QUERY_PATH],
        hits=(SEARCH_REQUEST, DETAIL_REQUEST),
    )
    check("GET " + POSTER not in o.steps[-1]["upstream_hits"], "must reuse the existing compressed cover")


async def folder_rescrape(o: Observer) -> None:
    url = "/api/rescrape-folder"
    await o.case("folder_rescrape_missing_folder", url, body={"media_root": LIB}, status=400)
    await o.case("folder_rescrape_missing_root", url, body={"folder": FOLDER}, status=400)
    await o.case(
        "folder_rescrape_unknown_library", url, body={**FOLDER_BODY, "media_root": "fixtures/unknown"}, status=404
    )
    await o.case("folder_rescrape_disabled_library", url, body={**FOLDER_BODY, "media_root": DISABLED}, status=400)
    await o.case("folder_rescrape_empty", url, body={**FOLDER_BODY, "folder": "Empty"}, status=400)
    await o.case(
        "folder_rescrape_exact", url, body=FOLDER_BODY, changed=METADATA_PATHS, hits=(DETAIL_REQUEST, "GET " + POSTER)
    )


async def folder_recursive(o: Observer) -> None:
    await o.case(
        "folder_rescrape_representative_and_sibling",
        "/api/rescrape-folder",
        body={**FOLDER_BODY, "folder": RECURSIVE},
        changed=[MAIN_A, MAIN_B],
        hits=(DETAIL_REQUEST,),
    )


async def folder_manual(o: Observer) -> None:
    url = "/api/rescrape-folder-manual"
    await o.case("folder_manual_missing_query", url, body=FOLDER_BODY, status=400)
    await o.case(
        "folder_manual_only_specials",
        url,
        body={**FOLDER_BODY, "folder": FOLDER + "/sp", "query": "The Matrix"},
        status=400,
    )
    await o.case(
        "folder_manual_query",
        url,
        body={**FOLDER_BODY, "query": "The Matrix", "scraper": "tmdb_movie"},
        changed=METADATA_PATHS,
        hits=(DETAIL_REQUEST, "GET " + POSTER),
    )


async def search_apply(o: Observer) -> None:
    search, apply = "/api/search-scrape", "/api/apply-folder-scrape"
    await o.case("search_missing_query", search, body={}, status=400)
    await o.case(
        "search_unavailable_library_scraper",
        search,
        body={"query": "The Matrix", "media_root": LIB, "scraper": "javdatabase"},
        status=400,
    )
    query = {"query": "The Matrix", "media_root": LIB, "scraper": "tmdb_movie"}
    results = await o.case("search_movie_candidates", search, body=query, hits=(SEARCH_REQUEST,))
    repeated = await o.case("search_from_warm_cache", search, body=query)
    check(repeated == results and not o.steps[-1]["upstream_hits"], "second search must consume cache")
    candidate = next(item for item in results["results"] if str(item["source_id"]) == "603")
    await o.case("apply_missing_source_id", apply, body=FOLDER_BODY, status=400)
    await o.case("apply_null_source_id", apply, body={**FOLDER_BODY, "source": "none", "source_id": None}, status=400)
    await o.case("apply_detail_not_found", apply, body={**FOLDER_BODY, "source_id": "999999999"}, status=400)
    await o.case(
        "apply_selected_search_result",
        apply,
        body={**FOLDER_BODY, **{k: candidate[k] for k in ("source_id", "source", "media_type")}},
        changed=METADATA_PATHS,
        hits=(DETAIL_REQUEST, "GET " + POSTER),
    )
    o.assert_cover(METADATA_PATHS, image_key(POSTER.encode()), POSTER, image_key(POSTER.encode()), (500, 750))


async def backdrops(o: Observer) -> None:
    url = "/api/search-backdrops"
    await o.case("backdrop_search_body_required", url, status=422)
    await o.case("backdrop_search_empty", url, body={"results": []})
    result = {"source": "tmdb", "source_id": "603", "media_type": "movie", "poster_url": POSTER}
    payload = await o.case(
        "backdrop_search_deduplicates",
        url,
        body={"results": [result, result, {}, {**result, "source_id": "999999999", "poster_url": None}]},
    )
    options = payload["backdrops"]
    check(
        len(options) == 2 and options[0]["backdrop_url"] and options[1]["backdrop_url"] is None,
        "expected a real backdrop and the retained empty lookup result",
    )
    update = "/api/folder/backdrop"
    await o.case("folder_backdrop_missing_url", update, body=FOLDER_BODY, status=400)
    await o.case(
        "folder_backdrop_select", update, body={**FOLDER_BODY, "url": options[0]["backdrop_url"]}, changed=ARTWORK_PATHS
    )


async def alternatives(o: Observer) -> None:
    await o.case("alternative_covers_missing_movie", "/api/movies/999999/alternative-covers", method="GET", status=404)
    result = await o.case(
        "alternative_covers_recorded",
        o.movie_url("alternative-covers"),
        method="GET",
        hits=("GET https://api.themoviedb.org/3/movie/603/images?include_image_language=zh%2Cen%2Cnull",),
    )
    check(result["covers"][-1] == {"source": "current", "url": WIDE_IMAGE}, "expected current cover last")


async def movie_cover(o: Observer) -> None:
    url = o.movie_url("cover")
    await o.case("movie_cover_missing_movie", "/api/movies/999999/cover", body={"url": WIDE_IMAGE}, status=404)
    await o.case("movie_cover_json_url", url, body={"url": WIDE_IMAGE}, status=400)
    await o.case("movie_cover_multipart", url, upload=True, changed=[MOVIE_PATH])
    key = image_key(o.upload.body)
    o.assert_cover([MOVIE_PATH], key, None, key, (1280, 720))
    await o.case(
        "metadata_replace_uploaded_cover",
        "/api/apply-folder-scrape",
        body={**FOLDER_BODY, "source_id": "603"},
        changed=METADATA_PATHS,
        hits=(DETAIL_REQUEST, "GET " + POSTER),
    )
    key = image_key(POSTER.encode())
    o.assert_cover(METADATA_PATHS, key, POSTER, key, (500, 750))


async def direct_movie_cover(o: Observer) -> None:
    for name, url, size in [
        ("handler_url_downloaded", WIDE_IMAGE, (500, 281)),
        ("handler_url_download_failed", MISSING_ART, None),
    ]:
        key = image_key(url.encode())
        result = await o.case(name, "", direct=True, body={"url": url}, changed=[MOVIE_PATH], hits=("GET " + url,))
        stored = f"<data_dir>/covers/{key}.jpg" if size else ""
        o.assert_cover([MOVIE_PATH], stored, url, key, size)
        check(
            o.normalize(result["cover_local"]) == (stored if size else None),
            "handler return and raw database differ for an unsuccessful download",
        )


async def folder_cover(o: Observer) -> None:
    url = "/api/folder/cover"
    await o.case("folder_cover_missing_url", url, body=FOLDER_BODY, status=400)
    for name, source, size in [
        ("folder_cover_downloaded", WIDE_IMAGE, (500, 281)),
        ("folder_cover_download_failed", MISSING_ART, None),
    ]:
        await o.case(name, url, body={**FOLDER_BODY, "url": source}, changed=ARTWORK_PATHS, hits=("GET " + source,))
        key = image_key(source.encode())
        o.assert_cover(ARTWORK_PATHS, key, source, key, size)


async def empty_folder(o: Observer) -> None:
    target = {"media_root": LIB, "folder": "Empty"}
    result = await o.case(
        "apply_zero_rows",
        "/api/apply-folder-scrape",
        body={**target, "source_id": 603},
        hits=(DETAIL_REQUEST, "GET " + POSTER),
    )
    check(result["affected"] == 0, "successful empty-folder apply should report 0 rows")
    await o.case(
        "folder_cover_zero_rows", "/api/folder/cover", body={**target, "url": WIDE_IMAGE}, hits=("GET " + WIDE_IMAGE,)
    )
    await o.case("folder_backdrop_zero_rows", "/api/folder/backdrop", body={**target, "url": WIDE_IMAGE})


async def season_zero(o: Observer) -> None:
    detail = DETAIL_REQUEST.replace("/movie/603?", "/tv/1399?")
    for kind, folder in ZERO_FOLDERS.items():
        path = f"{LIB}/{folder}/Bonus.mkv"
        if kind == "movie":
            url = o.movie_url("manual-scrape", path)
            body = {"source_id": "1399", "scraper": "tmdb_tv"}
        elif kind == "manual":
            url = "/api/rescrape-folder-manual"
            body = {"media_root": LIB, "folder": folder, "query": ZERO_PARENT, "scraper": "tmdb_tv"}
        else:
            url = "/api/apply-folder-scrape"
            body = {"media_root": LIB, "folder": folder, "source_id": "1399", "media_type": "tv"}
        await o.case(f"season_zero_{kind}", url, body=body, changed=[path], hits=(detail,))
        looked_up = SEASON_ZERO_HIT in o.steps[-1]["upstream_hits"]
        check(looked_up == (kind == "movie"), f"unexpected season 0 lookup in {kind}")


async def manual_chain(o: Observer) -> None:
    await o.case("none_auto_rescrape", o.movie_url("rescrape"), status=400)
    failed = await o.case(
        "auto_explicit_id",
        o.movie_url("manual-scrape"),
        status=400,
        body={"query": "The Matrix", "source_id": "603", "scraper": "auto"},
    )
    check(failed == {"detail": "Failed to fetch detail from auto"}, "explicit ID must finish in detail branch")
    movie = await o.case(
        "none_movie_keyword",
        o.movie_url("manual-scrape", QUERY_PATH),
        body={"query": "The Matrix"},
        changed=[QUERY_PATH],
        hits=(DETAIL_REQUEST,),
    )
    folder = await o.case(
        "none_folder_keyword",
        "/api/rescrape-folder-manual",
        body={**FOLDER_BODY, "query": "The Matrix"},
        changed=METADATA_PATHS,
        hits=(DETAIL_REQUEST,),
    )
    check(movie == folder == {"ok": True, "source": "tmdb_movie", "title": "黑客帝国"}, "none keyword fallback")


async def keyword_aliases(o: Observer) -> None:
    from app import scanner

    title = {"title": "Offline title match"}
    cases = [
        (o.movie_url("manual-scrape", QUERY_PATH), {}, [QUERY_PATH], [title], ["tv"]),
        ("/api/rescrape-folder-manual", FOLDER_BODY, METADATA_PATHS, [None, title], ["tv", "movie"]),
    ]
    for url, fields, paths, answers, types in cases:
        with (
            patch.object(scanner, "get_scraper") as source,
            patch.object(scanner, "tmdb_title_search", side_effect=answers) as lookup,
        ):
            source.return_value.full_scrape = AsyncMock(return_value=None)
            result = await o.case(
                f"keyword_alias_{types[-1]}", url, body={**fields, "query": "The Matrix"}, changed=paths
            )
            source.assert_called_once_with("bangumi")
            source.return_value.full_scrape.assert_awaited_once()
        calls = [call.args for call in lookup.await_args_list]
        check([args[-1] for args in calls] == types and result["source"] == f"tmdb_{types[-1]}_search", url)
        o.steps[-1]["stub_title_search_args"] = calls


async def detail_projection(o: Observer) -> None:
    for name, path, expected in [("cache_only", MAIN_A, POSTER), ("special_stored_tmdb", SPECIAL_PATH, WIDE_IMAGE)]:
        result = await o.case(name, o.movie_url("alternative-covers", path), method="GET")
        check(result == {"covers": [{"url": expected, "source": "current"}]}, name)
        check(not o.steps[-1]["upstream_hits"], f"{name}: unexpected image lookup")


async def http_errors(o: Observer) -> None:
    backdrops = "/api/search-backdrops"
    samples = [
        ("missing", backdrops, {}, 422),
        ("wrong_top_level", backdrops, {"body": []}, 422),
        ("json_syntax", backdrops, {"wire": {"content": "{", "headers": {"content-type": "application/json"}}}, 422),
        ("form_before_id", "/api/movies/999999/cover", {"wire": {"files": {"data": (None, "{}")}}}, 422),
        ("empty_upload", o.movie_url("cover"), {"wire": {"files": {"file": ("empty.jpg", "", "image/jpeg")}}}, 500),
        ("wrong_backdrop_item", backdrops, {"body": {"results": [1]}}, 500),
        ("wrong_scraper_type", "/api/search-scrape", {"body": {"query": "The Matrix", "scraper": 1}}, 500),
    ]
    for name, url, kwargs, status in samples:
        result = await o.case(name, url, status=status, **kwargs)
        if status == 500:
            check(result == "Internal Server Error", f"{name}: unexpected error text")


async def recursive_failure(o: Observer) -> None:
    from app import scanner

    apply = scanner._apply_scraped_data
    failures = []

    async def apply_to_folder(folder: str, *args: Any, **kwargs: Any) -> int:
        if folder == B:
            failures.append(folder)
            raise RuntimeError("offline sibling write unavailable")
        return await apply(folder, *args, **kwargs)

    with patch.object(scanner, "_apply_scraped_data", apply_to_folder):
        result = await o.case(
            "sibling_write_unavailable",
            "/api/rescrape-folder",
            changed=[MAIN_A, f"{LIB}/{RECURSIVE}/C/part-c.mkv"],
            body={**FOLDER_BODY, "folder": RECURSIVE},
            hits=(DETAIL_REQUEST,),
        )
    check(failures == [B] and result["rescraped"] == result["total"] == 3, "partial failure count")
    o.steps[-1]["stub_failed_folders"] = failures


async def literal_folder(o: Observer) -> None:
    from app.database import get_db

    folder = "Season_1"
    paths = [f"{LIB}/{folder}/Film.mkv", f"{LIB}/{folder}/Bonus/Film.mkv"]
    body = {"folder": folder, "media_root": LIB, "url": WIDE_IMAGE}
    db = await get_db()
    for kind in ("cover", "backdrop"):
        statements: list[str] = []
        await db.set_trace_callback(statements.append)
        try:
            result = await o.case(f"literal_name_{kind}", f"/api/folder/{kind}", body=body, changed=paths)
        finally:
            await db.set_trace_callback(None)
        updates = [s for s in statements if s.lstrip().upper().startswith("UPDATE MOVIES ")]
        check(len(updates) == 1 and result == {"ok": True}, f"{kind}: expected one committed folder update")
        predicate = updates[0].split("WHERE ", 1)[1].strip()
        o.steps[-1]["frozen_sql_predicate"] = predicate
        # Project the captured predicate onto an ordinary catalogue row without storing or modifying it.
        virtual_folder = "Season 1/Bonus"
        scope_query = (
            f"WITH row(folder_levels,media_root) AS (VALUES (?,?)) SELECT EXISTS(SELECT 1 FROM row WHERE {predicate})"
        )
        selected = o.db.execute(scope_query, (virtual_folder, LIB)).fetchone()[0]
        check(selected == 1, f"{kind}: frozen scope projection changed")
        o.steps[-1]["read_only_projection_by_path"] = {f"{LIB}/{virtual_folder}/Film.mkv": bool(selected)}
    o.assert_cover(paths, image_key(WIDE_IMAGE.encode()), WIDE_IMAGE)
    check(all(o.rows("movies")[path]["fanart_local"] == WIDE_IMAGE for path in paths), "missing backdrop")


DATASETS = (
    manual_chain,
    keyword_aliases,
    detail_projection,
    http_errors,
    recursive_failure,
    literal_folder,
    movie_rescrape,
    movie_manual,
    folder_rescrape,
    folder_recursive,
    folder_manual,
    search_apply,
    backdrops,
    alternatives,
    movie_cover,
    direct_movie_cover,
    folder_cover,
    empty_folder,
    season_zero,
)


async def run_dataset(
    suite: Callable, parent: Path, client: Any, tape: Any, upload: Any, text_values: dict[str, str], setup: Json
) -> list[Json]:
    from app.config import settings
    from app.database import close_db_pool

    directory = parent / suite.__name__
    prepare_db(directory, setup)
    settings.data_dir = str(directory)
    with sqlite3.connect(directory / "browser.db") as db:
        db.row_factory = sqlite3.Row
        paths = setup["dataset_observed_paths"].get(suite.__name__, setup["observed_paths"])
        observer = Observer(db, directory, client, tape, upload, text_values, paths)
        try:
            await suite(observer)
            return observer.steps
        finally:
            await close_db_pool()


def input_hashes() -> dict[str, str]:
    source = python_source.root()
    tape_file = UPSTREAM / "tape.jsonl"
    # Tape reads and validates every referenced body, not just the hits.
    paths = {UPSTREAM / json.loads(line)["body_path"] for line in tape_file.read_text().splitlines() if line.strip()}
    paths.update([GOLDEN_DB, SETUP_FILE, tape_file, Path(__file__).resolve(), TOOLS / "upstream_replay.py"])
    for name, module in tuple(sys.modules.items()):
        if name.startswith("app.") and getattr(module, "__file__", None):
            paths.add(Path(module.__file__).resolve())
    for name in ("plugin.json", "plugin.py"):
        paths.update((source / "backend/app/builtin_plugins/scrapers").glob(f"*/{name}"))
    relative = {p.relative_to(source if p.is_relative_to(source) else ROOT).as_posix(): p for p in paths}
    return {name: sha(p.read_bytes()) for name, p in sorted(relative.items())}


async def generate(temp: Path, setup: Json) -> tuple[Json, Json]:
    import httpx
    import upstream_replay as replay
    from pydantic_settings import DotEnvSettingsSource

    # The audit hook aborts any native network access outside replay.
    tape = replay.Tape(UPSTREAM)
    replay.install_on_httpx(tape, allow_live=False)
    # Do not read a developer's .env when app.config constructs its singleton.
    with patch.object(DotEnvSettingsSource, "_read_env_files", return_value={}):
        from app.main import app
    upload = next(record for record in tape.capability("image_cdn") if record.url == WIDE_IMAGE)
    datasets: Json = {}
    text_values: dict[str, str] = {}
    async with httpx.AsyncClient(
        transport=httpx.ASGITransport(app=app, raise_app_exceptions=False), base_url="http://asgi.test", trust_env=False
    ) as client:
        login = await client.post(
            "/api/auth/setup", json={"username": "fixture-admin", "password": secrets.token_urlsafe(24)}
        )
        login.raise_for_status()
        client.headers["Authorization"] = "Bearer " + login.json()["token"]
        for suite in DATASETS:
            datasets[suite.__name__] = await run_dataset(suite, temp, client, tape, upload, text_values, setup)
    datasets["text_values"] = text_values
    manifest = {
        "topic": "metadata_manual",
        "task_card": "B3c",
        "schema": "mediatree.golden.metadata_manual/1",
        "baseline_commit": BASELINE,
        "generation_command": COMMAND,
        "input_sha256": input_hashes(),
        "python_version": sys.version.split()[0],
        "dependencies": {package: version(package) for package in PACKAGES},
        "case_count": sum(len(datasets[f.__name__]) for f in DATASETS),
        "upstream": {"hit_count": len(tape.hits), "miss_count": len(tape.misses)},
        "normalization": {
            "<now>": "runtime SQLite timestamps",
            "<data_dir>": "absolute temporary data directory",
            "text_sha256": "UTF-8 text stored verbatim in text_values.json",
        },
    }
    return datasets, manifest


def write_outputs(output: Path, datasets: Json, manifest: Json) -> None:
    def encode(payload: Any) -> bytes:
        return (json.dumps(payload, ensure_ascii=False, sort_keys=True, indent=2) + "\n").encode()

    outputs = {f"{name}.json": encode(data) for name, data in datasets.items()}
    outputs["setup.json"] = SETUP_FILE.read_bytes()  # Preserve the input recipe verbatim in standalone exports.
    manifest["output_sha256"] = {name: sha(data) for name, data in sorted(outputs.items())}
    outputs["MANIFEST.json"] = encode(manifest)
    for name, data in outputs.items():
        check(len(data) <= 1_000_000, f"{name} exceeds the fixture size limit")
    output.mkdir(parents=True, exist_ok=True)
    for name, data in outputs.items():
        if output / name != SETUP_FILE:
            (output / name).write_bytes(data)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", required=True, type=Path)
    output = parser.parse_args().out.resolve()
    check(sys.version_info[:2] == (3, 11) and bool(sys.flags.isolated), "use python3.11 -I")
    check(os.environ.get("TZ") == "UTC" and os.environ.get("MT_NET_OFFLINE") == "1", COMMAND)
    source = python_source.root()
    subprocess.run(["git", "-C", str(source), "diff", "--quiet", BASELINE, "--", "backend/app"], check=True)
    sys.path[:0] = [str(source / "backend")]
    sys.addaudithook(offline_audit)
    logging.disable(logging.INFO)
    with tempfile.TemporaryDirectory(prefix="metadata-manual-") as tmp, chdir(tmp):
        temp = Path(tmp).resolve()
        setup = json.loads(SETUP_FILE.read_bytes())
        check(setup["database"] == GOLDEN_DB.relative_to(ROOT).as_posix(), "unexpected base database in setup.json")
        for lib in setup["directories"]:
            Path(lib).mkdir(parents=True)
        environment = {
            "TZ": "UTC",
            "MT_NET_OFFLINE": "1",
            "DATA_DIR": str(temp / "auth"),
            "MEDIA_ROOT": setup["media_root"],
            "TMDB_ACCESS_TOKEN": "fixture-only",
            "TMDB_API_KEY": "",
            "AUTH_USER": "",
            "AUTH_PASS": "",
            "AUTH_PASSWORD_HASH": "",
            "NO_PROXY": "*",
            "SCAN_ON_STARTUP": "false",
            "FILE_WATCHER_ENABLED": "false",
        }
        with patch.dict(os.environ, environment, clear=True):
            datasets, manifest = asyncio.run(generate(temp, setup))
    write_outputs(output, datasets, manifest)
    print(f"{manifest['case_count']} cases, {manifest['upstream']}, {output}")


if __name__ == "__main__":
    main()
