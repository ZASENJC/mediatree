#!/usr/bin/env python3.11
"""A7 · 上游录制：TMDB / Bangumi / Javdatabase 真实响应 → 严格脱敏 → fixtures/upstream/

设计约束（见 docs/rust-refactor/07-workstreams.md 的 A7、06-collaboration.md 红线 13）：

1. **只录真实响应**。任何一步失败都记下来，绝不合成/伪造响应体。
2. **fail-closed 脱敏**：落盘前扫描待写内容；命中令牌原文、`Bearer <32+>`、
   JWT 三段结构、`api_key=<32+>` 时**立即抛错并中止**，不写任何文件。
3. **令牌只从环境变量注入**（`MTREC_TMDB_TOKEN`），本脚本**不会**去读
   `data/config.json` 之类的运行期配置——凭据注入必须是显式的。
4. 令牌之外不落盘的东西：Authorization / Cookie / Set-Cookie 等全部请求头，
   以及所有"个人化"查询参数（见 `_PERSONAL_PARAMS`）。
5. 每个录制文件旁边有一个 `.meta.json` 侧车，标注请求 URL、状态码、录制时间、
   基线 commit；另有一份聚合回放表 `tape.jsonl` 供回放层 O(1) 查找。

用法：

    # 只录不需要令牌的来源（Bangumi / Javdatabase / 图片 CDN）
    python3.11 tools/golden/capture_upstream.py --source bangumi,javdatabase,images

    # 写入/刷新 TMDB 待补录计划（不联网、不需要令牌）
    python3.11 tools/golden/capture_upstream.py --plan tmdb

    # 令牌就绪后补录 TMDB（令牌只走环境变量，绝不落盘、绝不回显）
    MTREC_TMDB_TOKEN=... python3.11 tools/golden/capture_upstream.py --source tmdb

    # 脱敏负向用例（故意把令牌塞进假响应体，必须被拒绝）
    MTREC_TMDB_TOKEN=... python3.11 tools/golden/capture_upstream.py --self-test-redaction

    # 全量审计（不打印令牌，只打印命中数）
    MTREC_TMDB_TOKEN=... python3.11 tools/golden/capture_upstream.py --audit
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import sys
import time
import urllib.parse
from dataclasses import dataclass, field
from datetime import datetime, timezone
from pathlib import Path

import httpx

BASELINE_COMMIT = "7975fff6be395f3505728a189ac67b1c86ff1b74"
REPO_ROOT = Path(__file__).resolve().parents[2]
DEFAULT_OUT = REPO_ROOT / "fixtures" / "upstream"
TAPE_NAME = "tape.jsonl"
SCHEMA = "mediatree.upstream.tape/1"

# ── 上游基址（与冻结的 Python 保持一致，证据：backend/app/{tmdb,bangumi,javdb}.py）──
TMDB_BASE = "https://api.themoviedb.org/3"
TMDB_IMAGE_BASE = "https://image.tmdb.org/t/p"
BANGUMI_BASE = "https://api.bgm.tv"
BGM_IMAGE_HOST = "lain.bgm.tv"
JAVDB_BASE = "https://www.javdatabase.com"

BANGUMI_UA = "MediaTree/1.5 (https://github.com/mediatree)"  # bangumi.py:20
JAVDB_UA = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36"  # javdb.py:45

# 允许落盘的响应头白名单（其余一律丢弃，含 set-cookie / authorization）
_KEEP_RESPONSE_HEADERS = {
    "content-type",
    "content-length",
    "content-language",
    "cache-control",
    "etag",
    "last-modified",
    "x-ratelimit-limit",
    "x-ratelimit-remaining",
}

# 永远不落盘的"个人化"查询参数（键名归一化后比较）
_PERSONAL_PARAMS = {
    "api_key",
    "apikey",
    "access_token",
    "token",
    "session_id",
    "guest_session_id",
    "user_id",
    "email",
}

# ── 脱敏规则 ────────────────────────────────────────────────────────────────
# 刻意只覆盖"凭据形态"，避免对真实响应体产生误报（否则 fail-closed 会天天中止）。
# 令牌原文用精确匹配，另加三类凭据形态兜底。
_BEARER_RE = re.compile(rb"Bearer\s+([A-Za-z0-9._~+/=\-]{32,})", re.IGNORECASE)
_JWT_RE = re.compile(rb"eyJ[A-Za-z0-9_\-]{8,}\.[A-Za-z0-9_\-]{8,}\.[A-Za-z0-9_\-]{8,}")
_QUERY_KEY_RE = re.compile(rb"(?:api_key|apikey|access_token)=([A-Za-z0-9._~+/=\-]{24,})", re.IGNORECASE)


class RedactionError(RuntimeError):
    """落盘内容命中凭据形态 —— 录制必须中止。"""


class CaptureError(RuntimeError):
    """上游返回了非预期状态，或重试耗尽。"""


class TokenMissingError(RuntimeError):
    """需要令牌的来源在缺少 MTREC_TMDB_TOKEN 时被请求。"""


def _fingerprint(secret: str) -> str:
    """只允许对外暴露的令牌指纹：长度 + sha256 前 8 位。"""
    if not secret:
        return "none"
    return f"len={len(secret)} sha256:{hashlib.sha256(secret.encode()).hexdigest()[:8]}"


class Redactor:
    """fail-closed 脱敏层。

    唯一的公开入口是 `check()`；它要么通过，要么抛 RedactionError。
    没有"尽力而为"的分支。
    """

    def __init__(self, secrets: list[str] | None = None):
        # 只保留长度足够的串，避免把空值/短串当成"令牌"反而误报
        self._secrets = [s for s in (secrets or []) if s and len(s) >= 16]
        self.stats = {"exact": 0, "bearer": 0, "jwt": 0, "query_key": 0}

    @property
    def secret_fingerprints(self) -> list[str]:
        return [_fingerprint(s) for s in self._secrets]

    def check(self, payload: bytes, where: str) -> None:
        """payload 有任何凭据形态即抛错。`where` 用于报错定位（不含敏感内容）。"""
        for idx, secret in enumerate(self._secrets):
            raw = secret.encode()
            if raw in payload:
                self.stats["exact"] += 1
                raise RedactionError(
                    f"脱敏失败：{where} 中出现令牌原文（指纹 {_fingerprint(secret)}）。"
                    "已中止录制，未写入任何文件。"
                )
            # URL 编码形态（例如出现在 query string 里）
            quoted = urllib.parse.quote(secret, safe="").encode()
            if quoted != raw and quoted in payload:
                self.stats["exact"] += 1
                raise RedactionError(
                    f"脱敏失败：{where} 中出现 URL 编码后的令牌（指纹 {_fingerprint(secret)}）。"
                    "已中止录制，未写入任何文件。"
                )

        m = _BEARER_RE.search(payload)
        if m:
            cred = m.group(1)
            # 已登记的令牌在上一段就被拦下了；这里是"任何 32+ 的高熵 Bearer 串"
            if _looks_high_entropy(cred):
                self.stats["bearer"] += 1
                raise RedactionError(
                    f"脱敏失败：{where} 中出现未登记的 Bearer 凭据（长度 {len(cred)}，"
                    f"sha256:{hashlib.sha256(cred).hexdigest()[:8]}）。已中止录制，未写入任何文件。"
                )

        m = _JWT_RE.search(payload)
        if m and _looks_high_entropy(m.group(0)):
            self.stats["jwt"] += 1
            raise RedactionError(
                f"脱敏失败：{where} 中出现 JWT 形态的令牌"
                f"（sha256:{hashlib.sha256(m.group(0)).hexdigest()[:8]}）。已中止录制，未写入任何文件。"
            )

        m = _QUERY_KEY_RE.search(payload)
        if m and _looks_high_entropy(m.group(1)):
            self.stats["query_key"] += 1
            raise RedactionError(
                f"脱敏失败：{where} 中出现 api_key/api_token 查询参数"
                f"（sha256:{hashlib.sha256(m.group(1)).hexdigest()[:8]}）。已中止录制，未写入任何文件。"
            )

    def redact_url(self, url: str) -> str:
        """把 URL 里的个人化参数值换成 REDACTED（键保留，便于回放定位）。"""
        parts = urllib.parse.urlsplit(url)
        if not parts.query:
            return url
        pairs = urllib.parse.parse_qsl(parts.query, keep_blank_values=True)
        out = []
        for k, v in pairs:
            if k.lower() in _PERSONAL_PARAMS and v:
                out.append((k, "REDACTED"))
            else:
                out.append((k, v))
        query = urllib.parse.urlencode(sorted(out))
        return urllib.parse.urlunsplit((parts.scheme, parts.netloc, parts.path, query, ""))

    def redact_headers(self, headers) -> dict[str, str]:
        """只保留白名单响应头；请求头一律不落盘。"""
        kept: dict[str, str] = {}
        for k, v in headers.items():
            lk = k.lower()
            if lk not in _KEEP_RESPONSE_HEADERS:
                continue
            # 万一上游把令牌塞进白名单头里（罕见但存在），这里再拦一层
            candidate = f"{k}: {v}".encode()
            try:
                self.check(candidate, f"response header {k}")
            except RedactionError:
                continue
            kept[lk] = v
        return kept


def _looks_high_entropy(data: bytes) -> bool:
    """粗略高熵判断：去重字符数足够多，且不是全 0/all-hex-of-short 之类。"""
    if len(data) < 24:
        return False
    distinct = len(set(data))
    return distinct >= 12


# ── URL 规范化（回放键）──────────────────────────────────────────────────────
# 规范化实现只有一份，放在 upstream_replay.py；录制端直接复用，
# 从机制上排除"录制端和回放端各写一份、编码规则漂移"的可能。
sys.path.insert(0, str(Path(__file__).resolve().parent))
from upstream_replay import canonical_url as _canonical_url_impl  # noqa: E402


def canonical_url(url: str, params: dict | None = None, redactor: Redactor | None = None) -> str:
    return _canonical_url_impl(url, params)


def replay_key(method: str, url: str, params: dict | None = None) -> str:
    return f"{method.upper()} {canonical_url(url, params)}"

# ── 录制任务定义 ─────────────────────────────────────────────────────────────
@dataclass(frozen=True)
class Job:
    source: str          # tmdb | bangumi | javdatabase | images
    capability: str      # 与 02-architecture.md metadata 模块的能力清单对齐
    method: str
    url: str
    params: dict = field(default_factory=dict)
    ua: str = ""
    accept: str = "application/json"
    ext: str = "json"
    expect_status: tuple[int, ...] = (200,)
    note: str = ""
    # 这个录制是给哪张下游卡的需求录的（例如 "B4/season-merge"）。
    # 空字符串 = 首轮按能力清单录制，没有具体下游卡诉求。
    for_card: str = ""
    # 录制轮次：1 = 首轮（48 条能力清单录制），2 = 补录轮（下游卡撞出来的缺口）
    round: int = 1

    @property
    def slug(self) -> str:
        """稳定、可读、无敏感信息、无文件系统保留字符的文件名。

        保留 Unicode 字母数字（中日文查询词直接可读），其余替换为 `-`，
        再追加 8 位 sha256 前缀保证"不同 URL 绝不撞名"。
        """
        parts = urllib.parse.urlsplit(canonical_url(self.url, self.params))
        path = parts.path.strip("/").replace("/", "_") or "root"
        if parts.query:
            q = urllib.parse.parse_qsl(parts.query, keep_blank_values=True)
            path += "__" + "_".join(f"{k}-{v}" for k, v in q)
        raw = f"{parts.netloc}_{path}"
        # \w 在 unicode 模式下含中日文字符，因此中文查询串保持可读
        safe = re.sub(r"[^\w.\-]+", "-", raw, flags=re.UNICODE).strip("-")
        digest = hashlib.sha256(raw.encode()).hexdigest()[:8]
        if len(safe) > 120:
            safe = safe[:120].rstrip("-")
        return f"{safe}.{digest}"


def tmdb_jobs() -> list[Job]:
    """TMDB 全量录制清单 —— 覆盖 metadata 模块用到的每一项上游能力。

    与 02-architecture.md 中 metadata 的透传路由一一对应：
      /api/tmdb-images, /api/tmdb-videos, /api/person, /api/person/credits,
      /api/person-images, /api/tmdb-reviews, /api/tmdb-keywords,
      /api/release-dates, /api/season-images, /api/episode-images, /api/search-backdrops
    """
    detail_append = "credits,external_ids,keywords,release_dates,content_ratings"
    jobs = [
        # 1) 搜索
        Job("tmdb", "search", "GET", f"{TMDB_BASE}/search/movie", {"query": "Dune", "language": "zh-CN"}, note="tmdb.search_tmdb(movie)"),
        Job("tmdb", "search", "GET", f"{TMDB_BASE}/search/tv", {"query": "Dune", "language": "zh-CN"}, note="tmdb.search_tmdb(tv)"),
        Job("tmdb", "search", "GET", f"{TMDB_BASE}/search/collection", {"query": "The Matrix", "language": "zh-CN"}, note="tmdb.search_tmdb_collections"),
        Job("tmdb", "search", "GET", f"{TMDB_BASE}/search/movie", {"query": "千与千寻", "language": "zh-CN"}, note="非拉丁查询词（中文标题搜索）"),
        # 2) 详情（含 append_to_response）
        Job("tmdb", "detail", "GET", f"{TMDB_BASE}/movie/603", {"language": "zh-CN", "append_to_response": detail_append}, note="tmdb.fetch_tmdb_detail(movie)"),
        Job("tmdb", "detail", "GET", f"{TMDB_BASE}/tv/1399", {"language": "zh-CN", "append_to_response": detail_append}, note="tmdb.fetch_tmdb_detail(tv)"),
        Job("tmdb", "detail", "GET", f"{TMDB_BASE}/collection/2344", {"language": "zh-CN"}, note="tmdb.fetch_tmdb_collection_detail"),
        Job("tmdb", "detail", "GET", f"{TMDB_BASE}/find/tt0133093", {"external_source": "imdb_id", "language": "zh-CN"}, note="tmdb.fetch_tmdb_by_imdb_id（auto 刮削器入口）"),
        Job("tmdb", "detail", "GET", f"{TMDB_BASE}/movie/999999999", {"language": "zh-CN"}, expect_status=(404,), note="错误路径：不存在的 movie id"),
        # 3) 季集
        Job("tmdb", "season_episode", "GET", f"{TMDB_BASE}/tv/1399/season/1", {"language": "zh-CN"}, note="tmdb.fetch_tv_season"),
        Job("tmdb", "season_episode", "GET", f"{TMDB_BASE}/tv/1399/season/1/episode/1", {"language": "zh-CN", "append_to_response": "credits"}, note="tmdb.fetch_tv_episode"),
        # 4) 图片
        Job("tmdb", "images", "GET", f"{TMDB_BASE}/movie/603/images", {"include_image_language": "zh,en,null"}, note="tmdb.fetch_tmdb_images(movie)"),
        Job("tmdb", "images", "GET", f"{TMDB_BASE}/tv/1399/images", {"include_image_language": "zh,en,null"}, note="tmdb.fetch_tmdb_images(tv)"),
        # 5) 视频。注意：TMDB 对 zh-CN 常常返回空 results（真实行为，会被
        #    tmdb.fetch_tmdb_videos 的 `if v.get("key")` 过滤成空列表），
        #    所以同时录一份 en-US，覆盖"非空视频列表"分支。
        Job("tmdb", "videos", "GET", f"{TMDB_BASE}/movie/603/videos", {"language": "zh-CN"}, note="tmdb.fetch_tmdb_videos（zh-CN，TMDB 实际返回空 results 的分支）"),
        Job("tmdb", "videos", "GET", f"{TMDB_BASE}/tv/1399/videos", {"language": "zh-CN"}, note="tmdb.fetch_tmdb_videos(tv)（zh-CN，同样为空）"),
        Job("tmdb", "videos", "GET", f"{TMDB_BASE}/movie/603/videos", {"language": "en-US"}, note="tmdb.fetch_tmdb_videos（en-US，非空列表分支）"),
        Job("tmdb", "videos", "GET", f"{TMDB_BASE}/tv/1399/videos", {"language": "en-US"}, note="tmdb.fetch_tmdb_videos(tv)（en-US，非空列表分支）"),
        # 6) 人物
        Job("tmdb", "person", "GET", f"{TMDB_BASE}/person/6384", {"language": "zh-CN", "append_to_response": "external_ids"}, note="tmdb.fetch_person_detail"),
        # 7) 人物作品
        Job("tmdb", "person_credits", "GET", f"{TMDB_BASE}/person/6384/combined_credits", {"language": "zh-CN"}, note="tmdb.fetch_person_credits"),
        # 8) 人物图片
        Job("tmdb", "person_images", "GET", f"{TMDB_BASE}/person/6384/images", {}, note="tmdb.fetch_person_images"),
        # 9) 评论
        Job("tmdb", "reviews", "GET", f"{TMDB_BASE}/movie/603/reviews", {"language": "en-US", "page": 1}, note="tmdb.fetch_tmdb_reviews"),
        Job("tmdb", "reviews", "GET", f"{TMDB_BASE}/tv/1399/reviews", {"language": "en-US", "page": 1}, note="tmdb.fetch_tmdb_reviews(tv)"),
        # 10) 关键词
        Job("tmdb", "keywords", "GET", f"{TMDB_BASE}/movie/603/keywords", {}, note="tmdb.fetch_tmdb_keywords"),
        Job("tmdb", "keywords", "GET", f"{TMDB_BASE}/tv/1399/keywords", {}, note="tmdb.fetch_tmdb_keywords(tv)"),
        # 11) 上映日期
        Job("tmdb", "release_dates", "GET", f"{TMDB_BASE}/movie/603/release_dates", {}, note="tmdb.fetch_release_dates"),
        # 12) 季图片
        Job("tmdb", "season_images", "GET", f"{TMDB_BASE}/tv/1399/season/1/images", {"include_image_language": "zh,null"}, note="tmdb.fetch_season_images"),
        # 13) 剧集图片
        Job("tmdb", "episode_images", "GET", f"{TMDB_BASE}/tv/1399/season/1/episode/1/images", {"include_image_language": "zh,null"}, note="tmdb.fetch_episode_images"),
        # 14) search-backdrops（复用 detail，但单独录一次以固定返回的 backdrop 字段）
        Job("tmdb", "search_backdrops", "GET", f"{TMDB_BASE}/movie/603", {"language": "zh-CN", "append_to_response": detail_append}, note="scanner.fetch_search_backdrops -> _fetch_detail_legacy(tmdb)"),
        Job("tmdb", "search_backdrops", "GET", f"{TMDB_BASE}/tv/1399", {"language": "zh-CN", "append_to_response": detail_append}, note="scanner.fetch_search_backdrops -> _fetch_detail_legacy(tmdb, tv)"),
        # 图片 CDN（封面/剧照/人物头像下载走 config.fetch_safe_image）。
        # 路径取自真实 detail 响应里的 poster_path / backdrop_path / profile_path，
        # 不是手写的假路径——手写路径会 404，那不是"录制"，是伪造样本。
        Job("tmdb", "image_cdn", "GET", f"{TMDB_IMAGE_BASE}/w500/eMurN09rDC2qeEv3npkUbcJfIXN.jpg", {}, accept="image/*", ext="bin", note="image.tmdb.org w500 海报（movie/603 poster_path，封面缓存输入）"),
        Job("tmdb", "image_cdn", "GET", f"{TMDB_IMAGE_BASE}/w1280/tlm8UkiQsitc8rSuIAscQDCnP8d.jpg", {}, accept="image/*", ext="bin", note="image.tmdb.org w1280 背景图（movie/603 backdrop_path，fanart 输入）"),
        Job("tmdb", "image_cdn", "GET", f"{TMDB_IMAGE_BASE}/w185/8RZLOyYGsoRe9p44q3xin9QkMHv.jpg", {}, accept="image/*", ext="bin", note="image.tmdb.org w185 人物头像（person/6384 profile_path）"),
    ]
    return jobs


def bangumi_jobs() -> list[Job]:
    jobs = [
        Job("bangumi", "search", "GET", f"{BANGUMI_BASE}/search/subject/攻壳机动队", {"responseGroup": "large"}, ua=BANGUMI_UA, note="bangumi.search_bangumi(query, type=None)"),
        Job("bangumi", "search", "GET", f"{BANGUMI_BASE}/search/subject/攻壳机动队", {"responseGroup": "large", "type": 2}, ua=BANGUMI_UA, note="bangumi.search_bangumi(query, bangumi_type=2)"),
        Job("bangumi", "search", "GET", f"{BANGUMI_BASE}/search/subject/白箱", {"responseGroup": "large"}, ua=BANGUMI_UA, note="bangumi.search_bangumi 动画样本"),
        Job("bangumi", "search", "GET", f"{BANGUMI_BASE}/search/subject/zzzz-no-such-anime-zzzz", {"responseGroup": "large"}, ua=BANGUMI_UA, note="空结果样本（无命中分支）"),
        Job("bangumi", "detail", "GET", f"{BANGUMI_BASE}/v0/subjects/253", {}, ua=BANGUMI_UA, note="bangumi.fetch_bangumi_detail（星际牛仔）"),
        Job("bangumi", "detail", "GET", f"{BANGUMI_BASE}/v0/subjects/8", {}, ua=BANGUMI_UA, note="bangumi.fetch_bangumi_detail（Code Geass R2）"),
        Job("bangumi", "detail", "GET", f"{BANGUMI_BASE}/v0/subjects/999999999", {}, ua=BANGUMI_UA, expect_status=(404,), note="错误路径：不存在的 subject id"),
        Job("bangumi", "search_backdrops", "GET", f"{BANGUMI_BASE}/v0/subjects/253", {}, ua=BANGUMI_UA, note="scanner.fetch_search_backdrops -> _fetch_detail_legacy(bangumi)"),
        # 图片 CDN：海报实际落在 lain.bgm.tv（config.py:196-204 白名单）。
        # 路径取自真实录制的 detail 响应（images.large），不是手写的占位值。
        Job(
            "bangumi", "image_cdn", "GET",
            "https://lain.bgm.tv/pic/cover/l/c2/4c/253_jJJj9.jpg",
            {}, accept="image/*", ext="bin",
            note="lain.bgm.tv 大海报（bangumi detail images.large，封面缓存输入）",
        ),
    ]
    return jobs


def javdatabase_jobs() -> list[Job]:
    jobs = [
        Job("javdatabase", "search", "GET", f"{JAVDB_BASE}/", {"post_type": "movies,uncensored", "s": "SSIS-001"}, ua=JAVDB_UA, accept="text/html,application/xhtml+xml", ext="html", note="javdb.search_javdb 搜索页（有命中）"),
        Job("javdatabase", "search", "GET", f"{JAVDB_BASE}/", {"post_type": "movies,uncensored", "s": "ZZZZ-999"}, ua=JAVDB_UA, accept="text/html,application/xhtml+xml", ext="html", note="搜索页（无命中，触发 fuzzy fallback）"),
        Job("javdatabase", "detail", "GET", f"{JAVDB_BASE}/movies/ssis-001/", {}, ua=JAVDB_UA, accept="text/html,application/xhtml+xml", ext="html", note="javdb._parse_movie_page 详情页（命中）"),
        Job("javdatabase", "detail", "GET", f"{JAVDB_BASE}/movies/zzzz-999/", {}, ua=JAVDB_UA, accept="text/html,application/xhtml+xml", ext="html", expect_status=(404,), note="错误路径：不存在的番号直连 URL"),
        # fuzzy fallback 链路（javdb.py:278-297）：_jav_code_variants('ZZZZ-999')
        # = ['ZZZZ999', 'ZZZZ']，两步都是"直连 URL → 搜索页"。这两步必须录，
        # 否则无命中分支在离线回放里根本跑不完（本轮实测就撞在这个未命中上）。
        Job("javdatabase", "search", "GET", f"{JAVDB_BASE}/", {"post_type": "movies,uncensored", "s": "ZZZZ999"}, ua=JAVDB_UA, accept="text/html,application/xhtml+xml", ext="html", note="fuzzy 变体 1：去掉连字符后的搜索页"),
        Job("javdatabase", "search", "GET", f"{JAVDB_BASE}/", {"post_type": "movies,uncensored", "s": "ZZZZ"}, ua=JAVDB_UA, accept="text/html,application/xhtml+xml", ext="html", note="fuzzy 变体 2：仅字母前缀的系列搜索页"),
        Job("javdatabase", "detail", "GET", f"{JAVDB_BASE}/movies/zzzz999/", {}, ua=JAVDB_UA, accept="text/html,application/xhtml+xml", ext="html", expect_status=(404,), note="fuzzy 变体 1 直连 URL（真实 404，走搜索页分支）"),
        Job("javdatabase", "detail", "GET", f"{JAVDB_BASE}/movies/zzzz/", {}, ua=JAVDB_UA, accept="text/html,application/xhtml+xml", ext="html", expect_status=(404,), note="fuzzy 变体 2 直连 URL（真实 404）"),
    ]
    return jobs


def tmdb_unauthorized_jobs() -> list[Job]:
    """TMDB 无凭据 401 的真实响应（错误路径样本）。

    这是**真实录制的上游响应**，不是伪造：故意不带 Authorization 头发请求，
    TMDB 返回 401 + 错误信封。它给 B8 的鉴权矩阵和 tmdb.py 的
    `HTTPStatusError` 分支提供真实输入。
    """
    return [
        Job("tmdb_unauthorized", "auth_error", "GET", f"{TMDB_BASE}/configuration", {}, ua="", expect_status=(401,), note="无 Authorization 头 -> 401（TMDB 真实错误信封）"),
        Job("tmdb_unauthorized", "auth_error", "GET", f"{TMDB_BASE}/movie/603", {"language": "zh-CN"}, ua="", expect_status=(401,), note="无 Authorization 头 -> 401（详情接口）"),
    ]


def image_jobs() -> list[Job]:
    """非 TMDB 的图片 CDN。Bangumi 的海报实际落在 lain.bgm.tv（config.py:200 白名单）。

    路径取自真实录制的 bangumi detail 响应（responses/bangumi/detail__*253*.json 的
    images.large），不是手写的占位值。
    """
    return [
        Job(
            "bangumi", "image_cdn", "GET",
            "https://lain.bgm.tv/pic/cover/l/c2/4c/253_jJJj9.jpg",
            {}, accept="image/*", ext="bin",
            note="lain.bgm.tv 大海报（bangumi detail images.large，封面缓存输入）",
        ),
    ]


# ── 补录轮（round 2）：下游卡撞出来的缺口 ───────────────────────────────────
#
# 为什么有这一轮：首轮 A7 是按 02-architecture.md 的能力清单、自己挑 URL 录的。
# B4 拿 A4 夹具回放时撞了两类错位：
#   1) 直接 API 23/28 = 82%：季集只录了 season/1 + episode/1，append 的 404 只录了裸 URL；
#   2) A4 夹具派生搜索 0/36 = 0%：夹具目录名清洗后是 "The Matrix 1999"（带年份），
#      而首轮只录了 "Dune" / "千与千寻" / "The Matrix"(collection)。
# 因此 round 2 的每一条都不再"挑 URL"，而是先从冻结代码里**取证** URL 形状，
# 再逐条真实请求。query 一律来自 clean_search_title + build_search_queries 的实测输出。

# A4 夹具派生搜索的对照集合。前 3 个是控制变量（用来区分"带年份导致 miss"的假设），
# 其余是夹具目录清洗后的真实 query（两套口径的并集，见 docs/rust-refactor/lanes/A/A7.md）。
_R2_SEARCH_QUERIES = [
    # ── 对照组：首轮已录的 query，验证回放键与参数顺序没有漂移 ──
    "Dune",
    # ── 对照组：不带年份的片名（用来验证"带年份"才是 miss 原因的假设） ──
    "The Matrix",
    "millennium",
    # ── A4 夹具 coverage['encode:h264+aac'] 派生的真实 query（B4 口径，15 个去重后） ──
    "The Matrix 1999",
    "Sousou no Frieren",
    "Sword Art Online",
    "葬送的芙莉莲",
    "ABP123",
    "SNIS",
    "Movie",
    "Long Names",
    "hidden",
    "MACOSX",
    "Season",
    "Specials",
    "单视频目录",
    "同目录双集",
    "损坏NFO",
    "正常子目录",
    "第一季",
    "跳过目录",
    # ── 全目录树口径额外派生的 query（含空串：scanner 对 "TV [tmdbid=tv:1399]" 派生出空 query） ──
    "Subs",
    "空目录",
    "沙丘 Dune 2021",
    "sword art online p",
    "SNIS-001",
    "",
    # ── fallback 位置（不只是 queries[0]）：B4 的命中率只查了第一个 query，
    #    但真实代码在首个 query 无命中时会把剩下的 query 逐个发出去。
    #    "The Matrix 1999" 上游真实返回 0 结果，于是必然走到 "the matrix" / "the matrix p"。
    "the matrix",
    "the matrix p",
    "沙丘 dune",
]


def r2_search_jobs() -> list[Job]:
    """③ A4 夹具目录清洗后的真实搜索 query —— movie 与 tv 两个端点各录一次。

    每个 query 都录 movie + tv 两份，因为 B4 的 a4_query_hitrate 正是按
    `for media_type in ("movie", "tv")` 逐轮推导后逐轮查表。
    """
    jobs = []
    for query in _R2_SEARCH_QUERIES:
        for media_type in ("movie", "tv"):
            note = f"tmdb.search_tmdb({media_type}) query={query!r}"
            if query == "Dune":
                note += "（对照组：首轮已录）"
            elif query in ("The Matrix", "millennium"):
                note += "（对照：无年份片名）"
            elif query == "":
                note += "（夹具 'TV [tmdbid=tv:1399]' 清洗后为空串；空查询的上游真实形状）"
            jobs.append(
                Job(
                    "tmdb",
                    "search_fixture_variant",
                    "GET",
                    f"{TMDB_BASE}/search/{media_type}",
                    {"query": query, "language": "zh-CN"},
                    note=note,
                    for_card=f"B4/a4-derived-search ({media_type})",
                    round=2,
                )
            )
    return jobs


def r2_season_episode_jobs() -> list[Job]:
    """① 季集 / 剧集 —— 被 `_try_season_merge_auto` 与 `match_episodes_in_folder` 直接消费。

    URL 形状取证自 backend/app/tmdb.py:452（季）与 :496-497（集，带 append_to_response=credits）。
    season/0 也录：B4 的 miss 清单里 `/tv/1399/season/0` 是"特别篇"目标季，
    自动季集合并会在父目录被推断为 S00 时请求它。
    """
    seasons = [0, 2, 3, 4, 5, 6, 7, 8]  # season/1 首轮已录
    jobs = [
        Job(
            "tmdb",
            "season_episode",
            "GET",
            f"{TMDB_BASE}/tv/1399/season/{n}",
            {"language": "zh-CN"},
            note=f"tmdb.fetch_tv_season(1399, {n})" + ("（特别篇，B4 miss 清单第 1 项）" if n == 0 else "（季集合并的目标季）"),
            for_card="B4/season-merge" + ("+specials" if n == 0 else ""),
            round=2,
        )
        for n in seasons
    ]
    # 单集：首轮只录了 season/1/episode/1，episode/2..10 是 B4 明确点名的缺口。
    # season/2 的 episode/1..3 是**补录过程中新暴露出来的**：season/2 一录到，
    # 季集合并（_try_season_merge_auto）就真的能跑完，于是它继续去取目标季的集
    # credits 与剧照 —— 这正好证明"补录让下游真正跑进了深水区"。
    jobs += [
        Job(
            "tmdb",
            "season_episode",
            "GET",
            f"{TMDB_BASE}/tv/1399/season/{season}/episode/{n}",
            {"language": "zh-CN", "append_to_response": "credits"},
            note=f"tmdb.fetch_tv_episode(1399, {season}, {n}) —— match_episodes_in_folder 的 credits 覆盖",
            for_card="B4/episode-credits",
            round=2,
        )
        for season, episodes in ((1, range(2, 11)), (2, range(1, 4)))
        for n in episodes
    ]
    return jobs


def r2_w300_jobs() -> list[Job]:
    """② `image.tmdb.org` 的 w300 —— 剧照落盘（episode_still_local）的唯一输入尺寸。

    路径**全部**取自已录制的真实响应里的 `episodes[].still_path`，
    绝不手写：tmdb.py:457/500 拼的就是 `{IMAGE_BASE}/w300{still_path}`。

    范围刻意限定在 season 1 与 season 2：季集合并（`_try_season_merge_auto`）
    只在**父目录的直接子季节目录**之间做 offset 累加，A4 夹具里同一部剧最多
    只有 S1/S2 两级（`Season 1` + `Specials`），所以只有这两季的剧照会被真正下载。
    season 3..8 的季汇总虽然也带 still_path，但它们没有任何集级录制，
    给它们拼 w300 属于凭空扩大面，不补。
    """
    # 取证：从本仓库已落盘的真实响应里读出 still_path，而不是在脚本里写死字符串。
    # 只扫 season 1 / 2 的季响应；season 2 是补录过程中新暴露的（见 r2_season_episode_jobs）。
    stills: list[tuple[str, str]] = []  # (season 文件名, still_path)
    for season_no in (1, 2):
        pattern = f"season_episode*season_{season_no}__language*.json"
        for season_file in sorted((DEFAULT_OUT / "responses" / "tmdb").glob(pattern)):
            if season_file.name.endswith(".meta.json"):
                continue
            payload = json.loads(season_file.read_text(encoding="utf-8"))
            for ep in payload.get("episodes", []):
                path = ep.get("still_path")
                if path:
                    stills.append((season_file.name, path))
    seen: set[str] = set()
    jobs = []
    for name, path in stills:
        if path in seen:
            continue
        seen.add(path)
        jobs.append(
            Job(
                "tmdb",
                "image_cdn",
                "GET",
                f"{TMDB_IMAGE_BASE}/w300{path}",
                {},
                accept="image/*",
                ext="bin",
                note=f"image.tmdb.org w300 剧照（still_path={path}）",
                for_card="B4/episode-still",
                round=2,
            )
        )
    # 首轮漏掉的那张 w500 也在 B4 的 miss 清单里（tv/1399 的 poster_path，
    # 走 `_try_season_merge_auto` 之外的季封面缓存路径）。补录以消除软 miss。
    jobs.append(
        Job(
            "tmdb",
            "image_cdn",
            "GET",
            f"{TMDB_IMAGE_BASE}/w500/38mXOIoDceMzlcbuNClVnVYvSiY.jpg",
            {},
            accept="image/*",
            ext="bin",
            note="image.tmdb.org w500 tv/1399 海报（detail.poster_path；首轮只有 movie/603 的 w500）",
            for_card="B4/season-merge",
            round=2,
        )
    )
    return jobs


def r2_append_404_jobs() -> list[Job]:
    """④ 带 `append_to_response` 的 404 形状。

    首轮录的是裸 `/movie/999999999?language=zh-CN`，而冻结代码
    `fetch_tmdb_detail` 一定会带 append_to_response（tmdb.py 的 detail 组装），
    所以带 append 的 miss URL 反而查不到。这里按真实调用形状补录。
    """
    append = "credits,external_ids,keywords,release_dates,content_ratings"
    return [
        Job(
            "tmdb",
            "detail",
            "GET",
            f"{TMDB_BASE}/movie/999999999",
            {"language": "zh-CN", "append_to_response": append},
            expect_status=(404,),
            note="错误路径：不存在的 movie id + 真实调用形状的 append_to_response",
            for_card="B4/detail-error-path",
            round=2,
        ),
        Job(
            "tmdb",
            "detail",
            "GET",
            f"{TMDB_BASE}/tv/999999999",
            {"language": "zh-CN", "append_to_response": append},
            expect_status=(404,),
            note="错误路径：不存在的 tv id + append_to_response（tv 分支同样需要真实 404 信封）",
            for_card="B4/detail-error-path",
            round=2,
        ),
    ]


def r2_bangumi_jobs() -> list[Job]:
    """⑤ Bangumi 侧 —— 夹具目录派生的 term。

    取证：bangumi_scraper.full_scrape 会对每个 query 先发 `type=None`，
    全部落空后再以 `bangumi_type="6"`（剧集）重发一遍（bangumi_scraper.py:120-124）。
    所以每个 term 都要录 `responseGroup=large` 与 `+type=6` 两种形状，
    否则无命中分支在离线回放里跑到 type=6 就会 miss。
    """
    terms = ["Sousou no Frieren", "葬送的芙莉莲", "Sword Art Online", "ABP123", "SNIS-001", "SNIS"]
    jobs = []
    for term in terms:
        jobs.append(
            Job(
                "bangumi",
                "search_fixture_variant",
                "GET",
                f"{BANGUMI_BASE}/search/subject/{term}",
                {"responseGroup": "large"},
                ua=BANGUMI_UA,
                note=f"bangumi.search_bangumi({term!r}) —— A4 夹具目录派生 term",
                for_card="B5/fixture-derived-search",
                round=2,
            )
        )
        jobs.append(
            Job(
                "bangumi",
                "search_fixture_variant",
                "GET",
                f"{BANGUMI_BASE}/search/subject/{term}",
                {"responseGroup": "large", "type": 6},
                ua=BANGUMI_UA,
                note=f"bangumi.search_bangumi({term!r}, bangumi_type=6) —— 真人剧 fallback",
                for_card="B5/fixture-derived-search-type6",
                round=2,
            )
        )
    return jobs


def r2_javdatabase_jobs() -> list[Job]:
    """⑤ Javdatabase 侧 —— 夹具派生番号 + fuzzy 链路各形态。

    取证自 backend/app/javdb.py：
      - 搜索页 `/?post_type=movies,uncensored&s=<code>`（:246）
      - 直连 `GET /movies/<code 小写>/`（:288）
      - `_jav_code_variants('ABP-123') == ['ABP123', 'ABP']`、`('SNIS-001') == ['SNIS001', 'SNIS']`
    所以 ABP-123 与 SNIS-001 的 3 个形态（原形 / 去连字符 / 纯前缀）各自都要有
    搜索页 + 直连两录；直连的真实状态码由本次实测决定（404 也是有效样本）。
    """
    # 原形 + fuzzy 两个变体；direct 状态码按 javdb.py 的消费方式区分：
    # 直连 200 说明是"详情页命中"，404 说明"该 URL 不存在、回落到搜索页"。
    variants = {
        "ABP-123": ["ABP123", "ABP"],
        "SNIS-001": ["SNIS001", "SNIS"],
    }
    jobs = []
    for code, fuzzies in variants.items():
        forms = [code, *fuzzies]
        for form in forms:
            is_fuzzy = form != code
            jobs.append(
                Job(
                    "javdatabase",
                    "search_fixture_variant",
                    "GET",
                    f"{JAVDB_BASE}/",
                    {"post_type": "movies,uncensored", "s": form},
                    ua=JAVDB_UA,
                    accept="text/html,application/xhtml+xml",
                    ext="html",
                    note=f"javdb.search_javdb 搜索页 s={form!r}"
                         + (f"（fuzzy 变体，来自 {code}）" if is_fuzzy else ""),
                    for_card="B5/jav-fuzzy-chain",
                    round=2,
                )
            )
            # 直连 URL 用实际状态码，不预设：两种都是真实上游行为。
            jobs.append(
                Job(
                    "javdatabase",
                    "detail",
                    "GET",
                    f"{JAVDB_BASE}/movies/{form.lower()}/",
                    {},
                    ua=JAVDB_UA,
                    accept="text/html,application/xhtml+xml",
                    ext="html",
                    expect_status=(200, 404),
                    note=f"javdb 直连 /movies/{form.lower()}/"
                         + (f"（fuzzy 变体，来自 {code}）" if is_fuzzy else "") + "；200=详情命中，404=回落到搜索页",
                    for_card="B5/jav-fuzzy-chain",
                    round=2,
                )
            )
    return jobs


ALL_JOB_GROUPS = {
    "tmdb": tmdb_jobs,
    "tmdb-unauthorized": tmdb_unauthorized_jobs,
    "bangumi": bangumi_jobs,
    "javdatabase": javdatabase_jobs,
    "images": image_jobs,
    # ── 补录轮（round 2）：下游卡撞出来的缺口 ──────────────────────────────
    "r2-season-episode": r2_season_episode_jobs,
    "r2-w300": r2_w300_jobs,
    "r2-search": r2_search_jobs,
    "r2-append-404": r2_append_404_jobs,
    "r2-bangumi": r2_bangumi_jobs,
    "r2-javdatabase": r2_javdatabase_jobs,
}

# 补录轮的分组名（供 --source round2 一次跑完，以及 MANIFEST 的 round 统计）
ROUND2_GROUPS = [
    "r2-season-episode",
    "r2-w300",
    "r2-search",
    "r2-append-404",
    "r2-bangumi",
    "r2-javdatabase",
]

# 录制分组的默认展开：`all` 包含不需要令牌的部分；tmdb 需显式指定（令牌注入）
ALL_EXPANSION = ["bangumi", "javdatabase", "tmdb-unauthorized"]

# TMDB 的两个主机：缺录时区分为 pending_token，而不是"没有这个来源"
_TMDB_HOSTS = {"api.themoviedb.org", "image.tmdb.org"}


# ── 录制执行 ────────────────────────────────────────────────────────────────
_HOST_MIN_INTERVAL = {
    "api.bgm.tv": 1.0,
    "api.themoviedb.org": 1.0,
    "image.tmdb.org": 0.5,
    "lain.bgm.tv": 1.0,
    "www.javdatabase.com": 3.5,  # javdb.py:28 内部策略 >= 3s，录制时再留余量
}
_MAX_ATTEMPTS = 3


class Recorder:
    def __init__(self, out_dir: Path, redactor: Redactor, token: str | None, baseline_commit: str):
        self.out_dir = out_dir
        self.redactor = redactor
        self.token = token
        self.baseline_commit = baseline_commit
        self.records: list[dict] = []
        self._last_host_hit: dict[str, float] = {}
        # 同一 URL 被多个 capability 引用时（例如 search_backdrops 复用 detail），
        # 只打一次上游，避免重复请求把上游打挂；回放表里仍然逐 capability 建条目。
        self._recorded_by_key: dict[str, dict] = {}
        self._client = httpx.Client(timeout=30.0, follow_redirects=True)
        # 首轮已录到 tape 里的键。补录轮里作为"对照组"出现的 URL（例如 Dune）
        # 不要重打上游：已有真实录制就是最可信的证据，重复请求只会白白消耗上游配额，
        # 还会把这条记录从 round 1 改写进 round 2，让轮次归属失真。
        self._existing_records: dict[str, dict] = {}
        tape_path = out_dir / TAPE_NAME
        if tape_path.exists():
            for line in tape_path.read_text(encoding="utf-8").splitlines():
                line = line.strip()
                if not line:
                    continue
                row = json.loads(line)
                if row.get("replay_key"):
                    self._existing_records[row["replay_key"]] = row

    def close(self):
        self._client.close()

    # -- 节流：同一主机两次请求之间至少间隔 _HOST_MIN_INTERVAL
    def _throttle(self, host: str):
        interval = _HOST_MIN_INTERVAL.get(host, 1.0)
        last = self._last_host_hit.get(host)
        if last is not None:
            wait = interval - (time.monotonic() - last)
            if wait > 0:
                time.sleep(wait)
        self._last_host_hit[host] = time.monotonic()

    def _headers_for(self, job: Job) -> dict[str, str]:
        h: dict[str, str] = {"Accept": job.accept}
        if job.ua:
            h["User-Agent"] = job.ua
        elif "tmdb" in job.url or "themoviedb" in job.url:
            h["User-Agent"] = "MediaTree/1.5 (https://github.com/mediatree)"
        if job.source == "tmdb" and job.method == "GET" and "themoviedb.org/3" in job.url:
            # 令牌只存在于内存里的请求头，绝不进入任何落盘结构
            if not self.token:
                raise TokenMissingError("TMDB 请求需要令牌，但 MTREC_TMDB_TOKEN 为空")
            h["Authorization"] = f"Bearer {self.token}"
        return h

    def run_job(self, job: Job) -> dict:
        key = replay_key(job.method, job.url, job.params)
        # 补录轮不覆盖首轮已有的真实录制：对照组（Dune 等）直接用原记录，
        # 这样轮次归属与录制时间都保持真实，也不会白白消耗上游配额。
        if job.round >= 2 and key in self._existing_records:
            keep = dict(self._existing_records[key])
            print(
                f"  [keep] {job.source}/{job.capability}  已在 "
                f"round {keep.get('round', 1)} 录过（{keep['body_path']}），本次不重复请求"
            )
            return keep
        cached = self._recorded_by_key.get(key)
        if cached is not None:
            # 复用一个已录制的真实响应：不重复打上游，但按本 capability 建独立条目
            dup = dict(cached)
            dup["capability"] = job.capability
            dup["note"] = job.note
            dup["round"] = job.round
            dup["for"] = job.for_card
            dup["reuses_recording_of"] = cached["capability"]
            print(f"  [reuse] {job.source}/{job.capability}  ← 复用 {cached['body_path']}")
            return dup
        host = urllib.parse.urlsplit(job.url).netloc
        last_exc: Exception | None = None
        resp: httpx.Response | None = None
        for attempt in range(1, _MAX_ATTEMPTS + 1):
            self._throttle(host)
            try:
                resp = self._client.request(job.method, job.url, params=job.params or None, headers=self._headers_for(job))
            except Exception as exc:  # 连接层失败
                last_exc = exc
                if attempt < _MAX_ATTEMPTS:
                    time.sleep(2.0 * attempt)
                    continue
                raise CaptureError(
                    f"{job.source}/{job.capability} {job.url} 连接失败（尝试 {attempt} 次）：{type(exc).__name__}: {exc}"
                ) from exc
            if resp.status_code in (429, 500, 502, 503, 504) and attempt < _MAX_ATTEMPTS:
                retry_after = resp.headers.get("retry-after")
                delay = float(retry_after) if retry_after and retry_after.isdigit() else 3.0 * attempt
                time.sleep(min(delay, 30.0))
                continue
            break
        assert resp is not None
        if resp.status_code not in job.expect_status:
            raise CaptureError(
                f"{job.source}/{job.capability} {job.url} 返回 {resp.status_code}，"
                f"预期 {job.expect_status}。不伪造响应，已中止。"
            )
        record = self._store(job, resp)
        self._recorded_by_key[key] = record
        return record

    def _store(self, job: Job, resp: httpx.Response) -> dict:
        body = resp.content
        recorded_at = datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
        source_dir = self.out_dir / "responses" / job.source
        source_dir.mkdir(parents=True, exist_ok=True)
        rel = Path("responses") / job.source / f"{job.capability}__{job.slug}"
        body_path = self.out_dir / rel
        # 侧车：完整标注请求 URL / 状态码 / 录制时间 / 基线 commit
        meta = {
            "schema": "mediatree.upstream.recording/1",
            "source": job.source,
            "capability": job.capability,
            "request": {
                "method": job.method,
                # 存规范化 URL（个人化参数已替换为 REDACTED）
                "url": canonical_url(job.url),
                "params": {k: ("REDACTED" if k.lower() in _PERSONAL_PARAMS else v) for k, v in (job.params or {}).items()},
                "replay_key": replay_key(job.method, job.url, job.params),
                "headers_redacted": {"accept": job.accept, **({"user-agent": job.ua} if job.ua else {})},
            },
            "status": resp.status_code,
            "recorded_at": recorded_at,
            "baseline_commit": self.baseline_commit,
            "content_type": resp.headers.get("content-type", ""),
            "response_headers": self.redactor.redact_headers(resp.headers),
            "body_file": body_path.name + "." + job.ext,
            "body_sha256": hashlib.sha256(body).hexdigest(),
            "body_size": len(body),
            "status_class": "error_path_sample" if resp.status_code >= 400 else "real_response",
            "note": job.note,
            "round": job.round,
            "for": job.for_card,
            "redaction": {
                "credential_fingerprint": (self.redactor.secret_fingerprints[0] if self.redactor.secret_fingerprints else "none"),
                "authorization_header_stored": False,
                "cookies_stored": False,
            },
        }
        body_file = source_dir / f"{body_path.name}.{job.ext}"
        meta_file = source_dir / f"{body_path.name}.{job.ext}.meta.json"

        # fail-closed：先在内存里扫描，全部通过才落盘
        self.redactor.check(json.dumps(meta, ensure_ascii=False, indent=2).encode("utf-8"), str(meta_file.name))
        self.redactor.check(body, str(body_file.name))
        self.redactor.check(job.url.encode("utf-8"), "request url")
        if job.params:
            self.redactor.check(json.dumps(job.params, ensure_ascii=False).encode("utf-8"), "request params")

        body_file.write_bytes(body)
        meta_file.write_text(json.dumps(meta, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")

        record = {
            "replay_key": meta["request"]["replay_key"],
            "source": job.source,
            "capability": job.capability,
            "method": job.method,
            "url": meta["request"]["url"],
            "params": meta["request"]["params"],
            "status": resp.status_code,
            "recorded_at": recorded_at,
            "baseline_commit": self.baseline_commit,
            "content_type": meta["content_type"],
            "body_path": str(body_file.relative_to(self.out_dir)).replace(os.sep, "/"),
            "body_sha256": meta["body_sha256"],
            "body_size": len(body),
            "status_class": meta["status_class"],
            "note": job.note,
            "round": job.round,
            "for": job.for_card,
        }
        self.records.append(record)
        print(f"  [{resp.status_code}] {job.source}/{job.capability}  {len(body):>7} bytes  {record['body_path']}")
        return record


# ── 输出：tape.jsonl + MANIFEST.json ────────────────────────────────────────
def write_tape(out_dir: Path, records: list[dict], *, merge_sources: set[str] | None = None):
    """写回放表。`merge_sources` 非空时保留其它来源的既有记录（分次录制不互相覆盖）。"""
    tape_path = out_dir / TAPE_NAME
    existing: list[dict] = []
    if tape_path.exists() and merge_sources is not None:
        for line in tape_path.read_text(encoding="utf-8").splitlines():
            line = line.strip()
            if not line:
                continue
            item = json.loads(line)
            if item.get("source") not in merge_sources:
                existing.append(item)
    merged = {(r["replay_key"]): r for r in existing}
    for r in records:
        merged[r["replay_key"]] = r
    ordered = sorted(merged.values(), key=lambda r: (r["source"], r["capability"], r["replay_key"]))
    lines = [json.dumps(r, ensure_ascii=False, sort_keys=True) for r in ordered]
    tape_path.write_text("\n".join(lines) + ("\n" if lines else ""), encoding="utf-8")
    return ordered


def by_source_names(tape: list[dict]) -> set[str]:
    return {r["source"] for r in tape}


def write_manifest(out_dir: Path, tape: list[dict], *, baseline_commit: str, token_fp: str, pending: dict | None):
    by_source: dict[str, dict] = {}
    for r in tape:
        s = by_source.setdefault(r["source"], {"recordings": 0, "capabilities": set(), "error_path_samples": 0, "bytes": 0})
        s["recordings"] += 1
        s["capabilities"].add(r["capability"])
        if r["status_class"] == "error_path_sample":
            s["error_path_samples"] += 1
        s["bytes"] += r["body_size"]

    sources = {}
    for name, stats in sorted(by_source.items()):
        sources[name] = {
            "status": "captured_real",
            "recordings": stats["recordings"],
            "capabilities": sorted(stats["capabilities"]),
            "error_path_samples": stats["error_path_samples"],
            "total_bytes": stats["bytes"],
        }
    if pending:
        sources.update(pending)

    # 分轮统计：round 1 = 首轮能力清单录制，round 2 = 下游卡撞出缺口的补录轮。
    # 同时按 `for` 字段把每条录制映射回它服务的那张下游卡，方便 B4/B5 自证覆盖。
    rounds: dict[str, dict] = {}
    for r in tape:
        rnd = r.get("round", 1)
        key = f"round{rnd}"
        bucket = rounds.setdefault(key, {"recordings": 0, "bytes": 0, "capabilities": set(), "sources": set()})
        bucket["recordings"] += 1
        bucket["bytes"] += r["body_size"]
        bucket["capabilities"].add(r["capability"])
        bucket["sources"].add(r["source"])
    for key, bucket in rounds.items():
        bucket["capabilities"] = sorted(bucket["capabilities"])
        bucket["sources"] = sorted(bucket["sources"])

    # `for` → 条数：每张下游卡只看这一节就知道自己缺的样本补没补上
    by_card: dict[str, dict] = {}
    for r in tape:
        card = r.get("for") or ""
        if not card:
            continue
        bucket = by_card.setdefault(card, {"recordings": 0, "sources": set(), "capabilities": set()})
        bucket["recordings"] += 1
        bucket["sources"].add(r["source"])
        bucket["capabilities"].add(r["capability"])
    for bucket in by_card.values():
        bucket["sources"] = sorted(bucket["sources"])
        bucket["capabilities"] = sorted(bucket["capabilities"])

    # 上游域名 → 覆盖率按**实际录到的 URL 主机**统计，不是按来源组猜
    upstream_hosts = [
        "api.themoviedb.org",
        "image.tmdb.org",
        "api.bgm.tv",
        "lain.bgm.tv",
        "bgm.tv",
        "www.javdatabase.com",
    ]
    # 这些主机在冻结的 Python 里根本不发请求：bgm.tv 只用于拼展示 URL
    # （bangumi.py:166 的 "bgm_url": f"https://bgm.tv/subject/{source_id}"）
    _DISPLAY_ONLY_HOSTS = {"bgm.tv"}
    host_records: dict[str, list[dict]] = {h: [] for h in upstream_hosts}
    for r in tape:
        host = urllib.parse.urlsplit(r["url"]).netloc
        host_records.setdefault(host, []).append(r)
    coverage = {}
    for host in upstream_hosts:
        recs = host_records.get(host, [])
        if recs:
            status = "captured_real"
        elif host in _DISPLAY_ONLY_HOSTS:
            status = "not_requested_by_python"
        elif host in _TMDB_HOSTS and "tmdb" not in by_source:
            status = "pending_token"
        else:
            status = "not_recorded"
        coverage[host] = {
            "status": status,
            "recordings": len(recs),
            "capabilities": sorted({r["capability"] for r in recs}),
            "note": ("仅用于拼接展示 URL，冻结 Python 不向该主机发请求"
                     if host in _DISPLAY_ONLY_HOSTS else ""),
        }

    manifest = {
        "schema": "mediatree.upstream.manifest/1",
        "baseline_commit": baseline_commit,
        "generated_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "generator": "tools/golden/capture_upstream.py",
        "tape": TAPE_NAME,
        "tape_schema": SCHEMA,
        "replay_loader": "tools/golden/upstream_replay.py",
        "baseline_note": (
            "所有真实录制都标 baseline_commit；标 status=captured_real 的记录是上游原始字节，"
            "未经改写，仅有凭据类头与个人化参数被移除。"
        ),
        "sources": sources,
        "host_coverage": coverage,
        "redaction": {
            "policy": "fail-closed：落盘前扫描，命中凭据形态即中止且不写文件",
            "removed_request_headers": ["Authorization", "Cookie", "Set-Cookie", "X-API-Key"],
            "personal_params_replaced_with": "REDACTED",
            "credential_representation": "只记录 len + sha256 前 8 位",
            "tmdb_credential_fingerprint": token_fp,
        },
        "totals": {
            "recordings": len(tape),
            "real_responses": sum(1 for r in tape if r["status_class"] == "real_response"),
            "error_path_samples": sum(1 for r in tape if r["status_class"] == "error_path_sample"),
            "bytes": sum(r["body_size"] for r in tape),
        },
        # round 1 = 首轮能力清单录制；round 2 = 下游卡（B4/B5）撞出缺口的补录轮。
        # `for_downstream_cards` 把每条录制映射回它服务的那张卡，便于下游卡自证覆盖。
        "rounds": rounds,
        "for_downstream_cards": by_card,
        "constraints": {
            "single_file_limit_bytes": 1048576,
            "red_line_13": "测试不得访问真实网络；由 tools/golden/upstream_replay.py 在离线模式下强制",
        },
    }
    (out_dir / "MANIFEST.json").write_text(
        json.dumps(manifest, ensure_ascii=False, indent=2, sort_keys=False) + "\n", encoding="utf-8"
    )
    return manifest


def tmdb_pending_plan(out_dir: Path, baseline_commit: str, *, already: set[str] | None = None) -> dict:
    """TMDB 待补录计划：结构完整、URL 明确，令牌就绪后一条命令即可补齐。

    `already` 传入 tape.jsonl 里已经录到的 replay_key，只列出**尚未录制**的任务；
    这样 TMDB 补齐后本函数会自然产出空计划，不会留下误导性的占位文件。
    """
    already = already or set()
    jobs = [j for j in tmdb_jobs() if replay_key(j.method, j.url, j.params) not in already]
    plan = {
        "status": "pending_token" if jobs else "complete",
        "reason": ("仓库根 .env 只有 AUTH_USER / AUTH_PASS，没有 TMDB_ACCESS_TOKEN；"
                   "运行期令牌需用户显式授权后以环境变量 MTREC_TMDB_TOKEN 注入。") if jobs else "全部 TMDB 能力已录制。",
        "blocked_by": "docs/rust-refactor/blockers.md #2",
        "baseline_commit": baseline_commit,
        "recordings_already_captured": len(already),
        "recordings_planned": len(jobs),
        "capabilities": sorted({j.capability for j in jobs}),
        "backfill_command": (
            "MTREC_TMDB_TOKEN=... python3.11 tools/golden/capture_upstream.py --source tmdb"
        ),
        "planned_jobs": [
            {
                "capability": j.capability,
                "method": j.method,
                "url": canonical_url(j.url, j.params),
                "params": {k: ("REDACTED" if k.lower() in _PERSONAL_PARAMS else v) for k, v in (j.params or {}).items()},
                "expect_status": list(j.expect_status),
                "replay_key": replay_key(j.method, j.url, j.params),
                "note": j.note,
            }
            for j in jobs
        ],
    }
    path = out_dir / "PENDING_tmdb.json"
    path.write_text(json.dumps(plan, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    return plan


# ── 自检：脱敏负向用例 + 全量审计 ───────────────────────────────────────────
def self_test_redaction(token: str) -> int:
    """负向用例：把令牌塞进各种位置，确认 Redactor 一定拒绝。全部必须被拒绝。"""
    if not token:
        print("错误：负向用例需要 MTREC_TMDB_TOKEN 来构造真实令牌样本。", file=sys.stderr)
        return 2
    redactor = Redactor([token])
    fp = _fingerprint(token)
    print(f"脱敏负向用例 —— 令牌指纹 {fp}（不回显令牌）")
    cases = [
        ("响应体里直接出现令牌原文", json.dumps({"results": [{"leak": token}]}).encode()),
        ("令牌出现在 JSON 字符串值", json.dumps({"Authorization": f"Bearer {token}"}).encode()),
        ("令牌做 URL 编码后出现在查询串", urllib.parse.quote(token, safe="").encode()),
        ("令牌出现在 HTML 注释里", f"<!-- {token} -->".encode()),
        ("未登录的 Bearer 凭据（32+ 高熵）", b'{"h":"Bearer ' + b"aB3dE6gH9jK2mN5pQ8sT1vW4yZ7cF0iL" + b'"}'),
        ("JWT 形态令牌", b'{"t":"eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJhZG1pbiJ9.c2lnbmF0dXJlLXZhbHVl"}'),
        ("api_key 查询参数", b"?api_key=0123456789abcdef0123456789abcdef"),
    ]
    failures = 0
    for idx, (label, payload) in enumerate(cases, 1):
        try:
            redactor.check(payload, f"case{idx}")
        except RedactionError as exc:
            print(f"  PASS case{idx}: {label} -> 已拒绝（{exc}）")
        else:
            failures += 1
            print(f"  FAIL case{idx}: {label} -> 竟然通过了脱敏检查", file=sys.stderr)

    # 正向对照：正常响应体不得被误报（否则 fail-closed 会把真实录制全部挡掉）
    benign = json.dumps({
        "id": 603, "title": "The Matrix", "poster_path": "/f89U3ADr1oiB1s9GkdPOEpXUk5H.jpg",
        "vote_average": 8.217, "chars": "0123456789abcdef" * 2,
    }, ensure_ascii=False).encode()
    try:
        redactor.check(benign, "benign")
        print("  PASS benign: 正常 TMDB 响应体未被误报")
    except RedactionError as exc:
        failures += 1
        print(f"  FAIL benign: 正常响应体被误报 -> {exc}", file=sys.stderr)

    print(f"结果：{len(cases) + 1 - failures}/{len(cases) + 1} 通过")
    return 0 if failures == 0 else 1


def self_test_redaction_e2e(token: str) -> int:
    """端到端负向用例：走完整 _store 落盘路径，确认命中令牌时**文件数不增加**。"""
    if not token:
        print("错误：端到端负向用例需要 MTREC_TMDB_TOKEN。", file=sys.stderr)
        return 2
    import tempfile

    print(f"端到端负向用例 —— 令牌指纹 {_fingerprint(token)}（不回显令牌）")
    with tempfile.TemporaryDirectory(prefix="mt-redaction-") as tmp:
        out = Path(tmp) / "upstream"
        out.mkdir()
        redactor = Redactor([token])
        rec = Recorder(out, redactor, token, BASELINE_COMMIT)
        try:
            job = Job(
                "tmdb", "self_test_leak", "GET",
                f"{TMDB_BASE}/movie/603", {"language": "zh-CN"},
                note="负向用例：响应体里混入令牌原文",
            )
            fake = httpx.Response(
                status_code=200,
                headers={"content-type": "application/json", "set-cookie": f"session={token}; Path=/"},
                content=json.dumps({"id": 603, "leak": f"Bearer {token}"}).encode(),
                request=httpx.Request("GET", job.url),
            )
            try:
                rec._store(job, fake)
            except RedactionError as exc:
                written = [p for p in out.rglob("*") if p.is_file()]
                print(f"  PASS: 已拒绝落盘 -> {exc}")
                print(f"  落盘文件数：{len(written)}（必须为 0）")
                if written:
                    print(f"  FAIL: 竟然写了文件：{[str(p) for p in written]}", file=sys.stderr)
                    return 1
                return 0
            else:
                print("  FAIL: 含令牌的响应被写进了磁盘", file=sys.stderr)
                return 1
        finally:
            rec.close()


def audit_tree(out_dir: Path, token: str) -> int:
    """全量审计：逐个文件扫描凭据形态。绝不打印令牌本身。"""
    redactor = Redactor([token] if token else [])
    files = sorted(p for p in out_dir.rglob("*") if p.is_file())
    total_bytes = 0
    hits = 0
    print(f"审计目录：{out_dir}")
    print(f"令牌指纹：{_fingerprint(token) if token else '未提供（仅扫描通用凭据形态）'}")
    for path in files:
        data = path.read_bytes()
        total_bytes += len(data)
        try:
            redactor.check(data, str(path.relative_to(out_dir)))
        except RedactionError as exc:
            hits += 1
            print(f"  HIT {path.relative_to(out_dir)}: {exc}")
    print(f"文件数：{len(files)}  字节数：{total_bytes}")
    print(f"命中数：{hits}")
    if hits:
        print("AUDIT FAILED", file=sys.stderr)
        return 1
    print("AUDIT OK（0 命中）")
    return 0


# ── main ────────────────────────────────────────────────────────────────────
def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="A7 上游录制（脱敏 + 回放表）")
    ap.add_argument("--source", default="", help="逗号分隔：tmdb,bangumi,javdatabase,images,all")
    ap.add_argument("--out", default=str(DEFAULT_OUT))
    ap.add_argument("--baseline-commit", default=BASELINE_COMMIT)
    ap.add_argument("--plan", default="", help="只打印/写入录制计划，不联网。取值同 --source")
    ap.add_argument("--self-test-redaction", action="store_true", help="脱敏负向用例（单元级）")
    ap.add_argument("--self-test-redaction-e2e", action="store_true", help="脱敏负向用例（端到端，验证零落盘）")
    ap.add_argument("--audit", action="store_true", help="扫描输出目录里的凭据形态")
    ap.add_argument("--list-jobs", action="store_true", help="列出全部录制任务及回放键")
    args = ap.parse_args(argv)

    token = os.environ.get("MTREC_TMDB_TOKEN", "").strip()
    out_dir = Path(args.out).resolve()
    out_dir.mkdir(parents=True, exist_ok=True)

    if args.self_test_redaction:
        return self_test_redaction(token)
    if args.self_test_redaction_e2e:
        return self_test_redaction_e2e(token)
    if args.audit:
        return audit_tree(out_dir, token)
    if args.list_jobs:
        for name, fn in ALL_JOB_GROUPS.items():
            print(f"# {name}")
            for job in fn():
                print(f"  {replay_key(job.method, job.url, job.params)}")
        return 0
    if args.plan:
        wanted = [s.strip() for s in args.plan.split(",") if s.strip()]
        if "tmdb" in wanted or "all" in wanted:
            # 已经录过的能力不再列进"待补录"计划（否则会写出误导性的占位文件）
            tape_path = out_dir / TAPE_NAME
            have: set[str] = set()
            if tape_path.exists():
                for line in tape_path.read_text(encoding="utf-8").splitlines():
                    line = line.strip()
                    if not line:
                        continue
                    row = json.loads(line)
                    if row.get("source") == "tmdb":
                        have.add(row["replay_key"])
            plan = tmdb_pending_plan(out_dir, args.baseline_commit, already=have)
            if plan["recordings_planned"] == 0:
                stale = out_dir / "PENDING_tmdb.json"
                if stale.exists():
                    stale.unlink()
                print(
                    f"TMDB 已全部录制完成（tape.jsonl 中 {len(have)} 条 tmdb 记录），"
                    "无需补录计划；已清理过期的 PENDING_tmdb.json。"
                )
                return 0
            print(f"已写入 TMDB 待补录计划：{out_dir / 'PENDING_tmdb.json'}（{plan['recordings_planned']} 条待录）")
            for job in plan["planned_jobs"]:
                print(f"  [{job['expect_status']}] {job['method']} {job['url']}")
        return 0

    wanted_sources = [s.strip() for s in args.source.split(",") if s.strip()]
    if not wanted_sources:
        ap.error("必须给 --source（tmdb,bangumi,javdatabase,images,all）或 --plan / --self-test-redaction / --audit")
    run_all = "all" in wanted_sources
    if run_all:
        wanted_sources = list(ALL_EXPANSION)
    # `round2` 简写：一次跑完补录轮的全部分组（tmdb 部分仍需令牌）
    if "round2" in wanted_sources:
        wanted_sources = [s for s in wanted_sources if s != "round2"] + list(ROUND2_GROUPS)

    redactor = Redactor([token] if token else [])
    print(f"输出目录：{out_dir}")
    print(f"基线 commit：{args.baseline_commit}")
    if token:
        print(f"TMDB 令牌指纹：{_fingerprint(token)}（不落盘、不回显原文）")
    else:
        print("TMDB 令牌：未注入（MTREC_TMDB_TOKEN 为空）")

    jobs: list[Job] = []
    pending: dict | None = None
    for src in wanted_sources:
        if src not in ALL_JOB_GROUPS:
            ap.error(f"未知来源：{src}")
        group_jobs = ALL_JOB_GROUPS[src]()
        # 需要令牌的判定按**任务实际会不会带 Authorization** 来定，而不是按分组名：
        # 补录轮里的 r2-search / r2-season-episode 等组同样要打 api.themoviedb.org。
        needs_token = any(
            j.source == "tmdb" and "themoviedb.org/3" in j.url for j in group_jobs
        )
        if needs_token and not token:
            # 明确报错并以非零码退出，绝不静默降级
            print(
                f"错误：--source {src} 需要环境变量 MTREC_TMDB_TOKEN。\n"
                "  本脚本刻意不读取 data/config.json 之类的运行期配置，凭据必须显式注入：\n"
                f"    MTREC_TMDB_TOKEN=... python3.11 tools/golden/capture_upstream.py --source {src}\n"
                "  若只是想看待录清单：--plan tmdb",
                file=sys.stderr,
            )
            return 2
        jobs.extend(group_jobs)

    recorder = Recorder(out_dir, redactor, token or None, args.baseline_commit)
    records: list[dict] = []
    failures: list[str] = []
    try:
        for job in jobs:
            try:
                records.append(recorder.run_job(job))
            except RedactionError:
                raise
            except CaptureError as exc:
                failures.append(str(exc))
                print(f"  FAIL {job.source}/{job.capability}: {exc}", file=sys.stderr)
    finally:
        recorder.close()

    # TMDB 缺席时补写"待令牌补录"计划，避免 MANIFEST 里出现空条目。
    # 但若 tape 里已经有 tmdb 记录（分次录制：先补录 TMDB，再重录别的来源），
    # 绝不能反过来把状态降级成 pending —— 那等于把已录的说成未录。
    if not token:
        tape_path = out_dir / TAPE_NAME
        tmdb_already: set[str] = set()
        if tape_path.exists():
            for line in tape_path.read_text(encoding="utf-8").splitlines():
                line = line.strip()
                if not line:
                    continue
                row = json.loads(line)
                if row.get("source") == "tmdb":
                    tmdb_already.add(row["replay_key"])
        if not tmdb_already:
            pending = {
                "tmdb": {
                    "status": "pending_token",
                    "reason": "MTREC_TMDB_TOKEN 未注入；仓库根 .env 无 TMDB_ACCESS_TOKEN。",
                    "recordings": 0,
                    "planned_records": len(tmdb_jobs()),
                    "capabilities": sorted({j.capability for j in tmdb_jobs()}),
                    "plan_file": "PENDING_tmdb.json",
                    "backfill_command": "MTREC_TMDB_TOKEN=... python3.11 tools/golden/capture_upstream.py --source tmdb",
                    "error_path_sample_note": "未带令牌的 401 样本由 --source tmdb-unauthorized 单独录制",
                }
            }
            tmdb_pending_plan(out_dir, args.baseline_commit)
        else:
            print(f"TMDB 已有 {len(tmdb_already)} 条录制，保持 captured_real 状态")

    tape = write_tape(out_dir, records, merge_sources=set(wanted_sources))
    manifest = write_manifest(
        out_dir, tape, baseline_commit=args.baseline_commit,
        token_fp=(_fingerprint(token) if token else "none"), pending=pending,
    )

    # TMDB 真的补齐后，旧的"待补录计划"必须清掉，否则会残留误导性状态
    plan_path = out_dir / "PENDING_tmdb.json"
    if "tmdb" in by_source_names(tape) and plan_path.exists():
        plan_path.unlink()
        print(f"已清理过期的待补录计划：{plan_path.name}")

    # 落盘后做一次终局审计（防御性：任何侧车/清单里的漏网都在这拦下）
    rc = audit_tree(out_dir, token)
    if rc != 0:
        print("终局审计失败，录制结果不可信。", file=sys.stderr)
        return rc

    print()
    print(f"回放表：{out_dir / TAPE_NAME}（{manifest['totals']['recordings']} 条）")
    print(f"MANIFEST：{out_dir / 'MANIFEST.json'}")
    print(f"真实响应 {manifest['totals']['real_responses']} 条，错误路径样本 {manifest['totals']['error_path_samples']} 条")
    for name, info in manifest["sources"].items():
        print(f"  {name}: status={info['status']} recordings={info['recordings']}")
    if failures:
        print(f"\n失败 {len(failures)} 项（未伪造替代数据）：", file=sys.stderr)
        for f in failures:
            print(f"  - {f}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
