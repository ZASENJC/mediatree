# 11 · W2 执行计划（编排版）

> 状态：**执行中**（2026-11-27 用户批准 W2-0a 与 W2-0b；§4 的决策已全部答复，见 ADR-017、ADR-018）
> 开工审计基线：2026-11-27，`rust-refactor@00f6847`。
> 本文是 W2 的执行依据。[07-workstreams.md](07-workstreams.md) 仍是卡的**定义**（内容、依赖、验收）；本文补充：W2 开工前必须先做的整固卡、批次划分、每张卡的可写路径、派发参数、门槛插入点。两者冲突时，以本文为准，并由总协调同步回 07。
> 派发与评审流程见 [10-orchestration.md](10-orchestration.md)；优化条目见 [12-optimization.md](12-optimization.md)；全局状态见 [lanes/BOARD.md](lanes/BOARD.md)。

---

## 0. 为什么不能直接开 W2

本节记录 `00f6847` 上的开工审计。此后 C10、B3b、B3c、A9d 已合入，产品选择见 ADR-017 至 ADR-019。当前交付与阻断见[阶段交接](HANDOFF-2026-11-28.md)和[全局看板](lanes/BOARD.md)。

2026-11-27 对仓库做了一次只读审计和一次全量本地检查（命令与输出摘要见 §6）。结论：**P1 的架构验证是可信的，但有六件事如果不先处理，W2 会把问题复制十几份**。

| # | 发现 | 证据 | 不先处理的后果 |
|---|---|---|---|
| 1 | `cargo deny check` 的 advisories 失败：19 条 vulnerability、1 条 unsound、1 条 yanked，涉及 `wasmtime 50`（多条与组件模型、GC、WASI 沙箱相关）、`libsqlite3-sys 0.36`（SQLite CVE）、`tokio 1.54`（`Interval` 竞态） | 本地 `cargo deny check` → `advisories FAILED, bans ok, licenses ok, sources ok` | DoD 要求的 `cargo deny check` 对**每一张**卡都无法通过；Wasm 插件沙箱是第三方插件的安全边界 |
| 2 | `host` 的 `a_killed_child_is_restarted_in_a_new_generation` 时好时坏 | 单独连跑 3 次：2 过 1 挂（`services/host/tests/supervision.rs:211`，代次停在 `crashloop`） | 每个模块的 kill 测试都依赖这条监管路径；门槛结论不可复现 |
| 3 | 进程启动代码没有收敛到 sdk：`shutdown_signal` 4 份、`MT_*` 环境变量解析 3 份、UDS 绑定 5 处、`/internal/*` 3 套；catalog 和 gateway 没有初始化日志 subscriber，`MT_LOG_FORMAT` 被读取但不生效 | `host/src/main.rs:216`、`gateway/src/main.rs:348`、`storaged/src/main.rs:180`、`plugin-runner/src/module.rs:496` | 11 个新模块各复制一套；日志丢失会让 P3/P4 的排障无从下手 |
| 4 | catalog 是 W2 的样板，但写路径在 async handler 里用**阻塞**的 `std::os::unix::net::UnixStream`；`handler_for` 164 行、以 `unreachable!` 兜底；测试替身以 `pub` 编进生产代码 | `modules/catalog/src/write.rs:433`、`module.rs:338`、`module.rs:499`、`write.rs:762-846` | 照抄后，每个写模块都会在负载下阻塞 tokio worker |
| 5 | `plugin-runner` 直接用 `reqwest::blocking`，不经 `mt-net`，不认 `MT_NET_OFFLINE`；`mt-net` 的 `new_online()` 是公开 API | `services/plugin-runner/src/net.rs:57`、`crates/mt-net/src/lib.rs:461` | 红线 5、13 失效；E7/E9 两个插件的离线回放测试没有保障 |
| 6 | 红线 5、7、13 没有任何自动检查；CI 只跑 Python 测试、前端构建与 Docker 构建，不含任何 Rust 检查；独立 workspace（`plugins/bangumi`、`plugins/examples/hello-scraper`、`tools/*`）不在任何检查范围内；`workspace.dependencies` 没有任何 crate 使用，`rusqlite` 有 0.38 / 0.32 两个版本 | `xtask/src/checks.rs`、`.github/workflows/ci.yml:28-49`、`tools/contract-harness/Cargo.toml:19` | 06 §3 的 [CI] 标记名不副实；违规只能靠评审肉眼发现 |

另有四项流程缺口：

- **storaged 还没有 metadata 与 artwork 的写命令**。`crates/storage-api/src/command.rs:240-248` 中 `metadata.*` 5 条、`artwork.*` 3 条都是 `implemented: false`（storaged 回 `501 not_implemented`），而 07 没有为它们安排 D 车道卡（catalog 当时有 D3b）。新增 D3c、D3d，作为 E10a、E11 的前置。

- **已合并的卡大多没有评审记录**。卡级文件里 C4、C4b、C5、C7、C8 写“待评审 / 待复评”，B5、B6、B7、B9、B3a 写“待评审”；仓库里找不到任何评审结论文件。06 §5 的 DoD 要求独立评审，这些卡事实上没有满足 DoD。
- **C6（任务与事件）没有做**，而它是 E4、E5、E10、E15 的前置；**B3b / B3c 没有做**，它们是 E10、E11 的前置。
- **23 条 DIFF 仍为“待批准”**，会卡住 E1c、E2、E3、E7、E9、E10 的开工（明细见 §4）。

---

## 1. 批次总览

```
W2-0a  地基 ①   C10 依赖安全升级（独占写 Cargo.toml / Cargo.lock）
                 ∥ B3b、B3c 规格   ∥ RV-1…RV-4 补评审（只读）   ∥ A9c 把 ADR-017 的决定落到 09 与契约（名额空出后）
W2-0b  地基 ②   C11 sdk 运行骨架 · C12 本地闸门与 xtask 补检 · C13 修复时好时坏的监管测试 · C6a 任务与事件（host 侧）
                 → C7b mt-net 收口（名额空出后）   ∥ RV-5…RV-7 补评审
                 + FX-1a/b/c 网关 · FX-2 mt-fs · FX-3 mt-proc · FX-4 mt-ipc · FX-5a/b storaged · C14 内部身份（§2.3，顺序见 §2.4）
W2-0c  样板     E1d catalog 样板整固 → FX-6 · E6b plugin-runner 改走 mt-net · C6b sdk 任务/事件客户端 · C11b 服务改用骨架
        ── 进入 W2-1 的条件：本地闸门（ADR-016）在 rust-refactor 上全绿，且无豁免项 ──
W2-1   铺开 ①   E1c · E2 · E3 · E12 · E7a/b/c · E9 · D3c → D3d   ∥ F4b…F4g
        ── P2 门槛（catalog + user-state）──
W2-2   铺开 ②   E4 · E5 · E10a/b/c/d · E11 · E13 · E14   ∥ F5a · F6a/b/c
        ── P3 门槛（scan/watcher/metadata/插件/artwork）· P4 门槛（playback/probe/subtitles）──
W2-3   收尾     E15 · E16a/b/c · F5b · F7 · F8 · G4a（Rust 本地闸门写进 CI 文件，仍不推送）
        ── 备份、升级与回退的应用侧证据 ──
W3     G1…G7：双架构镜像等交付条件齐备后验 P5；影子对比与往返演练完成后验 P6（见 07）
```

