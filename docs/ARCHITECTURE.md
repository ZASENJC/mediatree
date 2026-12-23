# 架构地图

> 更新：2026-12-22，对应 `codex/rust-refactor-w2@d88ae2f`。
> 本页回答三件事：现在生产跑的是什么、要变成什么、已经走到哪。规则与细节以链接到的文档为准；本页与它们冲突时，以它们为准并请修正本页。

## 1. 两套后端并存，只有一套在生产

| | 生产版（Python） | 目标版（Rust） |
|---|---|---|
| 代码 | `backend/app/`，14,371 行 | `rust/`，见 §4 |
| 状态 | 冻结在 `7975fff`（版本 `1.1.01`），只接受安全与数据损坏修复 | W2-0 平台整固，11 个业务模块完成 1 个 |
| 进程 | 单容器单进程 | 单容器多进程，`mt-host` 为 PID 1 |
| 数据 | `data/browser.db`、`data/config.json` | 同一份数据、表结构不变，另加 `data/runtime.db` |
| 前端 | 同一个 `frontend/`，两套后端都必须能用 | 同左 |

切换方式是一次完整镜像更新，两套后端不会同时写正式数据（[ADR-001](rust-refactor/00-decisions.md)）。

## 2. 生产版

```mermaid
flowchart TB
  client["浏览器 / Android / VLC·IINA·mpv"] -->|HTTP| mw["AuthMiddleware<br/>security.py"]
  mw --> api["main.py + routers/<br/>101 个处理函数"]
  mw --> spa["React 静态站点"]
  api --> scan["scanner.py / auto_scrape.py / watcher.py"]
  api --> play["stream.py / subtitles.py"]
  api --> upd["updater.py"]
  scan --> scr["scrapers/ · tmdb · bangumi · javdb"]
  scan --> db[("browser.db")]
  api --> db
  play --> ff["ffmpeg / ffprobe"]
  scr --> net["TMDB · Bangumi · Javdatabase"]
  upd --> dk["Docker / GitHub Release"]
```

逐文件职责见根目录 [CLAUDE.md](../CLAUDE.md) 的 Architecture 一节；已知缺陷见 [01-findings](rust-refactor/01-findings.md)。

## 3. 目标版

```mermaid
flowchart TB
  client["浏览器 / Android / VLC·IINA·mpv"] -->|HTTP| gw["mt-gateway<br/>鉴权 · 反向代理 · 静态资源"]
  host["mt-host（PID 1）<br/>监管 · 配置 · 任务与事件"] -.监管.-> gw
  host -.监管.-> mods
  host -.监管.-> st
  gw -->|UDS，原始 HTTP| mods["业务模块 × 11<br/>每个一个进程"]
  mods -->|只读连接| db[("browser.db")]
  mods -->|类型化写命令| st["mt-storaged<br/>唯一写者"]
  st --> db
  host --> rt[("runtime.db / config.json")]
  mods -->|metadata 调用| pr["plugin-runner × N<br/>Wasm 沙箱"]
  pr --> net["TMDB · Bangumi · Javdatabase"]
  mods -->|playback / artwork 等| ff["ffmpeg / ffprobe"]
```

改代码前要记住的四条边界：

1. **写只有一个入口。** 模块只读打开数据库，写入一律发命令给 `mt-storaged`。
2. **模块互不依赖。** 只通过内部 API、事件、只读共享库三种方式交互。
3. **鉴权只在网关。** 公开路由白名单写死在网关代码里，模块不能自己声明公开。
4. **外部动作走共享库。** 进程用 `mt-proc`，出网用 `mt-net`，路径用 `mt-fs`。

完整定义：[02-architecture](rust-refactor/02-architecture.md)（拓扑、路由归属、降级规则）、[03-contracts](rust-refactor/03-contracts.md)（接口）、[04-hot-swap](rust-refactor/04-hot-swap.md)（热替换）、[05-data-compat](rust-refactor/05-data-compat.md)（数据兼容）。

## 4. 完成度

截至 2026-12-23，只算已合入 `rust-refactor` 的部分。未合并的进度见[看板 §0](rust-refactor/lanes/BOARD.md)。

### 平台

| 单元 | 状态 | 还差什么 |
|---|---|---|
| `services/host` | 可用，已评审并复验 | — |
| `services/gateway` | 可用，已评审 | — |
| `services/storaged`、`crates/{mt-store,storage-api}` | 可用，已评审 | — |
| `services/plugin-runner` | 可用，已评审 | — |
| `crates/sdk`、`mt-ipc`、`mt-fs`、`mt-net`、`mt-proc`、`mt-auth` | 可用 | — |

