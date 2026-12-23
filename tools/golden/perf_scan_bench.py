#!/usr/bin/env python3.11
"""A8 · 扫描耗时 + "扫描期间的读延迟"（分批、可重复）

对应 08-verification.md §5 的两项指标：

1. **扫描耗时**（A4 夹具的 1 万文件版本，冷缓存 / 热缓存各一次）
2. **扫描期间的读延迟**（扫描进行中，对 `/api/movies` 施加 50 rps，测 p50 / p95）

口径（写死在这里，避免事后换算法）：

- **冷缓存扫描**：全新进程 + 全新空 `data_dir`（`movies` 表为 0 行）下的第一次
  `GET /api/scan`。包含 `scan_media()`（os.walk 与每文件夹的 cover / nfo / 字幕探测）、
  10000 次 `upsert_movie()`、`cleanup_deleted_files()`；`library_settings.scraper` 被设为
  `none`，所以**不含刮削**。计时从 HTTP 请求发出到响应体收完，与浏览器触发扫描等价。
- **热缓存扫描**：同一进程、同一 `data_dir`（已有 10000 行）、页缓存已被上一次扫描填满，
  再次 `GET /api/scan`。Python 侧的 `_external_audio_cache` 也会命中，这一点与"用户点了
  第二次扫描"的真实情况一致，如实标注。
- 冷扫描的"冷"只做到"新进程 + 空数据库"：macOS 清页缓存需要 root
  （`purge` → `Operation not permitted`），这点在报告里写明。
- **扫描期间的读延迟**：`--mode during` 只做这一项——起一个 `/api/scan`，
  在 `/api/scan/status` 处于 scanning 的时间窗内按目标 rps 发 `/api/movies?limit=50`；
  窗口结束即停止采样，**只统计窗口内完成的请求**。
- **空闲基线**：`--mode idle` 在服务空闲时用同样参数打同一接口，作为解释差值的对照。

三种模式分开跑，是为了让每一项都能独立重复 ≥5 次而不互相拖时间：

    python3.11 tools/golden/perf_scan_bench.py --mode scan --repeat 5
    python3.11 tools/golden/perf_scan_bench.py --mode during --repeat 5
    python3.11 tools/golden/perf_scan_bench.py --mode idle --repeat 5
"""

from __future__ import annotations

import argparse
import asyncio
import json
import os
import shutil
import sys
import time
import urllib.parse
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))
import perf_bench as pb  # noqa: E402

BASELINE_COMMIT = pb.BASELINE_COMMIT


def _loadavg() -> list[float]:
    """1/5/15 分钟 load average（macOS/Linux 通用）。"""
    try:
        return [round(x, 2) for x in os.getloadavg()]
    except OSError:
        return []


def _api(base: str, path: str) -> str:
    return f"{base}{path}"


def _setup_library(base: str, root: str, headers: dict[str, str], scraper: str) -> dict:
    import httpx

    with httpx.Client(timeout=30) as c:
        resp = c.post(f"{base}/api/library-settings", headers=headers,
                      json={"media_root": root, "scraper": scraper, "enabled": 1})
        return {"status": resp.status_code, "body": resp.text[:200]}


async def _scan_once(client, base: str, root: str, headers: dict[str, str]) -> dict[str, Any]:
    t0 = time.perf_counter()
    resp = await client.get(_api(base, f"/api/scan?media_root={urllib.parse.quote(root)}"),
                            headers=headers, timeout=900.0)
    await resp.aread()
    elapsed = time.perf_counter() - t0
    try:
        body = resp.json()
    except Exception:
        body = {"raw": resp.text[:200]}
    roots = (body.get("roots") or [{}])
    first = roots[0] if roots else {}
    return {
        "seconds": round(elapsed, 3),
        "status": resp.status_code,
        "total": body.get("total"),
        "runs": first.get("runs"),
        "removed": first.get("removed"),
        "cleanup_skipped": first.get("cleanup_skipped"),
        "queued": first.get("queued"),
    }


