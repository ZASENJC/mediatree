#!/usr/bin/env python3.11
"""B10 · 备份与恢复的行为矩阵服务器（离线、临时 DATA_DIR）

与 `http_corpus_server.py` 同构：在 `import app.main` **之前**装好上游回放与
离线守卫，这样行为矩阵里的每一个断言都在"零真实出网"的前提下完成
（`docs/rust-refactor/06-collaboration.md` 红线 13）。

与语料服务器不同的是，本进程额外暴露三个只用于取证的控制端点。它们都挂在
`/__b10__/` 前缀下，不进入任何公开路由契约，也不会被 Rust 实现：

    GET  /__b10__/probe?sql=<sql>   直接在**新连接**上执行 SQL，返回行与
                                    `PRAGMA integrity_check` / `-wal` `-shm` 状态
    GET  /__b10__/start-writer?...  起一个后台写入协程，按间隔走
                                    `get_db()`（与扫描/刮削完全同一条路径）
    GET  /__b10__/stop-writer       停止后台写入并返回它累计成功/失败的次数

用法（由 `tools/golden/backup.py` 以子进程方式拉起）：

    MT_NET_OFFLINE=1 DATA_DIR=/tmp/b10/data MEDIA_ROOT=/tmp/b10/media \\
        MT_PARITY_PYTHON=../mediatree-python python3.11 tools/golden/backup_server.py --port 28710
"""

from __future__ import annotations

import argparse
import asyncio
import os
import shutil
import sqlite3
import sys
import tempfile
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(Path(__file__).resolve().parent))

import python_source  # noqa: E402
import upstream_replay  # noqa: E402

sys.path.insert(0, str(python_source.root() / "backend"))

_WRITER: dict = {"task": None, "ok": 0, "fail": 0, "last_error": "", "stop": False}
# 用于验证"还有别的连接活着时，关池并不会 checkpoint WAL"
_HOLD: dict = {}


def _db_state(db_path: str) -> dict:
    """只看磁盘文件；`integrity_check` 在**副本**上执行。

    绝不能直接对 `browser.db` 开 sqlite3 连接：那会成为 WAL 的最后一个连接，
    关闭时自动 checkpoint 并删掉 `-wal` / `-shm`，等于用探针把被测状态毁掉
    （第一次做这个实验时就踩到了：恢复前的 `-wal` 被探针抹平，F-06 复现失败）。
    所以文件大小走 `stat`，校验走 db + `-wal` 的副本（**不复制 `-shm`**：它是
    共享内存里的 WAL 索引，带着别人的 `-shm` 会让 SQLite 用错的索引去套新的
    `-wal`，报出 `wrong # of entries in index ...` 这种伪结果；只给 db + wal
    时 SQLite 会自己重建 `-shm`）。
    """
    p = Path(db_path)
    sizes = {}
    for suffix in ("", "-wal", "-shm"):
        candidate = Path(str(p) + suffix) if suffix else p
        sizes[candidate.name] = candidate.stat().st_size if candidate.exists() else None
    result = {
        "db_path": str(p),
        "files": sizes,
        "integrity_check": None,
        "integrity_error": None,
        "movie_count": None,
        "schema_tables": None,
    }
    with tempfile.TemporaryDirectory(prefix="b10-probe-") as tmp:
        work = Path(tmp) / "browser.db"
        for suffix in ("", "-wal"):
            src = Path(str(p) + suffix) if suffix else p
            if src.exists():
                shutil.copy2(src, Path(str(work) + suffix))
        try:
            conn = sqlite3.connect(str(work))
            try:
                row = conn.execute("PRAGMA integrity_check").fetchone()
                result["integrity_check"] = row[0] if row else None
                try:
                    result["movie_count"] = conn.execute("SELECT COUNT(*) FROM movies").fetchone()[0]
                except sqlite3.Error as exc:
                    result["movie_count"] = f"error: {exc}"
                result["schema_tables"] = sorted(
                    r[0] for r in conn.execute(
                        "SELECT name FROM sqlite_master WHERE type='table'").fetchall())
            finally:
                conn.close()
        except sqlite3.Error as exc:
            result["integrity_error"] = f"{type(exc).__name__}: {exc}"
    return result


