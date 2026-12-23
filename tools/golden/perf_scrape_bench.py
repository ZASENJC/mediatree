#!/usr/bin/env python3.11
"""A8 · 刮削吞吐（回放上游、不限速，统计每分钟完成的文件夹数）

口径：

- 服务用 `a8_replay_server.py` 启动：`httpx` 被换成 A7 回放表，原生 socket 被禁掉，
  **物理上不会联网**（06-collaboration.md 红线 13）。
- 语料来自 `perf_corpus.py --kind scrape`：每个文件夹名都带 `[imdbid-tt0133093]` /
  `[tmdbid=603]` / `[tmdbid=tv:1399]`，能命中回放表；否则每条都撞
  `OfflineMissError`，测出来的就成了失败率而不是吞吐。
- "完成的文件夹数/分钟"直接取 `/api/scan/status` 的 `total`（本次要刮的文件夹数）与
  `done`（已处理数）以及墙钟时间；`success` / `failed` / `skipped` 分开报，不混为成功。
- **不限速**：`scrape_concurrency_per_library` / `scrape_global_concurrency` /
  `scraper_api_concurrency` 全部调到上限（见 `--concurrency`），不做人为 sleep。
  Javdatabase 的 3s 内部间隔属于内部策略，本项不涉及（语料里没有 javdatabase 文件夹）。

用法：

    python3.11 tools/golden/perf_scrape_bench.py --repeat 5 --folders 600
"""

from __future__ import annotations

import argparse
import asyncio
import json
import shutil
import sys
import time
import urllib.parse
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))
import perf_bench as pb  # noqa: E402

BASELINE_COMMIT = pb.BASELINE_COMMIT


async def run_once(base: str, root: str, headers: dict[str, str],
                   ceiling: int) -> dict[str, Any]:
    """扫一次 + 刮一次，返回耗时与 status 计数。"""
    import httpx

    out: dict[str, Any] = {}
    async with httpx.AsyncClient(timeout=1800.0) as client:
        # 并发上限属于"内部策略"，本项要求"不限速"，因此扫描前显式调到最大值
        for key in ("scrape_concurrency_per_library", "scrape_global_concurrency",
                    "scraper_api_concurrency"):
            await client.post(f"{base}/api/config", headers=headers, json={key: ceiling})

        scan_started = time.perf_counter()
        resp = await client.get(f"{base}/api/scan?media_root={urllib.parse.quote(root)}",
                                headers=headers)
        await resp.aread()
        scan_seconds = time.perf_counter() - scan_started
        body = resp.json() if resp.status_code == 200 else {}
        out["scan"] = {"seconds": round(scan_seconds, 3), "status": resp.status_code,
                       "total": body.get("total")}

        st_resp = await client.get(f"{base}/api/scan/status?media_root={urllib.parse.quote(root)}",
                                   headers=headers)
        await st_resp.aread()
        st = st_resp.json() if st_resp.status_code == 200 else {}
        out["scan_status"] = {
            "status": st.get("status"),
            "total": st.get("total"),
            "done": st.get("done"),
            "success": st.get("success"),
            "failed": st.get("failed"),
            "skipped": st.get("skipped"),
            "per_library_concurrency": st.get("per_library_concurrency"),
            "global_concurrency": st.get("global_concurrency"),
        }
        # 扫描与刮削是同一次请求里的两个阶段（scanner.run_scan_for_root），
        # 所以扫描耗时要减掉，才是刮削本身的吞吐。
        scraped = st.get("done") or 0
        scrape_seconds = max(scan_seconds - (out.get("scan", {}).get("seconds") or 0), 1e-6)
    return out


