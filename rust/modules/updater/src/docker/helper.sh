# 换容器用的函数。前面的变量由 script.rs 写好，后面接 swap.sh。
set -u
updates=/out/updates
log=$updates/docker-update.log
result=$updates/docker-update.result
mkdir -p "$updates" 2>/dev/null
# 要先在子 shell 里试：`exec` 的重定向失败会让 BusyBox ash 直接退出，换容器就不会发生。
if (exec >>"$log") 2>/dev/null; then exec >>"$log" 2>&1; fi
echo "[$(date -u '+%Y-%m-%dT%H:%M:%SZ')] starting container swap"

# 告诉新旧容器里的更新器进行到哪一步，见 outcome.rs。
tell() {
  { printf '%s\n' "$@" >"$result.tmp" && mv "$result.tmp" "$result"; } 2>/dev/null || :
}

# 开机后的秒数，改系统时间不影响它。
now() {
  read -r seconds idle </proc/uptime
  echo "${seconds%.*}"
}

ask() { timeout 20 docker exec "$name" "$@" 2>/dev/null; }

# 一个网址的正文，后面接状态码和类型。容器里设的代理不能用在本机地址上。
fetch() {
  ask sh -c 'for address in ${MT_LISTEN:-} "127.0.0.1:${PORT:-80}"; do
    curl -gs -m 5 --noproxy "*" -w "%{http_code} %{content_type}" "http://$address$1" && break
  done' sh "$1"
}

# 正文里各项检查的结果，全部通过时没有内容。
failed_checks() {
  case $1 in
    *'200 '*) ;;
    *) printf '%s\n' "$1" | sed -n 's/.*"checks":\({[^}]*}\).*/\1/p' ;;
  esac
}

# 更新前就有的问题，不能算在新容器头上。
remember_problems() {
  broken=''
  modules=$(ask mt-host ready)
  case $? in 3 | 4) broken=$(printf '%s\n' "$modules" | sed -n 1p) ;; esac
  checks=$(failed_checks "$(fetch /api/health)")
  [ -z "$broken$checks" ] || echo "更新前就不正常的，不影响这次更新：$broken $checks"
}

# 新容器现在能不能用：0 能，1 再等等，2 等也没有用。原因在 why 里。
usable() {
  modules=$(ask mt-host ready $broken)
  known=$?
  why=$(printf '%s\n' "$modules" | sed -n 2p)
  case $known in
    3) return 1 ;;
    4) return 2 ;;
    5)
      # 正在撤销没有完成的备份恢复，做完之前不能打断，也说不准要多久。
      deadline=$(($(now) + patience))
      return 1
      ;;
    # 被 timeout 结束的，BusyBox 的状态是 143。
    124 | 143)
      why='新容器没有回应'
      return 1
      ;;
  esac
  health=$(fetch /api/health)
  why=''
  case $health in
    *'200 '*) ;;
    # 换回旧容器也修不好，而新版本会指引用户恢复备份。
    *'"database_damaged"'*) ;;
    '' | *'000 ') why='网页打不开' ;;
    *尚未就绪*) why='网页一直没有准备好' ;;
    *)
      [ -n "$checks" ] && [ "$(failed_checks "$health")" = "$checks" ] ||
        why="/api/health 报告不正常：$health"
      ;;
  esac
  [ -z "$why" ] || return 1
  case $(fetch /) in
    *'200 text/html'*) return 0 ;;
  esac
  why='首页打不开'
  return 1
}

# 等新容器连续正常 $settle 秒。等不到时返回 1，原因在 why 里。
works() {
  echo "new container created; watching it for ${settle}s"
  started=$(now)
  deadline=$((started + patience))
  good=''
  while :; do
    sleep 1
    touch "$result" 2>/dev/null
    state=$(docker inspect -f '{{.State.Running}} {{.RestartCount}}' "$name" 2>/dev/null)
    at=$(now)
    waited=$((at - started))
    case $state in
      'true 0') ;;
      # 旧容器还查得到，说明 Docker 没有问题，是新容器没有了：`docker compose up` 可能留下旧的那个。
      # 否则是 Docker 一时没有回答，再问。
      '')
        if docker container inspect "$parked" >/dev/null 2>&1 &&
          ! docker container inspect "$name" >/dev/null 2>&1; then
          why='新容器被删掉了，可能是更新时执行了 docker compose up'
          echo "new container is gone after ${waited}s"
          return 1
        fi
        ;;
      true*)
        why='新容器反复重启'
        echo "new container is restart-looping after ${waited}s (restarts=${state#* })"
        return 1
        ;;
      *)
        why='新容器启动后自己退出了'
        echo "new container stopped after ${waited}s (running=${state% *})"
        return 1
        ;;
    esac
    usable
    case $? in
      0)
        : "${good:=$at}"
        [ $((at - good)) -lt "$settle" ] || break
        continue
        ;;
      1)
        good=''
        [ "$at" -ge "$deadline" ] || continue
        why="等了 $((patience / 60)) 分钟仍然不正常。$why"
        ;;
    esac
    echo "new container does not work after ${waited}s: $why"
    return 1
  done
  case $known in
    0) ;;
    *) echo '这个镜像不能报告各个模块是否就绪，只确认了网页能打开' ;;
  esac
}

# 容器一删，它自己的日志就没有了。
keep_evidence() { docker logs --tail 30 "$name" 2>&1 | sed 's/^/  | /'; }