### 业务模块与插件

| 单元 | 路由数 | Python 来源 | 状态 |
|---|---:|---|---|
| `modules/catalog` | 31 | `database.py` | 完成 |
| `modules/user-state` | 3 | `database.py` | 完成 |
| `modules/scan` | 3 | `scanner.py`、`services/folders.py` | 完成；复验新发现的 3 条少见改名情况修改中 |
| `modules/watcher` | 0 | `watcher.py`、`auto_scrape.py` | 完成 |
| `modules/metadata` | 27 | `scanner.py`、`scraper_plugins.py` | 完成，已评审 |
| `modules/artwork` | 9 | `covers.py` | 完成 |
| `modules/media-probe` | 1 | `stream.py` | 完成 |
| `modules/playback` | 3 | `stream.py`、`routers/media.py` | 完成 |
| `modules/subtitles` | 11 | `subtitles.py` | 完成 |
| `modules/backup` | 9 | `routers/backup.py` | 完成，已评审并复验 |
| `modules/updater` | 5 | `updater.py` | 完成，更新演练 15 项通过；复验新发现的 2 条完整镜像更新问题修改中 |
| `crates/mt-naming`、`mt-localmeta` | — | `anime_naming.py`、`title_match.py` | 完成 |
| `plugins/{bangumi,tmdb,javdatabase}` | — | `bangumi.py`、`tmdb.py`、`javdb.py` | 完成；共用代码在 `plugins/support` |

`catalog`、`subtitles` 与 `backup` 的路由数含新增接口。

### 前端

| 单元 | 状态 |
|---|---|
| `shell/`、`sdk/` | 完成，已评审 |
| `features/home`、`features/browse` | 完成，独立 `FeatureModule` |
| `features/{folder,detail,favorites,health,login,setup,settings,player}`、`extensions/{ass,vr}` | 功能完成，已评审，键盘与大页面的改进进行中；随应用壳一起打包（首个 Rust 版不做热替换，R-2） |

## 5. 仓库目录

| 路径 | 内容 | 能不能改 |
|---|---|---|
| `backend/` | 生产后端 | 冻结，例外走 [python-drift](rust-refactor/python-drift.md) |
| `frontend/` | 前端 workspaces，结构见 [frontend/README](../frontend/README.md) | 可以，须兼容 Python 后端 |
| `rust/` | Rust 主工作区，结构见 [rust/README](../rust/README.md) | 按车道 |
| `rust/plugins/{bangumi,tmdb,javdatabase,support,examples/hello-scraper}`、`rust/tools/contract-harness` | 6 个独立 workspace，主工作区的命令扫不到；`support` 是插件共用代码，不是插件 | 按车道 |
| `contracts/` | 路由、OpenAPI、清单与事件 schema、差异规则 | 须先有 CCR |
| `fixtures/` | 金标数据库、请求语料、上游录制、夹具媒体清单 | 只能由 `tools/golden/` 重新生成 |
| `tools/golden/` | 在冻结 Python 上生成与校验金标的脚本 | 可以 |
| `docs/` | 仓库文档，见[文档地图](README.md) | 可以 |
| `docs-site/` | 面向用户的文档站（中 / 英 / 日） | 可以 |
| `docker/`、`Dockerfile`、`scripts/`、`.github/` | 生产版的镜像、发布与 CI | 切换前保持 Python 版可发布 |

## 6. 部署形态与其他客户端

| 消费者 | 位置 | 与重构的关系 |
|---|---|---|
| Docker 部署 | 本仓库 | 切换目标 |
| Android 客户端 | 独立仓库 `ZASENJC/mediatree-app`（Kotlin） | 不用改。它用到的 24 种请求在新旧两版上状态、字段类型一致（2026-12-23）；本仓库的 Capacitor 配置没有提交 Android 工程 |
| 外部播放器 | — | 保留 Basic 认证（OPEN-5） |
| Windows 桌面版 | 本地分支 `rr/win-client`（基于 `codex/win`），待推送 | 已改为只连接远程服务器的客户端（ADR-020 R-6）。逻辑与接口在 Linux 上对新旧两种服务端测过；还没有在 Windows 上编译和运行 |
