# 发布规则

这一页写给维护者。普通用户看[升级与回滚](/guide/updates)。

## 两种发布方式

| 方式 | 什么时候用 |
| --- | --- |
| 应用包 | 只改了程序、前端或内置插件 |
| 完整镜像 | 改了 `Dockerfile`、系统组件、ffmpeg、字体、运行用户或启动层，或者其他只换应用包不安全的情况 |

两种方式共用一个版本号，格式是 `0.0.00`，不带 `v`，按顺序递增。

普通 push 不会触发发布。只有准备发布时，才手动运行 `.github/workflows/release-tag.yml`。

在 `.github/release-metadata.json` 里写明这个版本是否需要完整镜像，以及原因。用户会在更新页看到。

## 应用包

用 `scripts/build-rust-package.sh` 构建，不要另写打包流程：

```bash
SIGNING_KEY=/path/to/key.pk8 scripts/build-rust-package.sh dist
```

会得到：

| 文件 | 内容 |
| --- | --- |
| `mediatree-app-<版本>-linux-amd64.tar.gz` | x86_64 应用包 |
| `mediatree-app-<版本>-linux-arm64.tar.gz` | ARM64 应用包 |
| `mediatree-app-<版本>.manifest.json` | 清单：是否需要完整镜像、各应用包的校验值 |
| `mediatree-app-<版本>.manifest.json.sig` | 清单的签名，设置了 `SIGNING_KEY` 时才有 |
| `mediatree-app-<版本>.sha256` | 各应用包的校验值 |

全部上传到 GitHub Release，少一个用户就可能更新不了。

镜像里带有公钥时，没有签名或签名不符的应用包一律不能安装。私钥不要放进仓库。

## 镜像

每次发布都要在本机用 `scripts/push-docker-release.sh` 构建并推送 `zasenjc/mediatree:latest`，让新用户装到最新版本。完整镜像发布还要推送版本号标签。镜像不由 GitHub Actions 推送。

镜像默认只带文泉驿微米黑和前端自带的思源黑体。确实需要完整的 Noto CJK 或 emoji 字体时，才设置 `INCLUDE_FULL_CJK_FONTS=true` 或 `INCLUDE_EMOJI_FONT=true`。

## 发布说明

- GitHub Release 写给用户看：有什么变化、怎么升级。内容取自 `.github/release-notes/<版本>.md`；没有这个文件时，用 `CHANGELOG_zh-CN.md` 里对应版本的一节。
- 实现细节、配置变化和测试记录写进 `CHANGELOG.md` 与 `CHANGELOG_zh-CN.md`。

## 发布前检查

- 后端和前端的检查全部通过，见[开发指南](/development/#检查)。
- 对着新镜像跑过 `scripts/test-rust-image.py`。
- 从上一个版本更新、再换回来，数据都正常。
- 旧版本能打开新版本用过的数据库。换回旧版靠的就是这一点。
- README、更新日志和文档站与当前行为一致。

## 文档站

文档站由 `.github/workflows/docs-pages.yml` 单独发布到 GitHub Pages，不会创建 Release，也不会更新镜像。