每个批次由用户批准一次（10 §8.1）。批准后总协调在批次内自行派发、评审、合并。

### 1.1 并发安排原则

1. **共享文件只有一个写者**：C10 会改所有 crate 的 `Cargo.toml` 和 `Cargo.lock`，因此 W2-0a 里它是唯一的 Rust 写卡。
2. **同时编译 Rust 的会话 ≤ 4**（10 §2.2 R-1）。补评审会话也要编译，计入名额。
3. **可写路径两两不相交**才能并行（§3 每张卡都列出）。路径有交集的卡排在前后两批。
4. **样板先修，再复制**：E1d / E6b / C11 合并之前，不派任何新的业务模块卡。

---

## 2. 新增卡（07 中没有的）

### 2.1 整固卡

| 卡 | 内容 | 依赖 | 可写路径 | 验收 | 评审 | 规模 |
|---|---|---|---|---|---|---|
| **C10** | 依赖安全升级与统一：① 把 `wasmtime`、`wasmtime-wasi`、`rusqlite`/`libsqlite3-sys`、`tokio` 及其余被 advisory 命中的 crate 升到已修复版本；② 落地 `[workspace.dependencies]`（tokio、axum、tower、tower-http、hyper、hyper-util、http-body-util、serde、serde_json、rusqlite、reqwest、tracing、tracing-subscriber、wasmtime、thiserror 等）与 `[workspace.lints]`，所有成员改为 `workspace = true`；③ **显式决定** `serde_json/preserve_order`（见 12 O-03 的特性合并说明）；④ `tools/contract-harness` 的 `rusqlite` 升到与主 workspace 相同版本；⑤ `rust-version` 写进 `[workspace.package]`，修正 `rust-toolchain.toml:7` 的注释；⑥ `[profile.dev]` 调整调试信息以缩小 `target/`（12 O-26），实测前后体积 | P1 | `rust/Cargo.toml`、`rust/Cargo.lock`、各成员与独立 workspace 的 `Cargo.toml`、`rust/rust-toolchain.toml`、`rust/deny.toml`（只允许加**有理由、有期限**的 ignore）；以及**为适配升级而必须改动的 `.rs`**（只限 API 迁移，不得改变行为；每处在卡级文件 §1 列出文件与原因）。单个 crate 的适配改动超过 300 行，或 `wasmtime` 跨大版本迁移需要重写宿主绑定时，停下来以 `[需决策]` 申请拆卡（例如拆出 C10b 专做 wasmtime） | `cargo deny check` 四项全过（advisories 若需联网，记录数据库日期）；本地闸门全绿；**全部金标测试与 contract-harness 冒烟结果与升级前逐字节一致**；`demo-p1 --scenario all --quick` 37/37；`du -sh target` 前后对比 | rust-reviewer + security-reviewer | M |
| **C11** | sdk 运行骨架：`sdk::run_module()` 一次完成环境变量解析（`ModuleContext::from_env`）、UDS 绑定（调用 FX-4 修好的 `mt-ipc::bind`，0600，不自行删除路径）、`/internal/*` 端点、`SIGTERM`/`SIGINT` 处理（**不得 `expect`**）、按 `MT_LOG_FORMAT` 初始化 tracing（JSON / 文本）、按清单 `resources` 或默认值设置 tokio worker 数（12 O-25）；提供 `sdk::sync::lock()` 统一处理锁中毒；提供 `sdk::testkit`：在测试里以独立进程拉起模块、`kill -9`、等待 503、热替换到新代次并断言零失败（供每个模块的 kill / 热替换测试复用） | C10、FX-4 | `rust/crates/sdk/**` | sdk 两种运行方式的既有测试全过；`examples/` 中示例模块改用 `run_module` 后行为不变；testkit 用示例模块完成一次 kill 测试和一次热替换测试；`MT_LOG_FORMAT=json` 时 stderr 每行是合法 JSON | rust-reviewer | M |
| **C11b** | gateway、storaged 的 `main.rs` 改用 C11 的骨架函数（host 是 PID 1，只复用 `shutdown_signal` 和 socket 绑定） | C11、C6a、C13、FX-1d、FX-5b、C14、C15、FX-6、FX-7b | `rust/services/gateway/src/main.rs`、`rust/services/storaged/src/main.rs`、`rust/services/host/src/main.rs` | 删除重复的 `shutdown_signal`；各服务既有测试与 `demo-p1` 37/37 | rust-reviewer | S |
| **C12** | 本地闸门与 xtask 补检：① `cargo xtask ci` 串起 ADR-016 的全部 Rust 命令（含独立 workspace），带 `--no-fail-fast`，输出一张汇总表；② 新增 `check-io`（红线 5：`modules/*`、`plugins/*`、`services/plugin-runner` 中出现 `reqwest::`、`std::process::Command`、`tokio::process::Command` 即失败；`tests/`、`build.rs` 与 `// allow-io: <理由>` 例外）；③ `check-frozen`（红线 7：`git diff --name-only rust-refactor...HEAD -- backend/` 非空即失败）；④ `.cargo/config.toml` 加 `[env] MT_NET_OFFLINE = "1"`，`check-offline` 确认它存在（红线 13）；⑤ forbid 检查接受插件 crate 的 `#![deny(unsafe_code)]` 并对 `bindings.rs` 例外；⑥ deps / sql / globals / forbid 扫描范围加入独立 workspace 与 `services/plugin-runner`；⑦ `check-size`：新文件 > 800 行、新函数 > 50 行判失败，已有超标文件写入基线清单，**只许变小不许变大**（棘轮） | C10 | `rust/xtask/**`、`rust/.cargo/config.toml` | 每项新检查都附一个“故意违规”的负向用例并被检出；在当前 `rust-refactor` 上 `cargo xtask ci` 的结果与手动逐条执行一致 | rust-reviewer | M |
| **C13** | 修复 `a_killed_child_is_restarted_in_a_new_generation` 的时好时坏：先定位是测试竞态还是监管器把单次 kill 误判为 crashloop（后者是产品缺陷，影响 P1 的 kill 结论） | P1 | `rust/services/host/src/supervisor.rs`、`rust/services/host/src/lifecycle.rs`、`rust/services/host/tests/supervision.rs` | 该测试连跑 50 次 0 失败（`for i in $(seq 50)`，贴计数）；根因写进卡级文件；若是产品缺陷，补一条能稳定复现的单元测试 | rust-reviewer | S |
| **C9c** | demo-p1 场景 2（热替换期间 p99）测法稳健性。C10 的十轮对照记录了开始、结束时的系统负载，三次 2.3 失败均出现在结束负载较高的轮次（[C10 §2.8](lanes/C/C10.md)）。测量期间按固定间隔记录负载，保留全部原始轮次和断言结果。预先定义开始条件、配对次序和最大重测次数，另外报告受干扰轮次；系统总负载含被测进程自身的开销，不能仅凭该指标排除失败。报告每对的 p99 和差值、各组分布及样本数。沿用 2.3 原阈值（增幅 ≤ 50%） | C10 | `rust/tools/demo-p1/**`、本卡卡级文件 | 用固定输入验证负载标记、重测上限及配对计算；对同一组固定时延样本自比应得零差。报告保留各轮记录，再用 release 构建运行全场景，逐项核对原 37 条断言 | rust-reviewer | S |
| **C6a** | 任务与事件（host 侧，原 C6 拆分）：runtime.db 的任务 / 检查点 / 事件 / 消费偏移表；任务状态机；`/api/tasks*`、`/api/events`（NDJSON）；`/internal/` 下给模块用的任务与事件 API（03 §3.4、§5、§6） | C4、C10 | `rust/services/host/src/{tasks,events}/**`、`rust/services/host/src/runtime_db.rs`、`rust/services/host/src/http.rs`（仅新增路由）、`rust/services/host/src/lib.rs`（仅新增模块声明）、`rust/services/host/src/main.rs`（仅接线）、`rust/services/host/tests/tasks_*.rs`、`events_*.rs` | 07 C6 原验收：至少一次投递与幂等测试；重启后任务恢复；另加：事件积压 10 万条时内存有界 | rust-reviewer + database-reviewer | L |
| **C6b** | sdk 侧任务 / 事件客户端：`sdk::tasks`（创建、检查点、完成、取消）、`sdk::events`（发布、订阅、提交偏移）；testkit 中加“模块重启后从偏移继续消费”的工具 | C6a、C11 | `rust/crates/sdk/src/{tasks,events}/**`、`rust/crates/sdk/src/lib.rs`（仅新增模块声明与导出）、`rust/crates/sdk/tests/` | 以示例模块完成“发布 → 订阅 → kill → 重启 → 不丢不重（按幂等键）” | rust-reviewer | M |
| **C7b** | `mt-net` 收口：`new_online()` 移到 `online` feature 之后，默认构建不可见；提供 plugin-runner 需要的同步适配（若 wasmtime 宿主调用必须同步，用“持有 tokio Handle + `block_on`”而不是另起 reqwest 客户端）；回放模式（`MT_NET_OFFLINE=1` 时从 `fixtures/upstream/` 读取） | C10 | `rust/crates/mt-net/**` | 离线模式下任何真实连接都失败（负向测试）；回放命中与 A7 录制一致 | security-reviewer | S |
| **E1d** | catalog 样板整固：`handler_for` 改为表驱动或穷举 `match`，删掉 `unreachable!`（缺 handler 在编译期或单元测试中暴露）；写路径改用 sdk 的异步客户端，删除阻塞 `UnixStream`；`write.rs` 改名 `storaged_client.rs`，与 `writes.rs` 职责分清；`RecordingTransport` 移到 `#[cfg(test)]` 或 `test-util` feature；收窄 `pub`；`main.rs` 改用 `run_module`；补模块级 kill 测试与热替换测试（用 testkit） | C11、C12 | `rust/modules/catalog/**` | 29 条路由的金标与 harness 结果与整固前逐字节一致；`demo-p1` 37/37；新文件 ≤ 800 行；函数 ≤ 50 行（`check-size` 通过） | rust-reviewer | M |
| **E6b** | plugin-runner 改走 `mt-net`：删除 `reqwest` 依赖；离线回放生效；12 处 `lock().expect` 改用 `sdk::sync::lock()`；`main.rs` 改用骨架函数 | C7b、C11、C12 | `rust/services/plugin-runner/**` | `MT_NET_OFFLINE=1` 下 bangumi 插件的回放测试全过；`check-io` 对 plugin-runner 通过；E6 原验收 1–7 重跑通过 | rust-reviewer + security-reviewer | M |
| **A9c** | 把 ADR-017 的决定落到契约：09 中 23 条的状态与 Rust 行为描述（DIFF-018/025/033/035/042 按 ADR-017 改写）；新增 DIFF-090（`/api/scan` 立即返回）、DIFF-091（第三方插件出网地址检查）、DIFF-092（恢复时报告孤立记录数）；`contracts/diff-rules.yaml` 同步（照原样的 `do-not-waive`，修复的 `waive` + 范围 + 比较方式，暂缓两条按“保持现状”）；`contracts/routes.yaml` 中受影响路由的 `diffs` 字段 | — | `docs/rust-refactor/09-diff-registry.md`（只改 ADR-017 列出的条目，追加 DIFF-090…092）、`contracts/diff-rules.yaml`、`contracts/routes.yaml`（只改 `diffs` 字段）、本卡卡级文件 | `python3.11 -I tools/golden/validate_diff_rules.py`、`--self-test`、`--coverage` 全部 0 error；`python3.11 tools/golden/validate_routes.py` 输出 OK；contract-harness 对 Python 自比对仍为 PASS | 独立评审（契约负责人视角） | S |
| **D3c** | storaged 的 `metadata.*` 写命令（`apply_scraped`、`match_episodes`、`mark_pending_review`、`clear_scraped`、`apply_movie`）：按 B3a / B3b 的字段合并规则实现，`Scoped` 租约与 fencing 沿用 D3；把这 5 条的 `implemented` 改为 `true` | B3b、C10 | `rust/services/storaged/**`、`rust/crates/storage-api/src/command.rs`（仅本车道命令的 `implemented` 与载荷类型；形态变化先 CCR） | 每条命令对照 B3 金标的数据库导出零差异；过期 fence 被拒；事务内无网络与外部进程（DIFF-008） | rust-reviewer + database-reviewer | M |
| **D3d** | storaged 的 `artwork.*` 写命令（`set_cover_local`、`set_folder_cover`、`set_folder_backdrop`） | D3c（同一目录，串行）、B3c | 同 D3c | 对照 B2 / B3 金标；缓存键字段逐字节一致（05 §4） | rust-reviewer + database-reviewer | S |
| **R1** | 规划文档同步（总协调执行，独立评审）：`rust/Cargo.toml` 与 `rust/modules/*/README.md`、`rust/plugins/*/README.md` 中 12 处错位的卡号；`README.md` 状态行；`03-contracts.md` §2 回写 CCR-005；~~`00-decisions.md` OPEN-3/4 的截止卡号~~（已过时：两项已由 ADR-017 定稿）；`P1-disposition.md` 的 30/30→37/37 与“E1b 属于 W2”；`P1.md` §0/§6/§8.1 加“已被附录 D 取代”横幅；`C9.md`、`C9b.md` 头部；`E1b.md` §5 阻塞已由 D3b 解除；`blockers.md` #3 改为已解决并登记 P1 遗留项；`06-collaboration.md` §9 模板里的 `rr/spec-…`、`lanes/spec/STATUS.md` | — | 上列文档（共享文件由总协调按 ADR-015 代改） | 逐条对照审计清单（§6.3）；独立评审会话确认 | 一个独立评审会话 | S |

