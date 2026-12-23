# 06 · 多 agent 协作规则

所有参与本次重构的 agent 都受本文约束。若本文与 `CLAUDE.md` / `AGENTS.md` 中的通用规则冲突，**在 Rust 重构范围内以本文为准**；其余事项（中文沟通、标识符保留英文、不发布等）照常遵守 `CLAUDE.md`。

## 1. 角色

| 角色 | 人数 | 职责 | 不能做 |
|---|---|---|---|
| 总协调（Coordinator） | 1 | 派发任务卡；维护集成分支 `rust-refactor`；合并 PR；主持阶段门槛评审；维护 [00-decisions.md](00-decisions.md)、[09-diff-registry.md](09-diff-registry.md)、[blockers.md](blockers.md) | 不能在评审未通过时合并；不能自己评审自己写的代码 |
| 契约负责人（Contract Owner） | 1 | 维护 `contracts/`、`rust/crates/contracts`、`rust/crates/storage-api`、`rust/plugins/wit`、`frontend/sdk` 中的类型定义；审批 CCR；保证契约有版本号 | 不能为了某个车道方便，在没有 CCR 的情况下改契约 |
| 规格探索者（Spec Explorer） | 每次一张 B 卡 | 只读冻结的 Python 和前端代码，产出 `specs/<topic>.md`、金标脚本和金标数据 | 不能写 Rust 或 TS 实现代码；同一模块的规格探索者和实现者不能是同一个 agent |
| 实现者（Implementer） | 每张 C/D/E/F/G 卡一个 | 在本车道负责的目录内实现；写单元测试和集成测试；更新车道 STATUS | 不能改其他车道的目录；不能修改金标来让测试通过 |
| 优化者（Optimizer） | 按需 | 在对应模块的金标和对比测试全部通过之后做性能优化；每个 PR 必须附上优化前后的基准数据 | 不能在金标未通过时介入；不能改变任何可观察的行为 |
| 评审者（Reviewer） | 每个 PR ≥ 1 | 按第 6 节执行评审；需要时调用对应的专家 agent | 不能评审自己写的代码；不能放行未登记的行为差异 |
| 验证者（Verifier） | 1–2 | 维护并运行 contract-harness；执行隔离、热替换、回退演练；出具阶段门槛报告 | 不能修改被验证的实现 |

推荐给评审使用的 agent 类型：Rust 代码用 `rust-reviewer`；涉及鉴权、文件路径、网络请求、解压、更新器的代码加 `security-reviewer`；TS 用 `typescript-reviewer`；React 用 `react-reviewer`；遇到构建失败时用 `rust-build-resolver` / `react-build-resolver`（只修构建问题，不改逻辑）。

## 2. 工作流（每张任务卡都按这个流程走）

```
领取任务卡 → 读 README 规定的必读文档 + 本卡“输入”中列出的 spec / 契约
  → 在 lanes/<lane>/STATUS.md 中登记“进行中”
  → 建立 worktree 和分支：rr/<lane>-<card>-<topic>（从 rust-refactor 拉出）
  → 先写测试：金标对比测试 / 契约测试 / 单元测试（RED）
  → 实现（GREEN）→ 重构（IMPROVE）
  → 本地执行该卡写明的“验收命令”，把命令和输出原样贴到 STATUS
  → 开 PR，目标分支 rust-refactor；PR 描述中列出：任务卡编号、改动目录、涉及的 DIFF / CCR、验收输出
  → 独立评审者评审 → 修改 → 评审通过
  → 总协调合并（squash）→ STATUS 改为“完成”
```

发现契约不够用时：**停下来**，在 `ccr/` 中提交 CCR，同时在 [blockers.md](blockers.md) 中登记。等契约负责人批准后再继续。不要绕开契约另起炉灶。

发现 Python 的某个行为“看起来像 bug”时：**不要擅自修**。先在 spec 中记下来，再到 [09-diff-registry.md](09-diff-registry.md) 提交待批准的 DIFF 条目；批准前一律按 Python 原有行为实现。

## 3. 红线

带 **[CI]** 标记的条目由 `xtask` 在 CI 中自动检查，违反时 PR 直接失败。

