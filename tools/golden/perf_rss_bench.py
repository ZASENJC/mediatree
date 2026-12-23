#!/usr/bin/env python3.11
"""A8 · 常驻内存（空闲 5 分钟后，统计所有进程 RSS 之和）

08-verification.md §5 的口径是"空闲 5 分钟后，统计所有进程的 RSS 之和"。这里的"所有进程"
= 服务主进程 + 它的全部子孙进程（uvicorn worker、ffmpeg、watcher 的子进程等）。
Python 版是单进程 asyncio + `asyncio.to_thread` 线程池，通常只有 1 个 OS 进程；
Rust 版是多进程，所以"进程数"必须一起报，否则 RSS 对比会失真。

每一轮采样：

1. 全新 `data_dir`，起服务；
2. 把 1 万文件夹具扫进数据库（这样 RSS 包含真实的 SQLite page cache 与扫描后的状态）；
3. 空闲 `--idle` 秒（默认 300）；
4. 采样主进程 + 子孙进程的 RSS / 线程数 / 进程数；
5. 关服务。

用法：

    python3.11 tools/golden/perf_rss_bench.py --repeat 5 --idle 300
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


async def _scan(client, base: str, root: str, headers: dict[str, str]) -> dict[str, Any]:
    t0 = time.perf_counter()
    resp = await client.get(f"{base}/api/scan?media_root={urllib.parse.quote(root)}",
                            headers=headers, timeout=900.0)
    await resp.aread()
    body = resp.json() if resp.status_code == 200 else {}
    return {"seconds": round(time.perf_counter() - t0, 2), "total": body.get("total"),
            "status": resp.status_code}


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(description="A8 常驻内存（空闲 5 分钟）")
    p.add_argument("--backend-dir", default=str(pb.python_source.root() / "backend"))
    p.add_argument("--media-root", default="/tmp/a8-corpus/10k")
    p.add_argument("--root", default="/tmp/a8-corpus/10k/Library")
    p.add_argument("--python", default=sys.executable)
    p.add_argument("--port", type=int, default=28360)
    p.add_argument("--user", default="a8perf")
    p.add_argument("--password", default="a8perf-pass-2026")
    p.add_argument("--repeat", type=int, default=5)
    p.add_argument("--idle", type=float, default=300.0)
    p.add_argument("--watcher", choices=["on", "off"], default="on",
                   help="文件监视线程同样吃内存，默认按生产行为打开")
    p.add_argument("--log-dir", default="/tmp/a8-logs")
    p.add_argument("--data-base", default="/tmp/a8-data-rss")
    p.add_argument("--out", default="/tmp/a8-results/rss.json")
    args = p.parse_args(argv)

    Path(args.log_dir).mkdir(parents=True, exist_ok=True)
    headers = pb._auth_header(args.user, args.password)
    base = f"http://127.0.0.1:{args.port}"
    samples: list[float] = []
    rows: list[dict] = []

    for i in range(args.repeat):
        data_dir = Path(f"{args.data_base}-{i}")
        if data_dir.exists():
            shutil.rmtree(data_dir)
        data_dir.mkdir(parents=True, exist_ok=True)
        env = pb._base_env(str(data_dir), args.media_root, args.user, args.password,
                           {"FILE_WATCHER_ENABLED": "true" if args.watcher == "on" else "false"})
        # 用回放服务器启动：即使哪一步漏设了 scraper=none，也不可能真实联网（红线 13）
        env["MT_NET_OFFLINE"] = "1"
        proc = pb.spawn_server(args.python, Path(args.backend_dir).resolve(), args.port, env,
                               Path(args.log_dir) / f"rss-{i:02d}.log", replay=True)
        if pb.wait_health(args.port, time.perf_counter() + 120) is None:
            pb.kill_server(proc)
            rows.append({"run": i, "ok": False, "reason": "health timeout"})
            continue

        async def session() -> dict[str, Any]:
            import httpx

            # **先把刮削器设成 none 再扫描**：否则默认的 auto 会在扫描后立刻尝试真实网络
            # （红线 13）。这一步的顺序在第一版里写反过，日志里能直接看到 Bangumi 请求。
            with httpx.Client(timeout=30) as c:
                c.post(f"{base}/api/library-settings", headers=headers,
                       json={"media_root": args.root, "scraper": "none", "enabled": 1})
            async with httpx.AsyncClient(timeout=900.0) as client:
                scan = await _scan(client, base, args.root, headers)
            return {"scan": scan}

        data = asyncio.run(session())
        snap_post_scan = pb.snapshot(proc.pid)
        print(f"  采样 {i:02d}: 已扫描 {data['scan']['total']} 行，"
              f"扫完 RSS={snap_post_scan['rss_mb']} MB，空闲 {args.idle:.0f}s…", flush=True)
        time.sleep(args.idle)
        snap = pb.snapshot(proc.pid)
        # 再采一次，取两次中较大者（避免恰好落在 gc 之后）
        time.sleep(2)
        snap2 = pb.snapshot(proc.pid)
        if snap2["rss_mb"] > snap["rss_mb"]:
            snap = snap2
        pb.kill_server(proc)
        samples.append(snap["rss_mb"])
        rows.append({
            "run": i, "ok": True,
            "rss_mb": snap["rss_mb"], "threads": snap["threads"],
            "procs": snap["procs"], "per_proc": snap["per_proc"],
            "rss_mb_after_scan": snap_post_scan["rss_mb"],
            "threads_after_scan": snap_post_scan["threads"],
            "scan": data["scan"],
        })
        print(f"  采样 {i:02d}: RSS={snap['rss_mb']} MB  threads={snap['threads']} "
              f"procs={snap['procs']}", flush=True)

    result = {
        "metric": "resident_rss_after_idle",
        "baseline_commit": BASELINE_COMMIT,
        "idle_seconds": args.idle,
        "watcher": args.watcher,
        "note": "RSS = 主进程 + 全部子孙进程；扫描 1 万行后再空闲，包含 SQLite page cache",
        "samples": samples,
        "stats": pb.summarize(samples),
        "rows": rows,
    }
    Path(args.out).parent.mkdir(parents=True, exist_ok=True)
    Path(args.out).write_text(json.dumps(result, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(result["stats"], ensure_ascii=False, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