### 2.2 补评审卡（只读，产出评审文件；发现问题另开 FX 卡修复）

按 10 §6 的十步法评审**已合并**的代码。评审对象是 `rust-refactor` 当前的对应目录，不是历史分支。

| 卡 | 评审对象 | 评审矩阵 | 优先级 | 批次 |
|---|---|---|---|---|
| RV-1 | C5 gateway（鉴权、白名单、`X-MT-*` 清理、UDS 代理、SPA 改写、gzip） | 主评审 + security-reviewer + rust-reviewer | 最高（对外边界） | W2-0a |
| RV-2 | C7 共享库（`mt-auth`、`mt-fs`、`mt-net`、`mt-proc`、`mt-ipc`） | 主评审 + security-reviewer | 最高 | W2-0a |
| RV-3 | D3 / D3b storaged（命令、租约 fencing、snapshot / restore） | 主评审 + database-reviewer + security-reviewer | 高（数据安全） | W2-0a |
| RV-4 | E6 plugin-runner（沙箱资源上限、网络白名单、缓存语义） | 主评审 + security-reviewer | 高（第三方插件边界）；**在 C10 合并后进行**，避免评审旧版 wasmtime | W2-0a 末 |
| RV-5 | C4 / C4b / C8 host（监管、代次、热替换引擎、暂存与签名校验） | 主评审 + rust-reviewer + security-reviewer（签名、解包） | 高 | W2-0b |
| RV-6 | E1a / E1b catalog 行为等价（对照 B6 与 Python） | 主评审 + rust-reviewer | 中（E1d 会动结构，行为等价结论可沿用） | W2-0b |
| RV-7 | F2 / F3 / F4a 前端 sdk、应用壳、home/browse | 主评审 + react-reviewer + typescript-reviewer | 中 | W2-0b |
| RV-8 | B5、B6、B7、B9、B3a 规格 | 由对应 E 卡实现者在探索阶段抽查（10 §3.1 第 2 条），不单独开会话 | — | 随 E 卡 |

