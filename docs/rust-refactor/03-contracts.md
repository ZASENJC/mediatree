# 03 · 契约

契约是各车道并行工作的唯一接口。**任何契约改动都必须先走 CCR**（[ccr/_TEMPLATE.md](ccr/_TEMPLATE.md)），由契约负责人批准并升版本号后才能实现。本文件是规范草案；C2 / A1 / A3 任务卡负责把它落成机器可读文件（`contracts/*`、`rust/crates/contracts`、`frontend/sdk`）。机器可读文件与本文冲突时，以通过 CCR 的机器可读文件为准，同时回写本文。

## 1. 对外 HTTP 契约

- **权威来源**：`contracts/routes.yaml`（A1 产出）+ `contracts/openapi.yaml`（A3 产出）。
- `routes.yaml` 中每条路由需列出：`id`、`method`、`path`（axum 语法）、`owner`（模块 id）、`auth`（`public` | `app` | `media` | `download`）、`timeout_ms`（`0` 表示不限）、`stream`（布尔）、`python_handler`（`file:line`）、`frontend_callers`（`endpoints.ts` 方法名列表）、`request`（query/path/body 结构）、`responses`（状态码 → 结构）、`diffs`（DIFF 编号列表）。
- host 启动模块时，校验模块清单里的 `routes` 与 `routes.yaml` 中该 owner 的路由**完全一致**，不一致就拒绝激活。这一条保证模块无法私自新增路由，也无法私自把路由改成公开。
- **公开白名单**冻结在 `mt-gateway` 源码里（来源：`security.py:37-44`）。`routes.yaml` 中 `auth: public` 的条目必须与白名单逐条对应，CI 用 `xtask check-public` 检查。

### 1.1 错误响应信封（必须兼容 FastAPI）

| 场景 | 状态码 | 响应体 |
|---|---|---|
| 业务错误（Python 中的 `HTTPException`） | 原状态码 | `{"detail": "<原文>"}`，`detail` 文本逐字保持一致 |
| 参数校验失败（路径参数或 query 类型不对、JSON 无法解析） | 422 | `{"detail": [{"type", "loc", "msg", "input", …}]}`，结构以 A6 录制结果为准 |
| 未鉴权 | 401 | `{"detail": "Unauthorized"}`；非 `/api` 路径改写为返回 `index.html` |
| 模块不可用 | 503 | `{"detail": "模块暂不可用", "code": "module_unavailable", "module": "<id>"}` |
| 存储不可用 | 503 | `{"detail": "存储服务暂不可用", "code": "storage_unavailable"}` |
| 插件不可用 | 503 | `{"detail": "刮削插件暂不可用", "code": "plugin_unavailable", "plugin": "<name>"}` |
| 未处理异常 | 500 | `{"detail": "Internal Server Error"}`（不返回堆栈） |

新增的 `code` 字段只出现在新增的 503 场景里，不影响旧前端读取 `detail`。

### 1.1.1 谁来拒绝"空名"这类请求（C5/E14 的边界）

有些 404 是**白名单命中但资源不存在**，例如 `GET /api/subtitle-fonts/`（尾斜杠空名，DIFF-048）与 `DELETE` 同 URL（DIFF-054）。

**归属规则：由拥有该路由的模块返回 404，网关不特判。**

理由：
- 网关的职责是鉴权、路由、透传（ADR-007），它不知道 `/api/subtitle-fonts/` 之后是"字体库"这种业务概念；
- 让网关特判等于把白名单谓词和资源语义耦合，下一个类似路径（例如 `/api/scraper-plugins/`）又要再加一条；
- 白名单谓词 7（`/api/subtitle-fonts/` 前缀 + GET/HEAD）**仍然放行**——放行不等于 200，模块返回 404 完全合法。

因此 E14 必须在 handler 里对空名返回 **404**，不要指望网关拦。同理 DIFF-054 的 DELETE 也在模块内判定。

### 1.2 序列化规则

- 字段名、字段顺序（前端测试可能依赖）、空值表示（`null` 和缺省字段的区别）、数字类型（`int` 还是 `float`，例如 `duration`、`position`）、排序与分页语义，都以 A6 录制的 Python 响应为准。
- 布尔值保持 Python 原样：有些接口返回 `0/1`，有些返回 `true/false`，**不得统一修正**。
- JSON TEXT 列（`cast`、`crew`、`local_metadata`、`external_audio_tracks`、`review_candidates`、`categories.movie_ids`）写入时必须与 Python 的 `json.dumps(..., ensure_ascii=False)` 逐字节一致：分隔符为 `", "` 和 `": "`，非 ASCII 字符原样输出。`mt-store` 提供 `py_json_dumps()`，用于完全复现这一格式。

