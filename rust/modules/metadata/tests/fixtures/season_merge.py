"""用冻结的 Python 后端跑出并季场景的期望值。

    cd <仓库根> && python3 rust/modules/metadata/tests/fixtures/season_merge.py

每个场景整库刮削一次，只替换 TMDB 应答和剧照下载，结果写进同目录的 season_merge.json。
"""

import asyncio
import json
import os
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = "/media/tv"
SERIES = 7
COLUMNS = [
    "tmdb_season", "tmdb_episode", "episode_title", "episode_still", "episode_still_local", "cast",
]


def new(folder, *names):
    return [{"folder": folder, "file": name} for name in names]


def matched(folder, season, *episodes):
    """已经刮削过的一季：文件名里的集号和 TMDB 集号相同。"""
    return [
        {"folder": folder, "file": f"E{n:02}.mkv", "tmdb_season": season, "tmdb_episode": n}
        for n in episodes
    ]


# tmdb：季号到 TMDB 上的集号。没有列出的季，TMDB 返回 404。
SCENARIOS = {
    "两季合成一季": {
        "tmdb": {"1": [1, 2, 3, 4, 5, 6]},
        "movies": new("剧/Season 1", "S01E01.mkv", "S01E02.mkv", "S01E03.mkv")
        + new("剧/Season 2", "S02E01.mkv", "S02E02.mkv", "S02E03.mkv"),
    },
    "三季合成一季，偏移逐季累加": {
        "tmdb": {"1": [1, 2, 3, 4, 5, 6]},
        "movies": new("剧/Season 1", "S01E01.mkv", "S01E02.mkv")
        + new("剧/Season 2", "S02E01.mkv", "S02E02.mkv")
        + new("剧/Season 3", "S03E01.mkv", "S03E02.mkv"),
    },
    "偏移后超出总集数": {
        "tmdb": {"1": [1, 2, 3, 4]},
        "movies": new("剧/Season 1", "S01E01.mkv", "S01E02.mkv", "S01E03.mkv")
        + new("剧/Season 2", "S02E01.mkv", "S02E02.mkv"),
    },
    "偏移后全部超出": {
        "tmdb": {"1": [1, 2]},
        "movies": new("剧/Season 1", "S01E01.mkv", "S01E02.mkv") + new("剧/Season 2", "S02E01.mkv"),
    },
    "前一季缺集": {
        "tmdb": {"1": [1, 2, 3, 4, 5, 6]},
        "movies": new("剧/Season 1", "S01E01.mkv", "S01E03.mkv")
        + new("剧/Season 2", "S02E01.mkv", "S02E02.mkv"),
    },
    "并进来的季缺集": {
        "tmdb": {"1": [1, 2, 3, 4, 5, 6]},
        "movies": new("剧/Season 1", "S01E01.mkv", "S01E02.mkv")
        + new("剧/Season 2", "S02E02.mkv")
        + new("剧/Season 3", "S03E01.mkv"),
    },
    "同一集有两个版本": {
        "tmdb": {"1": [1, 2, 3, 4, 5, 6]},
        "movies": new("剧/Season 1", "S01E01.1080p.mkv", "S01E01.2160p.mkv", "S01E02.mkv")
        + new("剧/Season 2", "S02E01.1080p.mkv", "S02E01.2160p.mkv")
        + new("剧/Season 3", "S03E01.mkv"),
    },
    "TMDB 的目标季缺集": {
        "tmdb": {"1": [1, 2, 3, 5]},
        "movies": new("剧/Season 1", "S01E01.mkv", "S01E02.mkv")
        + new("剧/Season 2", "S02E01.mkv", "S02E02.mkv", "S02E03.mkv"),
    },
    "前一季有文件没匹配上，不计入偏移": {
        "tmdb": {"1": [1, 2, 3, 4]},
        "movies": new("剧/Season 1", "S01E01.mkv", "S01E09.mkv", "花絮.mkv")
        + new("剧/Season 2", "S02E01.mkv"),
    },
    "前一季完全没匹配上": {
        "tmdb": {"1": [1, 2, 3]},
        "movies": new("剧/Season 1", "花絮.mkv") + new("剧/Season 2", "S02E01.mkv"),
    },
    "缺少中间一季": {
        "tmdb": {"1": [1, 2, 3, 4]},
        "movies": new("剧/Season 1", "S01E01.mkv", "S01E02.mkv") + new("剧/Season 3", "S03E01.mkv"),
    },
    "目标季取最前面匹配过的一季": {
        "tmdb": {"2": [1, 2, 3, 4], "3": [1, 2, 3, 4, 5]},
        "movies": new("剧/Season 1", "花絮.mkv")
        + matched("剧/Season 2", 2, 1, 2)
        + matched("剧/Season 3", 3, 1)
        + new("剧/Season 4", "S04E01.mkv"),
    },
    "子目录里的分集计入所属的季": {
        "tmdb": {"1": [1, 2, 3, 4]},
        "movies": matched("剧/Season 1", 1, 1)
        + matched("剧/Season 1/下", 1, 2)
        + new("剧/Season 2", "S02E01.mkv"),
    },
    "后面的季不计入偏移": {
        "tmdb": {"1": [1, 2, 3, 4, 5, 6]},
        "movies": matched("剧/Season 1", 1, 1)
        + matched("剧/Season 3", 1, 4, 5)
        + new("剧/Season 2", "S02E01.mkv"),
    },
    "季号按数字排序": {
        "tmdb": {"1": [1, 2, 3, 4], "9": [1, 2, 3]},
        "movies": matched("剧/Season 10", 1, 1)
        + matched("剧/Season 9", 9, 1)
        + new("剧/Season 11", "S11E01.mkv"),
    },
    "TMDB 有这一季时直接匹配": {
        "tmdb": {"1": [1, 2, 3, 4, 5, 6], "2": [1, 2, 3]},
        "movies": new("剧/Season 1", "S01E01.mkv", "S01E02.mkv")
        + new("剧/Season 2", "S02E01.mkv", "S02E02.mkv"),
    },
    "TMDB 有这一季但集号对不上，也不合并": {
        "tmdb": {"1": [1, 2, 3, 4, 5, 6], "2": [1]},
        "movies": new("剧/Season 1", "S01E01.mkv", "S01E02.mkv") + new("剧/Season 2", "S02E03.mkv"),
    },
    "第 0 季不合并": {
        "tmdb": {"1": [1, 2, 3, 4]},
        "movies": new("剧/Season 1", "S01E01.mkv") + new("剧/Season 0", "S00E01.mkv"),
    },
    "没有上级目录": {
        "tmdb": {"1": [1, 2, 3, 4]},
        "movies": new("Season 1", "S01E01.mkv") + new("Season 2", "S02E01.mkv"),
    },
    "只有这一季": {
        "tmdb": {"1": [1, 2, 3, 4]},
        "movies": new("剧/Season 2", "S02E01.mkv"),
    },
}


