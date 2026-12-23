#!/usr/bin/env python3.11
"""A8 · 频率配对后的"扫描对读延迟的真实干扰"

## 为什么需要这个脚本

`perf_scan_bench.py --mode during` 测出来"扫描期间读延迟（p50 5.2 ms）比空闲（8.6 ms）更低"。
`perf_dvfs_control.py` 证明这是 **macOS DVFS** 的结果：空闲时 CPU 降频，只要有一个线程在烧
CPU，频率就被拉高（p50 8.59 → 4.53 ms，一个 burner 就够，再多也不再变）。
所以"扫描期间"的低延迟里，绝大部分是**被扫描自己抬起来的频率**，不是扫描的功劳也不是损失。

要回答"扫描到底让读慢了多少"，必须做**频率配对**：

| 组 | 说明 |
|---|---|
| **C. 频率配对对照** | 空闲 + 1 个 `yes` 烧 CPU（刚好把频率拉到高频，不做任何 I/O / GIL 竞争） |
| **D. 扫描期间** | 真正的 1 万文件扫描（`scan_media` 在 `asyncio.to_thread` 里，另外还有 10000 次 upsert） |

`D − C` 才是"扫描对读路径的净干扰"，因为它扣掉了频率这一项。

## 实现上的两个坑（都踩过）

1. 必须在**同一进程**里先扫一遍把库填满（10000 行），否则扫描早期的 `/api/movies`
   返回 23 字节的空列表，延迟被人为压低。
2. 必须 `library_settings.scraper = "none"`，否则扫描结束后 `auto` 刮削会启动，
   把"扫描期"变成"刮削期"（实测那一段 p50 是 27 ms 量级）。

用法：

    python3.11 tools/golden/perf_scan_interference.py --repeat 5 --port 29010
"""

from __future__ import annotations

import argparse
import asyncio
import json
import subprocess
import sys
import time
import urllib.parse
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))
import perf_bench as pb  # noqa: E402

BASELINE_COMMIT = pb.BASELINE_COMMIT


def _loadavg() -> list[float]:
    try:
        import os
        return [round(x, 2) for x in os.getloadavg()]
    except OSError:
        return []


async def _drive_window(base: str, headers: dict[str, str], rps: float, concurrency: int,
                        seconds: float) -> dict[str, Any]:
    """固定时长窗口（用于频率配对对照 C）。"""
    import httpx

    interval = 1.0 / rps
    lat: list[float] = []
    started = time.perf_counter()
    next_at = started
    async with httpx.AsyncClient(timeout=120.0,
                                 limits=httpx.Limits(max_connections=concurrency + 8)) as client:
        while time.perf_counter() - started < seconds:
            now = time.perf_counter()
            if now >= next_at:
                next_at += interval
                t0 = time.perf_counter()
                resp = await client.get(f"{base}/api/movies?limit=50", headers=headers)
                await resp.aread()
                lat.append((time.perf_counter() - t0) * 1000.0)
            await asyncio.sleep(0.002)
    window = time.perf_counter() - started
    return {
        "n": len(lat),
        "p50": round(pb.pct(lat, 0.50), 2),
        "p95": round(pb.pct(lat, 0.95), 2),
        "max": round(max(lat), 1) if lat else 0.0,
        "rps": round(len(lat) / window, 2),
        "window_seconds": round(window, 2),
        "loadavg": _loadavg(),
    }


