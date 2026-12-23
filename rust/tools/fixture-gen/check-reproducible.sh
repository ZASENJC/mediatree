#!/usr/bin/env bash
# A4 · 干净环境可复现性自检。
#
# 任务卡 A4 的验收要求：「在干净环境中两次生成的清单 sha256 一致」。
# 本脚本实际执行两遍**独立**的生成：
#   1. 两个全新的临时目录（不复用任何已有产物）；
#   2. 每次生成前输出目录为空，属于真正的干净环境；
#   3. 比对 MANIFEST.json 的 sha256、按相对路径汇总的全部文件 sha256、整树 diff。
#
# 用法：bash rust/tools/fixture-gen/check-reproducible.sh
# 退出码 0 = 两次生成完全一致；非 0 = 不一致，脚本会打印差异。

set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$HERE/../../.." && pwd)"
PYTHON="${PYTHON:-python3.11}"

RUN_DIR="$(mktemp -d "${TMPDIR:-/tmp}/mediatree-a4-repro.XXXXXX")"
A="$RUN_DIR/run-a"
B="$RUN_DIR/run-b"
cleanup() { rm -rf "$RUN_DIR"; }
trap cleanup EXIT

# 按**相对路径** + 内容 sha256 汇总，避免绝对路径混进摘要。
tree_digest() {
  "$PYTHON" - "$1" <<'PY'
import hashlib, sys
from pathlib import Path

root = Path(sys.argv[1])
digest = hashlib.sha256()
for path in sorted((p for p in root.rglob("*") if p.is_file()), key=lambda p: p.relative_to(root).as_posix()):
    rel = path.relative_to(root).as_posix()
    file_hash = hashlib.sha256(path.read_bytes()).hexdigest()
    digest.update(f"{rel}\0{file_hash}\n".encode("utf-8"))
print(digest.hexdigest())
PY
}

echo "== A4 夹具可复现性检查 =="
echo "repo:   $REPO_ROOT"
echo "temp:   $RUN_DIR"
echo "ffmpeg: $(ffmpeg -hide_banner -version | head -1)"
echo

echo "-- 第一次生成（干净目录 A） --"
mkdir -p "$A"
"$PYTHON" "$HERE/generate.py" --out "$A"
echo
echo "-- 第二次生成（干净目录 B） --"
mkdir -p "$B"
"$PYTHON" "$HERE/generate.py" --out "$B"
echo

SHA_A="$(shasum -a 256 "$A/MANIFEST.json" | awk '{print $1}')"
SHA_B="$(shasum -a 256 "$B/MANIFEST.json" | awk '{print $1}')"
TREE_A="$(tree_digest "$A")"
TREE_B="$(tree_digest "$B")"

echo "-- MANIFEST.json sha256 --"
echo "A: $SHA_A"
echo "B: $SHA_B"
echo "-- 整树（相对路径 + 内容）sha256 --"
echo "A: $TREE_A"
echo "B: $TREE_B"

if diff -r "$A" "$B" >/dev/null; then
  echo "-- 整树 diff: 无差异 --"
  TREE=ok
else
  echo "-- 整树 diff: 存在差异 --"
  diff -r "$A" "$B" || true
  TREE=fail
fi
echo

"$PYTHON" "$HERE/verify.py" --manifest "$A/MANIFEST.json"
echo
"$PYTHON" "$HERE/verify.py" --manifest "$B/MANIFEST.json"
echo

if [ "$SHA_A" = "$SHA_B" ] && [ "$TREE_A" = "$TREE_B" ] && [ "$TREE" = "ok" ]; then
  echo "PASS: 两次生成的 MANIFEST.json 与全部文件 sha256 完全一致"
  exit 0
fi

echo "FAIL: 两次生成不一致"
exit 1
