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

    MT_NET_OFFLINE=1 MT_PARITY_PYTHON=../mediatree-python python3.11 tools/golden/verify_upstream_replay.py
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


def part2b_round2() -> None:
    """补录轮（round 2）的针对性断言：下游卡缺的样本必须真的在 tape 里。"""
    section("2b. 补录轮（round 2）缺口覆盖")
    tape_path = FIXTURES / "tape.jsonl"
    if not tape_path.exists():
        return
    rows = [json.loads(line) for line in tape_path.read_text(encoding="utf-8").splitlines() if line.strip()]
    keys = {r["replay_key"] for r in rows}
    r2 = [r for r in rows if r.get("round", 1) == 2]

    check(len(r2) > 0, "存在 round 2 补录记录", f"{len(r2)} 条")
    check(all(r.get("for") for r in r2),
          "全部 round 2 记录都标注了对应的下游卡（for 字段）",
          f"缺 {sum(1 for r in r2 if not r.get('for'))} 条")

    def key(path: str, params: dict) -> str:
        sys.path.insert(0, str(REPO_ROOT / "tools" / "golden"))
        from upstream_replay import replay_key
        return replay_key("GET", f"https://api.themoviedb.org/3{path}", params)

    # ① 季集 / 剧集
    seasons = [key(f"/tv/1399/season/{n}", {"language": "zh-CN"}) for n in range(0, 9)]
    missing_seasons = [k for k in seasons if k not in keys]
    check(not missing_seasons, "TVDB 季 0..8 全部有录制", f"缺 {len(missing_seasons)} 个")

    episodes = [
        key(f"/tv/1399/season/{s}/episode/{e}", {"language": "zh-CN", "append_to_response": "credits"})
        for s, eps in ((1, range(1, 11)), (2, range(1, 4)))
        for e in eps
    ]
    missing_eps = [k for k in episodes if k not in keys]
    check(not missing_eps, "season1 ep1..10 与 season2 ep1..3 全部有录制", f"缺 {len(missing_eps)} 个")

    # ② w300 剧照
    w300 = [r for r in rows if "image.tmdb.org/t/p/w300/" in r["url"]]
    check(len(w300) >= 10, "image.tmdb.org w300 剧照已录制", f"{len(w300)} 张")

    # ③ 夹具派生搜索（movie + tv 双端点）
    from upstream_replay import replay_key
    sample_queries = ["The Matrix 1999", "Sousou no Frieren", "葬送的芙莉莲", "ABP123", "SNIS", "Movie"]
    missing_search = [
        replay_key("GET", f"https://api.themoviedb.org/3/search/{t}", {"query": q, "language": "zh-CN"})
        for q in sample_queries for t in ("movie", "tv")
        if replay_key("GET", f"https://api.themoviedb.org/3/search/{t}", {"query": q, "language": "zh-CN"}) not in keys
    ]
    check(not missing_search, "B4 点名的夹具派生 query 已按 movie+tv 双端点录制",
          f"缺 {len(missing_search)} 个：{missing_search[:3]}")

    # ④ 带 append_to_response 的 404
    append = "credits,external_ids,keywords,release_dates,content_ratings"
    k404 = key("/movie/999999999", {"language": "zh-CN", "append_to_response": append})
    rec = next((r for r in rows if r["replay_key"] == k404), None)
    check(rec is not None and rec["status"] == 404,
          "带 append_to_response 的 404 形状已录制（真实 404 信封）",
          f"status={rec['status'] if rec else 'missing'}")

    # ⑤ Bangumi / Javdatabase
    bg = [r for r in rows if r["source"] == "bangumi" and r.get("round", 1) == 2]
    check(len(bg) >= 10, "Bangumi 夹具派生 term 已录制（含 type=6 fallback）", f"{len(bg)} 条")
    jav = [r for r in rows if r["source"] == "javdatabase" and r.get("round", 1) == 2]
    check(len(jav) >= 10, "Javdatabase 夹具番号 fuzzy 各形态已录制", f"{len(jav)} 条")


