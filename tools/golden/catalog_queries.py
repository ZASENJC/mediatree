"""B6 · 目录查询与用户状态 —— 金标生成脚本。

在冻结的 Python 实现上跑出一份确定的金标数据库（fixtures/golden/catalog_queries/
catalog_queries.db），再对它执行 database.py 中所有与 catalog / user-state 相关的
查询函数，把每个查询的返回值写成 JSON。

设计约束（docs/rust-refactor/08-verification.md §3）：
- 运行时不访问网络；不依赖本机时区（TZ 写死为 UTC，并由脚本自身断言）；
- 不依赖真实文件 mtime：夹具库里的 created_at 全部显式写死；
- 输出文件使用 UTF-8、按键排序、每个文件一个查询；
- 附 MANIFEST.json（输入 sha256、基线 commit、生成命令）；
- 唯一的不确定来源是 ORDER BY RANDOM()；脚本用固定的 random.seed 与
  random 模块的确定性替身，把随机结果也钉死（见 _install_deterministic_random）。

用法：
    MT_PARITY_PYTHON=../mediatree-python TZ=UTC python3.11 -I tools/golden/catalog_queries.py \
        --out fixtures/golden/catalog_queries/
"""

from __future__ import annotations

import argparse
import asyncio
import hashlib
import json
import os
import re
import sys
from dataclasses import dataclass
from datetime import datetime, timezone
from pathlib import Path

# `python3.11 -I` 会忽略 PYTHONPATH（等价于 -E），所以这里显式把冻结的
# Python 后端加入 sys.path。除此之外仍保持隔离模式，避免本机 site-packages
# 之外的路径污染导入结果。
sys.path.insert(0, str(Path(__file__).resolve().parent))
import python_source  # noqa: E402

_REPO_ROOT = Path(__file__).resolve().parent.parent.parent
_BACKEND_DIR = python_source.root() / "backend"
if str(_BACKEND_DIR) not in sys.path:
    sys.path.insert(0, str(_BACKEND_DIR))

BASELINE_COMMIT = "7975fff6be395f3505728a189ac67b1c86ff1b74"
GENERATOR_VERSION = 1
DB_NAME = "catalog_queries.db"
# settings.db_path 恒为 <data_dir>/browser.db（config.py:88-89），所以夹具库
# 在临时 data_dir 里叫 browser.db，最后才改名复制到 fixtures 目录。
WORK_DB_NAME = "browser.db"

# ──────────────────────────────────────────────────────────────────────────────
# 夹具常量：所有时间戳、路径、根目录都写死，保证两次运行逐字节一致。
# ──────────────────────────────────────────────────────────────────────────────

MEDIA_ROOT = "/media/library"
OTHER_ROOT = "/media/library2"

# 用户数据里刻意保留的相对“现在”的日期。为了让 14 天窗口的判定可重现，
# recent-watched 相关用例使用相对时间（见 _recent_watched_datasets）：
# datetime('now', '-14 days') 是 SQLite 侧求值，Python 侧不参与。
CREATED_EARLY = "2024-01-01 00:00:00"
CREATED_MID = "2024-06-15 12:00:00"
CREATED_LATE = "2025-02-20 08:30:00"

# 固定 mtime，供 created_at 时区行为用例（scanner.py:181）使用。
FIXED_MTIME_EPOCH = 1700000000  # 2023-11-14 22:13:20 UTC


def _sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def _sha256_text(text: str) -> str:
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


def _canonical_json(payload) -> str:
    return json.dumps(payload, ensure_ascii=False, sort_keys=True, indent=2) + "\n"


_TS_RE = re.compile(r"^\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}$")
_TS_WINDOW_SECONDS = 60 * 24 * 3600


def _sqlite_now(conn) -> str:
    return conn.execute("SELECT datetime('now')").fetchone()[0]


def _relative_token(value: str, now_epoch: int) -> str | None:
    """把 datetime('now') 派生出来的时间戳换成相对标记。

    save_progress 写 last_played_date / updated_at 用 datetime('now')
    (database.py:1350-1356)，recent-watched 用例用 datetime('now', '-N days')
    (tools 自建夹具)。这些值逐次运行必然不同，必须归一化成 <now> / <now-15d>
    / <now+0s> 之类的相对标记，金标才可重复。
    """
    if not isinstance(value, str) or not _TS_RE.match(value):
        return None
    epoch = int(
        datetime.strptime(value, "%Y-%m-%d %H:%M:%S").replace(tzinfo=timezone.utc).timestamp()
    )
    delta = epoch - now_epoch
    if abs(delta) > _TS_WINDOW_SECONDS:
        return None
    if delta == 0:
        return "<now>"
    if delta % 86400 == 0:
        return f"<now{delta // 86400:+d}d>"
    if delta % 3600 == 0:
        return f"<now{delta // 3600:+d}h>"
    return f"<now{delta:+d}s>"


def _normalize_timestamps(value, now_epoch: int):
    if isinstance(value, dict):
        return {k: _normalize_timestamps(v, now_epoch) for k, v in value.items()}
    if isinstance(value, list):
        return [_normalize_timestamps(v, now_epoch) for v in value]
    if isinstance(value, str):
        token = _relative_token(value, now_epoch)
        return token if token is not None else value
    return value


def _install_deterministic_random():
    """把 ORDER BY RANDOM() 与 random.choice 变成可重现的。

    database.get_movies(sort="random") 走 SQLite 的 ORDER BY RANDOM()，
    get_folder_tree_from_db 的目录封面走 Python random.choice（database.py:927）。
    两者都必须被钉死，否则金标不可重复。
    """
    import random as _random

    seed = 20261020
    _random.seed(seed)
    return seed


# ──────────────────────────────────────────────────────────────────────────────
# 夹具数据库构建
# ──────────────────────────────────────────────────────────────────────────────


@dataclass
class MovieSpec:
    path: str
    code: str
    title: str | None = None
    original_title: str | None = None
    overview: str | None = None
    actress: str | None = None
    release_date: str | None = None
    duration: int | None = None
    cover_local: str | None = None
    cover_remote: str | None = None
    fanart_local: str | None = None
    folder_levels: str = ""
    media_root: str = MEDIA_ROOT
    tmdb_id: int | None = None
    tmdb_type: str | None = None
    tmdb_season: int | None = None
    tmdb_episode: int | None = None
    episode_title: str | None = None
    episode_still: str | None = None
    episode_still_local: str | None = None
    clean_title: str | None = None
    episode_number: int | None = None
    display_title: str | None = None
    external_audio_tracks: str = "[]"
    cast: str = "[]"
    crew: str = "[]"
    scraper_source: str | None = None
    source_id: str | None = None
    bangumi_id: str | None = None
    javdb_id: str | None = None
    content_role: str = "main"
    special_parent_levels: str | None = None
    created_at: str = CREATED_MID