async def _drive_until_scan_done(base: str, headers: dict[str, str], root: str,
                                 rps: float, concurrency: int) -> dict[str, Any]:
    """扫描窗口（组 D）：从发出 /api/scan 到它返回（含 scan_media + 10000 次 upsert）。"""
    import httpx

    interval = 1.0 / rps
    lat: list[float] = []
    async with httpx.AsyncClient(timeout=900.0,
                                 limits=httpx.Limits(max_connections=concurrency + 8)) as client:
        scan = asyncio.create_task(
            client.get(f"{base}/api/scan?media_root={urllib.parse.quote(root)}",
                       headers=headers, timeout=900.0))
        await asyncio.sleep(0.2)
        started = time.perf_counter()
        next_at = time.perf_counter()
        while not scan.done():
            now = time.perf_counter()
            if now >= next_at:
                next_at += interval
                t0 = time.perf_counter()
                resp = await client.get(f"{base}/api/movies?limit=50", headers=headers)
                await resp.aread()
                lat.append((time.perf_counter() - t0) * 1000.0)
            await asyncio.sleep(0.002)
        resp = await scan
        await resp.aread()
        window = time.perf_counter() - started
        body = resp.json() if resp.status_code == 200 else {}
    return {
        "n": len(lat),
        "p50": round(pb.pct(lat, 0.50), 2),
        "p95": round(pb.pct(lat, 0.95), 2),
        "max": round(max(lat), 1) if lat else 0.0,
        "rps": round(len(lat) / window, 2),
        "window_seconds": round(window, 2),
        "scan_status": resp.status_code,
        "scan_total": body.get("total"),
        "loadavg": _loadavg(),
    }


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(description="A8 频率配对后的扫描干扰")
    p.add_argument("--backend-dir", default=str(pb.python_source.root() / "backend"))
    p.add_argument("--media-root", default="/tmp/a8-corpus/10k")
    p.add_argument("--root", default="/tmp/a8-corpus/10k/Library")
    p.add_argument("--python", default=sys.executable)
    p.add_argument("--port", type=int, default=29010)
    p.add_argument("--user", default="a8perf")
    p.add_argument("--password", default="a8perf-pass-2026")
    p.add_argument("--rps", type=float, default=50.0)
    p.add_argument("--concurrency", type=int, default=32)
    p.add_argument("--repeat", type=int, default=5)
    p.add_argument("--window", type=float, default=20.0, help="对照 C 的窗口时长")
    p.add_argument("--burners", type=int, default=1, help="频率配对用的 yes 进程数（1 就够拉满频率）")
    p.add_argument("--log-dir", default="/tmp/a8-logs")
    p.add_argument("--out", default="/tmp/a8-results/scan-interference.json")
    args = p.parse_args(argv)

    Path(args.log_dir).mkdir(parents=True, exist_ok=True)
    headers = pb._auth_header(args.user, args.password)
    base = f"http://127.0.0.1:{args.port}"
    rows: list[dict[str, Any]] = []

    for i in range(args.repeat):
        data_dir = Path(f"/tmp/a8-data-interf-{i}")
        if data_dir.exists():
            import shutil
            shutil.rmtree(data_dir)
        data_dir.mkdir(parents=True, exist_ok=True)
        env = pb._base_env(str(data_dir), args.media_root, args.user, args.password)
        env["MT_NET_OFFLINE"] = "1"
        proc = pb.spawn_server(args.python, Path(args.backend_dir).resolve(), args.port, env,
                               Path(args.log_dir) / f"interf-{i:02d}.log", replay=True)
        if pb.wait_health(args.port, time.perf_counter() + 120) is None:
            pb.kill_server(proc)
            rows.append({"run": i, "ok": False, "reason": "health timeout"})
            continue

        import httpx

        with httpx.Client(timeout=900) as c:
            # 顺序不能反：先 scraper=none，再扫（见脚本 docstring 第 2 条）
            c.post(f"{base}/api/library-settings", headers=headers,
                   json={"media_root": args.root, "scraper": "none", "enabled": 1})
            # 填满库（第一次冷扫描），此后所有测量都在"库已满"的同一进程里
            t0 = time.perf_counter()
            pre = c.get(f"{base}/api/scan?media_root={urllib.parse.quote(args.root)}",
                        headers=headers, timeout=900)
            pre_seconds = round(time.perf_counter() - t0, 2)
            pre_total = (pre.json() or {}).get("total")

        async def session() -> dict[str, Any]:
            out: dict[str, Any] = {}
            # A：纯空闲（不配对）—— 报告里作为"空闲基线"引用
            out["a_idle"] = await _drive_window(base, headers, args.rps, args.concurrency, args.window)
            # C：频率配对对照（1 个 yes 拉满频率，不做 I/O）
            burn = [subprocess.Popen(["yes"], stdout=subprocess.DEVNULL,
                                     stderr=subprocess.DEVNULL) for _ in range(args.burners)]
            await asyncio.sleep(2.5)
            out["c_freq_matched"] = await _drive_window(base, headers, args.rps,
                                                        args.concurrency, args.window)
            for b in burn:
                b.kill()
            await asyncio.sleep(3)
            # D：真正的扫描期间
            out["d_during_scan"] = await _drive_until_scan_done(base, headers, args.root,
                                                                args.rps, args.concurrency)
            # E：扫描结束后回到空闲，确认可逆
            await asyncio.sleep(2)
            out["e_idle_after"] = await _drive_window(base, headers, args.rps,
                                                      args.concurrency, args.window)
            return out

        data = asyncio.run(session())
        snap = pb.snapshot(proc.pid)
        pb.kill_server(proc)
        c_p50 = data["c_freq_matched"]["p50"]
        d_p50 = data["d_during_scan"]["p50"]
        rows.append({
            "run": i, "ok": True, "pre_scan_seconds": pre_seconds, "pre_scan_total": pre_total,
            "rss_mb_after": snap["rss_mb"], **data,
            "delta_p50_ms": round(d_p50 - c_p50, 2),
            "delta_p95_ms": round(data["d_during_scan"]["p95"] - data["c_freq_matched"]["p95"], 2),
            "ratio_p50": round(d_p50 / c_p50, 2) if c_p50 else None,
        })
        print(f"  采样 {i:02d}: 空闲 {data['a_idle']['p50']:.2f}ms | "
              f"频率配对 {c_p50:.2f}ms | 扫描期 {d_p50:.2f}ms | "
              f"净干扰 +{d_p50 - c_p50:.2f}ms (p95 {data['c_freq_matched']['p95']:.2f}→"
              f"{data['d_during_scan']['p95']:.2f}) | 扫 {data['d_during_scan']['window_seconds']}s",
              flush=True)
        time.sleep(1)

    ok = [r for r in rows if r.get("ok")]
    def col(fn) -> list[float]:
        return [fn(r) for r in ok]

    result = {
        "metric": "scan_interference_frequency_matched",
        "baseline_commit": BASELINE_COMMIT,
        "note": ("C=空闲+1 个 yes（只拉频率，不做 I/O）；D=1 万文件扫描期间。"
                 "D-C 是扣掉 DVFS 之后扫描对读路径的净干扰"),
        "rps": args.rps,
        "a_idle_p50": {"values": col(lambda r: r["a_idle"]["p50"]),
                       "stats": pb.summarize(col(lambda r: r["a_idle"]["p50"]))},
        "c_freq_matched_p50": {"values": col(lambda r: r["c_freq_matched"]["p50"]),
                               "stats": pb.summarize(col(lambda r: r["c_freq_matched"]["p50"]))},
        "d_during_scan_p50": {"values": col(lambda r: r["d_during_scan"]["p50"]),
                              "stats": pb.summarize(col(lambda r: r["d_during_scan"]["p50"]))},
        "c_freq_matched_p95": {"values": col(lambda r: r["c_freq_matched"]["p95"]),
                               "stats": pb.summarize(col(lambda r: r["c_freq_matched"]["p95"]))},
        "d_during_scan_p95": {"values": col(lambda r: r["d_during_scan"]["p95"]),
                              "stats": pb.summarize(col(lambda r: r["d_during_scan"]["p95"]))},
        "delta_p50_ms": {"values": col(lambda r: r["delta_p50_ms"]),
                         "stats": pb.summarize(col(lambda r: r["delta_p50_ms"]))},
        "delta_p95_ms": {"values": col(lambda r: r["delta_p95_ms"]),
                         "stats": pb.summarize(col(lambda r: r["delta_p95_ms"]))},
        "ratio_p50": {"values": col(lambda r: r["ratio_p50"]),
                      "stats": pb.summarize(col(lambda r: r["ratio_p50"]))},
        "scan_seconds": {"values": col(lambda r: r["d_during_scan"]["window_seconds"]),
                         "stats": pb.summarize(col(lambda r: r["d_during_scan"]["window_seconds"]))},
        "rows": rows,
    }
    Path(args.out).parent.mkdir(parents=True, exist_ok=True)
    Path(args.out).write_text(json.dumps(result, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(json.dumps({k: round(result[k]["stats"]["median"], 2) for k in
                      ("a_idle_p50", "c_freq_matched_p50", "d_during_scan_p50",
                       "delta_p50_ms", "delta_p95_ms", "ratio_p50")},
                     ensure_ascii=False, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