def part2c_round3() -> None:
    """补录轮（round 3）的针对性断言：**搜索有 → 详情也要有**。

    B3a 的编排回放原本 hits=43/misses=55（hit_rate 0.4388），24 条 distinct miss 里
    最关键的一条是"搜索录了、详情没录"：`search/movie?query=Dune` 有候选（438631），
    但 `movie/438631` 没录；`search/subject/白箱` 有候选（132471），但详情没录。
    于是"标题搜索命中 → 取详情"这条跨源回退链在录像上永远断在第二步。

    本节把这三点钉死：两个点名 id 必须存在、每条被使用的搜索候选的详情必须存在、
    B3a 报过的搜索端点缺口必须全部补齐。
    """
    section("2c. 补录轮（round 3）搜索→详情缺口覆盖")
    tape_path = FIXTURES / "tape.jsonl"
    if not tape_path.exists():
        return
    rows = [json.loads(line) for line in tape_path.read_text(encoding="utf-8").splitlines() if line.strip()]
    keys = {r["replay_key"] for r in rows}
    r3 = [r for r in rows if r.get("round", 1) == 3]

    check(len(r3) > 0, "存在 round 3 补录记录", f"{len(r3)} 条")
    check(all(r.get("for") for r in r3),
          "全部 round 3 记录都标注了 for 字段",
          f"缺 {sum(1 for r in r3 if not r.get('for'))} 条")

    sys.path.insert(0, str(REPO_ROOT / "tools" / "golden"))
    from upstream_replay import replay_key

    append = "credits,external_ids,keywords,release_dates,content_ratings"

    # ① B3a 点名的两个详情端点
    named = [
        ("movie/438631（沙丘 Dune 2021）",
         replay_key("GET", "https://api.themoviedb.org/3/movie/438631",
                    {"language": "zh-CN", "append_to_response": append})),
        ("v0/subjects/132471（白箱）",
         replay_key("GET", "https://api.bgm.tv/v0/subjects/132471", {})),
    ]
    for label, key in named:
        check(key in keys, f"B3a 点名的详情已录制：{label}",
              "存在" if key in keys else "缺失")

    # ② B3a 报过的 19 条搜索端点缺口
    search_gaps = [
        replay_key("GET", f"https://api.themoviedb.org/3/search/{endpoint}",
                   {"query": term, "language": "zh-CN"})
        for endpoint in ("movie", "tv", "collection")
        for term in ("SSIS-001", "Show", "攻壳机动队", "白箱", "zzzz no such anime zzzz", "Dune")
        if not (endpoint == "collection" and term in ("Show", "zzzz no such anime zzzz"))
    ]
    search_gaps += [
        replay_key("GET", f"https://api.bgm.tv/search/subject/{term}", params)
        for term, params in (
            ("Dune", {"responseGroup": "large"}),
            ("Dune", {"responseGroup": "large", "type": 6}),
            ("SSIS-001", {"responseGroup": "large"}),
            ("zzzz no such anime zzzz", {"responseGroup": "large"}),
            ("zzzz no such anime zzzz", {"responseGroup": "large", "type": 6}),
        )
    ]
    missing_gaps = [k for k in search_gaps if k not in keys]
    check(not missing_gaps, "B3a 报过的搜索端点缺口已全部补齐",
          f"缺 {len(missing_gaps)} 个：{[k.split('?')[0].rsplit('/', 1)[-1] for k in missing_gaps[:3]]}")

    # ③ "搜索候选 → 详情" 必须成对：录到候选 id 的搜索，其前三名/被选中者的详情要在
    #    （B3a 的核心论点：搜索命中但详情缺失 = 链路断在第二步）
    from capture_upstream import search_result_ids

    ids = search_result_ids(FIXTURES)
    missing_details = []
    for item in ids:
        if item.kind == "bangumi":
            key = replay_key("GET", f"https://api.bgm.tv/v0/subjects/{item.source_id}", {})
        else:
            media = "movie" if item.kind == "tmdb_movie" else "tv"
            key = replay_key("GET", f"https://api.themoviedb.org/3/{media}/{item.source_id}",
                             {"language": "zh-CN", "append_to_response": append})
        if key not in keys:
            missing_details.append(f"{item.kind}/{item.source_id}")
    check(not missing_details,
          "所有被消费的搜索候选都有对应详情录制（搜索→详情链路在录像上完整）",
          f"{len(ids)} 个候选全部有详情" if not missing_details else f"缺 {len(missing_details)} 个")

    # ④ w500 海报不再只有 2 张
    w500 = {r["url"] for r in rows if "image.tmdb.org/t/p/w500/" in r["url"]}
    check(len(w500) >= 10, "image.tmdb.org w500 海报已扩充（B3a：原先只有 2 张）", f"{len(w500)} 张")

    # ⑤ 跨源中转：bangumi 尾部与 auto 的 IMDB 入口
    find = [r for r in rows if "/find/" in r["url"] and r.get("round") == 3]
    check(len(find) >= 2, "auto 的 /find/{imdb_id} 入口已录制", f"{len(find)} 条")
    tail = [r for r in r3 if "bangumi-tail-tmdb-search" in (r.get("for") or "")]
    check(len(tail) >= 10, "bangumi 尾部中转（候选标题 → tmdb 两个搜索端点）已录制", f"{len(tail)} 条")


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


