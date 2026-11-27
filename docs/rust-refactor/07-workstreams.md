# 07 · 车道、波次与任务卡

## 1. 车道与目录所有权

| 车道 | 负责的目录 | 典型角色 |
|---|---|---|
| A 契约基线 | `contracts/`、`fixtures/`、`tools/golden/`（与 B 共用）、`rust/tools/contract-harness/`、`rust/tools/fixture-gen/` | 契约负责人 + 验证者 |
| B 规格提取 | `docs/rust-refactor/specs/`、`tools/golden/`、`fixtures/golden/` | 规格探索者 |
| C 平台核心 | `rust/Cargo.toml`、`rust/xtask/`、`rust/crates/{contracts,sdk,mt-ipc,mt-proc,mt-net,mt-fs,mt-auth}`、`rust/services/{host,gateway}` | 实现者 |
| D 存储 | `rust/crates/{storage-api,mt-store}`、`rust/services/storaged` | 实现者 |
| E 业务模块 | `rust/modules/<id>/`、`rust/plugins/<name>/`、`rust/services/plugin-runner`、`rust/crates/{mt-naming,mt-localmeta}` | 每个模块一名实现者 |
| F 前端 | `frontend/**`（`frontend/sdk` 的类型定义归契约负责人） | 实现者 |
| G 交付与切换 | `Dockerfile.rust`（切换时改名为 `Dockerfile`）、`docker/`、`scripts/`、`.github/workflows/`、根目录文档 | 实现者 + 总协调 |

## 2. 波次总览

```
W0 ── A1..A10、B1..B11、C1..C3、D1..D2、F1           （全部可以并行；只依赖基线 commit）
W1 ── C4..C9、D3、E1(读)、E6+E8、F2..F4(home)         （P1 垂直切片门槛）
W2 ── E1..E16 全量、F4..F8                            （各模块并行，每个模块配实现者 + 评审者）
W3 ── G1..G7                                         （交付、影子对比、切换演练）
```

> **W2 的执行以 [11-w2-plan.md](11-w2-plan.md) 为准**（2026-11-27 提议）：先做整固卡 C10–C13、C6a/C6b、C7b、C11b、E1d、E6b、R1 与补评审 RV-1…RV-7，再分 W2-1 / W2-2 / W2-3 三批铺开。W1 遗留的 C6 拆为 C6a（host）与 C6b（sdk）；B3 剩余的 B3b、B3c 排在 W2-0a；E16 原来漏在 W2 行之外，已补上。

阶段门槛（总协调主持，验证者出具报告 `lanes/_gates/<wave>.md`）：

| 门槛 | 通过条件 |
|---|---|
| P0（W0 结束） | 基线 commit 已确定；`routes.yaml` 覆盖 101 个处理函数；金标重复生成 sha256 一致；夹具媒体可以重建；harness 能对 Python 自身跑出“零差异”；性能基线已记录 |
| P1（W1 结束） | 垂直切片可以演示：host 启动网关、storaged、catalog、bangumi 插件、home 功能包；在负载下热替换 catalog，请求零失败；kill 测试通过；回退正常；播放（临时由 Python 提供或使用 playback 原型）不中断 |
| P2 | catalog、user-state 的金标和 harness 差异为零（已登记 DIFF 除外）；用金标数据库副本直接启动，ID 和观看数据保持一致 |
| P3 | scan、watcher、metadata、三个插件、artwork 的金标一致；取消、恢复、挂载异常保护的用例全部通过 |
| P4 | playback、media-probe、subtitles 的 Range 字节级测试通过；seek 和字幕正常；客户端断连后进程回收；热替换期间版本保留 |
| P5 | backup、updater、模块管理完成；升级、失败回退、恢复演练通过；多架构镜像构建成功 |
| P6 | 影子对比没有未解释的差异；“Python → Rust → Python”往返演练通过；文档同步完成 |

## 3. 任务卡

字段说明：**依赖**指必须先完成的卡；**输入**是必读材料；**产出**是交付物的路径；**验收**是必须实际执行通过的命令或检查；**评审**是必需的评审类型；**规模**为 S（不超过 2 人日）/ M（3–5）/ L（6–10）/ XL（10 以上，建议再拆）。

### A 契约基线

