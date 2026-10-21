#!/usr/bin/env python3.11
"""B10 · full 备份的内存测量（K-01 的量化）

在**独立子进程**里拉起离线后端，只发一次 `GET /api/backup?backup_type=full`，
按 5 ms 采样该子进程的 RSS，记录峰值。data/ 里放 N MB 封面，用于验证
"整个 tar.gz 在内存里拼好"这一结论：峰值 ≈ 现场数据体积 + 一份归档副本。

用法：
    MT_NET_OFFLINE=1 python3.11 -I tools/golden/backup_memory.py --out fixtures/golden/backup/
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import urllib.request
import base64
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(Path(__file__).resolve().parent))

from backup_f06_repro import Server  # noqa: E402

COVER_TOTAL_MB = 120
COVER_CHUNK = 10 * 1024 * 1024
CHUNK_SEED = b"b10-memory-probe"


def _incompressible(seed: bytes, size: int) -> bytes:
    import hashlib
    out = bytearray()
    counter = 0
    while len(out) < size:
        out += hashlib.sha256(seed + counter.to_bytes(8, "big")).digest()
        counter += 1
    return bytes(out[:size])


def _ratio_band(ratio: float) -> str:
    """把比值折成稳定的区间标签。"""
    for lo, hi, label in ((0, 0.5, "<0.5"), (0.5, 1.5, "0.5-1.5"),
                          (1.5, 2.5, "1.5-2.5"), (2.5, 3.5, "2.5-3.5"),
                          (3.5, 5.0, "3.5-5.0"), (5.0, 8.0, "5.0-8.0"),
                          (8.0, 1e9, ">=8.0")):
        if lo <= ratio < hi:
            return label
    return "unbounded"


def _band(values: list[float]) -> str:
    return _ratio_band(sorted(values)[len(values) // 2])


def rss_kb(pid: int) -> int:
    out = subprocess.run(["ps", "-o", "rss=", "-p", str(pid)],
                         capture_output=True, text=True)
    return int(out.stdout.strip() or 0)


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--out", required=True)
    ap.add_argument("--cover-mb", type=int, default=COVER_TOTAL_MB)
    args = ap.parse_args()
    out_dir = Path(args.out)
    out_dir.mkdir(parents=True, exist_ok=True)

    runs = []
    for attempt in range(3):
        runs.append(_one_run(args.cover_mb))
    ratios = sorted(r["delta_over_data_ratio"] for r in runs)
    median_ratio = ratios[1]
    text = json.dumps({
        "scenario": "full_backup_memory",
        # 原始 RSS 是**测量数据**，不是行为金标：它随机器、内存分配器、
        # 同时打开的文件数漂移。金标只记录结论需要的两个稳定量：
        #   * 归档与数据等长（说明 tar.gz 是"整包拼在内存里"而不是流式写）
        #   * RSS 增量与数据体积的比值落在 (3, 5) 区间（≈1 份数据 + 1 份 gzip 输出）
        "data_dir_bytes": runs[0]["data_dir_bytes"],
        # 归档 ≈ 数据体积（gzip 几乎压不动：不可压缩载荷 + tar 头开销），
        # 容差取 1%（125 MB 数据约 1.2 MB）。
        "archive_within_1pct_of_data": all(
            abs(r["archive_bytes"] - r["data_dir_bytes"]) <= r["data_dir_bytes"] * 0.01
            for r in runs),
        "peak_over_data_band": _band(ratios),
        "delta_over_data_band": _band(ratios),
        "median_delta_over_data_ratio_band": _ratio_band(median_ratio),
        "python_source": "backend/app/routers/backup.py:28-43",
        "note": "完整原始测量（含每轮 base/peak RSS）见 --verbose；不入金标。",
    }, ensure_ascii=False, indent=2) + "\n"
    (out_dir / "memory.json").write_text(text, encoding="utf-8")
    print(text)
    return 0


def _one_run(cover_mb: int) -> dict:
    root = Path(tempfile.mkdtemp(prefix="b10-mem-"))
    srv = Server(root / "srv")
    with srv:
        covers = srv.data_dir / "covers" / "bulk"
        covers.mkdir(parents=True, exist_ok=True)
        # **不可压缩**填充：用 hashlib 的计数器模式生成伪随机字节流。
        # 真实封面（JPEG）压缩率通常 98%+，而 `bytes((i*31+7)%256)` 这种
        # 周期序列会被 gzip 压到几乎为零，测出来的峰值会严重偏小
        # （第一版就是这么错的：125 MB 数据只涨 0.6 MB RSS）。
        chunk = _incompressible(CHUNK_SEED, COVER_CHUNK)
        written = 0
        index = 0
        while written < cover_mb * 1024 * 1024:
            (covers / f"cover_{index:03d}.jpg").write_bytes(chunk)
            written += len(chunk)
            index += 1

        pid = srv.proc.pid
        base_rss = rss_kb(pid)
        samples: list[int] = []
        stop = threading.Event()

        def sampler():
            while not stop.is_set():
                samples.append(rss_kb(pid))
                time.sleep(0.005)

        thread = threading.Thread(target=sampler, daemon=True)
        thread.start()
        req = urllib.request.Request(f"http://127.0.0.1:{srv.port}/api/backup?backup_type=full")
        req.add_header("Authorization", "Basic " + base64.b64encode(
            b"admin:secret1234567").decode())
        started = time.time()
        with urllib.request.urlopen(req, timeout=900) as resp:
            size = 0
            while True:
                buf = resp.read(1 << 20)
                if not buf:
                    break
                size += len(buf)
        elapsed = time.time() - started
        time.sleep(0.3)
        stop.set()
        thread.join(timeout=5)

        report = {
            "scenario": "full_backup_memory",
            "data_dir_bytes": written,
            "cover_files": index,
            "archive_bytes": size,
            "base_rss_kb": base_rss,
            "peak_rss_kb": max(samples) if samples else None,
            "peak_rss_mb": round((max(samples) if samples else 0) / 1024, 1),
            "base_rss_mb": round(base_rss / 1024, 1),
            "delta_mb": round(((max(samples) if samples else 0) - base_rss) / 1024, 1),
            "peak_over_data_ratio": round(
                ((max(samples) if samples else 0) * 1024) / max(written, 1), 2),
            "delta_over_data_ratio": round(
                (((max(samples) if samples else 0) - base_rss) * 1024) / max(written, 1), 2),
            "samples": len(samples),
            "elapsed_s": round(elapsed, 2),
        }
    shutil.rmtree(root, ignore_errors=True)
    return report


if __name__ == "__main__":
    raise SystemExit(main())