MOVIES: list[MovieSpec] = [
    # ── 基础电影 / 单集 ────────────────────────────────────────────────────
    MovieSpec(
        path=f"{MEDIA_ROOT}/Alpha/alpha.mkv",
        code="ALPHA-001",
        title="Alpha Title",
        original_title="Alpha Original",
        overview="alpha overview",
        actress="Actress A, Actress B",
        release_date="2020-05-01",
        duration=120,
        cover_local="cover-alpha",
        cover_remote="https://example.invalid/alpha.jpg",
        fanart_local="fanart-alpha",
        folder_levels="Alpha",
        tmdb_id=101,
        tmdb_type="movie",
        clean_title="Alpha",
        display_title="Alpha",
        cast='[{"name":"Cast A","role":"Lead"}]',
        crew='[{"name":"Director A","job":"Director"}]',
        scraper_source="tmdb",
        source_id="101",
        created_at=CREATED_EARLY,
    ),
    MovieSpec(
        path=f"{MEDIA_ROOT}/Beta/beta.mkv",
        code="BETA-002",
        title="Beta Title",
        overview="beta overview",
        actress="Actress C",
        release_date="2021-07-15",
        duration=95,
        cover_local="cover-beta",
        folder_levels="Beta",
        tmdb_id=102,
        tmdb_type="movie",
        clean_title="Beta",
        display_title="Beta",
        created_at=CREATED_MID,
    ),
    # 完全空 title/clean_title，只有 code：验证排序空值分支
    MovieSpec(
        path=f"{MEDIA_ROOT}/Gamma/gamma.mkv",
        code="GAMMA-003",
        title=None,
        clean_title=None,
        display_title=None,
        folder_levels="Gamma",
        duration=88,
        created_at=CREATED_MID,
    ),
    # ── 电视剧：两季，跨 season 的 display count 语义 ───────────────────────
    MovieSpec(
        path=f"{MEDIA_ROOT}/Show/S01/E01.mkv",
        code="SHOW-S01E01",
        title="Show",
        duration=1440,
        folder_levels="Show/S01",
        tmdb_id=200,
        tmdb_type="tv",
        tmdb_season=1,
        tmdb_episode=1,
        episode_title="Pilot",
        clean_title="Show",
        display_title="Show - EP01",
        cover_local="cover-show-s01",
        created_at=CREATED_EARLY,
    ),
    MovieSpec(
        path=f"{MEDIA_ROOT}/Show/S01/E02.mkv",
        code="SHOW-S01E02",
        title="Show",
        duration=1440,
        folder_levels="Show/S01",
        tmdb_id=200,
        tmdb_type="tv",
        tmdb_season=1,
        tmdb_episode=2,
        episode_title="Second",
        clean_title="Show",
        display_title="Show - EP02",
        cover_local="cover-show-s01",
        created_at=CREATED_EARLY,
    ),
    MovieSpec(
        path=f"{MEDIA_ROOT}/Show/S02/E01.mkv",
        code="SHOW-S02E01",
        title="Show",
        duration=1440,
        folder_levels="Show/S02",
        tmdb_id=200,
        tmdb_type="tv",
        tmdb_season=2,
        tmdb_episode=1,
        episode_title="Season Two Premiere",
        clean_title="Show",
        display_title="Show - EP01",
        cover_local="cover-show-s02",
        created_at=CREATED_LATE,
    ),
    # 同一 tmdb_id，但没有 tmdb_season（-> 'folder' 身份段）
    MovieSpec(
        path=f"{MEDIA_ROOT}/Show/S02/E02.mkv",
        code="SHOW-S02E02",
        title="Show",
        duration=1440,
        folder_levels="Show/S02",
        tmdb_id=200,
        tmdb_type="tv",
        tmdb_season=None,
        tmdb_episode=2,
        episode_title="Unassigned Season",
        clean_title="Show",
        display_title="Show - EP02",
        created_at=CREATED_LATE,
    ),
    # is_tv 由 episode_number 触发（无 tmdb_type / tmdb_episode）
    MovieSpec(
        path=f"{MEDIA_ROOT}/LocalEp/local-ep-01.mkv",
        code="LOCAL-EP",
        title="Local Ep",
        duration=1440,
        folder_levels="LocalEp",
        episode_number=1,
        clean_title="Local Ep",
        display_title="Local Ep - EP01",
        created_at=CREATED_MID,
    ),
    # 无 tmdb_id、无 source_id、无 bangumi_id 的剧集：identity 走 folder:
    MovieSpec(
        path=f"{MEDIA_ROOT}/FolderOnly/fo-01.mkv",
        code="FOLDER-ONLY",
        title="Folder Only",
        duration=1440,
        folder_levels="FolderOnly",
        episode_number=1,
        clean_title="Folder Only",
        display_title="Folder Only - EP01",
        created_at=CREATED_MID,
    ),
    # source_id 优先于 bangumi_id 的身份段
    MovieSpec(
        path=f"{MEDIA_ROOT}/SourceId/si-01.mkv",
        code="SOURCE-ID",
        title="Source Id",
        duration=1440,
        folder_levels="SourceId",
        episode_number=1,
        source_id="sid-9",
        scraper_source="bangumi",
        bangumi_id="bgm-9",
        clean_title="Source Id",
        display_title="Source Id - EP01",
        created_at=CREATED_MID,
    ),
    # 只有 bangumi_id 的身份段
    MovieSpec(
        path=f"{MEDIA_ROOT}/BangumiOnly/bo-01.mkv",
        code="BANGUMI-ONLY",
        title="Bangumi Only",
        duration=1440,
        folder_levels="BangumiOnly",
        episode_number=1,
        bangumi_id="bgm-77",
        clean_title="Bangumi Only",
        display_title="Bangumi Only - EP01",
        created_at=CREATED_MID,
    ),
    # ── 特殊集：嵌套 sp，parent="Show" ─────────────────────────────────────
    MovieSpec(
        path=f"{MEDIA_ROOT}/Show/sp/bonus-trailer.mkv",
        code="bonus-trailer",
        title="Scraped Bonus",
        original_title="Scraped Bonus Original",
        overview="should be cleared",
        actress="Should Clear",
        duration=30,
        folder_levels="Show/sp",
        tmdb_id=999,
        tmdb_type="tv",
        tmdb_season=1,
        tmdb_episode=99,
        episode_title="Scraped Episode",
        display_title="Scraped Display",
        clean_title="Scraped Clean",
        cast='[{"name":"Scraped Cast"}]',
        content_role="special",
        special_parent_levels="Show",
        created_at=CREATED_MID,
    ),
    # 更深一层的特殊集：parent="Show/S01"
    MovieSpec(
        path=f"{MEDIA_ROOT}/Show/S01/Extras/making-of.mkv",
        code="making-of",
        title="Making Of",
        duration=600,
        folder_levels="Show/S01/Extras",
        content_role="special",
        special_parent_levels="Show/S01",
        created_at=CREATED_MID,
    ),
    # 另一个媒体库根下的特殊集
    MovieSpec(
        path=f"{OTHER_ROOT}/Show/sp/other-bonus.mkv",
        code="other-bonus",
        title="Other Bonus",
        duration=200,
        folder_levels="Show/sp",
        media_root=OTHER_ROOT,
        content_role="special",
        special_parent_levels="Show",
        created_at=CREATED_MID,
    ),
    # 另一个媒体库根下的普通电影
    MovieSpec(
        path=f"{OTHER_ROOT}/Show/S01/E01.mkv",
        code="OTHER-S01E01",
        title="Other Show",
        duration=1440,
        folder_levels="Show/S01",
        media_root=OTHER_ROOT,
        tmdb_id=300,
        tmdb_type="tv",
        tmdb_season=1,
        tmdb_episode=1,
        clean_title="Other Show",
        display_title="Other Show - EP01",
        created_at=CREATED_MID,
    ),
    # ── LIKE 转义用例：% _ \ 三种元字符 ────────────────────────────────────
    MovieSpec(
        path=f"{MEDIA_ROOT}/Pct/100%_real.mkv",
        code="PCT-100",
        title="100% Real",
        actress="Name_With_Underscore",
        clean_title="100% Real",
        display_title="100% Real",
        folder_levels="Pct",
        cast='[{"name":"Staff\\\\Backslash","job":"Actor"}]',
        created_at=CREATED_MID,
    ),
    MovieSpec(
        path=f"{MEDIA_ROOT}/Pct/100Xreal.mkv",
        code="PCT-100X",
        title="100XReal",
        clean_title="100XReal",
        display_title="100XReal",
        folder_levels="Pct",
        created_at=CREATED_MID,
    ),
    MovieSpec(
        path=f"{MEDIA_ROOT}/Under/under_score.mkv",
        code="UNDER_SCORE",
        title="Under Score",
        clean_title="Under Score",
        display_title="Under Score",
        folder_levels="Under",
        created_at=CREATED_MID,
    ),
    MovieSpec(
        path=f"{MEDIA_ROOT}/Under/underXscore.mkv",
        code="UNDERXSCORE",
        title="UnderXScore",
        clean_title="UnderXScore",
        display_title="UnderXScore",
        folder_levels="Under",
        created_at=CREATED_MID,
    ),
    # 与 Likeness 前缀共享的目录，用来验证 _folder_descendant_like 的边界
    MovieSpec(
        path=f"{MEDIA_ROOT}/Likeness/likeness.mkv",
        code="LIKENESS",
        title="Likeness",
        clean_title="Likeness",
        display_title="Likeness",
        folder_levels="Likeness",
        duration=100,
        created_at=CREATED_MID,
    ),
    MovieSpec(
        path=f"{MEDIA_ROOT}/Likeness_Extra/extra.mkv",
        code="LIKENESS-EXTRA",
        title="Likeness Extra",
        clean_title="Likeness Extra",
        display_title="Likeness Extra",
        folder_levels="Likeness_Extra",
        duration=100,
        created_at=CREATED_MID,
    ),
    # folder_levels 为空串：必须从目录树里消失（database.py:800-802）
    MovieSpec(
        path=f"{MEDIA_ROOT}/root-level.mkv",
        code="ROOT-LEVEL",
        title="Root Level",
        clean_title="Root Level",
        display_title="Root Level",
        folder_levels="",
        duration=110,
        created_at=CREATED_EARLY,
    ),
    # media_root 为空串：get_media_roots 排除（database.py:1227）
    MovieSpec(
        path="/orphan/orphan.mkv",
        code="ORPHAN",
        title="Orphan",
        clean_title="Orphan",
        display_title="Orphan",
        folder_levels="Orphan",
        media_root="",
        duration=120,
        created_at=CREATED_EARLY,
    ),
]


