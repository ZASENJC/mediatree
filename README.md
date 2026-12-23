<p align="center">
  <img src="docs/assets/logo.png" alt="MediaTree" width="112" />
</p>

<h1 align="center">MediaTree</h1>

<p align="center">
  <strong>把本地视频文件夹变成一个好看、好刮削、好播放的私人媒体库。</strong><br>
  支持电影、番剧及JAV。
</p>

<p align="center">
  <strong>简体中文</strong> · <a href="README_en.md">English</a> · <a href="#快速部署">快速部署</a> · <a href="https://zasenjc.github.io/mediatree/">文档站</a> · <a href="CHANGELOG_zh-CN.md">更新日志</a>
</p>

<p align="center">
  <a href="https://github.com/ZASENJC/mediatree/blob/main/CHANGELOG_zh-CN.md"><img src="https://img.shields.io/badge/版本-1.2.00-blue?style=flat-square" alt="Version"></a>
  <a href="https://github.com/ZASENJC/mediatree/blob/main/LICENSE"><img src="https://img.shields.io/badge/许可证-MIT-green?style=flat-square" alt="License"></a>
  <img src="https://img.shields.io/badge/rust-stable-B7410E?style=flat-square&logo=rust" alt="Rust">
  <img src="https://img.shields.io/badge/react-18-61DAFB?style=flat-square&logo=react" alt="React">
  <img src="https://img.shields.io/badge/docker-amd64|arm64-2496ED?style=flat-square&logo=docker" alt="Docker">
  <a href="https://github.com/ZASENJC/mediatree-app"><img src="https://img.shields.io/badge/android-app-3DDC84?style=flat-square&logo=android&logoColor=white" alt="Android App"></a>
</p>

MediaTree 面向把电影、电视剧、动漫和私人片库保存在自己硬盘上的用户。你只需要把媒体目录挂进去，它会扫描文件、补全海报和信息，并提供浏览器播放和外部播放器串流能力，不需要搭一套复杂的媒体服务器。

