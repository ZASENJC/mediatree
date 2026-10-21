#!/usr/bin/env bash
# Start one side of a contract-harness comparison: the frozen Python backend,
# offline, on a given port, with its own data directory.
#
# 为什么需要这个脚本：语料是写请求有状态的（A6 README 第 1 节），所以两侧必须
# 从**同一份数据库副本**开始，而且启动环境必须完全一致，否则 comparison 会
# 量到环境差异而不是实现差异。A6 的录制器在 `start_server()` 里固定了这组环境
# 变量，这里逐条照抄：
#
#   DATA_DIR=<本侧 data 目录>   MEDIA_ROOT=fixtures
#   SCAN_ON_STARTUP=false       FILE_WATCHER_ENABLED=false
#   MT_NET_OFFLINE=1（红线 13） TZ=UTC
#   PYTHONPATH=backend:tools/golden
#   清空 AUTH_* / MEDIATREE_*（否则凭据来自环境而不是 POST /api/auth/setup，
#   语料里关于 409 / 401 的样本就会整体错位）
#
# 用法：
#   scripts/start-python-side.sh --data-dir /tmp/a10/data-a --port 27581
#
# 退出：Ctrl-C / kill 时发 SIGTERM，服务端会写离线审计再退出。

set -euo pipefail

data_dir=""
port=""
log=""

while [[ $# -gt 0 ]]; do
  case "$1" in
    --data-dir) data_dir="$2"; shift 2 ;;
    --port)     port="$2";     shift 2 ;;
    --log)      log="$2";      shift 2 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done

if [[ -z "$data_dir" || -z "$port" ]]; then
  echo "usage: $0 --data-dir <dir> --port <port> [--log <file>]" >&2
  exit 2
fi

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# scripts/ 属于 rust/tools/contract-harness/，所以要上溯 4 层到仓库根。
repo_root="$(cd "$here/../../../.." && pwd)"

python_bin="${PYTHON:-python3.11}"
if ! command -v "$python_bin" >/dev/null 2>&1; then
  echo "找不到 $python_bin（本机请用 python3.11；系统 python3 可能是 3.9）" >&2
  exit 2
fi

launcher="$repo_root/tools/golden/http_corpus_server.py"
if [[ ! -f "$launcher" ]]; then
  echo "找不到离线启动器：$launcher" >&2
  exit 2
fi

env_args=(
  "DATA_DIR=$data_dir"
  "MEDIA_ROOT=fixtures"
  "SCAN_ON_STARTUP=false"
  "FILE_WATCHER_ENABLED=false"
  "MT_NET_OFFLINE=1"
  "TZ=UTC"
  "PYTHONPATH=$repo_root/backend:$repo_root/tools/golden"
  "PYTHONUNBUFFERED=1"
)

# `env -u` 逐个清掉宿主机上可能存在的凭据变量。
unset_args=()
while IFS= read -r name; do
  unset_args+=("-u" "$name")
done < <(env | sed -n 's/^\(AUTH_[A-Za-z0-9_]*\)=.*/\1/p; s/^\(MEDIATREE_[A-Za-z0-9_]*\)=.*/\1/p')

cd "$repo_root"
if [[ -n "$log" ]]; then
  exec env "${unset_args[@]}" "${env_args[@]}" "$python_bin" "$launcher" --port "$port" \
    >"$log" 2>&1
else
  exec env "${unset_args[@]}" "${env_args[@]}" "$python_bin" "$launcher" --port "$port"
fi
