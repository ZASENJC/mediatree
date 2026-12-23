#!/usr/bin/env python3.11
"""B10 · F-06 损坏的最小复现（决定性实验）

一次运行依次做：

 1. 用金标库起离线服务（`tools/golden/backup_server.py`）
 2. 打开一条**外部连接并保持**（模拟 `scraper_plugins.py:323-348` 那种绕过连接池的
    同步连接；它在真实环境里的等价物是刮削期间的插件注册表查询）
 3. 制造"已提交但在 WAL 里"的数据（`POST /api/progress`、`POST /api/categories`）
 4. 立刻按"db + -wal"复制快照 S（恢复前）
 5. `POST /api/restore` 换上一个**合法的空库**
 6. 立刻按"db + -wal"复制快照 A（恢复后）
 7. 逐个执行真实读接口
 8. 在 S/A 的副本上跑 `PRAGMA integrity_check`

用法：
    python3.11 tools/golden/backup_matrix.py --scenario f06
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import shutil
import signal
import socket
import sqlite3
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import python_source  # noqa: E402

REPO_ROOT = Path(__file__).resolve().parents[2]
GOLDEN_DB = REPO_ROOT / "fixtures" / "db" / "golden.db"
USER = "admin"
PASS = "secret1234567"


def _sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def _sha256_dir(root: Path) -> str:
    h = hashlib.sha256()
    for path in sorted(root.rglob("*")):
        if not path.is_file():
            continue
        rel = path.relative_to(root).as_posix()
        h.update(rel.encode())
        h.update(b"\0")
        h.update(path.read_bytes())
        h.update(b"\0")
    return h.hexdigest()


def _free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


class Server:
    """一个离线后端子进程。端口默认由内核分配，方便并行跑多轮。"""

    def __init__(self, workdir: Path, port: int | None = None):
        self.workdir = workdir
        self.port = port or _free_port()
        self.data_dir = workdir / "data"
        self.media_dir = workdir / "media"
        self.proc: subprocess.Popen | None = None
        self.log_path = workdir / "server.log"

    def __enter__(self):
        if self.data_dir.exists():
            shutil.rmtree(self.data_dir)
        for sub in ("logs", "covers", "stills", "backups", "fonts", "releases", "updates"):
            (self.data_dir / sub).mkdir(parents=True, exist_ok=True)
        shutil.copy2(GOLDEN_DB, self.data_dir / "browser.db")
        (self.data_dir / "config.json").write_text(
            json.dumps({"tmdb_access_token": "b10-offline-token",
                        "update_check_enabled": True}, indent=2) + "\n",
            encoding="utf-8")
        self.media_dir.mkdir(parents=True, exist_ok=True)
        env = dict(os.environ)
        env.update({
            "MT_NET_OFFLINE": "1",
            "DATA_DIR": str(self.data_dir),
            "MEDIA_ROOT": str(self.media_dir),
            "AUTH_USER": USER,
            "AUTH_PASS": PASS,
            "FILE_WATCHER_ENABLED": "0",
            "SCAN_ON_STARTUP": "0",
            "PYTHONPATH": f"{python_source.root() / 'backend'}:{REPO_ROOT / 'tools' / 'golden'}",
        })
        log = self.log_path.open("wb")
        self.proc = subprocess.Popen(
            [sys.executable, "-I", "tools/golden/backup_server.py", "--port", str(self.port)],
            cwd=str(REPO_ROOT), env=env, stdout=log, stderr=subprocess.STDOUT,
            start_new_session=True)
        deadline = time.time() + 40
        while time.time() < deadline:
            try:
                with socket.create_connection(("127.0.0.1", self.port), timeout=0.5):
                    return self
            except OSError:
                if self.proc.poll() is not None:
                    raise RuntimeError(f"服务启动失败，见 {self.log_path}")
                time.sleep(0.2)
        raise RuntimeError("服务启动超时")

    def __exit__(self, *exc):
        if self.proc and self.proc.poll() is None:
            os.killpg(os.getpgid(self.proc.pid), signal.SIGTERM)
            try:
                self.proc.wait(timeout=15)
            except subprocess.TimeoutExpired:
                os.killpg(os.getpgid(self.proc.pid), signal.SIGKILL)
        return False

    # -- HTTP -------------------------------------------------------------
    def request(self, method: str, path: str, body=None, raw: bytes | None = None,
                content_type: str | None = None) -> dict:
        url = f"http://127.0.0.1:{self.port}{path}"
        data = None
        headers = {}
        if body is not None:
            data = json.dumps(body).encode()
            headers["Content-Type"] = "application/json"
        if raw is not None:
            data = raw
            if content_type:
                headers["Content-Type"] = content_type
        token = urllib.request.Request(url, data=data, headers=headers, method=method)
        import base64
        token.add_header("Authorization",
                         "Basic " + base64.b64encode(f"{USER}:{PASS}".encode()).decode())
        try:
            with urllib.request.urlopen(token, timeout=600) as resp:
                payload = resp.read()
                return {"status": resp.status, "headers": dict(resp.headers),
                        "body": payload}
        except urllib.error.HTTPError as exc:
            return {"status": exc.code, "headers": dict(exc.headers), "body": exc.read()}

    def json_request(self, method: str, path: str, body=None) -> dict:
        out = self.request(method, path, body=body)
        try:
            out["json"] = json.loads(out["body"]) if out["body"] else None
        except Exception:
            out["json"] = None
        return out

    # -- 快照 ------------------------------------------------------------
    def snapshot(self, dest: Path) -> dict:
        dest.mkdir(parents=True, exist_ok=True)
        for suffix in ("", "-wal", "-shm"):
            src = Path(str(self.data_dir / "browser.db") + suffix)
            if src.exists():
                shutil.copy2(src, Path(str(dest / "browser.db") + suffix))
        return self.disk_state()

    def disk_state(self) -> dict:
        p = self.data_dir / "browser.db"
        out = {}
        for suffix in ("", "-wal", "-shm"):
            f = Path(str(p) + suffix)
            out[f.name] = f.stat().st_size if f.exists() else None
        return out


def integrity_of_snapshot(snap: Path) -> dict:
    """在一份 db+wal 的副本上做 integrity_check（不带别人的 -shm）。"""
    with tempfile.TemporaryDirectory(prefix="b10-int-") as tmp:
        work = Path(tmp) / "browser.db"
        for suffix in ("", "-wal"):
            src = Path(str(snap / "browser.db") + suffix)
            if src.exists():
                shutil.copy2(src, Path(str(work) + suffix))
        try:
            conn = sqlite3.connect(str(work))
        except sqlite3.Error as exc:
            return {"integrity_check": None, "error": f"{type(exc).__name__}: {exc}"}
        try:
            row = conn.execute("PRAGMA integrity_check").fetchone()
            result = {"integrity_check": row[0] if row else None, "error": None}
            for table in ("movies", "categories", "user_data"):
                try:
                    result[table] = conn.execute(
                        f"SELECT COUNT(*) FROM {table}").fetchone()[0]
                except sqlite3.Error as exc:
                    result[table] = f"error: {exc}"
            return result
        except sqlite3.Error as exc:
            return {"integrity_check": None, "error": f"{type(exc).__name__}: {exc}"}
        finally:
            conn.close()


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--workdir", default="")
    args = ap.parse_args()
    workdir = Path(args.workdir) if args.workdir else Path(tempfile.mkdtemp(prefix="b10-f06-"))
    workdir.mkdir(parents=True, exist_ok=True)
    print(f"workdir={workdir}")
    report: dict = {"workdir": str(workdir)}

    with Server(workdir) as srv:
        srv.json_request("GET", "/api/movies?limit=1")
        print("warm ok")
        print("hold-conn:", srv.json_request("GET", "/__b10__/hold-conn")["json"])
        srv.json_request("POST", "/api/progress/1", {"position": 120.0, "duration": 1500})
        srv.json_request("POST", "/api/categories", {"name": "b10wal"})
        report["before"] = srv.disk_state()
        print("before:", report["before"])
        snap_before = workdir / "snap_before"
        srv.snapshot(snap_before)
        print("snapshot(before):", integrity_of_snapshot(snap_before))

        # 恢复：一个合法但全表清空的库
        cand = srv.data_dir / "backups" / "candA.db"
        shutil.copy2(GOLDEN_DB, cand)
        conn = sqlite3.connect(str(cand))
        try:
            for t in [r[0] for r in conn.execute(
                    "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'")]:
                conn.execute(f'DELETE FROM "{t}"')
            conn.commit()
            conn.execute("VACUUM")
            conn.commit()
        finally:
            conn.close()
        resp = srv.json_request("POST", "/api/restore", {"path": str(cand)})
        report["restore"] = {"status": resp["status"], "body": resp["json"]}
        print("restore:", report["restore"])
        report["after"] = srv.disk_state()
        print("after:", report["after"])
        snap_after = workdir / "snap_after"
        srv.snapshot(snap_after)
        print("snapshot(after):", integrity_of_snapshot(snap_after))

        reads = {}
        for path in ("/api/movies?limit=1", "/api/categories", "/api/folders",
                     "/api/detail/1", "/api/review-queue", "/api/favorites"):
            r = srv.json_request("GET", path)
            reads[path] = {"status": r["status"],
                           "body": r["body"][:160].decode("utf-8", "replace")}
            print(f"  {path:22s} -> {r['status']} {reads[path]['body'][:80]}")
        report["reads"] = reads
        report["after_reads"] = srv.disk_state()
        report["snapshot_before_integrity"] = integrity_of_snapshot(snap_before)
        report["snapshot_after_integrity"] = integrity_of_snapshot(snap_after)

    out = workdir / "f06.json"
    out.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(json.dumps({k: report[k] for k in
                      ("before", "after", "snapshot_before_integrity",
                       "snapshot_after_integrity")}, ensure_ascii=False, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
