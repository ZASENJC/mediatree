# 02 · 目标架构

## 1. 进程拓扑

```
浏览器 / Android 壳 / VLC·IINA·mpv
        │ HTTP :80（Basic / Bearer / 媒体 token / 下载 token）
        ▼
┌──────────────────────── mt-gateway ────────────────────────┐
│ 鉴权（冻结白名单） · SPA 回退 · 静态资源 · CORS · 路由表        │
│ 路由表 = ArcSwap<RouteTable>，按模块的当前代次转发            │
└─────┬──────────────────────────────────────────────────────┘
      │ UDS（原始 HTTP/1.1，按路由透传，含流式与 Range）
      ▼
 mod-catalog  mod-user-state  mod-scan  mod-watcher  mod-metadata ─┬─ plugin-runner[tmdb]
 mod-artwork  mod-media-probe mod-playback mod-subtitles            ├─ plugin-runner[bangumi]
 mod-backup   mod-updater                                           └─ plugin-runner[javdatabase] …
      │ 只读连接（mt-store + authorizer）        │ 写：类型化命令（UDS）
      ▼                                          ▼
   data/browser.db  ◀───────────────────── mt-storaged（唯一写者）

mt-host（PID 1）：监管全部进程 · 能力注册 · 代次/热替换 · 配置服务（config.json）
                  · 任务与事件（data/runtime.db） · 日志聚合（data/logs/mediatree.log）
```

- **常驻核心**：`mt-host`、`mt-gateway`、`mt-storaged`。它们只提供平台能力，不包含业务逻辑。
- **业务模块**：每个模块是一个独立进程，可以单独启停、替换、回退。
- **插件**：每个 Wasm 插件由一个独立的 `plugin-runner` 进程承载，由 `mod-metadata` 通过 host 发现并调用。
- **外部工具**：`ffmpeg` / `ffprobe` 仍以外部进程方式调用，统一通过 `mt-proc` 库启动（进程组、超时、`kill_on_drop`、并发限制）。

## 2. 模块职责与路由归属

合计 **101 个处理函数**，与 Python 一一对应。每个路由的方法、路径、鉴权级别、请求和响应结构最终以 `contracts/routes.yaml` 为准（A1 产出）。

### 2.1 核心服务

