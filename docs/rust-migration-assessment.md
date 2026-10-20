# MediaTree 迁移 Rust 可行性评估

- 评估对象：MediaTree `1.1.01`（commit `3072ca7`）
- 评估范围：`backend/app` 全部 Python 代码、`frontend/src` 全部 TS/TSX、Docker 交付链、现有测试与发布流程
- 评估口径：**行为等价迁移**，不包含产品改版、UI 重设计和新功能
- 结论有效期：基于当前代码结构；若先完成仓库内已规划的模块拆分，部分风险会下降

---

## 0. 结论摘要

1. **后端可以迁移，前端不建议迁移。** 后端 14,409 行 Python 中，绝大多数是 I/O 编排、SQL 和 HTTP 适配，Rust 生态有成熟对应物；前端 13,991 行 TS 的体验核心是 ArtPlayer、libass-wasm、three.js 和 Capacitor，用 Rust 重写收益接近于零。
2. **最大的障碍不是语言，而是两个"非语言"资产：** Python 插件 ABI（用户上传的 `plugin.py` 由 `importlib` 动态加载）和 Docker 自更新逻辑（1,953 行，包含 `docker inspect` 回放、compose YAML 生成、shell 脚本拼接与回滚）。
3. **性能不是这次迁移的充分理由。** 本项目的重活大多外包给 ffmpeg，刮削是网络等待，扫描是磁盘遍历；Python 只在 SQLite 单连接串行化和"每个转码流占一个线程"这两处形成真实瓶颈。真正值得迁移的收益是：SQLite 并发、内存与镜像体积、单二进制交付、长期并发安全。
4. **推荐路径：后端全量 Rust（axum + sqlx + tokio），前端保持 React；先做 6 周可行性冲刺（P0+P1），用真实媒体库做影子对比，再决定是否继续。**
5. **工作量：** 后端等价重写约 **150–210 人日（7–10 人月）**；两人并行约 **4.5–6 个月**；只做 MVP（读接口 + 扫描 + 播放）约 **70–90 人日**。全栈 Rust 需在此基础上再加 **120–180 人日**，不建议。
6. **可行性评分：** 后端 7.5/10；全栈 3/10；以"PyO3 热路径扩展"作为折中方案 8/10。

---

## 1. 项目现状

### 1.1 运行形态

单容器、单进程、单 SQLite 文件、本地只读媒体挂载。后端同时承担 API 服务和 SPA 静态站点；Android 客户端是独立仓库的 Capacitor 壳，只通过 HTTP 访问后端。没有 Redis、消息队列、外部数据库、WebSocket 或服务间 RPC。

```
浏览器 / Android / VLC·IINA·mpv
              │ HTTP（Basic/Bearer/媒体 token）
              ▼
      FastAPI + AuthMiddleware + SPA fallback
              │
   ┌──────────┼───────────┬──────────────┐
   ▼          ▼           ▼              ▼
 scanner    scrapers    stream       updater
   │          │           │              │
 SQLite    TMDB/Bangumi  ffmpeg      docker CLI
   │        Javdatabase   ffprobe     GitHub/DockerHub
   └──────────┴───────────┴──────────────┘
             本地文件系统（媒体、封面、字幕、字体）
```

### 1.2 规模数据

| 维度 | 数据 |
|---|---|
| 后端 | 50 个 `.py` 文件，14,409 行，101 个路由，276 个 `async def` |
| 前端 | 69 个 TS/TSX/CSS 文件，13,991 行，95 个 API 方法 |
| 数据库 | 11 张表（`movies`、`user_data`、`library_settings`、`scraper_cache`、`scraper_plugins` 等） |
| 测试 | 26 个后端测试文件，6,231 行；前端为源码文本断言（`theme.test.ts` 1,750 行） |
| 外部进程 | ffmpeg / ffprobe（探测、转码、截图、字幕转换） |
| 交付 | 单 Docker 镜像，多架构 amd64/arm64；应用包自更新 + 镜像自更新双轨 |

### 1.3 技术栈