## 2. 模块清单 ModuleManifest（`module.json`）

```json
{
  "schema": 1,
  "id": "catalog",
  "kind": "native-module",
  "version": "1.2.00",
  "platform": ["linux-amd64", "linux-arm64"],
  "entry": "bin/mod-catalog",
  "protocol": { "ipc": "http1-uds@1", "contracts": ">=1.0.0, <2.0.0", "sdk": "1" },
  "provides": ["catalog.read@1", "catalog.write@1"],
  "requires": [
    { "cap": "storage.write@1" },
    { "cap": "config.read@1" },
    { "cap": "artwork.serve@1", "optional": true }
  ],
  "routes": [
    { "id": "folders.list", "method": "GET", "path": "/api/folders", "auth": "app", "timeout_ms": 120000, "stream": false }
  ],
  "events": { "publish": ["library.settings_changed", "library.registered", "setup.completed"], "subscribe": ["config.changed"] },
  "storage": {
    "read": { "movies": ["*"], "tags": ["*"], "user_data": ["*"], "library_settings": ["*"] },
    "commands": ["catalog.*"]
  },
  "permissions": {
    "fs": [{ "path": "$MEDIA_ROOT", "mode": "ro" }],
    "net": [],
    "exec": []
  },
  "config_keys": [],
  "state_version": 1,
  "resources": { "rss_soft_mb": 128 },
  "health": { "ready_timeout_ms": 10000 },
  "drain": { "mode": "requests", "timeout_ms": 30000 },
  "hot_swap": "allowed",
  "files": [{ "path": "bin/mod-catalog", "sha256": "…" }],
  "signature": { "alg": "ed25519", "key_id": "mediatree-release-1", "sig": "…" }
}
```

| 字段 | 规则 |
|---|---|
| `kind` | `native-module` / `core-service` / `wasm-plugin` / `frontend-feature` / `frontend-extension`。`core-service` 可以不声明对外路由（[CCR-005](ccr/CCR-005-core-service-without-routes.md)） |
| `version` | 与应用包版本相同（ADR-009） |
| `provides` / `requires` | 能力字符串的格式为 `name@major`。host 只按 major 匹配；可选依赖缺失时模块仍可启动 |
| `routes[].auth` | `public` 只允许出现在网关冻结白名单中的路径上 |
| `storage.read` | 生成 authorizer 规则：表名 → 允许读取的列（`*` 表示全部）。不在列表里的表直接拒绝 |
| `storage.commands` | 允许调用的 storaged 命令名前缀 |
| `permissions.fs` | 只用于审计。原生模块的文件访问由 `mt-fs` 限定根目录，并由评审检查；**原生模块不做操作系统级沙箱**（可信发布来源，签名校验） |
| `permissions.net` | 出网主机白名单，由 `mt-net` 执行 |
| `permissions.exec` | 允许执行的外部程序（`ffmpeg`、`ffprobe`、`docker`、`sh`），由 `mt-proc` 执行 |
| `config_keys` | 可以读取的配置键；敏感键（`tmdb_access_token`、`tmdb_api_key`、`auth_*`）必须显式列出 |
| `state_version` | 模块持久状态（检查点、私有缓存）的格式版本。新旧代次的 `state_version` 不同时，不允许热替换，只能停服切换 |
| `drain.mode` | `requests`：等待进行中的请求结束；`tasks`：在任务检查点交接（scan / metadata / backup / updater） |
| `hot_swap` | `allowed` 或 `restart-only`（host、storaged 固定为 `restart-only`；backup 和 updater 在执行任务期间也视为 `restart-only`） |
| `signature` | 对“去掉 `signature` 字段后、按 JCS 规范化的 JSON”签名。公钥内置在镜像中 `/opt/mediatree/keys/` |

`contracts/manifest.schema.json` 由 C2 产出，CI 对所有 `module.json` 做 schema 校验。

## 3. 进程间约定（IPC）

### 3.1 进程启动
host 启动每个进程时设置如下环境变量：

| 变量 | 含义 |
|---|---|
| `MT_MODULE_ID`、`MT_GEN` | 模块 id 与代次（单调递增整数） |
| `MT_SOCKET` | 该进程要监听的 UDS 路径，固定为 `/run/mediatree/<id>/<gen>.sock` |
| `MT_HOST_SOCKET`、`MT_STORAGED_SOCKET` | host 与 storaged 的地址 |
| `MT_INTERNAL_TOKEN` | 每次启动随机生成的 32 字节令牌（hex），用来证明请求来自网关或 host |
| `MT_DATA_DIR`、`MT_MEDIA_ROOT`、`MT_DB_PATH`、`MT_RUNTIME_DB_PATH` | 路径 |
| `MT_LOG_FORMAT` | `json`，日志写到 stdout，由 host 统一聚合 |