| 卡 | 内容 | 依赖 | 输入 | 产出 | 验收 | 评审 | 规模 |
|---|---|---|---|---|---|---|---|
| A0 | 确定基线 commit（与用户确认，把工作区未提交的修改纳入或排除）；在 `rust-refactor` 分支建立本目录 | — | 01 §0 | `00-decisions.md` 新增 ADR，写明基线 commit | 用户确认 | 总协调 | S |
| A1 | 路由清单：逐个列出 101 个处理函数 → `contracts/routes.yaml`（字段见 03 §1） | A0 | `main.py`、`routers/*`、`security.py`、02 §2 | `contracts/routes.yaml`、`tools/golden/extract_routes.py` | 脚本统计结果 = 101 个处理函数 / 103 个装饰器；每条路由都有 owner 和 auth；`xtask check-routes` 通过 | 契约负责人 | M |
| A2 | 前端调用对照：`endpoints.ts` 中每个方法 → 对应路由 ID；找出没有前端调用的路由和不存在的路由 | A1 | `frontend/src/api/*` | `contracts/frontend-calls.yaml` | 每个 `api.*` 方法都有对应的路由 | 契约负责人 | S |
| A3 | OpenAPI 3.1：根据 A1、A6 和前端 `types.ts` 写出请求和响应的结构 | A1、A6 | 同上 | `contracts/openapi.yaml` | 用 `openapi.yaml` 校验 A6 录制的全部响应，零失败 | 契约负责人 | L |
| A4 | 夹具媒体生成器：用 ffmpeg 生成各类测试文件（h264+aac、h264+ac3、hevc+eac3、内嵌 ass/srt 字幕、外挂 GBK/Big5/UTF-16/UTF-8-BOM 字幕、nfo/poster/fanart、根目录 `sp` / 嵌套 `sp`、Season 目录、JAV 番号、发布组命名、`[tmdbid=]` 标记、超长文件名、中文路径） | A0 | 01 §5、B1、B2 | `rust/tools/fixture-gen/`、`fixtures/media/MANIFEST.json` | 在干净环境中两次生成的清单 sha256 一致 | 验证者 | M |
| A5 | 金标数据库：在 Python 上扫描 A4 的夹具，并用 A7 的录制数据刮削，生成 `fixtures/db/golden.db`；再生成一个包含观看进度、收藏、分类、标签的“用户态”副本 | A4、A7 | — | `fixtures/db/*.db`、生成脚本 | 重复生成后，按 path 对齐的数据导出 sha256 一致 | 验证者 | M |
| A6 | 请求语料：把 Python 作为黑盒启动，按 A1 为每条路由构造正常、边界、错误三类请求并录制请求和响应 | A1、A5 | — | `fixtures/http-corpus/*.jsonl`、录制脚本 | 覆盖率 = 101 条路由；包含 422 和 401 样本 | 契约负责人 | L |
| A7 | 上游录制：录制 TMDB / Bangumi / Javdatabase 的真实响应（脱敏，去掉 token）；建立“URL → 响应”回放表 | A0 | `tmdb.py`、`bangumi.py`、`javdb.py` | `fixtures/upstream/**` | Python 在回放模式下刮削 A4 夹具，结果稳定 | 验证者 | M |
| A8 | 性能基线：在同一台机器上测量 Python 的冷启动时间、RSS、扫描 1 万文件的耗时、扫描期间列表接口的 p50/p95、10 路转码的 CPU 和线程数、首屏加载 | A4 | 08 §5 | `docs/rust-refactor/lanes/_gates/baseline.md` | 每个数据至少测 5 次，报告中位数和 p95 | 验证者 | M |
| A9 | 修复差异清单初版：在 09 的基础上补充对比工具能识别的规则（字段路径和比较方式） | A1 | 09 | `contracts/diff-rules.yaml` | harness 能读取并按规则放行 | 契约负责人 | S |
| A10 | contract-harness：针对两个 base URL 回放 A6 语料；先归一化（时间戳、ULID、排序），再按 `diff-rules.yaml` 放行；对比数据库导出（按 path 对齐，而不是按 id）；生成 HTML 和 JSON 报告 | A6、A9 | 08 §2 | `rust/tools/contract-harness/` | Python 对 Python 的对比结果为零差异；人为注入的差异能被检测出来 | 验证者 | L |