| 层 | 现用技术 |
|---|---|
| Web | FastAPI 0.136、Starlette、uvicorn 0.47、python-multipart |
| 数据 | SQLite（WAL、`busy_timeout=5000`）、aiosqlite 0.22 |
| 校验/配置 | pydantic 2.13、pydantic-settings 2.14、`.env` + `data/config.json` 双层覆盖 |
| 网络 | httpx 0.28（连接池、超时、流式下载） |
| 媒体 | ffmpeg/ffprobe、Pillow 12（缩放/JPEG）、fontTools 4.61（字体族名） |
| 文本 | 标准库 `re`（137 处调用）、charset-normalizer（字幕编码探测） |
| 监听 | watchfiles（15 秒 debounce，容器内 polling） |
| 压缩 | tarfile、zipfile |
| 前端 | React 18、TypeScript 5、Vite 6、Tailwind 3、ArtPlayer 5、@jellyfin/libass-wasm、three.js、Capacitor 8 |

---

## 2. 核心模块与依赖关系

### 2.1 依赖扇入（被多少模块引用）

| 模块 | 行数 | 扇入 | 角色 |
|---|---:|---:|---|
| `config.py` | 273 | 25 | 全局可变配置单例，几乎所有模块的隐式依赖 |
| `database.py` | 1,517 | 12 | 全部 SQLite CRUD，事实上的领域数据层 |
| `scrapers/base.py` | 213 | 11 | 刮削器抽象与 DTO |
| `scraper_plugins.py` | 581 | 6 | 插件安装、校验、控制状态 |
| `tmdb.py` | 1,167 | 5 | TMDB 全部接口、季集合并、图片/Logo |
| `title_match.py` | 622 | 5 | 文件名/标题/编号/季集推断 |
| `scrapers/registry.py` | 185 | 5 | 内置与上传插件的运行时注册表 |
| `security.py` | 133 | 4 | 认证中间件、token 签发与媒体路由鉴权 |
| `covers.py` | 209 | 4 | 封面下载、压缩、截图 |

### 2.2 编排枢纽

`scanner.py`（1,774 行）扇入只有 2（`main.py`、`auto_scrape.py`），但扇出 14 个内部模块，是典型的"深层编排层"：

```
main.py / auto_scrape.py
        │
        ▼
     scanner.py
   ┌────┼──────────┬───────────┬─────────────┐
   ▼    ▼          ▼           ▼             ▼
database scrapers  title_match  covers    subtitles
   │      │           │           │             │
   └──────┴───────────┴───────────┴─────────────┘
              config / services.folders
```

其中 `scrape_for_library()` 单函数 294 行，`_apply_scraped_data()` 200 行，`rescrape_movie()` 162 行；三者共同承担"扫描 → 去重 → 并发刮削 → 字段合并 → 落库"的完整业务闭环，是迁移时最容易出现行为漂移的地方。

### 2.3 结构性问题（与语言无关）

- `main.py` 仍保留 64 个路由处理器和 1,153 行，中间件顺序（SPA fallback → CORS → Auth）是隐式契约。
- 全局可变 `settings` 单例被 25 个模块直接引用，配置变更没有明确的作用域边界。
- 缓存绕过使用 `ContextVar` 隐式传递（`scraper_cache_policy.py`），在 Rust 的 task 模型里需要显式化。
- `models.py`（60 行 Pydantic 模型）没有任何模块引用，属于死代码，迁移前可直接删除。
- `database.py` 的 60 个函数混合了查询、业务聚合、密码哈希和进度计算，边界不清。

这些结构问题会**原样放大**到 Rust 代码里。迁移前先做一次不改变行为的拆分，能显著降低重写成本。

---

## 3. 现有代码与 Rust 生态的对应方案