# (movie_index, tag, created_at)
TAGS: list[tuple[int, str, str]] = [
    (0, "favorite", "2024-01-02 00:00:00"),
    (0, "watched", "2024-01-03 00:00:00"),
    (1, "favorite", "2024-06-16 00:00:00"),
    (1, "want_to_watch", "2024-06-16 00:00:00"),
    (3, "watched", "2024-02-01 00:00:00"),
    (4, "watched", "2024-02-02 00:00:00"),
    (5, "watched", "2025-03-01 00:00:00"),
    # 特殊集（making-of）打上 favorite：必须被 tag 过滤掉
    # （test_specials.py:test_default_queries_exclude_specials 的同款断言）
    (12, "favorite", "2024-03-01 00:00:00"),
]

# (movie_index, user_data_row) —— 直接写库，不经过 save_progress，便于构造边界
USER_DATA: list[dict] = [
    # 真实生产中 save_progress 判为已看时会把 ticks 清零（database.py:1358），
    # 所以这里的已看行必须是 ticks=0：验证读取侧“有 played 但进度为 0”的表现。
    {
        "movie_index": 0,
        "playback_position_ticks": 0,
        "play_count": 2,
        "is_favorite": 0,
        "played": 1,
        "last_played_date": "2024-01-05 00:00:00",
    },
    # 未完成，position 恰好 = duration*0.9（阈值边界，>= 判为已看由 save_progress 决定）
    {
        "movie_index": 1,
        "playback_position_ticks": 855 * 10_000_000,  # 855/950 = 0.9
        "play_count": 1,
        "is_favorite": 0,
        "played": 0,
        "last_played_date": "2024-06-20 00:00:00",
    },
    # 特殊集的 user_data：save_progress 会把它清零，这里构造非零值验证读取侧忽略
    {
        "movie_index": 12,
        "playback_position_ticks": 120 * 10_000_000,
        "play_count": 1,
        "is_favorite": 0,
        "played": 0,
        "last_played_date": "2024-03-02 00:00:00",
    },
    # is_favorite=1 但没有任何 favorite tag：验证 is_favorite 是死列
    {
        "movie_index": 2,
        "playback_position_ticks": 0,
        "play_count": 0,
        "is_favorite": 1,
        "played": 0,
        "last_played_date": None,
    },
]

# folder_special_settings
FOLDER_SPECIAL_SETTINGS: list[tuple[str, str, int]] = [
    (MEDIA_ROOT, "Show", 1),
    (MEDIA_ROOT, "Likeness", 0),
]