补评审的结论写在 `lanes/<车道>/<卡>.review.md`。CRITICAL / HIGH 问题由 **FX** 修复卡处理（归原车道，按普通实现卡流程），在进入 W2-1 前全部关闭；MEDIUM / LOW 进入 [12-optimization.md](12-optimization.md) 或对应模块卡的待办。分卡方式见 §2.3。

### 2.3 补评审修复卡（FX，依据 2026-11-27 的 RV-1 / RV-2 / RV-3）

结果（评审文件已入库 `ab990ae`）：RV-1 网关 **阻断**（CRITICAL 1 · HIGH 10）；RV-2 共享库 **需修改**（HIGH 10）；RV-3 storaged **阻断**（CRITICAL 4 · HIGH 14）。

分卡规则（取代“每条问题一张卡”）：**同一个 crate（`rust/services/*`、`rust/crates/*`、`rust/modules/*` 下的一个目录）同一时间只有一个写者**——只看文件不重叠不够，`lib.rs`、`main.rs`、`Cargo.toml` 和共用的内部模块总会被两边同时碰到。一张卡要写几个 crate，就同时占用这几个 crate；占用冲突的卡排成先后，表中“前置”与 §2.4 的“占用顺序”已经体现。同一 crate 的多组问题拆成子卡，由同一个会话串行续做（10 §3.5 第 8 步）。卡内按问题编号逐条验收：每条先写能复现问题的失败测试，再修复，再贴测试转绿的输出；评审按问题编号逐条复核。同目录的 MEDIUM / LOW 在不改变已批准行为的前提下顺带处理，做不完的写在卡级文件 §5，由总协调登记进 12。修复后的行为以 spec 与已批准 DIFF 为准；评审指出“与 Python 不同”的地方一律改回 Python 行为，确实需要新差异的先登记“待批准”DIFF。

评审文件中的行号以评审基准 `bedb64a` 为准。C10 合并后部分文件会偏移（例如 storaged 的 `admin.rs` 在 `:192` 附近多了 4 行），实现者按代码内容定位，不按行号。