| 现有能力 | 现有实现 | Rust 方案 | 匹配度 | 迁移要点 |
|---|---|---|---|---|
| HTTP / 路由 | FastAPI + Starlette | `axum 0.8` + `tower-http 0.6` | 高 | 路由宏、提取器、错误响应需重写；422 错误体格式会变 |
| 异步运行时 | asyncio + uvicorn | `tokio 1.x` | 高 | 多线程运行时，需显式区分阻塞/非阻塞 |
| 请求校验 | pydantic v2 | `serde` + `validator` | 中高 | 错误 JSON 结构不同，需契约测试 |
| 配置 | pydantic-settings + JSON overlay | `serde` + `figment`/`config` + `dotenvy` | 中 | 双层 `.env` 优先级、内部键跳过规则需手工复刻 |
| HTTP 客户端 | httpx | `reqwest 0.12`（rustls） | 高 | 连接池、超时、手动重定向（SSRF 防护）语义要对齐 |
| SQLite | aiosqlite 单连接 | `sqlx 0.8` `SqlitePool` | 高 | 动态 SQL 用 `QueryBuilder`；编译期宏不适用 |
| 图片 | Pillow（Lanczos、JPEG q80） | `image 0.25` | 中高 | 输出字节不同，需视觉容差；缓存键必须保持不变 |
| 字体族名 | fontTools（TTF/TTC） | `ttf-parser` | 高 | 只读 `name` 表；TTC 用 `fonts_in_collection` |
| 编码探测 | charset-normalizer | `chardetng` + `encoding_rs` | 中高 | GBK/Big5 判定需字幕样本回归 |
| 子进程 | `subprocess` | `tokio::process::Command` | 高 | `kill_on_drop`、进程组、SIGTERM→SIGKILL |
| 流式响应 | `StreamingResponse` | `Body::from_stream` + `ReaderStream` | 中高 | Range、背压、客户端断连后的进程回收 |
| 文件监听 | watchfiles | `notify` + `notify-debouncer-full` / `PollWatcher` | 中 | 容器 bind mount 必须保留 polling 模式 |
| 归档 | tarfile / zipfile | `tar` + `flate2` + `zip` | 高 | 路径穿越、符号链接、解压炸弹校验要自己实现 |
| 密码/令牌 | hashlib、hmac、secrets | `sha2`、`hmac`、`pbkdf2`、`rand`、`subtle` | 高 | PBKDF2 参数与存储格式必须逐字节兼容 |
| 日志 | logging + RotatingFileHandler | `tracing` + `tracing-appender` | 中 | 按大小轮转需自己实现 |
| 正则 | `re`（含 lookaround） | `regex`（不支持 lookaround）/ `fancy-regex` | 中低 | 10 处模式需重写或换引擎 |
| HTML 解析 | 正则抓取 | `scraper`/`select`（可选） | 高 | 现有正则可直接移植，但建议顺手结构化 |
| 插件 | `importlib` 动态加载 `.py` | 无直接对应 | 低 | 必须做产品决策，见 5.1 |
| 前端 | React + ArtPlayer + WASM | Leptos / Dioxus / Yew | 低 | 不建议迁移，见 5.8 |

---

## 4. 模块迁移分级

### 4.1 A 级：可直接迁移（低风险）

| 模块 | 行数 | 说明 |
|---|---:|---|
| `anime_naming.py` | 217 | 纯字符串/正则，输入输出明确 |
| `services/folders.py` | 152 | 目录跳过、封面/NFO 查找、年份提取 |
| `scrapers/base.py` + `utils.py` | 326 | trait 与 DTO，直接映射为 `trait Scraper` |
| `auth.py` + `security.py` | 176 | PBKDF2、HMAC、token，语义清晰 |
| `routers/*`（6 个文件） | 783 | 薄适配层，主要工作量在 DTO |
| `backup.py` | 182 | tar/zip + SQLite 备份，注意备份 API 差异 |
| `db/migrations.py` | 233 | 11 张表的建表与幂等 ALTER |
| `covers.py` | 209 | 下载、缩放、缓存键 |
| `config.py` | 273 | 结构固定，但覆盖优先级要逐条对齐 |

A 级合计约 2,500 行，主要是"体力活"，可用现有测试直接对照。

### 4.2 B 级：需要设计与对比测试（中风险）

| 模块 | 行数 | 风险点 |
|---|---:|---|
| `database.py` | 1,517 | 动态 SQL、JSON-in-TEXT、单连接语义、`user_data` 与 `movie.id` 的孤儿不变量 |
| `scanner.py` | 1,774 | 294 行编排、并发刮削、取消、清理保护、特殊集判定 |
| `title_match.py` + `tmdb.py` 季集逻辑 | 1,789 | 137 处正则、lookaround、季集合并启发式，行为漂移高发 |
| `subtitles.py` | 766 | ffmpeg 调用、编码探测、字体匹配、ASS/VTT 转换 |
| `stream.py` | 238 | Range 语义、转码进程生命周期、线程/任务模型差异 |
| `watcher.py` + `auto_scrape.py` | 286 | 事件合并、15 秒 debounce、根目录热更新 |
| `main.py` | 1,153 | 64 个路由 + 中间件顺序 + SPA fallback 重写 401 |
| `javdb.py` / `bangumi.py` | 563 | HTML 正则抓取、限速、缓存 |
| `tmdb.py` | 1,167 | 多语言、Logo 优先级、季集合并、图片选择 |

B 级是迁移的主体工作量，约 9,200 行。

### 4.3 C 级：高风险或需要产品决策

