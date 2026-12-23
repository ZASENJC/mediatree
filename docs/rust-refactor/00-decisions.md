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

### ADR-014 总协调自动编排（2026-11-27 用户批准）
- **决定**：W2 起，总协调运行在能派发子会话的工具里（Claude 桌面版 Code 标签页），按 [10-orchestration.md](10-orchestration.md) 自己派发子会话、复核证据、派评审、本地合并。子会话一律 `context: "fresh"`、`effort: "xhigh"`、独立 worktree，模型一律为 Astra（用户所说的 “Astra · extra high”；app 内部 id `mythos-magpie-0385862194[1m]`），**不得沿用总协调的 Opus 模型**，切换方式见 10 §2 的“启动握手”。
- **约束**：
  - 用户以**批次**为单位批准（[11-w2-plan.md](11-w2-plan.md) 的 W2-0a、W2-0b …）；批次内的派发、评审、修改、复评、合并由总协调自行完成。
  - 06 的角色、红线、DoD、评审清单全部继续有效；10 只规定执行方式。
  - 换到不能派发子会话的工具时，退回 [RUNBOOK.md](RUNBOOK.md) 的手动转交流程，产出文件完全相同。
- **取代的条目**（其余 06 条目不变）：
  1. 06 §2 末尾“开 PR、总协调合并（squash）”与 06 §4“`rust-refactor` 只通过 PR 合并”：改为**不开 PR**，评审通过后由总协调在本机 squash 合并（10 §3.5）。PR 描述原本要写的内容（卡号、改动目录、DIFF / CCR、验收输出）写在卡级文件头部与 §2、§3；评审结论写在 `<卡>.review.md`。这与 W0 / W1 的实际做法一致（各卡均“未 push、未开 PR”，本地合并）。
  2. 06 §8 与 ADR-012 中“车道 `STATUS.md` 由总协调汇总”：W2 起全局状态只写 [lanes/BOARD.md](lanes/BOARD.md)；车道 `STATUS.md` 冻结为历史记录。ADR-012 的卡级文件规则不变。
  3. 06 §9 的提示词模板：改用 10 §4 的简报模板（06 §9 保留作 RUNBOOK 手动流程的参考）。
- **原因**：W0 / W1 由用户手工转交了数十轮消息；进入 W2 后并行卡数翻倍，手工转交成为瓶颈，也容易丢证据。

### ADR-015 共享文件由总协调代改（2026-11-27 用户批准，授权 A-4）
- **决定**：并行卡**不修改**共享文件（`rust/Cargo.toml` 的 workspace 段与 `[workspace.dependencies]`、`contracts/*`、`rust/crates/contracts`、`rust/crates/storage-api`、`rust/plugins/wit`、`frontend/sdk/*`、`frontend/package.json` 根、`.github/*`）。例外：该文件的所有者车道的卡（例如 D 车道的卡改 `storage-api` 中本车道命令的 `implemented` 标记与载荷类型）可以改，但契约形态的变化仍须先有 CCR。需要改动时写进卡级文件 §0.5，由总协调在派发前（“接纳”提交）或合并时代为修改，并派评审会话审查。
- **新 crate 接纳**：派发新模块卡之前，总协调先提交 `chore(<车道>/<卡>): admit <crate> into the workspace`（成员条目 + 最小 `Cargo.toml` + 入口桩 + `module.json` 桩），实现者从这个提交之后开工。这把 W1 已经在用的做法（`7f6b387`、`2840a0e`、`720ed53`）成文。
- **`Cargo.lock`**：构建时产生的变动可以随卡提交；合并时以 `rust-refactor` 的版本为准，再由一次 `cargo build` 增量补齐；**禁止** `cargo update`。本条**取代** 06 §3 红线 1 中“`rust/Cargo.lock` 只能由所有者修改”的部分：锁文件的最终内容仍由总协调（代表所有者）在合并时决定。
- **契约所有权不变**：契约内容的变更仍须先有已批准的 CCR（06 §3 红线 8），代改只解决“谁来动这个文件”，不绕过审批。