### B 规格提取（全部只读；每张卡都要产出 `specs/<topic>.md` + 金标）

| 卡 | 主题 | Python 范围 | 金标形式 | 规模 |
|---|---|---|---|---|
| B1 | 命名解析 | `anime_naming.py`、`title_match.py`（含 lookaround 正则的改写说明：**实测本对文件 5 行 / 8 次**，全 `backend/app` 共 10 行 / 15 次，其余在 `subtitles.py`（归 B7）与 `tmdb.py`（归 B4）） | 300–500 条真实文件名 → JSON | L |
| B2 | 扫描与本地元数据 | `scanner.scan_media`、`services/folders.py`、`covers.find_local_episode_still`、`subtitles.find_external_audio_tracks`、清理保护 | A4 夹具 → 扫描结果 JSON + 清理用例表 | L |
| B3 | 元数据编排与字段合并 | `scrape_for_library`、`_apply_scraped_data`、`rescrape_*`、`search_for_scrape`、`apply_folder_scrape_result`、`build_fallback_chain`、刮削结果放行判定、`pending_review` | 回放上游数据 → 数据库导出 | XL（建议拆成 B3a 编排 / B3b 合并 / B3c 手动刮削） |
| B4 | TMDB 数据源 | `tmdb.py`、`scrapers/tmdb_*`、`auto_scraper.py`、Logo 优先级、季集合并、缓存语义 | 回放 → `apply-fields` JSON | L |
| B5 | Bangumi 和 Javdatabase 数据源 | `bangumi.py`、`javdb.py`、对应的 scraper、3 秒请求间隔 | 回放 → JSON | M |
| B6 | 目录查询与用户状态 | `database.py` 全部查询函数；收藏和已看状态存放在 `tags` 还是 `user_data`；进度阈值；`recent-watched`；文件夹树聚合；`_display_media_count_expr` | 金标数据库 → 各查询接口的响应 | L |
| B7 | 播放、探测与字幕 | `stream.py`、`subtitles.py`（编码探测顺序、外挂字幕匹配、字体）、`routers/media.py`、`routers/subtitles.py` | 夹具 → 响应头和字节摘要 | L |
| B8 | 鉴权、配置与网关行为 | `security.py`、`auth.py`、`config.py`、`routers/auth.py`、SPA 中间件、CORS | 请求矩阵 → 状态码和响应体 | M |
| B9 | 更新器与交付 | `updater.py`、`docker/entrypoint.sh`、`scripts/build-app-package.sh`、`test_docker_update_safety.py` | 生成的 compose 文件和 run 脚本 → 文本金标 | L |
| B10 | 备份与恢复 | `routers/backup.py` | 行为矩阵 | S |
| B11 | 前端清单 | `frontend/src/**`：页面和组件的依赖矩阵、单例、localStorage / sessionStorage 键、定时器、播放器资源、`theme.test.ts` 中硬编码的路径、每个文件的行数 | `specs/frontend-inventory.md` | M |

B 车道统一验收：金标脚本用 `python3.11 -I` 运行两次，输出的 sha256 一致；spec 中的每条规则都有 file:line 证据；可疑行为已经以“待批准”状态登记到 09。评审：由该模块未来的实现者和契约负责人共同评审（检查规格能否据以实现）。

### C 平台核心