> **正在使用 1.1.03 或更早的版本？** 1.2.00 把后端从 Python 换成了 Rust，需要更换完整镜像，数据和登录状态都会保留。先看[升级步骤](https://zasenjc.github.io/mediatree/guide/updates#从-python-版升级到-rust-版)，备份后再升级。

## 为什么用 MediaTree

- **文件还在原处**：用只读挂载接入现有目录，不改变你的文件结构。
- **少做手工整理**：从 TMDB、Bangumi、Javdatabase 获取海报、标题、演员、季集和详情，也会读取影片旁边的 NFO。剧集加入新的一集后自动补上资料。
- **进度不会丢**：改名或移动文件后，观看进度、收藏和标签会跟着走。磁盘掉线时不会误删影片记录。
- **找得到**：支持拼音搜索，输入 `zsdfll` 也能找到“葬送的芙莉莲”。健康检查会列出缺集、缺封面和疑似重复的影片。
- **目录浏览更直观**：文件夹页可展示 TMDB 中英文标题 Logo，单集缺少剧照时会使用文件夹横版背景补位。
- **花絮不打扰正片**：把非正片内容放进影片目录下的 `sp` 文件夹即可按花絮入库，默认隐藏，可在目录里单独显示。
- **播放器够用**：支持直链播放、拖动跳转、按需转码、AC3 自动转码、ASS/SSA 特效字幕、画中画，也能交给 IINA、mpv、VLC 播放。
- **放心更新**：自动备份数据库；新版本启动失败时自动退回上一个版本。
- **部署简单**：Docker Compose、SQLite、持久化 `./data`，支持 linux/amd64 和 linux/arm64。
- **可以扩展**：上传刮削器插件接入新的网站，导入主题换外观。

需要移动端体验时，可以配合独立 Android 客户端 [ZASENJC/mediatree-app](https://github.com/ZASENJC/mediatree-app) 使用；它可以连接 MediaTree，也可以作为独立客户端连接 Jellyfin、Emby、SMB 和 WebDAV。

## 界面预览

| 媒体库 | 播放器 |
|---|---|
| ![首页](https://img.qunq.de/file/1779640696711_home_no_text.png) | ![播放器](https://img.qunq.de/file/1779640693184_movie.png) |
| 扫描后的海报墙 | 播放、详情和字幕 |

| 浏览 | 设置 |
|---|---|
| ![浏览](https://img.qunq.de/file/1779640700855_browser.png) | ![设置页](https://img.qunq.de/file/1779640699625_settings.png) |
| 文件夹树和季集导航 | 媒体库、刮削器、备份和更新 |

## 快速部署

新建 `.env`（可以留空）和 `docker-compose.yml`，按注释改好数据目录和媒体目录后启动：

```yaml
services:
  mediatree:
    image: zasenjc/mediatree:latest
    container_name: mediatree
    restart: unless-stopped
    init: true
    stop_grace_period: 30s
    user: "${PUID:-1000}:${PGID:-1000}"
    security_opt:
      - no-new-privileges:true

    ports:
      # 左侧是宿主机访问端口，启动后打开 http://localhost:27580
      - "27580:80"

    volumes:
      # 持久化数据目录：数据库、封面、字体、备份和应用包更新都会保存在这里
      - ./data:/app/data

      # 媒体目录只读挂载；左侧改成宿主机真实路径，右侧是容器内路径
      - /path/to/your/media:/media/movies:ro
      # 需要多个媒体库时继续添加：
      # - /path/to/your/anime:/media/anime:ro

      # 可选：允许设置页执行完整 Docker 镜像更新。
      # 这会让容器获得宿主机 Docker 控制权限；普通应用包更新不需要。
      # - /var/run/docker.sock:/var/run/docker.sock

    env_file:
      - .env
    environment:
      # 容器内部服务端口，通常不需要改
      PORT: "80"

    healthcheck:
      test: ["CMD", "curl", "-fsS", "http://127.0.0.1:80/api/health"]
      interval: 30s
      timeout: 5s
      retries: 3
      start_period: 20s

    logging:
      driver: "json-file"
      options:
        max-size: "10m"
        max-file: "3"
```

启动：

```bash
docker compose up -d
```

打开 `http://localhost:27580`，创建管理员账号，再为每个媒体库选择刮削器，保存后自动开始扫描。

也可以从仓库 clone 示例配置：

```bash
git clone https://github.com/ZASENJC/mediatree.git
cd mediatree
cp .env.example .env
cp docker-compose.example.yml docker-compose.yml

# 编辑 .env 和 docker-compose.yml 后启动
docker compose up -d
```

Docker Hub 镜像：`zasenjc/mediatree:latest`

镜像自带文泉驿微米黑和思源黑体。特效字幕仍然缺字时，把字体文件放进 `data/fonts/` 即可。

## 常用配置

| 变量 | 作用 |
|---|---|
| `AUTH_USER` / `AUTH_PASS` | 预置管理员登录账号；留空时首次打开网页创建账号 |
| `PUID` / `PGID` | 容器运行用户 UID/GID；Linux/macOS 可用 `id -u` 和 `id -g` 查看 |
| `TZ` | 时区，例如 `Asia/Shanghai`；不填按 UTC |
| 媒体目录挂载 | 在 `docker-compose.yml` 的 `volumes` 中配置，例如 `/host/movies:/media/movies:ro` |
| 数据目录挂载 | 在 `docker-compose.yml` 的 `volumes` 中配置，例如 `./data:/app/data` |
| 访问端口 | 在 `docker-compose.yml` 的 `ports` 中配置，例如 `27580:80` |
| `TRUSTED_PROXIES` | 放在 Nginx、Caddy 等反向代理后面时，填代理的 IP 或网段 |
| TMDB 读访问令牌 | 在设置的“刮削器”里填写；申请方式见[文档站](https://zasenjc.github.io/mediatree/guide/configuration#获取-tmdb-读取访问令牌) |

媒体库、刮削器、自动备份等日常设置都在网页的设置里。全部选项见[配置说明](https://zasenjc.github.io/mediatree/guide/configuration)和 [.env.example](.env.example)。

## 更新

打开设置的“数据与更新”，点“检查更新”：

- **应用包更新**：点“下载并更新”，自动重启。新版本启动失败时会自动退回；用着不满意，也可以点“切换到 X”换回上一个版本。
- **需要完整镜像更新**：在宿主机执行下面两条命令。

```bash
docker compose pull
docker compose up -d
```

更新前的备份、换回旧版和从 Python 版升级的步骤，见[升级与回滚](https://zasenjc.github.io/mediatree/guide/updates)。

## 架构

后端用 Rust 编写，前端是 React + TypeScript，都在同一个容器里：

- `mt-host` 启动并看管其他进程，出问题的服务会单独重启，不影响其余功能。
- `mt-gateway` 负责登录和网页访问，`mt-storaged` 统一写入 SQLite 数据库。
- 扫描、刮削、播放、字幕、备份、更新等功能各是一个独立进程。
- 刮削器是 Wasm 插件，在隔离环境里运行，只能访问它声明的网站。

详细说明见[架构地图](docs/ARCHITECTURE.md)。

## 开发

需要 Rust stable、Node.js 22 以上和 Docker：

```bash
# 构建镜像
docker build -t mediatree:local .

# 后端检查
cd rust && cargo clippy --locked --workspace --all-targets -- -D warnings && cargo test --locked --workspace

# 前端
cd frontend && npm ci --legacy-peer-deps && npm run dev
```

完整的环境要求和检查命令见 [CONTRIBUTING.md](CONTRIBUTING.md)。想写刮削器插件，看[插件开发指南](https://zasenjc.github.io/mediatree/development/scraper-plugin-guide)。

## 文档

| 文档 | 说明 |
|---|---|
| [文档站](https://zasenjc.github.io/mediatree/) | 推荐入口，包含部署、配置、刮削、升级、API 和开发文档 |
| [文档地图](docs/README.md) | 仓库内全部文档的索引，以及每个主题以哪份为准 |
| [架构地图](docs/ARCHITECTURE.md) | 进程、模块和仓库目录 |
| [CONTRIBUTING.md](CONTRIBUTING.md) | 开发环境、检查命令与提交约定 |
| [README_en.md](README_en.md) | English README |
| [CHANGELOG_zh-CN.md](CHANGELOG_zh-CN.md) | 中文版本历史 |
| [CHANGELOG.md](CHANGELOG.md) | 英文版本历史 |
| [CLAUDE.md](CLAUDE.md) | 开发和 AI 辅助维护说明 |

## 群组 / 频道

- Telegram 群组：[加入讨论](https://t.me/mediatree_group)
- Telegram 更新通知频道：[订阅更新](https://t.me/mediatreex)

## 许可证

MIT © [ZASENJC](https://github.com/ZASENJC)
