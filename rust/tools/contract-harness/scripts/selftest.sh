#!/usr/bin/env bash
# Run the harness selftest against two real Python servers.
#
# 为什么需要一个脚本而不是一条 `selftest` 命令：
#
#   * 语料最后一条 `updater.rollback.success` 会让服务进程在 1 秒后 `os._exit(0)`
#     （A6 录进语料的就是这个行为）。所以**每一轮 selftest 都必须从一对全新的
#     服务开始**，否则第二轮起连第一个请求都连不上，而"两侧都连不上"会被误读成
#     "两侧一样"。
#   * 每一轮还必须从**同一份数据库副本**开始（写请求有状态），所以数据目录也要
#     重建。
#
# 这样设计后，selftest 的每一轮（注入 / 直通）都是独立的、可重复的实验。
#
# 用法：
#   rust/tools/contract-harness/scripts/selftest.sh [--report <dir>] [--only <label>]
#                                                [--skip-build]
#
# 每轮的工作目录（数据副本、服务日志、报告、快照）都会保留在 --report 指定的目录下，
# 便于复查；不传 --report 时用 mktemp -d 建一个临时目录并打印路径。

set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(cd "$here/../../../.." && pwd)"
crate_dir="$repo_root/rust/tools/contract-harness"
bin="$crate_dir/target/release/contract-harness"

report_dir=""
only=""
skip_build=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    --report) report_dir="$2"; shift 2 ;;
    --only)   only="$2";       shift 2 ;;
    --skip-build) skip_build=1; shift ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done

if [[ $skip_build -eq 0 ]]; then
  ( cd "$crate_dir" && cargo build --release )
fi
[[ -x "$bin" ]] || { echo "找不到 $bin（先跑 cargo build --release）" >&2; exit 2; }

work="${report_dir:-$(mktemp -d /tmp/a10-selftest.XXXXXX)}"
mkdir -p "$work"
echo "工作目录：$work"

port_left=27581
port_right=27582
pids=()

cleanup() {
  # `+=`-built arrays under `set -u` need the `${arr[@]+"${arr[@]}"}` form: a plain
  # `"${arr[@]}"` on an empty array aborts the script with "unbound variable".
  if (( ${#pids[@]} )); then
    for pid in "${pids[@]}"; do
      kill -TERM "$pid" 2>/dev/null || true
    done
    sleep 1
    for pid in "${pids[@]}"; do
      kill -KILL "$pid" 2>/dev/null || true
    done
  fi
}
trap cleanup EXIT INT TERM

# 每一轮：重建两份数据目录 + 起一对新服务 + 等到 /api/health 通
start_round() {
  local round="$1"
  cleanup
  pids=()
  rm -rf "$work/$round"
  mkdir -p "$work/$round"
  "$bin" bootstrap --data-dir "$work/$round/data-a" >/dev/null
  "$bin" bootstrap --data-dir "$work/$round/data-b" >/dev/null
  "$here/start-python-side.sh" --data-dir "$work/$round/data-a" --port "$port_left" \
    --log "$work/$round/left.log" &
  pids+=($!)
  "$here/start-python-side.sh" --data-dir "$work/$round/data-b" --port "$port_right" \
    --log "$work/$round/right.log" &
  pids+=($!)
  local waited=0
  while (( waited < 120 )); do
    if curl -sf -m 2 "http://127.0.0.1:$port_left/api/health" >/dev/null 2>&1 \
       && curl -sf -m 2 "http://127.0.0.1:$port_right/api/health" >/dev/null 2>&1; then
      return 0
    fi
    sleep 1
    waited=$((waited + 1))
  done
  echo "第 $round 轮的服务在 120s 内没有就绪" >&2
  tail -5 "$work/$round/left.log" >&2 || true
  return 1
}

run_phase() {
  local round="$1" label="$2"
  shift 2
  start_round "$round" || return 1
  local out="$work/$round/$(basename "$label")"
  echo
  echo "===== $label ====="
  local code=0
  "$bin" selftest \
    --left "http://127.0.0.1:$port_left" \
    --right "http://127.0.0.1:$port_right" \
    --left-data-dir "$work/$round/data-a" \
    --right-data-dir "$work/$round/data-b" \
    --db-left "$work/$round/data-a/browser.db" \
    --db-right "$work/$round/data-b/browser.db" \
    --report "$out" \
    "$@" || code=$?
  cleanup
  return $code
}

# 每一类注入一对新服务。`selftest` 一次只做**一个**实验：语料最后一条
# `updater.rollback.success` 会让服务 `os._exit(0)`，同一对服务跑第二个实验时
# 所有请求都会变成"连不上"，而"两侧都连不上"看起来像"两侧一样"。
status=0
run_phase "phase-status"   "A1 · 状态码"                --only "状态码"             || status=$?
run_phase "phase-string"   "A2 · 字段值（字符串/布尔）"  --only "字段值：字符串"     || status=$?
run_phase "phase-number"   "A3 · 字段值（数字）"         --only "字段值：数字"       || status=$?
run_phase "phase-float"    "A4 · int vs float"          --only "类型：int"          || status=$?
run_phase "phase-missing"  "A5 · null vs 缺省字段"       --only "缺省字段"           || status=$?
run_phase "phase-null"     "A6 · null 值"               --only "null："             || status=$?
run_phase "phase-array"    "A7 · 数组多一个元素"          --only "数组："             || status=$?
run_phase "phase-db"       "B · 数据库某行某列变化"       --database                  || status=$?
# 基线：直通代理（不修改任何响应）。用 `--baseline` 表达"零注入"。
run_phase "phase-clean"    "C · 不做任何注入（基线）"     --baseline                  || status=$?

echo
if [[ "$status" -eq 0 ]]; then
  echo "selftest 全部通过；证据在 $work"
else
  echo "selftest 失败（exit $status）；证据在 $work" >&2
fi
exit "$status"