| 卡 | 问题编号（见评审文件） | 可写路径（= 占用的 crate） | 前置 | 评审 | 规模 |
|---|---|---|---|---|---|
| **FX-1a** 网关鉴权与本地接口 | R1-01（CRITICAL：config.json 缺失、解析失败或只用环境变量预配管理员时，网关都按“首次安装”开放管理员注册，`services/gateway/src/main.rs:294-322` 已核实）、R1-04、R1-08。R1-04 **只改网关**：按 Python 的查询参数语义解码 token（Python 能接受前端现在生成的链接，所以前端 SDK 不动） | `rust/services/gateway/**` | C10 | security + rust | M |
| **FX-1b** 网关代理与流式 | R1-05、R1-06、R1-07、R1-17、R1-18 | 同上（FX-1a 的会话续做） | FX-1a | security + rust | M |
| **FX-1c** 网关接收 host 的路由与模块管理 | R1-03（生产网关只注册 host，从不接收模块代次，`main.rs:111-127` 已核实）、R1-20 | `rust/services/gateway/**` + `rust/services/host/src/http.rs`（只限向网关发布模块代次与模块管理接口，`:519` 一带）；**先提 CCR**（host → gateway 的路由发布形态） | FX-1b、C6a（host 占用） | security + rust；验收必须用真实的 `mt-host` 拉起 `mt-gateway` / `mt-storaged` / `mod-catalog` 重跑 demo-p1 场景 1–3 | M |
| **FX-1d** 网关账号写入落盘 | R1-02（首次设置与改密必须先持久化再报成功；并发首次设置只能有一个成功；Basic 校验得到的哈希升级要写回）。config.json 归 host 所有，网关经 C15 的接口写入 | `rust/services/gateway/**` | FX-1c、C15 | security + rust | S |
| **FX-2** mt-fs | H1–H4 | `rust/crates/mt-fs/**` | C10 | security + rust | M |
| **FX-3** mt-proc | H6、H7 | `rust/crates/mt-proc/**` | C10 | security + rust | S |
| **FX-4** mt-ipc | H8 的客户端部分、H9、H10。H10 修好后的 `bind` 是全仓唯一的 UDS 绑定实现：只回收确认已失效的 socket，绝不删除普通文件或仍在监听的端点 | `rust/crates/mt-ipc/**` | C10 | security + rust | S |
| **FX-5a** storaged 恢复、快照与维护停写 | D01、D02、D03（均 CRITICAL）、D08（按 [CCR-007](ccr/CCR-007-restore-orphans-snapshot-destination.md) 保留历史孤立行、按源表行报告 `orphan_count`；D11 的内部快照写目标限 `data/backups/`，旧备份读取边界沿用 B10）、D09、D10、D11 | `rust/services/storaged/**`、`rust/crates/storage-api/**` 的本车道部分（形态变化先 CCR） | C10 | database + security + rust | L |
| **FX-5b** storaged 写入范围与租约 | D04（CRITICAL：两个媒体库并存时，清理可能删掉另一个库的电影并孤立观看记录；授权用信封里的库，SQL 却用参数，`service.rs:405-421` 已核实）、D06 的 storaged 部分、D07、D12 的 storaged 部分、D14。**D06**：fence 高位放每次启动随机生成的 epoch（不落盘、不改线上类型），重启前的旧 fence 必然被拒；“由 host 确认代次”的部分归 C14。**D12**：storaged 启动时对数据目录里的写者锁文件加操作系统级排他锁（flock），第二个 storaged 必然启动失败；socket 用 FX-4 的 `bind`；不改 host。若实现者认为两者都不够，在 §0.5 提出 | 同上（FX-5a 的会话续做） | FX-5a、FX-4 | database + security + rust | M |
| **C14** 内部通道的可信身份 | D05、D06 的 host 代次部分、D13、H8 的 host 部分（`host/src/bootstrap.rs` 在异步任务里同步调用迁移） | `rust/services/host/src/{bootstrap,supervisor}.rs` 与内部凭据签发；`rust/services/storaged/src/{http,service,writer}.rs`（内部鉴权入口与 `admin.migrate` 明确报告清理是否执行）；`rust/crates/mt-ipc/**`；`rust/crates/sdk/**` 中模块出示身份的部分。**先提 CCR**：把模块身份与代次绑定到内部凭据，影响所有模块 | FX-4、FX-5b、C11、C13、C6a；与 FX-1c 争用 host，先就绪的先做 | security + rust | L |
| **C15**（新） host 的受信配置写入接口 | 为 R1-02 与 B01 提供：模块经内部通道请求 host 写 config.json 的指定字段（网关只能写 `auth_user` / `auth_password_hash`，并带版本条件防并发首次设置；catalog 只能写 `tmdb_access_token`）。沿用 DIFF-006 的原子写入；落盘后才返回成功；发布 `config.changed`；日志与事件不出现令牌或哈希原文。**先提 CCR** | `rust/services/host/src/config*.rs`、`rust/services/host/src/http.rs`（只新增内部路由）、host 的测试 | C14（按可信身份授权） | security + rust | M |
| **FX-6** catalog 写入与 Python 对齐 | B01（经 C15 持久化 TMDB 令牌）、B02–B04 | `rust/modules/catalog/**`、`rust/services/storaged/src/{catalog,service}.rs`、`rust/crates/mt-store/src/queries/misc.rs` | E1d、C14、C15 | rust + database | M |
| **C7b**（扩大范围） | 原内容 + H5（mt-net 主机白名单只核对名称，不核对解析出的地址，未防 DNS 重绑定）。H5 按 ADR-018 / DIFF-091 实现：地址检查只对第三方插件生效，内置数据源保持 Python 行为；`mt-net` 提供按来源区分的策略，plugin-runner 一侧在 E6b 接入 | 不变 | 不变 | security | S → M |

- C11 的 UDS 绑定直接调用 FX-4 修好的 `mt-ipc::bind`，**不自行删除路径**，因此 C11 排在 FX-4 之后（取代原先“可以并行”的说法）。
- **环境预配升级**按 [CCR-008](ccr/CCR-008-legacy-env-admin-migration.md) 验收。G2 对接可信旧实例的预配凭据交接，C14 提供网关专属双向可信通道，C15 负责当前修订核验和撤销，FX-1a / FX-1d 分别处理启动消费和运行时失效。存在同名用户名、显式空哈希的历史配置须有覆盖用例；独立复评区分网关本轮修正与真实升级联验。
- **首次建号联验**按 [CCR-006](ccr/CCR-006-first-setup-authority.md) 执行。FX-1a 负责网关消费侧，其余网关工作可按原顺序推进。C15 提供 host 侧首装状态及条件写入，FX-1d 接入持久建号，G2 对接新卷初始化。真实部署与重启联验前，R1-01 端到端验收保持开放。
- **对 P1 结论的补充**：P1 的 37/37 成立于 demo 自己在进程内装配的网关与 storaged（`rust/tools/demo-p1/src/world.rs:16-30` 已写明这一点）；R1-03 证实真实网关二进制目前还不能把请求转给 catalog。因此 **P2 门槛增加一条**：由 `mt-host` 拉起真实二进制，重跑 demo-p1 场景 1–3，全部通过。

#### RV-4 插件运行器问题分工（2026-11-28）

[独立评审](lanes/E/E6.review.md) 在 `a61a8e8` 记录 11 项 HIGH、7 项 MEDIUM。选定的 56 项测试通过，真实进程的五项正常调用成功。生产离线传输仍归 C7b / E6b。下列子项沿用同一 runner 写者，在 E6b 分步验收；C7b 只写共享传输层。实现与独立复评完成前，运行器维持“需修改”。

| 负责人 | RV-4 编号 | 关闭问题需要的证据 |
|---|---|---|
| E6b：来源、缓存与等价请求 | H01、H03、M01、M02、M03、M07 | 两个安装身份使用同一键仍能各自读写、删除和重启。缓存更新、过期与请求合并尊重完整输入、上下文和条目版本；用小配额与可控时钟验证空间有界。 |
| E6b：调用生命周期与限额 | H02、H05、H06、H07、H08 | 就绪前完成 WIT 兼容检查；调用本身持有许可和时限。停止接单后，正式 UDS 的在途计数与已接受的工作匹配，取消/完成后归零。验证宿主硬上限和一次调用内多块内存的总账。 |
| C7b 实现、E6b 接入 | H04、H09、M06 | 在同一次调用的截止时间内处理等待与每次跳转。离线传输替身验证跨来源不会携带原来源的凭据，正常相对 URL 按标准解析；保留 ADR-018 的内置/上传来源区分。 |
| E6b：数据与正式入口 | H10、H11、M04、M05 | 正式入口验证有序 WIT 列表的空值形态、配置子集、已核验的本地组件文件，以及当前源码产物的实际加载。构建缺失或 guest 调用没有发生时，验收报告必须能区分。M04 与 C14 对齐来源和授权，M05 复用 FX-2 的受限文件能力。 |

#### RV-5 宿主问题分工（2026-11-28）

[宿主独立评审](lanes/C/C4.review.md) 在 `a61a8e8` 登记 R5-01 至 R5-30，其中前 27 项为 HIGH，后三项为 MEDIUM。收录报告不等于通过宿主验收。下表指定主责；只有对应修复、正式入口的验证证据和独立复评齐全时才关闭问题。涉及共享协议的部分先走 CCR。