def _probe_sql(db_path: str, sql: str) -> dict:
    conn = sqlite3.connect(str(db_path))
    try:
        cur = conn.execute(sql)
        rows = cur.fetchall()
        columns = [d[0] for d in cur.description] if cur.description else []
        return {"columns": columns, "rows": [list(r) for r in rows]}
    finally:
        conn.close()


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(description="B10 备份/恢复行为矩阵用的离线后端")
    p.add_argument("--port", type=int, required=True)
    p.add_argument("--host", default="127.0.0.1")
    p.add_argument("--tape", default="")
    p.add_argument("--log-level", default="warning")
    args = p.parse_args(argv)

    if os.environ.get("MT_NET_OFFLINE") != "1":
        print("backup_server: 必须设置 MT_NET_OFFLINE=1（红线 13）", file=sys.stderr)
        return 2

    tape = upstream_replay.Tape(args.tape or None, strict=True)
    upstream_replay.install_on_httpx(tape, allow_live=False)
    upstream_replay.guard_offline()

    import uvicorn
    from fastapi import FastAPI, Query
    from fastapi.responses import JSONResponse

    import app.main as app_module
    from app.config import settings
    from app.database import close_db_pool, get_db

    app: FastAPI = app_module.app

    async def _writer_loop(interval: float, media_root: str) -> None:
        """模拟扫描/刮削的写入者：走 `upsert_movie()` + `get_db()`，与生产路径一致。"""
        from app.database import upsert_movie

        seq = 0
        while not _WRITER["stop"]:
            seq += 1
            try:
                await upsert_movie({
                    "path": f"{media_root}/__b10_writer_{seq:05d}.mkv",
                    "code": f"B10-{seq:05d}",
                    "title": f"writer {seq}",
                    "media_root": media_root,
                    "folder_levels": "__b10_writer",
                    "local_metadata": "{}",
                    "content_role": "main",
                })
                _WRITER["ok"] += 1
            except asyncio.CancelledError:
                raise
            except Exception as exc:  # 记录原样异常，这正是 F-06 的症状
                _WRITER["fail"] += 1
                _WRITER["last_error"] = f"{type(exc).__name__}: {exc}"
            await asyncio.sleep(interval)

    @app.get("/__b10__/db-state")
    async def _db_state_route():
        return JSONResponse(_db_state(settings.db_path))

    @app.get("/__b10__/probe")
    async def _probe_route(sql: str = Query(...)):
        try:
            return JSONResponse(_probe_sql(settings.db_path, sql))
        except Exception as exc:
            return JSONResponse(status_code=500,
                                content={"error": f"{type(exc).__name__}: {exc}"})

    @app.get("/__b10__/start-writer")
    async def _start_writer(interval: float = Query(0.02), media_root: str = Query("/tmp/b10/media")):
        if _WRITER["task"] and not _WRITER["task"].done():
            return {"started": False, "reason": "already running"}
        _WRITER.update({"ok": 0, "fail": 0, "last_error": "", "stop": False})
        _WRITER["task"] = asyncio.create_task(_writer_loop(interval, media_root))
        return {"started": True, "interval": interval}

    @app.get("/__b10__/stop-writer")
    async def _stop_writer():
        _WRITER["stop"] = True
        task = _WRITER["task"]
        if task and not task.done():
            task.cancel()
            try:
                await task
            except (asyncio.CancelledError, Exception):
                pass
        _WRITER["task"] = None
        return {"ok": _WRITER["ok"], "fail": _WRITER["fail"],
                "last_error": _WRITER["last_error"]}

    @app.get("/__b10__/close-pool")
    async def _close_pool():
        await close_db_pool()
        return {"closed": True}

    # 冻结的 Python 里存在**绕过连接池**的同步连接：`database.py:109-124`
    # （`_enabled_scraper_plugin_exists_sync`）与 `scraper_plugins.py:323-348`
    # 每次调用都 `sqlite3.connect(...)` 新开一条并当场关掉，但刮削期间它们
    # 反复出现；此外 `routers/backup.py:46` 的 core 备份也自己开一条。
    # 只要 restore 期间还有任何一条这样的连接活着，SQLite 就不会把 WAL
    # checkpoint 掉，"只把池置空"的 restore 就会在旧 WAL 上继续跑。
    # 这个端点把那条连接**保持住**，用于验证这个前提。
    @app.get("/__b10__/hold-conn")
    async def _hold_conn(sql: str = Query("SELECT COUNT(*) FROM movies")):
        conn = sqlite3.connect(settings.db_path)
        try:
            value = conn.execute(sql).fetchone()
        except sqlite3.Error as exc:
            value = f"error: {exc}"
        _HOLD["conn"] = conn
        return {"held": True, "value": value}

    @app.get("/__b10__/release-conn")
    async def _release_conn():
        conn = _HOLD.pop("conn", None)
        if conn is not None:
            conn.close()
        return {"released": conn is not None}

    uvicorn.run(app, host=args.host, port=args.port, log_level=args.log_level,
                access_log=False, timeout_keep_alive=300)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