`/run/mediatree` 目录权限为 0700，属主是运行用户（uid 1000）。

### 3.2 网关 → 模块
- 使用 HTTP/1.1 over UDS，原样透传方法、路径、query、请求体和 Range 等头部，响应以流的方式回传。
- 网关**先删掉**客户端带来的所有 `X-MT-*` 头，再注入以下头部：

| 头 | 含义 |
|---|---|
| `X-MT-Internal-Token` | 内部令牌。SDK 中间件会拒绝没有这个头、或令牌不匹配的请求 |
| `X-MT-Auth` | `public` / `app` / `media` / `download`，表示网关的鉴权结果 |
| `X-MT-Request-Id` | ULID，贯穿所有日志 |
| `X-MT-Gen` | 目标代次 |
| `X-Forwarded-Proto`、`X-Forwarded-Host`、`X-Forwarded-Port`、`X-Forwarded-For` | 用于还原外部可见的地址（`external-play` 的 m3u 里要写外部地址，并沿用 `0.0.0.0` → `127.0.0.1` 的改写规则） |

- 模块只实现业务逻辑，**不做鉴权**；但必须检查 `X-MT-Auth` 是否满足该路由在清单中声明的级别（双重保险）。

### 3.3 模块必须实现的内部端点

| 端点 | 语义 |
|---|---|
| `GET /internal/health` | 存活检查：进程能响应就返回 200 |
| `GET /internal/ready` | 就绪检查：数据库已打开、必需依赖已解析、启动时的自检通过后返回 200。`storaged` 在库损坏时也返回 200，并带 `"damaged": true`，此时只接受 `admin.restore` |
| `POST /internal/drain` | 进入排空状态：不再接受新任务，返回 `{"inflight": n, "tasks": [...]}`；之后可以反复调用来查询进度 |
| `GET /internal/state` | 返回需要交接给新代次的状态摘要（检查点 id 等） |
| `GET /internal/metrics` | 计数与耗时统计（Prometheus 文本格式） |

### 3.4 模块 → host（host 提供的内部 API）
以 [CCR-009](ccr/CCR-009-platform-internal-api.md) 为准：身份与令牌、路由发布、账号判定（`auth_state`）与配置写入、任务、事件、能力解析。模块不自己拼这些请求，一律用 `sdk::Platform`（写法见 `rust/crates/sdk/README.md`）。

## 4. 存储契约（storaged 命令）

- 传输方式：UDS 上的 HTTP，`POST /cmd/<name>`，请求和响应都是 JSON；批量操作用 `POST /batch`，数组中的多条命令在**同一个事务**中执行。
- 每条命令都声明：所有者（模块）、入参、返回值、对应的 Python 语义来源、是否需要租约。
- storaged 用 `BEGIN IMMEDIATE` 开短事务；批量命令按设定的条数分批提交（默认 200 条一批）。**任何网络或外部进程调用都不允许发生在事务内**（DIFF-008）。

### 4.1 租约与 fencing
- `lease.acquire {scope: "library:<media_root>", holder: "<module>@<gen>", ttl_ms}` → `{fence: u64}`；`lease.renew`；`lease.release`。
- 所有带 `scope` 的命令都必须携带 `fence`。storaged 发现 fence 比当前值小就拒绝执行（`409 {"code": "stale_fence"}`）。这样旧代次或卡死的进程即使恢复过来，也写不进数据。
- scan 和 metadata 在处理同一个媒体库时共用同一个 scope。一个媒体库同一时刻只有一个有效写者，这对应 Python 中的“每库扫描锁 + 刮削串行”。

### 4.2 命令清单

参数和返回值以 `rust/crates/storage-api/src/args.rs` 为准，下表只说明归属和 Python 来源。

- `metadata.apply_scraped` 和 `metadata.apply_movie` 可带 `javdb_cache {code, data}`，与影片行同一事务写入，供详情页补齐字段。
- 新媒体根用 `scan.register_libraries` 登记。
- `lease_held`、`maintenance_in_progress`、`busy` 可以重试；恢复成功后，旧租约和影片 ID 全部作废。
- `database_damaged`（500）：库已损坏，只有 `admin.restore` 可用。网关对外改答 503，附 `detail` 和 `code`（DIFF-145）。`disk_full`（507）：磁盘满，没有改动；来自 `admin.restore` 时 `message` 是可以直接给用户看的中文。

