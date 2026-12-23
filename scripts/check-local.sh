#!/usr/bin/env bash
# The checks before a push that need no Docker: contracts, frontend, Rust.
# CONTRIBUTING.md lists the longer ones. Needs `npm ci --legacy-peer-deps` in frontend/.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."
for check in validate_routes validate_diff_rules validate_openapi check_diff_tests; do
  python3 -I "tools/golden/$check.py"
done

(
  cd frontend
  for script in typecheck test theme:test test:scrapers build; do
    npm run "$script"
  done
)

scripts/check-rust-locks.sh
cd rust
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo xtask check-all
cargo test --locked --workspace --no-fail-fast
