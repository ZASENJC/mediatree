#!/usr/bin/env python3.11
"""A6 · 用 A7 回放表启动冻结的 Python 后端（录制请求语料专用）

`http_corpus.py` 会以子进程方式拉起本文件。它做两件事，且都必须发生在
`import app.main` **之前**：

1. `upstream_replay.install_on_httpx(tape, allow_live=False)`：把 `httpx.Client` /
   `httpx.AsyncClient` 换成回放实现。冻结的 Python 在 `tmdb.py:31` / `bangumi.py:23` /
   `javdb.py:49` / `config.py:238` / `updater.py` 各自构造客户端，没有注入点，只能在
   类这一层拦。
2. `upstream_replay.guard_offline()`：把 `socket.socket.connect` / `socket.create_connection`
   换成直接抛错。这样即使有代码绕过 httpx 直连，也会失败而不是“悄悄联网”
   （06-collaboration.md 红线 13）。

发起请求的客户端（`http_corpus.py` 自身）在**父进程**里，不受 `guard_offline()` 影响，
所以父进程仍然可以连 127.0.0.1 上的这个服务；被限制的只有服务端进程的出网能力。

用法（由 `http_corpus.py` 调用）：

    MT_NET_OFFLINE=1 DATA_DIR=/tmp/a6-xxx MEDIA_ROOT=fixtures \\
        MT_PARITY_PYTHON=../mediatree-python \\
        python3.11 tools/golden/http_corpus_server.py --port 28611
"""

from __future__ import annotations

import argparse
import atexit
import json
import os
import signal
import socket
import sys
import time
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(Path(__file__).resolve().parent))

import python_source  # noqa: E402
import upstream_replay  # noqa: E402

sys.path.insert(0, str(python_source.root() / "backend"))

_TAPE: upstream_replay.Tape | None = None
_BLOCKED: list[str] = []
_STARTED_AT = time.time()


def _count_blocked_connects() -> None:
    """`guard_offline()` 把 socket.connect 换成直接抛错；这里再包一层计数。"""
    original = socket.socket.connect

    def guarded(self, address, *args, **kwargs):
        _BLOCKED.append(f"{self.family}#{address!r}")
        return original(self, address, *args, **kwargs)

    socket.socket.connect = guarded  # type: ignore[assignment]


def _write_audit(path: str) -> None:
    payload = {
        "schema": 1,
        "mt_net_offline": os.environ.get("MT_NET_OFFLINE"),
        "allow_live": False,
        "tape_entries": len(_TAPE) if _TAPE is not None else 0,
        "replay_hits": len(_TAPE.hits) if _TAPE is not None else 0,
        "replay_misses": list(_TAPE.misses) if _TAPE is not None else [],
        "distinct_replay_keys_hit": len(set(_TAPE.hits)) if _TAPE is not None else 0,
        "blocked_connect_attempts": list(_BLOCKED),
        "blocked_connect_count": len(_BLOCKED),
        "started_at": _STARTED_AT,
        "finished_at": time.time(),
    }
    try:
        Path(path).write_text(
            json.dumps(payload, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    except Exception:
        pass


def _audit_then_exit(signum, _frame) -> None:
    path = os.environ.get("MT_OFFLINE_AUDIT")
    if path:
        _write_audit(path)
    raise SystemExit(0 if signum == signal.SIGTERM else 130)


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(description="A6 语料录制用的离线后端")
    p.add_argument("--port", type=int, required=True)
    p.add_argument("--host", default="127.0.0.1")
    p.add_argument("--log-level", default="warning")
    p.add_argument("--tape", default="")
    p.add_argument("--allow-live", action="store_true",
                   help="仅调试用；录制一律不加这个开关")
    args = p.parse_args(argv)

    if os.environ.get("MT_NET_OFFLINE") != "1" and not args.allow_live:
        print("http_corpus_server: 必须设置 MT_NET_OFFLINE=1（红线 13）", file=sys.stderr)
        return 2

    # 离线证据：进程退出时把"回放命中 / 未命中 / 被拦下的原生连接"写成 JSON。
    # 录制器读它来证明全程没有任何真实出网（红线 13）。
    audit_path = os.environ.get("MT_OFFLINE_AUDIT")
    if audit_path:
        atexit.register(_write_audit, audit_path)

    global _TAPE
    tape = upstream_replay.Tape(args.tape or None, strict=True)
    _TAPE = tape
    if audit_path:
        # `/api/update/rollback` 的成功分支会在 1 秒后 os._exit(0)，atexit 不会执行。
        # 所以把审计写盘挂到每次回放查询上：上游调用只有几十次，代价可以忽略，
        # 而且能保证进程被任何方式杀掉之前，审计文件已经是最新的。
        original_lookup = tape.lookup

        def audited_lookup(*lookup_args, **lookup_kwargs):
            record = original_lookup(*lookup_args, **lookup_kwargs)
            _write_audit(audit_path)
            return record

        tape.lookup = audited_lookup  # type: ignore[method-assign]
    upstream_replay.install_on_httpx(tape, allow_live=bool(args.allow_live))
    if not args.allow_live:
        upstream_replay.guard_offline()
    _count_blocked_connects()

    if audit_path:
        signal.signal(signal.SIGTERM, _audit_then_exit)
        signal.signal(signal.SIGINT, _audit_then_exit)

    import uvicorn

    # `timeout_keep_alive` 调大：录制器有多条幂等请求，客户端复用一个连接时
    # uvicorn 默认 5 秒就把它收掉，录制端偶发 `ReadError: Connection reset by peer`
    # （写请求时还可能丢掉响应体）。语料必须稳定，所以把空闲超时拉到 300 秒。
    uvicorn.run(
        "app.main:app",
        host=args.host,
        port=args.port,
        log_level=args.log_level,
        access_log=False,
        timeout_keep_alive=300,
    )
    if audit_path:
        # 正常退出（/api/update/rollback 用 os._exit(0)，走不到这里，靠 atexit）：
        # 再写一次，确保审计文件一定存在。
        _write_audit(audit_path)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