### ADR-016 本地闸门是合并的唯一依据（2026-11-27 用户批准）
- **决定**：`rust-refactor` 不推送，GitHub CI 不会运行（`ci.yml` 只在 PR 与 push 到 `main` 时触发，且不含 Rust）。因此每次合并前，实现者、评审者、总协调（合并后）都必须在本机跑完下列闸门，并贴出原文：
  ```bash
  cd rust && export PATH="$HOME/.cargo/bin:$PATH"
  cargo fmt --all --check
  cargo clippy --workspace --all-targets -- -D warnings
  cargo test --workspace --no-fail-fast
  cargo deny check                    # 离线时：cargo deny check bans licenses sources，并注明
  cargo xtask check-all
  # 本卡触及的独立 workspace（plugins/bangumi、plugins/examples/hello-scraper、tools/*）各自 fmt / clippy / test
  cd ../frontend && npm run typecheck && npm test && npm run theme:test && npm run build   # 本卡触及前端时
  git diff --quiet rust-refactor...HEAD -- backend/          # 红线 7
  ```
  C12 合并后，Rust 部分统一为 `cargo xtask ci`。
- **覆盖率**（06 §5 的 `cargo llvm-cov` 一项）：用户已批准 D-7，`cargo-llvm-cov 0.9.2` 已装在 `~/.cargo/bin`（附带 `llvm-tools-preview`）。照常执行：纯函数库行覆盖率 ≥ 90%、模块 ≥ 80%，达不到即不通过。
- **前端 E2E**：Playwright 的 Chromium 已装在 `/Volumes/STU/Code/mediatree-targets/ms-playwright`（约 589 MB，放在大盘上以免占系统盘），使用时必须设 `PLAYWRIGHT_BROWSERS_PATH=/Volumes/STU/Code/mediatree-targets/ms-playwright`，并使用与之匹配的 `@playwright/test@1.65.1`（由总协调在第一张需要它的前端卡派发前加入 `frontend/package.json` 的 devDependencies，ADR-015）。
- **已知红项豁免（到期即失效）**：`cargo deny` 的 advisories 失败豁免到 C10 合并为止；host `a_killed_child_is_restarted_in_a_new_generation` 单独失败豁免到 C13 合并为止（其余任何失败都不豁免）。豁免期间每次都要贴出失败原文并注明“豁免项”。进入 W2-1 时豁免表必须为空。
- **G4a** 只把同样的命令写进 CI 文件，作为将来推送时的准备；推送与否由用户决定。

### ADR-017 23 条待批准差异与 OPEN-3 / OPEN-4 的定稿（2026-11-27，用户）
- **依据**：[lanes/_orchestrator/DECISIONS-W2-0a.md](lanes/_orchestrator/DECISIONS-W2-0a.md)（产品语言版的说明与推荐），用户选择“全部按推荐”，并把 OPEN-3 改为“立即返回”。
- **照 Python 原样实现（批准，13 条）**：DIFF-017、022、023、024、026、027、028、029、039、040、043、044、058。Rust 行为即登记表中写的“复现 Python”。
- **在 Rust 中修复（批准，8 条）**：
  - DIFF-018：“取消已看”真正生效。移除 `watched` 标签或 `POST /api/folder/watched {watched:false}` 时，同时把 `user_data.played` 置 0；若 `position/duration ≥ 0.9`，把续播位置清零，使已看判定（`played OR watched_tag OR 进度≥90%`）不再成立。catalog 写 `user_data` 属于跨列组写入，由 E1c 参照 CCR-003 提交 CCR 后实现。数据形态不变，回退到 Python 仍可读。
  - DIFF-025：`category_id` 指向不存在的分类或空分类时，返回空列表（不再返回全部）。
  - DIFF-033：番号前一字符是空白而放弃时，继续尝试紧凑模式。
  - DIFF-035：数字片名不再被删数字。具体规则由 E3 设计（登记表原建议“只删 1888–2099”解决不了 1917 / 2001 / 2049，**不能直接采用**）；验收必须包含这三例，且其余命名金标除已登记项外不变。
  - DIFF-042：`has_local_data` 的封面判断改为文件存在性检查，去掉“≤64 字符即视为存在”的启发式。
  - DIFF-059：刮削缓存 TTL 统一按 UTC 比较。
  - DIFF-060：auto 的 ID 路径与标题路径产出同一套字段，补齐 6 个会被清空的列。
  - DIFF-071：Javdatabase 卡片正则同时接受绝对 URL。E9 若需要重新联网录制真实页面，先问用户（同 A7）。
