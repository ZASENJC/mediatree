"""B3b: replay frozen Python writes on independent copies of the A5 database."""

from __future__ import annotations

import argparse
import asyncio
import hashlib
import json
import logging
import os
import shutil
import sqlite3
import subprocess
import sys
import tempfile
from collections.abc import Awaitable, Callable
from contextlib import closing
from pathlib import Path
from types import SimpleNamespace
from typing import Any
from unittest.mock import AsyncMock, patch

ROOT = Path(__file__).resolve().parents[2]
DB = ROOT / "fixtures/db/golden.db"
UPSTREAM = ROOT / "fixtures/upstream"
OUT = ROOT / "fixtures/golden/metadata_merge"
BASELINE = "7975fff6be395f3505728a189ac67b1c86ff1b74"
COMMAND = "TZ=UTC MT_NET_OFFLINE=1 python3.11 -I tools/golden/metadata_merge.py --out fixtures/golden/metadata_merge/"
LIB = "/media/b3b"
OTHER = "/media/b3b-other"
FOLDER = "剧场/Season 1"
COVER = "https://image.tmdb.org/t/p/w500/38mXOIoDceMzlcbuNClVnVYvSiY.jpg"
MISS = "https://image.tmdb.org/t/p/w500/b3b-unrecorded.jpg"
OLD_TIME = "2000-01-01 00:00:00"
TEXT_FIELDS = [
    "title",
    "original_title",
    "overview",
    "actress",
    "release_date",
    "javdb_url",
    "javdb_thumbnails",
    "cover_remote",
    "fanart_local",
    "tmdb_type",
    "episode_title",
    "episode_still",
    "scraper_source",
    "source_id",
    "bangumi_id",
    "javdb_id",
    "scraper_raw",
    "genre",
    "keywords",
    "studios",
    "tagline",
    "status",
    "content_rating",
]
NUMBER_FIELDS = ["duration", "javdb_score", "javdb_likes", "tmdb_id", "tmdb_season", "tmdb_episode"]
Json = dict[str, Any]