| 主责 | 问题编号 | 交付时核对什么 |
|---|---|---|
| C13，必要时由同一 host 写者分子卡 | R5-03、04、05、06、08、09、28 | 失败按代次结算；迟到回调不影响新进程；重复启用幂等；停用意图与代次跨重启保留；只启动合规依赖并公布已就绪能力。分别记录 `supervision` 与 `wiring` 的重启测试，后者没有现行豁免。 |
| FX-7a，宿主冷启动与发布检查 | R5-01、02、19、20、23、29 | 正常签名包的校验结果与实际启动对象一致；失败候选、旧版和活动版本能在重启后区分；暂存与回收范围明确。 |
| FX-7b，宿主换代、进程回收和对接 | R5-07、10、11、12、18、21、22、24、26、27 | 生产入口可监督跨代次重启；双路日志持续排空；有活动订阅时可关闭；长流、回退与取消有明确终态。连接地址与 C14、关闭和回收与 FX-3、真实网关与 FX-1c 对接；E16 消费已验证的平台入口。 |
| C14 | R5-13 | 内部调用按可信身份授权，敏感配置在 host 序列化之前按权限裁剪。 |
| C6a / C6b | R5-14、15、25 | 状态事件持久化、断线重连后按确认游标恢复；旧代次的任务和写租约确实交接后才准回收，与 C14 联验。 |
| C15 | R5-16、17、30 | 配置写入失败保全内存与磁盘版本，环境预配按既有语义工作。公开状态码如需变化先按 DIFF 流程处理。 |

FX-7a/b 只占用 `rust/services/host/**` 及本卡文件，按 §2.4 的单写者规则串行；跨 crate 对接由各自所有者在其卡内完成。各组做受控源码走查、正常启动/回退与故障处理测试。评审中由控制流推导的影响须用相应的本地验收补证。

### 2.4 W2-0b 派发顺序（含 FX）

**各 crate 的占用顺序**（同一行的卡只能一张接一张做）：

| crate | 顺序 |
|---|---|
| `services/gateway` | FX-1a → FX-1b → FX-1c → FX-1d → C11b |
| `services/storaged` | FX-5a → FX-5b → C14 → FX-6 → C11b |
| `services/host` | C13 → C6a → {FX-1c、C14 先就绪者} → 另一张 → C15 → FX-7a → FX-7b → C11b |
| `crates/mt-ipc` | FX-4 → C14 |
| `crates/sdk` | C11 → {C14、C6b 先就绪者} → 另一张 |
| `modules/catalog` | E1d → FX-6 |

C10 合并后，按以下优先级填满编译型名额（≤ 4，10 §2.2）：

1. 第一批：FX-5a（数据安全，3 个 CRITICAL）、FX-1a（对外安全，1 个 CRITICAL）、FX-4（S，C11 与 C14 都等它）、RV-5 host 补评审（只读）
2. 名额空出后依次：C13 → C11 → C12 → FX-2 → FX-3 → C6a → RV-6 → RV-7 → C7b → C9c（P2 门槛之前完成）
3. 依赖与占用满足后：FX-1b → FX-1c → FX-1d；FX-5b；C14 → C15；C6b；E1d → FX-6；E6b；最后 C11b

进入 W2-1 的条件：本地闸门全绿且无豁免；全部 FX 卡、C14、C15 已合并；RV-5…RV-7 的 CRITICAL / HIGH 也已有对应 FX 卡并合并。

---

## 3. W2 全部卡：可写路径与派发参数

`name` 列是子会话的 `name` 参数（10 §2.1）。“前置”只列**必须已合并**的卡。

### 3.1 W2-0（地基与样板）

| 卡 | 子会话 | 前置 | 可写路径（摘要，完整列表见 §2.1） | 编译 Rust | 并行限制 |
|---|---|---|---|---|---|
| C10 | `c10-impl` | — | 所有 `Cargo.toml`、`Cargo.lock`、`deny.toml`、`rust-toolchain.toml` | 是 | W2-0a 唯一的 Rust 写卡 |
| B3b | `b3b-spec` | — | `specs/metadata-merge.md`、`tools/golden/metadata_merge*.py`、`fixtures/golden/metadata_merge/` | 否 | — |
| B3c | `b3c-spec` | — | `specs/metadata-manual.md`、`tools/golden/metadata_manual*.py`、`fixtures/golden/metadata_manual/` | 否 | 与 B3b 共用 `09-diff-registry.md` 时只追加、不改别人的行；DIFF 编号段由总协调预先分配（B3b：DIFF-072…079；B3c：DIFF-080…087） |
| RV-1…RV-3 | `rv1-gateway`、`rv2-shared`、`rv3-storaged` | — | 各自的 `.review.md` | 是 | 与 C10 同时最多 3 个 |
| RV-4 | `rv4-plugin` | C10 | `lanes/E/E6.review.md` | 是 | — |
| A9c | `a9c-diff` | — | 09 指定条目、`contracts/diff-rules.yaml`、`contracts/routes.yaml` 的 `diffs` | 否 | B3b/B3c 也会往 09 追加，A9c 只改 ADR-017 列出的行和 DIFF-090，合并时由总协调处理表末冲突；名额空出后派发 |
| C11 | `c11-impl` | C10、FX-4 | `rust/crates/sdk/**` | 是 | 占用 `crates/sdk`：之后 C14、C6b 才能写 sdk（§2.4） |
| C12 | `c12-impl` | C10 | `rust/xtask/**`、`rust/.cargo/config.toml` | 是 | — |
| C13 | `c13-impl` | C10 | host 的 supervisor / lifecycle / supervision 测试 | 是 | 占用 `services/host`：C6a 等它合并后再派发（§2.4，同一 crate 只有一个写者） |
| C6a | `c6a-impl` | C10、C13 | host 的 tasks / events / runtime_db / http / lib.rs / main.rs（见 §2.1） | 是 | 占用 `services/host`，排在 C13 之后 |
| C7b | `c7b-impl` | C10 | `rust/crates/mt-net/**` | 是 | 名额空出后派发 |
| RV-5…RV-7 | `rv5-host`、`rv6-catalog`、`rv7-frontend` | C10 | 各自的 `.review.md` | 是（RV-7 否） | — |
| C11b | `c11b-impl` | C11、C6a、C13、FX-1d、FX-5b、C14、C15、FX-6、FX-7b | 三个服务的 `main.rs` | 是 | 三个服务的 `main.rs` 都会被前面这些卡改动，C11b 排在它们全部合并之后（§2.4） |
| C6b | `c6b-impl` | C6a、C11 | `rust/crates/sdk/src/{tasks,events}/**` | 是 | — |
| E1d | `e1d-impl` | C11、C12 | `rust/modules/catalog/**` | 是 | — |
| E6b | `e6b-impl` | C7b、C11、C12 | `rust/services/plugin-runner/**` | 是 | — |
| R1 | 总协调 | — | 见 §2.1 | 否 | 改 `rust/Cargo.toml` 注释的部分排在 C10 合并之后 |

### 3.2 W2-1（铺开 ①）

