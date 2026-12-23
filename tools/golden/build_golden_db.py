#!/usr/bin/env python3.11
"""A5 · 金标数据库生成器（扫描 A4 夹具 → A7 回放刮削 → 用户态副本 → 规范化导出）

产出（默认 `fixtures/db/`）：

| 文件 | 内容 |
|---|---|
| `golden.db` | 冻结 Python 扫描 A4 夹具并离线刮削后的完整数据库 |
| `user-state.db` | `golden.db` 的副本，再用**冻结 Python 的真实写入 API** 加上观看进度、收藏、已看、分类、标签 |
| `exports/<db>/<table>.jsonl` | 规范化导出：按 path / 自然键排序、墙钟时间归一化、UTF-8 |
| `exports/MANIFEST.json` | 每个导出文件的 sha256 + 合并 sha256（重复生成的验收依据） |
| `MANIFEST.json` | 输入 / 命令 / 环境 / 回放命中与未命中 / 各表行数 / 刮削结果 |

## 三条硬约束（08-verification.md §3、06-collaboration.md 红线 13）

1. **不访问真实网络**：必须设置 `MT_NET_OFFLINE=1`，否则脚本以退出码 2 结束；
   上游一律走 `upstream_replay` 的回放表，`guard_offline()` 把原生 socket 连接封死。
   回放未命中时 `ReplayTransport` 抛 `OfflineMissError`，**绝不回落联网**（这个脚本
   实测有未命中，见 MANIFEST 的 `replay.miss_keys`）。
2. **不依赖本机时区**：脚本把 `TZ` 设成 `UTC` 并 `tzset()`，再断言
   `datetime.fromtimestamp(1577836800)` 正好是 `2020-01-01 00:00:00`。
3. **不 touch 夹具**：扫描只读仓库里的 `fixtures/media/`；为了得到固定 mtime，
   脚本先按 `fixtures/media/MANIFEST.json` 把夹具复制成一份**只读镜像**，
   逐个文件校验 sha256，再把文件和目录的 mtime 复原成 `1577836800`。

## 为什么要镜像，而不是直接扫 `fixtures/media/`

`scanner.py:181` 用**目录** mtime 生成 `movies.created_at`。git 不保存 mtime：
本 worktree 里 `fixtures/media/**` 实际是 `1792528829`（checkout 时刻），
而 A4 的 MANIFEST 声明的是 `1577836800`（`2020-01-01T00:00:00Z`）。
直接扫描会让 `created_at` 随着 checkout 时间漂移，金标就不可复现。

镜像的做法把"夹具内容"和"夹具 mtime"都钉死在 A4 的声明的值上，
并且**不修改仓库里的任何文件**。镜像以 `fixtures/media` 为相对根目录，
脚本在生成期间把工作目录切到镜像根，因此库里存的是 `fixtures/media/...`
这样的**仓库相对路径**（脱敏要求），换 worktree 重新生成结果完全一致。

## 为什么导出要归一化墙钟时间

冻结 Python 在若干列里写 `datetime('now')`：`movies.updated_at`、
`user_data.updated_at` / `last_played_date`、`tags.created_at`、`categories.created_at`、
`folder_special_settings.updated_at`、`scraper_cache.fetched_at`。这些值逐次运行必然不同，
而且 `get_recent_watched` 依赖它们与 `datetime('now','-14 days')` 的相对关系，
**不能**改成写死的绝对时间（否则续播窗口失效）。因此：

- **数据库内容**保留真实墙钟值（Python 写什么就是什么）；
- **导出**把这些列换成相对标记 `<now>` / `<now-3d>`（算法与 B6
  `tools/golden/catalog_queries.py:_relative_token` 相同），使重复生成的导出逐字节一致。

`movies.created_at` **不归一化**：它必须恒为 `2020-01-01 00:00:00`，这是
"UTC 时区行为"的金标证据，脚本对其做硬断言。

## 用法

```bash
# 生成 + 导出（默认写到 fixtures/db）
TZ=UTC MT_NET_OFFLINE=1 python3.11 -I tools/golden/build_golden_db.py

# 重复生成自检：在临时目录连跑两次，比较导出 sha256（不写 fixtures/db）
TZ=UTC MT_NET_OFFLINE=1 python3.11 -I tools/golden/build_golden_db.py --check

# 只校验已提交的金标能否被当前（冻结）Python 复现
TZ=UTC MT_NET_OFFLINE=1 python3.11 -I tools/golden/build_golden_db.py --verify
```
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
from datetime import datetime, timezone
from pathlib import Path

# ── 0. 运行环境：先把时区钉成 UTC，再 import 冻结的 Python ────────────────────
if not os.environ.get("TZ"):
    os.environ["TZ"] = "UTC"
try:
    time.tzset()  # POSIX：让 datetime.fromtimestamp 立刻采用 TZ
except AttributeError:  # pragma: no cover - Windows
    pass

sys.path.insert(0, str(Path(__file__).resolve().parent))
import python_source  # noqa: E402

_REPO_ROOT = Path(__file__).resolve().parents[2]
_BACKEND_DIR = python_source.root() / "backend"
_TOOLS_GOLDEN_DIR = _REPO_ROOT / "tools" / "golden"
for _p in (str(_TOOLS_GOLDEN_DIR), str(_BACKEND_DIR)):
    if _p not in sys.path:
        sys.path.insert(0, _p)

BASELINE_COMMIT = "7975fff6be395f3505728a189ac67b1c86ff1b74"
GENERATOR_VERSION = 2
SCHEMA = "mediatree.golden.db/1"

MEDIA_ROOT_REL = "fixtures/media"          # 仓库相对路径：写进库、也是镜像里的相对根
A4_MANIFEST_SHA256 = "d78b5e540db1e18edf72c6656394fb5e1e67db0dbae466a7331ba28c26844532"
FIXED_FIXTURE_MTIME = 1577836800           # A4：2020-01-01T00:00:00Z
EXPECTED_CREATED_AT = "2020-01-01 00:00:00"
# A4 清单里唯一一个在干净 checkout 中必然缺席的条目（macOS 元数据，被 .gitignore 忽略）
IGNORED_FIXTURE_PLACEHOLDER = ".DS_Store"

# 墙钟列：导出时归一化成 <now> 相对标记（见文件头说明）
WALLCLOCK_COLUMNS: dict[str, tuple[str, ...]] = {
    "movies": ("updated_at",),
    "user_data": ("updated_at", "last_played_date"),
    "tags": ("created_at",),
    "categories": ("created_at",),
    "folder_special_settings": ("updated_at",),
    "scraper_cache": ("fetched_at",),
    "javdb_cache": ("fetched_at",),
    "scraper_plugins": ("installed_at", "updated_at"),
}

# 导出哪些表、按什么键排序（顺序即导出顺序）
#   "@xxx" 是 JOIN 出来的别名列（用于“按 path 对齐”）
TABLE_ORDER: dict[str, tuple[str, ...]] = {
    "movies": ("path",),
    "tags": ("@movie_path", "tag"),
    "user_data": ("@item_path", "user_id"),
    "categories": ("name", "id"),
    "library_passwords": ("media_root",),
    "library_settings": ("media_root",),
    "folder_special_settings": ("media_root", "folder_levels"),
    "scraper_cache": ("source", "query"),
    "scraper_plugins": ("name",),
    "javdb_cache": ("code",),
    "config": ("key",),
}

DERIVED_SQL: dict[str, str] = {
    "tags": '(SELECT m.path FROM movies m WHERE m.id = t.movie_id) AS movie_path',
    "user_data": ('(SELECT m.path FROM movies m WHERE CAST(m.id AS TEXT) = t.item_id) '
                  'AS item_path'),
}

_TS_WINDOW_SECONDS = 60 * 24 * 3600  # 只归一化 ±60 天内的时间戳，避免误伤剧情里的日期
_NOW_TOLERANCE_SECONDS = 300         # 生成窗口内的时间戳统一记为 <now>（吸收运行耗时）


class GoldenDbError(RuntimeError):
    """生成流程中的可解释失败（脚本以非零码退出）。"""


# ── 小工具 ──────────────────────────────────────────────────────────────────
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


def _rel_token(value: str, now_epoch: int) -> str | None:
    """把 `datetime('now')` 派生出来的时间戳换成相对标记（算法与 B6 一致）。

    `tolerance` 用来吸收"写库"与"导出"之间几秒的运行耗时：`datetime('now')`
    写出来的值永远落在生成窗口内，把它们统一成 `<now>`，导出才不会因为
    某次运行慢了两秒而变成 `<now-2s>`。
    """
    if not isinstance(value, str):
        return None
    try:
        epoch = int(
            datetime.strptime(value, "%Y-%m-%d %H:%M:%S").replace(tzinfo=timezone.utc).timestamp()
        )
    except ValueError:
        return None
    delta = epoch - now_epoch
    if abs(delta) > _TS_WINDOW_SECONDS:
        return None
    if abs(delta) <= _NOW_TOLERANCE_SECONDS:
        return "<now>"
    if delta % 86400 == 0:
        return f"<now{delta // 86400:+d}d>"
    if delta % 3600 == 0:
        return f"<now{delta // 3600:+d}h>"
    return f"<now{delta:+d}s>"


def _require_offline() -> None:
    if os.environ.get("MT_NET_OFFLINE") != "1":
        raise GoldenDbError(
            "必须设置 MT_NET_OFFLINE=1（06-collaboration.md 红线 13：测试不允许访问真实网络）。\n"
            "  正确用法：TZ=UTC MT_NET_OFFLINE=1 python3.11 -I tools/golden/build_golden_db.py"
        )


def _assert_utc() -> None:
    probe = datetime.fromtimestamp(FIXED_FIXTURE_MTIME).strftime("%Y-%m-%d %H:%M:%S")
    if probe != EXPECTED_CREATED_AT:
        raise GoldenDbError(
            "时区不是 UTC：datetime.fromtimestamp(1577836800) = "
            f"{probe!r}，期望 {EXPECTED_CREATED_AT!r}。请用 `TZ=UTC` 运行。"
        )
    offset = datetime.now().astimezone().utcoffset()
    if offset is None or offset.total_seconds() != 0:
        raise GoldenDbError(f"本机 UTC 偏移不是 0：{offset!r}。请用 `TZ=UTC` 运行。")


# ── 1. 夹具镜像（内容 + mtime 都按 A4 的声明复原）────────────────────────────
def _materialize_media_mirror(mirror_root: Path) -> dict:
    """把 fixtures/media 复制成镜像，校验 sha256 并复原 mtime。返回统计。"""
    manifest_path = _REPO_ROOT / MEDIA_ROOT_REL / "MANIFEST.json"
    if not manifest_path.exists():
        raise GoldenDbError(f"缺少 A4 清单：{manifest_path}")
    manifest_sha = _sha256_file(manifest_path)
    if manifest_sha != A4_MANIFEST_SHA256:
        raise GoldenDbError(
            "A4 的 fixtures/media/MANIFEST.json 与任务卡记录不一致：\n"
            f"  期望 {A4_MANIFEST_SHA256}\n  实际 {manifest_sha}\n"
            "夹具被改过就必须重新评审金标（并同步 A4 卡）。"
        )
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    if manifest.get("baseline_commit") != BASELINE_COMMIT:
        raise GoldenDbError(
            f"A4 清单的基线 commit 不是 {BASELINE_COMMIT}：{manifest.get('baseline_commit')}"
        )

    media_dir = mirror_root / MEDIA_ROOT_REL
    if mirror_root.exists():
        shutil.rmtree(mirror_root)
    media_dir.mkdir(parents=True, exist_ok=True)

    src_root = _REPO_ROOT / MEDIA_ROOT_REL
    mismatched: list[str] = []
    missing: list[str] = []
    total_bytes = 0
    copied: list[dict] = []
    for entry in manifest["files"]:
        rel = entry["path"]
        src = src_root / rel
        dst = media_dir / rel
        if not src.exists():
            # A4 清单里有且只有一个条目在干净 checkout 中必然缺席：
            # `Movies/.DS_Store`（macOS 元数据，.gitignore 第 5 行已忽略）。
            # 它对金标没有任何影响：`Movies/` 目录下没有视频文件，
            # scan_media 根本不会为该目录建行。见 A5.md 的“A4 清单差异”。
            if Path(rel).name == IGNORED_FIXTURE_PLACEHOLDER:
                missing.append(rel)
                continue
            raise GoldenDbError(
                f"A4 清单里声明的文件不存在：{src}\n"
                "  只有 .DS_Store 允许缺席（被 .gitignore 忽略）；其他文件缺失说明夹具不完整。"
            )
        dst.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(src, dst)
        actual = _sha256_file(dst)
        if actual != entry["sha256"]:
            mismatched.append(f"{rel}（清单 {entry['sha256']} / 实际 {actual}）")
        total_bytes += dst.stat().st_size
        copied.append(entry)

    if mismatched:
        raise GoldenDbError("镜像文件的 sha256 与 A4 清单不符：\n  " + "\n  ".join(mismatched[:5]))

    # 目录（含空目录）先建出来，再统一设 mtime
    for rel in manifest["directories"]:
        (media_dir / rel).mkdir(parents=True, exist_ok=True)

    # mtime：先文件后目录（写子项会刷新父目录 mtime），目录按深度倒序
    for entry in copied:
        os.utime(media_dir / entry["path"], (FIXED_FIXTURE_MTIME, FIXED_FIXTURE_MTIME))
    dirs = sorted(manifest["directories"], key=lambda p: p.count("/"), reverse=True)
    for rel in dirs:
        os.utime(media_dir / rel, (FIXED_FIXTURE_MTIME, FIXED_FIXTURE_MTIME))
    os.utime(media_dir, (FIXED_FIXTURE_MTIME, FIXED_FIXTURE_MTIME))

    # 自检：镜像里每个文件/目录的 mtime 都必须是固定值
    wrong = [
        str(p.relative_to(media_dir))
        for p in [media_dir, *(media_dir / r for r in dirs),
                  *(media_dir / e["path"] for e in copied)]
        if int(os.stat(p).st_mtime) != FIXED_FIXTURE_MTIME
    ]
    if wrong:
        raise GoldenDbError(f"镜像有 {len(wrong)} 个条目 mtime 不固定：{wrong[:5]}")

    return {
        "source_manifest_sha256": manifest_sha,
        "files_declared": len(manifest["files"]),
        "files_mirrored": len(copied),
        "files_absent_ignored": missing,
        "directories": len(manifest["directories"]) + 1,
        "bytes": total_bytes,
        "mirror_root": str(mirror_root),
    }


# ── 2. 冻结 Python 的离线建库 ────────────────────────────────────────────────
_SOCKET_ATTEMPTS: list[str] = []
_guard_installed = False


def _install_offline_guard() -> list[str]:
    """装上 A7 的 guard_offline，并记录“被拦下的真实连接尝试”。

    `guard_offline()` 把 `socket.socket.connect` / `socket.create_connection` 换成
    直接抛错的函数；这里再包一层计数器，用来证明生成过程中**没有任何一次**真实连接尝试。
    幂等：重复调用只装一次，避免包装层叠加。
    """
    global _guard_installed

    import socket

    import upstream_replay

    if _guard_installed:
        return _SOCKET_ATTEMPTS

    upstream_replay.guard_offline()  # 只装一次：重复调用会把计数包装层覆盖掉
    inner_connect = socket.socket.connect
    inner_create = socket.create_connection

    def counting_connect(self, address, *args, **kwargs):
        _SOCKET_ATTEMPTS.append(str(address))
        return inner_connect(self, address, *args, **kwargs)

    def counting_create(address, *args, **kwargs):
        _SOCKET_ATTEMPTS.append(str(address))
        return inner_create(address, *args, **kwargs)

    socket.socket.connect = counting_connect
    socket.create_connection = counting_create
    _guard_installed = True
    return _SOCKET_ATTEMPTS


def _negative_control_offline_guard() -> dict:
    """负向对照：守卫装好之后，直连真实上游必须被拦下。"""
    import socket

    import upstream_replay

    try:
        socket.create_connection(("api.themoviedb.org", 443), timeout=1)
    except upstream_replay.OfflineMissError as exc:
        return {"blocked": True, "error_type": "OfflineMissError", "message": str(exc)[:160]}
    except Exception as exc:  # 任何其他异常都不算“被守卫拦下”
        return {"blocked": False, "error_type": type(exc).__name__, "message": str(exc)[:160]}
    return {"blocked": False, "error_type": None,
            "message": "连接居然成功了 —— 守卫没有生效，必须中止生成"}


async def _scan_and_scrape(data_dir: Path, mirror_root: Path) -> tuple[Path, dict]:
    """在镜像根里按仓库相对路径扫描 + 刮削。全程走冻结 Python 的真实代码路径。"""
    import upstream_replay

    from app import database, scanner
    from app.config import settings

    data_dir.mkdir(parents=True, exist_ok=True)
    settings.data_dir = str(data_dir)
    # 回放层按 URL 命中，与令牌值无关；这里只让 _has_tmdb_auth() 为真。
    settings.tmdb_access_token = "replay-placeholder-token-0123456789abcdef"

    tape = upstream_replay.Tape(_REPO_ROOT / "fixtures" / "upstream")
    socket_attempts = _install_offline_guard()   # 原生 socket 直接抛错（并计数）
    upstream_replay.install_on_httpx(tape, allow_live=False)  # 未命中即抛错，绝不联网

    await database.close_db_pool()
    await database.init_db()
    await database.save_library_settings(
        {"media_root": MEDIA_ROOT_REL, "scraper": "auto", "tmdb_key": "", "enabled": 1}
    )

    previous_cwd = os.getcwd()
    os.chdir(mirror_root)  # 让 fixtures/media 这类相对路径解析到镜像里固定 mtime 的树
    try:
        items = scanner.scan_media(root=MEDIA_ROOT_REL)
        if not items:
            raise GoldenDbError("scan_media 没有返回任何条目，检查镜像是否生成成功")

        # 按 path 排序后入库：movies.id 由 AUTOINCREMENT 决定，排序保证两次生成 id 相同
        items.sort(key=lambda row: row["path"])
        for item in items:
            await database.upsert_movie(item)

        hits_before, misses_before = len(tape.hits), len(tape.misses)
        await scanner.scrape_for_library(MEDIA_ROOT_REL)
    finally:
        os.chdir(previous_cwd)

    db = await database.get_db()
    cur = await db.execute(
        """SELECT folder_levels, title, original_title, tmdb_id, tmdb_type,
                  tmdb_season, tmdb_episode, cover_local, cover_remote, source_id,
                  scraper_source, genre, overview, release_date, duration, status
           FROM movies
           WHERE media_root=? AND COALESCE(content_role, 'main') != 'special'
           ORDER BY folder_levels, path""",
        (MEDIA_ROOT_REL,),
    )
    scraped: dict[str, list[dict]] = {}
    for row in await cur.fetchall():
        record = dict(row)
        if record.get("scraper_source"):
            scraped.setdefault(record["folder_levels"], []).append(record)

    stats = {
        "media_root": MEDIA_ROOT_REL,
        "scanned_items": len(items),
        "replay_hits": len(tape.hits) - hits_before,
        "replay_misses": len(tape.misses) - misses_before,
        "replay_hit_keys": sorted(tape.hits),
        "replay_miss_keys": sorted(tape.misses),
        "replay_tape_size": len(tape),
        "socket_connect_attempts": list(socket_attempts),
        "scraped_folders": scraped,
        "table_counts": await _table_counts(database),
    }
    await database.close_db_pool()
    upstream_replay.uninstall_from_httpx()
    return Path(settings.db_path), stats


async def _table_counts(database) -> dict[str, int]:
    db = await database.get_db()
    cur = await db.execute("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")
    counts: dict[str, int] = {}
    for row in await cur.fetchall():
        name = row["name"]
        if name.startswith("sqlite_"):
            continue
        c = await db.execute(f'SELECT COUNT(*) AS c FROM "{name}"')
        counts[name] = (await c.fetchone())["c"]
    return counts


# ── 3. 用户态副本（全部走冻结 Python 的写入 API）─────────────────────────────
# 这里只有本地写操作，不碰网络。
USER_STATE_PLAN: dict[str, object] = {
    "favorite": [
        "fixtures/media/Anime/Movie [tmdbid=603]/Movie [tmdbid=603].mkv",
        "fixtures/media/JAV/SNIS-001/SNIS-001.mkv",
    ],
    "extra_tags": [
        ("fixtures/media/Movies/2019/The.Matrix.1999.1080p.BluRay.x264/"
         "The.Matrix.1999.1080p.BluRay.x264.mkv", "重温"),
        ("fixtures/media/Anime/[VCB-Studio] Sword Art Online [Ma10p_1080p]/"
         "[VCB-Studio] Sword Art Online [01][Ma10p_1080p][x265_flac].mkv", "重温"),
    ],
    # (path, position, duration)
    "progress": [
        # 已完成（>=0.9）：played=1、进度清零、自动补 tags('watched')
        ("fixtures/media/Movies/TV [tmdbid=tv:1399]/Game.of.Thrones.S01E01.mkv", 5000.0, 5200.0),
        # 续播中：position > 60s 且未完成
        ("fixtures/media/Anime/Movie [tmdbid=603]/Movie [tmdbid=603].mkv", 1800.0, 8160.0),
        # 边界：恰好 60.0 秒 —— save_progress 用 `>` 判定，不计入“最近”
        ("fixtures/media/Edge Cases/单视频目录/单视频.mkv", 60.0, 1440.0),
        # 边界：30 秒
        ("fixtures/media/中文目录/电视剧/第一季/中文剧名 第一集.mkv", 30.0, 1440.0),
        # duration=None → 退回 movies.duration 的兜底分支
        ("fixtures/media/JAV/SNIS-001/SNIS-001.mkv", 300.0, None),
        # 特殊集（content_role=special）：走“忽略”分支，不建行、不写 tag
        ("fixtures/media/Anime/葬送的芙莉莲/sp/葬送的芙莉莲 NCED.mkv", 120.0, 1440.0),
    ],
    "watched_tag": [
        "fixtures/media/Movies/2019/The.Matrix.1999.1080p.BluRay.x264/"
        "The.Matrix.1999.1080p.BluRay.x264.mkv",
    ],
    # (分类名, 来源): favorite = 收藏条目; anime = Anime/ 下全部; empty = 空列表
    "categories": [
        ("动画收藏", "favorite"),
        ("全部动画", "anime"),
        ("空分类", "empty"),
    ],
    "show_specials": [(MEDIA_ROOT_REL, "Anime/葬送的芙莉莲", 1)],
    "folder_tag": ("Anime/葬送的芙莉莲", "favorite", True),
}


async def _build_user_state_db(golden_db: Path, workdir: Path) -> tuple[Path, dict]:
    """复制 golden.db，再用真实写入 API 造出“用户态”。"""
    from app import database
    from app.config import settings

    data_dir = workdir / "user-data"
    data_dir.mkdir(parents=True, exist_ok=True)
    for suffix in ("", "-wal", "-shm"):
        stale = Path(str(data_dir / "browser.db") + suffix)
        if stale.exists():
            stale.unlink()
    _copy_db(golden_db, data_dir / "browser.db")

    settings.data_dir = str(data_dir)
    await database.close_db_pool()
    db = await database.get_db()

    cur = await db.execute("SELECT id, path FROM movies")
    rows = await cur.fetchall()
    id_by_path = {row["path"]: row["id"] for row in rows}

    def _id(rel_path: str) -> int:
        if rel_path not in id_by_path:
            raise GoldenDbError(f"夹具路径不在金标库里：{rel_path}")
        return id_by_path[rel_path]

    applied: dict[str, list] = {"favorite": [], "extra_tags": [], "progress": [],
                                "watched_tag": [], "categories": []}

    for rel_path in USER_STATE_PLAN["favorite"]:  # type: ignore[union-attr]
        movie_id = _id(rel_path)
        await database.add_tag(movie_id, "favorite")
        applied["favorite"].append({"path": rel_path, "id": movie_id})

    for rel_path, tag in USER_STATE_PLAN["extra_tags"]:  # type: ignore[union-attr]
        movie_id = _id(rel_path)
        await database.add_tag(movie_id, tag)
        applied["extra_tags"].append({"path": rel_path, "id": movie_id, "tag": tag})

    for rel_path, position, duration in USER_STATE_PLAN["progress"]:  # type: ignore[union-attr]
        movie_id = _id(rel_path)
        result = await database.save_progress(movie_id, position, duration)
        applied["progress"].append({
            "path": rel_path, "id": movie_id, "position": position,
            "duration": duration, "result": result,
        })

    for rel_path in USER_STATE_PLAN["watched_tag"]:  # type: ignore[union-attr]
        movie_id = _id(rel_path)
        await database.add_tag(movie_id, "watched")
        applied["watched_tag"].append({"path": rel_path, "id": movie_id})

    favorite_ids = [row["id"] for row in applied["favorite"]]
    anime_ids = [movie_id for path, movie_id in sorted(id_by_path.items(), key=lambda kv: kv[1])
                 if path.startswith(f"{MEDIA_ROOT_REL}/Anime/")]
    for name, source in USER_STATE_PLAN["categories"]:  # type: ignore[union-attr]
        movie_ids = {"favorite": favorite_ids, "empty": [], "anime": anime_ids}[source]
        saved = await database.save_category({"name": name, "movie_ids": movie_ids})
        applied["categories"].append(
            {"name": name, "id": saved.get("id"), "movie_ids": movie_ids}
        )

    for media_root, folder_levels, show in USER_STATE_PLAN["show_specials"]:  # type: ignore[union-attr]
        await db.execute(
            """INSERT OR REPLACE INTO folder_special_settings
               (media_root, folder_levels, show_specials, updated_at)
               VALUES (?,?,?,datetime('now'))""",
            (media_root, folder_levels, show),
        )
    await db.commit()

    folder_levels, tag, add = USER_STATE_PLAN["folder_tag"]  # type: ignore[misc]
    await database.set_folder_tag(folder_levels, tag, add, media_root=MEDIA_ROOT_REL)

    counts = await _table_counts(database)
    await database.close_db_pool()
    return data_dir / "browser.db", {"applied": applied, "table_counts": counts}


def _copy_db(src: Path, dst: Path) -> None:
    """用 SQLite 在线备份 API 复制，避免半写状态。"""
    dst.parent.mkdir(parents=True, exist_ok=True)
    source = sqlite3.connect(str(src))
    try:
        target = sqlite3.connect(str(dst))
        try:
            source.backup(target)
        finally:
            target.close()
    finally:
        source.close()


# ── 4. 规范化导出 ───────────────────────────────────────────────────────────
def _table_columns(conn: sqlite3.Connection, table: str) -> list[str]:
    return [row[1] for row in conn.execute(f'PRAGMA table_info("{table}")').fetchall()]


def export_db(db_path: Path, out_dir: Path, *, now_epoch: int) -> dict:
    """把数据库导出成按键排序的 JSONL，返回 {"tables": {...}, "combined_sha256": str}。"""
    out_dir.mkdir(parents=True, exist_ok=True)
    for stale in out_dir.glob("*.jsonl"):
        stale.unlink()

    conn = sqlite3.connect(str(db_path))
    conn.row_factory = sqlite3.Row
    tables: dict[str, dict] = {}
    digest_lines: list[str] = []
    try:
        existing = {row[0] for row in conn.execute(
            "SELECT name FROM sqlite_master WHERE type='table'"
        ).fetchall()}
        for table, order_spec in TABLE_ORDER.items():
            if table not in existing:
                tables[table] = {"rows": 0, "sha256": _sha256_text(""), "skipped": "table-missing"}
                digest_lines.append(f"{table}.jsonl {tables[table]['sha256']} 0")
                continue

            columns = _table_columns(conn, table)
            derived = DERIVED_SQL.get(table)
            select_cols = [f't."{col}"' if derived else f'"{col}"' for col in columns]
            if derived:
                select_cols.append(derived)
            sql = f'SELECT {", ".join(select_cols)} FROM "{table}"'
            if derived:
                sql += " AS t"
            rows = [dict(row) for row in conn.execute(sql).fetchall()]

            def sort_key(row: dict, spec=order_spec) -> tuple:
                return tuple(
                    "" if row.get(key.lstrip("@")) is None else str(row.get(key.lstrip("@")))
                    for key in spec
                )

            rows.sort(key=sort_key)

            for row in rows:
                for col in WALLCLOCK_COLUMNS.get(table, ()):
                    value = row.get(col)
                    if isinstance(value, str):
                        token = _rel_token(value, now_epoch)
                        if token is not None:
                            row[col] = token

            body = "".join(
                json.dumps(row, ensure_ascii=False, sort_keys=True) + "\n" for row in rows
            )
            path = out_dir / f"{table}.jsonl"
            path.write_text(body, encoding="utf-8")
            sha = _sha256_text(body)
            tables[table] = {"rows": len(rows), "sha256": sha, "file": path.name}
            digest_lines.append(f"{table}.jsonl {sha} {len(rows)}")
    finally:
        conn.close()

    combined = _sha256_text("\n".join(digest_lines) + "\n")
    return {"tables": tables, "combined_sha256": combined}


# ── 5. 断言：刮削结果必须与“已知基线”一致 ────────────────────────────────────
# 期望值来自冻结 Python + A7 录制数据的一次真实运行；变化即需重新评审金标。
EXPECTED_SCRAPES: dict[str, dict] = {
    "Anime/Movie [tmdbid=603]": {
        "title": "黑客帝国",
        "tmdb_id": 603,
        "tmdb_type": "movie",
        "source_id": "603",
        "scraper_source": "tmdb",
        "cover_local_non_null": True,
    },
    "Movies/TV [tmdbid=tv:1399]": {
        "title": "权力的游戏",
        "tmdb_id": 1399,
        "tmdb_type": "tv",
        "tmdb_season": 1,
        "tmdb_episode": 1,
        "source_id": "1399",
        "scraper_source": "tmdb",
        # 海报 w500 URL 不在 A7 录制内（回放 miss），cover_local 仍为 NULL —— 如实记录
        "cover_local_non_null": False,
    },
}


def _assert_scrapes(stats: dict) -> None:
    scraped = stats["scraped_folders"]
    got, want = sorted(scraped), sorted(EXPECTED_SCRAPES)
    if got != want:
        raise GoldenDbError(
            "刮削成功的目录集合与金标期望不一致（回放表或冻结 Python 变了）：\n"
            f"  期望 {want}\n  实际 {got}"
        )
    for folder, expect in EXPECTED_SCRAPES.items():
        records = scraped[folder]
        if len(records) != 1:
            raise GoldenDbError(f"{folder} 期望 1 条记录，实际 {len(records)} 条")
        record = records[0]
        for field, value in expect.items():
            if field == "cover_local_non_null":
                if bool(record.get("cover_local")) is not value:
                    raise GoldenDbError(
                        f"{folder}: cover_local 非空={bool(record.get('cover_local'))}，期望 {value}"
                    )
                continue
            if record.get(field) != value:
                raise GoldenDbError(f"{folder}: {field}={record.get(field)!r}，期望 {value!r}")


def _assert_created_at(db_path: Path) -> None:
    """金标里 created_at 必须恒为夹具目录 mtime → 2020-01-01 00:00:00（UTC）。"""
    conn = sqlite3.connect(str(db_path))
    try:
        values = sorted({row[0] for row in conn.execute("SELECT DISTINCT created_at FROM movies")})
    finally:
        conn.close()
    if values != [EXPECTED_CREATED_AT]:
        raise GoldenDbError(
            f"movies.created_at 期望恒为 {EXPECTED_CREATED_AT!r}，实际 {values!r}"
            "（时区不是 UTC，或夹具 mtime 没复原）"
        )


def _table_counts_file(db_path: Path) -> dict[str, int]:
    conn = sqlite3.connect(str(db_path))
    try:
        names = [row[0] for row in conn.execute(
            "SELECT name FROM sqlite_master WHERE type='table' ORDER BY name"
        ).fetchall() if not row[0].startswith("sqlite_")]
        return {name: conn.execute(f'SELECT COUNT(*) FROM "{name}"').fetchone()[0]
                for name in names}
    finally:
        conn.close()


# ── 6. 编排 ─────────────────────────────────────────────────────────────────
def build(out_dir: Path, *, keep_temp: bool = False) -> dict:
    """完整生成一次，写 golden.db / user-state.db / exports / MANIFEST。"""
    _require_offline()
    _assert_utc()

    workdir = Path(tempfile.mkdtemp(prefix="mt-a5-golden-"))
    started = datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    try:
        mirror_stats = _materialize_media_mirror(workdir / "mirror")
        _install_offline_guard()  # 先装守卫，负向对照才有意义
        negative_control = _negative_control_offline_guard()
        if not negative_control.get("blocked"):
            raise GoldenDbError(
                f"离线守卫没有生效（直连 443 竟然成功了）：{negative_control}\n"
                "  这是红线 13 的硬失败，不允许继续生成。"
            )
        # 负向对照本身算一次“被拦下的连接”，清掉后只统计建库阶段的尝试
        negative_attempts = list(_SOCKET_ATTEMPTS)
        _SOCKET_ATTEMPTS.clear()
        golden_work, stats = asyncio.run(_scan_and_scrape(workdir / "data", workdir / "mirror"))
        _assert_scrapes(stats)
        _assert_created_at(golden_work)

        user_work, user_stats = asyncio.run(_build_user_state_db(golden_work, workdir))

        out_dir.mkdir(parents=True, exist_ok=True)
        golden_out, user_out = out_dir / "golden.db", out_dir / "user-state.db"
        _copy_db(golden_work, golden_out)
        _copy_db(user_work, user_out)

        now_epoch = int(time.time())
        exports_dir = out_dir / "exports"
        golden_export = export_db(golden_out, exports_dir / "golden", now_epoch=now_epoch)
        user_export = export_db(user_out, exports_dir / "user-state", now_epoch=now_epoch)

        # 一致性自检：导出里不能出现生成者的绝对路径
        _assert_no_absolute_paths(exports_dir)
        # 生成后夹具没有被改（脚本只读仓库里的 fixtures/media，镜像才是写入目标）
        media_manifest_after = _sha256_file(_REPO_ROOT / MEDIA_ROOT_REL / "MANIFEST.json")
        if media_manifest_after != A4_MANIFEST_SHA256:
            raise GoldenDbError("生成过程中 fixtures/media/MANIFEST.json 被改动")

        manifest = {
            "schema": SCHEMA,
            "generator_version": GENERATOR_VERSION,
            "baseline_commit": BASELINE_COMMIT,
            "generated_at": started,
            "command": "TZ=UTC MT_NET_OFFLINE=1 python3.11 -I tools/golden/build_golden_db.py",
            "environment": {
                "python": sys.version.split()[0],
                "tz": os.environ.get("TZ"),
                "mt_net_offline": os.environ.get("MT_NET_OFFLINE"),
                "offline": True,
            },
            "generator_sha256": _sha256_file(Path(__file__)),
            "input_media_manifest_sha256": A4_MANIFEST_SHA256,
            "media_mirror": {k: v for k, v in mirror_stats.items() if k != "mirror_root"},
            "media_root": stats["media_root"],
            "scanned_items": stats["scanned_items"],
            "replay": {
                "tape_size": stats["replay_tape_size"],
                "hits": stats["replay_hits"],
                "misses": stats["replay_misses"],
                "hit_keys": _counted(stats["replay_hit_keys"]),
                "miss_keys": _counted(stats["replay_miss_keys"]),
                "miss_note": (
                    "未命中全部来自 A7 录制范围之外（A4 夹具的目录名/查询词不在录制清单里）。"
                    "离线模式不会回落联网：ReplayTransport 抛 OfflineMissError，"
                    "刮削链路按「无结果」记录。补录后重跑本脚本即可扩大刮削覆盖。"
                ),
            },
            "offline_evidence": {
                "MT_NET_OFFLINE": os.environ.get("MT_NET_OFFLINE"),
                "guard_offline": "socket.socket.connect / socket.create_connection 已替换为抛错函数",
                "socket_connect_attempts_during_build": stats["socket_connect_attempts"],
                "negative_control": negative_control,
                "negative_control_attempts": negative_attempts,
                "note": (
                    "socket_connect_attempts_during_build 为空 = 扫描/刮削/写用户态期间"
                    "没有任何代码尝试直连真实上游；negative_control 是负向对照，"
                    "证明守卫在本次运行里确实生效（直连 api.themoviedb.org:443 被拦下）。"
                ),
            },
            "databases": {
                "golden.db": {
                    "bytes": golden_out.stat().st_size,
                    "sha256": _sha256_file(golden_out),
                    "table_counts": _table_counts_file(golden_out),
                },
                "user-state.db": {
                    "bytes": user_out.stat().st_size,
                    "sha256": _sha256_file(user_out),
                    "table_counts": _table_counts_file(user_out),
                },
            },
            "exports": {"golden": golden_export, "user-state": user_export},
            "scraped_folders": stats["scraped_folders"],
            "user_state": user_stats,
            "notes": [
                "movies.created_at 恒为 2020-01-01 00:00:00：A4 固定 mtime + TZ=UTC，"
                "对应 scanner.py:181 的本地时间格式化行为。",
                "golden.db / user-state.db 的墙钟列（updated_at / created_at / fetched_at 等）"
                "保留生成时刻的真实值；exports/ 已归一化为 <now> 相对标记，所以导出可重复、"
                "数据库字节不可重复。",
                "DIFF-045：parse_nfo 恒失败，local_metadata 里没有 nfo 键，金标按基线记录。",
                "DIFF-046：字幕编码误判；本库不存字幕解码内容，只在 local_metadata.anime_naming "
                "中间接体现。",
            ],
        }
        (out_dir / "MANIFEST.json").write_text(_canonical_json(manifest), encoding="utf-8")
        (exports_dir / "MANIFEST.json").write_text(
            _canonical_json({
                "schema": "mediatree.golden.export/1",
                "baseline_commit": BASELINE_COMMIT,
                "ordering": "按 path / 自然键排序，UTF-8，每行一条 JSON（键名排序）",
                "wallclock_normalization": {k: list(v) for k, v in WALLCLOCK_COLUMNS.items()},
                "golden": golden_export,
                "user-state": user_export,
            }),
            encoding="utf-8",
        )
        return manifest
    finally:
        if keep_temp:
            print(f"[a5] 临时目录保留：{workdir}")
        else:
            shutil.rmtree(workdir, ignore_errors=True)


def _assert_no_absolute_paths(exports_dir: Path) -> None:
    """导出里不允许出现生成机的绝对路径（脱敏 + 可移植）。"""
    offenders = []
    for path in sorted(exports_dir.rglob("*.jsonl")):
        for line in path.read_text(encoding="utf-8").splitlines():
            if str(_REPO_ROOT) in line:
                offenders.append(f"{path.name}: {line[:120]}")
                break
    if offenders:
        raise GoldenDbError("导出里出现了绝对路径：\n  " + "\n  ".join(offenders[:5]))


def _counted(keys: list[str]) -> dict[str, int]:
    counts: dict[str, int] = {}
    for key in keys:
        counts[key] = counts.get(key, 0) + 1
    return dict(sorted(counts.items()))


def check_runs(runs: int = 2) -> int:
    """重复生成自检：连续生成 N 次，比较导出 sha256（不写 fixtures/db）。"""
    _require_offline()
    _assert_utc()
    digests: list[dict] = []
    with tempfile.TemporaryDirectory(prefix="mt-a5-check-") as tmp:
        root = Path(tmp)
        for index in range(runs):
            manifest = build(root / f"run-{index + 1}")
            digests.append({
                "run": index + 1,
                "golden": manifest["exports"]["golden"]["combined_sha256"],
                "user": manifest["exports"]["user-state"]["combined_sha256"],
            })
            print(f"  run {index + 1}: golden={digests[-1]['golden']} "
                  f"user-state={digests[-1]['user']}")
    ok = len({d["golden"] for d in digests}) == 1 and len({d["user"] for d in digests}) == 1
    print("\n== 重复生成对比（按 path 对齐的导出） ==")
    for d in digests:
        print(f"  run {d['run']}  golden.db 导出 sha256 = {d['golden']}")
        print(f"          user-state 导出 sha256 = {d['user']}")
    print("RESULT:", "IDENTICAL" if ok else "DIFFERENT")
    return 0 if ok else 1


def verify_committed(out_dir: Path) -> int:
    """校验已提交的金标能否被当前冻结 Python 复现（导出 sha256 必须一致）。"""
    committed = out_dir / "exports" / "MANIFEST.json"
    if not committed.exists():
        print(f"错误：{committed} 不存在，先跑一次生成。", file=sys.stderr)
        return 2
    expected = json.loads(committed.read_text(encoding="utf-8"))
    with tempfile.TemporaryDirectory(prefix="mt-a5-verify-") as tmp:
        manifest = build(Path(tmp) / "out")
    failures: list[str] = []
    for name in ("golden", "user-state"):
        got = manifest["exports"][name]["combined_sha256"]
        want = expected[name]["combined_sha256"]
        print(f"  {'PASS' if got == want else 'FAIL'} {name}: 期望 {want} 实际 {got}")
        if got != want:
            failures.append(name)
        for table, info in expected[name]["tables"].items():
            actual = manifest["exports"][name]["tables"].get(table, {})
            if actual.get("sha256") != info.get("sha256") or actual.get("rows") != info.get("rows"):
                print(f"      差异表 {table}: 期望 rows={info.get('rows')} sha={info.get('sha256')}"
                      f" / 实际 rows={actual.get('rows')} sha={actual.get('sha256')}")
    print("RESULT:", "MATCH" if not failures else f"MISMATCH {failures}")
    return 0 if not failures else 1


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="A5 金标数据库生成器（离线扫描 A4 夹具 + A7 回放刮削）",
    )
    parser.add_argument("--out", default=str(_REPO_ROOT / "fixtures" / "db"),
                        help="输出目录，默认 fixtures/db")
    parser.add_argument("--check", action="store_true",
                        help="重复生成自检：连跑两次比较导出 sha256（不写 --out）")
    parser.add_argument("--runs", type=int, default=2, help="配合 --check 的运行次数（默认 2）")
    parser.add_argument("--verify", action="store_true",
                        help="校验已提交的金标能否被当前冻结 Python 复现")
    parser.add_argument("--keep-temp", action="store_true", help="保留临时目录用于排查")
    args = parser.parse_args(argv)

    try:
        if args.check:
            return check_runs(max(1, args.runs))
        if args.verify:
            return verify_committed(Path(args.out))
        manifest = build(Path(args.out), keep_temp=args.keep_temp)
    except GoldenDbError as exc:
        print(f"错误：{exc}", file=sys.stderr)
        return 2

    print("== 生成完成 ==")
    for name, info in manifest["databases"].items():
        print(f"  {name}: {info['bytes']} 字节  sha256={info['sha256']}")
        print(f"    行数: {json.dumps(info['table_counts'], ensure_ascii=False, sort_keys=True)}")
    print(f"  扫描条目: {manifest['scanned_items']}")
    print(f"  回放命中: {manifest['replay']['hits']}  未命中: {manifest['replay']['misses']}")
    print("  刮削成功的目录:")
    for folder, records in manifest["scraped_folders"].items():
        print(f"    - {folder}: title={records[0].get('title')!r} "
              f"tmdb_id={records[0].get('tmdb_id')}")
    for name in ("golden", "user-state"):
        print(f"  导出 {name} 合并 sha256: {manifest['exports'][name]['combined_sha256']}")
    print(f"MANIFEST: {Path(args.out) / 'MANIFEST.json'}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
