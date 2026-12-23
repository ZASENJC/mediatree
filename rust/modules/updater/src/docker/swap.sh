
# 接在 helper.sh 后面：新容器 $next 已经建好，用它换下 $name。旧容器改名为 $parked，
# 新容器确实能用才删掉。只有旧容器已经改名、原名确实属于新容器时，才会删除原名。
revive() {
  [ "$always" = 0 ] || docker update --restart always "$name" >/dev/null
  docker start "$name"
}

rollback() {
  tell 'rolled back' "$why"
  # 先停下，让它把刚收到的内容存好。
  docker stop "$name" >/dev/null 2>&1
  docker rm -f "$name" >/dev/null 2>&1
  docker rename "$parked" "$name" && revive && echo 'rollback finished'
}

docker rm -f "$parked" >/dev/null 2>&1
printf '%s\n' "$recovery"
remember_problems
tell watching
docker stop "$name" >/dev/null 2>&1
# 设为 `always` 的容器在 Docker 重启后会自己启动，那时会有两个容器同时写数据目录。
[ "$always" = 0 ] || docker update --restart no "$name" >/dev/null
if docker rename "$name" "$parked" && docker rename "$next" "$name"; then
  if failure=$(docker start "$name" 2>&1); then
    if works; then
      echo 'new container stayed up; discarding rollback container'
      docker rm -f "$parked" >/dev/null 2>&1
      tell done
    else
      keep_evidence
      echo 'new container did not stay up; rolling back'
      rollback
    fi
  else
    why="新容器启动不了：$failure"
    printf '%s' "${failure:+$failure
}"
    echo 'new container failed to start; rolling back'
    rollback
  fi
else
  echo 'rename failed; keeping the current container'
  tell 'rolled back' '旧容器改不了名'
  docker rename "$parked" "$name" 2>/dev/null
  revive
  docker rm -f "$next" >/dev/null 2>&1
fi