| 命令 | 所有者 | Python 来源 | 租约 |
|---|---|---|---|
| `scan.upsert_movies {items[]}` | scan | `database.upsert_movie`（含特殊集规范化与 COALESCE 语义）；`other_cover` 是只在没有来源封面时才用的图（DIFF-134） | 是 |
| `scan.remove_movies {media_root, movies[{id, path, file?, heir?}], guard_report}` | scan | `cleanup_deleted_files` 最后的删除步骤；先把记录存档到 `$DATA_DIR/removed/`，存不进去就不删（DIFF-121）；storaged 记录 `guard_report` 作为审计 |
| `scan.restore_movies {media_root, movies[{entry, path, forget_scraped, replaces?}]}` | scan | 文件回来时从存档恢复原记录和用户数据（DIFF-121） |
| `metadata.apply_scraped {folder_levels, media_root, fields, replace}` | metadata | `_apply_scraped_data` 中的 UPDATE 部分（**不包含**封面下载） | 是 |
| `metadata.match_episodes {media_root, folder_levels, episodes[]}` | metadata | `tmdb.match_episodes_in_folder` 中的写入部分 | 是 |
| `metadata.mark_pending_review {folder_levels, media_root, review_json}` | metadata | `scanner.py:719-735` | 是 |
| `metadata.clear_scraped {media_root}` | metadata | `clear_library_scraped_data` | 是 |
| `metadata.apply_movie {movie_id, fields, replace}` | metadata | `rescrape_movie*` 中的写入部分 | 否 |
| `metadata.plugins.*` | metadata | `scraper_plugins.py` 中的写入部分 | 否 |
| `artwork.set_cover_local {scope, cover_local}` | artwork | `_apply_scraped_data:477-496`、`main.py:714-733` | 否 |
| `artwork.set_folder_cover / set_folder_backdrop` | artwork | `change_folder_cover` / `change_folder_backdrop` | 否 |
| `catalog.library_settings.save` / `library_passwords.set` / `categories.*` / `tags.add` / `tags.remove` / `folder_specials.set` / `folder.set_watched` / `folder.edit` / `folder.delete` / `movie.edit` / `movie.delete` / `review.approve` / `review.clear` / `setup.save` | catalog | `database.py` 和 `scanner.py` 中对应的函数 | `folder.delete` 需要 |
| `user_state.save_progress` | user-state | `database.save_progress`（含已看阈值 0.9 和续播最短 60 秒等规则） | 否 |
| `user_state.save_progress_with_watched {movie_id, position, duration, stopped}` | user-state | `database.save_progress:1316-1370`；**单事务内双写 `user_data` + `tags('watched')`**，见 CCR-003 | 否 |
| `admin.snapshot {dest}` | backup | 用 SQLite 在线备份生成一致性快照，写入 `data/backups/` 内的指定文件。目标约束见 [CCR-007](ccr/CCR-007-restore-orphans-snapshot-destination.md)。 | 全局维护租约 |
| `admin.restore {src}` | backup | 暂停写入，校验候选副本，通过后原子切换、处理 WAL/SHM 并恢复写入。成功结果增加 `orphan_count`，保留孤立行。旧备份仍按原读取规则定位（DIFF-007/092、CCR-007）。 | 全局维护租约 |
| `admin.migrate` | host | `db/migrations.py:init_schema`（相同的幂等 ALTER 语句与容错规则） | 启动时执行 |

收藏和已看状态的存放位置已由 B6 查清（[specs/catalog-queries.md](specs/catalog-queries.md) §0-Q1）：

- **收藏**只存 `tags('favorite')`，`user_data.is_favorite` 是死列（建表有、`INSERT` 硬编码 0、全仓无读取，DIFF-017）。所以收藏 100% 归 catalog。
- **已看**分裂为两处：用户点按写 `tags('watched')`，进度触发写 `user_data.played`；读路径按 `played OR watched_tag OR pos/duration>=0.9` 的 **OR** 合并（`database.py:494-499`、`:788-790`），没有单方权威。
- 因此 `save_progress` 必须**双写**，且两处必须同事务。归属方案见 **CCR-003**：新增 `user_state.save_progress_with_watched` 复合命令，由 storaged 在单事务内完成，并对 user-state 只做**值域切片授权**（仅允许插入 `tag='watched'`），避免 user-state 依赖 catalog 在线，也避免整表授权。