| 模块 | 行数 | 为什么高风险 |
|---|---:|---|
| `updater.py` | 1,953 | 生成 shell 脚本、`docker inspect` 回放、compose YAML、容器改名回滚；`test_docker_update_safety.py` 431 行是行为规范 |
| `scraper_plugins.py` + `scrapers/registry.py` | 766 | 用户插件是任意 Python 代码，Rust 无法直接加载 |
| `main.py` 中间件部分 | 约 100 | SPA fallback 必须最外层，否则深链接会拿到裸 401 |
| `frontend/src` | 13,991 | React/ArtPlayer/libass-wasm/three.js/Capacitor，重写无收益 |

---

## 5. 关键风险与额外开发成本

### 5.1 插件系统：本次迁移唯一的"硬缺口"

现状：

- `scraper_plugins.py` 接收用户上传的 zip（≤2 MB、≤32 文件、≤4 MB 解压），校验 `plugin.json` 后落盘到 `data/scraper_plugins/<name>/<version>/`。
- `scrapers/registry.py:118-143` 用 `importlib.util.spec_from_file_location` 加载 `plugin.py`，再 `getattr(module, class_name)`，要求子类化 `BaseScraper`。
- 内置刮削器也走同一套 manifest 机制，但代码随应用发布。

Rust 没有等价的"加载任意 Python 类"能力。三种方案：

| 方案 | 兼容性 | 成本 | 评价 |
|---|---|---:|---|
| A. 声明式 HTTP 插件（JSON 描述搜索/详情接口 + 字段映射） | 不兼容现有 Python 插件 | 10–18 人日 | **推荐**；覆盖大多数"换一个站点"的需求，安全面最小 |
| B. WASM 插件 ABI（`wasmtime`，插件用 Rust/AssemblyScript 编写） | 不兼容，需重写插件 | 18–28 人日 | 适合长期生态，但短期内没有插件作者 |
| C. 内嵌 CPython（`pyo3`）或独立 Python sidecar | 完全兼容 | 12–25 人日 | 保留了 CPython 依赖，抵消了"去 Python"的主要收益 |

**建议：** 先统计现有用户上传插件的真实数量与用途。如果只有个位数，选 A，并在发布说明中提供迁移指南；如果插件生态是核心卖点，选 C，但把它定位为"过渡兼容层"，同时推进 A。

### 5.2 正则语义差异

Rust `regex` 不支持 lookaround，而现有代码有 10 处依赖：

- `title_match.py:21,24`：JAV 编号前后边界 `(?<![A-Z0-9])` / `(?![A-Z0-9])`
- `title_match.py:33`：TMDB 畸形标记的前瞻
- `title_match.py:40`、`tmdb.py:576,751`、`subtitles.py:583`：`[01]` 后必须跟 `[标签]` 的判定
- `title_match.py:70`：独立集数前后边界
- `subtitles.py:606,608`：语言标记边界

三个选项：

1. 用 `fancy-regex`（支持 lookaround，但回溯引擎更慢，且有灾难性回溯风险）。
2. 改写为"捕获组 + 手工边界检查"（推荐，性能最好，但需要逐条验证）。
3. 用 `regex-automata` 的 DFA 加自定义前后扫描。

`title_match.py` 只有 622 行，却是产品识别准确率的核心。**必须建立真实文件名金标语料**（建议 300–500 条，覆盖电影、番剧、JAV、花絮、多季、特典、中文括号、Release Group），用 Python 版本生成期望输出，Rust 版本逐条对比。该项单独计 5–8 人日。

### 5.3 SQLite 与数据兼容

- 现用**单连接** + 全局写信号量（`scanner.py:47`），所有查询串行；Rust 用 `SqlitePool`（建议 5–10 连接）+ WAL，可让读请求不再被扫描阻塞。这是本项目最实在的性能收益。
- 动态 SQL 很多（`get_movies`、`get_recent_watched`、文件夹树聚合），sqlx 的编译期 `query!` 宏不适用，应统一用 `query_as` + `QueryBuilder`，并保留 SQL 文本以便对照。
- **迁移不能换 schema。** 直接复用 11 张表、索引、`COALESCE(content_role,'main')`、LIKE 转义和 TEXT 时间戳；只把 `init_schema()` 的幂等 ALTER 逻辑原样移植，避免用户升级时丢数据。
- `sqlite3.Connection.backup()` 在 sqlx 中没有等价 API。备份可改用 `VACUUM INTO '<path>'`（推荐，WAL 安全）或仅为备份路径引入 `rusqlite`。
- `user_data.item_id = movie.id` 没有外键；`movie.id` 是 AUTOINCREMENT，重扫会生成新 id。必须保留"按 path upsert、不轻易删行"的现有语义，否则观看进度会永久孤儿化。
- JSON 列（`cast`、`crew`、`local_metadata`、`external_audio_tracks`、`review_candidates`）是 TEXT，写入格式必须逐字节一致，否则前端解析会退化。