1. **只改本车道负责的路径。** 共享文件（`rust/Cargo.toml`、`rust/Cargo.lock`、`frontend/package.json` 根、`.github/workflows/*`、`contracts/*`、`rust/crates/contracts/*`、`rust/crates/storage-api/*`、`rust/plugins/wit/*`、`frontend/sdk/*`）只能由对应的所有者修改，其他人通过 CCR 或向所有者提需求的方式变更。**[CI]** `xtask check-owners`（以 `.github/CODEOWNERS` 和车道目录表为准）。
2. **模块之间不能互相依赖。** `rust/modules/*` 和 `rust/plugins/*` 只能依赖 `contracts`、`storage-api`、`sdk` 以及 `mt-*` 共享库。**[CI]** `xtask check-deps`。
3. **只有存储层可以写 SQL。** 包含 `rusqlite` 的依赖或 SQL 字符串只能出现在 `services/storaged`、`crates/mt-store`、`services/host`（仅限 runtime.db）。模块需要查询时，调用 `mt-store` 提供的类型化查询函数；新增查询函数需由 D 车道实现。**[CI]** `xtask check-sql`。
4. **不能用进程内全局可变状态保存业务状态。** 禁止用 `static` / `lazy_static` / `OnceCell` 保存可变的业务数据；需要持久化的状态通过 tasks API 写入 runtime.db。纯缓存可以放在模块结构体中（重启丢失也没关系）。**[CI]** `xtask check-globals`（扫描 `static mut`、`Lazy<Mutex|RwLock|DashMap>`，例外需在代码中注明 `// allow-global: <理由>`，并由评审确认）。
5. **外部进程必须通过 `mt-proc` 启动**，出网请求必须通过 `mt-net`，涉及文件路径的操作必须通过 `mt-fs`。**[CI]** 禁止在模块中直接使用 `std::process::Command`、`tokio::process::Command`、`reqwest::Client::new`。
6. 模块 crate 的根文件必须声明 `#![forbid(unsafe_code)]`。确实需要 unsafe 时只能放在 `mt-*` 共享库中，并附上安全论证。**[CI]**
7. **不得修改 `backend/app/**`。** 冻结期例外见第 7 节。**[CI]**：在 `rr/*` 分支上修改 `backend/` 会让 PR 失败。
8. 行为与 Python 不同时，必须先有已批准的 DIFF 编号；契约变更必须先有已批准的 CCR，并在 PR 描述中引用。
9. 面向用户的文案用中文；代码标识符、日志、错误码保留英文。Python 中已有的中文提示文字（更新状态、错误 `detail` 等）**逐字保留**。
10. **禁止**：向 `main` 提交；触发 `.github/workflows/release-tag.yml`；推送 DockerHub 镜像；创建 GitHub Release；修改凭据；打开付费服务。这些操作只能由用户亲自执行或明确授权。
11. **不得编造验证结果。** STATUS 和 PR 中的验证部分必须贴出实际执行的命令和输出原文。没跑过的写“未执行”，跑失败的贴出失败输出。
12. 不提交大文件：夹具媒体一律由 `fixture-gen` 生成；`fixtures/` 下单个文件不超过 1 MB（金标数据库除外，上限 20 MB）。
13. 测试中**不允许访问真实网络**：上游 API 一律使用 `fixtures/upstream/` 中的录制回放。**[CI]**：测试环境变量 `MT_NET_OFFLINE=1`，`mt-net` 在该模式下拒绝所有真实连接。

## 4. 分支、worktree 与合并

- `main`：冻结的 Python 生产分支。只有用户或总协调在用户授权下才能合并 drift 修复。
- `rust-refactor`：集成分支。所有 `rr/*` 分支从这里拉出，也合并回这里。CI 必须保持绿色。
- `rr/<lane>-<card>-<topic>`：每张任务卡一个分支，每个 agent 使用独立的 git worktree。分支每天 rebase 到 `rust-refactor`。
- 合并方式：PR squash 合并，提交信息格式为 `<type>(<lane>/<card>): <描述>`，type 取值 `feat` / `fix` / `refactor` / `test` / `docs` / `chore` / `perf` / `ci`。
- `rust-refactor` 一律不直接推送，只通过 PR 合并。
- 发生合并冲突时，由**后合并的一方**负责解决。冲突出现在共享文件中时，找该文件的所有者解决。

## 5. 完成定义（DoD）

一张任务卡只有同时满足以下全部条件才算完成：

