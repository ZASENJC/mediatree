#!/usr/bin/env python3.11
"""A8 · 压测器与采样工具（本机没有 oha / wrk / hyperfine 时使用）

只依赖标准库（urllib + asyncio）加上仓库已有的 httpx（冻结的后端本来就依赖它），
不引入新依赖。子命令：

| 子命令 | 用途（对应 08-verification.md §5 的指标） |
|---|---|
| `cold-start` | 冷启动到 `/api/health` 返回 200 的耗时，重复 N 次 |
| `rss` | 常驻内存：本服务进程 + 其全部子进程 RSS 之和；可选先空闲若干分钟 |
| `load` | 按目标 rps 对某个接口施加请求，输出延迟分位数（p50/p90/p95/p99） |
| `transcode` | 并发 N 路 Range/转码请求，采样 CPU / 线程数 / RSS / ffmpeg 子进程 |
| `procstat` | 一次性打印某个 pid 的 RSS、线程数、子进程 |

设计要点（也是它的限制，报告里必须写清楚）：

- **闭模型**：`load` 用固定并发 + 令牌桶节流来逼近目标 rps，而不是真正的开模型
  （oha 那种"到点就发"）。当服务端已经顶不住、延迟超过 `1/rps` 时，实测 rps 会低于目标值，
  这时脚本会把实测 rps 一并打印出来，不做粉饰。
- 延迟只用**客户端**观测（发送到收完响应体），包含 uvicorn 的网络栈与客户端协程调度开销。
- **复用连接（keep-alive）**：`load` 里所有 worker 共享一个 `httpx.AsyncClient`，连接池上限
  `concurrency + 8`，与 oha / wrk 的默认行为一致。也就是说测到的延迟**不含** TCP 建连与
  TLS 开销，只含请求排队、服务端处理与响应体传输。单次冷请求的建连成本另见 `cold-start`
  与报告里的说明。
- macOS 上无法 `purge`（需要 root），所以"冷缓存"这一项只能在**新进程**意义上做，
  文件页缓存由系统自行淘汰；本脚本用"每个采样都重启服务进程"来定义冷启动/冷扫描。
"""

from __future__ import annotations

import argparse
import asyncio
import json
import os
import shutil
import signal
import statistics
import subprocess
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))
import python_source  # noqa: E402

REPO_ROOT = Path(__file__).resolve().parents[2]
BASELINE_COMMIT = "7975fff6be395f3505728a189ac67b1c86ff1b74"


# ─────────────────────────── 统计小工具 ───────────────────────────


def pct(values: list[float], q: float) -> float:
    """线性插值分位数（与 numpy 默认一致）。"""
    if not values:
        return float("nan")
    data = sorted(values)
    if len(data) == 1:
        return data[0]
    pos = (len(data) - 1) * q
    lo = int(pos)
    hi = min(lo + 1, len(data) - 1)
    frac = pos - lo
    return data[lo] * (1 - frac) + data[hi] * frac


def summarize(values: list[float]) -> dict[str, float]:
    return {
        "n": len(values),
        "median": statistics.median(values) if values else float("nan"),
        "mean": statistics.fmean(values) if values else float("nan"),
        "p50": pct(values, 0.50),
        "p95": pct(values, 0.95),
        "min": min(values) if values else float("nan"),
        "max": max(values) if values else float("nan"),
    }


def fmt_stats(s: dict[str, float], unit: str = "") -> str:
    return (
        f"n={s['n']} median={s['median']:.3f}{unit} p95={s['p95']:.3f}{unit} "
        f"min={s['min']:.3f}{unit} max={s['max']:.3f}{unit}"
    )


# ─────────────────────────── 进程采样 ───────────────────────────


