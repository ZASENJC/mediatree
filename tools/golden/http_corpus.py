#!/usr/bin/env python3.11
"""A6 · 请求语料录制器（HTTP corpus for the frozen Python backend）

把**冻结的 Python 后端**当黑盒启动，按 `contracts/routes.yaml`（A1 产出）为每条路由
构造 normal / boundary / error 三类请求，把请求与响应逐条录进
`fixtures/http-corpus/*.jsonl`。

红线约束（06-collaboration.md）：
- 红线 13：全程 `MT_NET_OFFLINE=1`，上游走 `fixtures/upstream/` 回放
  （`http_corpus_server.py` 在导入 `app.main` 之前替换 httpx 并禁用原生 socket）。
- 红线 12：语料文件都是 JSONL；二进制响应只记 sha256 + 长度。
- 不污染主仓库 `data/`：每次录制都在 `/tmp/a6-corpus-data-*` 新建临时数据目录。
- 数据库初始状态固定：从 `fixtures/db/user-state.db`（A5 产出）复制。

用法：

    # 录制（覆盖 fixtures/http-corpus）
    MT_NET_OFFLINE=1 python3.11 tools/golden/http_corpus.py record

    # 覆盖率统计（读已提交的语料 + routes.yaml）
    python3.11 tools/golden/http_corpus.py verify

    # 可重复性：再录一遍到临时目录，按结构比对（不要求字节一致）
    MT_NET_OFFLINE=1 python3.11 tools/golden/http_corpus.py check

语料结构（每个 JSONL 一行一条记录）：

    {
      "schema": 1,
      "seq": 12,                        # 全局回放顺序（跨文件按它排序！）
      "case_id": "catalog.detail.normal",
      "route_id": "catalog.detail",     # contracts/routes.yaml 的 id
      "class": "normal",                # normal | boundary | error
      "python_handler": "backend/app/main.py:318",
      "request":  {method, path, query, headers, auth, body},
      "response": {status, headers, body},
      "notes": [...], "diffs": [...], "volatile": [...],
      "environment_dependent": false
    }

响应体三种编码：
- `utf-8-json` / `utf-8-text`：`text` 是原样解码的字符串（不归一化，保持逐字节原文）；
- `binary`：只给 `sha256` + `length`（红线 12，不存原始字节）；
- 超过 `INLINE_LIMIT` 的正文只给 `sha256` + `length` + `inline: false`。

**不做归一化**：语料保留 Python 的原始响应，归一化（时间戳、token、随机顺序）是
`08-verification.md` §2 交给 contract-harness（A10）做的。本脚本只负责把
“两次录制之间取值会变”的字段路径记进 `volatile`（`record` 时实测得出，`check` 时复核），
以及把“随运行环境变化”的标记为 `environment_dependent`。
"""

from __future__ import annotations

import argparse
import contextlib
import hashlib
import json
import os
import shutil
import socket
import sqlite3
import subprocess
import sys
import tempfile
import time
import traceback
import urllib.parse
import zipfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import python_source  # noqa: E402

REPO_ROOT = Path(__file__).resolve().parents[2]
TOOLS_DIR = REPO_ROOT / "tools" / "golden"
BACKEND_DIR = python_source.root() / "backend"
DEFAULT_CORPUS_DIR = REPO_ROOT / "fixtures" / "http-corpus"
GOLDEN_DB = REPO_ROOT / "fixtures" / "db" / "user-state.db"
ROUTES_YAML = REPO_ROOT / "contracts" / "routes.yaml"
BASELINE_COMMIT = "7975fff6be395f3505728a189ac67b1c86ff1b74"
FIXTURE_TIME = "2020-01-01 00:00:00"

ADMIN_USER = "admin"
ADMIN_PASS = "CorpusPass123"
NEW_ADMIN_PASS = "CorpusPass456"
LIB_PASS = "libpass123"
MEDIA_ROOT_VALUE = "fixtures/media"
EMPTY_ROOT_VALUE = "fixtures/upstream"

DEFAULT_PORT = 28612
INLINE_LIMIT = 512 * 1024

# 08-verification.md §2 的响应头白名单（其余头一律不录，避免 date/server 噪声）
HEADER_WHITELIST = (
    "content-type",
    "content-range",
    "content-length",
    "accept-ranges",
    "cache-control",
    "content-disposition",
    "x-content-duration",
    "x-transcode-start",
    "x-transcode-mode",
    "x-transcode-codec",
    "access-control-allow-origin",
    "access-control-allow-headers",
    "access-control-expose-headers",
    "allow",
)

# 16 进制常量，保证语料与 assets 逐字节固定
TINY_JPEG_B64 = (
    "/9j/4AAQSkZJRgABAQAAAQABAAD/2wBDAAYEBQYFBAYGBQYHBwYIChAKCgkJChQODwwQFxQYGBcUFhYaHSUfGhsj"
    "HBYWICwgIyYnKSopGR8tMC0oMCUoKSj/2wBDAQcHBwoIChMKChMoGhYaKCgoKCgoKCgoKCgoKCgoKCgoKCgo"
    "KCgoKCgoKCgoKCgoKCgoKCgoKCgoKCgoKCgoKCgoKCgoKCgoKCj/wAARCAAIAAgDASIAAhEBAxEB/8QAHwAA"
    "AQUBAQEBAQEAAAAAAAAAAAECAwQFBgcICQoL/8QAtRAAAgEDAwIEAwUFBAQAAAF9AQIDAAQRBRIhMUEGE1Fh"
    "ByJxFDKBkaEII0KxwRVS0fAkM2JyggkKFhcYGRolJicoKSo0NTY3ODk6Q0RFRkdISUpTVFVWV1hZWmNkZWZn"
    "aGlqc3R1dnd4eXqDhIWGh4iJipKTlJWWl5iZmqKjpKWmp6ipqrKztLW2t7i5usLDxMXGx8jJytLT1NXW19jZ"
    "2uHi4+Tl5ufo6erx8vP09fb3+Pn6/8QAHwEAAwEBAQEBAQEBAQAAAAAAAAECAwQFBgcICQoL/8QAtREAAgECBAQD"
    "BAcFBAQAAQJ3AAECAxEEBSExBhJBUQdhcRMiMoEIFEKRobHBCSMzUvAVYnLRChYkNOEl8RcYGRomJygpKjU2"
    "Nzg5OkNERUZHSElKU1RVVldYWVpjZGVmZ2hpanN0dXZ3eHl6goOEhYaHiImKkpOUlZaXmJmaoqOkpaanqKmq"
    "s7O0tba3uLm6wsPExcbHyMnK0tPU1dbX2Nna4uPk5ebn6Onq8vP09fb3+Pn6/9oADAMBAAIRAxEAPwDgqKKK"
    "8Q/YD//Z"
)


# ─────────────────────────────────────────────────────────────────────────── #
# 案例表
# ─────────────────────────────────────────────────────────────────────────── #
# 字段：
#   id       唯一 case id（<route 短名>.<类型>[.变体]）
#   route    contracts/routes.yaml 的 route id
#   klass    normal | boundary | error
#   method   大写的 HTTP 方法（HEAD 也要能发）
#   path     具体请求路径，可含 ${DATA_DIR}（发送前替换）
#   query    dict → urlencode；值原样保留（顺序按插入序）
#   headers  额外请求头
#   auth     "app"（Basic 管理员）| "none"
#   json     JSON 请求体
#   files    {"file": ("<assets 内文件名>", "<content-type>")}
#   raw      原始请求体（bytes 或 str）
#   note     记录进 notes 的说明
#   diffs    相关 DIFF 编号
#   volatile 已知一定易变的响应路径（如 response.body.token）
#   env      随运行环境变化（字体/时钟），契约对比要跳过取值
#   sleep    发完这条后等多少秒（等后台任务落盘）
CASE_SPECS: list[dict] = []


def case(
    cid: str,
    route: str,
    klass: str,
    method: str,
    path: str,
    *,
    query: dict | None = None,
    headers: dict | None = None,
    auth: str = "app",
    json_body=None,
    files: dict | None = None,
    raw=None,
    note: str = "",
    diffs: list[str] | None = None,
    volatile: list[str] | None = None,
    env: bool = False,
    sleep: float = 0.0,
    unordered: bool = False,
    save_body_to: str = "",
) -> None:
    CASE_SPECS.append({
        "cid": cid,
        "route": route,
        "klass": klass,
        "method": method,
        "path": path,
        "query": dict(query or {}),
        "headers": dict(headers or {}),
        "auth": auth,
        "json": json_body,
        "files": files or {},
        "raw": raw,
        "note": note,
        "diffs": list(diffs or []),
        "volatile": list(volatile or []),
        "env": env,
        "sleep": sleep,
        "unordered": unordered,
        "save_body_to": save_body_to,
    })


def _q(value: str) -> str:
    """把可能含中文/空格的路径段编码成单段（保留 / 分隔）。"""
    return "/".join(urllib.parse.quote(part, safe="") for part in value.split("/"))


FRIEREN_SEASON = _q("Anime/葬送的芙莉莲/Season 1")
FRIEREN_FOLDER = _q("Anime/葬送的芙莉莲")
MOVIE_603_FOLDER = _q("Anime/Movie [tmdbid=603]")
DUNE_FOLDER = _q("Movies/2021/沙丘 Dune (2021)")
SUB_NAME_ASS = _q("沙丘 Dune (2021) - 2160p.chi.ass")
MEDIA_STILL = _q("media/JAV/SNIS-001/poster.jpg")


