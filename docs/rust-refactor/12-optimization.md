# 12 · 优化登记表

> 状态：**已生效**（2026-11-27 随 W2-0a 批准）
> 日期：2026-11-27；`rust-refactor` @ `00f6847`
> 规则：只有登记在本表、写明“假设 / 证据 / 测量方法 / 前置条件 / 归属”的优化才能做。没有数据支撑的调优、改变可观察行为的“优化”，评审一律退回（06 §1 优化者、10 §3.3）。
> Python 后端处于冻结期（ADR-003），本表的优化**只落在 Rust 与前端**；Python 只接受安全或数据损坏级别的修复。

## 0. 分类与时机

| 类别 | 编号段 | 什么时候做 | 由谁做 |
|---|---|---|---|
| 结构类：会被 W2 复制放大的问题 | O-01…O-19 | **W2-1 之前**（“复制前先修”） | 对应整固卡的实现者（11 §2.1） |
| 性能类：需要测量才能决定的 | O-20…O-39 | 对应模块的金标与 harness 零差异、且相应门槛已通过之后 | 独立优化者会话（`opt-<模块>`） |
| 流程类：协作与文档 | O-40…O-59 | 随编排手册（10）一起生效 | 总协调 |

状态取值：`待做` / `已派卡（卡号）` / `已完成（commit）` / `已撤回（理由）`。

---

## 1. 结构类（W2-1 之前完成）

| 编号 | 问题 | 证据 | 影响 | 做法 | 归属 | 状态 |
|---|---|---|---|---|---|---|
| O-01 | 进程启动代码各写一份 | `shutdown_signal` 在 `host/src/main.rs:216`、`gateway/src/main.rs:348`、`storaged/src/main.rs:180`（三份逐字相同）与 `plugin-runner/src/module.rs:496`；`MT_*` 解析在 `gateway/src/main.rs:230-279`、`storaged/src/main.rs:122-171`；UDS 绑定 5 处；`/internal/*` 3 套 | W2 新增 11 个模块，每个再复制一套，行为逐渐分叉 | `sdk::run_module()` 一站式完成；服务逐步迁移 | C11、C11b | 待做 |
| O-02 | 日志不可见 | catalog 与 gateway 没有初始化 tracing subscriber（catalog 的 22 处 tracing 宏输出被丢弃）；host、storaged 用 `eprintln`；`MT_LOG_FORMAT` 只读不用 | host 聚合的 `data/logs/mediatree.log` 里缺内容，`/api/scan/log` 和排障都受影响 | `run_module` 按 `MT_LOG_FORMAT` 初始化 JSON / 文本 subscriber；host 聚合时按 JSON 解析 | C11 | 待做 |
| O-03 | 依赖版本与特性各写各的 | `workspace.dependencies` 只声明了两个、无人引用；tokio 11 处声明、特性各异；`rusqlite` 0.38 与 0.32（`tools/contract-harness/Cargo.toml:19`）；`serde_json/preserve_order` 有的开有的不开（`modules/catalog/Cargo.toml:32` 没开） | 新模块继续发散；**cargo 的特性合并**会让同一个 crate 在 `cargo test -p catalog` 与 `cargo test --workspace` 下拿到不同的 `serde_json` 行为（键顺序），金标结果可能随构建方式变化 | 统一到 `[workspace.dependencies]`；`preserve_order` 在 workspace 层显式开启或关闭，并用一条测试锁定 JSON 键顺序与 Python 一致（`py_json_dumps`） | C10 | 已合入 `a61a8e8`，有键序回归测试 |
| O-04 | 依赖安全公告 | `cargo deny check`：19 vulnerability（wasmtime 系列、libsqlite3-sys 0.36 的 SQLite CVE、tokio 1.54 `Interval` 竞态等）、1 unsound（xattr）、1 yanked | Wasm 插件沙箱是第三方插件的安全边界；DoD 的 `cargo deny check` 对所有卡都失败 | 升到修复版本；确实无法升级的写进 `deny.toml` 的 ignore，附理由、影响评估与复查日期 | C10 | 已合入 `a61a8e8`，评审核对 21 项原告警清零 |
| O-05 | plugin-runner 绕过 `mt-net` | `plugin-runner/Cargo.toml:35` 依赖 `reqwest`（blocking），`src/net.rs:57-75` 直接建客户端；`mt-net/src/lib.rs:461` 的 `new_online()` 公开且不在 feature 之后 | 红线 5、13 失效；同一套出网策略（白名单、重定向、大小上限）有两份实现 | `mt-net` 加同步适配与回放；plugin-runner 改用它并删除 `reqwest` | C7b、E6b | 待做 |
| O-06 | catalog 样板缺陷 | `modules/catalog/src/module.rs:338` `handler_for` 164 行、6 个 `macro_rules`、`:499` 以 `unreachable!` 兜底；`write.rs:433` 在 async handler 里用阻塞 `UnixStream` 手写 HTTP/1.1；`write.rs:762-846` 测试替身 `pub`；15 个模块全部 `pub`；`main` 返回 `Result<(), String>` | 写路径在负载下阻塞 tokio worker；路由缺 handler 到运行时才 panic | 见 11 §2.1 E1d | E1d | 待做 |
| O-07 | 锁中毒即 panic | `plugin-runner/src/cache.rs:98,110,121,129,137`、`singleflight.rs:67,78,97,113`、`runtime.rs:323,611`、`net.rs:213`；`sdk/src/module.rs:415,417` 的 `signal(..).expect` | 一次 panic 让之后所有缓存与请求合并调用全部失败；所有模块的启动路径继承 `expect` | `sdk::sync::lock()`：恢复中毒锁并记录 `warn`（缓存类数据可丢弃）；信号注册失败时降级为只处理 `SIGINT` 并记录错误 | C11、E6b | 待做 |
| O-08 | 红线检查有缺口 | xtask 没有红线 5、7、13 的检查；独立 workspace 不在扫描范围；forbid 检查只认 `forbid`（插件 crate 是 `deny`）；`.cargo/config.toml` 没有 `[env]` | 违规只能靠评审肉眼发现 | 见 11 §2.1 C12 | C12 | 待做 |
| O-09 | 大文件与长函数 | 42 个文件 > 800 行（非测试源文件 32 个）；97 个非测试函数 > 50 行 | 不阻塞 W2，但会被当成“允许” | **不做专门的大拆分**。规则：① 新文件 ≤ 800 行、新函数 ≤ 50 行（`check-size` 强制）；② 已有超标文件进基线清单，只许变小；③ 哪张卡修改了超标文件里的某个函数，就顺带把那个函数拆到 ≤ 50 行（“谁动谁拆”） | C12 + 各卡 | 待做 |
| O-10 | 时好时坏的监管测试 | `services/host/tests/supervision.rs:211`，3 次中 1 次停在 `crashloop` | kill 结论不可复现；可能是监管器的真实缺陷 | 先定位根因，再修 | C13 | 待做 |
| O-11 | 模块层没有 kill / 热替换测试 | 只在 `host/tests/` 与 `tools/demo-p1` 中存在 | 06 §5 DoD 要求每个模块都有，但没有可复用的工具 | `sdk::testkit`（C11），每个模块卡的验收里写明使用它 | C11、各 E 卡 | 待做 |
| O-12 | 独立编译目标的 `unsafe_code` 约束 | [C10 评审 R1-01](lanes/C/C10.review.md) 记录了一些 example 等目标继承 `deny`，可以被局部 `allow` 覆盖 | 后续添加代码时约束弱于原包级 `forbid` | C12 检查独立目标，核对原先禁止 unsafe 的目标并保留已论证的局部例外 | C12 | 待做，MEDIUM |