async def _status(client, base: str, root: str, headers: dict[str, str]) -> dict[str, Any]:
    try:
        resp = await client.get(_api(base, f"/api/scan/status?media_root={urllib.parse.quote(root)}"),
                                headers=headers, timeout=30)
        await resp.aread()
        return resp.json()
    except Exception:
        return {}


class _Pacer:
    """令牌桶：按目标 rps 睡觉等待，避免请求突发。"""

    def __init__(self, rps: float):
        self.interval = 1.0 / rps if rps > 0 else 0.0
        self.next_at = time.perf_counter()

    def due(self) -> bool:
        now = time.perf_counter()
        if now >= self.next_at:
            self.next_at += self.interval
            if self.next_at < now - self.interval:
                self.next_at = now
            return True
        return False


async def _drive(client, base: str, headers: dict[str, str], rps: float, concurrency: int,
                 gate, progress) -> dict[str, Any]:
    """按 rps 发 /api/movies?limit=50，`gate()` 返回 False 时停止发送。

    `progress` 每轮回调一次，用于报告窗口内的状态。只统计 gate 为 True 期间完成的请求。
    """
    _TOKEN = object()
    queue: asyncio.Queue[object] = asyncio.Queue()
    latencies: list[float] = []
    timed: list[tuple[float, float]] = []   # (相对开始秒, 延迟毫秒)
    statuses: dict[int, int] = {}
    errors: list[str] = []
    state = {"accepting": True}
    pacer = _Pacer(rps)

    async def worker() -> None:
        while True:
            item = await queue.get()
            try:
                if item is None:
                    return
                t0 = time.perf_counter()
                try:
                    resp = await client.get(_api(base, "/api/movies?limit=50"), headers=headers, timeout=120)
                    await resp.aread()
                    elapsed = time.perf_counter() - t0
                    statuses[resp.status_code] = statuses.get(resp.status_code, 0) + 1
                except Exception as exc:
                    elapsed = time.perf_counter() - t0
                    errors.append(f"{type(exc).__name__}: {exc}")
                    statuses[0] = statuses.get(0, 0) + 1
                if state["accepting"]:
                    latencies.append(elapsed)
                    timed.append((time.perf_counter() - started, elapsed * 1000.0))
            finally:
                queue.task_done()

    workers = [asyncio.create_task(worker()) for _ in range(concurrency)]
    started = time.perf_counter()
    issued = 0
    while True:
        keep = await gate()
        if not keep:
            break
        if pacer.due():
            queue.put_nowait(_TOKEN)
            issued += 1
        await asyncio.sleep(0.002)
    state["accepting"] = False
    window = time.perf_counter() - started
    # 排空队列后再停 worker，否则统计口径会少掉尾部请求
    for _ in range(concurrency):
        queue.put_nowait(None)
    await asyncio.gather(*workers, return_exceptions=True)
    lat_ms = [v * 1000.0 for v in latencies]
    buckets: list[dict[str, Any]] = []
    for begin in range(0, int(window) + 1, 3):
        seg = [v for t, v in timed if begin <= t < begin + 3]
        if seg:
            buckets.append({"t_start": begin, "n": len(seg),
                            "p50": round(pb.pct(seg, 0.50), 2),
                            "p95": round(pb.pct(seg, 0.95), 2),
                            "max": round(max(seg), 1)})
    return {
        "window_seconds": round(window, 3),
        "buckets_3s": buckets,
        "issued": issued,
        "samples": len(lat_ms),
        "actual_rps": round(len(lat_ms) / window, 2) if window else 0.0,
        "latency_ms": pb.summarize(lat_ms) if lat_ms else {},
        "statuses": {str(k): v for k, v in sorted(statuses.items())},
        "errors": errors[:5],
        "error_count": len(errors),
        "progress": progress(),
        "timed": [[round(t, 3), round(v, 3)] for t, v in timed],
    }


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(description="A8 扫描耗时 / 扫描期间读延迟 / 空闲基线")
    p.add_argument("--mode", choices=["scan", "during", "idle", "abba"], default="scan",
                   help="abba=同一进程内 A(空闲)→B(热扫描期)→A(空闲) 三段对比，"
                        "用来把'扫描'与'机器状态漂移/DVFS'分开")
    p.add_argument("--backend-dir", default=str(pb.python_source.root() / "backend"))
    p.add_argument("--media-root", default="/tmp/a8-corpus/10k")
    p.add_argument("--root", default="/tmp/a8-corpus/10k/Library")
    p.add_argument("--python", default=sys.executable)
    p.add_argument("--port", type=int, default=28300)
    p.add_argument("--user", default="a8perf")
    p.add_argument("--password", default="a8perf-pass-2026")
    p.add_argument("--repeat", type=int, default=5)
    p.add_argument("--hot-repeat", type=int, default=1, help="scan 模式每次采样内做几次热扫描")
    p.add_argument("--pre-scan", type=int, default=0,
                   help="during 模式先做几次预热扫描：0=被测量的是冷扫描（空库），1=热扫描")
    p.add_argument("--rps", type=float, default=50.0)
    p.add_argument("--concurrency", type=int, default=32)
    p.add_argument("--idle-seconds", type=float, default=30.0)
    p.add_argument("--log-dir", default="/tmp/a8-logs")
    p.add_argument("--data-base", default="/tmp/a8-data-scan")
    p.add_argument("--out", default="")
    args = p.parse_args(argv)

    Path(args.log_dir).mkdir(parents=True, exist_ok=True)
    headers = pb._auth_header(args.user, args.password)
    base = f"http://127.0.0.1:{args.port}"
    hot: list[float] = []
    cold: list[float] = []
    rows: list[dict] = []

    for i in range(args.repeat):
        data_dir = Path(f"{args.data_base}-{i}")
        if data_dir.exists():
            shutil.rmtree(data_dir)
        data_dir.mkdir(parents=True, exist_ok=True)
        env = pb._base_env(str(data_dir), args.media_root, args.user, args.password)
        env["MT_NET_OFFLINE"] = "1"
        # 一律用回放服务器：本脚本只测扫描，任何刮削路径都不允许真实联网（红线 13）
        proc = pb.spawn_server(args.python, Path(args.backend_dir).resolve(), args.port, env,
                               Path(args.log_dir) / f"a8-{args.mode}-{i:02d}.log", replay=True)
        if pb.wait_health(args.port, time.perf_counter() + 120) is None:
            pb.kill_server(proc)
            rows.append({"run": i, "ok": False, "reason": "health timeout"})
            continue

        async def session() -> dict[str, Any]:
            import httpx

            out: dict[str, Any] = {}
            async with httpx.AsyncClient(timeout=900.0,
                                        limits=httpx.Limits(max_connections=args.concurrency + 16,
                                                            max_keepalive_connections=args.concurrency + 16)) as client:
                if args.mode == "abba":
                    # **必须先设 scraper=none**：否则扫描结束后 auto 刮削会启动（本机在
                    # 回放服务器下会逐条 miss），那段时间的读延迟测的就不是"扫描"而是"刮削"。
                    # 第一版漏了这一步，B 段里混进了 24 秒的刮削期（p50 从 5.2ms 抬到 27ms）。
                    _setup_library(base, args.root, headers, "none")
                    # 先把库扫满（一次冷扫描），随后所有测量都在"库已满"的同一进程里做，
                    # 请求体大小恒定，避免"冷扫描早期返回空列表"把延迟拉低。
                    out["load_before"] = _loadavg()
                    out["pre_scan"] = await _scan_once(client, base, args.root, headers)

                    async def window(seconds: float) -> dict[str, Any]:
                        t0 = time.perf_counter()

                        async def gate() -> bool:
                            return time.perf_counter() - t0 < seconds

                        return await _drive(client, base, headers, args.rps, args.concurrency,
                                            gate, lambda: {})

                    out["a1_idle"] = await window(args.idle_seconds)
                    scan_started = time.perf_counter()
                    scan_task = asyncio.create_task(
                        client.get(_api(base, f"/api/scan?media_root={urllib.parse.quote(args.root)}"),
                                   headers=headers, timeout=900.0))
                    await asyncio.sleep(0.3)

                    phases: list[tuple[float, str]] = []

                    async def during_gate() -> bool:
                        return not scan_task.done()

                    async def phase_watcher() -> None:
                        # scan_media 阶段 status="scanning"；10000 次 upsert 之后变成 "scraping"
                        # （即便 scraper=none，run_scan_for_root 也在扫完后立刻置为 scraping）。
                        # 记录阶段切换的时间点，用于把读延迟归因到"扫描"还是"写库"。
                        t_begin = time.perf_counter()
                        while not scan_task.done():
                            st = await _status(client, base, args.root, headers)
                            cur = (st or {}).get("status") or ""
                            if not phases or phases[-1][1] != cur:
                                phases.append((round(time.perf_counter() - t_begin, 3), cur))
                            await asyncio.sleep(0.2)

                    watcher = asyncio.create_task(phase_watcher())
                    out["b_during"] = await _drive(client, base, headers, args.rps, args.concurrency,
                                                   during_gate, lambda: {})
                    watcher.cancel()
                    try:
                        await watcher
                    except asyncio.CancelledError:
                        pass
                    out["b_during"]["phases"] = phases
                    resp = await scan_task
                    await resp.aread()
                    out["b_during"]["scan_result"] = {"status": resp.status_code,
                                                     "total": (resp.json() or {}).get("total")}
                    out["b_during"]["scan_seconds_with_load"] = round(
                        time.perf_counter() - scan_started, 2)
                    out["load_after"] = _loadavg()
                    out["a2_idle"] = await window(args.idle_seconds)
                    return out

                if args.mode == "idle":
                    # 空闲基线：数据库先装满，这样 /api/movies 走的是"有数据"的真实路径
                    _setup_library(base, args.root, headers, "none")
                    out["warm_scan"] = await _scan_once(client, base, args.root, headers)
                    t0 = time.perf_counter()

                    async def always_true() -> bool:
                        return time.perf_counter() - t0 < args.idle_seconds

                    out["drive"] = await _drive(client, base, headers, args.rps, args.concurrency,
                                                always_true, lambda: {})
                    return out

                _setup_library(base, args.root, headers, "none")
                if args.mode == "scan":
                    out["cold"] = await _scan_once(client, base, args.root, headers)
                    out["hot"] = [await _scan_once(client, base, args.root, headers)
                                  for _ in range(args.hot_repeat)]
                    return out

                # mode == "during"：先按 --pre-scan 做若干次预热扫描（0 = 冷扫描，1 = 热扫描），
                # 然后对被测量的那次扫描施加读负载。
                out["pre_scans"] = [await _scan_once(client, base, args.root, headers)
                                    for _ in range(args.pre_scan)]
                progress_box: dict[str, Any] = {"status_seen": [], "checks": 0}

                def progress() -> dict[str, Any]:
                    return progress_box

                scan_task = asyncio.create_task(
                    client.get(_api(base, f"/api/scan?media_root={urllib.parse.quote(args.root)}"),
                               headers=headers, timeout=900.0))
                # 状态轮询节流到 4 Hz：2ms 查一次状态本身就是额外压测，会污染被测指标
                next_check = [0.0]

                async def gate() -> bool:
                    if scan_task.done():
                        return False
                    now = time.perf_counter()
                    if now >= next_check[0]:
                        next_check[0] = now + 0.25
                        st = await _status(client, base, args.root, headers)
                        seen = st.get("status")
                        progress_box["checks"] += 1
                        if seen and (not progress_box["status_seen"]
                                     or progress_box["status_seen"][-1] != seen):
                            progress_box["status_seen"].append(seen)
                    return True

                drive = await _drive(client, base, headers, args.rps, args.concurrency, gate, progress)
                resp = await scan_task
                await resp.aread()
                drive["during_scan_result"] = {
                    "status": resp.status_code,
                    "total": (resp.json() or {}).get("total") if resp.status_code == 200 else None,
                }
                # 扫描结束后立刻补一段空闲采样（同一进程、同一页缓存），
                # 用于把"扫描"与"服务整体状态"分开：两次都在同一个进程里。
                t0 = time.perf_counter()

                async def idle_gate() -> bool:
                    return time.perf_counter() - t0 < args.idle_seconds

                drive["idle_after"] = await _drive(client, base, headers, args.rps,
                                                   args.concurrency, idle_gate, lambda: {})
                out["drive"] = drive
                return out

        data = asyncio.run(session())
        snap = pb.snapshot(proc.pid)
        pb.kill_server(proc)
        if args.mode == "scan":
            cold.append(data["cold"]["seconds"])
            for j, h in enumerate(data["hot"]):
                hot.append(h["seconds"])
                rows.append({"run": i, "kind": "hot", "index": j, **h})
            rows.append({"run": i, "kind": "cold", **data["cold"]})
            print(f"  采样 {i:02d}: 冷={data['cold']['seconds']:.2f}s "
                  f"热={[h['seconds'] for h in data['hot']]} total={data['cold']['total']} "
                  f"RSS={snap['rss_mb']}MB", flush=True)
        else:
            d = data["drive"] if args.mode != "abba" else data
            if args.mode == "abba":
                rows.append({"run": i, **d})
                a1, b, a2 = d["a1_idle"]["latency_ms"], d["b_during"]["latency_ms"], d["a2_idle"]["latency_ms"]
                print(f"  采样 {i:02d}: A1 p50={a1['p50']:.2f}/p95={a1['p95']:.2f}  "
                      f"B(扫描) p50={b['p50']:.2f}/p95={b['p95']:.2f}  "
                      f"A2 p50={a2['p50']:.2f}/p95={a2['p95']:.2f}  "
                      f"A1/A2={d['a1_idle']['actual_rps']}/{d['a2_idle']['actual_rps']}  "
                      f"预扫={d['pre_scan']['seconds']}s  带载扫描={d['b_during']['scan_seconds_with_load']}s  "
                      f"load={d.get('load_before')}", flush=True)
            else:
                rows.append({"run": i, **d,
                             "warm_scan_seconds": data.get("warm_scan", {}).get("seconds"),
                             "pre_scans": data.get("pre_scans")})
                lat = d.get("latency_ms", {})
                print(f"  采样 {i:02d}: rps={d['actual_rps']} p50={lat.get('p50', float('nan')):.2f}ms "
                      f"p95={lat.get('p95', float('nan')):.2f}ms samples={d['samples']} "
                      f"window={d['window_seconds']}s", flush=True)

    result: dict[str, Any] = {"mode": args.mode, "baseline_commit": BASELINE_COMMIT,
                              "root": args.root, "rps": args.rps, "rows": rows}
    if args.mode == "scan":
        result["cold"] = {"samples": cold, "stats": pb.summarize(cold)}
        result["hot"] = {"samples": hot, "stats": pb.summarize(hot)}
        result["scanned_total"] = [r.get("total") for r in rows if r.get("kind") == "cold"]
    elif args.mode == "abba":
        result["note"] = ("同一进程内 A(库满/不扫描) → B(热扫描期) → A(库满/不扫描) 三段，"
                          "每段 50 rps 打 /api/movies?limit=50；请求体大小恒定")
    elif args.mode == "during":
        result["note"] = "每一行是一次完整采样：扫描窗口内 50 rps 的延迟 + 扫描后同进程空闲 30s 的延迟"
    else:
        result["note"] = "空闲基线：数据库已装满 10000 行，服务无扫描时 50 rps 的延迟"

    out = args.out or f"/tmp/a8-results/scan-{args.mode}.json"
    Path(out).parent.mkdir(parents=True, exist_ok=True)
    Path(out).write_text(json.dumps(result, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(out)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