| 卡 | 内容 | 依赖 | 产出 | 验收 | 评审 | 规模 |
|---|---|---|---|---|---|---|
| C1 | 建立 Cargo workspace：工具链固定（`rust-toolchain.toml`）、`deny.toml`、`xtask` 骨架（check-deps / check-sql / check-owners / check-globals / check-public / check-routes / bundle / sign） | A0 | `rust/` | `cargo xtask check-all` 在空 workspace 上通过 | rust-reviewer | M |
| C2 | contracts crate：DTO（从 `openapi.yaml` 生成或手写后与 schema 对照）、ModuleManifest、事件、错误信封、`py_json_dumps`；生成 `contracts/*.schema.json` 和 TS 类型 | A1、A3 | `crates/contracts`、`contracts/*.json`、`frontend/sdk/src/generated/` | 对全部 A6 响应做 serde 往返，结果逐字节一致 | 契约负责人 + rust-reviewer | L |
| C3 | sdk：`Module` trait、两种运行方式（进程内 / 独立进程 UDS）、内部令牌中间件、`X-MT-Auth` 校验、`/internal/*` 端点、tracing、配置订阅 | C1、C2 | `crates/sdk` | 示例模块在两种运行方式下的测试都通过 | rust-reviewer | M |
| C4 | host：进程监管（启动、退避、熔断）、能力注册、代次管理、runtime.db、配置服务（原子写入 config.json）、`/api/config`、`/api/version`、`/api/modules*`、`/api/capabilities`、日志聚合与轮转、SIGTERM 转发 | C3、D1 | `services/host` | 04 §1 状态机的单元测试；kill 测试；config 损坏时拒绝启动 | rust-reviewer + security-reviewer | XL（拆为 C4a 监管 / C4b 注册与代次 / C4c 配置与版本 / C4d 日志） |
| C5 | gateway：冻结白名单、Basic / Bearer / 媒体 token / 下载 token 鉴权、`X-MT-*` 头的清理和注入、UDS 反向代理（流式、Range、断连传递）、按路由超时、SPA 回退（401 和 404 改写）、CORS、静态资源、`/modules/*` | C3、C2 | `services/gateway` | B8 请求矩阵零差异；伪造 `X-MT-*` 头的用例被拒绝；DIFF-004 用例通过 | security-reviewer + rust-reviewer | L |
| C6 | 任务与事件：runtime.db 表结构、任务状态机、检查点、事件持久化、消费偏移、NDJSON 订阅、`/api/tasks*`、`/api/events` | C4 | `services/host/src/{tasks,events}` | 至少一次投递和幂等的测试；重启后任务能恢复 | rust-reviewer | L |
| C7 | mt-proc / mt-net / mt-fs / mt-auth / mt-ipc 共享库 | C1 | `crates/mt-*` | 安全用例：路径穿越、符号链接、SSRF 重定向、超大响应、进程组回收、token 兼容（用 Python 签发的 token 校验通过） | security-reviewer | L |
| C8 | 热替换：暂存目录、签名校验、启动新代次、就绪检查、原子切换、排空、回退（04 §2） | C4、C5 | host 与 gateway 的相应部分 | 04 §2 中每一种回退条件都有测试 | rust-reviewer | L |
| C9 | P1 演示脚本：负载下热替换 catalog、kill 测试、回退 | C8、E1、F4 | `rust/tools/demo-p1/`、门槛报告 | P1 门槛条件全部满足 | 验证者 | M |

### D 存储

| 卡 | 内容 | 依赖 | 产出 | 验收 | 评审 | 规模 |
|---|---|---|---|---|---|---|
| D1 | 迁移移植：`init_schema` 的幂等 ALTER 和 CREATE，错误容忍规则与 Python 相同 | C1 | `crates/mt-store/src/migrate.rs` | 对空库、各历史版本的库执行后，表结构导出与 Python 完全一致；可重复执行 | database / rust-reviewer | S |
| D2 | 只读库：`open_readonly`、authorizer、类型化查询函数（按 B6 规格逐个实现）、`py_json_dumps` | C1、B6 | `crates/mt-store` | 越权读取的用例被拒绝；查询结果与 B6 金标一致 | rust-reviewer | L |
| D3 | storaged：命令分发、批量事务、租约与 fencing、`admin.snapshot`、`admin.restore` | D1、C3、C2 | `services/storaged`、`crates/storage-api` | 过期 fence 被拒绝；并发写入串行化；在 WAL 中有未 checkpoint 数据时做快照，快照包含这些数据；恢复演练通过 | rust-reviewer + security-reviewer | L |

### E 业务模块（每个模块都要附 kill 测试和热替换测试）