---

## 2. 性能类（门槛通过后，按测量结果决定）

通用测量纪律（违反任一条，数据作废）：release 构建；Bearer 鉴权（08 §5.3）；频率配对（08 §5.1）；独占测量窗口（10 §2.2 R-4）；同一台机器、同一份夹具、≥ 5 次，报告中位数、p95 与 `load average`；只改一个点；收益小于 5% 或落在噪声内即撤回。

| 编号 | 假设 | 证据 / 现状 | 测量方法 | 做法（候选） | 前置 | 归属 | 状态 |
|---|---|---|---|---|---|---|---|
| O-20 | 外部播放器（VLC / IINA / mpv，OPEN-5 决定保留 Basic）每个 Range 请求都要做一次 10 万轮 PBKDF2，拖慢拖动进度条 | `crates/mt-auth/src/password.rs:38`（`PBKDF2_ITERATIONS = 100_000`）；C9 实测 Basic 1.23 s / 请求，但**未注明是否为 debug 构建**；Python 同样每请求做一次（校验路径 `backend/app/database.py:752`，存储格式见 `:732` 的 `_hash_password`；hashlib 是 C 实现） | 先用 release 构建复测单次 Basic 校验耗时，并与 Python 同机对比；再测“外部播放器拖动 10 次”的首字节时间 | 进程内“已验证凭据”缓存：键为 `HMAC(进程随机密钥, 用户名:密码)`，值含存储哈希的指纹与过期时间（建议 ≤ 60 s），容量有上限；收到 `config.changed` 或存储哈希变化即失效。**对外行为不变**（同样的凭据得到同样的结果，改密码立即生效） | P4；必须经 security-reviewer | `opt-auth` | 待做 |
| O-21 | catalog 读路径被单个互斥锁串行化，扫描期间列表接口延迟上升 | `modules/catalog/src/db.rs:85` 单个 `Mutex<ReadOnlyStore>`；同步查询直接跑在 tokio worker 上（`handlers.rs:21-26` 有说明） | 08 §5 指标 4：扫描进行中对 `/api/movies` 施加 50 rps，测 p50 / p95（频率配对）。这是本次重构最主要的预期收益 | 只读连接池（N = min(4, 核数)）+ `spawn_blocking`；WAL 下多读者不互相阻塞 | P3（需要 `mod-scan` 才能测） | `opt-catalog` | 待做 |
| O-22 | 网关到模块每个请求新建 UDS 连接有可测开销 | `services/gateway/src/proxy.rs:29-38`：每请求一个连接 + `Connection: close`，以保证代次正确 | P1 实测热替换期间 p50 约 1.5 ms（场景 6，含 TCP 建连与鉴权）；先用 profiler 看 `connect()` 占比 | 每个代次一个连接池，代次排空时整体丢弃。**只有在占比 > 10% 时才做** | P2 | `opt-gateway` | 待做 |
| O-23 | 每个模块默认按核数开 tokio worker，十几个进程空闲时线程与内存浪费 | 14 核机器上，约 15 个进程 × 14 个 worker ≈ 200 个空闲线程；Python 基线单进程 RSS 80 MB（`_gates/baseline.md` 指标 2） | 08 §5 指标 2：空闲 5 分钟后所有进程 RSS 之和与线程数 | `run_module` 默认 worker 数取清单 `resources` 的建议值（多数模块 2，playback / gateway 更多）；实测后定默认值 | C11 落地机制；P2 后定数值 | C11 / `opt-runtime` | 待做 |
| O-24 | 前端拆成功能包后首屏变慢 | 基线：主包 gzip 268,841 B，FCP 1,083 ms / LCP 1,130 ms（`_gates/baseline.md` 指标 7） | Lighthouse 桌面端，同机 ≥ 5 次 | 首屏只加载 shell + home；其余功能包按路由懒加载；预取下一个最可能的路由 | F4 全部合并 | F 车道 / `opt-frontend` | 待做 |
| O-25 | 转码路径每路占用线程 | 08 §5 指标 6：Python 10 路转码主进程 13 线程、ffmpeg 770 线程 | 分进程归因（08 §5.1 第 3 条） | 这是 E13 的验收项，不单独作为优化 | E13 | E13 | 已并入 E13 |
| O-26 | 构建产物占满磁盘，限制了并行度 | 一次 debug 全量测试 `target/` 为 7.2 GiB；系统盘仅剩约 13 GiB | `du -sh target` | `[profile.dev] debug = "line-tables-only"`、`[profile.dev.package."*"] debug = false`；比较前后体积与测试时间。共享编译缓存（如 sccache）需要安装新工具，**先问用户** | — | C10 | 已合入 `a61a8e8`，独立评审核对 debug 目录体积减少 33.54% |

