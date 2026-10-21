#!/usr/bin/env python3.11
"""B10 · F-06 最小复现（三种并发形态，确定性、可照做）

本脚本是 E15 / D3 可以直接照做的复现清单。它把 F-06 拆成三个可以独立运行的
形态，每个形态都自带前置条件、触发步骤与判定标准：

  形态 1 (`min_hold`)     恢复期间还有**一条非池连接**活着
                          → 旧 `-wal` 不被 checkpoint，被套到新库上
  形态 2 (`scan_restore`) 真实 `/api/scan` 进行中发 `POST /api/restore`
                          → 新库被扫描写入 + 旧 WAL 双重污染，`/api/movies` 500
  形态 3 (`page_size`)    恢复源页大小与旧库不同
                          → 恢复请求内部 `PRAGMA journal_mode=WAL` 抛
                            `database disk image is malformed` → 500

三个形态都不修改 `backend/`；全部使用临时 DATA_DIR；全程 `MT_NET_OFFLINE=1`。

用法：
    MT_NET_OFFLINE=1 python3.11 -I tools/golden/backup_f06.py --out fixtures/golden/backup/
"""

from __future__ import annotations

import argparse
import hashlib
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

BASELINE_COMMIT = "7975fff6be395f3505728a189ac67b1c86ff1b74"


def sha256_text(text: str) -> str:
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


def golden_objects() -> list[tuple]:
    conn = sqlite3.connect(str(GOLDEN_DB))
    try:
        return [tuple(r) for r in conn.execute(
            "SELECT type, name, sql FROM sqlite_master "
            "WHERE sql IS NOT NULL AND name NOT LIKE 'sqlite_%'")]
    finally:
        conn.close()


def rebuild_empty(dest: Path, page_size: int | None = None) -> dict:
    """合法、表结构完整、全表清空；可选不同的页大小。"""
    if dest.exists():
        dest.unlink()
    conn = sqlite3.connect(str(dest))
    try:
        if page_size:
            conn.execute(f"PRAGMA page_size={page_size}")
        for _t, _n, sql in golden_objects():
            conn.execute(sql)
        conn.commit()
        conn.execute("VACUUM")
        conn.commit()
        return {
            "page_size": conn.execute("PRAGMA page_size").fetchone()[0],
            "page_count": conn.execute("PRAGMA page_count").fetchone()[0],
            "size": dest.stat().st_size,
            "integrity_check": conn.execute("PRAGMA integrity_check").fetchone()[0],
            "movie_rows": conn.execute("SELECT COUNT(*) FROM movies").fetchone()[0],
        }
    finally:
        conn.close()


def summarize(resp: dict) -> dict:
    return {"status": resp["status"],
            "body": resp["body"][:200].decode("utf-8", "replace")}


def read_probes(srv) -> dict:
    out = {}
    for path in ("/api/movies?limit=1", "/api/categories", "/api/folders",
                 "/api/detail/1", "/api/review-queue", "/api/favorites"):
        r = srv.json_request("GET", path)
        out[path] = summarize(r)
    return out


def compact_integrity(snapshot_dir: Path) -> dict:
    raw = integrity_of_snapshot(snapshot_dir)
    text = raw.get("integrity_check")
    if isinstance(text, str):
        lines = text.splitlines()
        raw["integrity_check_first_lines"] = lines[:4]
        raw["integrity_check_line_count"] = len(lines)
        raw["integrity_check"] = lines[0] if lines else text
    return raw


# ── 形态 1 ────────────────────────────────────────────────────────────────