- **暂缓，保持 Python 行为（批准为“保持现状”，2 条）**：DIFF-041（续集互认）在 E3 合并后，用用户真实媒体库对比“修 / 不修”的匹配结果再议；DIFF-070（Javdatabase 评分恒空）在 E9 合并后作为单独改进评估。
- **OPEN-3 → DIFF-090（新增，批准）**：`GET /api/scan` 改为受理后立即返回（仍为 GET、仍为 200；参数校验失败照旧同步返回错误），响应给出每个媒体库的任务 id；扫描与刮削结果通过 `/api/scan/status` 与 `/api/tasks/{id}` 查询。影响核对（2026-11-27）：前端唯一调用点 `frontend/features/settings/Settings.tsx:451` 本来就不等待返回值（`api.scan(...).catch(() => {})` 后轮询 `/api/scan/status`），所以 Web 与 APK 都不受影响；已发布的旧前端与已安装的 APK 来自 `main`，`main:frontend/src/pages/settings/Settings.tsx:451` 是同样的写法，同样不受影响。这推翻了提问时选项说明里“旧前端、已装的 APK 需要额外适配”的前提（那句说明写错了，已如实告知用户）。只有依赖“请求返回即扫描完成”的外部脚本需要改为轮询状态。确切的响应字段由 E4 通过 CCR 定义。
  - **回退约束**：回退到 Python 镜像后 `/api/scan` 会恢复阻塞并返回旧的响应形状。因此新前端**不得依赖** DIFF-090 的新响应字段；需要用到任务 id 时，字段缺失（Python 后端）就退回到轮询 `/api/scan/status`。F 车道评审按此检查。
- **OPEN-4**：采用默认值（SSIM ≥ 0.98，缓存键完全一致）。
- **落地方式**：09 的状态列、`contracts/diff-rules.yaml`（`registry_status`；照原样的用 `do-not-waive`，修复的用 `waive` + 范围 + 比较方式）、`contracts/routes.yaml` 中受影响路由的 `diffs` 字段、DIFF-090 的新条目，**由 A9c 一次性同步**，以保证 `validate_diff_rules.py` 始终通过。A9c 合并之前，09 中这些条目仍显示“待批准”，但**以本 ADR 为准**；依赖它们的 E 卡在 A9c 合并后才派发。

### ADR-018 W2-0b 批准与两项新增行为决定（2026-11-27，用户）
- **批准**：W2-0b 批次按 [11-w2-plan.md](11-w2-plan.md) §2.3–§2.4（`a6e1f9f` 修正后的版本）执行，含 FX-1a…1d、FX-2…FX-5b、C14、新卡 C15。派发从 C10 合并后开始。
- **D-9 → DIFF-091（新增，批准）**：出网目标地址检查**只对第三方上传的插件**生效：其白名单域名解析到回环、局域网、链路本地等地址时拒绝连接，每跳重定向都重新检查并绑定已审核的地址（防 DNS 重绑定）。内置的 TMDB / Bangumi / Javdatabase 保持 Python 行为，不检查解析地址，因此用 hosts 文件或局域网代理访问的配置照常可用。归 C7b（`mt-net` 提供按来源区分的策略）与 E6b（plugin-runner 按插件来源选择策略）。
- **D-10 → DIFF-092（新增，批准）**：恢复的备份里有孤立记录（例如 `tags` 指向不存在的影片、`user_data` 指向不存在的条目）时，照常恢复，数据原样保留、不删除；恢复结果额外报告孤立记录的数量。仍执行 DIFF-007 已批准的完整性与表结构校验。新增字段由 FX-5a 通过 CCR 定义；回退到 Python 时旧前端忽略该字段，不受影响。
- **落地**：DIFF-091、DIFF-092 与 ADR-017 的条目一起，由 A9c 写入 09、`contracts/diff-rules.yaml` 与 `contracts/routes.yaml`。

### ADR-019 单片、季海报和元数据清理（2026-11-28，用户批准）

[产品决策单](lanes/_orchestrator/DECISIONS-B3.md) 定稿 DIFF-072…087，16 个编号共 15 项决定。用户选择“只改选中影片”“各季独立”“两项都清理”“按说明批准”。072 是单片作用域的主决议，087 只引用它。075 保留未提供字段，076 在显式清理和切 `none` 时清六个附加字段，077 仅在明确换源时清旧来源专用 ID。其余编号的作用域、成功与失败行为以决策单逐行对应为准。

B3b/B3c 的金标继续记录冻结 Python 的行为。由 A 车道接续卡 A9d 同步登记表、比较规则与路由反查，单独提交并复评；不能精确验证的差异保持严格，不得据批准状态宽放整个路由或数据表。A9c 仍在独立的合并闸门前等待，其批准记录、阻断和分支保持可复核。跨模块事件的持久顺序、类型与恢复由相应 CCR 落实。