def build_cases() -> list[dict]:
    CASE_SPECS.clear()

    # ── 阶段 0：未初始化的服务器（config.json 里还没有管理员）─────────────
    # 建号必须最早发生：后面的 app 请求全靠它注册出来的凭据。
    case("gateway.health.normal", "gateway.health", "normal", "GET", "/api/health",
         auth="none")
    case("gateway.health.method-not-allowed", "gateway.health", "boundary", "POST", "/api/health",
         auth="none", note="公开路由的 405 形状（{'detail': 'Method Not Allowed'}）")

    case("gateway.auth_status.uninitialized", "gateway.auth_status", "normal", "GET",
         "/api/auth/status", auth="none",
         note="首次部署：auth_configured=false，App.tsx 据此进入设置向导")
    case("gateway.auth_login.not-initialized", "gateway.auth_login", "boundary", "POST",
         "/api/auth/login", auth="none",
         json_body={"username": ADMIN_USER, "password": ADMIN_PASS},
         note="还没建号时登录 -> 409 'Authentication is not initialized'（不是 401）")
    case("gateway.auth_setup.normal", "gateway.auth_setup", "normal", "POST",
         "/api/auth/setup", auth="none",
         json_body={"username": ADMIN_USER, "password": ADMIN_PASS},
         volatile=["response.body.token"],
         diffs=["DIFF-006"],
         note="**阶段 0 的唯一一次建号**：成功后 config.json 里出现 pbkdf2 哈希，"
              "后面所有 app 请求都用 admin/CorpusPass123 的 Basic 凭据")
    case("gateway.auth_status.normal", "gateway.auth_status", "normal", "GET", "/api/auth/status",
         auth="none")

    case("host.version.normal", "host.version", "normal", "GET", "/api/version", auth="none")
    case("host.version.ignored-query", "host.version", "boundary", "GET", "/api/version",
         query={"cache": "0"}, auth="none", note="未声明的 query 参数被忽略，响应不变")

    case("artwork.cached_cover.normal", "artwork.cached_cover", "normal", "GET",
         "/api/cached-cover/4bcf61ea241051a2", auth="none",
         note="缓存键取自金标库 movies.cover_local（md5(url)[:16]）；封面目录由录制器预置")
    case("artwork.cached_cover.missing", "artwork.cached_cover", "error", "GET",
         "/api/cached-cover/0123456789abcdef", auth="none")
    case("artwork.cached_cover.directory-traversal", "artwork.cached_cover", "boundary", "GET",
         "/api/cached-cover/..%2F..%2Fetc%2Fpasswd", auth="none",
         note="handler 只取最后一段并强制 .jpg 后缀，穿越尝试落到 404")

    case("subtitles.fonts.list.normal", "subtitles.fonts.list", "normal", "GET",
         "/api/subtitle-fonts", auth="none", env=True,
         note="含系统 CJK 字体（数量和大小随宿主机的字体安装变化），取值不可跨机器比较")
    case("subtitles.fonts.default.head", "subtitles.fonts.default.head", "normal", "HEAD",
         "/api/subtitle-fonts/default", auth="none",
         note="HEAD 半：只有头，body 为空；默认字体是上传目录里的 SourceHanSansCN-Bold.ttf")
    case("subtitles.fonts.default.get", "subtitles.fonts.default.get", "normal", "GET",
         "/api/subtitle-fonts/default", auth="none")
    case("subtitles.fonts.serve.head", "subtitles.fonts.serve.head", "normal", "HEAD",
         "/api/subtitle-fonts/SourceHanSansCN-Bold.ttf", auth="none")
    case("subtitles.fonts.serve.get", "subtitles.fonts.serve.get", "normal", "GET",
         "/api/subtitle-fonts/SourceHanSansCN-Bold.ttf", auth="none")
    case("subtitles.fonts.serve.get.missing", "subtitles.fonts.serve.get", "error", "GET",
         "/api/subtitle-fonts/NoSuchFont.ttf", auth="none")
    case("subtitles.fonts.serve.get.empty-name", "subtitles.fonts.serve.get", "error", "GET",
         "/api/subtitle-fonts/", auth="none", diffs=["DIFF-048"],
         note="尾斜杠空名：FastAPI 的 {name:path} 匹配到空串，resolve_font_path('') 返回字体"
              "目录 → FileResponse 抛 IsADirectoryError → 500。Rust 按 DIFF-048 返回 404，"
              "这条样本就是该差异的基准。")

    # ── 阶段 2：app 鉴权的只读路由 ────────────────────────────────────────
    case("scan.run.empty-root.normal", "scan.run", "normal", "GET", "/api/scan",
         query={"media_root": EMPTY_ROOT_VALUE},
         note="**F-10 长阻塞**：/api/scan 同步等到扫描+刮削结束才返回。为了不真的扫全库，"
              "这里只扫一个不含视频的根（fixtures/upstream，0 个媒体文件），1 秒内返回。"
              "不带 media_root 的\"扫全部根\"分支故意不录：那会重扫 fixtures/media 并触发整轮"
              "刮削（数十分钟），且会改写金标库。")
    case("scan.run.unknown-root", "scan.run", "error", "GET", "/api/scan",
         query={"media_root": "fixtures/no-such-root"},
         note="404 media_root not found（已知根列表非空且无法规范化时）")
    case("scan.status.empty.normal", "scan.status", "normal", "GET", "/api/scan/status",
         note="还没有任何扫描时是 {'roots': {}}")
    case("scan.status.unknown-root", "scan.status", "boundary", "GET", "/api/scan/status",
         query={"media_root": "fixtures/nope"})
    case("scan.log.normal", "scan.log", "normal", "GET", "/api/scan/log", query={"lines": "5"},
         env=True, volatile=["response.body.lines"],
         note="正文是 data/logs/mediatree.log 的尾部：行数固定 5，内容随运行推进而变化")
    case("scan.log.unknown-root", "scan.log", "boundary", "GET", "/api/scan/log",
         query={"media_root": "fixtures/nope", "lines": "5"}, env=True,
         volatile=["response.body.lines", "response.body.total"],
         note="按目录名过滤后为空；total 仍是整个日志的行数（随运行变化）")
    case("scan.log.bad-lines", "scan.log", "error", "GET", "/api/scan/log",
         query={"lines": "abc"},
         note="**422 样本**：int query 解析失败")
    case("scan.log.zero-lines", "scan.log", "boundary", "GET", "/api/scan/log",
         query={"lines": "0"}, env=True,
         volatile=["response.body.lines", "response.body.total"],
         note="Python 的 all_lines[-0:] 等于整个列表：lines=0 返回全部日志而不是空数组"
              "（所以这条的 lines 长度随日志增长）")

    case("catalog.setup_status.normal", "catalog.setup_status", "normal", "GET",
         "/api/setup/status")

    case("catalog.library_settings.list.normal", "catalog.library_settings.list", "normal", "GET",
         "/api/library-settings")

    case("catalog.folders.normal", "catalog.folders", "normal", "GET", "/api/folders",
         volatile=["response.body.tree[].random_cover", "response.headers.content-length"],
         note="兄弟节点没有直接封面时用 random.choice 挑一个子封面，取值不可重复"
              "（body 字节与 content-length 因此也跟着变）")
    case("catalog.folders.empty-root", "catalog.folders", "boundary", "GET", "/api/folders",
         query={"media_root": EMPTY_ROOT_VALUE})

    case("catalog.search.normal", "catalog.search", "normal", "GET", "/api/search",
         query={"q": "Dune", "limit": "3"})
    case("catalog.search.empty-query", "catalog.search", "boundary", "GET", "/api/search",
         query={"q": ""}, note="q 为空时短路返回 {'movies': [], 'total': 0}")
    case("catalog.search.bad-limit", "catalog.search", "error", "GET", "/api/search",
         query={"q": "Dune", "limit": "abc"},
         note="**422 样本**：query 类型校验失败，{'detail': [{type,loc,msg,input}]}")

    case("catalog.movies.normal", "catalog.movies", "normal", "GET", "/api/movies",
         query={"limit": "5"})
    case("catalog.movies.tag-empty", "catalog.movies", "boundary", "GET", "/api/movies",
         query={"tag": "no-such-tag-zzz"})
    case("catalog.movies.category", "catalog.movies", "boundary", "GET", "/api/movies",
         query={"category_id": "2", "limit": "3"},
         note="category_id 走 categories.movie_ids 的 JSON 数组展开")
    case("catalog.movies.sort-random", "catalog.movies", "boundary", "GET", "/api/movies",
         query={"sort": "random", "limit": "100"},
         volatile=["response.body.movies"],
         unordered=True,
         note="ORDER BY RANDOM()：**列表顺序不可复现**，对比端只能按集合比（unordered）")

    case("catalog.favorites.normal", "catalog.favorites", "normal", "GET", "/api/favorites",
         query={"limit": "5"})
    case("catalog.favorites.empty-root", "catalog.favorites", "boundary", "GET", "/api/favorites",
         query={"media_root": EMPTY_ROOT_VALUE})

    case("catalog.detail.normal", "catalog.detail", "normal", "GET", "/api/detail/1")
    case("catalog.detail.not-found", "catalog.detail", "error", "GET", "/api/detail/999999",
         note="404 带 detail：Movie not found")
    case("catalog.detail.bad-path-param", "catalog.detail", "error", "GET", "/api/detail/abc",
         note="**422 样本**：路径参数 int 解析失败")

    case("user_state.progress.get.normal", "user_state.progress.get", "normal", "GET",
         "/api/progress/1")
    case("user_state.progress.get.special", "user_state.progress.get", "boundary", "GET",
         "/api/progress/7", note="content_role=special 恒返回全 0")
    case("user_state.progress.get.unknown-movie", "user_state.progress.get", "boundary", "GET",
         "/api/progress/999999")
    case("user_state.progress.get.bad-param", "user_state.progress.get", "error", "GET",
         "/api/progress/abc", note="**422 样本**")

    case("host.config.get.normal", "host.config.get", "normal", "GET", "/api/config")

    case("user_state.recent_watched.normal", "user_state.recent_watched", "normal", "GET",
         "/api/recent-watched", query={"limit": "5"},
         volatile=["response.body.movies[].id"],
         note="窗口是 datetime('now','-14 days')，与金标库里的 last_played_date 相对；"
              "跨天后结果会变")
    case("user_state.recent_watched.empty-root", "user_state.recent_watched", "boundary", "GET",
         "/api/recent-watched", query={"media_root": EMPTY_ROOT_VALUE})

    # 写进度放在媒体读取之前：continue-cover 的 200 依赖这里生成的续播截图
    case("user_state.progress.save.normal", "user_state.progress.save", "normal", "POST",
         "/api/progress/1", json_body={"position": 600, "duration": 8160, "stopped": False})
    case("user_state.progress.save.snapshot", "user_state.progress.save", "boundary", "POST",
         "/api/progress/1",
         json_body={"position": 600, "duration": 8160, "stopped": False, "snapshot": True},
         sleep=3.0,
         note="snapshot=true 且 position>60s -> BackgroundTasks 里跑 ffmpeg 生成续播截图；"
              "后面 /api/continue-cover/1 的 200 样本依赖它（所以这条排在媒体读取之前）")
    case("user_state.progress.save.special", "user_state.progress.save", "boundary", "POST",
         "/api/progress/7", json_body={"position": 600, "duration": 100},
         note="special 恒被忽略：{ok:true, ignored:true, position:0, ...}")
    case("user_state.progress.save.bad-position", "user_state.progress.save", "error", "POST",
         "/api/progress/1", json_body={"position": "abc"},
         note="body 是裸 dict，float('abc') 直接抛出 -> 500。没有 422：请求体没有 schema")

    case("metadata.alternative_covers.normal", "metadata.alternative_covers", "normal", "GET",
         "/api/movies/1/alternative-covers")
    case("metadata.alternative_covers.no-tmdb", "metadata.alternative_covers", "boundary", "GET",
         "/api/movies/11/alternative-covers",
         note="没有 tmdb_id 且没有 cover_remote 时为 {'covers': []}")
    case("metadata.alternative_covers.not-found", "metadata.alternative_covers", "error", "GET",
         "/api/movies/999999/alternative-covers",
         note="404 **没有 detail**，FastAPI 补默认 'Not Found'")

    case("catalog.media_roots.normal", "catalog.media_roots", "normal", "GET", "/api/media-roots")
    case("catalog.library_passwords.list.normal", "catalog.library_passwords.list", "normal",
         "GET", "/api/library-passwords")

    case("catalog.categories.list.normal", "catalog.categories.list", "normal", "GET",
         "/api/categories")

    case("catalog.review_queue.list.empty", "catalog.review_queue.list", "normal", "GET",
         "/api/review-queue",
         note="金标库里 pending_review 全为 0，正常路径就是空结果")
    case("catalog.review_queue.list.limit-zero", "catalog.review_queue.list", "boundary", "GET",
         "/api/review-queue", query={"limit": "0"})

    case("metadata.scrapers.normal", "metadata.scrapers", "normal", "GET", "/api/scrapers")
    case("metadata.scraper_plugins.list.normal", "metadata.scraper_plugins.list", "normal",
         "GET", "/api/scraper-plugins",
         volatile=["response.body.items[].installed_at", "response.body.items[].updated_at"],
         note="内置插件行由 sync_builtin_plugin_rows() 首次插入时写 datetime('now')，"
              "时间戳是安装时刻")

    case("catalog.folder_specials.get.normal", "catalog.folder_specials.get", "normal", "GET",
         "/api/folder/specials",
         query={"folder": "Anime/葬送的芙莉莲", "media_root": MEDIA_ROOT_VALUE,
                "include_movies": "1"})
    case("catalog.folder_specials.get.error", "catalog.folder_specials.get", "error", "GET",
         "/api/folder/specials", query={"media_root": MEDIA_ROOT_VALUE})
    case("catalog.folder_specials.get.bad-bool", "catalog.folder_specials.get", "error", "GET",
         "/api/folder/specials",
         query={"folder": "Anime/葬送的芙莉莲", "media_root": MEDIA_ROOT_VALUE,
                "include_movies": "zzz"},
         note="**422 样本**：bool query 解析失败 -> {type: bool_parsing}")

    case("metadata.folder_backdrops.normal", "metadata.folder_backdrops", "normal", "GET",
         "/api/folder-backdrops",
         query={"path": "Anime/Movie [tmdbid=603]", "media_root": MEDIA_ROOT_VALUE})
    case("metadata.folder_backdrops.empty-path", "metadata.folder_backdrops", "boundary", "GET",
         "/api/folder-backdrops", query={"media_root": MEDIA_ROOT_VALUE})

    case("metadata.tmdb_images.normal", "metadata.tmdb_images", "normal", "GET",
         "/api/tmdb-images/603")
    case("metadata.tmdb_images.bad-path-param", "metadata.tmdb_images", "error", "GET",
         "/api/tmdb-images/not-an-int",
         note="**422 样本**：路径参数 int 解析失败（每个 int 路径参数都同形，这里取一个代表）")
    case("metadata.person_detail.not-found", "metadata.person_detail", "error", "GET",
         "/api/person/999999999", note="TMDB 回放返回 404 -> 上层映射成 404 Person not found")
    case("metadata.tmdb_keywords.miss", "metadata.tmdb_keywords", "boundary", "GET",
         "/api/tmdb-keywords/999999999",
         note="TMDB 未录制该 id -> 空结果兜底 {keywords: []}（仍是 200，不报错）")
    case("metadata.tmdb_videos.miss", "metadata.tmdb_videos", "boundary", "GET",
         "/api/tmdb-videos/999999999")
    case("metadata.person_images.miss", "metadata.person_images", "boundary", "GET",
         "/api/person-images/999999999")
    case("metadata.tmdb_videos.normal", "metadata.tmdb_videos", "normal", "GET",
         "/api/tmdb-videos/603")
    case("metadata.tmdb_videos.bad-media-type", "metadata.tmdb_videos", "boundary", "GET",
         "/api/tmdb-videos/603", query={"media_type": "no_such_type"},
         note="非法 media_type 被 tmdb 层拒绝，落到 {'results': []}")

    case("metadata.person_detail.normal", "metadata.person_detail", "normal", "GET",
         "/api/person/6384")
    case("metadata.person_credits.normal", "metadata.person_credits", "normal", "GET",
         "/api/person/6384/credits")
    case("metadata.person_images.normal", "metadata.person_images", "normal", "GET",
         "/api/person-images/6384")
    case("metadata.tmdb_reviews.normal", "metadata.tmdb_reviews", "normal", "GET",
         "/api/tmdb-reviews/603")
    case("metadata.tmdb_keywords.normal", "metadata.tmdb_keywords", "normal", "GET",
         "/api/tmdb-keywords/603")
    case("metadata.release_dates.normal", "metadata.release_dates", "normal", "GET",
         "/api/release-dates/603")
    case("metadata.season_images.normal", "metadata.season_images", "normal", "GET",
         "/api/season-images/1399/1")
    case("metadata.season_images.bad-path-param", "metadata.season_images", "error", "GET",
         "/api/season-images/1399/abc")
    case("metadata.episode_images.normal", "metadata.episode_images", "normal", "GET",
         "/api/episode-images/1399/1/1")

    case("updater.status.normal", "updater.status", "normal", "GET", "/api/update/status",
         volatile=["response.body.updated_at"],
         note="updated_at 是写状态文件时的 int(time.time())")
    case("updater.check.normal", "updater.check", "normal", "GET", "/api/update/check",
         diffs=["DIFF-015"],
         note="完全离线：GitHub 请求被回放表拒绝 → 返回空版本列表（不是 500）")
    case("updater.check.registry-sync", "updater.check", "boundary", "GET", "/api/update/check",
         query={"include_registry_sync": "1"}, diffs=["DIFF-015"])
    case("updater.check.bad-bool", "updater.check", "error", "GET", "/api/update/check",
         query={"include_registry_sync": "maybe"},
         note="**422 样本**：bool query 解析失败 -> {type: bool_parsing}")
    case("updater.changelog.normal", "updater.changelog", "normal", "GET",
         "/api/update/changelog", query={"version": "1.1.01"},
         note="GitHub release body 拉不到时不映射成错误，仍返回 200 + 空 body")
    case("updater.changelog.missing-version", "updater.changelog", "error", "GET",
         "/api/update/changelog",
         note="**422 样本**：必填 query 缺失 → {type: missing}")

    # 401 样本（app 路由）
    case("catalog.folders.unauthorized", "catalog.folders", "error", "GET", "/api/folders",
         auth="none", note="**401 样本**：app 鉴权失败，{'detail': 'Unauthorized'}")
    case("backup.create.unauthorized", "backup.create", "error", "GET", "/api/backup",
         auth="none", diffs=["DIFF-003"],
         note="**401 样本（K-03）**：/api/backup 不在公开白名单里，而 Settings 用 <a href> "
              "导航下载，不带 Authorization 头 → 必然 401。前端其实一直是坏的，照实录。")
    case("gateway.media_token.unauthorized", "gateway.media_token", "error", "POST",
         "/api/media-token", auth="none", note="**401 样本**")

    # ── 阶段 3：media 鉴权的字节流路由（用 Basic 通过，token 用坏值做边界）──
    case("playback.stream.range.normal", "playback.stream", "normal", "GET", "/api/stream/5",
         headers={"Range": "bytes=0-99"},
         note="206 + Content-Range；这是播放器最常用的形状")
    case("playback.stream.range-open", "playback.stream", "boundary", "GET", "/api/stream/5",
         headers={"Range": "bytes=100-"})
    case("playback.stream.full", "playback.stream", "boundary", "GET", "/api/stream/5",
         note="不带 Range → 200 整文件流")
    case("playback.stream.range-out-of-bounds", "playback.stream", "boundary", "GET",
         "/api/stream/5", headers={"Range": "bytes=999999999-"}, diffs=["DIFF-001"])
    case("playback.stream.range-suffix", "playback.stream", "error", "GET", "/api/stream/5",
         headers={"Range": "bytes=-4"}, diffs=["DIFF-001"],
         note="**K-02**：后缀型 Range 被 int('') 打爆 → 500。Rust 按 DIFF-001 改为 206 尾段")
    case("playback.stream.range-inverted", "playback.stream", "boundary", "GET", "/api/stream/5",
         headers={"Range": "bytes=200-100"}, diffs=["DIFF-001"],
         note="**K-02**：end<start 得到负 Content-Length，uvicorn 直接断开连接（客户端看到 "
              "协议错误，没有 HTTP 状态码）。Rust 按 DIFF-001 返回 416")
    case("playback.stream.transcode", "playback.stream", "boundary", "GET",
         "/api/stream/5?transcode=audio&start=0",
         volatile=["response.body.sha256"],
         note="转码流：响应头 X-Content-Duration/X-Transcode-* 是契约的一部分；body 是 ffmpeg "
              "实时产物，字节不可复现")
    case("playback.stream.not-found", "playback.stream", "error", "GET", "/api/stream/999999")
    case("playback.stream.unauthorized", "playback.stream", "error", "GET", "/api/stream/5",
         auth="none", note="**401 样本**：media 路由无凭据")

    case("media_probe.media_info.normal", "media_probe.media_info", "normal", "GET",
         "/api/media-info/5")
    case("media_probe.media_info.tv", "media_probe.media_info", "boundary", "GET",
         "/api/media-info/22")
    case("media_probe.media_info.not-found", "media_probe.media_info", "error", "GET",
         "/api/media-info/999999")

    case("artwork.cover.local-file.normal", "artwork.cover", "normal", "GET", "/api/cover/20",
         note="cover_local 是媒体目录里的 poster.jpg → FileResponse 原字节")
    case("artwork.cover.cache-key", "artwork.cover", "boundary", "GET", "/api/cover/1",
         note="cover_local 是缓存键（没有 /）→ 先找 data/covers/<key>.jpg")
    case("artwork.cover.fallback-still", "artwork.cover", "boundary", "GET", "/api/cover/22",
         volatile=["response.body.sha256"],
         note="remote 封面不在回放表 → fetch_safe_image 返回 None → 用 ffmpeg 抽帧兜底"
              "（字节依赖 ffmpeg 构建）")
    case("artwork.cover.not-found", "artwork.cover", "error", "GET", "/api/cover/999999")

    case("artwork.continue_cover.normal", "artwork.continue_cover", "normal", "GET",
         "/api/continue-cover/1", volatile=["response.body.sha256"],
         note="200 分支：录制器按 covers.continue_snapshot_path() 的同一算法预置了一张续播"
              "截图（见 prepare_data_dir 的注释）。fixtures/media 的占位视频只有 2 秒，"
              "ffmpeg 抽不到 600s 处的帧，所以没法靠 POST /api/progress 现场生成")
    case("artwork.continue_cover.not-found", "artwork.continue_cover", "boundary", "GET",
         "/api/continue-cover/7",
         note="content_role=special 不做续播截图 → 404")
    case("artwork.continue_cover.unknown-movie", "artwork.continue_cover", "error", "GET",
         "/api/continue-cover/999999")

    case("artwork.episode_still.normal", "artwork.episode_still", "normal", "GET",
         "/api/episode-still/5", note="同目录的 <stem>.still.jpg 直接命中")
    case("artwork.episode_still.generated-fails", "artwork.episode_still", "boundary", "GET",
         "/api/episode-still/2",
         note="没有本地剧照 -> generate_video_still(movie.path) 用默认 30 秒抽帧；夹具视频"
              "只有 2 秒，抽不到帧 -> 404。真正有 200 的生成样本需要长度 >= 30 秒的媒体，"
              "见 A6.md 的'无法构造有意义的样本'一节")
    case("artwork.episode_still.not-found", "artwork.episode_still", "error", "GET",
         "/api/episode-still/999999")

    case("artwork.thumbnail.no-thumbnails", "artwork.thumbnail", "normal", "GET",
         "/api/thumbnail/21/0",
         note="金标库里 javdb_thumbnails 全为空 → 恒 404。**正常路径就是空结果**，"
              "括号里的 200 需要真实 Javdatabase 详情页的缩略图，见 A6.md")
    case("artwork.thumbnail.index-out-of-range", "artwork.thumbnail", "boundary", "GET",
         "/api/thumbnail/21/999")
    case("artwork.thumbnail.unknown-movie", "artwork.thumbnail", "error", "GET",
         "/api/thumbnail/999999/0")

    case("subtitles.tracks.normal", "subtitles.tracks", "normal", "GET",
         "/api/subtitle-tracks/21", note="内嵌 subrip(index 2) + 外挂 ass(1000)")
    case("subtitles.tracks.external-only", "subtitles.tracks", "boundary", "GET",
         "/api/subtitle-tracks/11")
    case("subtitles.tracks.not-found", "subtitles.tracks", "error", "GET",
         "/api/subtitle-tracks/999999")

    case("subtitles.subtitle.embedded", "subtitles.subtitle", "normal", "GET",
         "/api/subtitle/21/2", note="内嵌字幕转 WebVTT，带 Access-Control-Allow-Origin: *")
    case("subtitles.subtitle.external-ass", "subtitles.subtitle", "boundary", "GET",
         "/api/subtitle/21/1000", note="外挂 ASS 原样透传（text/plain）")
    case("subtitles.subtitle.undecodable", "subtitles.subtitle", "error", "GET",
         "/api/subtitle/5/1000", diffs=[],
         note="外挂 SRT 被当作 UTF-16 解码失败（DIFF-046 的同一类误判）→ 404")
    case("subtitles.subtitle.not-found", "subtitles.subtitle", "error", "GET",
         "/api/subtitle/999999/0")

    case("subtitles.subtitle_content.embedded", "subtitles.subtitle_content", "normal", "GET",
         "/api/subtitle-content/21/2", note="与 /api/subtitle 同一个 payload，但**没有** CORS 头")
    case("subtitles.subtitle_content.external-ass", "subtitles.subtitle_content", "boundary",
         "GET", "/api/subtitle-content/21/1000")
    case("subtitles.subtitle_content.not-found", "subtitles.subtitle_content", "error", "GET",
         "/api/subtitle-content/21/100")

    case("subtitles.subtitle_file.normal", "subtitles.subtitle_file", "normal", "GET",
         f"/api/subtitle-file/21/1000/{SUB_NAME_ASS}",
         note=".m3u 里的外挂字幕下载链接；filename 只影响 Content-Disposition")
    case("subtitles.subtitle_file.embedded-index", "subtitles.subtitle_file", "error", "GET",
         f"/api/subtitle-file/21/2/{SUB_NAME_ASS}",
         note="track_index<1000 一律 404（外挂字幕通道）")
    case("subtitles.subtitle_file.out-of-range", "subtitles.subtitle_file", "error", "GET",
         f"/api/subtitle-file/21/1999/{SUB_NAME_ASS}")

    case("playback.external_playlist.normal", "playback.external_playlist", "normal", "GET",
         "/api/external-play/5.m3u")
    case("playback.external_playlist.with-subs", "playback.external_playlist", "boundary", "GET",
         "/api/external-play/21.m3u",
         note="外挂字幕会生成 #EXTVLCOPT/#EXT-X-MPV-OPT 行；地址里的端口取自请求")
    case("playback.external_playlist.bad-id", "playback.external_playlist", "error", "GET",
         "/api/external-play/abc.m3u",
         note="**422 样本**：路径段里的 id 不是整数")
    case("playback.external_playlist.not-found", "playback.external_playlist", "error", "GET",
         "/api/external-play/999999.m3u")

    case("playback.media_file.normal", "playback.media_file", "normal", "GET",
         f"/api/media/{MEDIA_STILL}",
         note="路径相对 media_root（fixtures/）；这是 Home.tsx 里 getCoverSrc() 直接拼的 URL")
    case("playback.media_file.empty-tail", "playback.media_file", "boundary", "GET",
         "/api/media/", note="FastAPI 的 {file_path:path} 能匹配空尾；handler 返回 404")
    case("playback.media_file.traversal", "playback.media_file", "error", "GET",
         "/api/media/%2e%2e%2f%2e%2e%2fetc%2fpasswd")
    case("playback.media_file.not-found", "playback.media_file", "error", "GET",
         "/api/media/media/JAV/nope.jpg")
    case("playback.media_file.unauthorized", "playback.media_file", "error", "GET",
         f"/api/media/{MEDIA_STILL}", auth="none", note="**401 样本**")
    case("playback.media_file.bad-media-token", "playback.media_file", "boundary", "GET",
         f"/api/media/{MEDIA_STILL}",
         query={"token": "media:1:nonce:0000000000000000000000000000000000000000000000000000000000000000"},
         auth="none", note="伪造媒体 token → 401（DIFF-004 修复前用的是默认密钥）")

    # ── 阶段 4：写路由（顺序即回放顺序，后面的样本依赖前面的写入）────────
    case("gateway.media_token.normal", "gateway.media_token", "normal", "POST",
         "/api/media-token", volatile=["response.body.token", "response.body.expires_at"],
         note="令牌内含 int(time.time()) 过期时间，只比格式不比取值")

    case("host.config.save.normal", "host.config.save", "normal", "POST", "/api/config",
         json_body={"scraper_http_timeout": 10, "update_check_interval_hours": 24},
         diffs=["DIFF-006"])
    case("host.config.save.masked-token", "host.config.save", "boundary", "POST", "/api/config",
         json_body={"tmdb_access_token": "repl***cdef"}, diffs=["DIFF-006"],
         note="含 '***' 的掩码回显被忽略，不会覆盖真 token")

    case("catalog.movie_edit.normal", "catalog.movie_edit", "normal", "PUT", "/api/movies/1",
         json_body={"title": "黑客帝国 修订"})
    case("catalog.movie_edit.no-fields", "catalog.movie_edit", "error", "PUT", "/api/movies/1",
         json_body={})
    case("catalog.movie_edit.unknown-movie", "catalog.movie_edit", "boundary", "PUT",
         "/api/movies/999999", json_body={"title": "x"},
         note="UPDATE 0 行也返回 {'ok': true}（没有存在性检查）")

    case("catalog.movie_tags.add.normal", "catalog.movie_tags.add", "normal", "POST",
         "/api/movies/1/tags", json_body={"tag": "语料标签"})
    case("catalog.movie_tags.add.empty-tag", "catalog.movie_tags.add", "error", "POST",
         "/api/movies/1/tags", json_body={}, note="空 tag → 400，且 body 是默认 'Bad Request'")
    case("catalog.movie_tags.remove.normal", "catalog.movie_tags.remove", "normal", "DELETE",
         "/api/movies/1/tags/" + _q("语料标签"))

    case("catalog.categories.create.normal", "catalog.categories.create", "normal", "POST",
         "/api/categories", json_body={"name": "语料分类", "movie_ids": [1, 2]})
    case("catalog.categories.create.missing-name", "catalog.categories.create", "error", "POST",
         "/api/categories", json_body={"movie_ids": []},
         note="缺 name → KeyError → 500。**这是现有 Python 的未登记缺陷**（请求体没有 schema，"
              "handler 也不校验），Rust 侧要按 422/400 处理需先登记 DIFF")
    case("catalog.categories.update.normal", "catalog.categories.update", "normal", "PUT",
         "/api/categories/2", json_body={"name": "全部动画", "movie_ids": [1, 2, 3]})
    case("catalog.categories.update.unknown-id", "catalog.categories.update", "boundary", "PUT",
         "/api/categories/999999", json_body={"name": "不存在", "movie_ids": []},
         note="UPDATE 0 行仍回显请求体 + 路径上的 id")
    case("catalog.categories.delete.normal", "catalog.categories.delete", "normal", "DELETE",
         "/api/categories/4")
    case("catalog.categories.delete.unknown-id", "catalog.categories.delete", "boundary",
         "DELETE", "/api/categories/999999",
         note="删不存在的 id 仍是 200 {'ok': true}")

    case("catalog.folder_edit.normal", "catalog.folder_edit", "normal", "PUT", "/api/folder/edit",
         json_body={"folder": "JAV/SNIS-001", "media_root": MEDIA_ROOT_VALUE,
                    "fields": {"title": "SNIS-001 修订"}})
    case("catalog.folder_edit.no-fields", "catalog.folder_edit", "boundary", "PUT",
         "/api/folder/edit",
         json_body={"folder": "JAV/SNIS-001", "media_root": MEDIA_ROOT_VALUE, "fields": {}})
    case("catalog.folder_edit.missing-folder", "catalog.folder_edit", "error", "PUT",
         "/api/folder/edit", json_body={"media_root": MEDIA_ROOT_VALUE})

    case("catalog.folder_watched.normal", "catalog.folder_watched", "normal", "POST",
         "/api/folder/watched",
         json_body={"folder": "JAV/SNIS-001", "media_root": MEDIA_ROOT_VALUE, "watched": True})
    case("catalog.folder_watched.error", "catalog.folder_watched", "error", "POST",
         "/api/folder/watched", json_body={"media_root": MEDIA_ROOT_VALUE})

    case("catalog.folder_specials.save.normal", "catalog.folder_specials.save", "normal",
         "POST", "/api/folder/specials",
         json_body={"folder": "Anime/葬送的芙莉莲", "media_root": MEDIA_ROOT_VALUE,
                    "show_specials": False})
    case("catalog.folder_specials.save.error", "catalog.folder_specials.save", "error", "POST",
         "/api/folder/specials", json_body={"media_root": MEDIA_ROOT_VALUE})

    case("catalog.folder_delete.normal", "catalog.folder_delete", "normal", "POST",
         "/api/folder/delete",
         json_body={"folder": "Long Names", "media_root": MEDIA_ROOT_VALUE},
         note="连子目录一起删 movies 与 tags；删完 Long Names 的 1 条记录")
    case("catalog.folder_delete.missing-folder", "catalog.folder_delete", "error", "POST",
         "/api/folder/delete", json_body={"media_root": MEDIA_ROOT_VALUE})

    case("artwork.movie_cover.multipart", "artwork.movie_cover", "normal", "POST",
         "/api/movies/20/cover", files={"file": ("cover.jpg", "image/jpeg")},
         note="multipart 分支：Pillow 重编码后写入 data/covers/md5(content)[:16].jpg")
    case("artwork.movie_cover.json-branch", "artwork.movie_cover", "boundary", "POST",
         "/api/movies/20/cover",
         json_body={"url": "https://image.tmdb.org/t/p/w500/eMurN09rDC2qeEv3npkUbcJfIXN.jpg"},
         diffs=["DIFF-049"],
         note="**DIFF-049**：`file: UploadFile = File(None)` 让 FastAPI 把请求体当 multipart "
              "解析，JSON 分支恒不可达 → 恒 400 'No cover source provided'。"
              "Rust 要按 Content-Type 分派。")
    case("artwork.movie_cover.empty", "artwork.movie_cover", "error", "POST",
         "/api/movies/20/cover", note="既没有文件也没有 JSON → 400")
    case("artwork.movie_cover.not-found", "artwork.movie_cover", "error", "POST",
         "/api/movies/999999/cover", files={"file": ("cover.jpg", "image/jpeg")})

    case("artwork.folder_backdrop.normal", "artwork.folder_backdrop", "normal", "POST",
         "/api/folder/backdrop",
         json_body={"folder": "Movies/2021/沙丘 Dune (2021)", "media_root": MEDIA_ROOT_VALUE,
                    "url": "https://image.tmdb.org/t/p/w1280/tlm8UkiQsitc8rSuIAscQDCnP8d.jpg"})
    case("artwork.folder_backdrop.no-url", "artwork.folder_backdrop", "boundary", "POST",
         "/api/folder/backdrop",
         json_body={"folder": "JAV/SNIS-001", "media_root": MEDIA_ROOT_VALUE})
    case("artwork.folder_backdrop.no-folder", "artwork.folder_backdrop", "error", "POST",
         "/api/folder/backdrop", json_body={"media_root": MEDIA_ROOT_VALUE})

    case("artwork.folder_cover.normal", "artwork.folder_cover", "normal", "POST",
         "/api/folder/cover",
         json_body={"folder": "Movies/2021/沙丘 Dune (2021)", "media_root": MEDIA_ROOT_VALUE,
                    "url": "https://image.tmdb.org/t/p/w500/eMurN09rDC2qeEv3npkUbcJfIXN.jpg"})
    case("artwork.folder_cover.missing-url", "artwork.folder_cover", "error", "POST",
         "/api/folder/cover",
         json_body={"folder": "JAV/SNIS-001", "media_root": MEDIA_ROOT_VALUE})

    case("artwork.continue_cover_reset.normal", "artwork.continue_cover_reset", "normal", "POST",
         "/api/continue-cover-reset/1", sleep=0.3,
         note="删掉上一步生成的续播截图（接着的 continue_cover 才有 404 样本）")
    case("artwork.continue_cover_reset.unauthorized", "artwork.continue_cover_reset", "error",
         "POST", "/api/continue-cover-reset/1", auth="none", note="**401 样本**")
    case("artwork.continue_cover.after-reset", "artwork.continue_cover", "boundary", "GET",
         "/api/continue-cover/1", sleep=0.3,
         note="上一条 reset 删掉截图后回到 404：续播封面是'有就返回、没有就 404'，不会即时重生成")

    case("catalog.library_passwords.save.normal", "catalog.library_passwords.save", "normal",
         "POST", "/api/library-passwords",
         json_body={"media_root": MEDIA_ROOT_VALUE, "password": LIB_PASS})
    case("catalog.library_passwords.save.missing-root", "catalog.library_passwords.save",
         "error", "POST", "/api/library-passwords", json_body={},
         note="400 且 detail 是默认 'Bad Request'")
    case("catalog.library_verify.correct", "catalog.library_verify", "normal", "POST",
         "/api/library-verify",
         json_body={"media_root": MEDIA_ROOT_VALUE, "password": LIB_PASS}, diffs=["DIFF-011"])
    case("catalog.library_verify.wrong", "catalog.library_verify", "boundary", "POST",
         "/api/library-verify",
         json_body={"media_root": MEDIA_ROOT_VALUE, "password": "wrong"}, diffs=["DIFF-011"])
    case("catalog.library_verify.missing-root", "catalog.library_verify", "error", "POST",
         "/api/library-verify", json_body={})

    case("catalog.library_settings.save.empty-root", "catalog.library_settings.save", "normal",
         "POST", "/api/library-settings",
         json_body={"media_root": EMPTY_ROOT_VALUE, "scraper": "none"},
         note="给空目录注册一个 scraper=none 的库；顺便走一遍 '设为 none 立即取消扫描' 分支")
    case("catalog.library_settings.save.javdatabase", "catalog.library_settings.save", "boundary",
         "POST", "/api/library-settings",
         json_body={"media_root": MEDIA_ROOT_VALUE, "scraper": "javdatabase"},
         note="切到 javdatabase 才能通过 /api/javdb/fetch 的库校验")
    case("catalog.library_settings.save.missing-root", "catalog.library_settings.save", "error",
         "POST", "/api/library-settings", json_body={"scraper": "auto"})

    case("metadata.javdb_fetch.normal", "metadata.javdb_fetch", "normal", "POST",
         "/api/javdb/fetch", query={"code": "SSIS-001", "media_root": MEDIA_ROOT_VALUE},
         note="走 A7 的 javdatabase 回放（详情页 200）")
    case("metadata.javdb_fetch.not-found", "metadata.javdb_fetch", "boundary", "POST",
         "/api/javdb/fetch", query={"code": "ZZZZ-999", "media_root": MEDIA_ROOT_VALUE},
         note="查不到也返回 200 + {'error': 'Not found'}，不映射成 404")
    case("metadata.javdb_fetch.missing-code", "metadata.javdb_fetch", "error", "POST",
         "/api/javdb/fetch", query={"media_root": MEDIA_ROOT_VALUE},
         note="**422 样本**：必填 query 缺失")

    case("catalog.library_settings.restore-auto", "catalog.library_settings.save", "normal", "POST",
         "/api/library-settings",
         json_body={"media_root": MEDIA_ROOT_VALUE, "scraper": "auto"},
         note="把媒体的库设置还原成 auto，后面的刮削样本才对得上金标库")

    case("metadata.javdb_fetch.wrong-library", "metadata.javdb_fetch", "error", "POST",
         "/api/javdb/fetch", query={"code": "SSIS-001", "media_root": MEDIA_ROOT_VALUE},
         note="库已还原成 auto → 400 'Javdatabase is only available for libraries using the "
              "javdatabase scraper'")

    case("metadata.movie_rescrape.normal", "metadata.movie_rescrape", "normal", "POST",
         "/api/movies/1/rescrape")
    case("metadata.movie_rescrape.not-found", "metadata.movie_rescrape", "error", "POST",
         "/api/movies/999999/rescrape")
    case("metadata.movie_rescrape.special", "metadata.movie_rescrape", "boundary", "POST",
         "/api/movies/7/rescrape", note="special 内容不支持刮削 → 400")

    case("metadata.movie_manual_scrape.normal", "metadata.movie_manual_scrape", "normal",
         "POST", "/api/movies/22/manual-scrape",
         json_body={"source_id": "1399", "media_type": "tv", "scraper": "tmdb_tv"})
    case("metadata.movie_manual_scrape.missing-query", "metadata.movie_manual_scrape", "error",
         "POST", "/api/movies/22/manual-scrape", json_body={})

    case("metadata.rescrape_folder.normal", "metadata.rescrape_folder", "normal", "POST",
         "/api/rescrape-folder",
         json_body={"folder": "Anime/Movie [tmdbid=603]", "media_root": MEDIA_ROOT_VALUE})
    case("metadata.rescrape_folder.empty-folder", "metadata.rescrape_folder", "error", "POST",
         "/api/rescrape-folder", json_body={"media_root": MEDIA_ROOT_VALUE},
         note="400 folder required（在 media_root 校验之前）")
    case("metadata.rescrape_folder.unknown-folder", "metadata.rescrape_folder", "boundary",
         "POST", "/api/rescrape-folder",
         json_body={"folder": "No Such Folder", "media_root": MEDIA_ROOT_VALUE},
         note="库里没有这个文件夹 → 400 'No movies found in folder'")

    case("metadata.search_scrape.normal", "metadata.search_scrape", "normal", "POST",
         "/api/search-scrape",
         json_body={"query": "Dune", "scraper": "tmdb_movie", "media_root": MEDIA_ROOT_VALUE})
    case("metadata.search_scrape.missing-query", "metadata.search_scrape", "error", "POST",
         "/api/search-scrape", json_body={"media_root": MEDIA_ROOT_VALUE})
    case("metadata.search_scrape.unknown-scraper", "metadata.search_scrape", "boundary", "POST",
         "/api/search-scrape",
         json_body={"query": "Dune", "scraper": "no_such_scraper",
                    "media_root": MEDIA_ROOT_VALUE},
         note="未知刮削器 → search_for_scrape 抛 ValueError → 400 + 原文")

    case("metadata.rescrape_folder_manual.normal", "metadata.rescrape_folder_manual", "normal",
         "POST", "/api/rescrape-folder-manual",
         json_body={"folder": "Anime/Movie [tmdbid=603]", "media_root": MEDIA_ROOT_VALUE,
                    "query": "The Matrix", "scraper": "tmdb_movie"})
    case("metadata.rescrape_folder_manual.missing-query", "metadata.rescrape_folder_manual",
         "error", "POST", "/api/rescrape-folder-manual",
         json_body={"folder": "Anime/Movie [tmdbid=603]", "media_root": MEDIA_ROOT_VALUE})

    case("metadata.apply_folder_scrape.normal", "metadata.apply_folder_scrape", "normal",
         "POST", "/api/apply-folder-scrape",
         json_body={"folder": "Anime/Movie [tmdbid=603]", "media_root": MEDIA_ROOT_VALUE,
                    "source_id": "603", "source": "tmdb", "media_type": "movie"})
    case("metadata.apply_folder_scrape.missing-source-id", "metadata.apply_folder_scrape",
         "error", "POST", "/api/apply-folder-scrape",
         json_body={"folder": "Anime/Movie [tmdbid=603]", "media_root": MEDIA_ROOT_VALUE})

    case("metadata.search_backdrops.normal", "metadata.search_backdrops", "normal", "POST",
         "/api/search-backdrops",
         json_body={"results": [{"source": "tmdb", "source_id": "603", "media_type": "movie",
                                 "title": "黑客帝国"}]})
    case("metadata.search_backdrops.empty", "metadata.search_backdrops", "boundary", "POST",
         "/api/search-backdrops", json_body={},
         note="空 results 短路返回 {'backdrops': []}")

    case("metadata.scraper_plugins.install.normal", "metadata.scraper_plugins.install",
         "normal", "POST", "/api/scraper-plugins/install",
         files={"file": ("corpus_probe.zip", "application/zip")},
         volatile=["response.body.plugin.installed_at", "response.body.plugin.updated_at"],
         note="安装后默认 disabled（未启用前不会加载插件代码）")
    case("metadata.scraper_plugins.install.bad-suffix", "metadata.scraper_plugins.install",
         "error", "POST", "/api/scraper-plugins/install",
         files={"file": ("corpus-upload.txt", "text/plain")},
         note="400 'Only .zip scraper plugins are supported'（先读文件再判后缀）")
    case("metadata.scraper_plugins.enable.normal", "metadata.scraper_plugins.enable", "normal",
         "POST", "/api/scraper-plugins/corpus_probe/enable",
         volatile=["response.body.plugin.updated_at"])
    case("metadata.scraper_plugins.enable.unknown", "metadata.scraper_plugins.enable", "error",
         "POST", "/api/scraper-plugins/no_such_plugin/enable")
    case("metadata.scraper_plugins.disable.normal", "metadata.scraper_plugins.disable", "normal",
         "POST", "/api/scraper-plugins/corpus_probe/disable",
         volatile=["response.body.plugin.updated_at"])
    case("metadata.scraper_plugins.disable.unknown", "metadata.scraper_plugins.disable", "error",
         "POST", "/api/scraper-plugins/no_such_plugin/disable")
    case("metadata.scraper_plugins.delete.normal", "metadata.scraper_plugins.delete", "normal",
         "DELETE", "/api/scraper-plugins/corpus_probe")
    case("metadata.scraper_plugins.delete.unknown", "metadata.scraper_plugins.delete", "error",
         "DELETE", "/api/scraper-plugins/no_such_plugin")

    case("subtitles.fonts.upload.normal", "subtitles.fonts.upload", "normal", "POST",
         "/api/subtitle-fonts/upload",
         files={"file": ("CorpusUpload.ttf", "font/ttf")},
         volatile=["response.body.name", "response.body.family"],
         diffs=[],
         note="**F-13**：存盘用的是临时文件名（tmpXXXX.ttf），不是上传时的名字 → "
              "name/family 每次都不一样，只比形状")
    case("subtitles.fonts.upload.bad-suffix", "subtitles.fonts.upload", "error", "POST",
         "/api/subtitle-fonts/upload",
         files={"file": ("CorpusUpload.jpg", "image/jpeg")})
    case("subtitles.fonts.delete.normal", "subtitles.fonts.delete", "normal", "DELETE",
         "/api/subtitle-fonts/CorpusDeleteMe.ttf")
    case("subtitles.fonts.delete.unknown", "subtitles.fonts.delete", "error", "DELETE",
         "/api/subtitle-fonts/NoSuchFont.ttf")
    case("subtitles.fonts.delete.empty-name", "subtitles.fonts.delete", "boundary", "DELETE",
         "/api/subtitle-fonts/",
         note="DELETE 只注册了单段 {name}，尾斜杠空名匹配不到路由 -> 405 Method Not Allowed"
              "（Allow: GET），因为同 URL 上还有 GET 的 catch-all。注意与 GET 空名的 500 是"
              "两种不同的偏差；Rust 全走 catch-all，DELETE 要显式拒绝空名/含 '/' 的名字")

    case("catalog.review_queue.approve.normal", "catalog.review_queue.approve", "normal", "POST",
         "/api/review-queue/12/approve")
    case("catalog.review_queue.approve.unknown", "catalog.review_queue.approve", "boundary",
         "POST", "/api/review-queue/999999/approve",
         note="不存在的 id 也是 200（UPDATE 0 行）")
    case("catalog.review_queue.clear.normal", "catalog.review_queue.clear", "normal", "POST",
         "/api/review-queue/clear")

    case("catalog.movie_delete.normal", "catalog.movie_delete", "normal", "DELETE",
         "/api/movies/14", note="删 1 行 movies + 它的 tags；user_data 变成孤儿（设计如此）")
    case("catalog.movie_delete.unknown", "catalog.movie_delete", "boundary", "DELETE",
         "/api/movies/999999", note="删不存在的 id 仍 200")

    case("gateway.change_password.wrong-old", "gateway.change_password", "error", "POST",
         "/api/auth/change-password",
         json_body={"old_username": ADMIN_USER, "old_password": "wrong",
                    "new_username": ADMIN_USER, "new_password": NEW_ADMIN_PASS})
    case("gateway.change_password.short-new", "gateway.change_password", "boundary", "POST",
         "/api/auth/change-password",
         json_body={"old_username": ADMIN_USER, "old_password": ADMIN_PASS,
                    "new_username": ADMIN_USER, "new_password": "short"},
         note="旧凭据正确但新密码 <8 位 → 400 + 具体原因")

    case("gateway.auth_login.normal", "gateway.auth_login", "normal", "POST",
         "/api/auth/login", auth="none",
         json_body={"username": ADMIN_USER, "password": ADMIN_PASS},
         volatile=["response.body.token"])
    case("gateway.auth_login.bad-credentials", "gateway.auth_login", "error", "POST",
         "/api/auth/login", auth="none",
         json_body={"username": ADMIN_USER, "password": "nope"},
         note="401 Invalid credentials（公开路由，走的是业务 401 而不是中间件 401）")
    case("gateway.auth_login.empty-body", "gateway.auth_login", "boundary", "POST",
         "/api/auth/login", auth="none", json_body={})
    case("gateway.auth_setup.already-initialized", "gateway.auth_setup", "boundary", "POST",
         "/api/auth/setup", auth="none",
         json_body={"username": "other", "password": "OtherPass123"},
         diffs=["DIFF-006"],
         note="已配置管理员 → 409（DIFF-006 修复后 config.json 损坏也不会重新开放）")

    case("updater.perform.unsupported-mode", "updater.perform", "boundary", "POST",
         "/api/update/perform", json_body={"version": "1.1.01", "mode": "bogus"},
         note="未知 mode 从 perform_update 返回 ok=false -> 500（不是 400）")
    case("updater.perform.missing-version", "updater.perform", "error", "POST",
         "/api/update/perform", json_body={})
    case("updater.perform.no-release", "updater.perform", "error", "POST",
         "/api/update/perform", json_body={"version": "9.9.99"},
         note="离线拿不到 GitHub release → perform_update 返回 ok=false → 路由映射成 500")
    # ── 阶段 6：备份（只读，必须在任何恢复之前）──────────────────────────
    case("backup.create.core.normal", "backup.create", "normal", "GET", "/api/backup",
         headers={"Accept": "*/*"},
         save_body_to="${DATA_DIR}/backups/self-backup.db",
         volatile=["response.headers.content-disposition", "response.body.sha256",
                   "response.body.length", "response.headers.content-length"],
         diffs=["DIFF-002", "DIFF-003"],
         note="core 备份走 sqlite3.backup()（正确的那个）；文件名带 %Y%m%d_%H%M%S 时间戳，"
              "SQLite 页里也带着 WAL/变更计数，字节不可复现")
    case("backup.create.full.normal", "backup.create", "normal", "GET", "/api/backup",
         query={"backup_type": "full"},
         volatile=["response.headers.content-disposition", "response.body.sha256",
                   "response.body.length", "response.headers.content-length"],
         diffs=["DIFF-002", "DIFF-003"],
         note="**K-01**：full 备份直接把 SQLite 主文件和目录塞进 tar.gz，WAL 里未 checkpoint "
              "的写入会丢；tar 的 mtime 让字节不可复现")

    # ── 阶段 7：恢复 .db（本身安全，恢复完库仍是完整的）──────────────────
    case("backup.restore.normal", "backup.restore", "normal", "POST", "/api/restore",
         json_body={"path": "${DATA_DIR}/backups/corpus-restore.db"},
         diffs=["DIFF-007"],
         note="path 必须是 data 目录内的 .db/.gz；用 ${DATA_DIR} 占位，录制时才替换。"
              "这条之后库被换回金标库初始状态（前面的写入全部丢失）——**所以恢复完必须"
              "重新建立后续样本依赖的状态**")
    case("backup.restore.missing-path", "backup.restore", "error", "POST", "/api/restore",
         json_body={})
    case("backup.restore.bad-suffix", "backup.restore", "error", "POST", "/api/restore",
         json_body={"path": "/etc/passwd"},
         note="400 + 空后缀拼出来的 'Invalid backup file type: '（原文带冒号后什么都没有）")
    case("backup.restore.not-found", "backup.restore", "boundary", "POST", "/api/restore",
         json_body={"path": "${DATA_DIR}/backups/does-not-exist.db"})

    # 恢复把库换回初始状态，凭据在 config.json 里不受影响，但库里的 library_settings
    # 只剩一条 fixtures/media；后面的 library_clear 依赖它，所以放在恢复之后。
    case("metadata.library_clear.missing-root", "metadata.library_clear", "error", "POST",
         "/api/library/clear", json_body={},
         note="400 media_root required —— 在 handler 里先于任何数据库访问")
    case("metadata.library_clear.normal", "metadata.library_clear", "normal", "POST",
         "/api/library/clear", json_body={"media_root": MEDIA_ROOT_VALUE},
         note="清掉该库所有已刮削字段（title/cover/tmdb_id/...）；这条之后 movies 行还在，"
              "但刮削信息被清空，所以它必须排在所有依赖刮削结果的样本之后")

    # ── 阶段 8：会改掉凭据 / 触发后台扫描 ────────────────────────────────
    case("catalog.setup_save.normal", "catalog.setup_save", "normal", "POST",
         "/api/setup/save", json_body={"libraries": []},
         note="这个 handler 无条件 asyncio.create_task(run_startup_scan())；为了不让它"
              "真的重扫全库并刮削（F-10），录制器在收尾时立刻停服，1 秒的 sleep 走不完")
    case("gateway.change_password.success", "gateway.change_password", "normal", "POST",
         "/api/auth/change-password",
         json_body={"old_username": ADMIN_USER, "old_password": ADMIN_PASS,
                    "new_username": ADMIN_USER, "new_password": NEW_ADMIN_PASS},
         note="成功后凭据变成 admin/CorpusPass456，之后只有 auth=app-new 的请求还通，"
              "auth=app 会变成 401 —— 这正好给出额外的 401 样本")

    # ── 阶段 9：上传恢复（**会让数据库损坏**，F-06 实测）─────────────────
    case("backup.restore_upload.no-file", "backup.restore_upload", "error", "POST",
         "/api/restore/upload",
         auth="app-new", note="没有文件 -> 400，在任何数据库访问之前")
    case("backup.restore_upload.bad-suffix", "backup.restore_upload", "error", "POST",
         "/api/restore/upload", files={"file": ("corpus-upload.txt", "text/plain")},
         auth="app-new", note="后缀不是 .db/.tar.gz -> 400，也在任何数据库访问之前")
    case("backup.restore_upload.normal", "backup.restore_upload", "normal", "POST",
         "/api/restore/upload",
         files={"file": ("${DATA_DIR}/backups/self-backup.db",
                         "application/octet-stream")},
         auth="app-new", diffs=["DIFF-007"],
         note="**自产自销**：上传的是上一条 `GET /api/backup` 自己产出的 core 备份"
              "（`save_body_to` 落盘的 /tmp 文件）。它内部一致（sqlite3.backup 生成），"
              "所以恢复 + 重建连接池都能成功，库里仍有 movies 行 —— 这正是正常路径。"
              "**F-06 的损坏症状在下面的 corrupts-database 样本里演示**")
    case("backup.restore_upload.corrupts-database", "backup.restore_upload", "error", "POST",
         "/api/restore/upload",
         files={"file": ("${DATA_DIR}/backups/corpus-upload.db",
                         "application/octet-stream")},
         auth="app-new", diffs=["DIFF-007"],
         note="上传的是一个**合法但全表清空**的 sqlite（VACUUM 过、integrity_check ok）。"
              "**F-06 实测复现**：handler 只把 _db_pool 置空，既不 checkpoint WAL 也不删 "
              "-wal/-shm；覆盖主库后重建连接池会读到旧 WAL -> 500 `Internal Server Error`"
              "（日志里是 `database disk image is malformed`）。所以它之后不能再有任何读库"
              "样本，rollback 只用文件指针")

    case("updater.rollback.success", "updater.rollback", "normal", "POST",
         "/api/update/rollback", auth="app-new", diffs=[],
         volatile=["response.body.message"],
         sleep=2.0,
         note="**必须最后发**：录制器预置了 releases/previous -> 1.1.00，所以走的是成功分支"
              "（{ok:true, message:'已回滚到 1.1.00，服务正在重启...', version:'1.1.00'}）。"
              "成功分支会调 _request_process_restart，1 秒后 os._exit(0) 杀掉服务进程。"
              "`没有可回滚的上一版本。` 的 400 分支要求 releases/ 为空，与这条互斥，"
              "两条不可能在同一次录制里同时出现，见 A6.md 的说明（这里按 error 类记，"
              "因为它的失败分支才是契约里登记的错误响应）")

    return CASE_SPECS


