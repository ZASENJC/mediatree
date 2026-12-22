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

行数为 `src/` 下的 `.rs`，含文件内单元测试。“评审”指独立评审的当前结论，来源是[看板](rust-refactor/lanes/BOARD.md)。

### 平台

| 单元 | 行数 | 评审 | 还差什么 |
|---|---:|---|---|
| `services/host` | 15,136 | 需修改（RV-5，27 HIGH） | 重启稳定性 C13、任务与事件 C6a、宿主修复 FX-7a/b |
| `services/gateway` | 11,195 | 部分关闭（RV-1） | 接收真实模块代次 FX-1c、账号落盘 FX-1d |
| `services/storaged` | 6,193 | 阻断（RV-3，4 CRITICAL） | 恢复与写入范围 FX-5a/b；`metadata.*`、`artwork.*` 写命令 D3c/D3d |
| `services/plugin-runner` | 4,152 | 需修改（RV-4，11 HIGH） | 改走 `mt-net`，E6b |
| `crates/sdk` | 6,932 | 未记录 | 统一启动骨架 C11、任务与事件客户端 C6b |
| `crates/contracts` · `storage-api` | 10,583 | 未记录 | — |
| `crates/mt-store` | 7,365 | 未记录 | — |
| `crates/mt-ipc` | 2,912 | 通过（FX-4） | — |
| `crates/mt-fs` · `mt-net` · `mt-proc` · `mt-auth` | 4,963 | 需修改（RV-2） | FX-2、FX-3、C7b |

### 业务模块与插件

| 单元 | 路由数 | Python 来源 | 状态 | 卡 |
|---|---:|---|---|---|
| `modules/catalog` | 29 | `database.py` | **已有**，6,596 行，待 RV-6 评审 | E1c、E1d、FX-6 |
| `modules/user-state` | 3 | `database.py` | 未开始 | E2 |
| `modules/scan` | 3 | `scanner.py`、`services/folders.py` | 未开始 | E4 |
| `modules/watcher` | 0 | `watcher.py`、`auto_scrape.py` | 未开始 | E5 |
| `modules/metadata` | 27 | `scanner.py`、`scraper_plugins.py` | 未开始 | E10a–d |
| `modules/artwork` | 9 | `covers.py` | 未开始 | E11 |
| `modules/media-probe` | 1 | `stream.py` | 未开始 | E12 |
| `modules/playback` | 3 | `stream.py`、`routers/media.py` | 未开始 | E13 |
| `modules/subtitles` | 9 | `subtitles.py` | 未开始 | E14 |
| `modules/backup` | 3 | `routers/backup.py` | 未开始 | E15 |
| `modules/updater` | 5 | `updater.py` | 未开始 | E16a–c |
| `crates/mt-naming`、`mt-localmeta` | — | `anime_naming.py`、`title_match.py` | 未开始 | E3 |
| `plugins/bangumi` | — | `bangumi.py` | **已有**，3,556 行 | E8 |
| `plugins/tmdb` | — | `tmdb.py` | **已有**，1,582 行 | E7a–c |
| `plugins/javdatabase` | — | `javdb.py` | **已有**，682 行 | E9 |
| `plugins/support` | — | — | **已有**，3,577 行，其中 HTML 实体表 2,310 行由脚本生成；三个插件的共用代码 | E7a |

按路由计：101 个处理函数里，`catalog` 29 个加网关 6 个、宿主 3 个，共 38 个已有 Rust 实现，其余 63 个未开始。

### 前端

| 单元 | 状态 |
|---|---|
| `shell/`、`sdk/` | 已有，待 RV-7 评审 |
| `features/home`、`features/browse` | 已迁为独立 `FeatureModule` |
| `features/{folder,detail,favorites,login,setup,settings,player}`、`extensions/{ass,vr}` | 目录已拆分，仍随应用壳打包，待 F4b–g、F5、F6 |

## 5. 仓库目录

| 路径 | 内容 | 能不能改 |
|---|---|---|
| `backend/` | 生产后端 | 冻结，例外走 [python-drift](rust-refactor/python-drift.md) |
| `frontend/` | 前端 workspaces，结构见 [frontend/README](../frontend/README.md) | 可以，须兼容 Python 后端 |
| `rust/` | Rust 主工作区，结构见 [rust/README](../rust/README.md) | 按车道 |
| `rust/plugins/{bangumi,tmdb,javdatabase,support,examples/hello-scraper}`、`rust/tools/{contract-harness,demo-p1}` | 7 个独立 workspace，主工作区的命令扫不到；`support` 是插件共用代码，不是插件 | 按车道 |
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
| Android | 本仓库 `frontend/`（Capacitor 壳） | F8 验收新旧两种服务端 |
| 外部播放器 | — | 保留 Basic 认证（OPEN-5） |
| Windows 桌面版 | 分支 `codex/win`，未合并 | **未纳入重构计划。** 它把 Python 后端打包进安装包；Rust 版依赖 Unix 套接字与进程组，不能直接替换。处理建议见[路线图](ROADMAP.md) |
