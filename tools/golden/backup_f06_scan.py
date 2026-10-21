#!/usr/bin/env python3.11
"""B10 · F-06 的真实链路：扫描进行中恢复，数据库被写坏

**用途：人工复核 / 排障，不是金标生成器。** 它的输出里带真实临时路径与时序量，
刻意不做归一化——要看的是"真实扫描并发时到底发生了什么"，而不是可重复的字节。
可重复的金标版本是 `backup_f06.py --forms scan_restore`，本脚本只是把同一现场的
证据（含 `integrity_check` 全文与日志尾部）原样打印出来。

`backup_f06_repro.py` 用的是"恢复期间另有一条外部连接活着"这个**最小**条件。
本脚本用**真实的 `/api/scan`** 制造并发，回答"生产里到底会不会这样"：

1. 起离线服务（`backup_server.py`），建一个含 40 份夹具副本的媒体库根；
2. 后台发 `/api/scan`（同步阻塞、内含 upsert_movie 与刮削，F-10）；
3. 扫描进行到一半时发 `POST /api/restore`（换上一个合法空库）；
4. 记录 restore 的状态码、扫描结果、扫描后 integrity_check、以及读写接口表现。

用法：
    MT_NET_OFFLINE=1 python3.11 -I tools/golden/backup_f06_scan.py
"""

from __future__ import annotations

import json
import shutil
import sqlite3
import sys
import tempfile
import threading
import time
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(Path(__file__).resolve().parent))

from backup_f06_repro import GOLDEN_DB, Server, integrity_of_snapshot  # noqa: E402


def make_empty_db(dest: Path) -> dict:
    objects = []
    conn = sqlite3.connect(str(GOLDEN_DB))
    try:
        objects = [tuple(r) for r in conn.execute(
            "SELECT type, name, sql FROM sqlite_master "
            "WHERE sql IS NOT NULL AND name NOT LIKE 'sqlite_%'")]
    finally:
        conn.close()
    if dest.exists():
        dest.unlink()
    conn = sqlite3.connect(str(dest))
    try:
        for _t, _n, sql in objects:
            conn.execute(sql)
        conn.commit()
        return {"size": dest.stat().st_size,
                "integrity_check": conn.execute("PRAGMA integrity_check").fetchone()[0],
                "movie_rows": conn.execute("SELECT COUNT(*) FROM movies").fetchone()[0]}
    finally:
        conn.close()


def main() -> int:
    root = Path(tempfile.mkdtemp(prefix="b10-scan-"))
    media_parent = root / "media_parent"
    lib = media_parent / "library"
    shutil.copytree(REPO_ROOT / "fixtures" / "media", lib)
    for i in range(1, 41):
        shutil.copytree(REPO_ROOT / "fixtures" / "media", media_parent / f"lib{i}")
    print(f"媒体根: {len(list(media_parent.iterdir()))} 个目录, "
          f"{sum(1 for _ in media_parent.rglob('*.mkv'))} 个 mkv")

    # MEDIA_ROOT 直接指向含 41 个库目录的父目录：`settings.get_all_media_roots()`
    # 就是它的直接子目录，`/api/scan?media_root=` 才会通过白名单校验
    # （`main.py:152-175`；第一次跑没设对，扫描被 404 挡住，restore 跑在空闲库上）。
    srv = Server(root / "srv")
    srv.media_dir = media_parent
    with srv:
        c = srv.json_request
        c("GET", "/api/movies?limit=1")
        # 打开一条外部连接并保持（等价于刮削期间 scraper_plugins 的同步连接）
        held = c("GET", "/__b10__/hold-conn")["json"]
        cand = srv.data_dir / "backups" / "empty.db"
        cand_info = make_empty_db(cand)
        srv.json_request("POST", "/api/library-settings",
                         {"media_root": str(lib), "scraper": "none", "enabled": 1})

        scan_result: dict = {}

        def do_scan():
            started = time.time()
            r = srv.json_request("GET", f"/api/scan?media_root={lib}")
            scan_result.update({"status": r["status"], "body_text": r["body"][:200].decode(
                "utf-8", "replace"), "elapsed_s": round(time.time() - started, 2)})

        thread = threading.Thread(target=do_scan, daemon=True)
        thread.start()
        time.sleep(0.15)                     # 让扫描先写起来
        before = srv.disk_state()
        restore = srv.json_request("POST", "/api/restore", {"path": str(cand)})
        thread.join(timeout=300)

        after = srv.disk_state()
        snap = root / "snap_after_scan"
        srv.snapshot(snap)
        reads = {}
        for path in ("/api/movies?limit=1", "/api/categories", "/api/folders",
                     "/api/detail/1", "/api/review-queue"):
            r = c("GET", path)
            reads[path] = {"status": r["status"],
                           "body": r["body"][:120].decode("utf-8", "replace")}

        report = {
            "held_connection": held,
            "candidate": cand_info,
            "restore": {"status": restore["status"],
                        "body": restore["body"][:200].decode("utf-8", "replace")},
            "scan": scan_result,
            "data_state_before_restore": before,
            "data_state_after_scan": after,
            "integrity_after_scan": integrity_of_snapshot(snap),
            "reads_after_scan": reads,
            "server_log_malformed": "database disk image is malformed" in
                                    srv.log_path.read_text(encoding="utf-8", errors="replace"),
        }
        report["server_log_tail"] = srv.log_path.read_text(
            encoding="utf-8", errors="replace").strip().splitlines()[-20:]
    print(json.dumps(report, ensure_ascii=False, indent=2))
    out = Path(tempfile.mkdtemp(prefix="b10-scan-out-")) / "scan_restore.json"
    out.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(f"\nwritten: {out}")
    shutil.rmtree(root, ignore_errors=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