### 5.4 并发模型

| 现状 | Rust 对应 | 注意 |
|---|---|---|
| 单事件循环 + `asyncio.Semaphore` | `tokio::sync::Semaphore` | 全局/每库/每站点三层限流要保留 |
| 每媒体根 `asyncio.Lock` | `DashMap<String, Arc<Mutex<()>>>` | 防止同库并发扫描 |
| `asyncio.to_thread(scan_media)` | `spawn_blocking` 或 `rayon` | 目录遍历、正则、哈希不能阻塞运行时 |
| `request_cancel_scan` 标志位 | `CancellationToken` + `select!` | 取消要能中断刮削等待 |
| `ContextVar` 缓存绕过 | 显式 `ScrapeContext { bypass_cache }` | 不要用 task-local 隐式传递 |
| 同步生成器流式响应（线程池） | 异步 `ReaderStream` | 每个转码流不再占一个线程 |

`stream.py` 目前用 `subprocess.Popen` + 同步 `read()` 生成器，Starlette 会把它放到线程池执行。并发 10 路转码就占 10 个线程；Rust 用异步子进程 + `Body` 流可把成本降到任务级。这是迁移后最直观的并发收益之一。

### 5.5 流媒体与转码

必须逐项保留的行为：

- `Range: bytes=start-end` 的 206 响应、`Content-Range`、`Accept-Ranges`、`Content-Length`；
- 无 Range 时的整文件流式输出；
- `?transcode=audio|full` 的 ffmpeg 参数（`-c:v copy` / `libx264 ultrafast crf23`、AAC 192k、fragmented MP4）；
- 响应头 `X-Content-Duration`、`X-Transcode-Start`、`X-Transcode-Mode`；
- 客户端断开后 2 秒内终止 ffmpeg 进程组，避免僵尸进程；
- AC3/EAC3/TrueHD/DTS 的自动转码判定在前端，后端只负责执行。

Rust 侧建议：`tokio::process::Command` + `.kill_on_drop(true)`，配合 `tokio::select!` 监听连接关闭；用 `tokio-util::io::ReaderStream` 输出，块大小保持 1 MB。需要专门做"10 路并发 + 随机 seek + 中途断开"的压测。

### 5.6 自更新与容器编排

`updater.py` 是单文件最大的模块（1,953 行），复杂度主要不在 Rust 难写，而在**它操作的是用户的部署环境**：

- `docker inspect` 读取容器配置，回放 bind mount、named volume、`Config.User`、`GroupAdd`、`SecurityOpt`、`Init`、`StopTimeout`、`LogConfig`、`Devices`、`ExtraHosts`；
- 生成 compose YAML，named volume 必须声明 `external: true`；
- 生成 `docker run` 脚本，失败时通过容器改名回滚；
- 用 `shlex.quote` 处理密码等敏感值，日志里必须脱敏；
- 通过 helper 容器把日志写到 `data/updates/docker-update.log`。

Rust 可以完成同样的字符串拼装与进程调用，但**没有类型系统能保证 shell 语义正确**。建议：

1. 把"生成脚本"与"执行脚本"分离，脚本生成做成纯函数，用表驱动测试覆盖 `test_docker_update_safety.py` 的全部用例；
2. 执行层仍调用 `/bin/sh`，不要在 Rust 里模拟 shell 的引号/退出码行为；
3. 迁移顺序放到最后，且在真实 Docker 环境做一次完整升级/回滚演练。

### 5.7 图片、字体、字幕编码

- Pillow 的 Lanczos 缩放与 JPEG 编码和 `image` crate 的输出不会逐字节一致。封面是 500px、q80，剧照 300px、q75，视觉差异可接受，但**缓存键必须保持一致**：`covers.py:31` 用 `md5("continue:" + resolved_path + mtime_ns + size)[:16]`，Rust 必须复刻同样的输入字符串和十六进制截断，否则升级后全量重生成。
- `fontTools` 只用于读取字体族名（`subtitles.py:205-228`），`ttf-parser` 足够；TTC 用 `fonts_in_collection` 遍历。
- `charset-normalizer` 用于字幕编码探测。Rust 用 `chardetng` 检测、`encoding_rs` 解码；GBK/Big5/UTF-8 BOM 的判定顺序需要用真实字幕样本回归。
- ASS/SSA 不做转换，直接透传；SRT 等转 WebVTT 仍走 ffmpeg。前端 libass-wasm 的字体配置不变。

