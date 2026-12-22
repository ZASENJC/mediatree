#!/usr/bin/env bash
# Builds the Rust update packages with Docker and writes them to $1 (default: dist/).
# PLATFORMS=linux/amd64,linux/arm64  SIGNING_KEY=<name>.pk8  select targets and signing.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."
OUT="${1:-dist}"
VERSION="$(head -n 1 VERSION | tr -d '[:space:]')"
PLATFORMS="${PLATFORMS:-linux/amd64,linux/arm64}"
mkdir -p "$OUT"
OUT="$(cd "$OUT" && pwd)"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

read -r REQUIRES_IMAGE REASON < <(VERSION="$VERSION" python3 - <<'PY'
import json, os
data = json.load(open(".github/release-metadata.json", encoding="utf-8"))
entry = data.get("versions", {}).get(os.environ["VERSION"], data["default"])
print(str(bool(entry.get("requires_image_update"))).lower(), " ".join(entry["reason"].split()))
PY
)

xtask() { (cd rust && cargo run --quiet --locked -p xtask -- "$@"); }

for platform in ${PLATFORMS//,/ }; do
  dir="$WORK/${platform//\//-}"
  docker buildx build -f Dockerfile.rust --target app-dir --platform "$platform" --output "type=local,dest=$dir" .
  xtask archive --dir "$dir" --out "$OUT"
done
xtask release-manifest --dir "$OUT" --version "$VERSION" --requires-image "$REQUIRES_IMAGE" --reason "$REASON"
if [[ -n "${SIGNING_KEY:-}" ]]; then
  xtask sign --manifest "$OUT/mediatree-app-$VERSION.manifest.json" --key "$(realpath "$SIGNING_KEY")"
fi
ls -l "$OUT"