| 单元 | 职责 | 路由（数量） |
|---|---|---|
| `mt-gateway` | 鉴权、token 签发与校验、SPA、静态资源、反向代理 | `GET /api/health`、`POST /api/auth/change-password`、`POST /api/auth/login`、`POST /api/auth/setup`、`GET /api/auth/status`、`POST /api/media-token`（6）；另外新增 `POST /api/download-token`（DIFF-003），以及 `/login-logo.png`、`/site-logo.png`、`/assets/*`、`/fonts/*`、`/modules/*` 静态资源 |
| `mt-host` | 配置服务、版本、模块管理、任务、事件 | `GET/POST /api/config`、`GET /api/version`（3）；另外新增管理接口，见 [03-contracts.md](03-contracts.md#7-新增的对外管理接口) |
| `mt-storaged` | 唯一写者：命令、批量事务、租约、快照与恢复 | 无对外路由 |

### 2.2 业务模块

| 模块 | Python 来源 | 路由（数量） |
|---|---|---|
| `mod-catalog` | `database.py` 的查询与目录写操作 | `GET /api/setup/status`、`POST /api/setup/save`、`GET/POST /api/library-settings`、`GET /api/folders`、`GET /api/search`、`GET /api/movies`、`GET /api/favorites`、`GET /api/detail/{id}`、`PUT /api/folder/edit`、`POST /api/folder/delete`、`POST /api/folder/watched`、`GET/POST /api/folder/specials`、`PUT /api/movies/{id}`、`DELETE /api/movies/{id}`、`GET /api/media-roots`、`GET/POST /api/library-passwords`、`POST /api/library-verify`、`GET/POST /api/categories`、`PUT/DELETE /api/categories/{id}`、`POST /api/movies/{id}/tags`、`DELETE /api/movies/{id}/tags/{tag}`、`GET /api/review-queue`、`POST /api/review-queue/{id}/approve`、`POST /api/review-queue/clear`（29） |
| `mod-user-state` | `save_progress` / `get_progress` / `get_recent_watched` | `GET/POST /api/progress/{id}`、`GET /api/recent-watched`（3） |
| `mod-scan` | `scan_media`、`cleanup_deleted_files`、`run_scan_for_root`、`services/folders.py` | `GET /api/scan`、`GET /api/scan/status`、`GET /api/scan/log`（3） |
| `mod-watcher` | `watcher.py`、`auto_scrape.py` | 无（只发事件） |
| `mod-metadata` | `scrape_for_library`、`_apply_scraped_data`、`rescrape_*`、`search_for_scrape`、`apply_folder_scrape_result`、`scraper_plugins.py`、`scrapers/registry.py`、TMDB 透传 | `POST /api/library/clear`、`POST /api/movies/{id}/rescrape`、`POST /api/movies/{id}/manual-scrape`、`POST /api/rescrape-folder`、`POST /api/rescrape-folder-manual`、`POST /api/search-scrape`、`POST /api/apply-folder-scrape`、`POST /api/search-backdrops`、`GET /api/movies/{id}/alternative-covers`、`POST /api/javdb/fetch`、`GET /api/folder-backdrops`、`GET /api/tmdb-images/{id}`、`GET /api/tmdb-videos/{id}`、`GET /api/person/{id}`、`GET /api/person/{id}/credits`、`GET /api/person-images/{id}`、`GET /api/tmdb-reviews/{id}`、`GET /api/tmdb-keywords/{id}`、`GET /api/release-dates/{id}`、`GET /api/season-images/{sid}/{n}`、`GET /api/episode-images/{sid}/{n}/{e}`、`GET /api/scrapers`、`GET /api/scraper-plugins`、`POST /api/scraper-plugins/install`、`POST /api/scraper-plugins/{name}/enable`、`POST /api/scraper-plugins/{name}/disable`、`DELETE /api/scraper-plugins/{name}`（27） |
| `plugin-tmdb` / `plugin-bangumi` / `plugin-javdatabase` | `tmdb.py`、`bangumi.py`、`javdb.py`、`scrapers/*_scraper.py`、`auto_scraper.py` 中各数据源相关的部分 | 无（只被 metadata 调用） |
| `mod-artwork` | `covers.py`、封面相关路由 | `GET /api/cover/{id}`、`GET /api/cached-cover/{key}`、`GET /api/episode-still/{id}`、`GET /api/continue-cover/{id}`、`POST /api/continue-cover-reset/{id}`、`GET /api/thumbnail/{id}/{i}`、`POST /api/movies/{id}/cover`、`POST /api/folder/cover`、`POST /api/folder/backdrop`（9） |
| `mod-media-probe` | `stream.py` 中的探测部分 | `GET /api/media-info/{id}`（1） |
| `mod-playback` | `stream.py`、`/api/media` | `GET /api/stream/{id}`、`GET /api/media/{path}`、`GET /api/external-play/{id}.m3u`（3） |
| `mod-subtitles` | `subtitles.py`、`routers/subtitles.py` | `GET /api/subtitle-tracks/{id}`、`GET /api/subtitle/{id}/{i}`、`GET /api/subtitle-content/{id}/{i}`、`GET /api/subtitle-file/{id}/{i}/{name}`、`GET /api/subtitle-fonts`、`GET+HEAD /api/subtitle-fonts/default`、`POST /api/subtitle-fonts/upload`、`DELETE /api/subtitle-fonts/{name}`、`GET+HEAD /api/subtitle-fonts/{name}`（9） |
| `mod-backup` | `routers/backup.py` | `GET /api/backup`、`POST /api/restore`、`POST /api/restore/upload`（3） |
| `mod-updater` | `updater.py`、`routers/update.py`（不含 version） | `GET /api/update/check`、`POST /api/update/perform`、`GET /api/update/status`、`POST /api/update/rollback`、`GET /api/update/changelog`（5） |

合计：6 + 3 + 29 + 3 + 3 + 27 + 9 + 1 + 3 + 9 + 3 + 5 = **101**。

### 2.3 共享库（只放纯逻辑，不放状态）

| crate | 内容 | Python 来源 |
|---|---|---|
| `mt-naming` | 文件名解析、番号提取、季集推断、标题匹配、搜索词构造 | `anime_naming.py`、`title_match.py` |
| `mt-localmeta` | 目录跳过规则、封面/NFO 查找与解析、年份、特殊集层级、本地剧照、外挂音轨查找 | `services/folders.py`、`covers.find_local_episode_still`、`subtitles.find_external_audio_tracks` |
| `mt-auth` | token 签名/校验、PBKDF2 存储格式、下载 token | `security.py`、`auth.py`、`database._hash_password` |
| `mt-proc` | 外部进程：进程组、超时、`kill_on_drop`、信号量、stderr 截断 | `subprocess` 的各处调用 |
| `mt-net` | 出网请求：主机白名单、手动跟随重定向、响应大小上限、超时 | `config.fetch_safe_image`、httpx 的各处调用 |
| `mt-fs` | 路径安全：限定根目录、拒绝符号链接逃逸、原子写入 | `_resolve_media_path`、`_safe_local_file`、`_validate_backup_path` |
| `mt-ipc` | UDS 客户端/服务端、内部头、内部 token | 新增 |

纯逻辑库必须是确定性的：给定同样的输入（包括注入的文件系统视图），输出完全相同，这样才能直接用金标比对。

## 3. 模块间交互

模块之间**只**允许三种交互方式：

1. **调用内部 API**：通过 host 解析能力，拿到对方当前代次的 UDS 地址，再发 HTTP 请求。路径统一以 `/internal/` 开头，网关绝不对外暴露。
2. **发布 / 订阅事件**：经 host 的事件总线（持久化在 runtime.db，至少投递一次，消费者记录自己的偏移量）。
3. **读共享数据库**：只读连接，读取范围受 authorizer 限制。

### 3.1 能力与依赖

| 模块 | 提供能力（provides） | 依赖（requires，`?` 表示可选） |
|---|---|---|
| catalog | `catalog.read@1`、`catalog.write@1` | `storage.write@1`、`config.read@1` |
| user-state | `user_state@1` | `storage.write@1` |
| scan | `scan@1` | `storage.write@1`、`tasks@1`、`events@1` |
| watcher | — | `events@1`、`catalog.read@1`? |
| metadata | `metadata@1` | `storage.write@1`、`tasks@1`、`events@1`、`scraper.*`?、`artwork.fetch@1`? |
| plugin-runner[x] | `scraper.<name>@1` | `net`（受白名单限制）、`plugin-cache` |
| artwork | `artwork.fetch@1`、`artwork.serve@1` | `storage.write@1`、`media.probe@1`? |
| media-probe | `media.probe@1` | — |
| playback | `playback@1` | `media.probe@1`?、`subtitles.external@1`? |
| subtitles | `subtitles.external@1`、`subtitles.serve@1` | `media.probe@1`? |
| backup | `backup@1` | `storage.admin@1`、`host.maintenance@1` |
| updater | `updater@1` | `host.modules@1` |

规则：不允许循环依赖（host 启动时检测，发现循环就拒绝启动相关模块）；可选依赖不可用时必须降级，不得崩溃。

### 3.2 事件

| 事件 | 发布者 | 订阅者 | 用途（替代的 Python 调用） |
|---|---|---|---|
| `system.started` | host | scan | 启动扫描（替代 `run_startup_scan`） |
| `library.registered` | catalog、watcher | scan | 新媒体库首次扫描 |
| `library.settings_changed` | catalog | metadata、watcher、scan | scraper 设为 `none` 时，取消刮削并清空已刮削字段（替代 `main.py:277-281`）；刷新监听目录 |
| `setup.completed` | catalog | scan | 首次设置完成后扫描（替代 `api_setup_save` 中的 `create_task`） |
| `fs.changed` | watcher | scan | 自动扫描（溢出时合并，不丢弃，DIFF-005） |
| `scan.completed` | scan | metadata | 本地扫描完成后开始刮削 |
| `metadata.applied` | metadata | artwork | 下载并压缩封面（DIFF-008） |
| `playback.progress_saved` | user-state | artwork | 生成续播截图（替代 `BackgroundTasks`） |
| `config.changed` | host | 所有模块 | 刷新运行时配置 |
| `plugins.changed` | metadata | metadata（其他代次） | 刷新刮削器注册表 |
| `module.state_changed` | host | gateway、updater、前端（经 `/api/events`） | 降级提示、热替换进度 |
| `database.restored` | backup | 所有业务模块、前端（经 `/api/events`） | 恢复备份后作废旧的影片 ID、租约和缓存，中断进行中的扫描与刮削 |

事件处理器必须是**幂等**的，因为同一事件可能被投递多次。

## 4. 降级规则

模块不可用（停用、崩溃、熔断、依赖缺失）时：

- **该模块拥有的路由**：网关直接返回 `503`，响应体为 `{"detail": "模块暂不可用", "code": "module_unavailable", "module": "<id>"}`。保留 FastAPI 的 `detail` 字段，旧前端也能正常显示错误。
- **依赖它的模块**：按下表降级，不得崩溃，也不得返回 500。

| 不可用的模块 | 对外表现 |
|---|---|
| catalog | 列表、详情等页面显示模块不可用；直接播放 URL 仍然可用（playback 自己读取 `movies.path`） |
| user-state | 进度保存返回 503，前端在本地暂存并重试；列表中的进度仍可显示（catalog 只读 `user_data`） |
| scan | 手动扫描返回 503；`fs.changed`、`scan` 相关事件在事件总线中积压，模块恢复后继续处理 |
| watcher | 不再自动扫描；手动扫描不受影响 |
| metadata | 刮削相关路由返回 503；`scan.completed` 积压，恢复后补刮；`/api/scan/status` 中刮削阶段显示 `metadata_unavailable: true` |
| plugin-x | metadata 在回退链中跳过该来源，记录 `plugin_unavailable`；手动指定该来源时返回 503，`code: "plugin_unavailable"` |
| artwork | 封面路由返回 503，前端显示占位图；`metadata.applied` 积压，恢复后补下载 |
| media-probe | `/api/media-info` 返回 503，前端回退到直接播放；转码响应不带 `X-Content-Duration`；内嵌字幕列表为空，外挂字幕不受影响 |
| playback | 无法播放；其他功能不受影响 |
| subtitles | 播放时没有字幕；`external-play` 生成的 m3u 不含字幕行 |
| backup | 备份恢复返回 503 |
| updater | 更新面板返回 503；`/api/version` 由 host 提供，不受影响 |
| storaged | 所有写操作返回 503 `code: "storage_unavailable"`；读不受影响；host 立即重启它 |
| gateway | host 立即重启；如果启用了 SO_REUSEPORT 交接（P5 可选），升级网关时不中断服务 |
| host | 它是 PID 1，host 退出就是容器退出，由 Docker 的 restart 策略拉起；host 本身不支持热替换 |

## 5. 数据与状态归属

| 存储 | 写者 | 读者 | 内容 |
|---|---|---|---|
| `data/browser.db` | `mt-storaged` | 所有被授权的模块（只读） | 沿用 Python 的全部表，**表结构保持不变** |
| `data/runtime.db` | `mt-host` | host（模块通过 host API 访问） | 模块注册、代次、任务、检查点、事件及消费偏移、更新记录 |
| `data/plugins/cache/<name>.db` | 对应的 `plugin-runner` | 同一个进程 | 刮削缓存（可以随时丢弃） |
| `data/config.json` | `mt-host`（原子写入，DIFF-006） | host → 推送给各模块 | 与 Python 字段相同 |
| `data/covers/`、`data/stills/` | artwork | artwork、backup；metadata 只读 `covers/`，判断封面是否还在（DIFF-042） | 缓存键与 Python 完全相同 |
| `data/fonts/` | subtitles | subtitles | 上传的字体 |
| `data/logs/mediatree.log` | host（聚合各进程 stdout/stderr） | scan（`/api/scan/log`） | 保留按大小轮转（2 MB × 3） |
| `data/releases/`、`data/updates/` | updater | updater、entrypoint | 布局见 [05-data-compat.md](05-data-compat.md#6-data-目录布局) |
| `data/modules/<id>/<sha>/` | updater（暂存）、host（激活） | host | 热替换暂存的模块二进制与功能包 |

## 6. 仓库目录布局

```
rust/
  Cargo.toml                    # workspace（所有者：总协调）
  crates/
    contracts/                  # 路由 DTO、ModuleManifest、事件、错误（所有者：契约负责人）
    storage-api/                # storaged 命令定义（所有者：契约负责人 + D 车道）
    sdk/                        # Module trait、进程内/独立进程两种运行方式、内部客户端
    mt-ipc/ mt-proc/ mt-net/ mt-fs/ mt-auth/ mt-naming/ mt-localmeta/ mt-store/
  services/
    host/ gateway/ storaged/ plugin-runner/
  modules/
    catalog/ user-state/ scan/ watcher/ metadata/ artwork/ media-probe/
    playback/ subtitles/ backup/ updater/
  plugins/
    wit/                        # mediatree:scraper@1（所有者：契约负责人）
    tmdb/ bangumi/ javdatabase/ examples/hello-scraper/
  tools/
    contract-harness/           # 双跑对比工具
    fixture-gen/                # 夹具媒体生成
  xtask/                        # check-deps、check-sql、check-owners、bundle、sign
contracts/
  routes.yaml  openapi.yaml  manifest.schema.json  events.schema.json  errors.md
fixtures/
  media/          # 由 fixture-gen 生成，不提交大文件；提交生成脚本与清单
  db/             # 金标数据库（小体积 SQLite，脱敏）
  http-corpus/    # 录制的请求/响应
  upstream/       # 录制的 TMDB / Bangumi / Javdatabase 响应
  golden/         # 纯函数金标 JSON
tools/golden/     # 在冻结的 Python 上生成金标的脚本（python3.11 -I）
frontend/
  package.json    # npm workspaces 根
  shell/  sdk/  features/{home,browse,folder,detail,favorites,settings,login,setup}/
  extensions/{ass,vr}/
  dist/           # 对外输出布局保持不变：index.html、assets/、fonts/、modules/
docs/rust-refactor/
backend/          # 冻结的 Python，切换完成后由 G7 移除
```

## 7. 资源与限制

- **Wasm 插件**：`wasmtime` 的 `StoreLimits` 限制内存（默认 64 MiB），fuel/epoch 限制执行时间（单次调用默认 30 秒），每个插件有并发上限（默认 4），单个 HTTP 响应体上限 8 MiB，宿主的网络调用单独设超时，并支持取消。
- **原生模块**：清单中的 `resources` 只是建议值。host 监控每个进程的 RSS，超过软上限时在空闲时段重启该模块；**不承诺**容器级内存耗尽时的隔离效果（多进程共享容器的 cgroup 上限）。
- **外部进程**：`mt-proc` 对 ffprobe 默认限制并发 4 个、单次 15 秒超时；截图 ffmpeg 默认并发 2 个、20 秒超时；转码默认**不限并发**（保持现状），记录活动数量供后续优化参考。
- **网关超时**（按路由配置）：普通 JSON 接口 120 秒；`/api/scan`、`/api/stream/*`、`/api/media/*`、`/api/backup`、`/api/restore*`、`/api/update/perform` 不设上限。
