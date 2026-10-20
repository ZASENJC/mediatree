#!/usr/bin/env python3.11
"""A7 · 回放表自检：用**冻结的 Python**（backend/app）在离线模式下跑通上游调用。

这个脚本是 A7 的验收证据来源：

1. 断言 `fixtures/upstream/tape.jsonl` 覆盖 02-architecture.md 要求的全部能力；
2. 断言文件名/大小/基线 commit 等元数据齐全（每个录制都有 .meta.json 侧车）；
3. **真正导入 backend/app/{tmdb,bangumi,javdb}.py**，在 `MT_NET_OFFLINE=1` 下
   通过 `upstream_replay.install_on_httpx()` 接管 httpx，跑真实函数，
   确认返回结构与直接读录制 JSON 一致（证明"回放表能被 Python 离线使用"）；
4. 断言：全部上游请求都命中了回放表（misses 为空），且 socket 被禁用后仍然跑通。

用法：

    MT_NET_OFFLINE=1 PYTHONPATH=backend python3.11 tools/golden/verify_upstream_replay.py
"""

from __future__ import annotations

import asyncio
import json
import os
import sys
import tempfile
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
FIXTURES = REPO_ROOT / "fixtures" / "upstream"

# 02-architecture.md 中 metadata 模块用到的上游能力（A7 任务卡逐项列出）
REQUIRED_CAPABILITIES = {
    "tmdb": [
        "search",           # 搜索
        "detail",           # 详情
        "season_episode",   # 季集
        "images",           # 图片
        "videos",           # 视频
        "person",           # 人物
        "person_credits",   # 人物作品
        "person_images",    # 人物图片
        "reviews",          # 评论
        "keywords",         # 关键词
        "release_dates",    # 上映日期
        "season_images",    # 季图片
        "episode_images",   # 剧集图片
        "search_backdrops", # search-backdrops
    ],
    "bangumi": ["search", "detail", "search_backdrops"],
    "javdatabase": ["search", "detail"],
}

failures: list[str] = []
checks: list[str] = []


def check(ok: bool, label: str, detail: str = "") -> None:
    if ok:
        checks.append(label)
        print(f"  PASS {label}{(' — ' + detail) if detail else ''}")
    else:
        failures.append(f"{label}{(' — ' + detail) if detail else ''}")
        print(f"  FAIL {label}{(' — ' + detail) if detail else ''}", file=sys.stderr)


def section(title: str) -> None:
    print(f"\n== {title} ==")


def part1_manifest() -> None:
    section("1. MANIFEST 与文件元数据")
    mpath = FIXTURES / "MANIFEST.json"
    check(mpath.exists(), "MANIFEST.json 存在")
    if not mpath.exists():
        return
    m = json.loads(mpath.read_text(encoding="utf-8"))
    check(m.get("baseline_commit") == "7975fff6be395f3505728a189ac67b1c86ff1b74",
          "MANIFEST.baseline_commit 等于基线 commit", str(m.get("baseline_commit")))
    check(m.get("schema") == "mediatree.upstream.manifest/1", "MANIFEST.schema 正确")

    # 每个来源的 status 必须是显式值，不允许空
    for name, info in m.get("sources", {}).items():
        check(bool(info.get("status")), f"来源 {name} 有显式 status", str(info.get("status")))

    # 每个录制文件必须有侧车，且侧车字段齐全
    metas = sorted(FIXTURES.rglob("*.meta.json"))
    check(len(metas) > 0, "存在 .meta.json 侧车", f"{len(metas)} 个")
    required = {"request", "status", "recorded_at", "baseline_commit", "response_headers",
                "body_sha256", "status_class", "redaction"}
    bad = []
    for p in metas:
        d = json.loads(p.read_text(encoding="utf-8"))
        missing = required - set(d)
        if missing:
            bad.append((p.name, sorted(missing)))
        elif d["baseline_commit"] != m["baseline_commit"]:
            bad.append((p.name, ["baseline_commit mismatch"]))
        elif not d["request"].get("url") or not d["request"].get("replay_key"):
            bad.append((p.name, ["request.url / replay_key missing"]))
    check(not bad, "全部侧车含 URL / 状态码 / 录制时间 / 基线 commit", f"异常 {len(bad)} 个")
    for name, miss in bad[:5]:
        print(f"     - {name}: {miss}")

    # 侧车里的 Authorization 必须是 false（脱敏承诺的机器可验证形式）
    leaks = [p.name for p in metas
             if json.loads(p.read_text(encoding="utf-8")).get("redaction", {}).get("authorization_header_stored") is not False]
    check(not leaks, "全部侧车声明 authorization_header_stored=false", f"违反 {len(leaks)} 个")


