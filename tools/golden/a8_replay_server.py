#!/usr/bin/env python3.11
"""A8 · 用 A7 回放表启动冻结的 Python 后端（测量专用，不进生产）

`08-verification.md` §5 要求"回放上游、不做限速"测刮削吞吐，红线 13 要求测试不得访问
真实网络。冻结的 Python 在 `tmdb.py` / `bangumi.py` / `javdb.py` / `config.py` 里各自
构造 `httpx` 客户端，所以只能在**解释器启动时**把 `httpx.Client` / `AsyncClient` 换成
回放实现，再启动 uvicorn。

用法（由 `perf_bench.spawn_server(replay=True)` 调用）：

    MT_PARITY_PYTHON=../mediatree-python MT_NET_OFFLINE=1 \\
        python3.11 tools/golden/a8_replay_server.py --port 28180

注意：`guard_offline()` 会把 `socket.connect` 换成抛错，因此这个进程**只能**用回放表，
任何未录制的 URL 都会以 `OfflineMissError` 失败（这正是我们要观测的"miss"，
脚本会在统计里把 success / failed 分开报）。
"""

from __future__ import annotations

import argparse
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import python_source  # noqa: E402
import upstream_replay  # noqa: E402

sys.path.insert(0, str(python_source.root() / "backend"))


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(description="A8 回放后端")
    p.add_argument("--port", type=int, default=28180)
    p.add_argument("--host", default="127.0.0.1")
    p.add_argument("--log-level", default="warning")
    p.add_argument("--tape", default="", help="回放表目录（默认 fixtures/upstream）")
    args = p.parse_args(argv)

    tape = upstream_replay.Tape(args.tape or None)
    upstream_replay.install_on_httpx(tape, allow_live=False)
    upstream_replay.guard_offline()

    import uvicorn

    uvicorn.run(
        "app.main:app",
        host=args.host,
        port=args.port,
        log_level=args.log_level,
        access_log=False,
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