### 5.8 前端：不建议迁移

前端的技术权重在三个 JS 生态库上：

- **ArtPlayer 5**：播放器实例、事件、设置面板、自定义插件（`artplayerPluginAss`）；
- **@jellyfin/libass-wasm**：ASS/SSA 的 WASM 渲染与 canvas 合成；
- **three.js**：VR/360° 视频层。

用 Leptos/Dioxus/Yew 重写，仍然要通过 `wasm-bindgen` 与这些 JS 库互操作，等于把 13,991 行 React 改成"Rust 壳 + 大量 JS 胶水"，同时丢掉 React 生态、Capacitor 工具链和现有 95 个 API 方法的类型约束。**收益为负。**

可行的轻量改进：用 `ts-rs` 或 `typeshare` 从 Rust DTO 生成 TS 类型，替代手写 `api/types.ts`，保证契约同步。

### 5.9 构建与交付

- Python 镜像只需装 wheel，Rust 需要为 amd64/arm64 分别编译。CI 要引入 `cross`、`cargo-zigbuild` 或 buildx QEMU，构建时间会明显上升。
- 若用 `musl` 静态链接，需确认 ffmpeg 仍是外部二进制（不静态链接），字体路径不变；若用 `glibc`，基础镜像可从 `python:3.12-slim` 换成 `debian:bookworm-slim`，体积下降。
- 应用包更新从"替换 Python 目录"变成"替换单个二进制"，逻辑更简单，但 `VERSION`、`data/releases/` 布局、启动脚本和回滚指针要保持兼容。
- Android 客户端不受影响；API 契约不变即可。

### 5.10 行为验证成本

现有 26 个测试文件是重要资产，但不少测试直接 import Python 模块、断言内部函数。Rust 版本无法复用这些测试，需要两层验证：

1. **纯函数金标对比**：`title_match`、`anime_naming`、`services/folders`、`scrapers/utils`，用固定输入生成 JSON 快照，两边逐条 diff。
2. **黑盒契约对比**：同一份数据库副本 + 同一套媒体 fixture，分别启动 Python 与 Rust 服务，回放相同请求，比较状态码、响应 JSON（归一化时间/排序）和数据库 dump（按 `path` 对齐，不按 `id`）。

建议把这套"双跑对比工具"当作 P0 交付物，而不是测试阶段的临时脚本。

---

## 6. 建议的分阶段重构路径

> 原则：**契约先行、读路径先行、影子对比、可随时回退。** 不做 big-bang 重写。

### P0 契约冻结与基线（1–2 周，5–8 人日）

- 导出 `/openapi.json` 快照，登记 101 个路由与 95 个前端调用。
- 建立 fixture 媒体库：电影、剧集、番剧、JAV、`sp` 花絮、多季、外挂字幕各若干。
- 生成金标：文件名解析、文件夹树、扫描结果、刮削结果（用录制的 HTTP 响应，避免真实网络波动）。
- 记录基线：冷启动时间、常驻内存、1 万文件扫描耗时、10 路并发转码的 CPU/线程数。
- **决策插件方案（A/B/C）。**

**门槛：** 金标可重复生成；插件方案获得产品确认；否则不进入 P1。

### P1 骨架与读路径（3–4 周，20–28 人日）

- Cargo workspace、axum 骨架、错误模型、`tracing`、配置加载。
- `AuthMiddleware`、Basic/Bearer、媒体 token、公开路径白名单。
- `SqlitePool` + 幂等迁移，直接跑在现有数据库副本上。
- 读接口：movies、folders、search、detail、continue、favorites、categories、media-roots、library-settings。
- 托管现有 SPA，复刻中间件顺序与 401→index.html 行为。

**门槛：** 读接口 diff 差异 <2%；认证/安全回归全绿；数据库无需迁移即可打开。

### P2 扫描与本地元数据（3–4 周，25–35 人日）

- `walkdir` 扫描、`sp` 特殊集、跳过目录、NFO/封面/年份。
- `anime_naming`、`title_match`、本地字段写入。
- SQLite 写入、进度、取消、每根锁、清理保护（5 道 guard）。
- watcher + auto-scrape 合并与 debounce。