阈值与边界（B6 实测，`database.py:9-12`）：已看 `>= 0.9`；续播候选与 `last_played_date` 刷新都是**严格 `>` 60 秒**，恰好 60.0 秒两边都不算；14 天窗口是 `>=`；另有一个秒/分单位兼容分支 `if total and pos > total and total < 1000: total *= 60`。

### 4.3 只读访问
- `mt-store::open_readonly(manifest)`：以 `SQLITE_OPEN_READ_ONLY` 方式打开数据库，设置 `busy_timeout=5000` 和 `query_only=1`，并安装 authorizer：只放行 `SQLITE_READ`（表和列在清单授权内）、`SQLITE_SELECT`、`SQLITE_FUNCTION`，其余一律拒绝。
- 读连接默认使用 WAL 快照隔离。需要“读后写一致性”的场景，由命令返回写入后的结果，不要在写完后另外再读一次。

## 5. 事件契约

```json
{
  "id": "01J…",            // ULID
  "type": "scan.completed",
  "version": 1,
  "source": "scan@7",
  "ts": "2026-10-21T08:00:00Z",
  "key": "library:/media/anime",
  "data": { "media_root": "/media/anime", "trigger": "watcher", "total": 1234, "removed": 2, "cleanup_skipped": null }
}
```
- 事件持久化在 runtime.db，**至少投递一次**。消费者按 `(consumer, type)` 记录自己的偏移量，处理器必须幂等。
- 同一个 `key` 的事件按发布顺序投递给每个消费者。
- `contracts/events.schema.json` 为每种事件定义 `data` 的结构（C2 产出）。

## 6. 任务契约（长任务）

- 状态：`queued` → `running` → (`cancelling` →) `cancelled` | `done` | `failed`；进程中断时标记为 `interrupted`，新代次接手后回到 `running`。
- 字段：`id`、`kind`（`scan` / `scrape` / `backup` / `restore` / `update` / `plugin-install`）、`scope`、`owner`、`trigger`、`progress{done, total, success, failed, skipped, active_concurrency, …}`、`checkpoint`（不透明的 JSON，由模块自己定义格式，受 `state_version` 约束）、`result`、`error`、`created_at`、`updated_at`。
- `/api/scan/status` 从 `kind in (scan, scrape)` 的任务中聚合出与 Python **完全相同**的字段（`status`、`done`、`total`、`success`、`failed`、`skipped`、`active_concurrency`、`trigger`、`per_library_concurrency`、`global_concurrency`、`media_root`），以及 `roots{}` 的结构。

## 7. 新增的对外管理接口

机器可读清单在 `contracts/routes-native.yaml`，模块的 `module.json` 必须同时覆盖它和 `routes.yaml` 中属于自己的行（`xtask check-routes` 核对）。

| 接口 | 鉴权 | 说明 |
|---|---|---|
| `GET /api/modules` | app | 列出所有模块：id、kind、version、gen、state（`starting` / `ready` / `degraded` / `draining` / `stopped` / `crashloop` / `disabled`）、health、最近错误 |
| `POST /api/modules/{id}/enable` / `disable` / `restart` | app | 启用、停用、重启指定模块；内置核心服务不允许停用 |
| `GET /api/capabilities` | app | 各能力当前由哪个模块提供，是否可用 |
| `GET /api/tasks`、`GET /api/tasks/{id}`、`POST /api/tasks/{id}/cancel` | app | 任务查询与取消 |
| `GET /api/events` | app | NDJSON 流（`fetch` + `ReadableStream`，支持带 Authorization 头）。只推送面向 UI 的事件（任务进度、模块状态、更新进度） |
| `POST /api/download-token` | app | 请求体 `{"method": "GET", "path": "/api/backup?backup_type=full"}`，返回 `{"token", "expires_at"}`。token 格式为 `download:expiry:nonce:sha256(method+path)[:16]:sig`，有效期 60 秒，只能使用一次；携带方式为 `?dl=<token>`（DIFF-003） |
| `GET /api/backup/schedule`、`POST /api/backup/schedule` | app | 自动备份的间隔、保留份数和上次结果 |
| `GET /api/backups`、`POST /api/backups` | app | 列出服务器上保存的备份；立即备份一份，返回任务 |
| `DELETE /api/backups/{name}`、`POST /api/backups/{name}/restore` | app | 删除一份备份；用它恢复 |
| `GET /api/library/health` | app | 重复影片、疑似缺集、未刮削、缺封面、待确认；`summary=1` 只返回计数 |
| `GET /api/loose-movies` | app | 直接放在媒体库根目录的影片，参数与响应同 `/api/movies`（DIFF-122） |
| `GET /modules/manifest.json` | public | 前端功能包清单，不缓存 |
| `GET /modules/<id>/<version>-<hash>/*` | public | 功能包静态文件，`Cache-Control: public, max-age=31536000, immutable`；Android 跨源访问时返回 CORS 头 |

