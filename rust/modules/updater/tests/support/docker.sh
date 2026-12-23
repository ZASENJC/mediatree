#!/bin/sh
# 假的 docker。所在目录的上一级放着它的状态文件，见 support/mod.rs。
state=$(dirname "$(dirname "$0")")
value() { cat "$state/$1" 2>/dev/null || echo "$2"; }

# 助手容器的脚本带着真实的环境变量，单独存放。
if [ "$1 $2 $3" = "run -d --rm" ]; then
  for script; do :; done
  printf '%s' "$script" > "$state/script"
  echo "helper" >> "$state/calls"
  shift 3
  while [ "$1" != sh ]; do printf '%s\n' "$1" >> "$state/helper"; shift; done
  [ "$(value helper_exit 0)" = 0 ] || { echo "cannot start the helper" >&2; exit 125; }
  script=$(printf '%s' "$script" | sed "s#/out/updates#$state/out/updates#g; s/^settle=15$/settle=1/; s/^patience=300$/patience=1/; s/sleep 1$/sleep 0.05/")
  PATH="$state/bin:$PATH" setsid dash -c "echo > $state/started; $script; echo done > $state/finished" >/dev/null 2>&1 &
  # mt-proc 会在本进程退出后清理整个进程组，要等脚本进了自己的会话。
  while [ ! -e "$state/started" ]; do sleep 0.01; done
  exit 0
fi

printf '%s\n' "$*" >> "$state/calls"
case "$1" in
  pull)
    echo "latest: Pulling from ${2%%:*}"
    echo "AUTH_PASS=hunter2"
    if [ "$(value pull_exit 0)" != 0 ]; then echo "manifest unknown" >&2; exit 1; fi
    ;;
  ps) echo peer ;;
  image)
    if [ "$3" = docker:cli ]; then exit "$(value image_exit 0)"; fi
    value image.json '[{"Config":{"Env":["BUILT_IN=1"],"Labels":{"version":"1.1.01"}}}]' ;;
  inspect)
    case "$*" in
      *State.Running*) value state "true 0" ;;
      *NetworkMode*) value network_modes "" ;;
      "inspect mediatree") cat "$state/inspect.json" ;;
      *_mediatree_next) cat "$state/next.json" 2>/dev/null || exit 1 ;;
      *) echo "No such object" >&2; exit 1 ;;
    esac
    ;;
  exec)
    case "$3" in
      mt-host) value ready ""; exit "$(value ready_exit 0)" ;;
      sh)
        case "$7" in
          /) value front '200 text/html' ;;
          *) value page '{"status":"ok"}200 application/json' ;;
        esac
        ;;
    esac
    ;;
  rename) exit "$(value rename_exit 0)" ;;
  create) [ "$(value create_exit 0)" = 0 ] || { echo "address in use AUTH_PASS=hunter2" >&2; exit 125; } ;;
  start) exit "$(value start_exit 0)" ;;
esac