### ADR-020 路线图调整获批，进入一次性交付阶段（2026-12-22，用户批准）

用户原话：“全部都按照你的建议去做。然后直接推进继续重构……直接给我完成到底交付给我一个完全重构完成的版本。我要的是拥有现在所有的功能并你优化好缺点并可以添加点你觉得值得增加的功能的超级完全体。”

- **批准 [ROADMAP](../ROADMAP.md) §3 全部六项**：R-1 Python 安全版 `1.1.02`（推翻 ADR-002 的“随迁移修”，按 ADR-003 例外处理并登记 python-drift）；R-2 首个 Rust 版本不带热替换；R-3 业务卡与平台卡并行；R-4 GitHub 上的 `rust-refactor` 为唯一集成分支并跑 CI（推翻 ADR-016 的“不推送”，其余闸门要求不变）；R-5 归档 `next`；R-6 Windows 版改为远程客户端。
- **批次批准改为整体授权**：不再逐批等用户批准（取代 ADR-014 的按批次批准）。总协调派发子代理、评审、合并、推送 `rust-refactor`。
- **仍须另行确认**：替换用户正在运行的实例、操作正式媒体库数据、把正式版镜像或 `latest` 换成 Rust 版。
- **里程碑**以 ROADMAP §5 为准，11 的批次表只作卡片内容参考。

### ADR-021 平台内部接口与简化（2026-12-22，总协调，按 ADR-020 授权）

- 平台内部接口统一到 [CCR-009](ccr/CCR-009-platform-internal-api.md)，各车道据此并行。
- **内部身份**（原 C14）用根密钥派生的每进程令牌实现，不引入额外的凭据服务。原生模块同属一个可信发布来源和同一系统用户，这一层防误用，不防被攻破的模块。
- **首次建号**（原 CCR-006 / 008）不再要求“可信首装记录”。改为看得见的事实判定：没有管理员、没有历史标记、数据库也是空的，才开放建号；曾有管理员而配置丢失的实例锁定，并提供 `mt-host reset-admin` 恢复。原办法要求安装流程额外留记录，会让正常新装用户多一步，也无法区分空挂载。
- **热替换**：已有引擎代码保留，不接入首个版本的运行路径，也不为它修复只影响热替换的评审问题。模块仍可单独启用、停用、重启，崩溃自动拉起。
- **评审**：鉴权、存储写入与恢复、插件沙箱、更新器、路径处理做独立评审；其余由金标、对比工具和 CI 把关。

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
| 15 | 产品负责人手工转交消息 | 总协调自动派发子会话，用户按批次批准（ADR-014） | W2 并行度翻倍后手工转交成为瓶颈 |
| 16 | 先铺开业务模块 | W2 先做整固（依赖安全、sdk 骨架、闸门补检、样板修正），再铺开（[11-w2-plan.md](11-w2-plan.md) §0） | 样板里的问题会被十几个新模块复制 |

## 待决事项（由总协调在标注阶段前定稿）

| 编号 | 问题 | 默认处理 | 截止 |
|---|---|---|---|
| OPEN-1 | 切换版本号 | `1.2.00` | G3 前 |
| OPEN-2 | 媒体库密码服务端不生效（F-09）：是修复为真正的服务端访问控制，还是保持现状 | **已定稿（2026-10-21，用户）：保持现状**（DIFF-011），只在前端提示。理由：真正做服务端访问控制属新增功能，不在重构范围，且会给每个读接口加鉴权开销 | 已定稿 |
| OPEN-3 | `/api/scan` 目前阻塞到扫描和刮削结束才返回（F-10）：是否改为立即返回任务 ID | **已定稿（2026-11-27，用户）：改为立即返回**（新 DIFF-090，由 A9c 登记），见 ADR-017 | 已定稿 |
| OPEN-4 | 封面图片重新编码与 Pillow 的输出不会逐字节一致：可接受的视觉误差阈值 | **已定稿（2026-11-27，用户）：SSIM ≥ 0.98，缓存键必须完全一致** | 已定稿 |
| OPEN-5 | 是否保留 Basic 认证 | **已定稿（2026-10-21，用户）：保留**（IINA / VLC / mpv 等外部播放器与用户脚本依赖它） | 已定稿 |
| OPEN-6 | JSON 响应是否开启 gzip（DIFF-013） | **已定稿（2026-10-21，用户）：开启**，但 `/api/stream`、`/api/media` 等字节流除外 | 已定稿 |