| 卡 | 模块 | 依赖 | spec | 验收（在通用 DoD 之外） | 规模 |
|---|---|---|---|---|---|
| E1 | catalog（W1 先做读路径，W2 补全写路径） | C3、D2、D3、B6 | B6 | 29 条路由的 harness 零差异；`setup/save` 发布 `setup.completed` | XL（拆为 E1a 读 / E1b 写 / E1c 库设置与密码） |
| E2 | user-state | D3、B6 | B6 | 进度阈值、续播、最近观看的金标一致；发布 `playback.progress_saved` | M |
| E3 | mt-naming + mt-localmeta 共享库 | C1、B1、B2 | B1、B2 | 300 条以上文件名金标逐条一致；不使用 `fancy-regex` | L |
| E4 | scan | E3、D3、C6 | B2 | 扫描结果按 path 对齐，与金标零差异；清理五道保护全部通过；检查点恢复不重复落库；发布 `scan.completed` | L |
| E5 | watcher | C6、E4 | B2 | 轮询和原生监听两种模式；15 秒防抖；溢出时合并（DIFF-005） | M |
| E6 | plugin-runner + WIT 宿主 | C3、C7、C2 | 03 §8 | 资源限制和超时用例；网络白名单；缓存 TTL 截断；空结果不缓存；绕过缓存的语义 | L |
| E7 | plugin-tmdb | E6、B4 | B4 | 回放金标一致，覆盖电影、剧集、合集、季集、Logo 优先级、10 种 extras | XL |
| E8 | plugin-bangumi | E6、B5 | B5 | 回放金标一致 | M |
| E9 | plugin-javdatabase | E6、B5 | B5 | 回放金标一致；请求间隔 ≥ 3 秒；只在库设置为 javdatabase 时可用 | M |
| E10 | metadata | E6、D3、C6、B3 | B3 | 回退链、放行判定、字段合并、`pending_review`、手动刮削、`scraper=none` 时取消并清空；数据库导出与金标零差异；插件管理接口与旧插件“需要迁移”状态（DIFF-014） | XL（拆为 E10a 编排 / E10b 手动与应用 / E10c 插件管理 / E10d TMDB 透传） |
| E11 | artwork | D3、C7、B2、B3 | B2 / B3 | 缓存键逐字节一致；SSIM ≥ 0.98；封面下载不在写事务内（DIFF-008） | L |
| E12 | media-probe | C7、B7 | B7 | 探测结果与 Python 一致；异步执行且有并发限制（DIFF-010） | S |
| E13 | playback | C7、E12、B7 | B7 | Range 字节级测试（DIFF-001）；转码参数和响应头一致；断连后 ≤ 2 秒回收进程；10 路并发加随机 seek 的压测 | L |
| E14 | subtitles | C7、E12、B7 | B7 | 编码探测顺序、外挂字幕匹配、ASS 原样透传、其他格式转 VTT、字体列表与上传（F-13 由 B7 决定是否改动） | L |
| E15 | backup | D3、C6、B10 | B10 | 一致性快照（DIFF-002）、流式打包、恢复时暂停写入并校验（DIFF-007）、安全解包 | M |
| E16 | updater | C8、B9 | B9 | `test_docker_update_safety.py` 的全部用例改写为 Rust 表驱动测试并通过；三档判定（04 §5）；签名校验；日志脱敏 | XL（拆为 E16a 版本与基线 / E16b 应用包 / E16c Docker 回放） |

### F 前端

| 卡 | 内容 | 依赖 | 产出 | 验收 | 评审 | 规模 |
|---|---|---|---|---|---|---|
| F1 | npm workspaces 重组：`shell/`、`sdk/`、`features/*`、`extensions/*`；对外输出 `frontend/dist`，布局保持不变；`theme:test` 中的路径随之调整 | B11 | `frontend/` | `npm run build` 的产物与原来布局相同；`theme:test` 通过；Android 能正常构建 | react-reviewer | M |
| F2 | `@mediatree/sdk`：FeatureContext、按作用域隔离的 API 缓存和请求合并、生命周期工具、下载 URL（DIFF-003） | F1、C2 | `frontend/sdk` | Vitest 单元测试；缓存键包含服务器、token、媒体库 | typescript-reviewer | M |
| F3 | 应用壳：登录与会话、导航、主题、清单加载与回退、import map、错误边界、安全点热替换、播放锁定 | F2 | `frontend/shell` | 清单加载失败时回退；在 Python 后端上能工作；热替换卸载检查通过（04 §6.3） | react-reviewer | L |
| F4 | 功能包迁移：home → browse → folder → detail → favorites → login → setup | F3 | `frontend/features/*` | 每个功能包的 Playwright 用户流程测试通过；卸载检查通过 | react-reviewer | XL（每个功能包单独一张子卡） |
| F5 | 设置面板拆分：常规、媒体库、刮削与插件、备份（改用下载 token 下载）、更新、主题、模块管理 | F3、C5 | `frontend/features/settings` | 下载备份在 Bearer 会话下成功；各子面板独立加载 | react-reviewer | L |
| F6 | 播放器功能包 + `extension-ass` + `extension-vr`：生命周期、AC3 自动转码判定、播放页标题、主题模式 | F3 | `frontend/features/player`、`frontend/extensions/*` | 卸载后 Worker、WebGL、ArtPlayer、`<video>` 计数归零；字幕、全屏、VR 的 E2E 测试 | react-reviewer + typescript-reviewer | XL |
| F7 | 测试迁移：引入 Vitest、RTL、Playwright；把 `theme.test.ts` 中断言源码文本的用例逐步改为行为测试（保留主题相关的纯函数测试） | F1 | `frontend/**/__tests__`、`frontend/e2e/` | CI 中加入 `npm test` 和 E2E；不再依赖源文件路径的断言 ≥ 80% | typescript-reviewer | L |
| F8 | Android：打包内置功能包、服务器清单优先加载并回退、CORS 验证、字幕和全屏回归 | F3、C5 | `frontend/android/**`、`scripts/build-android.sh` | 在真机或模拟器上连接新旧两种服务器都能正常使用 | react-reviewer | M |