def part2_capabilities() -> None:
    section("2. 能力覆盖（02-architecture.md metadata 清单）")
    tape_path = FIXTURES / "tape.jsonl"
    check(tape_path.exists(), "tape.jsonl 存在")
    if not tape_path.exists():
        return
    rows = [json.loads(line) for line in tape_path.read_text(encoding="utf-8").splitlines() if line.strip()]
    by_source: dict[str, set[str]] = {}
    for r in rows:
        by_source.setdefault(r["source"], set()).add(r["capability"])

    for source, caps in REQUIRED_CAPABILITIES.items():
        missing = [c for c in caps if c not in by_source.get(source, set())]
        check(not missing, f"{source} 覆盖全部能力 ({len(caps)} 项)", f"缺 {missing}" if missing else "")

    # 14 项 TMDB 能力全在
    tmdb_caps = by_source.get("tmdb", set())
    check(len(tmdb_caps & set(REQUIRED_CAPABILITIES["tmdb"])) == 14,
          "TMDB 14 项能力全部有录制", f"实际 {len(tmdb_caps & set(REQUIRED_CAPABILITIES['tmdb']))}/14")

    # 错误路径样本存在（不是只录了成功路径）
    err = [r for r in rows if r["status_class"] == "error_path_sample"]
    check(len(err) >= 3, "存在错误路径样本", f"{len(err)} 条")


def part3_file_sizes() -> None:
    section("3. 大文件红线（fixtures/ 单文件 ≤ 1 MB）")
    limit = 1024 * 1024
    big = []
    total = 0
    for p in FIXTURES.rglob("*"):
        if p.is_file():
            size = p.stat().st_size
            total += size
            if size > limit:
                big.append((p.name, size))
    check(not big, "所有文件 ≤ 1 MB", f"总计 {total} 字节，{len(big)} 个超限")