async def _build_database(data_dir: Path) -> Path:
    """在隔离的 data_dir 下建库并灌入夹具，返回实际库文件路径。"""
    from app import database
    from app.config import settings

    data_dir.mkdir(parents=True, exist_ok=True)
    db_path = data_dir / WORK_DB_NAME
    for suffix in ("", "-wal", "-shm"):
        stale = Path(str(db_path) + suffix)
        if stale.exists():
            stale.unlink()
    settings.data_dir = str(data_dir)
    await database.close_db_pool()
    await database.init_db()

    db = await database.get_db()
    # 显式写入所有列，避免依赖 DEFAULT。
    for spec in MOVIES:
        await db.execute(
            """
            INSERT INTO movies (
                path, code, title, original_title, overview, actress, release_date, duration,
                cover_local, cover_remote, fanart_local, folder_levels, media_root,
                tmdb_id, tmdb_type, tmdb_season, tmdb_episode, episode_title,
                episode_still, episode_still_local, clean_title, episode_number, display_title,
                external_audio_tracks, "cast", crew, scraper_source, source_id, bangumi_id,
                javdb_id, content_role, special_parent_levels, created_at, updated_at
            ) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)
            """,
            (
                spec.path, spec.code, spec.title, spec.original_title, spec.overview,
                spec.actress, spec.release_date, spec.duration, spec.cover_local,
                spec.cover_remote, spec.fanart_local, spec.folder_levels, spec.media_root,
                spec.tmdb_id, spec.tmdb_type, spec.tmdb_season, spec.tmdb_episode,
                spec.episode_title, spec.episode_still, spec.episode_still_local,
                spec.clean_title, spec.episode_number, spec.display_title,
                spec.external_audio_tracks, spec.cast, spec.crew, spec.scraper_source,
                spec.source_id, spec.bangumi_id, spec.javdb_id, spec.content_role,
                spec.special_parent_levels, spec.created_at, spec.created_at,
            ),
        )
    ids = []
    cur = await db.execute("SELECT id, path FROM movies ORDER BY id")
    for row in await cur.fetchall():
        ids.append((row["path"], row["id"]))
    id_by_path = dict(ids)

    for movie_index, tag, created_at in TAGS:
        movie_id = id_by_path[MOVIES[movie_index].path]
        await db.execute(
            "INSERT OR IGNORE INTO tags (movie_id, tag, created_at) VALUES (?,?,?)",
            (movie_id, tag, created_at),
        )

    for row in USER_DATA:
        movie_id = id_by_path[MOVIES[row["movie_index"]].path]
        await db.execute(
            """INSERT INTO user_data
               (user_id, item_id, playback_position_ticks, play_count, is_favorite, played,
                last_played_date, updated_at)
               VALUES ('web', ?, ?, ?, ?, ?, ?, '2024-01-01 00:00:00')""",
            (
                str(movie_id), row["playback_position_ticks"], row["play_count"],
                row["is_favorite"], row["played"], row["last_played_date"],
            ),
        )

    for media_root, folder_levels, show_specials in FOLDER_SPECIAL_SETTINGS:
        await db.execute(
            """INSERT INTO folder_special_settings
               (media_root, folder_levels, show_specials, updated_at)
               VALUES (?,?,?,'2024-01-01 00:00:00')""",
            (media_root, folder_levels, show_specials),
        )

    # 一个 categories 行：movie_ids 故意包含特殊集 id，验证 IN 过滤不会绕过特殊集排除
    alpha_id = id_by_path[MOVIES[0].path]
    beta_id = id_by_path[MOVIES[1].path]
    special_id = id_by_path[MOVIES[12].path]
    await db.execute(
        "INSERT INTO categories (name, movie_ids, created_at) VALUES (?,?,?)",
        ("cat-all", json.dumps([alpha_id, beta_id, special_id]), "2024-01-01 00:00:00"),
    )
    # 空 movie_ids 的 categories：get_movies(category_id=...) 会走“无 ids -> 不加条件”分支
    await db.execute(
        "INSERT INTO categories (name, movie_ids, created_at) VALUES (?,?,?)",
        ("cat-empty", "[]", "2024-01-02 00:00:00"),
    )
    # 指向不存在的分类 id 时，get_movies 不会加 IN 条件（database.py:314 if row）

    # library_settings / library_passwords：供 mod-catalog 的库设置规格使用
    await db.execute(
        "INSERT INTO library_settings (media_root, scraper, tmdb_key, password_hash, enabled) "
        "VALUES (?,?,?,?,?)",
        (MEDIA_ROOT, "auto", "", None, 1),
    )
    await db.execute(
        "INSERT INTO library_settings (media_root, scraper, tmdb_key, password_hash, enabled) "
        "VALUES (?,?,?,?,?)",
        (OTHER_ROOT, "tmdb", "key2", None, 0),
    )
    await db.execute(
        "INSERT INTO library_passwords (media_root, password_hash) VALUES (?,?)",
        (MEDIA_ROOT, "pbkdf2:" + "00" * 16 + ":" + "11" * 32),
    )

    # javdb_cache：get_movie_detail 的缓存回填分支
    await db.execute(
        "INSERT INTO javdb_cache (code, data, fetched_at) VALUES (?,?,?)",
        (
            "ALPHA-001",
            json.dumps({
                "title": "Cached Alpha Title",
                "overview": "cached overview",
                "director": "Cached Director",
                "studio": "Cached Studio",
                "javdb_comments": ["cached comment"],
                "javdb_score": 4.5,
            }, ensure_ascii=False),
            "2024-01-01 00:00:00",
        ),
    )
    # pending_review=1 的行，供 get_review_queue
    await db.execute(
        "UPDATE movies SET pending_review=1, review_candidates=? WHERE path=?",
        (
            json.dumps({"search_name": "review me", "code": "BETA-002"}, ensure_ascii=False),
            MOVIES[1].path,
        ),
    )
    await db.commit()
    await database.close_db_pool()
    return db_path


