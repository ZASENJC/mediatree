#!/bin/sh
# Every standalone Cargo workspace below rust/ has its own Cargo.lock. Lists the ones that
# no longer match; -w rewrites them without downloading anything new.
set -u
cd "$(dirname "$0")/../rust" || exit 2
status=0
for manifest in Cargo.toml plugins/*/Cargo.toml plugins/examples/*/Cargo.toml tools/contract-harness/Cargo.toml; do
  if cargo metadata --locked --format-version 1 --manifest-path "$manifest" >/dev/null 2>&1; then
    continue
  fi
  if [ "${1:-}" = -w ] && cargo metadata --offline --format-version 1 --manifest-path "$manifest" >/dev/null; then
    echo "updated rust/$manifest"
  else
    echo "out of date: rust/$manifest"
    status=1
  fi
done
exit $status
