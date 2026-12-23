#!/bin/sh
# 用一次性目录启动冻结的 Python 后端，供 e2e 使用。前台运行，退出时清理。
#   E2E_PORT=39100 E2E_PYTHON=/path/to/venv/bin/python sh e2e/serve-python.sh
set -eu
root=$(cd "$(dirname "$0")/../.." && pwd)
port=${E2E_PORT:-39100}
python=${E2E_PYTHON:-python3}
work=$(mktemp -d)
trap 'kill "$pid" 2>/dev/null || true; wait "$pid" 2>/dev/null || true; rm -rf "$work"' EXIT
trap 'exit 0' INT TERM
mkdir -p "$work/data"
sh "$root/frontend/e2e/copyMedia.sh" "$root" "$work/media"
cd "$root/backend"
# 代理指向关闭的端口：测试不访问外网。
DATA_DIR="$work/data" MEDIA_ROOT="$work/media" AUTH_USER= AUTH_PASS= \
HTTP_PROXY=http://127.0.0.1:9 HTTPS_PROXY=http://127.0.0.1:9 ALL_PROXY=http://127.0.0.1:9 \
NO_PROXY=127.0.0.1,localhost FILE_WATCHER_ENABLED=false PYTHONDONTWRITEBYTECODE=1 \
  "$python" -m uvicorn app.main:app --host 127.0.0.1 --port "$port" --log-level warning &
pid=$!
wait "$pid"