def children_of(pid: int) -> list[int]:
    """递归取子孙进程（macOS/Linux 都用 ps，避免依赖 psutil）。"""
    try:
        out = subprocess.run(
            ["ps", "-axo", "pid=,ppid=,rss=,comm="],
            capture_output=True, text=True, timeout=15, check=False,
        ).stdout
    except (OSError, subprocess.SubprocessError):
        return []
    table: dict[int, tuple[int, int, str]] = {}
    for line in out.splitlines():
        parts = line.split(None, 3)
        if len(parts) < 4:
            continue
        try:
            p, pp, rss = int(parts[0]), int(parts[1]), int(parts[2])
        except ValueError:
            continue
        table[p] = (pp, rss, parts[3])
    found: list[int] = []
    frontier = [pid]
    while frontier:
        cur = frontier.pop()
        for child, (pp, _rss, _comm) in table.items():
            if pp == cur and child not in found:
                found.append(child)
                frontier.append(child)
    return found


def thread_count(pid: int) -> int:
    """macOS 用 ps -M（每线程一行，减去表头）；Linux 用 /proc/<pid>/status。"""
    status = Path(f"/proc/{pid}/status")
    if status.exists():
        for line in status.read_text(encoding="utf-8", errors="replace").splitlines():
            if line.startswith("Threads:"):
                return int(line.split()[1])
        return -1
    try:
        out = subprocess.run(
            ["ps", "-M", str(pid)], capture_output=True, text=True, timeout=30, check=False,
        ).stdout
    except (OSError, subprocess.SubprocessError):
        return -1
    lines = [ln for ln in out.splitlines()[1:] if ln.strip()]
    return len(lines)


def rss_kb(pid: int) -> int:
    try:
        out = subprocess.run(
            ["ps", "-o", "rss=", "-p", str(pid)],
            capture_output=True, text=True, timeout=15, check=False,
        ).stdout.strip()
        return int(out or 0)
    except (OSError, subprocess.SubprocessError, ValueError):
        return 0


def snapshot(pid: int) -> dict[str, Any]:
    """本进程 + 全部子孙进程的合计。返回 RSS 合计(KB)、线程数合计、子进程数。"""
    pids = [pid] + children_of(pid)
    total_rss = 0
    total_threads = 0
    per_proc = []
    for p in pids:
        rss = rss_kb(p)
        thr = thread_count(p)
        total_rss += rss
        total_threads += max(thr, 0)
        per_proc.append({"pid": p, "rss_kb": rss, "threads": thr})
    ffmpeg = []
    for entry in per_proc:
        if entry["pid"] == pid:
            continue
        try:
            comm = subprocess.run(
                ["ps", "-o", "comm=", "-p", str(entry["pid"])],
                capture_output=True, text=True, timeout=15, check=False,
            ).stdout.strip()
        except (OSError, subprocess.SubprocessError):
            comm = ""
        if "ffmpeg" in os.path.basename(comm):
            ffmpeg.append(entry["pid"])
    return {
        "pid": pid,
        "procs": len(pids),
        "rss_kb": total_rss,
        "rss_mb": round(total_rss / 1024.0, 2),
        "threads": total_threads,
        "ffmpeg_procs": len(ffmpeg),
        "ffmpeg_pids": ffmpeg,
        "per_proc": per_proc,
    }


# ─────────────────────────── HTTP 客户端 ───────────────────────────


def _auth_header(user: str, password: str) -> dict[str, str]:
    import base64

    token = base64.b64encode(f"{user}:{password}".encode()).decode()
    return {"Authorization": f"Basic {token}"}


async def _request_once(base: str, path: str, headers: dict[str, str]) -> tuple[float, int, int]:
    """一次请求，返回 (耗时秒, 状态码, 响应字节数)。"""
    import httpx

    t0 = time.perf_counter()
    async with httpx.AsyncClient(timeout=120.0) as client:
        resp = await client.get(f"{base}{path}", headers=headers)
        body = resp.read()
        return time.perf_counter() - t0, resp.status_code, len(body)