def form_min_hold(root: Path) -> dict:
    with Server(root / "srv") as srv:
        c = srv.json_request
        c("GET", "/api/movies?limit=1")
        held = c("GET", "/__b10__/hold-conn")["json"]
        c("POST", "/api/progress/1", {"position": 120.0, "duration": 1500})
        c("POST", "/api/categories", {"name": "b10wal"})
        before = srv.disk_state()
        before_integrity = compact_integrity(_snap(root, srv, "before"))
        cand = srv.data_dir / "backups" / "empty.db"
        cand_info = rebuild_empty(cand)
        restore = c("POST", "/api/restore", {"path": str(cand)})
        after = srv.disk_state()
        after_integrity = compact_integrity(_snap(root, srv, "after"))
        reads = read_probes(srv)
        c("GET", "/__b10__/release-conn")
        return {
            "form": "min_hold",
            "preconditions": [
                "服务已打开过连接池（GET /api/movies）",
                "另有一条非池连接保持打开（等价：刮削期间 scraper_plugins.py:323-348 的同步连接）",
                "存在已提交但未 checkpoint 的数据（POST /api/progress、POST /api/categories）",
            ],
            "steps": [
                "POST /api/restore {path: <data_dir>/backups/empty.db}",
            ],
            "held_connection": held,
            "candidate": cand_info,
            "data_state_before": before,
            "integrity_before": before_integrity,
            "restore": summarize(restore),
            "data_state_after": after,
            "integrity_after": after_integrity,
            "reads_after": reads,
            "verdict": {
                "wal_preserved_after_restore": after.get("browser.db-wal") == before.get("browser.db-wal"),
                "integrity_degraded": (before_integrity.get("integrity_check") == "ok"
                                       and after_integrity.get("integrity_check") != "ok"),
            },
        }


# ── 形态 2 ────────────────────────────────────────────────────────────────

def form_scan_restore(root: Path) -> dict:
    media_parent = root / "media_parent"
    library = media_parent / "library"
    shutil.copytree(REPO_ROOT / "fixtures" / "media", library)
    for i in range(1, 41):
        shutil.copytree(REPO_ROOT / "fixtures" / "media", media_parent / f"lib{i}")
    srv = Server(root / "srv")
    srv.media_dir = media_parent
    with srv:
        c = srv.json_request
        c("GET", "/api/movies?limit=1")
        held = c("GET", "/__b10__/hold-conn")["json"]
        cand = srv.data_dir / "backups" / "empty.db"
        cand_info = rebuild_empty(cand)
        c("POST", "/api/library-settings",
          {"media_root": str(library), "scraper": "none", "enabled": 1})
        scan: dict = {}

        def do_scan():
            # 不记录耗时：扫描时长是机器相关的测量量，不是行为金标。
            # 只要"扫描确实跑完了"（status 200）这个事实。
            r = c("GET", f"/api/scan?media_root={library}")
            scan.update({"status": r["status"],
                         "body": r["body"][:200].decode("utf-8", "replace")})

        thread = threading.Thread(target=do_scan, daemon=True)
        thread.start()
        time.sleep(0.15)
        before = srv.disk_state()
        restore = c("POST", "/api/restore", {"path": str(cand)})
        thread.join(timeout=300)
        after = srv.disk_state()
        integrity = compact_integrity(_snap(root, srv, "after_scan"))
        reads = read_probes(srv)
        log = srv.log_path.read_text(encoding="utf-8", errors="replace")
        return {
            "form": "scan_restore",
            "preconditions": [
                "媒体根已注册（POST /api/library-settings）",
                "媒体根下 41 个库目录、1107 个 mkv（放大扫描窗口）",
                "有一条非池连接保持打开（生产等价物：刮削插件的同步连接）",
            ],
            "steps": [
                "后台 GET /api/scan?media_root=<library>",
                "150 ms 后 POST /api/restore {path: <data_dir>/backups/empty.db}",
                "等扫描返回后再读 /api/movies",
            ],
            "held_connection": held,
            "candidate": cand_info,
            "scan": scan,
            "data_state_before_restore": before,
            "restore": summarize(restore),
            "data_state_after_scan": after,
            "integrity_after_scan": integrity,
            "reads_after_scan": reads,
            "log_mentions_malformed": "database disk image is malformed" in log,
            "verdict": {
                "read_api_500_after": any(v["status"] == 500 for v in reads.values()),
                "integrity_degraded": integrity.get("integrity_check") != "ok",
                "malformed_in_log": "database disk image is malformed" in log,
            },
        }