async def _query_datasets(db_path: Path) -> dict[str, object]:
    """对金标数据库执行所有查询，返回 {dataset_name: payload}。"""
    from app import database
    from app.config import settings

    settings.data_dir = str(db_path.parent)
    await database.close_db_pool()

    datasets: dict[str, object] = {}

    async def capture(name: str, coro):
        datasets[name] = await coro

    # ── get_movies：排序与过滤矩阵 ────────────────────────────────────────
    capture_calls = [
        ("movies_default", database.get_movies(limit=100)),
        ("movies_first_page", database.get_movies(limit=3, offset=0)),
        ("movies_second_page", database.get_movies(limit=3, offset=3)),
        ("movies_offset_past_end", database.get_movies(limit=3, offset=999)),
        ("movies_limit_zero", database.get_movies(limit=0)),
        ("movies_negative_limit", database.get_movies(limit=-1)),
        ("movies_negative_offset", database.get_movies(limit=5, offset=-3)),
        ("movies_created_asc", database.get_movies(sort="created_asc", limit=100)),
        ("movies_release_date_desc", database.get_movies(sort="release_date_desc", limit=100)),
        ("movies_release_date_asc", database.get_movies(sort="release_date_asc", limit=100)),
        ("movies_name", database.get_movies(sort="name", limit=100)),
        ("movies_unknown_sort", database.get_movies(sort="not_a_sort", limit=100)),
        ("movies_sort_empty", database.get_movies(sort="", limit=100)),
        ("movies_folder_exact", database.get_movies(folder="Show", limit=100)),
        ("movies_folder_descendant", database.get_movies(folder="Show/S01", limit=100)),
        ("movies_folder_no_match", database.get_movies(folder="Nope", limit=100)),
        ("movies_folder_likeness", database.get_movies(folder="Likeness", limit=100)),
        ("movies_folder_likeness_underscore", database.get_movies(folder="Likeness_Extra", limit=100)),
        ("movies_folder_like_percent", database.get_movies(folder="100%", limit=100)),
        ("movies_folder_root_empty", database.get_movies(folder="", limit=100)),
        ("movies_tag_favorite", database.get_movies(tag="favorite", limit=100)),
        ("movies_tag_watched", database.get_movies(tag="watched", limit=100)),
        ("movies_tag_missing", database.get_movies(tag="no-such-tag", limit=100)),
        ("movies_code_like", database.get_movies(code="ALPHA", limit=100)),
        ("movies_code_percent", database.get_movies(code="%", limit=100)),
        ("movies_code_underscore", database.get_movies(code="_", limit=100)),
        ("movies_code_backslash", database.get_movies(code="\\", limit=100)),
        ("movies_actress_like", database.get_movies(actress="Actress A", limit=100)),
        ("movies_actress_underscore", database.get_movies(actress="Name_With", limit=100)),
        ("movies_staff_like", database.get_movies(staff="Cast A", limit=100)),
        ("movies_staff_backslash", database.get_movies(staff="\\", limit=100)),
        ("movies_media_root_other", database.get_movies(media_root=OTHER_ROOT, limit=100)),
        ("movies_category_with_ids", database.get_movies(category_id=1, limit=100)),
        ("movies_category_empty_ids", database.get_movies(category_id=2, limit=100)),
        ("movies_category_missing", database.get_movies(category_id=9999, limit=100)),
        ("movies_multi_filter", database.get_movies(
            folder="Show", tag="watched", media_root=MEDIA_ROOT, sort="name", limit=50,
        )),
    ]
    for name, coro in capture_calls:
        await capture(name, coro)

    # ── search_movies ─────────────────────────────────────────────────────
    for name, coro in [
        ("search_default", database.search_movies("Show")),
        ("search_staff", database.search_movies("Cast A", field="staff")),
        ("search_no_match", database.search_movies("zzzz-not-found")),
        ("search_percent", database.search_movies("%")),
        ("search_underscore", database.search_movies("_")),
        ("search_backslash", database.search_movies("\\")),
        ("search_media_root", database.search_movies("Show", media_root=OTHER_ROOT)),
        ("search_paging", database.search_movies("Show", limit=2, offset=1)),
        ("search_empty_q", database.search_movies("")),
        ("search_field_ignored", database.search_movies("Show", field="unknown")),
    ]:
        await capture(name, coro)

    # ── get_recent_watched ────────────────────────────────────────────────
    for name, coro in [
        ("recent_default", database.get_recent_watched()),
        ("recent_other_root", database.get_recent_watched(media_root=OTHER_ROOT)),
        ("recent_limit_1", database.get_recent_watched(limit=1)),
        ("recent_offset_1", database.get_recent_watched(offset=1)),
        ("recent_limit_zero", database.get_recent_watched(limit=0)),
    ]:
        await capture(name, coro)

    # ── get_folder_tree_from_db（含 random_cover 的随机性） ────────────────
    await capture("folder_tree_all", database.get_folder_tree_from_db())
    await capture("folder_tree_root", database.get_folder_tree_from_db(media_root=MEDIA_ROOT))
    await capture("folder_tree_other", database.get_folder_tree_from_db(media_root=OTHER_ROOT))
    await capture("folder_tree_missing_root", database.get_folder_tree_from_db(media_root="/media/none"))

    # ── 特殊集 ────────────────────────────────────────────────────────────
    for name, coro in [
        ("specials_show_visible", database.get_folder_specials("Show", MEDIA_ROOT)),
        ("specials_show_include", database.get_folder_specials("Show", MEDIA_ROOT, include_movies=True)),
        ("specials_likeness_hidden", database.get_folder_specials("Likeness", MEDIA_ROOT)),
        ("specials_s01", database.get_folder_specials("Show/S01", MEDIA_ROOT)),
        ("specials_no_such_folder", database.get_folder_specials("Nope", MEDIA_ROOT)),
        ("specials_other_root", database.get_folder_specials("Show", OTHER_ROOT)),
        ("specials_prefix_escape", database.get_folder_specials("Likeness", MEDIA_ROOT, include_movies=True)),
    ]:
        await capture(name, coro)

    # ── 详情 / 分类 / 媒体库根 / 标签 / 库设置 / 审核队列 ────────────────────
    ids = {}
    db = await database.get_db()
    cur = await db.execute("SELECT path, id FROM movies ORDER BY path")
    for row in await cur.fetchall():
        ids[row["path"]] = row["id"]

    await capture("detail_alpha", database.get_movie_detail(ids[MOVIES[0].path]))
    await capture("detail_special", database.get_movie_detail(ids[MOVIES[12].path]))
    await capture("detail_missing", database.get_movie_detail(999999))
    await capture("categories", database.get_categories())
    await capture("media_roots", database.get_media_roots())
    await capture("library_passwords", database.get_library_passwords())
    await capture("library_settings_all", database.get_all_library_settings())
    await capture("library_settings_media_root", database.get_library_settings(MEDIA_ROOT))
    await capture("library_settings_other", database.get_library_settings(OTHER_ROOT))
    await capture("library_settings_missing", database.get_library_settings("/media/none"))
    await capture("library_settings_empty", database.get_library_settings(""))
    await capture("has_any_library_setting", database.has_any_library_setting())
    await capture("review_queue", database.get_review_queue())
    await capture("progress_alpha", database.get_progress(ids[MOVIES[0].path]))
    await capture("progress_beta", database.get_progress(ids[MOVIES[1].path]))
    await capture("progress_special", database.get_progress(ids[MOVIES[12].path]))
    await capture("progress_missing", database.get_progress(999999))

    # ── 纯函数：_display_media_count_expr 生成的 SQL 文本 ────────────────────
    datasets["expr_display_media_count"] = {
        "no_prefix": database._display_media_count_expr(),
        "prefix_m": database._display_media_count_expr("m"),
    }
    datasets["expr_main_content_where"] = {
        "plain": database.MAIN_CONTENT_WHERE,
        "aliased": database.MAIN_CONTENT_WHERE_M,
        "constants": {
            "WEB_USER_ID": database.WEB_USER_ID,
            "WATCHED_THRESHOLD": database.WATCHED_THRESHOLD,
            "CONTINUE_WATCHING_MIN_SECONDS": database.CONTINUE_WATCHING_MIN_SECONDS,
            "CONTINUE_WATCHING_MAX_AGE_DAYS": database.CONTINUE_WATCHING_MAX_AGE_DAYS,
            "CONTENT_ROLE_MAIN": database.CONTENT_ROLE_MAIN,
            "CONTENT_ROLE_SPECIAL": database.CONTENT_ROLE_SPECIAL,
        },
        "movie_response_columns": database.MOVIE_RESPONSE_COLUMNS,
        "movie_response_columns_m": database.MOVIE_RESPONSE_COLUMNS_M,
    }
    datasets["like_escape"] = {
        "escape_like": {
            "plain": database._escape_like("abc"),
            "percent": database._escape_like("100%"),
            "underscore": database._escape_like("a_b"),
            "backslash": database._escape_like("a\\b"),
            "mixed": database._escape_like("50%_a\\b"),
            "empty": database._escape_like(""),
        },
        "folder_descendant_like": {
            "plain": database._folder_descendant_like("Show/S01"),
            "percent": database._folder_descendant_like("100%"),
            "underscore": database._folder_descendant_like("Likeness_Extra"),
            "backslash": database._folder_descendant_like("a\\b"),
        },
    }
    # 文件名 → 标题（特殊集 title 的来源，database.py:67-69）
    datasets["file_title_from_path"] = {
        "simple": database._file_title_from_path("/media/x/bonus-trailer.mkv"),
        "multi_dot": database._file_title_from_path("/media/x/show.s01e01.mkv"),
        "no_ext": database._file_title_from_path("/media/x/noext"),
        "windows_sep": database._file_title_from_path("C:\\media\\x\\win.mkv"),
        "empty": database._file_title_from_path(""),
        "none": database._file_title_from_path(None),
    }
    datasets["episode_label"] = {
        "one": database._episode_label(1),
        "nine": database._episode_label(9),
        "ten": database._episode_label(10),
        "ninety_nine": database._episode_label(99),
        "hundred": database._episode_label(100),
        "hundred_one": database._episode_label(101),
        "zero": database._episode_label(0),
        "negative": database._episode_label(-1),
        "none": database._episode_label(None),
        "string_digits": database._episode_label("12"),
        "string_bad": database._episode_label("abc"),
        "float": database._episode_label(3.9),
    }
    datasets["decode_json_list"] = {
        "list": database._decode_json_list([1, 2]),
        "json_list": database._decode_json_list("[1,2]"),
        "json_dict": database._decode_json_list('{"a":1}'),
        "bad_json": database._decode_json_list("not json"),
        "empty_str": database._decode_json_list(""),
        "none": database._decode_json_list(None),
        "number": database._decode_json_list(5),
    }

    await database.close_db_pool()
    return datasets