def show(tmdb):
    return {
        "title": "剧", "source": "tmdb", "scraper_source": "tmdb", "source_id": str(SERIES),
        "tmdb_id": SERIES, "tmdb_type": "tv", "_exact_match": True,
        "cast": [{"name": "全剧演员"}],
        "seasons": [{"season_number": int(number)} for number in tmdb],
    }


async def run(scenario):
    from app import covers, scanner, tmdb
    from app.config import settings
    from app.database import get_db

    async def season(series_id, number, lang="zh-CN"):
        episodes = scenario["tmdb"].get(str(number))
        return episodes and {
            "episodes": [
                {"episode_number": n, "name": f"第 {n} 集", "still_path": f"https://image.tmdb.org/{number}-{n}.jpg"}
                for n in episodes
            ]
        }

    async def episode(series_id, season_number, number):
        return {"cast": [{"name": f"第 {number} 集演员"}], "crew": []}

    async def still(url, key):
        return "/stills/" + url.rsplit("/", 1)[1]

    class Show:
        async def full_scrape(self, *args, **kwargs):
            return show(scenario["tmdb"])

    settings.scrape_concurrency_per_library = 1
    scanner.get_scraper = lambda name: Show()
    tmdb.fetch_tv_season, tmdb.fetch_tv_episode = season, episode
    covers.download_and_cache_still = still
    db = await get_db()
    await db.execute("DELETE FROM movies")
    await db.execute("DELETE FROM library_settings")
    await db.execute("INSERT INTO library_settings (media_root, scraper, enabled) VALUES (?, 'tmdb_tv', 1)", (ROOT,))
    for movie in scenario["movies"]:
        row = {
            "path": f"{ROOT}/{movie['folder']}/{movie['file']}", "code": "X-01", "media_root": ROOT,
            "folder_levels": movie["folder"], "local_metadata": "{}", "content_role": "main",
        }
        if "tmdb_episode" in movie:
            row |= {"title": "剧", "cover_remote": "u", "tmdb_id": SERIES, "tmdb_type": "tv"}
            row |= {key: movie[key] for key in ("tmdb_season", "tmdb_episode")}
        names = ",".join(row)
        marks = ",".join("?" * len(row))
        await db.execute(f"INSERT INTO movies ({names}) VALUES ({marks})", tuple(row.values()))
    await db.commit()
    await scanner.scrape_for_library(ROOT)
    columns = ",".join(f'"{name}"' for name in COLUMNS)
    cursor = await db.execute(f"SELECT path, {columns} FROM movies ORDER BY id")
    return {
        row["path"].removeprefix(ROOT + "/"): {name: row[name] for name in COLUMNS}
        for row in await cursor.fetchall()
    }


async def main():
    from app.database import close_db_pool, init_db

    await init_db()
    try:
        rows = [{"name": name, **scenario, "expected": await run(scenario)} for name, scenario in SCENARIOS.items()]
    finally:
        await close_db_pool()
    text = json.dumps(rows, ensure_ascii=False, indent=1)
    (HERE / "season_merge.json").write_text(text + "\n", encoding="utf-8")


if __name__ == "__main__":
    sys.dont_write_bytecode = True
    sys.path.insert(0, str(HERE.parents[4] / "tools/golden"))
    import python_source

    sys.path.insert(0, str(python_source.root() / "backend"))
    with tempfile.TemporaryDirectory() as data:
        os.environ.update(DATA_DIR=data, TMDB_ACCESS_TOKEN="offline", TMDB_API_KEY="")
        asyncio.run(main())