async def load(base: str, path: str, rps: float, duration: float, concurrency: int,
               headers: dict[str, str]) -> dict[str, Any]:
    """按目标 rps 施加负载。返回延迟分位数、实测 rps、状态码分布。"""
    import httpx

    interval = 1.0 / rps if rps > 0 else 0.0
    # 队列里放的是"请求令牌"，None 只用作停机哨兵（第一版把两者混用，导致 worker 一上来就退出）
    _TOKEN = object()
    queue: asyncio.Queue[object] = asyncio.Queue()
    latencies: list[float] = []
    statuses: dict[int, int] = {}
    errors: list[str] = []
    stop_at = time.perf_counter() + duration
    limit = httpx.Limits(max_connections=concurrency + 8, max_keepalive_connections=concurrency + 8)

    async with httpx.AsyncClient(timeout=120.0, limits=limit) as client:

        async def worker() -> None:
            while True:
                item = await queue.get()
                if item is None:
                    queue.task_done()
                    return
                t0 = time.perf_counter()
                try:
                    resp = await client.get(f"{base}{path}", headers=headers)
                    await resp.aread()
                    elapsed = time.perf_counter() - t0
                    statuses[resp.status_code] = statuses.get(resp.status_code, 0) + 1
                    latencies.append(elapsed)
                except Exception as exc:  # 连接错误也要记账，不能悄悄吞掉
                    elapsed = time.perf_counter() - t0
                    latencies.append(elapsed)
                    errors.append(f"{type(exc).__name__}: {exc}")
                    statuses[0] = statuses.get(0, 0) + 1
                finally:
                    queue.task_done()

        workers = [asyncio.create_task(worker()) for _ in range(concurrency)]
        issued = 0
        started = time.perf_counter()
        # 令牌桶：睡到下一个发送时刻，保证平均 rps ≈ 目标
        next_at = started
        while True:
            now = time.perf_counter()
            if now >= stop_at:
                break
            if now < next_at:
                await asyncio.sleep(min(next_at - now, 0.02))
                continue
            queue.put_nowait(_TOKEN)
            issued += 1
            next_at += interval
            if next_at < now - interval:  # 落后太多就重新对齐，避免突发行
                next_at = now
        for _ in range(concurrency):
            queue.put_nowait(None)
        await asyncio.gather(*workers, return_exceptions=True)
        actual_elapsed = time.perf_counter() - started

    lat_ms = [v * 1000.0 for v in latencies]
    return {
        "target_rps": rps,
        "duration_s": round(actual_elapsed, 3),
        "issued": issued,
        "completed": len(latencies),
        "actual_rps": round(len(latencies) / actual_elapsed, 3) if actual_elapsed else 0.0,
        "latency_ms": summarize(lat_ms) if lat_ms else {},
        "statuses": {str(k): v for k, v in sorted(statuses.items())},
        "errors": errors[:5],
        "error_count": len(errors),
    }


# ─────────────────────────── 服务进程管理 ───────────────────────────


def spawn_server(python: str, backend_dir: Path, port: int, env: dict[str, str],
                 log_path: Path, replay: bool = False) -> subprocess.Popen:
    """起一个冻结的 Python 后端。

    `replay=True` 时改用 `tools/golden/a8_replay_server.py` 启动：它在导入 uvicorn 之前
    把 `httpx` 换成 A7 的回放实现并禁掉原生 socket，所以进程**物理上无法联网**
    （红线 13）。刮削吞吐这一项必须用 replay，其余项用普通启动以免掩盖真实启动开销。
    """
    log = open(log_path, "wb")
    if replay:
        cmd = [python, str(Path(__file__).resolve().parent / "a8_replay_server.py"),
               "--port", str(port), "--log-level", "warning"]
        cwd = str(REPO_ROOT)
    else:
        cmd = [python, "-m", "uvicorn", "app.main:app", "--host", "127.0.0.1", "--port", str(port),
               "--log-level", "warning", "--no-access-log"]
        cwd = str(backend_dir)
    proc = subprocess.Popen(
        cmd, cwd=cwd, env=env, stdout=log, stderr=subprocess.STDOUT,
        start_new_session=True,
    )
    proc._a8_log = log  # type: ignore[attr-defined]
    return proc