# ──────────────────────────────────────────────────────────────────────────────
# save_progress 语义矩阵（会改库，所以单独在数据库副本上跑）
# ──────────────────────────────────────────────────────────────────────────────


async def _save_progress_matrix(db_path: Path, workdir: Path) -> dict[str, object]:
    """在独立副本上执行 save_progress 的边界矩阵，记录返回值 + 落库结果。"""
    import shutil

    from app import database
    from app.config import settings

    copy_dir = workdir / "_sp_work"
    if copy_dir.exists():
        shutil.rmtree(copy_dir)
    copy_dir.mkdir(parents=True)
    copy_db = copy_dir / WORK_DB_NAME
    shutil.copy2(db_path, copy_db)
    settings.data_dir = str(copy_dir)
    await database.close_db_pool()

    cases = [
        # name, position, duration, stopped
        ("movie_below_threshold", 1079.9, 1200, False),   # 0.8999 < 0.9
        ("movie_exact_threshold", 1080, 1200, False),     # 恰好 0.9 -> played
        ("movie_above_threshold", 1080.1, 1200, False),   # > 0.9
        ("movie_zero_duration", 100, 0, False),           # total=0 -> played=False
        ("movie_negative_position", -50, 1200, False),     # pos 被 clamp 到 0
        ("movie_no_duration_arg", 100, None, False),       # 用 movie.duration
        ("short_at_min", 60, 1200, False),                 # 恰好 60s -> 不是 recent
        ("short_just_over_min", 60.5, 1200, False),        # > 60s -> recent
        ("hour_unit_movie", 5000, 95, False),              # pos>total & total<1000 -> total*60
        ("stopped_flag", 30, 1200, True),                  # stopped 未参与任何判断
    ]

    results: dict[str, object] = {}
    db = await database.get_db()
    cur = await db.execute("SELECT path, id FROM movies ORDER BY path")
    path_to_id = {row["path"]: row["id"] for row in await cur.fetchall()}

    async def snapshot(movie_id: int) -> dict:
        cur = await db.execute(
            "SELECT playback_position_ticks, play_count, is_favorite, played, "
            "last_played_date, updated_at FROM user_data WHERE user_id='web' AND item_id=?",
            (str(movie_id),),
        )
        row = await cur.fetchone()
        cur2 = await db.execute(
            "SELECT tag, created_at FROM tags WHERE movie_id=? ORDER BY tag", (movie_id,)
        )
        tags = [dict(r) for r in await cur2.fetchall()]
        return {"user_data": dict(row) if row else None, "tags": tags}

    for name, position, duration, stopped in cases:
        # 每个用例换一部干净的、没有 user_data 的电影，避免互相污染。
        target = MOVIES[2]  # Gamma：无 user_data、无 tags
        movie_id = path_to_id[target.path]
        await db.execute("DELETE FROM user_data WHERE item_id=?", (str(movie_id),))
        await db.execute("DELETE FROM tags WHERE movie_id=?", (movie_id,))
        await db.commit()
        result = await database.save_progress(movie_id, position=position, duration=duration, stopped=stopped)
        results[name] = {
            "input": {"position": position, "duration": duration, "stopped": stopped},
            "result": result,
            "state": await snapshot(movie_id),
        }

    # 专项：特殊集 -> 清空 user_data，并返回 ignored
    special_id = path_to_id[MOVIES[12].path]
    before = await snapshot(special_id)
    special_result = await database.save_progress(special_id, position=100, duration=1000)
    results["special_ignored"] = {
        "before": before,
        "result": special_result,
        "state": await snapshot(special_id),
    }

    # 专项：不存在的 movie
    results["missing_movie"] = {
        "result": await database.save_progress(999999, position=10, duration=100),
    }

    # 专项：play_count 递增语义（played 0->1 才 +1）
    movie_id = path_to_id[MOVIES[2].path]
    await db.execute("DELETE FROM user_data WHERE item_id=?", (str(movie_id),))
    await db.execute("DELETE FROM tags WHERE movie_id=?", (movie_id,))
    await db.commit()
    steps = []
    for position in (100, 200, 1080, 1100, 1150):
        steps.append({
            "position": position,
            "result": await database.save_progress(movie_id, position=position, duration=1200),
            "state": await snapshot(movie_id),
        })
    results["play_count_progression"] = steps

    # 专项：last_played_date 只在 recent 为真时刷新
    movie_id = path_to_id[MOVIES[2].path]
    await db.execute("DELETE FROM user_data WHERE item_id=?", (str(movie_id),))
    await db.execute("DELETE FROM tags WHERE movie_id=?", (movie_id,))
    await db.commit()
    await database.save_progress(movie_id, position=300, duration=1200)
    cur = await db.execute(
        "SELECT last_played_date FROM user_data WHERE user_id='web' AND item_id=?",
        (str(movie_id),),
    )
    first = dict(await cur.fetchone())
    await db.execute(
        "UPDATE user_data SET last_played_date='2000-01-01 00:00:00' WHERE item_id=?",
        (str(movie_id),),
    )
    await db.commit()
    await database.save_progress(movie_id, position=30, duration=1200)
    cur = await db.execute(
        "SELECT last_played_date FROM user_data WHERE user_id='web' AND item_id=?",
        (str(movie_id),),
    )
    second = dict(await cur.fetchone())
    results["last_played_date_rules"] = {
        "after_recent_true": first,
        "after_recent_false": second,
        "note": "pos=30 < 60 且 played=0 -> recent=False -> last_played_date 保持旧值",
    }

    await database.close_db_pool()
    return results


# ──────────────────────────────────────────────────────────────────────────────
# recent-watched：相对时间夹具（14 天窗口必须相对 datetime('now') 计算）
# ──────────────────────────────────────────────────────────────────────────────