**门槛：** 同一媒体库扫描后按 `path` 对齐的 DB dump 完全一致；清理保护用例全过。

### P3 刮削与图片（3–4 周，25–35 人日）

- TMDB（电影/剧集/合集）、Bangumi、Javdatabase、auto 回退链。
- 缓存 TTL、手动绕过、请求间隔、并发限流。
- 季集合并、Logo 优先级、剧照/封面下载与压缩。

**门槛：** 录制响应回放下，刮削结果字段级一致；缓存命中率不低于基线。

### P4 播放与字幕（2–3 周，15–22 人日）

- Range 流、整文件流、AC3/全量转码、进程回收。
- 字幕轨道探测、外挂匹配、WebVTT 转换、字体上传/下载。
- 缩略图、继续观看截图、外部播放 M3U。

**门槛：** 字节级 Range 测试；10 路并发 + 随机 seek + 断连压测通过。

### P5 管理面（2–3 周，8–12 人日）

- 备份/恢复（core/full、上传恢复）、设置读写、库密码、审核队列。

### P6 自更新与交付（2–3 周，12–18 人日）

- app-package 下载/解压/替换/回滚；Docker inspect/compose/run 脚本；版本基线比较。
- 多架构镜像、健康检查、entrypoint、发布脚本。
- 插件管理（按 P0 决策实现）。

**门槛：** 在真实 Docker 环境完成一次升级 + 一次失败回滚演练。

### P7 切换与收尾（2 周，12–18 人日）

- 影子模式运行 2–4 周：Rust 读同一 DB 副本，回放真实请求。
- 灰度：先切读接口，再切扫描/刮削，最后切写接口与自更新。
- 保留 Python 镜像作为回退 tag，至少一个大版本。
- 更新 `CLAUDE.md`、`AGENTS.md`、`README`、`CHANGELOG` 与 release 流程。

---

## 7. 工作量评估

### 7.1 分项估算

| 阶段 | 内容 | 人日 |
|---|---|---:|
| P0 | 契约、fixture、金标、基线、插件决策 | 5–8 |
| P1 | 骨架、配置、认证、DB、读接口、SPA | 20–28 |
| P2 | 扫描、命名、本地元数据、监听 | 25–35 |
| P3 | 刮削、缓存、图片 | 25–35 |
| P4 | 流媒体、转码、字幕 | 15–22 |
| P5 | 备份、设置、权限 | 8–12 |
| P6 | 自更新、Docker、发布、插件 | 22–33 |
| P7 | 影子对比、切换、文档 | 12–18 |
| **合计** |  | **132–191** |
| **含 15% 缓冲** |  | **152–220** |

按 21 人日/月折算：**7.2–10.5 人月**。两名熟悉 Rust 的工程师并行（P2/P3 可拆分）约 **4.5–6 个月**；单人约 **8–11 个月**。若团队没有生产级 Rust 经验，再增加 30–50%。

### 7.2 不同范围的情景

| 情景 | 范围 | 人日 | 日历（2 人） | 适用条件 |
|---|---|---:|---|---|
| MVP | 读接口 + 扫描 + 播放，保留 Python 做刮削/管理 | 70–90 | 2–2.5 个月 | 只想验证 Rust 可行性与性能 |
| 后端等价 | 本文全部 P0–P7 | 152–220 | 4.5–6 个月 | 愿意承担双维护窗口 |
| 后端 + 插件 WASM | 额外实现插件宿主与示例 | +15–25 | +0.5 个月 | 插件生态是卖点 |
| 全栈 Rust | 再加 Leptos/Dioxus 前端 | +120–180 | +3–4.5 个月 | 不推荐 |

### 7.3 不含在估算内的内容

- 新产品功能、UI 改版、移动端原生能力；
- 历史数据清洗、媒体库重新整理；
- 因 Rust 版本升级、crate 破坏性变更带来的维护；
- 用户插件从 Python 迁移到新 ABI 的社区支持成本。

---

## 8. 方案对比与决策建议

| 方案 | 成本 | 风险 | 收益 | 建议 |
|---|---:|---|---|---|
| A. 保持 Python，做内部重构 | 20–35 人日 | 低 | 降低耦合、修 SQLite/阻塞 I/O | 若目标只是"更好维护"，选它 |
| B. PyO3 扩展热路径 | 20–35 人日 | 中低 | 文件名解析、图片、扫描提速 | 若目标只是"更快"，选它 |
| C. 后端全量 Rust | 152–220 人日 | 中高 | 单二进制、低内存、SQLite 并发、长期安全 | **推荐，但设 P0/P1 门槛** |
| D. 全栈 Rust | 272–400 人日 | 高 | 技术栈统一 | 不建议 |