## 8. Wasm 插件接口（`rust/plugins/wit/mediatree-scraper.wit` 草案）

```wit
package mediatree:scraper@1.0.0;

interface types {
  record staff { name: string, role: option<string>, job: option<string>, department: option<string>,
                 person-id: option<string>, profile-path: option<string>, source: option<string> }
  record candidate { source: string, source-id: string, title: string, original-title: option<string>,
                     year: option<s32>, media-type: option<string>, poster-url: option<string>,
                     backdrop-url: option<string>, overview: option<string>, score: option<f64>,
                     raw-json: option<string> }
  /// 与 scanner._apply_scraped_data 读取的字段一一对应，作为插件和 metadata 之间的边界
  record apply-fields {
    title: option<string>, original-title: option<string>, overview: option<string>, actress: option<string>,
    release-date: option<string>, duration: option<s64>, javdb-url: option<string>, javdb-score: option<f64>,
    javdb-likes: option<s64>, javdb-thumbnails: option<string>, cover-remote: option<string>,
    backdrop-url: option<string>, tmdb-id: option<s64>, tmdb-type: option<string>, tmdb-season: option<s32>,
    tmdb-episode: option<s32>, episode-title: option<string>, episode-still: option<string>,
    scraper-source: option<string>, source-id: option<string>, bangumi-id: option<string>,
    javdb-id: option<string>, scraper-raw: option<string>, cast: list<staff>, crew: list<staff>,
    genre: option<string>, keywords: option<string>, studios: list<string>, tagline: option<string>,
    status: option<string>, content-rating: option<string>,
  }
  record resolved { fields: apply-fields, exact-match: bool, search-match-passed: bool }
  record episode { season: s32, episode: s32, title: option<string>, overview: option<string>,
                   still-url: option<string>, cast: list<staff>, crew: list<staff> }
  enum resolve-mode { full, title-search }
  record scrape-context {
    scraper-name: string,          // 例如 tmdb_movie / tmdb_tv / tmdb_collection
    bypass-cache: bool,
    library-root: string,
    media-type-hint: option<string>,
  }
  record resolve-input { mode: resolve-mode, search-name: string, clean-title: option<string>, code: string,
                         candidate-names: list<string>, movie-json: option<string> }
  variant scrape-error { not-found, rate-limited(u32), unauthorized, upstream(string), invalid-input(string) }
}

interface scraper {
  use types.{candidate, resolved, episode, scrape-context, resolve-input, scrape-error, apply-fields};
  search:   func(ctx: scrape-context, query: string, media-type: option<string>, limit: u32) -> result<list<candidate>, scrape-error>;
  detail:   func(ctx: scrape-context, source-id: string, media-type: option<string>) -> result<option<apply-fields>, scrape-error>;
  resolve:  func(ctx: scrape-context, input: resolve-input) -> result<option<resolved>, scrape-error>;
  episodes: func(ctx: scrape-context, source-id: string, season: s32) -> result<list<episode>, scrape-error>;
  /// 透传类数据：images / videos / person / person-credits / person-images / reviews /
  /// keywords / release-dates / season-images / episode-images / search-backdrops
  extras:   func(ctx: scrape-context, kind: string, args-json: string) -> result<string, scrape-error>;
}

interface host {
  record http-request { method: string, url: string, headers: list<tuple<string, string>>, body: option<list<u8>>, timeout-ms: u32 }
  record http-response { status: u16, headers: list<tuple<string, string>>, body: list<u8> }
  http-fetch: func(req: http-request) -> result<http-response, string>;
  cache-get:  func(key: string) -> option<string>;
  cache-put:  func(key: string, value: string, ttl-secs: u32);
  log:        func(level: u8, message: string);
  config-get: func(key: string) -> option<string>;
  now-unix:   func() -> u64;
}

world scraper-plugin {
  import host;
  export scraper;
}
```