def part4_python_offline() -> None:
    """关键验收：冻结的 Python 在离线回放模式下真跑。"""
    section("4. 冻结 Python 在回放模式下真跑（MT_NET_OFFLINE=1）")
    sys.path.insert(0, str(REPO_ROOT / "tools" / "golden"))
    sys.path.insert(0, str(REPO_ROOT / "backend"))

    import upstream_replay

    # 冻结的 Python 会写 data/ 与 logs，给个临时目录避免污染 worktree
    tmp = tempfile.mkdtemp(prefix="mt-a7-verify-")
    os.environ["DATA_DIR"] = tmp
    os.environ["MEDIA_ROOT"] = str(Path(tmp) / "media")
    os.environ["MT_NET_OFFLINE"] = "1"

    tape = upstream_replay.Tape(FIXTURES, strict=True)
    print(f"  回放表载入：{len(tape)} 条，能力：{tape.capabilities()}")

    # 禁用原生 socket：证明没有任何请求会走真实网络
    upstream_replay.guard_offline()
    check(True, "已禁用原生 socket（guard_offline）")

    upstream_replay.install_on_httpx(tape, allow_live=False)
    check(True, "已替换 httpx.Client / httpx.AsyncClient 为回放 transport")

    from app import bangumi as bg
    from app import javdb as jd
    from app import tmdb as tm
    from app.database import close_db_pool, init_db

    # 冻结的 Python 读 settings 时拿不到令牌，这里显式置一个"假令牌"：
    # 它只用于让 _has_tmdb_auth() 为真，回放层按 replay_key 命中，与令牌值无关。
    tm.settings.tmdb_access_token = "replay-placeholder-token-0123456789abcdef"

    async def run() -> None:
        # 刮削缓存要落库（tmdb.py/bangumi.py/javdb.py 都会读写 scraper_cache），
        # 所以先把空库的 schema 建出来。这同时验证了"离线回放 + 真实数据库路径"可用。
        await init_db()
        check(True, "已用冻结的 init_schema 建好临时库（含 scraper_cache 表）")

        # -- tmdb --
        results = await tm.search_tmdb("Dune", lang="zh-CN", media_type="movie")
        check(len(results) > 0, "tmdb.search_tmdb 返回结果", f"{len(results)} 条")
        check(results[0].get("source") == "tmdb", "search 结果 source=tmdb")

        detail = await tm.fetch_tmdb_detail("603", "movie")
        check(bool(detail and detail.get("title")), "tmdb.fetch_tmdb_detail 返回详情",
              (detail or {}).get("title", ""))
        check(bool(detail and detail.get("cast")), "详情含 cast（append_to_response=credits）")
        check(bool(detail and detail.get("keywords")), "详情含 keywords")

        season = await tm.fetch_tv_season("1399", 1)
        check(bool(season and season.get("episodes")), "tmdb.fetch_tv_season 返回剧集",
              f"{(season or {}).get('episode_count')} 集")

        ep = await tm.fetch_tv_episode("1399", 1, 1)
        check(bool(ep), "tmdb.fetch_tv_episode 返回单集")

        images = await tm.fetch_tmdb_images(603, "movie")
        check(bool(images and images.get("posters")), "tmdb.fetch_tmdb_images 返回海报")
        check(bool(images and images.get("logos")), "images 含 logos（中文 Logo 优先级数据源）")

        videos = await tm.fetch_tmdb_videos(603, "movie", lang="en-US")
        check(bool(videos and videos.get("results")), "tmdb.fetch_tmdb_videos 返回视频（en-US 非空分支）")

        person = await tm.fetch_person_detail(6384)
        check(bool(person and person.get("name")), "tmdb.fetch_person_detail 返回人物",
              (person or {}).get("name", ""))

        credits = await tm.fetch_person_credits(6384)
        check(bool(credits and credits.get("cast")), "tmdb.fetch_person_credits 返回作品")

        pimages = await tm.fetch_person_images(6384)
        check(bool(pimages and pimages.get("profiles")), "tmdb.fetch_person_images 返回头像")

        reviews = await tm.fetch_tmdb_reviews(603, "movie")
        check(bool(reviews and reviews.get("results")), "tmdb.fetch_tmdb_reviews 返回评论")

        keywords = await tm.fetch_tmdb_keywords(603, "movie")
        check(bool(keywords and keywords.get("keywords")), "tmdb.fetch_tmdb_keywords 返回关键词")

        rd = await tm.fetch_release_dates(603)
        check(bool(rd and rd.get("results")), "tmdb.fetch_release_dates 返回上映日期")

        si = await tm.fetch_season_images(1399, 1)
        check(bool(si and si.get("posters")), "tmdb.fetch_season_images 返回季图片")

        ei = await tm.fetch_episode_images(1399, 1, 1)
        check(bool(ei and ei.get("stills")), "tmdb.fetch_episode_images 返回剧集图片")

        # -- bangumi --
        bgres = await bg.search_bangumi("攻壳机动队")
        check(len(bgres) > 0, "bangumi.search_bangumi 返回结果", f"{len(bgres)} 条")

        bgdetail = await bg.fetch_bangumi_detail("253")
        check(bool(bgdetail and bgdetail.get("title")), "bangumi.fetch_bangumi_detail 返回详情",
              (bgdetail or {}).get("title", ""))
        check(bool(bgdetail and bgdetail.get("poster_url")), "bangumi 详情含 poster_url")

        # -- javdatabase --
        jav = await jd.search_javdb("SSIS-001")
        check(bool(jav and jav.get("title")), "javdb.search_javdb 返回详情",
              (jav or {}).get("title", "")[:40])
        check(bool(jav and jav.get("cover_remote")), "javdb 详情含 cover_remote")
        check(bool(jav and jav.get("release_date")), "javdb 详情含 release_date")

        # 无命中分支：应返回 None 且不崩溃
        jav_miss = await jd.search_javdb("ZZZZ-999")
        check(jav_miss is None, "javdb 无命中时返回 None（不抛异常）")

    asyncio.run(run())

    # 关键断言：一次真实网络都没走
    check(not tape.misses, "全部上游请求命中回放表（misses 为空）",
          f"未命中：{tape.misses[:3]}" if tape.misses else f"命中 {len(tape.hits)} 次")
    upstream_replay.uninstall_from_httpx()

    # 关闭 aiosqlite 连接，避免脚本退出时线程悬挂
    try:
        asyncio.run(close_db_pool())
    except Exception:
        pass


def main() -> int:
    print(f"回放目录：{FIXTURES}")
    part1_manifest()
    part2_capabilities()
    part3_file_sizes()
    part4_python_offline()

    print(f"\n== 汇总 ==")
    print(f"通过 {len(checks)} 项，失败 {len(failures)} 项")
    if failures:
        for f in failures:
            print(f"  FAILED: {f}", file=sys.stderr)
        return 1
    print("ALL CHECKS PASSED")
    return 0


if __name__ == "__main__":
    sys.exit(main())