def sha(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def encode(value: Any) -> bytes:
    return (json.dumps(value, ensure_ascii=False, sort_keys=True, indent=2) + "\n").encode()


def seed(folder: str, name: str, root: str = LIB, **values: Any) -> Json:
    return {
        "path": f"{root}/{folder}/{name}.mkv",
        "folder_levels": folder,
        "media_root": root,
        "code": "B3B",
        "created_at": OLD_TIME,
        "updated_at": OLD_TIME,
        **values,
    }


def rich() -> Json:
    return {
        **{k: "旧-" + k for k in TEXT_FIELDS},
        **dict.fromkeys(NUMBER_FIELDS, 17),
        "cast": '[{"name": "旧演员"}]',
        "crew": '[{"name": "旧职员"}]',
        "episode_overview": "旧集简介",
        "episode_still_local": "/old/still.jpg",
        "cover_local": "old-key",
        "pending_review": 1,
        "review_candidates": '{"old": true}',
        "local_metadata": '{"local": true}',
        "display_title": "本地显示名",
        "clean_title": "本地片名",
        "episode_number": 88,
        "external_audio_tracks": '["track"]',
    }


def controls() -> list[Json]:
    return [
        seed(FOLDER, "E01", **rich()),
        seed(FOLDER, "E02", content_role=None),
        seed(FOLDER + "/子", "E03"),
        seed(FOLDER, "bonus", content_role="special"),
        seed("剧场/Season 2", "E01", cover_local="sibling-key"),
        seed("剧场", "parent"),
        seed(FOLDER, "E01", OTHER),
        seed("剧场外/Season 1", "E01"),
    ]


def logical(value: Any, key: str, data_dir: Path) -> Any:
    if key == "episode_still_local" and isinstance(value, str):
        return value.replace(str(data_dir) + "/", "$DATA/")
    return value


class Case:
    def __init__(self, db: Any, tape: Any, data_dir: Path, seeds: list[Json]) -> None:
        self.db, self.tape, self.data_dir = db, tape, data_dir
        self.output: Json = {"insert_into_movies": seeds, "steps": []}

    async def setup(self) -> None:
        for row in self.output["insert_into_movies"]:
            columns = ", ".join('"' + key + '"' for key in row)
            marks = ",".join("?" for _ in row)
            await self.db.execute(f"INSERT INTO movies ({columns}) VALUES ({marks})", tuple(row.values()))
        await self.db.commit()

    async def movies(self) -> Json:
        cursor = await self.db.execute("SELECT * FROM movies ORDER BY path")
        return {
            row["path"]: {k: logical(v, k, self.data_dir) for k, v in dict(row).items() if k != "path"}
            for row in await cursor.fetchall()
        }

    async def movie_id(self, path: str) -> int:
        cursor = await self.db.execute("SELECT id FROM movies WHERE path=?", (path,))
        return (await cursor.fetchone())[0]

    async def observe(self, label: str, args: Json, action: Awaitable[Any]) -> None:
        now = f"2030-01-01 00:00:{len(self.output['steps']):02d}"

        def sqlite_clock(arg: str) -> str:
            if arg != "now":
                raise ValueError(f"unexpected SQLite clock argument {arg!r}")
            return now

        await self.db.create_function("datetime", 1, sqlite_clock)
        before = await self.movies()
        hits, misses = len(self.tape.hits), len(self.tape.misses)
        result = await action
        after = await self.movies()
        if before.keys() != after.keys():
            raise AssertionError("unexpected insertion/deletion in movies")
        changes = {
            path: {k: v for k, v in row.items() if v != before[path][k]}
            for path, row in after.items()
            if row != before[path]
        }
        self.output["steps"].append(
            {
                "call": label,
                "input": args,
                "result": result,
                "sqlite_now_utc": now,
                "movies_delta_by_path": changes,
                "hits": self.tape.hits[hits:],
                "misses": self.tape.misses[misses:],
            }
        )

    async def apply(
        self, data: Json, *, replace: bool = False, folder: str = FOLDER, root: str = LIB
    ) -> None:
        from app.scanner import _apply_scraped_data

        # Nested insertion order is observable in raw/cast/crew TEXT.
        args = {
            "fields_json": json.dumps(data, ensure_ascii=False),
            "folder_levels": folder,
            "media_root": root,
            "replace": replace,
        }
        await self.observe("_apply_scraped_data", args, _apply_scraped_data(folder, data, root, replace))


async def fields(case: Case) -> None:
    full = {
        **{k: "新-" + k for k in TEXT_FIELDS},
        **dict.fromkeys(NUMBER_FIELDS, 0),
        "cast": [{"z": "李", "a": 1}],
        "crew": [{"name": "甲", "job": "导演"}],
        "studios": ["乙", "甲"],
        "source": "备用源",
        "source_id": 205,
        "backdrop_url": "远程背景",
        "cover_remote": "",
        "_raw": {"备用": 1},
    }
    await case.apply(full)
    await case.apply(
        {**dict.fromkeys(TEXT_FIELDS, ""), **dict.fromkeys(NUMBER_FIELDS), "cast": [], "crew": None}
    )
    await case.apply(
        {
            "cast": "[]",
            "studios": "不拆分",
            "_raw": {"z": "原文", "a": 0},
            "source": "回退来源",
            "source_id": 0,
            "tmdb_id": "",
            "title": " ",
        }
    )
    await case.apply({"overview": "仅概要", "cast": [], "tmdb_episode": 0}, replace=True)
    await case.apply({}, replace=True)
    await case.apply({**full, "source": "tmdb", "scraper_source": "tmdb", "tmdb_id": 603}, replace=True)
    await case.apply({"source": "bangumi", "source_id": "007", "bangumi_id": "007"})


async def movie_replay(case: Case) -> None:
    from app.scanner import apply_folder_scrape_result

    args = {
        "folder_levels": "Anime/Movie [tmdbid=603]",
        "media_root": "fixtures/media",
        "source": "tmdb",
        "source_id": "603",
        "media_type": "movie",
    }
    await case.observe("apply_folder_scrape_result", args, apply_folder_scrape_result(**args))
    step = case.output["steps"][0]
    if not step["result"].get("ok") or step["result"]["affected"] != 1 or not step["hits"]:
        raise AssertionError(f"movie detail replay failed: {step['result']} {step['misses']}")


async def artwork(case: Case) -> None:
    from PIL import Image

    await case.apply({"cover_remote": COVER})
    await case.apply({"cover_remote": COVER}, replace=True)
    await case.apply({"cover_remote": MISS})
    await case.apply({"cover_remote": MISS}, replace=True)
    await case.apply({"cover_remote": COVER}, folder="剧场/Season 7")
    await case.apply({"title": "清本地键"}, replace=True)
    files = {}
    for path in sorted((case.data_dir / "covers").glob("*.jpg")):
        with Image.open(path) as image:
            files[path.name] = {"format": image.format, "size": list(image.size)}
    case.output["covers"] = files
    if not files or not case.output["steps"][0]["hits"]:
        raise AssertionError("poster replay did not produce a cached JPEG")


async def check_delivery(case: Case, order: list[int], expected_counts: list[int]) -> None:
    """Pause local-key deliveries, then compare an ordered-write model to serial Python."""
    seeds = case.output["insert_into_movies"]
    local = {r["path"]: r.get("cover_local") for r in seeds}
    watermark = dict.fromkeys(local, 0)
    events = {}
    for number, step in enumerate(case.output["steps"], 1):
        args = step["input"]
        rows = [
            r for r in seeds if r["media_root"] == args["media_root"] and r.get("content_role") != "special"
        ]
        if step["call"] in ("api_library_clear", "api_save_library_setting"):
            for row in rows:
                local[row["path"]], watermark[row["path"]] = None, number
            continue
        url = json.loads(args["fields_json"]).get("cover_remote")
        folder = args["folder_levels"]
        targets = [
            r["path"]
            for r in rows
            if r["folder_levels"] == folder or r["folder_levels"].startswith(folder + "/")
        ]
        if args["replace"]:
            for path in targets:
                local[path], watermark[path] = None, number - 1
        if url:
            events[number] = (targets, hashlib.md5(url.encode()).hexdigest()[:16])
    if set(order) != events.keys():
        raise AssertionError("the delivery schedule must drain every event")
    writes = []
    for number in order:
        targets, key = events[number]
        accepted = [p for p in targets if number > watermark[p]]
        for path in accepted:
            local[path], watermark[path] = key, number
        writes.append(accepted)
    movies = await case.movies()
    expected = {p: movies[p]["cover_local"] for p in local}
    if local != expected or [len(paths) for paths in writes] != expected_counts:
        raise AssertionError(f"late deliveries {order}: {local} != serial Python {expected}")
    case.output.setdefault("delivery_checks", []).append(
        {
            "after_step": len(case.output["steps"]),
            "delivery_order": order,
            "accepted_paths": writes,
            "serial_python_local_by_path": expected,
        }
    )


async def artwork_delivery(case: Case) -> None:
    from app.config import settings
    from app.main import api_library_clear, api_save_library_setting

    other_season = "剧场/Season 2"
    other_cover = "https://image.tmdb.org/t/p/w500/1IBItDBkaZ1Ldru3LsNUNuWgmVS.jpg"
    with patch.object(type(settings), "get_all_media_roots", return_value=[LIB]):
        await case.apply({"cover_remote": COVER})
        args = {"media_root": LIB}
        await case.observe("api_library_clear", args, api_library_clear(args))
        await check_delivery(case, [1, 1], [0, 0])
        await case.apply({"cover_remote": COVER})
        await case.apply({}, replace=True)
        await case.apply({"cover_remote": COVER}, folder=other_season)
        await check_delivery(case, [5, 3, 1, 3], [1, 0, 0, 0])
        await case.apply({"cover_remote": COVER})
        await case.apply({"cover_remote": other_cover}, folder=other_season)
        await check_delivery(case, [7, 6, 5, 3, 1, 6], [1, 1, 0, 0, 0, 0])
        await case.apply({"cover_remote": COVER}, folder="剧场")
        await case.apply({}, replace=True)
        await check_delivery(case, [8, 8, 7, 6, 5, 3, 1], [1, 0, 0, 0, 0, 0, 0])
        args = {"media_root": LIB, "scraper": "none"}
        await case.observe("api_save_library_setting", args, api_save_library_setting(args))
        await check_delivery(case, [8, 7, 6, 5, 3, 1, 8], [0, 0, 0, 0, 0, 0, 0])
    for row in case.output["insert_into_movies"]:
        state = (await case.movies())[row["path"]]
        if (state["pending_review"], state["review_candidates"]) != (
            row["pending_review"],
            row["review_candidates"],
        ):
            raise AssertionError("frozen Python kept pending review at both clear entry points")
    case.output["approved_rust_expectations"] = {
        "DIFF-062": "第 2 步显式清库保留待审两列。第 10 步切换 none 才清两列。"
    }


async def match(case: Case, season: int, folder: str) -> None:
    from app.tmdb import match_episodes_in_folder

    await case.observe(
        "match_episodes_in_folder",
        {"series_id": "1399", "season_number": season, "folder_levels": folder, "media_root": LIB},
        match_episodes_in_folder("1399", season, folder, LIB),
    )


async def episodes(case: Case) -> None:
    from app.scraper_cache_policy import bypass_scraper_cache

    with bypass_scraper_cache():
        await match(case, 1, FOLDER)
    step = case.output["steps"][0]
    details = {
        f"GET https://api.themoviedb.org/3/tv/1399/season/1/episode/{n}?append_to_response=credits&language=zh-CN"
        for n in (1, 2, 3)
    }
    if step["result"] != 3 or not details.issubset(step["hits"]) or step["misses"]:
        raise AssertionError(
            f"episode replay: result={step['result']} hits={step['hits']} misses={step['misses']}"
        )


async def episode_offset(case: Case) -> None:
    from app.scraper_cache_policy import bypass_scraper_cache

    with bypass_scraper_cache():
        await match(case, 9, "剧场/Season 9")
        await match(case, 9, "孤立季")
    if case.output["steps"][0]["result"] != 1:
        raise AssertionError("offset branch did not match")


async def episode_edges(case: Case) -> None:
    from app import tmdb

    data = {
        "episodes": [
            {"episode_number": 1, "name": "", "overview": None, "still_path": MISS},
            {"episode_number": 1, "name": "后一个重复项"},
            {"episode_number": "2"},
        ]
    }
    credits = {"crew": [{"name": "职员"}], "cast": []}
    case.output["normalized_inputs_by_step"] = [{"season": data, "episode_detail": credits}, {"season": None}]
    with (
        patch.object(tmdb, "fetch_tv_season", AsyncMock(return_value=data)),
        patch.object(tmdb, "fetch_tv_episode", AsyncMock(return_value=credits)),
    ):
        await match(case, 1, FOLDER)
    with patch.object(tmdb, "fetch_tv_season", AsyncMock(return_value=None)):
        await match(case, 0, FOLDER)


async def episode_prefix(case: Case, *, commit_tail: bool = False) -> None:
    from app import database, tmdb

    season = {"episodes": [{"episode_number": 1, "name": "已提交"}, {}]}
    # An uncached detail commits E01's core UPDATE before credits are written.
    key = ("tmdb", "episode:1399:1:1")
    await case.db.execute("DELETE FROM scraper_cache WHERE source=? AND query=?", key)
    await database.set_scraper_cache("tmdb", "season:1399:1", season)
    paths = [row["path"] for row in case.output["insert_into_movies"]]

    async def attempt() -> Json:
        try:
            await tmdb.match_episodes_in_folder("1399", 1, FOLDER, LIB)
        except KeyError as error:
            if error.args != ("episode_number",):
                raise
        else:
            raise AssertionError("expected the second episode lookup to fail")
        read_sql = (
            'SELECT path,tmdb_episode,episode_title,"cast",crew FROM movies WHERE media_root=? ORDER BY path'
        )
        uri = (case.data_dir / "browser.db").as_uri() + "?mode=ro"
        cache_sql = "SELECT data FROM scraper_cache WHERE source=? AND query=?"
        with closing(sqlite3.connect(uri, uri=True)) as reader:
            reader.row_factory = sqlite3.Row
            committed = [dict(r) for r in reader.execute(read_sql, (LIB,))]
            detail = json.loads(reader.execute(cache_sql, key).fetchone()[0])
        if [(r["path"], r["tmdb_episode"], r["episode_title"], r["cast"], r["crew"]) for r in committed] != [
            (paths[0], 1, "已提交", "[]", "[]"),
            (paths[1], None, None, "[]", "[]"),
        ]:
            raise AssertionError(f"unexpected committed prefix: {committed}")
        writer = [dict(r) for r in await (await case.db.execute(read_sql, (LIB,))).fetchall()]
        credits = {col: json.dumps(detail[col], ensure_ascii=False) for col in ("cast", "crew")}
        if writer != [{**committed[0], **credits}, committed[1]] or not all(detail[col] for col in credits):
            raise AssertionError("writer must also see E01's recorded cast and crew")
        if commit_tail:
            await database.set_scraper_cache("b3b", "following-commit", {"ok": True})
        else:
            await case.db.rollback()
        with closing(sqlite3.connect(uri, uri=True)) as reader:
            reader.row_factory = sqlite3.Row
            after = [dict(r) for r in reader.execute(read_sql, (LIB,))]
        if after != (writer if commit_tail else committed):
            raise AssertionError("independent reader disagrees after the caller's commit or rollback")
        return {
            "error": "KeyError('episode_number')",
            "independent_reader": committed,
            "writer_at_error": writer,
        }

    await case.observe(
        "match_episodes_in_folder",
        {
            "season_cache": season,
            "detail_cache": "miss",
            "caller_after_error": "set_scraper_cache/commit" if commit_tail else "rollback",
            "series_id": "1399",
            "season_number": 1,
            "folder_levels": FOLDER,
            "media_root": LIB,
        },
        attempt(),
    )
    if len(case.output["steps"][0]["hits"]) != 1:
        raise AssertionError("expected exactly one replayed E01 detail")


async def episode_prefix_commit(case: Case) -> None:
    await episode_prefix(case, commit_tail=True)


async def credit_shapes(case: Case) -> None:
    from app import tmdb
    from app.scanner import _fetch_detail_legacy
    from app.scraper_cache_policy import bypass_scraper_cache
    from httpx import Response

    credits = {
        "cast": [{"name": "甲"}],
        "guest_stars": [{"name": "甲"}],
        "crew": [{"name": "乙", "job": None, "id": None}],
    }
    case.output["upstream_credits"] = credits
    with (
        bypass_scraper_cache(),
        patch.object(tmdb, "fetch_tv_season", AsyncMock(return_value={"episodes": [{"episode_number": 1}]})),
        patch.object(
            tmdb,
            "_tmdb_get",
            AsyncMock(return_value=Response(200, json={"title": "影片", "credits": credits})),
        ),
    ):
        movie = await _fetch_detail_legacy("tmdb", "603", "movie")
        if not movie:
            raise AssertionError("missing normalized movie detail")
        await case.apply(movie)
        await match(case, 1, FOLDER)
    path = case.output["insert_into_movies"][0]["path"]
    normal, episode = [s["movies_delta_by_path"][path] for s in case.output["steps"]]
    if (normal["cast"], normal["crew"], episode["cast"], episode["crew"]) != (
        '[{"name": "甲", "role": "", "job": "", "department": "", "person_id": "", "profile_path": "", "source": "tmdb"}]',
        '[{"name": "乙", "role": "", "job": "", "department": "", "person_id": "None", "profile_path": "", "source": "tmdb"}]',
        '[{"name": "甲", "character": "", "id": null, "person_id": "", "profile_path": null}]',
        '[{"name": "乙", "job": null, "id": null, "person_id": "None", "profile_path": null}]',
    ):
        raise AssertionError("credits TEXT differs from the expected ordered encoding")


async def nullable_folder(case: Case) -> None:
    from app import scanner

    for row in case.output["insert_into_movies"]:
        identifier = await case.movie_id(row["path"])
        args = {"movie_id": identifier, "folder_levels": row["folder_levels"], "media_root": LIB}
        await case.observe("rescrape_movie", args, scanner.rescrape_movie(identifier))
        detail = {"title": "本库影片"}
        with (
            patch.object(scanner, "_fetch_detail_legacy", AsyncMock(return_value=detail)),
            patch.object(scanner, "_apply_scraped_data", wraps=scanner._apply_scraped_data) as applied,
        ):
            await case.observe(
                "rescrape_movie_manual",
                {**args, "source_id": "603", "detail": detail},
                scanner.rescrape_movie_manual(identifier, "", "tmdb_movie", "603"),
            )
        applied.assert_awaited_once_with(row["folder_levels"], detail, LIB, replace=True)
    auto_null, manual_null, auto_empty, manual_empty = case.output["steps"]
    if any(
        s["result"] != {"ok": False, "error": "No folder name"} or s["movies_delta_by_path"]
        for s in (auto_null, auto_empty)
    ):
        raise AssertionError("automatic rescrape must reject both missing folder names")
    if (
        not all(s["result"].get("ok") for s in (manual_null, manual_empty))
        or manual_null["movies_delta_by_path"]
        or list(manual_empty["movies_delta_by_path"]) != [case.output["insert_into_movies"][1]["path"]]
    ):
        raise AssertionError("manual rescrape must preserve distinct null and empty bindings")


async def library_review(case: Case) -> None:
    from app import scanner
    from app.scraper_cache_policy import bypass_scraper_cache

    data = {
        "title": "XYZ",
        "source": "tmdb",
        "tmdb_type": "tv",
        "tmdb_id": 1399,
        "_search_match_passed": True,
    }
    plugin = SimpleNamespace(full_scrape=AsyncMock(return_value=data.copy()))
    with patch.object(scanner, "get_scraper", return_value=plugin), bypass_scraper_cache():
        await case.observe(
            "scrape_for_library",
            {"media_root": LIB, "resolved_result": data},
            scanner.scrape_for_library(LIB),
        )
    step = case.output["steps"][0]
    if not step["movies_delta_by_path"] or not step["hits"] or step["misses"]:
        raise AssertionError("library success path did not consume recorded TV data")
    case.output["approved_rust_expectations"] = {"DIFF-019": "同目录特殊集保留原待审状态。"}


async def movie_review(case: Case) -> None:
    from app import database, scanner

    target = case.output["insert_into_movies"][0]["path"]
    case.output["approved_rust_expectations"] = {
        "DIFF-019": "特殊集跳过放宽打标与清队列。原本未待审的 bonus 保持 0/NULL，原本已待审的 previous 保留两列原值。"
    }
    movie_id = await case.movie_id(target)
    special_id = await case.movie_id(case.output["insert_into_movies"][3]["path"])
    for identifier in [-1, special_id]:
        await case.observe("rescrape_movie", {"movie_id": identifier}, scanner.rescrape_movie(identifier))
    for flags in [{"_search_match_passed": True}, {"_exact_match": True}]:
        data = {
            "title": "XYZ",
            "original_title": None,
            "tmdb_id": 42,
            "source": "别名",
            "scraper_source": "保存源",
            **flags,
        }
        scraper = SimpleNamespace(full_scrape=AsyncMock(return_value=data))
        with patch.object(scanner, "get_scraper", return_value=scraper):
            await case.observe(
                "rescrape_movie", {"path": target, "resolved_result": data}, scanner.rescrape_movie(movie_id)
            )
    await case.observe("approve_review_item", {"path": target}, database.approve_review_item(movie_id))
    await case.observe("clear_review_queue", {}, database.clear_review_queue())
    if "review_candidates" not in case.output["steps"][2]["movies_delta_by_path"][target]:
        raise AssertionError("relaxed accept did not mark the target")


async def siblings(case: Case) -> None:
    from app.scanner import _propagate_to_sibling_subfolders

    await case.observe(
        "_propagate_to_sibling_subfolders",
        {"parent_levels": "剧场", "media_root": LIB, "first_subfolder": FOLDER},
        _propagate_to_sibling_subfolders(case.db, "剧场", LIB, FOLDER),
    )


async def caches(case: Case) -> Json:
    digests = {}
    for table in ["scraper_cache", "javdb_cache", "tags", "user_data"]:
        cur = await case.db.execute(f"SELECT * FROM {table} ORDER BY rowid")
        digests[table] = sha(encode([dict(r) for r in await cur.fetchall()]))
    return digests


async def clear(case: Case) -> None:
    from app.scanner import clear_library_scraped_data

    target = case.output["insert_into_movies"][0]["path"]
    identifier = await case.movie_id(target)
    statements = [
        ("INSERT INTO javdb_cache(code,data,fetched_at) VALUES(?,?,?)", ["B3B", "{}", OLD_TIME]),
        ("INSERT INTO tags(movie_id,tag,created_at) VALUES(?,?,?)", [identifier, "favorite", OLD_TIME]),
        (
            "INSERT INTO user_data(user_id,item_id,playback_position_ticks,updated_at) VALUES(?,?,?,?)",
            ["web", str(identifier), 1000000000, OLD_TIME],
        ),
    ]
    for sql, params in statements:
        await case.db.execute(sql, params)
    await case.db.commit()
    case.output["side_table_setup"] = statements
    case.output["approved_rust_expectations"] = {
        "DIFF-062": "设置切换到 none 后，本库每个非特殊集写 pending_review=0、review_candidates=NULL。显式清库沿用 Python 的两列原值。"
    }
    case.output["side_tables_before"] = await caches(case)
    try:
        await clear_library_scraped_data("")
    except ValueError as exc:
        case.output["empty_root_error"] = {"type": type(exc).__name__, "message": str(exc)}
    await case.observe("clear_library_scraped_data", {"media_root": LIB}, clear_library_scraped_data(LIB))
    case.output["side_tables_after"] = await caches(case)


def datasets() -> list[tuple[Callable[[Case], Awaitable[None]], list[Json]]]:
    probes = controls()
    probes_for_prefix = [seed(FOLDER, "E01"), seed(FOLDER, "E02")]
    return [
        (movie_replay, []),
        (fields, probes[:1]),
        (artwork, probes),
        (
            artwork_delivery,
            [
                seed(folder, "E01", pending_review=1, review_candidates='{"old":true}')
                for folder in (FOLDER, "剧场/Season 2")
            ]
            + [seed(FOLDER, "bonus", content_role="special", **rich()), seed(FOLDER, "E01", OTHER, **rich())],
        ),
        (episode_prefix, probes_for_prefix),
        (episode_prefix_commit, probes_for_prefix),
        (credit_shapes, [seed(FOLDER, "E01")]),
        (
            nullable_folder,
            [seed("legacy", "null", folder_levels=None), seed("legacy", "empty", folder_levels="")],
        ),
        (episodes, probes + [seed(FOLDER, "序章"), seed(FOLDER, "EP0888")]),
        (
            episode_offset,
            [seed(FOLDER, "E01", tmdb_season=1, tmdb_episode=1), seed("剧场/Season 9", "E01", **rich())],
        ),
        (episode_edges, probes),
        (movie_review, probes + [seed(FOLDER, "previous", content_role="special", **rich())]),
        (
            siblings,
            [
                seed(FOLDER, "E01", title="源", cast='[{"name": "甲"}]', crew="[]"),
                seed("剧场/Season 2", "E01", **rich()),
            ],
        ),
        (
            library_review,
            [
                seed(FOLDER, "E01", tmdb_season=1, tmdb_episode=1),
                seed(FOLDER, "序章"),
                seed(FOLDER, "bonus", content_role="special"),
            ],
        ),
        (clear, probes + [seed(FOLDER, "previous", content_role="special", **rich())]),
    ]


async def generate(out: Path, work: Path, source: Path) -> None:
    from upstream_replay import (
        Tape,
        guard_offline,
        install_on_httpx,
        uninstall_from_httpx,
    )

    guard_offline()
    tape = install_on_httpx(Tape(UPSTREAM), allow_live=False)
    from app import database, tmdb
    from app.config import settings

    archive = OUT / "scope.json"
    recorded = archive.read_bytes()
    if sha(recorded) != "e378e3c7a94823ecdc619d961338e4a76eff0ab9d5bd4a0f7516aaeaf23f51e4":
        raise ValueError("scope.json differs from the reviewed 87872a2 recording")
    outputs = {archive.name: recorded}
    try:
        for scenario, rows in datasets():
            directory = work / scenario.__name__
            directory.mkdir()
            shutil.copyfile(DB, directory / "browser.db")
            settings.data_dir = str(directory)
            case = Case(await database.get_db(), tape, directory, rows)
            try:
                await case.setup()
                await scenario(case)
                outputs[scenario.__name__ + ".json"] = encode(case.output)
            finally:
                await database.close_db_pool()
    finally:
        if tmdb._tmdb_client:
            await tmdb._tmdb_client.aclose()
        uninstall_from_httpx()
    inputs = [
        archive,
        DB,
        UPSTREAM / "tape.jsonl",
        Path(__file__).resolve(),
        ROOT / "tools/golden/upstream_replay.py",
    ]
    modules = ["scanner", "tmdb", "database", "covers", "config", "title_match", "anime_naming", "main"]
    modules += ["scrapers/utils", "scrapers/base", "scrapers/tmdb_scraper"]
    inputs.extend(source / "backend/app" / f"{module}.py" for module in modules)
    hits = set(tape.hits)
    for line in (UPSTREAM / "tape.jsonl").read_text().splitlines():
        row = json.loads(line)
        if row["replay_key"] in hits:
            inputs.append(UPSTREAM / row["body_path"])
    manifest = {
        "baseline_commit": BASELINE,
        "command": COMMAND,
        "retained_datasets": ["scope.json@87872a2"],
        "schema_version": 1,
        "inputs_sha256": {
            str(p.relative_to(source if p.is_relative_to(source) else ROOT)): sha(p.read_bytes()) for p in inputs
        },
        "datasets_sha256": {name: sha(data) for name, data in outputs.items()},
        "replay_hits": len(tape.hits),
        "replay_misses": len(tape.misses),
    }
    expected_misses = sorted(
        [f"GET {MISS}"] * 3 + ["GET https://api.themoviedb.org/3/tv/1399/season/9?language=zh-CN"] * 2
    )
    if sorted(tape.misses) != expected_misses:
        raise AssertionError(f"unexpected tape misses: {tape.misses}")
    outputs["MANIFEST.json"] = encode(manifest)
    out.mkdir(parents=True, exist_ok=True)
    extras = {p.name for p in out.iterdir()} - outputs.keys()
    if extras:
        raise ValueError(f"output directory contains unrelated files: {sorted(extras)}")
    for name, data in outputs.items():
        (out / name).write_bytes(data)
    digests = {p.name: sha(p.read_bytes()) for p in out.iterdir()}
    print(f"{len(outputs) - 1} datasets; replay hits={len(tape.hits)} misses={len(tape.misses)}")
    print("directory_sha256=" + sha(encode(digests)))


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, default=OUT)
    out = parser.parse_args().out.resolve()
    if os.environ.get("TZ") != "UTC" or os.environ.get("MT_NET_OFFLINE") != "1":
        parser.error("set TZ=UTC MT_NET_OFFLINE=1")
    sys.path.insert(0, str(ROOT / "tools/golden"))
    import python_source

    source = python_source.root()
    subprocess.run(
        ["git", "diff", "--exit-code", "--quiet", BASELINE, "--", "backend/app"], cwd=source, check=True
    )
    untracked = subprocess.check_output(
        ["git", "ls-files", "--others", "--exclude-standard", "--", "backend/app"], cwd=source
    )
    if untracked:
        parser.error("untracked files under frozen backend/app")
    sys.dont_write_bytecode = True
    sys.path.insert(0, str(source / "backend"))
    logging.disable(logging.CRITICAL)
    with tempfile.TemporaryDirectory(prefix="metadata-merge-") as temp:
        os.environ.update(DATA_DIR=temp, TMDB_ACCESS_TOKEN="offline-fixture", TMDB_API_KEY="")
        asyncio.run(generate(out, Path(temp), source))


if __name__ == "__main__":
    main()