| 卡 | 子会话 | 前置 | 可写路径 | 必须先定稿的 DIFF / OPEN | 备注 |
|---|---|---|---|---|---|
| E1c | `e1c-impl` | E1d、A9c | `rust/modules/catalog/**` | 017、018、024–027、029 | 库设置与密码；OPEN-2 已定（保持现状，DIFF-011）；DIFF-018 的跨列组写入先提 CCR（参照 CCR-003） |
| E2 | `e2-impl` | E1d、C6b、A9c | `rust/modules/user-state/**` | 017、018、022、023、024、028 | 发布 `playback.progress_saved` 需要 C6b |
| E3 | `e3-impl` | C12、A9c | `rust/crates/mt-naming/**`、`rust/crates/mt-localmeta/**` | 033、035、039–044 | 纯函数库，覆盖率 ≥ 90%；禁止 `fancy-regex`；DIFF-035 的新规则须覆盖 1917 / 2001 / 2049 |
| E12 | `e12-impl` | E1d | `rust/modules/media-probe/**` | — | ffprobe 经 `mt-proc`，并发上限 4 |
| E7a | `e7a-impl` | E6b、A9c | `rust/plugins/tmdb/**` | 058、059、060 | 电影 + 合集；E7 拆为 a/b/c，**三张串行**，共用一个目录 |
| E7b | `e7a-impl`（续用） | E7a | 同上 | 同上 | 剧集、季、集、Logo 优先级 |
| E7c | `e7a-impl`（续用） | E7b | 同上 | 同上 | 10 种 extras 与 TMDB 透传所需的接口 |
| E9 | `e9-impl` | E6b、A9c | `rust/plugins/javdatabase/**` | 059、070、071 | 请求间隔 ≥ 3 秒 |
| D3c → D3d | `d3c-impl`（D3d 续用） | B3b、B3c、C10 | `rust/services/storaged/**`、`storage-api` 的本车道命令 | B3b / B3c 新登记的 DIFF | 同一目录，串行；E10a、E11 的前置 |
| F4b…F4g | `f4b-impl` … | F3（已合并）、RV-7 无 CRITICAL | `frontend/features/<folder\|detail\|favorites\|login\|setup>/**` | — | 每个功能包一张子卡；`frontend/package.json` 根由总协调代改。07 F4 的“Playwright 用户流程测试”照做：Chromium 已装在 `/Volumes/STU/Code/mediatree-targets/ms-playwright`，运行时设 `PLAYWRIGHT_BROWSERS_PATH` 为该目录；`@playwright/test@1.65.1` 由总协调在 F4b 派发前加入 `frontend/package.json`（ADR-015、ADR-016） |

新模块 crate 进入 workspace 的方式：**派发前**由总协调提交一个 `chore(<车道>/<卡>): admit <crate> into the workspace` 提交（成员条目 + 最小 `Cargo.toml` + `lib.rs`/`main.rs` 桩 + `module.json` 桩），实现者从这个提交之后开工（ADR-015）。这沿用了 W1 的 `7f6b387`、`2840a0e`、`720ed53` 做法。

**P2 门槛**：E1c、E2 合并后申请。条件不变（07 §2）。

### 3.3 W2-2（铺开 ②）

| 卡 | 子会话 | 前置 | 可写路径 | 必须先定稿 |
|---|---|---|---|---|
| E4 | `e4-impl` | E3、C6b、A9c | `rust/modules/scan/**` | OPEN-3 已定稿：立即返回（DIFF-090）；响应字段由 E4 提 CCR 定义 |
| E5 | `e5-impl` | E4 | `rust/modules/watcher/**` | — |
| E10a 编排 | `e10a-impl` | C6b、B3b、D3c、E7c、E8（已合并）、E9、A9c | `rust/modules/metadata/**` | 058、060 |
| E10b 手动与应用 | 同一会话续用 | E10a、B3c | `rust/modules/metadata/**` | — |
| E10c 插件管理 | 同一会话续用 | E10b | 同上 | DIFF-014 已批准 |
| E10d TMDB 透传 | 同一会话续用 | E10c | 同上 | — |
| E11 | `e11-impl` | B3b、B3c、C6b、D3d | `rust/modules/artwork/**` | OPEN-4 已定稿：SSIM ≥ 0.98，缓存键完全一致 |
| E13 | `e13-impl` | E12 | `rust/modules/playback/**` | — |
| E14 | `e14-impl` | E12 | `rust/modules/subtitles/**` | — |
| F5a | `f5-impl` | F4 全部合并 | `frontend/features/settings/**` | 设置面板中**除备份外**的子面板（常规、媒体库、刮削与插件、更新、主题、模块管理） |
| F6a/b/c | `f6a-impl` 续用 | F3 | `frontend/features/player/**`、`frontend/extensions/{ass,vr}/**` | — |

E10 四张子卡共用 `modules/metadata` 一个目录，**只能串行**，由同一个实现会话续做（它有上下文）。评审也由同一个评审会话贯穿四张子卡。

**P3 门槛**：E4、E5、E10a–d、E7a–c、E9、E11 合并后。**P4 门槛**：E12、E13、E14 合并后（可以早于 P3）。

### 3.4 W2-3（收尾）

| 卡 | 前置 | 说明 |
|---|---|---|
| E15 | C6b、D3 | 备份恢复 |
| E16a/b/c | C8（RV-5 通过）、B9 | 更新器：版本与基线 / 应用包 / Docker 回放；串行，同一会话续做 |
| F5b | E15、F5a | 设置面板的备份子面板：改用下载 token 下载（DIFF-003）；07 F5 的“Bearer 会话下下载备份成功”在这里验收（`f5-impl` 续用，按 10 §3.5 第 8 步换新分支） |
| F7 | F4、F6 | 引入 Playwright（**安装浏览器需用户批准**，10 §8.2）；把 `theme.test.ts` 的源码文本断言逐步改为行为测试 |
| F8 | F3、C5 | Android：需要模拟器或真机，**由用户确认环境**后再派 |
| G4a | C12 | 把 `cargo xtask ci` 与前端闸门写进 `.github/workflows/ci.yml`（触发条件加 `rust-refactor`），加 `.github/CODEOWNERS`。只改文件，**不推送**；推送与否由用户决定 |