宿主执行的规则（插件自己无法绕过）：
- `http-fetch` 只能访问插件清单 `permissions.net` 中的主机；手动跟随重定向，每一跳都重新检查白名单；响应体上限 8 MiB；同一插件的两次请求之间至少间隔 `net.min_interval_ms`（Javdatabase 固定为 3000，属于内部策略，不暴露给用户配置）。
- `cache-*` 的行为按 **B4 已定稿的结论**（原 TODO 已关闭）：`bypass-cache = true` **只跳过读**——`cache-get` 直接返回 `None` 且**不碰数据库**；`cache-put` **照常写入**。TTL 被清单中的 `cache.max_ttl_secs` 截断（TMDB / Bangumi 168 小时，Javdatabase 24 小时）。
  - 「空结果不缓存」的实现方式是 **DELETE**，不是跳过写入：`None` / `{}` / `[]` 会 `DELETE FROM scraper_cache`。⚠️ `""`、`0`、`False` **不算空**，会真的落库（B4 金标固定了 8 个值的判定表）。
  - TTL 比较必须用 **UTC**：`fetched_at` 由 `datetime('now')` 写入的是 UTC，而 Python 用本地时间比较，在 UTC+8 上缓存提前 8 小时过期（DIFF-059）。
- `config-get` 只能读取清单 `config_keys` 中声明的键（例如 `tmdb_access_token`、`javdb_base_url`）。
- 跨来源的回退链（`auto`、`bangumi` → `tmdb_*_search`）和刮削结果“放行”判定，属于 metadata 的编排逻辑，**不放进插件**。
- **剧集写入不在插件里**：Python 的 `tmdb.match_episodes_in_folder` 直接写库（F-11），Rust 拆成「插件出 `episodes` 数据（`/tv/{sid}/season/{n}` 与 `/episode/{e}` 的上游结果）+ metadata 下发 storaged 命令」。插件只需提供两个上游调用的结果，不碰数据库。

## 9. 前端 SDK 契约（`frontend/sdk`，包名 `@mediatree/sdk`）

```ts
export interface FeatureContext {
  api: ApiClient                 // 类型来自 contracts 生成的定义；缓存按作用域隔离，请求自动绑定生命周期的 AbortSignal
  media: { resolve(url: string): string; ensureToken(force?: boolean): Promise<string>; downloadUrl(path: string): Promise<string> }
  session: { token(): string; activeLibrary(): string; serverUrl(): string; onChange(cb: () => void): Unsubscribe }
  navigate(to: string, opts?: { replace?: boolean; state?: unknown }): void
  /** 读取当前路由的导航状态（CCR-001）。功能包不能直接用 useLocation()。 */
  locationState<T = unknown>(): T | null
  /** 订阅导航变化，含 state 变化（CCR-001）。 */
  onNavigate(cb: (info: { pathname: string; search: string; state: unknown }) => void): Unsubscribe
  events: { on<T extends UiEvent>(type: T['type'], cb: (e: T) => void): Unsubscribe; emit(e: UiEvent): void }
  ui: { toast(msg: ToastInput): void; confirm(msg: string): Promise<boolean>; openModal(spec: ModalSpec): ModalHandle; taskProgress: TaskProgressApi }
  theme: { tokens(): ThemeTokens; onChange(cb: () => void): Unsubscribe }
  storage: ScopedStorage         // 见下方 ScopedStorage，前缀与壳级键共存（CCR-002）
  lifetime: {
    signal: AbortSignal
    setTimeout: typeof setTimeout; setInterval: typeof setInterval
    addEventListener: <K extends keyof WindowEventMap>(t: EventTarget, k: K, cb: EventListener, o?: AddEventListenerOptions) => void
    onDispose(fn: () => void | Promise<void>): void
  }
  host: { shellVersion: string; capabilities(): Promise<Capabilities>; moduleStatus(id: string): ModuleState | 'unknown' }
}

export interface FeatureModule<S = unknown> {
  id: string
  version: string
  sdk: '1'
  routes: string[]               // 例如 ['/'] 或 ['/detail/:id']
  mount(el: HTMLElement, ctx: FeatureContext, props: MountProps, snapshot?: S): void | Promise<void>
  update?(props: MountProps): void
  snapshot?(): S                 // 热替换前调用；结果交给新版本的 mount
  dispose(): void | Promise<void>
}
export function defineFeature<S>(m: FeatureModule<S>): FeatureModule<S>

// CCR-002：功能包私有作用域与壳级既有键必须并存，二者不能混用。
export interface ScopedStorage {
  /** 功能包私有：键自动加 `mediatree:<featureId>:` 前缀。 */
  get(key: string): string | null
  set(key: string, value: string): void
  remove(key: string): void
  /** 壳级既有键：**不加前缀**，只接受白名单键（见 05-data-compat.md §5）。 */
  raw: {
    get(key: ShellStorageKey): string | null
    set(key: ShellStorageKey, value: string): void
    remove(key: string): void
  }
  /** sessionStorage（用于 scroll_* 族）。 */
  session: { get(key: string): string | null; set(key: string, value: string): void; remove(key: string): void }
}

export type ShellStorageKey =
  | 'mediatree_token' | 'mediatree_library' | 'mediatree_server_url'
  | 'mediatree_media_token' | 'mediatree_active_theme' | 'mediatree_custom_themes'
  | 'mediatree_excluded' | 'mediatree_ui_prefs' | 'mediatree_vol'
  | `mediatree_pos_${number}` | `mediatree_vr_${number}`
```

