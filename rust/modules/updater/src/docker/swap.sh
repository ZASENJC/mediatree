
# 接在 helper.sh 后面：新容器 $next 已经建好，用它换下 $name。旧容器改名为 $parked，
# 新容器确实能用才删掉。只有旧容器已经改名、原名确实属于新容器时，才会删除原名。
revive() {
  [ "$always" = 0 ] || docker update --restart always "$name" >/dev/null
  docker start "$name"
}

# 例如用户这时执行了 `docker compose up`，它只留下一个容器。
stay() {
  echo "旧容器已经不在，只能留下新容器。$rebuild"
  tell stuck "原因：${why%。}。$rebuild"
}

# 旧容器随时可能被 `docker compose up` 删掉，所以等它确实回来了，才删新容器。
rollback() {
  tell 'rolled back' "$why"
  # 先停下，让它把刚收到的内容存好。
  docker stop "$name" >/dev/null 2>&1
  docker rename "$name" "$next" >/dev/null 2>&1 || docker rm -f "$name" >/dev/null 2>&1
  finished=''
  docker rename "$parked" "$name" && revive && finished='rollback finished'
  sleep 1
  if docker container inspect "$name" >/dev/null 2>&1; then
    docker rm -f "$next" >/dev/null 2>&1
    echo "$finished"
  else
    stay
    docker rename "$next" "$name" && docker start "$name" >/dev/null
  fi
}

take_back() {
  if docker container inspect "$parked" >/dev/null 2>&1; then
    echo "$1; rolling back"
    rollback
  else
    stay
  fi
}

# 更新只拉取了指定的版本。本机的 latest 不跟着换的话，用户以后重建容器会悄悄换回旧版本。
follow_latest() {
  [ "$(docker image inspect -f '{{.Id}}' "$latest" 2>/dev/null)" = "$old_image" ] &&
    docker tag "$image" "$latest"
}

docker rm -f "$parked" >/dev/null 2>&1
printf '%s\n' "$recovery"
remember_problems
tell watching
docker stop "$name" >/dev/null 2>&1
if docker rename "$name" "$parked" && docker rename "$next" "$name"; then
  # 设为 `always` 的容器在 Docker 重启后会自己启动，那时会有两个容器同时写数据目录。
  [ "$always" = 0 ] || docker update --restart no "$parked" >/dev/null
  if failure=$(docker start "$name" 2>&1); then
    if works; then
      echo 'new container stayed up; discarding rollback container'
      if follow_latest; then note=$note_if_latest_follows; fi
      docker rm -f "$parked" >/dev/null 2>&1
      tell done "$note"
    else
      keep_evidence
      take_back 'new container did not stay up'
    fi
  else
    why="新容器启动不了：$failure"
    printf '%s' "${failure:+$failure
}"
    take_back 'new container failed to start'
  fi
else
  echo 'rename failed; keeping the current container'
  tell 'rolled back' '旧容器改不了名'
  docker rename "$parked" "$name" 2>/dev/null
  revive
  docker rm -f "$next" >/dev/null 2>&1
fi