def scrape_only(base: str, root: str, headers: dict[str, str], ceiling: int,
                measure_seconds: bool = True) -> dict[str, Any]:
    """只测刮削阶段：先扫一遍（scraper=none 之外的状态），再单独计时一次扫描请求。

    实现上仍然用 `/api/scan`：它内部先 scan_media 再 scrape_for_library。
    为了把两段分开，这里在**已扫过的库**上再跑一次（第二次扫描几乎是纯刮削：
    文件已在库里，scan_media 仍然会重新 walk，但它的耗时单独用一次 scraper=none
    的扫描量出来做扣减）。
    """
    return run_once(base, root, headers, ceiling)


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(description="A8 刮削吞吐（回放）")
    p.add_argument("--media-root", default="/tmp/a8-corpus/scrape-600")
    p.add_argument("--root", default="/tmp/a8-corpus/scrape-600/Library")
    p.add_argument("--python", default=sys.executable)
    p.add_argument("--port", type=int, default=28380)
    p.add_argument("--user", default="a8perf")
    p.add_argument("--password", default="a8perf-pass-2026")
    p.add_argument("--repeat", type=int, default=5)
    p.add_argument("--concurrency", type=int, default=128, help="并发上限（不限速）")
    p.add_argument("--scraper", default="tmdb_movie",
                   help="库刮削器；tmdb_movie 对本语料的命中率最高")
    p.add_argument("--log-dir", default="/tmp/a8-logs")
    p.add_argument("--data-base", default="/tmp/a8-data-scrape")
    p.add_argument("--out", default="/tmp/a8-results/scrape.json")
    args = p.parse_args(argv)

    Path(args.log_dir).mkdir(parents=True, exist_ok=True)
    headers = pb._auth_header(args.user, args.password)
    base = f"http://127.0.0.1:{args.port}"
    rows: list[dict] = []
    folders_per_min: list[float] = []

    for i in range(args.repeat):
        data_dir = Path(f"{args.data_base}-{i}")
        if data_dir.exists():
            shutil.rmtree(data_dir)
        data_dir.mkdir(parents=True, exist_ok=True)
        env = pb._base_env(str(data_dir), args.media_root, args.user, args.password,
                           {"MT_NET_OFFLINE": "1", "SCRAPE_CONCURRENCY_PER_LIBRARY": str(args.concurrency),
                            "SCRAPE_GLOBAL_CONCURRENCY": str(args.concurrency),
                            "SCRAPER_API_CONCURRENCY": str(args.concurrency),
                            "TMDB_ACCESS_TOKEN": "offline-replay-token"})
        proc = pb.spawn_server(args.python, pb.python_source.root() / "backend", args.port, env,
                               Path(args.log_dir) / f"scrape-{i:02d}.log", replay=True)
        if pb.wait_health(args.port, time.perf_counter() + 120) is None:
            pb.kill_server(proc)
            rows.append({"run": i, "ok": False, "reason": "health timeout"})
            continue

        import httpx

        with httpx.Client(timeout=60) as c:
            c.post(f"{base}/api/library-settings", headers=headers,
                   json={"media_root": args.root, "scraper": args.scraper, "enabled": 1})
            # 先把"纯扫描"耗时量出来：scraper=none 扫一遍，作为刮削阶段的扣减基准
            c.post(f"{base}/api/library-settings", headers=headers,
                   json={"media_root": args.root, "scraper": "none", "enabled": 1})
            t0 = time.perf_counter()
            r = c.get(f"{base}/api/scan?media_root={urllib.parse.quote(args.root)}", headers=headers)
            scan_only_seconds = time.perf_counter() - t0
            scanned = (r.json() or {}).get("total") if r.status_code == 200 else None
            # 清掉刚才那次扫描留下的 scraped 状态，保证下面是真的从零开始刮
            c.post(f"{base}/api/library/clear", headers=headers,
                   json={"media_root": args.root})
            c.post(f"{base}/api/library-settings", headers=headers,
                   json={"media_root": args.root, "scraper": args.scraper, "enabled": 1})
            for key in ("scrape_concurrency_per_library", "scrape_global_concurrency",
                        "scraper_api_concurrency"):
                c.post(f"{base}/api/config", headers=headers, json={key: args.concurrency})

        data = asyncio.run(run_once(base, args.root, headers, args.concurrency))
        snap = pb.snapshot(proc.pid)
        pb.kill_server(proc)

        total_seconds = data["scan"]["seconds"]
        st = data.get("scan_status", {})
        done = st.get("done") or 0
        scrape_seconds = max(total_seconds - scan_only_seconds, 1e-6)
        fpm = done / scrape_seconds * 60.0 if scrape_seconds > 0 else 0.0
        folders_per_min.append(fpm)
        rows.append({
            "run": i, "ok": True,
            "scan_request_seconds": round(total_seconds, 2),
            "scan_only_seconds": round(scan_only_seconds, 2),
            "scrape_seconds_estimate": round(scrape_seconds, 2),
            "folders_done": done,
            "folders_total": st.get("total"),
            "success": st.get("success"),
            "failed": st.get("failed"),
            "skipped": st.get("skipped"),
            "status": st.get("status"),
            "per_library_concurrency": st.get("per_library_concurrency"),
            "global_concurrency": st.get("global_concurrency"),
            "folders_per_minute": round(fpm, 2),
            "rss_mb_after": snap["rss_mb"],
            "scanned": scanned,
        })
        print(f"  采样 {i:02d}: 扫描请求 {total_seconds:.1f}s（纯扫描 {scan_only_seconds:.1f}s）"
              f" 完成 {done}/{st.get('total')} 成功={st.get('success')} 失败={st.get('failed')} "
              f"→ {fpm:.1f} 文件夹/分钟", flush=True)

    result = {
        "metric": "scrape_throughput_folders_per_minute",
        "baseline_commit": BASELINE_COMMIT,
        "root": args.root,
        "scraper": args.scraper,
        "concurrency_ceiling": args.concurrency,
        "network": "A7 回放（fixtures/upstream），禁止真实网络",
        "note": "纯扫描耗时用同语料 scraper=none 单独量一次并从总耗时中扣减；"
                "成功/失败分开报，不把 failed 当成功",
        "samples": [round(v, 2) for v in folders_per_min],
        "stats": pb.summarize(folders_per_min),
        "rows": rows,
    }
    Path(args.out).parent.mkdir(parents=True, exist_ok=True)
    Path(args.out).write_text(json.dumps(result, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(result["stats"], ensure_ascii=False, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