规则：
- 功能包之间**不能**互相 import，只能依赖 `@mediatree/sdk` 和外部化的 `react`、`react-dom`、`react-router-dom`。
- 功能包在 `mount` 时自己创建 React root，在 `dispose` 时调用 `root.unmount()`。所有定时器、事件监听、请求、Worker、ArtPlayer 实例和 WebGL 资源都必须通过 `ctx.lifetime` 创建，或在 `onDispose` 中显式释放。
- 应用壳为每个功能包挂载点包一层错误边界：加载或渲染失败时，只在该区域显示错误和“重试”按钮。
- **API 缓存键**：`serverUrl | sha256(token)[:8] | activeLibrary | featureId | contractVersion | url`。相同键的进行中请求会合并（single-flight）。`session.onChange` 触发时整体清空缓存；事件带有失效标签（例如 `movies:<media_root>`）时，按标签清除对应缓存。写请求结束后（失败也算）也清空缓存，`keepCache` 可以关掉。读请求遇到网络错误时，1 秒后自动重试一次。
- 播放相关的扩展（`extension-ass`、`extension-vr`）同样遵守上述生命周期规则，并额外导出 `capabilities()`，供播放器功能包按需加载。
- **`FeatureLifetime` 必须提供 `dispose()` / `disposed` / `stats()`**（CCR-004）。没有 `dispose()` 就没有"卸载"这个动作，F3 无法切换功能包；没有 `stats()` 就无法断言 04 §6.3 的 8 类计数归零。`stats()` 至少返回 `{timeouts, intervals, listeners, disposers}`。
- **`ApiClient` 必须提供 `cacheKey()` / `invalidate()` / `clear()` / `stats()` / `scope`**（CCR-004）。理由：契约要求键包含 6 个维度、要求按标签失效，但若没有自省接口，"键符合契约"和"失效生效"都只是声明而不是可测事实。
- **存储键的两条硬规则**（CCR-002）：① `ctx.storage.get/set/remove` 一律加 `mediatree:<featureId>:` 前缀，功能包自己的数据只能走这里；② 壳级既有键（`05-data-compat.md` §5 的 12 项）**一个都不改名**，只能通过 `ctx.storage.raw` / `ctx.storage.session` 访问，且 `raw` 对白名单外的键抛错。理由：给 `mediatree_token`、`mediatree_active_theme`、`mediatree_pos_*` 加前缀等于升级后用户被登出、主题与续播进度全部丢失。
- **导航状态**（CCR-001）：功能包不能直接 `useLocation()`，跨页过渡状态通过 `ctx.navigate({state})` 写入、`ctx.locationState()` / `ctx.onNavigate()` 读取。现有 3 处依赖见 CCR-001 的动机表。
- **请求取消**：`ctx.api` 的每次请求必须自动绑定 `ctx.lifetime.signal`。注意现状并非如此——`api/client.ts` 虽支持 `AbortSignal`，但全库只有 1 处真的传入（`VideoPlayer.tsx:400-401`），F2 必须真正实现，否则 F6 的卸载检查（04 §6.3 的“进行中的 fetch”）无从判定。

### 9.1 功能包清单（`/modules/manifest.json`）

没有内置可信公钥时，应用壳不请求这份清单，直接使用自带的页面。
```json
{
  "schema": 1,
  "sdk": "1",
  "shell_min": "1.2.00",
  "contract_version": "1.0.0",
  "features": [
    { "id": "home", "version": "1.2.00", "kind": "frontend-feature",
      "entry": "/modules/home/1.2.00-3f9a1c/index.js", "css": ["/modules/home/1.2.00-3f9a1c/index.css"],
      "routes": ["/"], "requires_api": ["catalog.read@1"], "integrity": "sha384-…" }
  ],
  "import_map": { "react": "/modules/_shared/react-18.3.1.js", "react-dom/client": "…", "react-router-dom": "…" },
  "signature": { "alg": "ed25519", "key_id": "mediatree-release-1", "sig": "…" }
}
```