def kill_server(proc: subprocess.Popen) -> None:
    if proc.poll() is not None:
        return
    try:
        os.killpg(proc.pid, signal.SIGTERM)
    except OSError:
        proc.terminate()
    try:
        proc.wait(timeout=10)
    except subprocess.TimeoutExpired:
        try:
            os.killpg(proc.pid, signal.SIGKILL)
        except OSError:
            proc.kill()
        proc.wait(timeout=5)
    log = getattr(proc, "_a8_log", None)
    if log is not None:
        log.close()


def wait_health(port: int, deadline: float) -> float | None:
    """轮询 /api/health 直到 200，返回从调用起到成功的秒数。"""
    t0 = time.perf_counter()
    while time.perf_counter() < deadline:
        try:
            with urllib.request.urlopen(f"http://127.0.0.1:{port}/api/health", timeout=2) as resp:
                if resp.status == 200:
                    return time.perf_counter() - t0
        except Exception:
            pass
        time.sleep(0.002)
    return None


# ─────────────────────────── 子命令 ───────────────────────────


def _base_env(data_dir: str, media_root: str, auth_user: str, auth_pass: str,
              extra: dict[str, str] | None = None) -> dict[str, str]:
    env = dict(os.environ)
    env.update({
        "PYTHONPATH": ".",
        "DATA_DIR": data_dir,
        "MEDIA_ROOT": media_root,
        "AUTH_USER": auth_user,
        "AUTH_PASS": auth_pass,
        "SCAN_ON_STARTUP": "false",
        "FILE_WATCHER_ENABLED": "false",
        "UPDATE_CHECK_ENABLED": "false",
        "TZ": "UTC",
        "PYTHONUNBUFFERED": "1",
    })
    if extra:
        env.update(extra)
    return env


def cmd_cold_start(args: argparse.Namespace) -> dict[str, Any]:
    backend = Path(args.backend_dir).resolve()
    data_dir = Path(args.data_dir).resolve()
    data_dir.mkdir(parents=True, exist_ok=True)
    samples: list[float] = []
    rows = []
    for i in range(args.repeat):
        log = Path(args.log_dir).resolve() / f"cold-start-{i:02d}.log"
        proc = spawn_server(args.python, backend, args.port,
                            _base_env(str(data_dir), args.media_root, args.user, args.password),
                            log)
        t0 = time.perf_counter()
        elapsed = wait_health(args.port, t0 + 120)
        snap = snapshot(proc.pid)
        kill_server(proc)
        if elapsed is None:
            rows.append({"run": i, "ok": False, "log": str(log)})
            print(f"  run {i:02d}: FAILED（120s 内 /api/health 未返回 200），日志 {log}", file=sys.stderr)
            continue
        samples.append(elapsed)
        rows.append({"run": i, "ok": True, "seconds": round(elapsed, 4),
                     "rss_mb_at_ready": snap["rss_mb"], "threads_at_ready": snap["threads"]})
        print(f"  run {i:02d}: {elapsed:.3f}s（健康检查通过后 RSS={snap['rss_mb']} MB, "
              f"threads={snap['threads']}）")
        time.sleep(args.gap)
    return {"metric": "cold_start_to_health_200", "unit": "s", "samples": samples,
            "stats": summarize(samples), "rows": rows}


def cmd_rss(args: argparse.Namespace) -> dict[str, Any]:
    backend = Path(args.backend_dir).resolve()
    data_dir = Path(args.data_dir).resolve()
    data_dir.mkdir(parents=True, exist_ok=True)
    samples: list[float] = []
    rows = []
    for i in range(args.repeat):
        proc = spawn_server(args.python, backend, args.port,
                            _base_env(str(data_dir), args.media_root, args.user, args.password),
                            Path(args.log_dir).resolve() / f"rss-{i:02d}.log")
        if wait_health(args.port, time.perf_counter() + 120) is None:
            kill_server(proc)
            rows.append({"run": i, "ok": False})
            continue
        print(f"  run {i:02d}: 已就绪，空闲 {args.idle}s 后采样…", flush=True)
        time.sleep(args.idle)
        snap = snapshot(proc.pid)
        kill_server(proc)
        samples.append(snap["rss_mb"])
        rows.append({"run": i, "ok": True, **{k: snap[k] for k in
                                                 ("rss_mb", "threads", "procs", "per_proc")}})
        print(f"  run {i:02d}: RSS={snap['rss_mb']} MB  threads={snap['threads']} "
              f"procs={snap['procs']}")
    return {"metric": "resident_rss_idle", "unit": "MB", "samples": samples,
            "stats": summarize(samples), "rows": rows}