### 最终判断

- **技术上可行：** 后端没有不可替代的 Python 特性；唯一硬缺口是用户插件，而它可以通过产品决策解决。
- **工程上要克制：** 如果动机是"Python 慢"，这次迁移大概率不划算——真正的瓶颈是 SQLite 串行化和阻塞调用，Python 内部也能修。
- **值得做的理由：** 单二进制交付、镜像/内存下降、扫描期间的 API 响应、转码并发成本、长期并发安全。这些是 Rust 的真实优势，但属于"工程品质"而非"用户可见功能"。
- **建议决策：** 先投入 6 周做 P0+P1。如果读接口 diff 能稳定在 2% 以内、团队确认插件方案、且能接受 4–6 个月双维护，则继续；否则退回方案 A 或 B。

---

## 附录 A：关键证据索引

| 事实 | 位置 |
|---|---|
| 101 个路由、64 个仍在 `main.py` | `backend/app/main.py`、`backend/app/routers/*` |
| 中间件顺序与 SPA fallback | `backend/app/main.py:107-122`、`CLAUDE.md` Architecture |
| 认证与媒体 token | `backend/app/security.py:34-133` |
| PBKDF2 存储格式 | `backend/app/database.py:728-760` |
| 单 SQLite 连接 | `backend/app/database.py:72-92` |
| 全局写信号量 | `backend/app/scanner.py:47` |
| 扫描编排 | `backend/app/scanner.py:83-185`、`503-798` |
| 清理保护 | `backend/app/scanner.py:816-980` |
| Range/转码 | `backend/app/stream.py:79-238` |
| 缓存键生成 | `backend/app/covers.py:21-32`、`176-209` |
| 插件动态加载 | `backend/app/scrapers/registry.py:118-143` |
| 插件 zip 校验 | `backend/app/scraper_plugins.py:17-200` |
| 缓存绕过 ContextVar | `backend/app/scraper_cache_policy.py:8-21` |
| lookaround 正则 | `title_match.py:21,24,33,40,70`、`tmdb.py:576,751`、`subtitles.py:583,606,608` |
| Docker 自更新 | `backend/app/updater.py:1240-1942` |
| 自更新安全测试 | `backend/tests/test_docker_update_safety.py` |
| 死代码 `models.py` | `backend/app/models.py`（0 处引用） |

## 附录 B：建议的 Cargo 依赖清单

```toml
[ dependencies ]
axum = "0.8"
axum-extra = { version = "0.10", features = ["multipart", "typed-header"] }
tokio = { version = "1", features = ["full"] }
tokio-util = { version = "0.7", features = ["io"] }
tower = "0.5"
tower-http = { version = "0.6", features = ["fs", "cors", "compression-gzip", "trace", "limit"] }

serde = { version = "1", features = ["derive"] }
serde_json = "1"
validator = { version = "0.20", features = ["derive"] }
figment = { version = "0.10", features = ["env", "toml", "json"] }
dotenvy = "0.15"

sqlx = { version = "0.8", features = ["runtime-tokio", "sqlite", "chrono", "json"] }
reqwest = { version = "0.12", default-features = false, features = ["rustls-tls", "json", "stream", "gzip"] }
image = { version = "0.25", features = ["jpeg", "png", "webp"] }
ttf-parser = "0.25"
chardetng = "0.1"
encoding_rs = "0.8"

regex = "1"
fancy-regex = "0.14"          # 仅用于无法改写的 lookaround 模式
scraper = "0.21"              # 可选：Javdatabase HTML
walkdir = "2"
notify = "8"
notify-debouncer-full = "0.5"

hmac = "0.12"
sha2 = "0.10"
pbkdf2 = "0.12"
subtle = "2.6"
base64 = "0.22"
rand = "0.9"

tar = "0.4"
flate2 = "1"
zip = "2"
chrono = "0.4"
dashmap = "6"
thiserror = "2"
anyhow = "1"
tracing = "0.1"
tracing-subscriber = { version = "0.3", features = ["env-filter"] }
tracing-appender = "0.2"
mime_guess = "2"
http-range-header = "0.4"

# 可选：仅在选择“兼容 Python 插件”方案时引入
# pyo3 = "0.23"
# 可选：仅在选择 WASM 插件方案时引入
# wasmtime = "27"
```