### G 交付与切换

| 卡 | 内容 | 依赖 | 产出 | 验收 | 规模 |
|---|---|---|---|---|---|
| G1 | Rust 多架构 Dockerfile：cargo-chef 缓存依赖；amd64 / arm64；保留构建参数和运行环境约定（05 §7）；去掉 Python | C*、E* | `Dockerfile.rust` | buildx 双架构构建成功；镜像体积有记录；健康检查通过 | M |
| G2 | host 担任 entrypoint：应用包选择规则（05 §7）；遇到旧 Python 应用包时回退到镜像内置版本 | C4 | `services/host/src/bundle.rs` | `releases/current` 指向旧 Python 包时仍能正常启动 | S |
| G3 | 应用包构建、签名与发布适配：`scripts/build-app-package.sh` 增加 Rust 分支；`base_api: 2`；按模块写入 sha256；ed25519 签名（私钥只保存在本地或 CI secret 中）；`release-tag.yml` 适配（**只改文件，不触发**） | G1、E16 | `scripts/*`、`.github/workflows/release-tag.yml` | 本地构建出的包能被 updater 校验通过并判定档位 | M |
| G4 | CI：在 `ci.yml` 中加入 Rust 的 fmt / clippy / test / deny / xtask、前端 test 与 E2E、contract-harness 冒烟测试 | C1、F7、A10 | `.github/workflows/ci.yml` | `rust-refactor` 分支的 CI 全绿 | S |
| G5 | 影子对比：用生产数据库的副本，加上脱敏的真实请求日志回放，对比 Python 与 Rust；不少于 2 周 | 全部 E、F | 门槛报告 | 没有未解释的差异 | M |
| G6 | 切换演练：完整镜像升级 Python 1.1.x → Rust 1.2.00 → 回退到 Python 镜像；核对 `movies`、`user_data`、`tags` 的哈希；检查 Docker 回放配置的一致性 | G1、G2、G3 | 门槛报告 | 05 §8 的每一条都通过 | M |
| G7 | 文档同步：改写 `CLAUDE.md`、`AGENTS.md`、`README*`、`CHANGELOG*`（切换版本）；移除 `backend/`（单独一个 PR）；本目录状态改为“已完成” | G6 | 文档 | 总协调与用户确认 | S |

## 4. 并行度与关键路径

- **W0 可以同时开工约 20 张卡**（A1–A10、B1–B11、C1–C3、D1、F1），彼此只依赖 A0。建议起步配置：契约负责人 1 名、验证者 1 名、规格探索者 4–6 名、实现者 3 名（C / D / F）。
- **关键路径**：A0 → A1 → A6 → A10（对比工具）；B6 → D2 → E1（目录模块）；B3 → E10（metadata，最复杂）；C4 → C8 → C9（热替换）；B9 → E16（更新器，风险最高）。
- E10、E16、F6 是最大的三张卡，务必拆成子卡，并且尽早开始规格提取。
- 预算沿用原规划：两名熟悉项目的工程师需要 6–9 个月；多 agent 并行主要缩短 W0 和 W2 的日历时间，**不承诺提速倍数**，P1 结束后由总协调修订。