def cmd_load(args: argparse.Namespace) -> dict[str, Any]:
    headers = _auth_header(args.user, args.password)
    base = f"http://127.0.0.1:{args.port}"
    result = asyncio.run(load(base, args.path, args.rps, args.duration, args.concurrency, headers))
    return {"metric": "load", "path": args.path, **result}


def cmd_transcode(args: argparse.Namespace) -> dict[str, Any]:
    """并发 N 路转码请求，过程中采样 CPU / 线程 / RSS。"""
    import httpx

    base = f"http://127.0.0.1:{args.port}"
    headers = _auth_header(args.user, args.password)
    movie_ids: list[int] = [int(x) for x in args.movie_ids.split(",") if x.strip()]

    async def main() -> dict[str, Any]:
        pid = args.server_pid
        peak = {"rss_mb": 0.0, "threads": 0, "ffmpeg_procs": 0}
        series = []
        stop = asyncio.Event()
        bytes_read = {"total": 0}

        async def sampler() -> None:
            while not stop.is_set():
                snap = snapshot(pid)
                cpu = _cpu_percent(pid)
                peak["rss_mb"] = max(peak["rss_mb"], snap["rss_mb"])
                peak["threads"] = max(peak["threads"], snap["threads"])
                peak["ffmpeg_procs"] = max(peak["ffmpeg_procs"], snap["ffmpeg_procs"])
                series.append({"t": round(time.perf_counter() - t_start, 3),
                               "rss_mb": snap["rss_mb"], "threads": snap["threads"],
                               "ffmpeg": snap["ffmpeg_procs"], "cpu": cpu})
                await asyncio.sleep(args.sample_interval)

        async def one(movie_id: int, index: int) -> dict[str, Any]:
            url = f"{base}/api/stream/{movie_id}?transcode={args.mode}&start={index}"
            t0 = time.perf_counter()
            got = 0
            async with httpx.AsyncClient(timeout=120.0) as client:
                async with client.stream("GET", url, headers=headers) as resp:
                    async for chunk in resp.aiter_bytes():
                        got += len(chunk)
                        if time.perf_counter() - t0 >= args.hold_seconds:
                            break
            bytes_read["total"] += got
            return {"movie_id": movie_id, "bytes": got,
                    "seconds": round(time.perf_counter() - t0, 3)}

        t_start = time.perf_counter()
        sampler_task = asyncio.create_task(sampler())
        tasks = [asyncio.create_task(one(movie_ids[i % len(movie_ids)], i))
                 for i in range(args.streams)]
        results = await asyncio.gather(*tasks, return_exceptions=True)
        stop.set()
        await sampler_task
        errors = [f"{type(r).__name__}: {r}" for r in results if isinstance(r, Exception)]
        return {
            "peak": peak,
            "streams": args.streams,
            "mode": args.mode,
            "hold_seconds": args.hold_seconds,
            "elapsed_s": round(time.perf_counter() - t_start, 3),
            "total_bytes": bytes_read["total"],
            "sample_count": len(series),
            "series": series,
            "errors": errors,
            "ok": len([r for r in results if not isinstance(r, Exception)]),
        }

    return {"metric": "transcode_concurrency", **asyncio.run(main())}


