#!/usr/bin/env python3.11
"""A8 · 转码并发（10 路，统计 CPU / 线程数 / RSS）

口径：

- 10 路并发 `GET /api/stream/{id}?transcode=full&start=N`，持续 `--hold` 秒
  （每路拿到 `--hold` 秒的数据量后主动断开），符合 08 §4.4 "10 路并发转码" 的场景。
- 采样对象是**整棵进程树**：uvicorn 主进程 + 每个转码请求派生的 `ffmpeg` 子进程。
- 指标：RSS 峰值、OS 线程数峰值、ffmpeg 子进程数峰值、CPU 时间（用户+系统）增量，
  以及"每路转码占用的 OS 线程数"（Rust 版是否真的省线程，就看这一项）。
- 转码源用 A4 夹具里带 AC3 的文件（`?transcode=full` 会走 libx264 分支），
  时长短（2 秒），所以每路会在很短时间内跑完；为了让 10 路同时在线，
  每路都用不同的 `start` 值，并循环重连直到 `--hold` 秒用满。

用法：

    python3.11 tools/golden/perf_transcode_bench.py --repeat 5 --streams 10 --hold 20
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


def _cpu_total(pid: int) -> float:
    """整棵进程树的累计 CPU 秒（用户 + 系统）。"""
    total = 0.0
    for p in [pid] + pb.children_of(pid):
        try:
            import subprocess

            out = subprocess.run(["ps", "-o", "time=", "-p", str(p)],
                                 capture_output=True, text=True, timeout=10, check=False).stdout.strip()
        except Exception:
            continue
        if out:
            total += pb._parse_ps_time(out.split()[0])
    return total


async def _one_stream(client, base: str, headers: dict[str, str], movie_id: int,
                     mode: str, hold: float, offset: int) -> dict[str, Any]:
    """单路转码：循环重连直到 hold 秒用满，统计读到的字节数。"""
    started = time.perf_counter()
    total = 0
    rounds = 0
    errors = []
    while time.perf_counter() - started < hold:
        rounds += 1
        start = offset + rounds * 0.5
        url = f"{base}/api/stream/{movie_id}?transcode={mode}&start={start:.2f}"
        try:
            async with client.stream("GET", url, headers=headers) as resp:
                async for chunk in resp.aiter_bytes():
                    total += len(chunk)
                    if time.perf_counter() - started >= hold:
                        break
        except Exception as exc:
            errors.append(f"{type(exc).__name__}: {exc}")
            break
    return {"movie_id": movie_id, "bytes": total, "rounds": rounds,
            "seconds": round(time.perf_counter() - started, 2), "errors": errors[:2]}


async def session(base: str, headers: dict[str, str], pid: int, movie_ids: list[int],
                  streams: int, mode: str, hold: float, interval: float) -> dict[str, Any]:
    import httpx

    peak = {"rss_mb": 0.0, "threads": 0, "ffmpeg": 0, "procs": 0}
    series: list[dict[str, Any]] = []
    stop = asyncio.Event()

    async def sampler() -> None:
        while not stop.is_set():
            snap = pb.snapshot(pid)
            peak["rss_mb"] = max(peak["rss_mb"], snap["rss_mb"])
            peak["threads"] = max(peak["threads"], snap["threads"])
            peak["ffmpeg"] = max(peak["ffmpeg"], snap["ffmpeg_procs"])
            peak["procs"] = max(peak["procs"], snap["procs"])
            series.append({"t": round(time.perf_counter() - t0, 2),
                           "rss_mb": snap["rss_mb"], "threads": snap["threads"],
                           "ffmpeg": snap["ffmpeg_procs"], "cpu_s": round(_cpu_total(pid), 2)})
            await asyncio.sleep(interval)

    t0 = time.perf_counter()
    cpu_before = _cpu_total(pid)
    sampler_task = asyncio.create_task(sampler())
    limits = httpx.Limits(max_connections=streams + 8, max_keepalive_connections=streams + 8)
    async with httpx.AsyncClient(timeout=None, limits=limits) as client:
        tasks = [asyncio.create_task(_one_stream(client, base, headers,
                                                 movie_ids[i % len(movie_ids)], mode, hold, i))
                 for i in range(streams)]
        results = await asyncio.gather(*tasks, return_exceptions=True)
    cpu_after = _cpu_total(pid)
    stop.set()
    await sampler_task
    elapsed = time.perf_counter() - t0
    ok = [r for r in results if isinstance(r, dict)]
    return {
        "elapsed_s": round(elapsed, 2),
        "streams": streams,
        "mode": mode,
        "hold_seconds": hold,
        "ok_streams": len(ok),
        "errors": [f"{type(r).__name__}: {r}" for r in results if not isinstance(r, dict)][:3],
        "total_bytes": sum(r["bytes"] for r in ok),
        "peak": peak,
        "cpu_seconds_delta": round(max(cpu_after - cpu_before, 0.0), 2),
        "cpu_cores_used": round(max(cpu_after - cpu_before, 0.0) / elapsed, 2) if elapsed else 0.0,
        "threads_per_stream_peak": round(peak["threads"] / streams, 2),
        "sample_count": len(series),
        "series": series,
    }


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(description="A8 转码并发")
    p.add_argument("--media-root", default="/tmp/a8-corpus/transcode",
                   help="MEDIA_ROOT（其一级子目录才是 media_root）")
    p.add_argument("--root", default="/tmp/a8-corpus/transcode/Library",
                   help="被扫描 / 取片子的 media_root")
    p.add_argument("--backend-dir", default=str(pb.python_source.root() / "backend"))
    p.add_argument("--python", default=sys.executable)
    p.add_argument("--port", type=int, default=28400)
    p.add_argument("--user", default="a8perf")
    p.add_argument("--password", default="a8perf-pass-2026")
    p.add_argument("--repeat", type=int, default=5)
    p.add_argument("--streams", type=int, default=10)
    p.add_argument("--mode", default="full", choices=["full", "audio"])
    p.add_argument("--hold", type=float, default=20.0)
    p.add_argument("--sample-interval", type=float, default=0.5)
    p.add_argument("--log-dir", default="/tmp/a8-logs")
    p.add_argument("--data-base", default="/tmp/a8-data-transcode")
    p.add_argument("--out", default="/tmp/a8-results/transcode.json")
    args = p.parse_args(argv)

    Path(args.log_dir).mkdir(parents=True, exist_ok=True)
    headers = pb._auth_header(args.user, args.password)
    base = f"http://127.0.0.1:{args.port}"
    rows: list[dict] = []
    rss_samples: list[float] = []
    thread_samples: list[float] = []
    ffmpeg_samples: list[float] = []

    for i in range(args.repeat):
        data_dir = Path(f"{args.data_base}-{i}")
        if data_dir.exists():
            shutil.rmtree(data_dir)
        data_dir.mkdir(parents=True, exist_ok=True)
        env = pb._base_env(str(data_dir), args.media_root, args.user, args.password)
        env["MT_NET_OFFLINE"] = "1"
        # 回放服务器：转码项本身不联网，但扫描阶段可能触发刮削，必须堵死（红线 13）
        proc = pb.spawn_server(args.python, Path(args.backend_dir).resolve(), args.port, env,
                               Path(args.log_dir) / f"transcode-{i:02d}.log", replay=True)
        if pb.wait_health(args.port, time.perf_counter() + 120) is None:
            pb.kill_server(proc)
            rows.append({"run": i, "ok": False, "reason": "health timeout"})
            continue

        import httpx

        with httpx.Client(timeout=180) as c:
            c.post(f"{base}/api/library-settings", headers=headers,
                   json={"media_root": args.root, "scraper": "none", "enabled": 1})
            r = c.get(f"{base}/api/scan?media_root={urllib.parse.quote(args.root)}", headers=headers)
            time.sleep(1)
            movies = c.get(f"{base}/api/movies?limit=200", headers=headers).json().get("movies") or []
        movie_ids = [m["id"] for m in movies]
        if not movie_ids:
            pb.kill_server(proc)
            rows.append({"run": i, "ok": False, "reason": "no movies", "scan": r.status_code})
            continue

        data = asyncio.run(session(base, headers, proc.pid, movie_ids, args.streams,
                                   args.mode, args.hold, args.sample_interval))
        pb.kill_server(proc)
        rss_samples.append(data["peak"]["rss_mb"])
        thread_samples.append(data["peak"]["threads"])
        ffmpeg_samples.append(data["peak"]["ffmpeg"])
        rows.append({"run": i, "ok": True, "movie_count": len(movie_ids), **data})
        print(f"  采样 {i:02d}: 10 路 {data['ok_streams']}/10 成功 "
              f"RSS峰={data['peak']['rss_mb']}MB 线程峰={data['peak']['threads']} "
              f"ffmpeg峰={data['peak']['ffmpeg']} CPU={data['cpu_cores_used']}核 "
              f"字节={data['total_bytes']}", flush=True)
        time.sleep(2)

    result = {
        "metric": "transcode_concurrency_10",
        "baseline_commit": BASELINE_COMMIT,
        "media_root": args.media_root,
        "mode": args.mode,
        "note": "RSS/线程数/ffmpeg 子进程数都按整棵进程树统计，峰值为采样期间最大值",
        "rss_mb": {"values": rss_samples, "stats": pb.summarize(rss_samples)},
        "threads": {"values": thread_samples, "stats": pb.summarize(thread_samples)},
        "ffmpeg_procs": {"values": ffmpeg_samples, "stats": pb.summarize(ffmpeg_samples)},
        "rows": rows,
    }
    Path(args.out).parent.mkdir(parents=True, exist_ok=True)
    Path(args.out).write_text(json.dumps(result, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(json.dumps({"rss": result["rss_mb"]["stats"], "threads": result["threads"]["stats"]},
                     ensure_ascii=False, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