# ── 形态 3 ────────────────────────────────────────────────────────────────

def form_page_size(root: Path) -> dict:
    with Server(root / "srv") as srv:
        c = srv.json_request
        c("GET", "/api/movies?limit=1")
        held = c("GET", "/__b10__/hold-conn")["json"]
        c("POST", "/api/progress/1", {"position": 120.0, "duration": 1500})
        before = srv.disk_state()
        cand = srv.data_dir / "backups" / "empty_ps1024.db"
        cand_info = rebuild_empty(cand, page_size=1024)
        restore = c("POST", "/api/restore", {"path": str(cand)})
        after = srv.disk_state()
        integrity = compact_integrity(_snap(root, srv, "after"))
        reads = read_probes(srv)
        log = srv.log_path.read_text(encoding="utf-8", errors="replace")
        return {
            "form": "page_size_mismatch",
            "preconditions": [
                "存在未 checkpoint 的 WAL（POST /api/progress）",
                "有一条非池连接保持打开",
                "恢复源是**合法** sqlite，但页大小是 1024（旧库 4096）",
            ],
            "steps": ["POST /api/restore {path: <data_dir>/backups/empty_ps1024.db}"],
            "held_connection": held,
            "candidate": cand_info,
            "data_state_before": before,
            "restore": summarize(restore),
            "data_state_after": after,
            "integrity_after": integrity,
            "reads_after": reads,
            "log_mentions_malformed": "database disk image is malformed" in log,
            "verdict": {
                "restore_500": restore["status"] == 500,
                "all_read_apis_500": all(v["status"] == 500 for k, v in reads.items()
                                         if k != "/api/tags"),
                "malformed_in_log": "database disk image is malformed" in log,
            },
        }


def normalize(value, root: Path):
    """把临时目录、DATA_DIR 路径换回稳定占位符，保证两次运行逐字节一致。"""
    if isinstance(value, str):
        text = value
        for prefix, token in (
            (str(root), "${WORKDIR}"),
            (str(root.resolve()), "${WORKDIR}"),
        ):
            text = text.replace(prefix, token)
        # macOS 的 /var → /private/var 软链接会让同一路径出现两种写法
        text = text.replace("/private/var/folders", "/var/folders")
        return text
    if isinstance(value, list):
        return [normalize(v, root) for v in value]
    if isinstance(value, dict):
        return {k: normalize(v, root) for k, v in value.items()}
    return value


def _snap(root: Path, srv, name: str) -> Path:
    dest = root / f"snap_{name}"
    srv.snapshot(dest)
    return dest


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--out", required=True)
    ap.add_argument("--forms", default="min_hold,scan_restore,page_size")
    args = ap.parse_args()
    if not args.out:
        raise SystemExit("--out 必填")

    out_dir = Path(args.out)
    out_dir.mkdir(parents=True, exist_ok=True)
    forms = [f.strip() for f in args.forms.split(",") if f.strip()]
    root = Path(tempfile.mkdtemp(prefix="b10-f06-"))
    results = []
    for form in forms:
        print(f"running {form} …")
        if form == "min_hold":
            results.append(form_min_hold(root / "min_hold"))
        elif form == "scan_restore":
            results.append(form_scan_restore(root / "scan_restore"))
        elif form == "page_size":
            results.append(form_page_size(root / "page_size"))
        else:
            raise SystemExit(f"未知形态 {form}")
    results = normalize(results, root)
    text = json.dumps(results, ensure_ascii=False, indent=2) + "\n"
    (out_dir / "f06_repro.json").write_text(text, encoding="utf-8")
    print(f"f06_repro.json sha256={sha256_text(text)}")
    for r in results:
        print(f"  {r['form']:18s} verdict={json.dumps(r['verdict'], ensure_ascii=False)}")
    shutil.rmtree(root, ignore_errors=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
