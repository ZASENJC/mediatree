#!/bin/sh
# 用一次性目录启动整套 Rust 后端，供 e2e 使用。前台运行，退出时清理。
#   E2E_PORT=39100 E2E_APP=/path/to/app sh e2e/serve-rust.sh
# E2E_APP 是 scripts/build-rust-app.sh 组装的目录；页面用仓库当前的 frontend/dist，改前端不用重新组装。
set -eu
root=$(cd "$(dirname "$0")/../.." && pwd)
port=${E2E_PORT:-39100}
app=$(cd "${E2E_APP:?设为组装好的应用目录}" && pwd)
# 内部套接字不接受组可写的上级目录，mktemp 建的正好是 0700。
work=$(mktemp -d)
pid=
# host 收到 TERM 后会先停掉自己拉起的全部进程。
trap '[ -z "$pid" ] || { kill "$pid" 2>/dev/null || true; wait "$pid" 2>/dev/null || true; }; rm -rf "$work"' EXIT
trap 'exit 0' INT TERM
mkdir -p "$work/data" "$work/app/frontend"
sh "$root/frontend/e2e/copyMedia.sh" "$root" "$work/media"
ln -s "$app/bin" "$app/modules" "$app/plugins" "$app/VERSION" "$app/manifest.json" "$work/app/"
ln -s "$root/frontend/dist" "$work/app/frontend/dist"
# 装好两个应用包，正在运行 9.9.8，供更新页来回切换。程序相同，只有版本号不同。
for version in 9.9.7 9.9.8; do
  package="$work/data/releases/$version"
  mkdir -p "$package/frontend"
  ln -s "$app/bin" "$app/modules" "$app/plugins" "$app/manifest.json" "$package/"
  ln -s "$root/frontend/dist" "$package/frontend/dist"
  echo "$version" >"$package/VERSION"
done
echo 9.9.8 >"$work/data/releases/current"
echo 9.9.7 >"$work/data/releases/previous"
# 不访问外网：刮削用仓库里录制的上游响应，更新用虚构的发布。
node "$root/frontend/e2e/releaseRecordings.mjs" "$root/fixtures/upstream" "$work/upstream"
env -u AUTH_USER -u AUTH_PASS -u TMDB_API_KEY -u TMDB_ACCESS_TOKEN \
  MEDIATREE_BASE_DIR="$work/app" DATA_DIR="$work/data" MEDIA_ROOT="$work/media" MT_RUN_ROOT="$work/run" \
  MT_LISTEN="127.0.0.1:$port" MT_NET_OFFLINE=1 MT_NET_REPLAY_DIR="$work/upstream" \
  "$work/app/bin/mt-host" &
pid=$!
wait "$pid"
