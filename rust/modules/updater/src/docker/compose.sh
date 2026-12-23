
# 接在 helper.sh 后面：Compose 自己会删掉旧容器，所以换回时用旧镜像和同样的设置重建。
up() {
  docker compose -f "$1" --project-directory "$directory" --project-name "$project" up -d
}

rollback() {
  echo 'rolling back to the previous image'
  tell 'rolled back' "$why"
  up /tmp/previous.yml && echo 'rollback finished'
}

printf '%s\n' "$recovery"
docker tag "$old_id" "$old_image"
printf %s "$new_file" >/tmp/c.yml
printf %s "$old_file" >/tmp/previous.yml
remember_problems
tell watching
if ! up /tmp/c.yml; then
  why='Docker Compose 没能换上新容器'
  echo 'new container failed to start'
  rollback
elif works; then
  echo 'new container stayed up'
  tell done
else
  keep_evidence
  rollback
fi
