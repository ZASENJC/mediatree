#!/usr/bin/env python3.11
"""A8 · 对照实验：为什么"扫描期间读延迟"比"空闲"还低

测量指标 4 时出现了一个反直觉结果：扫描进行中 `/api/movies` 的 p50（5.2 ms）比完全不扫描时
（8.6 ms）**更低**。这不是"扫描让读更快"，而是 macOS 的 DVFS（动态电压频率）在起作用：
空闲时 CPU 降频，单请求的服务端处理跑在低频上；一旦有线程在烧 CPU，频率被拉高，
同样的工作量耗时变短。

本脚本用两组独立对照证明这一点（不依赖任何后端代码改动）：

1. **CPU 频率**：空闲 → 起 6 个 `yes` 烧 CPU → 再测 → 杀掉 → 再测。
   如果"烧 CPU 后读更快"，就证明是频率/调度效应，不是"扫描释放了 GIL"之类。
2. **App Nap**：macOS 会给"用户没在看"的进程降优先级。用 `caffeinate -dimsu -w <pid>`
   抑制 App Nap 后重测，用于排除另一种解释。

结论要写进 baseline.md：**任何跨实现的读延迟对比，都必须在同一频率状态下测**，
否则 8.6 → 5.2 这种"改善"会被误记为实现方的功劳。

用法：

    python3.11 tools/golden/perf_dvfs_control.py --port 28970
"""

from __future__ import annotations

import argparse
import asyncio
import json
import os
import subprocess
import sys
import time
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))
import perf_bench as pb  # noqa: E402

BASELINE_COMMIT = pb.BASELINE_COMMIT


async def window(base: str, headers: dict[str, str], seconds: float, rps: float) -> dict[str, Any]:
    import httpx

    interval = 1.0 / rps
    lat: list[float] = []
    started = time.perf_counter()
    next_at = started
    async with httpx.AsyncClient(timeout=120.0,
                                 limits=httpx.Limits(max_connections=48)) as client:
        while time.perf_counter() - started < seconds:
            now = time.perf_counter()
            if now >= next_at:
                next_at += interval
                t0 = time.perf_counter()
                resp = await client.get(f"{base}/api/movies?limit=50", headers=headers)
                await resp.aread()
                lat.append((time.perf_counter() - t0) * 1000.0)
            await asyncio.sleep(0.002)
    window_s = time.perf_counter() - started
    lat.sort()
    return {
        "n": len(lat),
        "p50": round(pb.pct(lat, 0.50), 2),
        "p95": round(pb.pct(lat, 0.95), 2),
        "max": round(lat[-1], 2) if lat else 0.0,
        "rps": round(len(lat) / window_s, 2),
    }


def _burners(count: int) -> list[subprocess.Popen]:
    return [subprocess.Popen(["yes"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            for _ in range(count)]


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(description="A8 DVFS / App Nap 对照实验")
    p.add_argument("--backend-dir", default=str(pb.python_source.root() / "backend"))
    p.add_argument("--media-root", default="/tmp/a8-corpus/10k")
    p.add_argument("--root", default="/tmp/a8-corpus/10k/Library")
    p.add_argument("--python", default=sys.executable)
    p.add_argument("--port", type=int, default=28970)
    p.add_argument("--user", default="a8perf")
    p.add_argument("--password", default="a8perf-pass-2026")
    p.add_argument("--rps", type=float, default=50.0)
    p.add_argument("--window", type=float, default=12.0, help="每组持续时间（秒）")
    p.add_argument("--burners", type=int, default=6)
    p.add_argument("--repeat", type=int, default=3)
    p.add_argument("--log-dir", default="/tmp/a8-logs")
    p.add_argument("--out", default="/tmp/a8-results/dvfs.json")
    args = p.parse_args(argv)

    Path(args.log_dir).mkdir(parents=True, exist_ok=True)
    headers = pb._auth_header(args.user, args.password)
    base = f"http://127.0.0.1:{args.port}"
    env = pb._base_env("/tmp/a8-data-dvfs", args.media_root, args.user, args.password)
    env["MT_NET_OFFLINE"] = "1"
    proc = pb.spawn_server(args.python, Path(args.backend_dir).resolve(), args.port, env,
                           Path(args.log_dir) / "dvfs.log", replay=True)
    if pb.wait_health(args.port, time.perf_counter() + 120) is None:
        pb.kill_server(proc)
        print("dvfs-control: 服务未就绪", file=sys.stderr)
        return 2

    import httpx

    with httpx.Client(timeout=900) as c:
        c.post(f"{base}/api/library-settings", headers=headers,
               json={"media_root": args.root, "scraper": "none", "enabled": 1})
        c.get(f"{base}/api/scan?media_root={args.root}", headers=headers, timeout=900)

    async def session() -> dict[str, Any]:
        out: dict[str, Any] = {"groups": []}
        for i in range(args.repeat):
            # 1) 空闲
            out["groups"].append({"round": i, "kind": "idle",
                                  **await window(base, headers, args.window, args.rps)})
            # 2) 烧 CPU
            burn = _burners(args.burners)
            await asyncio.sleep(2)
            out["groups"].append({"round": i, "kind": f"idle+{args.burners}cpu",
                                  **await window(base, headers, args.window, args.rps)})
            for b in burn:
                b.kill()
            await asyncio.sleep(3)
            # 3) 关掉后回到空闲（证明可逆）
            out["groups"].append({"round": i, "kind": "idle-again",
                                  **await window(base, headers, args.window, args.rps)})
            # 4) 抑制 App Nap
            caff = subprocess.Popen(["caffeinate", "-dimsu", "-w", str(os.getpid())],
                                    stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            await asyncio.sleep(2)
            out["groups"].append({"round": i, "kind": "idle+caffeinate",
                                  **await window(base, headers, args.window, args.rps)})
            caff.kill()
            await asyncio.sleep(1)
        return out

    data = asyncio.run(session())
    pb.kill_server(proc)

    summary: dict[str, dict[str, float]] = {}
    for kind in sorted({g["kind"] for g in data["groups"]}):
        rows = [g for g in data["groups"] if g["kind"] == kind]
        summary[kind] = pb.summarize([r["p50"] for r in rows])
    result = {
        "metric": "dvfs_control",
        "baseline_commit": BASELINE_COMMIT,
        "note": ("空闲 → 烧 6 个 yes → 再空闲 → caffeinate；每组 50 rps 打 /api/movies?limit=50。"
                 "若'烧 CPU 后更快'，说明差异来自 CPU 频率而不是后端行为。"),
        "rps": args.rps,
        "window_seconds": args.window,
        "summary_p50": summary,
        "groups": data["groups"],
    }
    Path(args.out).parent.mkdir(parents=True, exist_ok=True)
    Path(args.out).write_text(json.dumps(result, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    for g in data["groups"]:
        print(f"  round {g['round']} {g['kind']:18} p50={g['p50']:6.2f}ms "
              f"p95={g['p95']:6.2f}ms n={g['n']} rps={g['rps']}")
    print(json.dumps({k: {"median_p50": round(v["median"], 2)} for k, v in summary.items()},
                     ensure_ascii=False, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
