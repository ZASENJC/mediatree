# 01 · 现状事实与缺陷证据

本文件只记录**能在代码中找到证据**的事实。行号对应基线代码；代码变动后，以函数名为准重新定位。规格探索者（B 车道）在本文件基础上细化，**不得**凭印象补充。

## 0. 基线说明

- 基线版本：`1.1.01`，commit `7975fff6be395f3505728a189ac67b1c86ff1b74`（见 [00-decisions.md](00-decisions.md#adr-011-基线-commit-已确定a0-完成)）。本文件的行号以该 commit 为准。
- 原先未提交的修改（`backend/app/{config,scanner,updater}.py`、`backend/tests/test_updater_versions.py`，以及新增的 `test_docker_update_safety.py`、`test_env_file_loading.py`、`test_scan_cleanup_safety.py`）已作为基线提交的一部分入库。这些修改包含挂载安全保护和 Docker 更新安全修复，**属于行为基线的一部分**。
- 基线验证结果：`cd backend && PYTHONPATH=. python3.11 -m unittest discover -s tests -p 'test_*.py'` → `Ran 368 tests` / `OK`；`python3.11 -m compileall -q backend/app` 通过。
- 基线已确定，可以生成金标；所有金标的 `MANIFEST.json` 必须写入上面这个 commit。

## 1. 规模

| 项 | 数值 | 来源 |
|---|---|---|
| 后端 Python | 14,409 行 / 50 个文件 | `wc -l backend/app/**/*.py` |
| 最大文件 | `updater.py` 1953、`scanner.py` 1774、`database.py` 1517、`tmdb.py` 1167、`main.py` 1153、`subtitles.py` 766、`title_match.py` 622、`scraper_plugins.py` 581 | 同上 |
| 路由处理函数 | 101 个（装饰器 103 个，`subtitles` 中两个处理函数同时挂了 HEAD） | `main.py` 64；`routers/auth` 4、`backup` 3、`media` 8、`scrapers` 6、`subtitles` 10、`update` 6 |
| 数据库表 | `movies`、`javdb_cache`、`categories`、`tags`、`config`、`library_passwords`、`library_settings`、`folder_special_settings`、`scraper_cache`、`scraper_plugins`、`user_data` | `db/migrations.py:77-232` |
| 前端 | React 18.3 / Vite 6 / TS 5 / ArtPlayer 5 / libass-wasm 4 / three 0.184 / Capacitor 8 | `frontend/package.json` |

**契约提取的重要事实**：`main.py` 中几乎所有写接口的请求体都声明为 `data: dict`，所以 FastAPI 自动生成的 `/openapi.json` **没有请求体结构**，不能直接当作契约。契约要由 A 车道综合以下来源手工建立：处理函数源码、前端 `src/api/endpoints.ts` 和 `types.ts`、录制的真实请求与响应。

## 2. 原规划已列出、本次逐行核实的问题

| ID | 问题 | 证据 |
|---|---|---|
| K-01 | 完整备份直接把 SQLite 主文件加入 tar，WAL 中已提交但尚未 checkpoint 的数据会丢失；整个 tar.gz 在内存中拼好再返回 | `routers/backup.py:28-43`（核心备份 `:45-57` 用的是 `sqlite3.backup`，是正确的） |
| K-02 | Range 解析：`bytes=-4` 时 `int('')` 抛异常并返回 500；`bytes=10-5` 得到负的 `Content-Length`；终点超过文件大小时不裁剪；多段 Range 解析错误 | `stream.py:122-131` |
| K-03 | 备份下载用普通 `<a href>`，导航请求不带 Bearer 头，导致 401 | `frontend/src/pages/settings/Settings.tsx:989,992` |
| K-04 | 前端静态导入全部页面，没有代码拆分 | `frontend/src/App.tsx:10-17` |
| K-05 | 前端请求缓存是一个全局 `Map`（120 秒 TTL），缓存键只有调用方自己拼的字符串，不区分服务器、账号；进行中的请求不去重 | `frontend/src/cache.ts:1-26`、`api/client.ts:4-38` |

## 3. 新发现（原规划未覆盖）

| ID | 问题 | 证据 | 影响 | 处理 |
|---|---|---|---|---|
| F-01 | 全进程共用**一个** aiosqlite 连接，所有协程共享同一个隐式事务：任何一处 `commit()` 都会把别处还没写完的语句一并提交。`_apply_scraped_data` 先执行 UPDATE，再在事务中**下载封面**（最长 30 秒），最后才提交，而且它是在全局写信号量内被调用的 | `database.py:72-81`；`scanner.py:302-501`（封面下载在 `:477-498`）；`scanner.py:690` | 刮削写入被网络请求串行化；写事务长时间不结束 | DIFF-008 |
| F-02 | 刮削器名称解析、插件是否启用的判断，每次调用都**新开一个同步 sqlite3 连接**，在事件循环线程里执行；刮削时每个文件夹会触发多次 | `scraper_plugins.py:323-348`；`database.py:109-124`；`scanner.py:187-195,635` | 阻塞事件循环，并发刮削时尤其明显 | Rust 改为缓存在内存中、由事件驱动刷新的注册表 |
| F-03 | async 处理函数里直接调用同步 `subprocess.run`：ffprobe 超时 10–15 秒，ffmpeg 截图 20–25 秒 | `stream.py:36`；`subtitles.py:252`；`covers.py:63,192`；调用方 `routers/media.py:65,97,157`、`routers/subtitles.py:32,92` | 一次卡住的探测会让全站请求一起卡住 | DIFF-010 |
| F-04 | **初始化完成前，媒体 token 可以被伪造**。管理员未配置时，签名密钥退化为公开的默认字符串 `mediatree-uninitialized-token-secret`（除非部署时设置了 `MEDIATREE_MEDIA_TOKEN_SECRET` 环境变量，`.env.example` 中并未提供这个变量）；而 `has_media_access` → `_verify_media_token` 不检查 `auth_configured`。结果是任何人都能签出媒体 token，读取媒体挂载下的任意文件（`/api/media/{path}`、`/api/stream/{id}` 等） | `auth.py:8-13`；`security.py:97-102,127-133`；`main.py:911-933` | 安全漏洞（窗口期：首次部署到创建管理员之前） | DIFF-004 |
| F-05 | `config.json` 直接覆盖写，不是原子写入；文件一旦损坏，会被当成“未配置管理员”，`/api/auth/setup` 重新开放，任何人都可以注册管理员 | `config.py:158-192`；`routers/auth.py:29-39` | 安全 / 可用性 | DIFF-006 |
| F-06 | 恢复备份时只把连接变量置空（`_db_pool = None`），没有暂停写入者：正在运行的扫描或刮削会通过 `get_db()` 立即重新打开数据库，写进正在被覆盖的文件；也没有处理 `-wal` / `-shm` 文件 | `routers/backup.py:93-136` | 恢复后数据库可能损坏 | DIFF-007 |
| F-07 | 已有 3 个自动扫描在运行时，新的目录变化**直接丢弃**，只记一条警告，不会排队补扫 | `auto_scrape.py:15,136-140` | 新加的文件可能长时间不出现 | DIFF-005 |
| F-08 | 每次启动都执行 `DELETE FROM movies WHERE media_root=''`，绕过了清理保护 | `main.py:81-84` | 极端情况下观看记录变成孤儿 | DIFF-009 |
| F-09 | 媒体库密码在服务端实际上不生效：`/api/media` 中校验库密码的分支只在 `_has_media_access` 为假时才会进入，但前面已经调用过 `_require_media_access`，所以这个分支是死代码；其他读取接口完全不检查库密码 | `main.py:911-933`；`/api/library-verify` 只返回布尔值 | 库密码只是前端提示 | OPEN-2 / DIFF-011 |
| F-10 | `/api/scan` 同步等待“扫描 + 刮削”全部结束才返回，可能持续数十分钟 | `main.py:178-186` | 网关不能给它设统一超时 | 网关按路由设超时；OPEN-3 |
| F-11 | 刮削流程中直接写库：`match_episodes_in_folder` 在 `tmdb.py` 里执行 UPDATE；`scrape_for_library` 也直接写 `pending_review` | `scanner.py:700-735` | 刮削逻辑和存储耦合 | 插件不写库，由 metadata 模块落库 |
| F-12 | `/api/version` 是公开接口，但实现放在更新器里 | `routers/update.py:15-28` | 更新模块停用后，这个公开接口就不可用 | DIFF-015：改由 host 提供 |
| F-13 | 上传字体的保存文件名取的是**临时文件名**（`tmpXXXX.ttf`），不是用户上传时的文件名；文件内容和大小也没有校验 | `routers/subtitles.py:211-226` → `subtitles.py:231-238` | 字体列表里显示的是随机名 | B7 规格中确认后登记 DIFF |
| F-14 | `/api/scan/log` 每次请求都把整个日志文件读进内存再截取最后几行 | `main.py:199-219` | 日志较大时浪费内存 | 实现时从文件尾部反向读取（属于优化，不改变响应） |
| F-15 | 运行时配置修改直接改写进程内的单例 `settings`（`/api/config`、首次设置、修改密码时的哈希升级） | `main.py:243-244,372-395`；`auth.py:16-35` | 多进程下不存在“共享内存中的单例” | 改为由 host 负责配置并推送变更事件 |

## 4. 必须替换的进程内全局状态

Rust 中**不允许**再出现等价的进程内全局可变状态（[06-collaboration.md](06-collaboration.md#3-红线) 红线 4）。下表给出每一项在新架构中的落点：

| Python 位置 | 内容 | Rust 中的落点 |
|---|---|---|
| `scanner.py:41` `_scan_progress` | 每个媒体库的扫描/刮削进度 | runtime.db 任务表；`/api/scan/status` 聚合读取 |
| `scanner.py:42` `_scan_locks` | 每库扫描锁 | `mt-storaged` 每库写入租约 + fencing 版本号 |
| `scanner.py:43` `_scan_pending` | 扫描中又收到变化 → 补扫一次 | scan 模块的任务队列（持久化） |
| `scanner.py:44` `_cancel_scans` | 取消标志 | 任务表的 `cancel_requested` + `CancellationToken` |
| `scanner.py:45-46` 全局刮削信号量 | 全局并发上限 | metadata 模块内的信号量（模块私有，不跨进程） |
| `scanner.py:47` `_sqlite_write_semaphore` | 写串行化 | `mt-storaged` 单写者 |
| `scrapers/base.py:81` `_task_cache` | 相同请求的进行中去重 | plugin-runner 宿主内的 single-flight（按插件隔离） |
| `scraper_cache_policy.py:8` ContextVar | 是否绕过缓存 | `ScrapeContext.bypass_cache` 显式参数 |
| `scraper_plugins.py:38`、`scrapers/registry.py:19` | 插件实例与注册表 | host 的能力注册表 + metadata 内的只读快照（事件刷新） |
| `stream.py:22-24` `_probe_cache` | ffprobe 结果缓存（30 秒，128 项） | media-probe 模块私有缓存（以 path + mtime + size 为键） |
| `subtitles.py:63-65` | 外挂字幕/音轨列表缓存（5 秒） | subtitles 模块私有缓存 |
| `subtitles.py:142` `lru_cache` | 系统 CJK 字体列表 | subtitles 模块启动时扫描 |
| `watcher.py:18` `_auto_scrape_scheduler` | 自动扫描调度 | watcher 模块 → 发送事件给 scan |
| `config.py:271` `settings` 单例 | 运行时配置 | host 配置服务 + `config.changed` 事件 |
| `database.py:8` `_db_pool` | 共享连接 | 每个模块自己的只读连接 + `mt-storaged` |

## 5. 必须保留的行为（容易被重写时遗漏）

- **中间件顺序**：在 Python 中，请求依次经过 SPA fallback → CORS → Auth。非 `/api`、非 `/assets`、非 `/fonts` 路径上的 401 和 404 要改写为返回 `index.html`（`main.py:1125-1153`）。
- **公开白名单**严格等于 `security.py:37-44`：`/assets*`、`/login-logo.png`、`/site-logo.png`、`/api/auth/{login,setup,status}`、`/api/health`、`/api/version`、`/api/cached-cover/*`、`/fonts/*`，以及 `GET/HEAD /api/subtitle-fonts`、`GET/HEAD /api/subtitle-fonts/*`。
- **媒体路由前缀**严格等于 `security.py:18-31`（12 个），这些路由允许使用 `?token=` 或 `X-MediaTree-Media-Token` 头。
- **token 格式**：`kind:expiry:nonce:hexsig`，HMAC-SHA256，签名密钥为 `auth_user:(auth_password_hash or auth_pass)`；会话有效期 7 天，媒体 token 有效期 6 小时（`security.py:16-17,62-82`）。
- **密码哈希**：`pbkdf2:<salt hex>:<key hex>`，sha256，迭代 100000 次；遇到旧的纯 sha256 哈希时透明升级（`database.py:728-760`）。
- **清理保护五道关卡**（`scanner.py:846-905`）以及 `CleanupResult.skipped_reason` → 结果中的 `cleanup_skipped`。
- **扫描触发方式**：`trigger=manual` 时绕过刮削缓存（`scanner.py:908-913`）；rescrape、手动刮削、手动应用也都绕过缓存。
- **回退链**（`scanner.py:198-221`）以及刮削结果“放行”的判定条件（`:664-670`）。
- **特殊集**：根目录下的 `sp` 跳过；嵌套的 `sp` 标记为 `content_role='special'`，不参与刮削；所有列表查询都带 `COALESCE(content_role,'main') != 'special'`。
- **将刮削器设为 `none`**：立即取消该库正在进行的刮削，并清空已刮削的字段（`main.py:277-281`）。
- **转码**：ffmpeg 参数、`X-Content-Duration` / `X-Transcode-Start` / `X-Transcode-Mode` 响应头、进程组 SIGTERM → 2 秒后 SIGKILL（`stream.py:158-238`）。
- **封面缓存键**：`md5(url)[:16]`；续播截图键 `md5("continue:" + resolved_path + ":" + mtime_ns + ":" + size)[:16]`；视频截图键 `md5(cache_key or f"{path}:{mtime_ns}:{size}")[:16]`（`covers.py:21-32,176-188`；`scanner.py:480`；`main.py:711,726`）。
- **自更新的安全规则**：见 `CLAUDE.md` “Full-image rebuild fidelity” 一节，以及 `backend/tests/test_docker_update_safety.py`。
