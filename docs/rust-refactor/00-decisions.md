# 00 · 决策记录

决策一经记录，所有 agent 必须遵守。要推翻决策，先由总协调新增一条 ADR 并标明它取代哪一条；不允许在代码里“悄悄偏离”。

## 已定决策

### ADR-001 整体切换，不做渐进替换
- **决定**：Rust 后端全部完成并通过影子对比后，通过一次完整 Docker 镜像更新切换。切换前 Python 继续作为唯一的生产后端。
- **约束**：
  - 任何时候都不让 Python 与 Rust 同时扫描、刮削或写入**正式**数据库；影子验证只用数据库副本和录制的请求。
  - 前端功能包改造（F 车道）可以先完成，但必须同时兼容 Python 后端（回退加载模式，见 [04-hot-swap.md](04-hot-swap.md#6-前端热替换)），否则不得合入会发布的分支。
- **后果**：切换前用户拿不到 Rust 带来的改进；风险集中在切换点，所以 P5 / P6 的演练门槛不可省略。

### ADR-002 已知缺陷由 Rust 版修复
- **决定**：[01-findings.md](01-findings.md) 中列出的缺陷不在 Python 中修复（安全或数据损坏级别的紧急情况除外，走 [python-drift.md](python-drift.md)）。Rust 实现直接写出正确行为，并逐条登记为 DIFF。
- **后果**：金标对比时，这些差异是“预期差异”，对比工具按 DIFF 编号放行；未登记的差异一律视为缺陷。
- **补充（2026-10-21，用户确认）**：安全类缺陷 F-04（初始化前可伪造媒体 token）、F-05（config.json 损坏后重新开放管理员注册）同样**随迁移一起修复**，不在 Python 中先行修补。

### ADR-003 文档位置与 Python 冻结
- **决定**：本目录是唯一的规划来源。从本目录合入起，`backend/app` 进入冻结期。
- **约束**：冻结期只接受安全或数据损坏级别的修复；每一次修改都必须登记到 [python-drift.md](python-drift.md)，并重新生成受影响的规格和金标。

### ADR-004 后端技术栈
- `tokio` + `axum` + `tower` / `tower-http`（HTTP）；`hyper`（网关反向代理）；`rusqlite`（开启 `bundled`、`hooks`、`backup` 特性）用于 SQLite；`reqwest`（rustls）用于出网请求；`wasmtime`（component model）用于插件；`tracing` 用于日志；`serde` / `serde_json` 用于序列化；`schemars` 和 `utoipa` 用于生成 JSON Schema / OpenAPI。
- **不用 sqlx 的原因**：需要 SQLite 的 authorizer 回调（限制模块只能读取被授权的表）和在线备份 API，这两者 rusqlite 都直接支持；而且大量动态 SQL 用不上 sqlx 的编译期检查。
- 正则默认用 `regex`；遇到依赖 lookaround 的模式，改写为“捕获组 + 手工检查边界”，**禁止引入 `fancy-regex`**（避免灾难性回溯）。如确实无法改写，由契约负责人另立 ADR。

### ADR-005 进程模型
- 采用单容器、多进程。PID 1 是 `mt-host`（负责监管，并转发 SIGTERM）。
- 原生业务模块各自是一个独立进程；每个 Wasm 插件由一个独立的 `plugin-runner` 进程承载。
- 网关 `mt-gateway` 和写服务 `mt-storaged` 也是独立进程，由 host 监管。

### ADR-006 存储：读直连，写集中
- 各模块通过 `mt-store` 库打开**只读**连接，SQLite authorizer 按模块清单声明的表/列授权，越权读取直接报错。
- 所有写入都通过 `mt-storaged`（唯一写者）提供的类型化命令完成；每条命令都属于某个“列组”，只有该列组的所有者模块才能调用。
- 原因：原规划要求所有读请求也走存储进程，列表接口要额外付出一次 IPC 和 JSON 序列化的开销；而 SQLite 本来就只允许单写者，把写入集中起来既不损失性能，又能统一管理事务和租约。

### ADR-007 网关只做反向代理
- 各模块直接实现现有的公开 HTTP 路径；网关按路由表通过 UDS 把原始 HTTP 请求转发给对应模块的当前代次，不做协议转换，因此流式响应、Range 和背压都能保留。
- 鉴权集中在网关完成。公开白名单冻结在网关代码里，模块清单不能自行声明公开路由。

### ADR-008 插件：Rust → Wasm Component
- 刮削插件统一编译为 WIT `mediatree:scraper@1` 接口的 Wasm Component。插件只能通过宿主导入的能力（HTTP、缓存、日志、只读配置）工作，**不能写数据库**。
- 第三方上传仅限 Wasm 插件，且上传后默认停用。旧 Python 插件显示“需要迁移”状态（DIFF-014）。

### ADR-009 版本与发布
- 版本号沿用 `0.0.00` 三段格式，统一一个版本基线。
- 模块不单独编版本号：每个模块的版本就是它所在应用包的版本；应用包内各文件的 sha256 用来判断哪些模块实际发生了变化。
- 首次切换到 Rust 必须走完整镜像更新，`BASE_API_VERSION` 升为 `2`。之后的兼容更新按 [04-hot-swap.md](04-hot-swap.md#5-更新分档) 分为三档。
- 切换版本号按 `CLAUDE.md` 规则顺延，**建议为 `1.2.00`**（最终由总协调在 G 阶段确认）。

### ADR-010 前端
- 保留 React 18、ArtPlayer、libass-wasm、three.js、Capacitor。
- 采用应用壳 + 独立 ESM 功能包。React、ReactDOM、react-router 由应用壳通过 import map 统一提供，功能包把它们声明为 external。
- 功能包优先从**所连服务器**的清单加载，失败时回退到应用壳内置版本（Web 构建内置在 dist 中，Android 内置在 APK 中）。

### ADR-011 基线 commit 已确定（A0 完成）
- **决定**：Rust 重构的基线 commit 为 `7975fff6be395f3505728a189ac67b1c86ff1b74`（`main` 上的 `chore: freeze 1.1.01 baseline and add rust refactor plan`）。集成分支 `rust-refactor` 从该 commit 拉出。
- **纳入基线的原工作区改动**（这些改动此前未提交，现已作为基线的一部分入库）：
  - `backend/app/config.py`：`.env` 加载顺序（仓库根 → 工作目录，后者覆盖）；`extra="ignore"`。
  - `backend/app/scanner.py`：清理保护五道关卡与 `CleanupResult.cleanup_skipped`。
  - `backend/app/updater.py`：完整镜像更新的回放保真（命名卷、User/GroupAdd/SecurityOpt/Init/StopTimeout/LogConfig/Devices/ExtraHosts、`shlex.quote` 执行脚本、rename 换容器、helper 日志挂载），以及应用包与镜像的统一版本基线比较。
  - `backend/tests/test_updater_versions.py` 增补；新增 `backend/tests/test_docker_update_safety.py`、`test_env_file_loading.py`、`test_scan_cleanup_safety.py`。
  - `CLAUDE.md`、`AGENTS.md`：Rust 重构入口与 `backend/app/**` 冻结说明。
  - `docs/rust-refactor/**`、`docs/rust-migration-assessment.md`。
  - 删除 `.codex/`（改为继承全局 `~/.codex/` 配置，与 `AGENTS.md` 的表述一致）。
- **不纳入基线**：`.workbuddy/`（工具产物，保持未跟踪，不入库）。
- **基线验证**（在本 commit 上实际执行）：
  - `cd backend && PYTHONPATH=. python3.11 -m unittest discover -s tests -p 'test_*.py'` → `Ran 368 tests in 17.849s` / `OK`
  - `python3.11 -m compileall -q backend/app` → 通过
- **约束**：
  - 所有 spec、金标、契约快照、`fixtures/golden/*/MANIFEST.json` 必须标注本 commit；`01-findings.md` 中的行号以本 commit 为准。
  - 本 commit **只在本地**，未推送；`main` 领先 `origin/main` 一个提交，所以不改变对外发布基线，版本号仍为 `1.1.01`。
  - 切换版本号仍按 OPEN-1 在 G3 前定稿。

### ADR-012 每张卡一份状态文件（并行派发防冲突）
- **决定**：并行派发的任务卡，各自写 `docs/rust-refactor/lanes/<车道>/<卡号>.md`（由本卡 agent 创建并维护），**不再各自修改 `lanes/<车道>/STATUS.md`**。车道级 `STATUS.md` 只由总协调在合并后汇总。
- **原因**：同一车道常有多张卡并行（W0 第一批里 A1 / A4 / A7 同属 A 车道，B1 / B6 / B11 同属 B 车道）。若各卡都改同一个 `STATUS.md`，每次合并必然冲突，而冲突解决成本远高于收益。
- **后果**：
  - 卡级文件是 agent 的**原始证据**（命令 + 输出原文），车道 `STATUS.md` 是总协调汇总后的**索引与结论**。两者不重复贴内容，`STATUS.md` 中引用卡级文件路径。
  - 卡级文件与实现提交一起进 PR，评审者以卡级文件为准。
  - 单卡顺序执行（一次只派一张）时，仍可用卡级文件，保持一致。

### ADR-013 A1 契约的四个口径（回答 A1 §4.4）
- **决定**：以下四点由总协调定稿，后续不得自行改动（改动走 CCR）。
  1. **GET+HEAD 用两行记录**：`api_default_subtitle_font` 与 `api_serve_font` 各占两行，`python_handler` 记装饰器行号。理由：`python_handler` 的事实来源是装饰器，两行才能与 AST 提取一一对应；按**处理函数**计仍是 101。`routes.yaml` 头部的 `Conventions` 已写明，`validate_routes.py` 同时校验两种口径（`owner rows` vs `owner handler functions`）。
  2. **`GET /api/subtitle-fonts/`（空名）改为 404**：Python 现状 500，已批准为 DIFF-048。
  3. **`POST /api/movies/{id}/cover` 按 `Content-Type` 分派**：JSON 读 `{url}`、multipart 读文件。Python 的 JSON 分支恒不可达（`File()` 导致 `data` 恒为 `None`，已实测复现），已批准为 DIFF-049。这条会改变前端可见行为，属于修复。
  4. **5 个刮削类接口的 `timeout_ms` 保持 120000**，不改数字。理由：`/api/scan` 之外的接口都不该被网关统一超时杀掉；若实测被回退链拖超时，由 E10 提交 CCR 申请改为 `0`（不限），并同时更新 `02-architecture.md` §7 与 `contracts/routes.yaml`，三处必须一致。
- **axum 三处实现约束**（A1 实测，写入 `routes.yaml` 的 `notes`，实现者必须照做）：`.m3u` 后缀不能挂在参数段上（axum 0.8 panic），改用 `{filename}` 且非整数 id 回 **422**；matchit 不允许 `{name}` 与 `{*name}` 同段，subtitle-fonts 全走 catch-all 且 DELETE 自行拒绝含 `/` 的名字；`{*file_path}` 不接受空尾。

## 对原规划的优化

| # | 原规划 | 优化后 | 原因 |
|---|---|---|---|
| 1 | 网关做 HTTP/JSON 接口转换 | 网关只做反向代理，模块直接实现公开路径（ADR-007） | 少一层协议映射，流式与 Range 天然保留 |
| 2 | 业务模块的读写全部经存储服务 | 读直连 + authorizer，写集中（ADR-006） | 读路径没有 IPC 开销；写入单点更易做事务与租约 |
| 3 | 播放会话绑定模块代次，包括后续 seek | 不做绑定；旧代次排空进行中的响应即可 | Range 和转码 seek 本来就是无状态的新请求 |
| 4 | 模块包独立升级 | 模块版本 = 应用包版本，按 sha256 差异只替换变化的模块 | 避免第二条版本轨道，符合统一基线规则 |
| 5 | — | SDK 让同一个模块既能进程内挂载，也能作为独立进程运行 | 各 agent 不需要完整编排就能测试自己的模块 |
| 6 | 扫描状态持久化 | 统一的任务注册表（runtime.db），`/api/scan/status` 从任务聚合 | 扫描、刮削、更新、备份共用一套可查询、可取消、可恢复的机制 |
| 7 | — | 用 `ScrapeContext.bypass_cache` 显式传递是否绕过缓存 | 替代 Python 的 ContextVar，跨进程也成立 |
| 8 | 插件提供 search / detail / resolve | 增加 `episodes` 和 `extras`；插件不写库 | 覆盖 TMDB 10 个透传接口；修复刮削与存储耦合（F-11） |
| 9 | — | 回退兼容设计（[05-data-compat.md](05-data-compat.md#8-回退到-python-镜像的保证)） | 整体切换必须有真实可用的回退路径 |
| 10 | — | Android 壳优先加载服务器清单，回退到 APK 内置功能包 | APK 版本与服务器版本经常不一致 |
| 11 | 模块包只校验 sha256 | 原生模块和功能包都要求 ed25519 签名 | 同源 sha256 只能证明完整性，不能证明来源 |
| 12 | — | 网关按路由设置超时；`/api/version` 改由 host 提供 | `/api/scan` 是长阻塞请求（F-10）；版本接口必须常在线（F-12） |
| 13 | — | 先做规格提取和金标，再实现；探索者与实现者由不同 agent 担任 | 避免“读一点写一点”导致的行为漂移 |
| 14 | — | Python 冻结 + drift 登记 | 防止金标在实现过程中失效 |

## 待决事项（由总协调在标注阶段前定稿）

| 编号 | 问题 | 默认处理 | 截止 |
|---|---|---|---|
| OPEN-1 | 切换版本号 | `1.2.00` | G3 前 |
| OPEN-2 | 媒体库密码服务端不生效（F-09）：是修复为真正的服务端访问控制，还是保持现状 | **已定稿（2026-10-21，用户）：保持现状**（DIFF-011），只在前端提示。理由：真正做服务端访问控制属新增功能，不在重构范围，且会给每个读接口加鉴权开销 | 已定稿 |
| OPEN-3 | `/api/scan` 目前阻塞到扫描和刮削结束才返回（F-10）：是否改为立即返回任务 ID | 保持阻塞语义，另提供 `/api/tasks` | E3 开工前 |
| OPEN-4 | 封面图片重新编码与 Pillow 的输出不会逐字节一致：可接受的视觉误差阈值 | SSIM ≥ 0.98，缓存键必须完全一致 | E9 开工前 |
| OPEN-5 | 是否保留 Basic 认证 | **已定稿（2026-10-21，用户）：保留**（IINA / VLC / mpv 等外部播放器与用户脚本依赖它） | 已定稿 |
| OPEN-6 | JSON 响应是否开启 gzip（DIFF-013） | **已定稿（2026-10-21，用户）：开启**，但 `/api/stream`、`/api/media` 等字节流除外 | 已定稿 |