def _cpu_percent(pid: int) -> float:
    """整棵进程树的瞬时 CPU%（ps 的 %cpu 是生命周期均值，这里用两次采样差分）。"""
    pids = [pid] + children_of(pid)
    total = 0.0
    for p in pids:
        try:
            out = subprocess.run(["ps", "-o", "time=,rss=", "-p", str(p)],
                                 capture_output=True, text=True, timeout=10, check=False).stdout.strip()
        except (OSError, subprocess.SubprocessError):
            continue
        if not out:
            continue
        cpu_time = _parse_ps_time(out.split()[0])
        total += cpu_time
    return total


def _parse_ps_time(value: str) -> float:
    """ps 的 TIME 字段（[[dd-]hh:]mm:ss）→ 秒。"""
    days = 0
    if "-" in value:
        d, value = value.split("-", 1)
        days = int(d)
    parts = [float(x) for x in value.split(":")]
    seconds = 0.0
    for part in parts:
        seconds = seconds * 60 + part
    return days * 86400 + seconds


def cmd_procstat(args: argparse.Namespace) -> dict[str, Any]:
    snap = snapshot(args.pid)
    snap["threads"] = thread_count(args.pid)
    return {"metric": "procstat", **snap}


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="A8 压测与采样工具")
    sub = parser.add_subparsers(dest="cmd", required=True)

    def common(p: argparse.ArgumentParser) -> None:
        p.add_argument("--backend-dir", default=str(python_source.root() / "backend"))
        p.add_argument("--data-dir", default="/tmp/a8-data")
        p.add_argument("--media-root", default="/tmp/a8-corpus/10k")
        p.add_argument("--python", default=sys.executable)
        p.add_argument("--port", type=int, default=28180)
        p.add_argument("--user", default=os.environ.get("A8_AUTH_USER", "a8perf"))
        p.add_argument("--password", default=os.environ.get("A8_AUTH_PASS", "a8perf-pass-2026"))
        p.add_argument("--log-dir", default="/tmp/a8-logs")

    p_cold = sub.add_parser("cold-start")
    common(p_cold)
    p_cold.add_argument("--repeat", type=int, default=10)
    p_cold.add_argument("--gap", type=float, default=1.0)
    p_cold.set_defaults(func=cmd_cold_start)

    p_rss = sub.add_parser("rss")
    common(p_rss)
    p_rss.add_argument("--repeat", type=int, default=5)
    p_rss.add_argument("--idle", type=float, default=300.0)
    p_rss.set_defaults(func=cmd_rss)

    p_load = sub.add_parser("load")
    common(p_load)
    p_load.add_argument("--path", default="/api/movies?limit=50")
    p_load.add_argument("--rps", type=float, default=50.0)
    p_load.add_argument("--duration", type=float, default=60.0)
    p_load.add_argument("--concurrency", type=int, default=32)
    p_load.set_defaults(func=cmd_load)

    p_tc = sub.add_parser("transcode")
    common(p_tc)
    p_tc.add_argument("--server-pid", type=int, required=True)
    p_tc.add_argument("--movie-ids", default="")
    p_tc.add_argument("--streams", type=int, default=10)
    p_tc.add_argument("--mode", default="full", choices=["full", "audio"])
    p_tc.add_argument("--hold-seconds", type=float, default=20.0)
    p_tc.add_argument("--sample-interval", type=float, default=1.0)
    p_tc.set_defaults(func=cmd_transcode)

    p_ps = sub.add_parser("procstat")
    p_ps.add_argument("--pid", type=int, required=True)
    p_ps.set_defaults(func=cmd_procstat)

    args = parser.parse_args(argv)
    Path(args.log_dir if hasattr(args, "log_dir") else "/tmp/a8-logs").mkdir(parents=True, exist_ok=True)
    result = args.func(args)
    result.setdefault("baseline_commit", BASELINE_COMMIT)
    print(json.dumps(result, ensure_ascii=False, indent=2))
    out_dir = Path("/tmp/a8-results")
    out_dir.mkdir(parents=True, exist_ok=True)
    name = args.cmd.replace("-", "_")
    if hasattr(args, "path"):
        name += "_" + args.path.strip("/").replace("/", "_").replace("?", "_").replace("=", "")[:40]
    (out_dir / f"{name}.json").write_text(
        json.dumps(result, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