**P5 门槛**：E15、E16、F7 合入后可准备应用侧证据。正式通过还需验证模块管理、升级、失败回退、恢复，并取得 G1 的 amd64 / arm64 镜像构建结果，详见 [07 §2](07-workstreams.md#2-波次总览)。

---

## 4. 需要用户先拍板的事

总协调在 W2-0a 开始时把下列问题一次性整理成选择题给用户（产品语言 + 推荐 + 对用户的影响）。**W2-1 中依赖它们的卡在定稿前不派发**；不依赖的照常进行。

> **2026-11-27 已全部答复**（ADR-017；说明材料见 [lanes/_orchestrator/DECISIONS-W2-0a.md](lanes/_orchestrator/DECISIONS-W2-0a.md)）：D-1…D-3 全部按推荐（13 条照原样、8 条修复、041 / 070 暂缓）；D-4 改为立即返回（DIFF-090）；D-5 默认值；D-6 授予 A-1…A-4；D-7 两项都已安装；D-8：`/Volumes/STU/Code/mediatree-wt/` 下实际是 44 个旧 worktree（提问时的“46”误把仓库外另两个 worktree `mediatree-codex-win`、`mediatree-mac` 算了进去，它们不属于本重构，未动），已删 41 个干净的，C3、F3、F4a 有未提交内容未删；`/tmp` 下的旧构建产物提问时没有列出，**未处理**。依赖 D-1…D-4 的卡还要等 A9c 合并（09 与契约同步）后才派发。

| 编号 | 问题 | 影响的卡 | 截止 |
|---|---|---|---|
| D-1 | DIFF-017、018、022–029（目录与用户状态的 10 条） | E1c、E2 | W2-1 派发前 |
| D-2 | DIFF-033、035、039–044（命名解析的 8 条） | E3 | W2-1 派发前 |
| D-3 | DIFF-058–060、070、071（TMDB / Javdatabase 的 5 条） | E7、E9、E10 | W2-1 派发前 |
| D-4 | OPEN-3：`/api/scan` 保持阻塞，还是立即返回任务 ID | E4 | W2-2 派发前 |
| D-5 | OPEN-4：封面重新编码的视觉误差阈值（默认 SSIM ≥ 0.98，缓存键完全一致） | E11 | W2-2 派发前 |
| D-6 | 10 §9 的授权 A-1…A-4 | 全部 | 本计划批准时 |
| D-7 | 是否安装开发工具：`cargo-llvm-cov`（DoD 要求覆盖率，本机没有）、Playwright 及其浏览器（07 F4 / F7 要求，本机没有）。不批准时的替代做法见 ADR-016 与 §3.2 F4 行 | 全部；F4、F7 | W2-0a |
| D-8 | 磁盘：清理已合并卡的 44 个旧 worktree（`/Volumes/STU/Code/mediatree-wt/*`，约 1.2 GiB 源码）与 `/tmp` 下的旧构建产物 | 全部 | W2-0a |
| D-9 | **已定（ADR-018）：只检查第三方插件** → DIFF-091。原问题：刮削出网是否检查目标地址。严格做法是白名单域名解析到局域网或本机地址就拒绝（防 DNS 重绑定与第三方插件探测内网）；但 Python 没有这项检查，用 hosts 或局域网代理访问 TMDB 的用户会刮削失败 | C7b、E6b | C7b 的 H5 部分派发前 |
| D-10 | **已定（ADR-018）：照常恢复并报告数量，不删除** → DIFF-092。原问题：旧备份里有孤立记录（例如指向已不存在影片的标签）时，恢复是拒绝还是照常恢复。Python 照常恢复；DIFF-007 已批准的只有完整性与表结构校验 | FX-5a | FX-5a 处理 D08 之前 |

待批准 DIFF 的默认处理不变：**定稿前一律按 Python 原行为实现**（ADR-002、06 §2）。

---

## 5. 门槛插入点与报告

| 门槛 | 申请时机 | 验证者子会话 | 额外要求（相对 07 §2） |
|---|---|---|---|
| W2-0 出口（非正式门槛） | W2-0c 全部合并 | 总协调跑本地闸门 | 本地闸门全绿、**无豁免**；FX 卡全部关闭 |
| P2 | E1c、E2 合并并完成 §2.3 的真实进程接线 | `p2-verify` | 用金标用户库副本直接启动 Rust，ID 与观看数据一致；catalog + user-state 语料零未登记差异；真实 `mt-host` 拉起独立二进制重跑场景 1–3 |
| P3 | 见 §3.3 | `p3-verify` | 08 §5 指标 3、4 首次可测（频率配对，Bearer 鉴权，release 构建） |
| P4 | 见 §3.3 | `p4-verify` | 08 §4.4 Range 矩阵、断连回收 ≤ 2 秒、10 路转码 10 分钟无残留 |
| P5 | §3.4 的应用侧验收和 G1 双架构镜像证据齐备 | `p5-verify` | 模块管理、升级、失败回退、恢复演练、多架构镜像 |

门槛报告写在 `lanes/_gates/<门槛>.md`，格式见 08 §6。验证者只给“通过 / 有条件通过 / 不通过”，经营判断由总协调另写 `<门槛>-disposition.md`（沿用 P1 的分工）。

---

## 6. 审计证据（2026-11-27）

### 6.1 本地全量检查

在 `rust-refactor` @ `00f6847`，`PATH="$HOME/.cargo/bin:$PATH"`，`CARGO_TARGET_DIR` 指向临时目录（检查后已删除）：

```
### fmt     fmt exit=0
### xtask   xtask exit=0    all 6 checks passed. Red lines 1-4 are clean; ...
### deny    deny exit=1     advisories FAILED, bans ok, licenses ok, sources ok
                            19 error[vulnerability] · 1 error[unsound] · 1 error[yanked] · 9 warning[duplicate]
### clippy  clippy exit=0
### test    test exit=101   host --test supervision: a_killed_child_is_restarted_in_a_new_generation
                            panicked at services/host/tests/supervision.rs:211:5
                            generations: [GenerationRecord { module: "catalog", generation: 1, state: "crashloop", ... }]
```

单独重跑该测试 3 次：`ok 8 passed` / `ok 8 passed` / `FAILED 7 passed; 1 failed`。随后 `cargo test --workspace --no-fail-fast` 全量一次，没有失败。结论：**时好时坏**，不是稳定失败。

一次 debug 全量构建 + 测试的 `target/` 为 **7.2 GiB**。磁盘：`/Volumes/STU` 剩余 60 GiB，系统盘剩余约 13 GiB。

### 6.2 代码审计要点

- 非测试代码中没有 `unwrap()`、`todo!`、`unimplemented!`；`expect` 集中在 plugin-runner（12 处，多为 `lock().expect`）、bangumi（9）、catalog（8，另有 1 个 `unreachable!`）。
- 超过 800 行的文件 42 个（非测试源文件 32 个）；超过 50 行的非测试函数 97 个，最长的是 `contracts/src/schema.rs:59`（286 行）、`storaged/src/service.rs:470 catalog_command`（251 行）。
- 红线 1–4、6 由 xtask 检查且当前通过；全局可变状态合规；所有成员 crate 都是 `#![forbid(unsafe_code)]`，两个 Wasm 插件 crate 是 `deny`（wit-bindgen 需要）。
- 测试分布：kill / 热替换测试只存在于 host 与 demo-p1，模块层（catalog）没有。

### 6.3 文档与实际不一致的清单

由 R1 处理，逐条见审计记录（总协调保存在 [lanes/_orchestrator/LOG.md](lanes/_orchestrator/LOG.md) 2026-11-27 条目）。要点：车道 STATUS 表停在 W0 初期（改由 [lanes/BOARD.md](lanes/BOARD.md) 取代）；`Cargo.toml` 与占位 README 的卡号有 12 处错位；README 状态行过时；CCR-005 未回写 03；OPEN-3/4 的截止卡号用的是旧编号；P1 相关报告里的旧结论没有标注被取代；07 的 W2 行漏了 E16。