async def _recent_watched_datasets(db_path: Path, workdir: Path) -> dict[str, object]:
    """复制一份库，插入相对时间的用例，验证 14 天窗口与下一步剧集推断。"""
    import shutil

    from app import database
    from app.config import settings

    copy_dir = workdir / "_rw_work"
    if copy_dir.exists():
        shutil.rmtree(copy_dir)
    copy_dir.mkdir(parents=True)
    copy_db = copy_dir / WORK_DB_NAME
    shutil.copy2(db_path, copy_db)
    settings.data_dir = str(copy_dir)
    await database.close_db_pool()

    db = await database.get_db()

    async def add_movie(path: str, code: str, **overrides) -> int:
        columns = {
            "path": path, "code": code, "title": code, "duration": 1200,
            "folder_levels": "", "media_root": MEDIA_ROOT,
            "content_role": "main", "created_at": "2026-01-01 00:00:00",
            "external_audio_tracks": "[]", "cast": "[]", "crew": "[]",
        }
        columns.update(overrides)
        keys = ", ".join(f'"{k}"' for k in columns)
        ph = ",".join("?" * len(columns))
        cur = await db.execute(f"INSERT INTO movies ({keys}) VALUES ({ph})", tuple(columns.values()))
        return int(cur.lastrowid)

    async def set_progress(movie_id: int, ticks: int, played: int, days_ago: int | None):
        if days_ago is None:
            await db.execute(
                """INSERT OR REPLACE INTO user_data
                   (user_id, item_id, playback_position_ticks, play_count, is_favorite, played,
                    last_played_date, updated_at)
                   VALUES ('web', ?, ?, 1, 0, ?, NULL, datetime('now'))""",
                (str(movie_id), ticks, played),
            )
        else:
            await db.execute(
                """INSERT OR REPLACE INTO user_data
                   (user_id, item_id, playback_position_ticks, play_count, is_favorite, played,
                    last_played_date, updated_at)
                   VALUES ('web', ?, ?, 1, 0, ?, datetime('now', ?), datetime('now'))""",
                (str(movie_id), ticks, played, f"-{days_ago} days"),
            )
        await db.commit()

    async def add_watched_tag(movie_id: int, days_ago: int):
        await db.execute(
            "INSERT OR IGNORE INTO tags (movie_id, tag, created_at) VALUES (?,?,datetime('now', ?))",
            (movie_id, "watched", f"-{days_ago} days"),
        )
        await db.commit()

    # 1) 61 秒，1 天前 -> 入选
    fresh = await add_movie(f"{MEDIA_ROOT}/RW/fresh.mkv", "RW-FRESH")
    await set_progress(fresh, 61 * 10_000_000, 0, 1)
    # 2) 61 秒，13 天前 -> 入选（< 14 天）
    thirteen = await add_movie(f"{MEDIA_ROOT}/RW/thirteen.mkv", "RW-13")
    await set_progress(thirteen, 61 * 10_000_000, 0, 13)
    # 3) 61 秒，15 天前 -> 落选（> 14 天）
    stale = await add_movie(f"{MEDIA_ROOT}/RW/stale.mkv", "RW-STALE")
    await set_progress(stale, 61 * 10_000_000, 0, 15)
    # 4) 恰好 60 秒，1 天前 -> 落选（必须 > 60，不是 >=）
    at_min = await add_movie(f"{MEDIA_ROOT}/RW/at-min.mkv", "RW-MIN")
    await set_progress(at_min, 60 * 10_000_000, 0, 1)
    # 5) 61 秒，1 天前，但已 played -> 落选
    played = await add_movie(f"{MEDIA_ROOT}/RW/played.mkv", "RW-PLAYED")
    await set_progress(played, 61 * 10_000_000, 1, 1)
    # 6) 61 秒，1 天前，但带 watched tag -> 落选
    tagged = await add_movie(f"{MEDIA_ROOT}/RW/tagged.mkv", "RW-TAGGED")
    await set_progress(tagged, 61 * 10_000_000, 0, 1)
    await add_watched_tag(tagged, 1)
    # 7) position 恰好 = duration * 0.9，played=0 -> 由进度判为已完成 -> 落选
    exact = await add_movie(f"{MEDIA_ROOT}/RW/exact.mkv", "RW-EXACT")
    await set_progress(exact, 1080 * 10_000_000, 0, 1)
    # 8) position 略低于 0.9 -> 入选
    below = await add_movie(f"{MEDIA_ROOT}/RW/below.mkv", "RW-BELOW")
    await set_progress(below, 1079 * 10_000_000, 0, 1)
    # 9) 时长 < 1000 分钟时按小时放大的兼容分支：duration=95，pos=5000
    #    -> 5000 > 95 且 95<1000 -> total=5700 -> 87.7% < 90% -> 入选
    hour_case = await add_movie(
        f"{MEDIA_ROOT}/RW/hour.mkv", "RW-HOUR", duration=95, folder_levels="RW",
    )
    await set_progress(hour_case, 5000 * 10_000_000, 0, 1)
    # 10) 只带 watched tag、没有任何 user_data -> 不在 activity 集合里（需要 position>60 或 played）
    tag_only = await add_movie(f"{MEDIA_ROOT}/RW/tag-only.mkv", "RW-TAGONLY")
    await add_watched_tag(tag_only, 1)

    # 11) 季内续播：E01 已完成（1 天前），E02/E03 未看 -> 应该推荐 E02
    season_one_1 = await add_movie(
        f"{MEDIA_ROOT}/RWShow/S01/E01.mkv", "RW-S01E01", title="RW Show",
        folder_levels="RWShow/S01", tmdb_id=7001, tmdb_type="tv", tmdb_season=1,
        tmdb_episode=1, clean_title="RW Show", display_title="RW Show - EP01",
    )
    season_one_2 = await add_movie(
        f"{MEDIA_ROOT}/RWShow/S01/E02.mkv", "RW-S01E02", title="RW Show",
        folder_levels="RWShow/S01", tmdb_id=7001, tmdb_type="tv", tmdb_season=1,
        tmdb_episode=2, clean_title="RW Show", display_title="RW Show - EP02",
    )
    await add_movie(
        f"{MEDIA_ROOT}/RWShow/S01/E03.mkv", "RW-S01E03", title="RW Show",
        folder_levels="RWShow/S01", tmdb_id=7001, tmdb_type="tv", tmdb_season=1,
        tmdb_episode=3, clean_title="RW Show", display_title="RW Show - EP03",
    )
    await set_progress(season_one_1, 1100 * 10_000_000, 1, 1)

    # 12) 一整季都看完 -> 不推荐
    done_1 = await add_movie(
        f"{MEDIA_ROOT}/DoneShow/S01/E01.mkv", "DONE-S01E01", title="Done Show",
        folder_levels="DoneShow/S01", tmdb_id=7002, tmdb_type="tv", tmdb_season=1,
        tmdb_episode=1, clean_title="Done Show", display_title="Done Show - EP01",
    )
    done_2 = await add_movie(
        f"{MEDIA_ROOT}/DoneShow/S01/E02.mkv", "DONE-S01E02", title="Done Show",
        folder_levels="DoneShow/S01", tmdb_id=7002, tmdb_type="tv", tmdb_season=1,
        tmdb_episode=2, clean_title="Done Show", display_title="Done Show - EP02",
    )
    await set_progress(done_1, 1200 * 10_000_000, 1, 2)
    await set_progress(done_2, 1200 * 10_000_000, 1, 2)

    # 13) 完成的集是 15 天前 -> activity 过滤把它排除，不会推荐下一集
    old_1 = await add_movie(
        f"{MEDIA_ROOT}/OldShow/S01/E01.mkv", "OLD-S01E01", title="Old Show",
        folder_levels="OldShow/S01", tmdb_id=7003, tmdb_type="tv", tmdb_season=1,
        tmdb_episode=1, clean_title="Old Show", display_title="Old Show - EP01",
    )
    await add_movie(
        f"{MEDIA_ROOT}/OldShow/S01/E02.mkv", "OLD-S01E02", title="Old Show",
        folder_levels="OldShow/S01", tmdb_id=7003, tmdb_type="tv", tmdb_season=1,
        tmdb_episode=2, clean_title="Old Show", display_title="Old Show - EP02",
    )
    await set_progress(old_1, 1200 * 10_000_000, 1, 15)

    # 14) folder 分组（无 tmdb）：E01 看完 -> 推荐 E02
    folder_1 = await add_movie(
        f"{MEDIA_ROOT}/FolderShow/f1.mkv", "FOLDER-1", title="Folder Show",
        folder_levels="FolderShow", episode_number=1, clean_title="Folder Show",
        display_title="Folder Show - EP01",
    )
    await add_movie(
        f"{MEDIA_ROOT}/FolderShow/f2.mkv", "FOLDER-2", title="Folder Show",
        folder_levels="FolderShow", episode_number=2, clean_title="Folder Show",
        display_title="Folder Show - EP02",
    )
    await set_progress(folder_1, 1200 * 10_000_000, 1, 1)

    # 15) path 分组（folder_levels 为空、有 episode_number）
    path_1 = await add_movie(
        f"{MEDIA_ROOT}/PathShow/p1.mkv", "PATH-1", title="Path Show",
        folder_levels="", episode_number=1, clean_title="Path Show",
        display_title="Path Show - EP01",
    )
    await add_movie(
        f"{MEDIA_ROOT}/PathShow/p2.mkv", "PATH-2", title="Path Show",
        folder_levels="", episode_number=2, clean_title="Path Show",
        display_title="Path Show - EP02",
    )
    await set_progress(path_1, 1200 * 10_000_000, 1, 1)

    # 16) 特殊集：即使有进度也不能进入继续观看
    special = await add_movie(
        f"{MEDIA_ROOT}/RW/sp/special.mkv", "RW-SPECIAL", title="RW Special",
        folder_levels="RW/sp", content_role="special", special_parent_levels="RW",
        duration=1200,
    )
    await set_progress(special, 120 * 10_000_000, 0, 1)

    datasets: dict[str, object] = {
        "recent_all": await database.get_recent_watched(limit=500),
        "recent_first_3": await database.get_recent_watched(limit=3),
        "recent_offset_2": await database.get_recent_watched(limit=3, offset=2),
        "recent_missing_root": await database.get_recent_watched(media_root="/media/none", limit=50),
        "recent_negative_limit": await database.get_recent_watched(limit=-5),
        "recent_zero_limit": await database.get_recent_watched(limit=0),
    }

    await database.close_db_pool()
    return datasets


