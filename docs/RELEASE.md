# 切换到 1.2.00 与退回

写给执行发布的维护者。一般的发布规则见[发布规则](../docs-site/development/release-policy.md)，用户怎样升级见[升级与回滚](../docs-site/guide/updates.md)。

1.2.00 必须更换完整 Docker 镜像。顺序是**先推镜像，再发 Release**：Release 一发布，所有旧版的更新页都会提示用户去拉镜像。

## 1. 提前准备

| 事项 | 做法 |
|---|---|
| 更新包签名 | 密钥已生成，名字是 `release-1`，公钥已在仓库的 `docker/keys/release-1.pub`。私钥 `release-1.pk8` 由仓库所有者保管，不进仓库，**另存一份离线备份**，并确认备份能读出来 |
| GitHub 上的密钥 | **尚未设置，发布当天由仓库所有者确认后再做。** 仓库 Settings → Secrets and variables → Actions：Secret `SIGNING_KEY_BASE64` 填 `base64 -w0 release-1.pk8` 的输出，Variable `SIGNING_KEY_ID` 填 `release-1`。没有设置时，发布工作流会在打包前停下，不会发布任何东西 |
| DockerHub | 构建镜像的机器上 `docker login`；`docker buildx ls` 里要有 `linux/arm64` |
| GitHub | `gh auth status` 里要有 `workflow` 权限，否则推不上 `.github/workflows/` 的改动 |
| 日期 | 两份 CHANGELOG 里 `1.2.00` 写的是 2026-12-23，推迟发布时改成当天 |
| 发布说明 | 写在 `.github/release-notes/1.2.00.md`，工作流会把它用作 Release 正文 |

从 1.2.00 起，镜像里带着这把公钥，没有签名或用别的密钥签名的更新包都装不上。私钥丢了，就只能换一把新密钥，再让用户换一次完整镜像；私钥泄露了也要这样做。

## 2. 给旧版留一个可以退回的镜像

旧版只有 `latest`，要在合入 `main` 之前做：合入后文档站会自动更新，里面写着可以退回 `1.1.03`；推送新镜像后，也找不到原来的 `latest` 了。在另一个目录里构建并推送 `1.1.03`：

```bash
docker buildx imagetools inspect zasenjc/mediatree:latest | tee latest-before-1.2.00.txt
git worktree add --detach ../mediatree-python 1.1.03
docker buildx build --platform linux/amd64,linux/arm64 --build-arg MEDIATREE_VERSION=1.1.03 \
  -t zasenjc/mediatree:1.1.03 --push ../mediatree-python
```

**确认**：`docker buildx imagetools inspect zasenjc/mediatree:1.1.03` 列出 `linux/amd64` 和 `linux/arm64`。

## 3. 合入 main

`main` 上 1.1.02 和 1.1.03 的内容已经在切换分支里，直接合并会在被删掉的文件上冲突。在切换分支上执行：

```bash
git fetch origin
git diff --stat 1.1.03 origin/main    # 应当没有输出，有的话先把新内容带过来
git merge -s ours origin/main -m "merge: 并入 main 的历史，内容以 1.2.00 为准"
git push origin HEAD:rust-refactor
```

等 CI 全部通过，再开 PR 合入 `main`，用“Create a merge commit”，不要 squash。

**确认**：`git diff origin/main origin/rust-refactor` 没有输出，`main` 上的 CI 全绿。文档站会自动发布，打开看一眼。

## 4. 推送新镜像

在 `main` 的最新提交上，工作区要干净：

```bash
docker build -t mediatree:local .
scripts/test-rust-image.py mediatree:local --python zasenjc/mediatree:1.1.03
scripts/push-docker-release.sh
```

**确认**：测试最后一行是 `The image works.`；`docker buildx imagetools inspect zasenjc/mediatree:1.2.00` 有两种架构，并且和 `latest` 的摘要相同。

从这时起，执行 `docker compose pull` 的用户就会换到 1.2.00。

## 5. 升级自己的服务器

按[用户的升级步骤](../docs-site/guide/updates.md)在一台真实的服务器上做一遍，先停容器并复制数据目录。

**确认**：网页里继续观看和收藏都在，设置的“服务状态”全部正常，扫描一次后影片数量不变，能播放。有问题就停在这里，按 §7 处理，此时大多数用户还没有收到提示。

## 6. 发布 Release

```bash
gh workflow run release-tag.yml --ref main
gh run watch "$(gh run list --workflow release-tag.yml --limit 1 --json databaseId --jq '.[0].databaseId')"
gh release view 1.2.00 --json assets --jq '.assets[].name'
```

**确认**：列出两个 `.tar.gz`、`.manifest.json`、`.sha256` 和 `.manifest.json.sig`；Telegram 收到通知；自己的服务器点“检查更新”，显示已是最新版本。

工作流中途失败时没有发布任何东西，修好后重新运行即可。Release 已经建好、只是通知失败时不用重跑。

## 7. 出问题时退回

**一个用户的服务器**：把 `docker-compose.yml` 里的 `image` 改成 `zasenjc/mediatree:1.1.03`，执行 `docker compose up -d`。数据不用改，也不用重新登录，升级后新增的进度和收藏都在。

**撤回整个版本**：

```bash
docker buildx imagetools create -t zasenjc/mediatree:latest zasenjc/mediatree:1.1.03
gh release edit 1.1.03 --latest
gh release edit 1.2.00 --draft     # 旧版的更新页不再提示 1.2.00
```

**确认**：`docker buildx imagetools inspect zasenjc/mediatree:latest` 的摘要和 `1.1.03` 相同；1.1.03 的更新页点“检查更新”后不再列出 1.2.00。

已经升级的用户仍在 1.2.00 上，告诉他们按上面的办法改 `image`。`main` 不用回退：问题能修就修好发 `1.2.01`；确定要长期留在 Python 版，再从标签 `1.1.03` 开分支维护。

## 8. 以后的版本

1.2.01 起可以用应用包发布，规则见[发布规则](../docs-site/development/release-policy.md)。第一次先在自己的服务器上从 1.2.00 更新、再切换回来，确认无误后再告诉用户。