# ─────────────────────────────────────────────────────────────────────────── #
# 资产（输入文件）—— 全部确定性生成，提交在 fixtures/http-corpus/assets
# ─────────────────────────────────────────────────────────────────────────── #
def ensure_assets(assets_dir: Path) -> dict[str, Path]:
    import base64

    assets_dir.mkdir(parents=True, exist_ok=True)
    jpeg = base64.b64decode(TINY_JPEG_B64)
    (assets_dir / "cover.jpg").write_bytes(jpeg)
    (assets_dir / "CorpusUpload.ttf").write_bytes(bytes(range(256)) * 3)
    (assets_dir / "CorpusDeleteMe.ttf").write_bytes(bytes(reversed(range(256))) * 3)
    # 上传被拒的样本：扩展名不在白名单里（内容是 JPEG，看的是后缀）
    (assets_dir / "CorpusUpload.jpg").write_bytes(jpeg)
    (assets_dir / "corpus-upload.txt").write_bytes(b"not a backup\n")

    plugin_zip = assets_dir / "corpus_probe.zip"
    manifest = {
        "name": "corpus_probe",
        "version": "1.0.0",
        "label": "Corpus Probe",
        "description": "A6 http corpus sample plugin",
        "entrypoint": "plugin.py",
        "class_name": "CorpusProbeScraper",
        "supported_media_types": ["movie"],
    }
    plugin_py = (
        "from app.scrapers.base import BaseScraper, ScraperInfo\n"
        "\n"
        "\n"
        "class CorpusProbeScraper(BaseScraper):\n"
        "    name = \"corpus_probe\"\n"
        "    label = \"Corpus Probe\"\n"
        "    description = \"A6 http corpus sample plugin\"\n"
        "    supported_media_types = {\"movie\"}\n"
        "    requires_api_key = False\n"
        "    enabled = True\n"
        "\n"
        "    def info(self):\n"
        "        return ScraperInfo(\n"
        "            name=self.name,\n"
        "            label=self.label,\n"
        "            description=self.description,\n"
        "            supported_media_types=[\"movie\"],\n"
        "            requires_api_key=False,\n"
        "            enabled=True,\n"
        "        )\n"
        "\n"
        "    async def search(self, query, media_type=\"movie\"):\n"
        "        return []\n"
        "\n"
        "    async def get_detail(self, candidate):\n"
        "        return None\n"
    )
    with zipfile.ZipFile(plugin_zip, "w", zipfile.ZIP_DEFLATED) as zf:
        for name, payload in (("plugin.json", json.dumps(manifest, indent=2) + "\n"),
                              ("plugin.py", plugin_py)):
            info = zipfile.ZipInfo(name, date_time=(2020, 1, 1, 0, 0, 0))
            info.compress_type = zipfile.ZIP_DEFLATED
            info.external_attr = 0o644 << 16
            zf.writestr(info, payload)

    return {p.name: p for p in sorted(assets_dir.iterdir()) if p.is_file()}