- [ ] 该卡“验收”栏列出的命令全部通过，输出已贴进 STATUS。
- [ ] Rust：`cargo fmt --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test -p <crate>`、`cargo deny check`、`cargo xtask check-all` 全部通过。
- [ ] TS：`npm run build`、`npm run typecheck`、`npm test`（Vitest）、`npm run theme:test` 全部通过。
- [ ] 金标对比和契约对比：差异为零，或者只剩已登记的 DIFF。
- [ ] 新增和修改的逻辑有测试覆盖；纯函数库的行覆盖率 ≥ 90%，模块 ≥ 80%（使用 `cargo llvm-cov`）。
- [ ] 模块类任务卡：`kill -9` 隔离测试通过（[04-hot-swap.md](04-hot-swap.md#7-崩溃隔离验收c9-与-08-中共用)）。
- [ ] 至少一名独立评审者通过；涉及安全的代码需要 `security-reviewer` 通过。
- [ ] 车道 STATUS 已更新；引用的 DIFF / CCR 状态已同步。
- [ ] 如果改动影响架构或流程，`docs/rust-refactor/` 中的相应文档已在同一个 PR 中更新。

## 6. 评审规则

评审者按下列清单逐项检查，并在 PR 评论中给出结论：**通过**、**需修改（附严重级别）**或**阻断**。

1. **行为等价**：对照 spec 和 Python 源码，逐条确认分支、默认值、空值、排序、错误文案是否一致；有差异的必须能找到对应的 DIFF。
   - **JSON TEXT 列的形态必须按端点区分**（A3 实测）：`cast` / `crew` 在 `/api/detail/{id}` 是**已解析数组**，在所有列表接口（movies / favorites / search / recent-watched / review-queue）里是**原始字符串**，而 `/api/folder/specials` 是**空数组**。因此 `mt-store` 的**列表查询必须返回原始 TEXT，只有 detail 查询解码**。统一解码会让每个列表接口偏离 Python，contract-harness 会立刻抓到。
   - 同类陷阱：`progress_percent` 是 **integer**（`int(round(...))`），不是 float；`library_settings.enabled` 与 `movies.pending_review` 是 **0/1 integer**，相邻的其它布尔字段是 `true/false`。
2. **契约**：路由、DTO、错误信封、事件、存储命令是否与 `contracts` 一致；是否有未走 CCR 的改动。
3. **隔离**：是否违反第 3 节红线；是否偷偷依赖了其他模块的内部实现。
4. **安全**：路径穿越、符号链接、SSRF、解压炸弹、命令注入（外部进程参数必须按数组传递，不允许拼接 shell 字符串，updater 生成的脚本除外，且必须经过 `shell_quote`）、日志中是否泄露敏感信息、内部令牌校验、`X-MT-*` 头能否被伪造。
5. **资源**：外部进程是否一定会被回收；流式响应在客户端断开时是否停止读取；事务内是否有网络或外部进程调用；是否存在无界队列或无界缓存。
6. **热替换**：排空方式是否正确；检查点是否幂等；`state_version` 是否需要升级。
7. **测试**：是否先写测试；测试是否在验证行为而不是实现细节；有没有修改金标来迁就实现。

严重级别沿用 `~/.claude/rules` 中的约定：CRITICAL（阻断合并）/ HIGH（合并前应修复）/ MEDIUM / LOW。

## 7. Python 冻结规则

> 1.2.00 移除了 Python 版，冻结期结束，以下只作记录。

- 冻结范围：`backend/app/**`、`backend/tests/**`、`docker/entrypoint.sh`、`Dockerfile` 中与 Python 相关的部分。
- 允许的修改：安全漏洞，或者数据损坏级别的问题；必须由用户或总协调批准。
- 修改流程：在 `main` 上修复（遵循 `CLAUDE.md` 的发布规则）→ 在 [python-drift.md](python-drift.md) 登记（commit、影响范围、受影响的 spec 和金标）→ 对应的 B 车道重新生成 spec 和金标 → 受影响的 E 车道同步修改实现。
- 前端：F 车道的改造在 `rust-refactor` 分支上进行。冻结期间 `main` 上的前端只接受与后端 drift 同步所需的修改，同样登记到 drift 文件。

## 8. 沟通与状态

- 每个车道一份 `lanes/<lane>/STATUS.md`（模板：[lanes/_STATUS_TEMPLATE.md](lanes/_STATUS_TEMPLATE.md)），每完成一个可验证的步骤就更新一次。
- 跨车道的阻塞登记在 [blockers.md](blockers.md)，写清楚阻塞方、被阻塞方、需要什么、期望在什么时间解决。
- 总协调每个波次结束时出具一份门槛报告 `lanes/_gates/<wave>.md`，汇总通过项、未通过项、风险和下一波次的派发计划。
- 所有面向用户的汇报一律使用中文。

## 9. 启动提示词模板

总协调派发任务时，把下面的模板填好后发给对应的 agent。

### 9.1 规格探索者
```
你是 MediaTree Rust 重构的「规格探索者」，任务卡 <B?>：<主题>。
工作目录：<worktree 路径>，分支 rr/spec-<B?>-<topic>。
必读：docs/rust-refactor/README.md、01-findings.md、05-data-compat.md、06-collaboration.md、specs/_TEMPLATE.md。
范围：只读 <列出 Python 文件 / 函数>，以及调用它们的前端代码 <列出>。不得修改 backend/ 和 frontend/ 下的任何源码。
产出：
 1) docs/rust-refactor/specs/<topic>.md（按模板填写：输入、输出、分支表、边界条件、错误文案、Python 证据 file:line、可疑行为清单）；
 2) tools/golden/<topic>.py：在冻结的 Python 上运行（python3.11 -I），生成 fixtures/golden/<topic>/*.json；
 3) 可疑行为在 09-diff-registry.md 中以“待批准”状态登记。
验收：金标脚本重复运行两次，输出 sha256 完全相同；spec 中的每一条规则都附有 file:line 证据。
完成后更新 docs/rust-refactor/lanes/spec/STATUS.md，并贴出实际运行的命令和输出。用中文汇报。
```

### 9.2 实现者
```
你是 MediaTree Rust 重构的「实现者」，任务卡 <C?/D?/E?/F?/G?>：<主题>。
工作目录：<worktree 路径>，分支 rr/<lane>-<card>-<topic>，基于 rust-refactor。
必读：README.md、02-architecture.md、03-contracts.md、05-data-compat.md、06-collaboration.md，以及 specs/<topic>.md。
可修改的目录：<列出>。其他目录一律只读；契约不够用时提交 CCR，并停在该处。
先写测试：金标对比测试 + 契约测试 + 单元测试，确认它们先失败，再开始实现。
必须遵守 06-collaboration.md 第 3 节红线；任何与 Python 不同的行为，都必须有已批准的 DIFF 编号。
验收命令：<从 07-workstreams.md 的任务卡复制>。
完成后：更新 lanes/<lane>/STATUS.md（贴出命令和输出原文），开 PR 到 rust-refactor，并在描述中列出 DIFF / CCR。用中文汇报。
```

### 9.3 评审者
```
你是 MediaTree Rust 重构的「评审者」，评审 PR <链接或分支>（任务卡 <ID>）。你不是这个 PR 的作者。
必读：03-contracts.md、05-data-compat.md、06-collaboration.md 第 3 节和第 6 节、09-diff-registry.md，以及 specs/<topic>.md。
按 06 第 6 节的 7 项清单逐项检查，并对照 Python 源码确认行为等价；必要时调用 rust-reviewer / security-reviewer / typescript-reviewer / react-reviewer。
自己运行验收命令，不采信作者贴出的结果。
输出：逐条问题（严重级别、file:line、原因、建议修改）+ 结论（通过 / 需修改 / 阻断）。用中文。
```

### 9.4 优化者
```
你是 MediaTree Rust 重构的「优化者」，目标：<模块 / 指标>。
前提：该模块的金标和契约对比全部通过（附上 harness 报告链接）。
先用 08-verification.md 中的基准方法测出基线数据，再提出优化方案；每一项优化都必须保持金标和契约对比结果为零差异。
PR 中给出优化前后的数据（同一台机器、同一份夹具、至少运行 5 次，报告中位数和 p95）。不得改变任何可观察的行为。
```

### 9.5 验证者
```
你是 MediaTree Rust 重构的「验证者」，执行 <波次 / 门槛> 验证。
必读：04-hot-swap.md、08-verification.md、09-diff-registry.md。
运行 contract-harness 全量对比，以及隔离、热替换、回退演练；把结果写入 lanes/_gates/<wave>.md：
通过项、失败项（复现步骤、日志）、未登记差异、风险。不得修改实现代码。用中文。
```