---

## 3. 流程类（随 10 生效）

| 编号 | 问题 | 证据 | 做法 | 状态 |
|---|---|---|---|---|
| O-40 | 车道 STATUS 表严重过时，7 份文件各自为政 | 例如 `lanes/E/STATUS.md:12-27` 全部写“待指派”，而 E1a / E1b / E6 / E8 已合并 | 全局状态只放 [lanes/BOARD.md](lanes/BOARD.md)，只由总协调维护；车道 STATUS 保留为历史 | 随 10 生效 |
| O-41 | 已合并的卡缺独立评审 | C4、C4b、C5、C7、C8 卡级文件写“待评审”；找不到评审结论文件 | 补评审卡 RV-1…RV-7（11 §2.2）；以后评审结论一律落在 `<卡>.review.md` | 随 11 生效 |
| O-42 | “完成”含义不清：实现完成、评审通过、已合并混用 | 卡级文件里“完成（待评审）”“实现完成，本地已提交”等写法并存 | BOARD 统一卡状态机：待开始 → 已派发 → 计划待批 → 实现中 → 待评审 → 修改中 → 评审通过 → 已合并 → 已清理 | 随 10 生效 |
| O-43 | 门槛报告里被推翻的旧结论没有标注 | `_gates/P1.md` §0 仍写“不通过”，附录 D 才是 37/37 | 被取代的小节顶部加横幅“已被 <位置> 取代（日期）”，原文保留 | R1 |
| O-44 | 子会话汇报冗长或缺证据 | W0/W1 由用户手工转交，总协调需逐段阅读 | 摘要行格式（10 §2.3）+ 格赖斯四准则（10 §4.2）+ 每 20 轮自查 | 随 10 生效 |
| O-45 | 共享文件被多张并行卡同时修改 | W1 的 admit 提交（`7f6b387`、`2840a0e`、`720ed53`）说明已在用“预先接纳”的做法，但没有成文 | ADR-015 成文 | 随 ADR-015 生效 |
| O-46 | CI 不覆盖 Rust（只跑 Python 测试、前端构建、Docker 构建），而分支不推送，CI 即使改了也不会运行 | `.github/workflows/ci.yml:3-7` 只在 `pull_request` 与 push 到 `main` 时触发；`:28-49` 无 Rust 步骤 | ADR-016：本地闸门是合并的唯一依据，G4a 只做“将来推送时可用”的准备 | 随 ADR-016 生效 |

---

## 4. 优化卡的验收模板

```
优化编号：O-xx      模块 / 指标：
假设：
基线（优化前，release，Bearer，频率配对，≥5 次）：中位数 / p95 / load average
改动（一次只改一个点）：
结果（优化后，同条件）：中位数 / p95 / load average；变化百分比
金标：<命令> → 零差异（贴输出）
contract-harness：<命令> → pass=N fail=0 unregistered=0（贴输出）
结论：保留 / 撤回（收益 < 5% 或在噪声内即撤回）
```