# ──────────────────────────────────────────────────────────────────────────────
# 主流程
# ──────────────────────────────────────────────────────────────────────────────


async def _run(out_dir: Path) -> int:
    workdir = out_dir / ".work"
    workdir.mkdir(parents=True, exist_ok=True)
    build_dir = workdir / "build"
    seed = _install_deterministic_random()
    db_path = await _build_database(build_dir)

    # 建库完成后再重设随机种子：任何残留的随机调用都在确定点复位。
    import random as _random
    _random.seed(seed)

    datasets: dict[str, object] = {}
    datasets.update(await _query_datasets(db_path))
    datasets["recent_watched_matrix"] = await _recent_watched_datasets(db_path, workdir)
    datasets["save_progress_matrix"] = await _save_progress_matrix(db_path, workdir)

    # 数据库 schema 快照（表 + 列），Rust 的 init_schema 必须生成完全相同的结构。
    import sqlite3
    conn = sqlite3.connect(str(db_path))
    schema_rows = conn.execute(
        "SELECT type, name, tbl_name, sql FROM sqlite_master "
        "WHERE name NOT LIKE 'sqlite_%' ORDER BY type, name"
    ).fetchall()
    schema = [
        {"type": r[0], "name": r[1], "tbl_name": r[2], "sql": r[3]} for r in schema_rows
    ]
    table_columns = {}
    for table in sorted({r[2] for r in schema_rows if r[0] == "table"}):
        table_columns[table] = [
            {
                "cid": c[0], "name": c[1], "type": c[2], "notnull": c[3],
                "dflt_value": c[4], "pk": c[5],
            }
            for c in conn.execute(f'PRAGMA table_info("{table}")').fetchall()
        ]
    conn.close()
    datasets["schema"] = {"sqlite_master": schema, "table_info": table_columns}

    # 金标数据库本身：复制到 out_dir 顶层（去掉 WAL 副作用），并记录 sha256。
    import shutil
    final_db = out_dir / DB_NAME
    shutil.copy2(db_path, final_db)
    conn = sqlite3.connect(str(final_db))
    now_epoch = int(
        datetime.strptime(_sqlite_now(conn), "%Y-%m-%d %H:%M:%S")
        .replace(tzinfo=timezone.utc)
        .timestamp()
    )
    conn.close()
    # 删除 work 目录，避免把临时文件（以及 _sp_work / _rw_work）提交进仓库
    shutil.rmtree(workdir, ignore_errors=True)

    for key in sorted(datasets):
        (out_dir / f"{key}.json").write_text(
            _canonical_json(_normalize_timestamps(datasets[key], now_epoch)),
            encoding="utf-8",
        )

    # 每个输出文件的 sha256 汇总，便于一次比对全部文件。
    file_hashes = {}
    for path in sorted(out_dir.glob("*.json")):
        if path.name == "MANIFEST.json":
            continue
        file_hashes[path.name] = _sha256_file(path)

    aggregate = _sha256_text(
        "".join(f"{name}:{sha}\n" for name, sha in sorted(file_hashes.items()))
        + f"{DB_NAME}:{_sha256_file(final_db)}\n"
    )

    manifest = {
        "topic": "catalog_queries",
        "generator": "tools/golden/catalog_queries.py",
        "generator_version": GENERATOR_VERSION,
        "generator_sha256": _sha256_file(Path(__file__).resolve()),
        "baseline_commit": BASELINE_COMMIT,
        "generation_command": (
            "PYTHONPATH=backend TZ=UTC python3.11 -I "
            "tools/golden/catalog_queries.py --out fixtures/golden/catalog_queries/"
        ),
        "python_version": sys.version.split()[0],
        "python_implementation": sys.implementation.name,
        "deterministic_random_seed": seed,
        "database": {
            "file": DB_NAME,
            "bytes": final_db.stat().st_size,
            "sha256": _sha256_file(final_db),
            "movie_rows": len(MOVIES),
            "tag_rows": len(TAGS),
            "user_data_rows": len(USER_DATA),
        },
        "dataset_count": len(datasets),
        "datasets": sorted(datasets),
        "output_sha256": file_hashes,
        "aggregate_sha256": aggregate,
    }
    (out_dir / "MANIFEST.json").write_text(_canonical_json(manifest), encoding="utf-8")

    print(f"wrote {len(datasets)} datasets + {DB_NAME} to {out_dir}")
    print(f"aggregate_sha256={aggregate}")
    print(f"database_sha256={manifest['database']['sha256']}")
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", required=True, help="output directory for golden JSON")
    args = parser.parse_args(argv)

    if os.environ.get("TZ") != "UTC":
        print(
            "warning: TZ is not UTC; golden output can depend on the local timezone",
            file=sys.stderr,
        )

    out_dir = Path(args.out)
    out_dir.mkdir(parents=True, exist_ok=True)
    return asyncio.run(_run(out_dir))


if __name__ == "__main__":
    raise SystemExit(main())