# ─────────────────────────────────────────────────────────────────────────── #
# 服务器进程
# ─────────────────────────────────────────────────────────────────────────── #
def _password_hash(password: str) -> str:
    salt = bytes.fromhex("00112233445566778899aabbccddeeff")
    key = hashlib.pbkdf2_hmac("sha256", password.encode(), salt, 100000)
    return f"pbkdf2:{salt.hex()}:{key.hex()}"


def prepare_data_dir(data_dir: Path) -> None:
    # macOS 的 /var → /private/var 是符号链接。settings.data_dir 用的是环境变量里的
    # 原始字符串，而 /api/restore 会做 Path.resolve() 再比 is_relative_to(data_dir)，
    # 两边不一致就会误报 "outside data directory"。所以先把 data_dir 规范化。
    data_dir = data_dir.resolve()
    if data_dir.exists():
        shutil.rmtree(data_dir)
    for sub in ("logs", "covers", "stills", "backups", "fonts", "releases", "updates"):
        (data_dir / sub).mkdir(parents=True, exist_ok=True)
    shutil.copy2(GOLDEN_DB, data_dir / "browser.db")
    shutil.copy2(GOLDEN_DB, data_dir / "backups" / "corpus-restore.db")

    import base64

    (data_dir / "covers" / "4bcf61ea241051a2.jpg").write_bytes(
        base64.b64decode(TINY_JPEG_B64))

    # `POST /api/restore/upload` 的素材：一个**合法的** sqlite（表结构完整、所有表清空）。
    # 不能用"随便几个字节"，否则 sqlite 会报 "database disk image is malformed"，
    # 恢复后的连接池重建会 500 —— 那是坏输入的症状，不是正常路径。
    # 让 `/api/continue-cover/1` 的 **200 分支**可达。
    # 续播截图的文件名是 md5("continue:" + resolved_path + ":" + mtime_ns + ":" + size)[:16]，
    # 与 covers.continue_snapshot_path() 完全同源（这里照抄了三行；文件名算错就退回 404，
    # 不会把测试骗过）。为什么必须预置：`POST /api/progress` 只在 position>60s 时触发
    # 后台 ffmpeg，而 fixtures/media 的占位视频只有 2 秒，ffmpeg 在 600s 处抽不到帧
    # （generate_continue_snapshot 返回 None）。真实部署里这个文件就是那次抽帧的产物。
    video = (REPO_ROOT / "fixtures" / "media" / "Anime" / "Movie [tmdbid=603]"
             / "Movie [tmdbid=603].mkv")
    if video.exists():
        stat = video.stat()
        identity = f"continue:{video.resolve()}:{stat.st_mtime_ns}:{stat.st_size}"
        key = hashlib.md5(identity.encode()).hexdigest()[:16]
        snapshot = data_dir / "stills" / "continue" / f"{key}.jpg"
        snapshot.parent.mkdir(parents=True, exist_ok=True)
        snapshot.write_bytes(base64.b64decode(TINY_JPEG_B64))

    upload_db = data_dir / "backups" / "corpus-upload.db"
    shutil.copy2(GOLDEN_DB, upload_db)
    conn = sqlite3.connect(str(upload_db))
    try:
        tables = [row[0] for row in conn.execute(
            "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'")]
        for table in tables:
            conn.execute(f'DELETE FROM "{table}"')
        conn.commit()
        conn.execute("VACUUM")
        conn.commit()
    finally:
        conn.close()
    (data_dir / "fonts" / "SourceHanSansCN-Bold.ttf").write_bytes(bytes(range(256)) * 3)
    (data_dir / "fonts" / "CorpusDeleteMe.ttf").write_bytes(bytes(reversed(range(256))) * 3)

    # 预置一个"上一版本"应用包目录：`updater.rollback` 的成功分支要求
    # _read_pointer("previous") 指向 releases/<name>/ 且 _is_valid_app_dir() 成立
    # （有 app/main.py、frontend/dist/index.html、VERSION）。真实环境里它是上一次
    # 应用包更新的产物；这里用最小占位文件造出同样的前置条件。
    previous = data_dir / "releases" / "1.1.00"
    (previous / "app").mkdir(parents=True, exist_ok=True)
    (previous / "frontend" / "dist").mkdir(parents=True, exist_ok=True)
    (previous / "app" / "main.py").write_text("# a6 corpus placeholder\n", encoding="utf-8")
    (previous / "frontend" / "dist" / "index.html").write_text(
        "<!doctype html><title>placeholder</title>\n", encoding="utf-8")
    (previous / "VERSION").write_text("1.1.00\n", encoding="utf-8")
    (data_dir / "releases" / "previous").write_text("1.1.00\n", encoding="utf-8")

    config = {
        "javdb_base_url": "https://www.javdatabase.com",
        "tmdb_access_token": "replay-corpus-token-0123456789abcdef",
        "scrape_concurrency_per_library": 8,
        "scrape_global_concurrency": 16,
        "scraper_api_concurrency": 8,
        "scraper_http_timeout": 10.0,
        "update_check_enabled": True,
        "update_check_interval_hours": 24,
        # 刻意不写 auth_user / auth_password_hash：语料的第一条写请求就是
        # POST /api/auth/setup，由它把 admin/CorpusPass123 注册进 config.json。
        # 这样"首次建号"这条正常路径才有样本，且后续所有 app 请求的凭据与之自洽。
    }
    (data_dir / "config.json").write_text(
        json.dumps(config, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")


def _port_free(port: int) -> bool:
    with contextlib.closing(socket.socket(socket.AF_INET, socket.SOCK_STREAM)) as sock:
        sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        try:
            sock.bind(("127.0.0.1", port))
        except OSError:
            return False
    return True


def start_server(port: int, data_dir: Path, log_path: Path,
                 audit_path: Path | None = None) -> subprocess.Popen:
    if os.environ.get("MT_NET_OFFLINE") != "1":
        raise SystemExit("必须设置 MT_NET_OFFLINE=1（红线 13）")
    env = dict(os.environ)
    # 父进程环境里可能带着 AUTH_USER / AUTH_PASS（开发机常见，CI 里也可能有）。
    # pydantic-settings 会先读环境变量，语料就会录到"凭据来自环境"而不是
    # "凭据来自 POST /api/auth/setup" 的行为。全部清掉，只让 config.json 决定。
    for key in list(env):
        if key.startswith("AUTH_") or key.startswith("MEDIATREE_"):
            env.pop(key, None)
    env.update({
        "DATA_DIR": str(data_dir),
        "MEDIA_ROOT": "fixtures",
        "SCAN_ON_STARTUP": "false",
        "FILE_WATCHER_ENABLED": "false",
        "MT_NET_OFFLINE": "1",
        "TZ": "UTC",
        "PYTHONPATH": f"{BACKEND_DIR}{os.pathsep}{TOOLS_DIR}",
        "PYTHONUNBUFFERED": "1",
    })
    if audit_path is not None:
        env["MT_OFFLINE_AUDIT"] = str(audit_path)
    log = log_path.open("wb")
    proc = subprocess.Popen(
        [sys.executable, str(TOOLS_DIR / "http_corpus_server.py"), "--port", str(port)],
        cwd=str(REPO_ROOT), env=env, stdout=log, stderr=subprocess.STDOUT,
        start_new_session=True,
    )
    proc._a6_log = log  # type: ignore[attr-defined]
    return proc


def wait_ready(port: int, proc: subprocess.Popen, timeout: float = 60.0) -> None:
    import httpx

    deadline = time.monotonic() + timeout
    last = None
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            raise RuntimeError(f"服务进程提前退出（exit={proc.returncode}）")
        try:
            resp = httpx.get(f"http://127.0.0.1:{port}/api/health", timeout=2.0)
            if resp.status_code in (200, 503):
                return
        except Exception as exc:  # noqa: BLE001
            last = exc
        time.sleep(0.2)
    raise RuntimeError(f"服务在 {timeout}s 内没有就绪：{last}")


def stop_server(proc: subprocess.Popen, timeout: float = 15.0) -> None:
    """先 SIGTERM（让服务端有机会写离线审计），超时再 SIGKILL。"""
    if proc.poll() is None:
        with contextlib.suppress(Exception):
            proc.terminate()
        try:
            proc.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            with contextlib.suppress(Exception):
                proc.kill()
            with contextlib.suppress(Exception):
                proc.wait(timeout=timeout)
    log = getattr(proc, "_a6_log", None)
    if log is not None:
        with contextlib.suppress(Exception):
            log.close()


# ─────────────────────────────────────────────────────────────────────────── #
# 录制
# ─────────────────────────────────────────────────────────────────────────── #
def _load_routes() -> list[dict]:
    sys.path.insert(0, str(TOOLS_DIR))
    from yaml_subset import loads  # noqa: WPS433

    doc = loads(ROUTES_YAML.read_text(encoding="utf-8"))
    return list(doc.get("routes") or [])


def _code_counts() -> dict:
    """用 A1 的 AST 抽取器数出 103 装饰器 / 101 处理函数。

    不能从 routes.yaml 反推：契约里 `python_handler` 是装饰器行号，
    直接从契约数只会得到 103，看不出"两个处理函数各挂 GET+HEAD"这件事。
    """
    sys.path.insert(0, str(TOOLS_DIR))
    import extract_routes  # noqa: WPS433

    _routes, stats = extract_routes.extract()
    return {
        "decorators": stats["decorators"],
        "handler_functions": stats["handler_functions"],
        "multi_method_handlers": [
            {
                "handler": item.get("handler"),
                "source": item.get("source"),
                "line": item.get("line"),
                "methods": list(item.get("methods") or []),
            }
            for item in stats.get("multi_method_handlers") or []
        ],
    }


def _whitelist_headers(headers) -> dict:
    out = {}
    for key, value in headers.items():
        lowered = key.lower()
        if lowered in HEADER_WHITELIST:
            out[lowered] = value
    return out


def _encode_body(content: bytes, content_type: str) -> dict:
    digest = hashlib.sha256(content).hexdigest()
    lowered = (content_type or "").lower()
    is_text = ("json" in lowered or lowered.startswith("text/")
               or lowered.startswith("application/x-subrip")
               or lowered.startswith("audio/x-mpegurl"))
    # `inline` 只表示"正文是否被截断/存了原文"。
    # 二进制（图片、视频流、备份包）**永远不存原始字节**（红线 12），
    # 只给 sha256 + length，所以 inline 一律 false。
    if len(content) > INLINE_LIMIT:
        return {"encoding": "binary", "sha256": digest, "length": len(content),
                "inline": False, "content_type": content_type,
                "note": f"正文超过 {INLINE_LIMIT} 字节，只记 sha256 + length"}
    if is_text:
        try:
            text = content.decode("utf-8")
        except UnicodeDecodeError:
            return {"encoding": "binary", "sha256": digest, "length": len(content),
                    "inline": False, "content_type": content_type,
                    "note": "声明为文本但无法按 utf-8 解码，只记 sha256 + length"}
        return {"encoding": "utf-8-json" if "json" in lowered else "utf-8-text",
                "text": text, "sha256": digest, "length": len(content),
                "inline": True, "content_type": content_type}
    return {"encoding": "binary", "sha256": digest, "length": len(content),
            "inline": False, "content_type": content_type}


def _substitute(value: str, data_dir: Path) -> str:
    return str(value).replace("${DATA_DIR}", str(data_dir))


def _substitute_json(value, data_dir: Path):
    if isinstance(value, str):
        return _substitute(value, data_dir)
    if isinstance(value, list):
        return [_substitute_json(item, data_dir) for item in value]
    if isinstance(value, dict):
        return {key: _substitute_json(item, data_dir) for key, item in value.items()}
    return value


def send_case(client, case: dict, port: int, data_dir: Path, assets: dict) -> dict:
    import httpx

    path = _substitute(case["path"], data_dir)
    url = f"http://127.0.0.1:{port}{path}"
    query = {k: _substitute(v, data_dir) for k, v in case["query"].items()}

    # `Connection: close`：uvicorn 在 handler 抛未捕获异常（500）之后会直接收掉这条
    # keep-alive 连接，下一条复用它的请求就会拿到 `Connection reset by peer`。
    # 语料要求确定性，所以每条请求都显式要求关闭连接（同时记进 recorded request，
    # 回放方也照做）。
    request_headers = dict(case["headers"])
    request_headers["Connection"] = "close"
    password = {"app": ADMIN_PASS, "app-new": NEW_ADMIN_PASS}.get(case["auth"])
    if password:
        import base64

        raw = base64.b64encode(f"{ADMIN_USER}:{password}".encode()).decode()
        request_headers["Authorization"] = f"Basic {raw}"

    files = None
    file_meta = {}
    if case["files"]:
        files = []
        for field, (asset_name, content_type) in case["files"].items():
            if asset_name.startswith("${DATA_DIR}/"):
                # 录制期在临时 data 目录里生成的素材（例如"合法但空"的 sqlite）。
                # 不提交进仓库，录制时才产生。
                payload = Path(_substitute(asset_name, data_dir)).read_bytes()
                label = Path(asset_name).name
                file_meta[field] = {
                    "generated_at_record_time": asset_name,
                    "sha256": hashlib.sha256(payload).hexdigest(),
                    "length": len(payload),
                    "content_type": content_type,
                }
            else:
                asset_path = assets[asset_name]
                payload = asset_path.read_bytes()
                label = asset_name
                file_meta[field] = {
                    "asset": f"assets/{asset_name}",
                    "sha256": hashlib.sha256(payload).hexdigest(),
                    "length": len(payload),
                    "content_type": content_type,
                }
            files.append((field, (label, payload, content_type)))

    data = None
    json_body = None
    raw = None
    if case["json"] is not None:
        json_body = _substitute_json(case["json"], data_dir)
    elif case["raw"] is not None:
        raw = _substitute(case["raw"], data_dir) if isinstance(case["raw"], str) else case["raw"]

    recorded_request = {
        "method": case["method"],
        "path": path,
        "path_template": case["path"],
        "query": case["query"],
        "headers": {**case["headers"], "Connection": "close"},
        "auth": {"app": "app-basic", "app-new": "app-basic(new-password)"}.get(
            case["auth"], "none"),
        "body": None,
    }
    if json_body is not None:
        recorded_request["body"] = {"kind": "json", "json": json_body}
    elif files:
        recorded_request["body"] = {"kind": "multipart", "files": file_meta}
    elif raw is not None:
        payload = raw if isinstance(raw, bytes) else raw.encode()
        recorded_request["body"] = {
            "kind": "raw",
            "sha256": hashlib.sha256(payload).hexdigest(),
            "length": len(payload),
        }

    started = time.monotonic()
    error = None
    attempts = 2 if case["method"] in ("GET", "HEAD") else 1
    response = None
    for attempt in range(attempts):
        try:
            response = client.request(
                case["method"], url, params=query or None,
                headers=request_headers, json=json_body, files=files, content=raw,
                follow_redirects=False,
            )
            status = response.status_code
            headers = _whitelist_headers(response.headers)
            content = response.content
            content_type = response.headers.get("content-type", "")
            body = _encode_body(content, content_type)
            error = None
            break
        except httpx.HTTPError as exc:
            status = None
            headers = {}
            body = None
            error = f"{type(exc).__name__}: {exc}"
            content_type = ""
            if attempt + 1 < attempts:
                time.sleep(0.2)
    elapsed_ms = round((time.monotonic() - started) * 1000, 1)

    saved_to = ""
    if case.get("save_body_to") and response is not None and response.content \
            and response.status_code < 400:
        target = Path(_substitute(case["save_body_to"], data_dir))
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(response.content)
        saved_to = case["save_body_to"]

    return {
        "request": recorded_request,
        "response": {
            "status": status,
            "headers": headers,
            "body": body,
            "error": error,
            "elapsed_ms": elapsed_ms,
        },
        "saved_body_to": saved_to,
    }


def record_run(out_dir: Path, *, port: int, keep_data_dir: Path | None = None,
               verbose: bool = True) -> dict:
    import httpx

    cases = build_cases()
    routes = _load_routes()
    route_by_id = {r["id"]: r for r in routes}
    unknown = sorted({c["route"] for c in cases} - set(route_by_id))
    if unknown:
        raise SystemExit(f"案例引用了 contracts/routes.yaml 里不存在的 route id：{unknown}")

    assets_dir = out_dir / "assets"
    assets = ensure_assets(assets_dir)

    data_dir = (keep_data_dir or Path(tempfile.mkdtemp(prefix="a6-corpus-data-"))).resolve()
    prepare_data_dir(data_dir)
    log_dir = Path(tempfile.mkdtemp(prefix="a6-corpus-log-"))
    log_path = log_dir / "server.log"
    audit_path = log_dir / "offline-audit.json"

    if not _port_free(port):
        raise SystemExit(f"端口 {port} 被占用；用 --port 换一个（录制要求端口固定，"
                         "否则 external-play 的 .m3u 正文会变）")

    proc = start_server(port, data_dir, log_path, audit_path)
    records = []
    try:
        wait_ready(port, proc)
        with httpx.Client(timeout=httpx.Timeout(180.0, connect=10.0),
                          follow_redirects=False, http2=False) as client:
            total = len(cases)
            for index, case in enumerate(cases, start=1):
                entry = send_case(client, case, port, data_dir, assets)
                route = route_by_id[case["route"]]
                record = {
                    "schema": 1,
                    "seq": index,
                    "case_id": case["cid"],
                    "route_id": case["route"],
                    "class": case["klass"],
                    "python_handler": route.get("python_handler"),
                    "contract_row": {
                        "method": route.get("method"),
                        "path": route.get("path"),
                        "auth": route.get("auth"),
                        "timeout_ms": route.get("timeout_ms"),
                        "stream": route.get("stream"),
                    },
                    "request": entry["request"],
                    "response": entry["response"],
                    "notes": [case["note"]] if case["note"] else [],
                    "diffs": case["diffs"],
                    "volatile": case["volatile"],
                    "unordered": case["unordered"],
                    "environment_dependent": case["env"],
                }
                if entry.get("saved_body_to"):
                    record["notes"].append(
                        f"响应正文已落盘到 {entry['saved_body_to']}，作为后续请求的输入")
                records.append(record)
                if verbose:
                    status = entry["response"]["status"]
                    flag = "" if status and status < 400 else " !"
                    print(f"  [{index:>3}/{total}] {case['klass']:<8} "
                          f"{case['method']:<6} {case['path']:<58} -> {status}{flag}",
                          flush=True)
                if case["sleep"]:
                    time.sleep(case["sleep"])
    finally:
        stop_server(proc)

    audit = {}
    if audit_path.exists():
        try:
            audit = json.loads(audit_path.read_text(encoding="utf-8"))
        except json.JSONDecodeError:
            audit = {}
    manifest_extra = {
        "data_dir": str(data_dir),
        "server_log": str(log_path),
        "offline_audit": audit,
    }
    return {"records": records, "manifest_extra": manifest_extra, "assets": assets,
            "cases": cases, "routes": routes}


CLASS_ORDER = ("normal", "boundary", "error")


def write_corpus(out_dir: Path, result: dict, *, run_label: str) -> dict:
    records = result["records"]
    out_dir.mkdir(parents=True, exist_ok=True)
    for klass in CLASS_ORDER:
        path = out_dir / f"{klass}.jsonl"
        rows = [r for r in records if r["class"] == klass]
        with path.open("w", encoding="utf-8") as handle:
            for record in rows:
                handle.write(json.dumps(record, ensure_ascii=False, sort_keys=False) + "\n")
    return build_manifest(out_dir, records, result)


def build_manifest(out_dir: Path, records: list[dict], result: dict) -> dict:
    routes = result["routes"]
    code_counts = _code_counts()
    covered = {r["route_id"] for r in records}
    class_counts = {klass: sum(1 for r in records if r["class"] == klass)
                    for klass in CLASS_ORDER}

    status_histogram: dict[str, int] = {}
    for record in records:
        key = str(record["response"]["status"]) if record["response"]["status"] else "transport-error"
        status_histogram[key] = status_histogram.get(key, 0) + 1

    unauthorized = sorted({r["route_id"] for r in records
                           if r["response"]["status"] == 401})
    unprocessable = sorted({r["route_id"] for r in records
                            if r["response"]["status"] == 422})
    server_errors = sorted({r["route_id"] for r in records
                            if (r["response"]["status"] or 0) >= 500})

    missed = [r["id"] for r in routes if r["id"] not in covered]

    files = {}
    for klass in CLASS_ORDER:
        path = out_dir / f"{klass}.jsonl"
        payload = path.read_bytes()
        files[path.name] = {"sha256": hashlib.sha256(payload).hexdigest(),
                            "length": len(payload), "records": class_counts[klass]}

    class_by_route: dict[str, set] = {}
    for record in records:
        class_by_route.setdefault(record["route_id"], set()).add(record["class"])
    only_normal = [r["id"] for r in routes
                   if class_by_route.get(r["id"]) == {"normal"}]
    only_error = [r["id"] for r in routes
                  if class_by_route.get(r["id"]) == {"error"}]
    only_boundary = [r["id"] for r in routes
                     if class_by_route.get(r["id"]) == {"boundary"}]
    no_normal = [r["id"] for r in routes
                 if "normal" not in class_by_route.get(r["id"], set())]

    manifest = {
        "schema": 1,
        "card": "A6",
        "baseline_commit": BASELINE_COMMIT,
        "generated_by": "tools/golden/http_corpus.py record",
        "generator_sha256": hashlib.sha256(Path(__file__).read_bytes()).hexdigest(),
        "counterpart_server": "tools/golden/http_corpus_server.py",
        "routes_yaml": {
            "path": "contracts/routes.yaml",
            "sha256": hashlib.sha256(ROUTES_YAML.read_bytes()).hexdigest(),
            "route_rows": len(routes),
        },
        "code_counts": code_counts,
        "coverage": {
            "route_rows_total": len(routes),
            "route_rows_covered": len(routes) - len(missed),
            "route_rows_missing": missed,
            "handler_functions_total": code_counts["handler_functions"],
            "decorators_total": code_counts["decorators"],
            "distinct_cases": len(records),
            "routes_with_at_least_one_case": len(covered),
        },
        "classes": class_counts,
        "class_coverage": {
            "note": "每条路由的样本类别覆盖；no_normal 就是'构造不出正常样本'的路由，"
                    "原因写在本卡的 A6.md 里",
            "only_normal": only_normal,
            "only_boundary": only_boundary,
            "only_error": only_error,
            "no_normal": no_normal,
        },
        "status_histogram": dict(sorted(status_histogram.items())),
        "unauthorized_routes": unauthorized,
        "unprocessable_routes": unprocessable,
        "server_error_routes": server_errors,
        "replay_order": "按 seq 升序；三种 jsonl 必须合并后再回放（写请求会改变状态）",
        "request_templating": {
            "${DATA_DIR}": "录制时替换成本次临时数据目录；语料里保留占位符，"
                           "回放方要把它替换成自己的 data 目录",
        },
        "normalization": {
            "in_corpus": "none",
            "why": "语料保留 Python 的原始响应；归一化由 contract-harness（08-verification §2）"
                   "按 diff-rules.yaml 做",
            "volatile_paths": "每条记录的 volatile 字段列出两次录制之间取值会变的 JSON 路径",
            "environment_dependent": "标记 environment_dependent 的记录，正文取值依赖宿主机"
                                     "（字体安装、ffmpeg 构建、时钟），只比结构",
        },
        "offline": {
            "MT_NET_OFFLINE": "1",
            "upstream_replay": "fixtures/upstream/tape.jsonl（A7）",
            "guard": "http_corpus_server.py 在 import app.main 之前替换 httpx.Client/"
                     "AsyncClient 并禁用 socket.connect",
            "audit": "服务端进程退出时写的 offline-audit.json（见 run.offline_audit）："
                     "replay_hits / replay_misses / blocked_connect_count",
            "replay_hits": result["manifest_extra"]["offline_audit"].get("replay_hits"),
            "replay_misses": result["manifest_extra"]["offline_audit"].get("replay_misses"),
            "blocked_connect_count": result["manifest_extra"]["offline_audit"].get(
                "blocked_connect_count"),
        },
        "database": {
            "seed": "fixtures/db/user-state.db（A5）",
            "data_dir": "每次录制新建 /tmp/a6-corpus-data-*，不写仓库 data/",
            "media_root": "fixtures（MEDIA_ROOT），库里的 media_root 值是 fixtures/media",
        },
        "files": files,
        "replay_order_index": [
            {"seq": r["seq"], "class": r["class"], "case_id": r["case_id"],
             "route_id": r["route_id"], "status": r["response"]["status"]}
            for r in records
        ],
        "run": result["manifest_extra"],
    }
    (out_dir / "manifest.json").write_text(
        json.dumps(manifest, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    return manifest


# ─────────────────────────────────────────────────────────────────────────── #
# 校验 / 可重复性
# ─────────────────────────────────────────────────────────────────────────── #
def load_corpus(corpus_dir: Path) -> list[dict]:
    records = []
    for klass in CLASS_ORDER:
        path = corpus_dir / f"{klass}.jsonl"
        if not path.exists():
            raise SystemExit(f"缺少语料文件：{path}")
        for line in path.read_text(encoding="utf-8").splitlines():
            line = line.strip()
            if not line:
                continue
            record = json.loads(line)
            if record["class"] != klass:
                raise SystemExit(f"{path.name} 里有 class={record['class']} 的记录")
            records.append(record)
    records.sort(key=lambda r: r["seq"])
    seqs = [r["seq"] for r in records]
    if len(set(seqs)) != len(seqs):
        raise SystemExit("seq 有重复")
    return records


def verify_corpus(corpus_dir: Path) -> int:
    routes = _load_routes()
    rows = len(routes)
    counts = _code_counts()
    records = load_corpus(corpus_dir)
    covered = {r["route_id"] for r in records}
    missing = [r["id"] for r in routes if r["id"] not in covered]
    class_counts = {k: sum(1 for r in records if r["class"] == k) for k in CLASS_ORDER}

    unauthorized = sorted({r["route_id"] for r in records
                           if r["response"]["status"] == 401})
    unprocessable = sorted({r["route_id"] for r in records
                            if r["response"]["status"] == 422})
    transport = sorted({r["route_id"] for r in records
                        if r["response"]["status"] is None})
    server_errors = sorted({r["route_id"] for r in records
                            if (r["response"]["status"] or 0) >= 500})

    print(f"corpus:    {corpus_dir}")
    print(f"routes:    {rows} rows (contracts/routes.yaml) / "
          f"{counts['decorators']} decorators / {counts['handler_functions']} handler functions "
          f"(tools/golden/extract_routes.py)")
    print(f"records:   {len(records)}")
    print(f"classes:   normal={class_counts['normal']} "
          f"boundary={class_counts['boundary']} error={class_counts['error']}")
    print(f"covered:   {len(covered)}/{rows} route rows")
    print(f"401 routes ({len(unauthorized)}): {', '.join(unauthorized) or '(none)'}")
    print(f"422 routes ({len(unprocessable)}): {', '.join(unprocessable) or '(none)'}")
    print(f"500 routes ({len(server_errors)}): {', '.join(server_errors) or '(none)'}")
    class_by_route: dict[str, set] = {}
    for record in records:
        class_by_route.setdefault(record["route_id"], set()).add(record["class"])
    no_normal = [r["id"] for r in routes if "normal" not in class_by_route.get(r["id"], set())]
    print(f"routes without a normal sample ({len(no_normal)}): "
          f"{', '.join(no_normal) or '(none)'}")
    print(f"transport-error routes ({len(transport)}): {', '.join(transport) or '(none)'}")
    if missing:
        print(f"MISSING ({len(missing)}): {', '.join(missing)}")
        return 1
    if not unauthorized or not unprocessable:
        print("FAIL: 必须至少各有一条 401 与 422 样本")
        return 1
    class_set = {r["class"] for r in records}
    if class_set != set(CLASS_ORDER):
        print(f"FAIL: 三类样本不全，实际 {sorted(class_set)}")
        return 1
    if rows != counts["decorators"]:
        print(f"FAIL: 契约行数 {rows} != 代码装饰器数 {counts['decorators']}")
        return 1
    if counts["handler_functions"] != counts["decorators"] - 2:
        print(f"FAIL: 处理函数 {counts['handler_functions']} != 装饰器 "
              f"{counts['decorators']} - 2（两个 GET+HEAD 处理函数）")
        return 1
    print(f"OK: 覆盖全部 {rows} 行路由 / {counts['handler_functions']} 个处理函数 / "
          f"{counts['decorators']} 个装饰器；normal/boundary/error 三类齐全，含 401 与 422 样本")
    return 0


def _skeleton(value, depth: int = 0):
    if depth > 8:
        return "..."
    if isinstance(value, dict):
        return {k: _skeleton(v, depth + 1) for k, v in value.items()}
    if isinstance(value, list):
        return [f"list[{len(value)}]", _skeleton(value[0], depth + 1) if value else None]
    if isinstance(value, bool):
        return "bool"
    if isinstance(value, int):
        return "int"
    if isinstance(value, float):
        return "float"
    if value is None:
        return "null"
    return "str"


def _body_skeleton(body: dict | None, volatile: set | None = None):
    volatile = volatile or set()
    if not body:
        return None
    if body.get("encoding") == "binary" or not body.get("inline", False):
        # 二进制 / 超大正文：只比长度（sha256 在 check 里单独报为 value-only 差异）
        length = None if "response.body.length" in volatile else body.get("length")
        return {"encoding": body.get("encoding"), "length": length,
                "content_type": body.get("content_type")}
    text = body.get("text") or ""
    if body.get("encoding") == "utf-8-json":
        try:
            return {"json": _skeleton(json.loads(text))}
        except json.JSONDecodeError:
            return {"json": "unparsable", "length": body.get("length")}
    return {"text": "str", "length": body.get("length")}


def _diff_paths(left, right, prefix: str = "response.body", out: list | None = None) -> list:
    out = out if out is not None else []
    if type(left) is not type(right):
        out.append(prefix)
        return out
    if isinstance(left, dict):
        for key in sorted(set(left) | set(right)):
            if key not in left or key not in right:
                out.append(f"{prefix}.{key}")
            else:
                _diff_paths(left[key], right[key], f"{prefix}.{key}", out)
    elif isinstance(left, list):
        if len(left) != len(right):
            out.append(f"{prefix}[len]")
            return out
        for index, (l_item, r_item) in enumerate(zip(left, right)):
            _diff_paths(l_item, r_item, f"{prefix}[{index}]", out)
    elif left != right:
        out.append(prefix)
    return out


def _unordered_skeleton(body: dict | None, volatile: set | None = None):
    """`ORDER BY RANDOM()` 之类接口：只保证长度和元素形状，不保证顺序。"""
    if not body:
        return None
    if body.get("encoding") != "utf-8-json" or not body.get("inline"):
        return _body_skeleton(body, volatile)
    try:
        payload = json.loads(body.get("text") or "")
    except json.JSONDecodeError:
        return {"json": "unparsable", "length": body.get("length")}
    for key in ("movies", "items", "results", "covers", "fonts"):
        value = payload.get(key) if isinstance(payload, dict) else None
        if isinstance(value, list):
            shapes = sorted(json.dumps(_skeleton(item), sort_keys=True, ensure_ascii=False)
                            for item in value)
            return {"json": {**{k: _skeleton(v) for k, v in payload.items() if k != key},
                             key: f"unordered[{len(value)}]",
                             f"{key}.shapes": shapes}}
    return {"json": _skeleton(payload)}


def compare_runs(base_dir: Path, other_dir: Path) -> int:
    left = load_corpus(base_dir)
    right = load_corpus(other_dir)
    problems: list[str] = []

    if len(left) != len(right):
        problems.append(f"记录条数不同：{len(left)} vs {len(right)}")

    volatile_seen: dict[str, list[str]] = {}
    for a, b in zip(left, right):
        if a["seq"] != b["seq"]:
            problems.append(f"seq 错位：{a['seq']} vs {b['seq']}")
            break
        for key in ("case_id", "route_id", "class", "python_handler"):
            if a[key] != b[key]:
                problems.append(f"{a['case_id']}: {key} 不同 {a[key]!r} vs {b[key]!r}")
        for key in ("method", "path", "query", "auth"):
            if a["request"].get(key) != b["request"].get(key):
                problems.append(f"{a['case_id']}: request.{key} 不同")
        if a["response"]["status"] != b["response"]["status"]:
            problems.append(f"{a['case_id']}: status {a['response']['status']} vs "
                            f"{b['response']['status']}")
            continue
        if a["response"]["error"] != b["response"]["error"]:
            problems.append(f"{a['case_id']}: transport error 不同")
        volatile_paths = set(a.get("volatile") or [])
        volatile_headers = {v.rsplit(".", 1)[-1] for v in volatile_paths
                            if v.startswith("response.headers.")}
        for header in sorted(set(a["response"]["headers"]) | set(b["response"]["headers"])):
            va = a["response"]["headers"].get(header)
            vb = b["response"]["headers"].get(header)
            if va == vb:
                continue
            if header in volatile_headers:
                volatile_seen[f"{a['case_id']} response.headers.{header}"] = [str(va), str(vb)]
            else:
                problems.append(f"{a['case_id']}: header {header} 不同 {va!r} vs {vb!r}")
        skel_a = _body_skeleton(a["response"]["body"], volatile_paths)
        skel_b = _body_skeleton(b["response"]["body"], volatile_paths)
        if a.get("unordered"):
            skel_a = _unordered_skeleton(a["response"]["body"], volatile_paths)
            skel_b = _unordered_skeleton(b["response"]["body"], volatile_paths)
        if skel_a != skel_b:
            problems.extend(f"{a['case_id']}: 结构不同 → {p}"
                            for p in _diff_paths(skel_a, skel_b, "body"))
            continue
        # 结构一致后再看字节：只要这条记录声明了"响应正文里有易变字段"
        # （volatile 里有 response.body.* 这一条，或标了 unordered），
        # 整个正文的 sha256 就必然不同，不算差异；否则字节不同就是真差异。
        body_allows_bytes = a.get("unordered") or any(
            path.startswith("response.body.") for path in volatile_paths)
        if (a["response"]["body"] or {}).get("sha256") != \
                (b["response"]["body"] or {}).get("sha256"):
            if body_allows_bytes:
                volatile_seen[f"{a['case_id']} response.body.sha256"] = ["...", "..."]
            else:
                problems.append(f"{a['case_id']}: 正文结构一致但字节不同"
                                f"（未声明 volatile）")

    print(f"left:  {base_dir}")
    print(f"right: {other_dir}")
    print(f"records compared: {min(len(left), len(right))}")
    print(f"structural problems: {len(problems)}")
    for problem in problems[:40]:
        print(f"  - {problem}")
    print(f"value-only differences (declared volatile / normalised downstream): "
          f"{len(volatile_seen)}")
    for key in list(volatile_seen)[:60]:
        print(f"  ~ {key}")
    return 0 if not problems else 1


# ─────────────────────────────────────────────────────────────────────────── #
# CLI
# ─────────────────────────────────────────────────────────────────────────── #
def cmd_record(args) -> int:
    out_dir = Path(args.out).resolve()
    result = record_run(out_dir, port=args.port, verbose=not args.quiet)
    manifest = write_corpus(out_dir, result, run_label="record")
    print("")
    print(f"records: {len(result['records'])}")
    print(f"classes: " + ", ".join(f"{k}={manifest['classes'][k]}" for k in CLASS_ORDER))
    print(f"coverage: {manifest['coverage']['route_rows_covered']}/"
          f"{manifest['coverage']['route_rows_total']} route rows = "
          f"{manifest['code_counts']['handler_functions']} handler functions / "
          f"{manifest['code_counts']['decorators']} decorators")
    if manifest["coverage"]["route_rows_missing"]:
        print(f"MISSING: {manifest['coverage']['route_rows_missing']}")
        return 1
    print(f"401 routes: {', '.join(manifest['unauthorized_routes']) or '(none)'}")
    print(f"422 routes: {', '.join(manifest['unprocessable_routes']) or '(none)'}")
    print(f"wrote {out_dir}")
    return 0


def cmd_verify(args) -> int:
    return verify_corpus(Path(args.corpus).resolve())


def cmd_check(args) -> int:
    out_dir = Path(args.out).resolve()
    tmp = Path(tempfile.mkdtemp(prefix="a6-corpus-repeat-"))
    result = record_run(tmp, port=args.port, verbose=False)
    write_corpus(tmp, result, run_label="check")
    rc = compare_runs(out_dir, tmp)
    if args.keep:
        print(f"second run kept at {tmp}")
    else:
        shutil.rmtree(tmp, ignore_errors=True)
    return rc


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="A6 HTTP 请求语料录制器")
    sub = parser.add_subparsers(dest="command", required=True)

    record = sub.add_parser("record", help="录制语料")
    record.add_argument("--out", default=str(DEFAULT_CORPUS_DIR))
    record.add_argument("--port", type=int, default=DEFAULT_PORT)
    record.add_argument("--quiet", action="store_true")
    record.set_defaults(func=cmd_record)

    verify = sub.add_parser("verify", help="覆盖率与类别统计")
    verify.add_argument("--corpus", default=str(DEFAULT_CORPUS_DIR))
    verify.set_defaults(func=cmd_verify)

    check = sub.add_parser("check", help="再录一遍并按结构比对（可重复性）")
    check.add_argument("--out", default=str(DEFAULT_CORPUS_DIR))
    check.add_argument("--port", type=int, default=DEFAULT_PORT)
    check.add_argument("--keep", action="store_true")
    check.set_defaults(func=cmd_check)

    args = parser.parse_args(argv)
    try:
        return args.func(args)
    except KeyboardInterrupt:
        return 130
    except SystemExit:
        raise
    except Exception:  # noqa: BLE001
        traceback.print_exc()
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
