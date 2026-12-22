#!/bin/sh
# Builds every Rust binary and plugin and lays out the application directory.
# usage: build-rust-app.sh <linux-amd64|linux-arm64> <new output directory>
# frontend/dist must already be built.
set -eu

platform="$1"
out="$2"
root="$(cd "$(dirname "$0")/.." && pwd)"
target_dir="${CARGO_TARGET_DIR:-$root/rust/target}"
export CARGO_TARGET_DIR="$target_dir"
[ -n "${CARGO_BUILD_JOBS:-}" ] || unset CARGO_BUILD_JOBS

case "$platform" in
  linux-amd64) triple=x86_64-unknown-linux-gnu ;;
  linux-arm64) triple=aarch64-unknown-linux-gnu ;;
  *) echo "unsupported platform: $platform" >&2; exit 2 ;;
esac

cd "$root/rust"
for manifest in plugins/*/plugin.json; do
  cargo build --locked --release --target wasm32-wasip2 \
    --manifest-path "$(dirname "$manifest")/Cargo.toml"
done
# Without mt-net/online every program can only replay recorded responses.
cargo build --locked --release --workspace --exclude xtask --bins --features mt-net/online --target "$triple"
cargo run --locked --release -p xtask -- bundle \
  --platform "$platform" \
  --bin-dir "$target_dir/$triple/release" \
  --wasm-dir "$target_dir/wasm32-wasip2/release" \
  --frontend "$root/frontend/dist" \
  --out "$out"