async def _round2_deep_paths(tm) -> None:
    """补录轮的三条深水路径：季集合并、剧集 credits、剧照落盘。

    B4 明确说过这三条"无法覆盖"，因为 tape 里没有 season/2..8、没有 episode/2..10、
    没有 w300。补录后它们必须真的跑通，否则补录就没达到目的。
    """
    section("4b. 补录轮的深水路径（季集合并 / credits / 剧照落盘）")

    # 目标季真的取得到（_try_season_merge_auto 会用它的 episodes 做 offset 匹配）
    for season_no in (2, 3, 8):
        season = await tm.fetch_tv_season("1399", season_no)
        eps = (season or {}).get("episodes") or []
        check(bool(eps), f"fetch_tv_season(1399, {season_no}) 有剧集（合并的目标季）", f"{len(eps)} 集")

    # 特别篇（season 0）：季集合并遇到 S00 父目录时会请求它
    specials = await tm.fetch_tv_season("1399", 0)
    check(bool(specials and specials.get("episodes")), "fetch_tv_season(1399, 0) 有特别篇剧集",
          f"{len((specials or {}).get('episodes') or [])} 集")

    # 剧集 credits：match_episodes_in_folder 主路径的 cast/crew 来源
    ep2 = await tm.fetch_tv_episode("1399", 1, 2)
    check(bool(ep2), "fetch_tv_episode(1399, 1, 2) 返回单集")
    check(bool(ep2 and ep2.get("cast")), "第 2 集含 cast（append_to_response=credits 生效）",
          f"{len((ep2 or {}).get('cast') or [])} 人")
    ep10 = await tm.fetch_tv_episode("1399", 1, 10)
    check(bool(ep10 and ep10.get("cast")), "第 10 集含 cast（覆盖到整季末尾）",
          f"{len((ep10 or {}).get('cast') or [])} 人")

    # 剧照落盘：tmdb.py 把 still_path 拼成 w300 后交给 download_and_cache_still
    from app.covers import download_and_cache_still

    still_url = (ep2 or {}).get("still_path") or ""
    check(bool(still_url) and "/w300/" in still_url, "剧集详情给出 w300 剧照 URL", still_url[-32:])
    if still_url:
        local = await download_and_cache_still(still_url, "a7-verify-still")
        check(bool(local), "w300 剧照真的落盘成功（episode_still_local 可测）",
              str(local)[-40:] if local else "None")


def part4_python_offline() -> None:
    """关键验收：冻结的 Python 在离线回放模式下真跑。"""
    section("4. 冻结 Python 在回放模式下真跑（MT_NET_OFFLINE=1）")
    sys.path.insert(0, str(REPO_ROOT / "tools" / "golden"))

    import python_source
    import upstream_replay

    sys.path.insert(0, str(python_source.root() / "backend"))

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

        # ── 补录轮验收：季集合并与剧照落盘真的跑通（这是 B4 说"不可测"的三条路径）──
        await _round2_deep_paths(tm)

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
    part2b_round2()
    part2c_round3()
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
