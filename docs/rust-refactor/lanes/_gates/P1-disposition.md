# P1 门槛 · 总协调处置意见

- 日期：2026-10-22
- 依据：本目录 [P1.md](P1.md)（验证者 C9 出具，结论为**不通过**）
- 处置结论：**有条件通过**
- 处置人：总协调（同时兼任契约负责人）

> 本文**不修改** `P1.md`。验证者的结论保持原样：**不通过**。
> 那份报告的最后一句是"本报告不把任何一条改写成'有条件通过'"，这一点必须被尊重——它是验证者独立性的证据。本文是**总协调在验证结论之上做的经营决策**，两者的区别是刻意的：验证者回答"系统现在满不满足门槛"，总协调回答"我们要不要带着这个状态往前走"。

## 1. 我核实了什么

四条阻断缺陷我逐条独立验证，全部属实：

| # | 缺陷 | 我的验证 |
|---|---|---|
| 1 | `Supervisor::declare` 无生产调用方 | `services/host/src/main.rs` 内无 `declare` / `discover` 调用 |
| 2 | gateway / storaged / catalog / plugin-runner 无 `[[bin]]` | 逐个 crate 检查 `Cargo.toml`，只有 `services/host` 有 |
| 3 | catalog 声明 13 条，契约 29 条 | `READ_ROUTES: [ReadRoute; 13]`；`routes.yaml` 里 owner=catalog 共 29 行 |
| 4 | 熔断器不粘 | `supervisor.rs:1106` 无条件 `schedule_restart`；`apply_command:832` 对 `Command::Enable` 执行 `failures.reset()` |

另外两条也确认：`mt-fs` 解包写 `0o644` 且从不 `set_permissions`；`record_ready_probe` 有定义但无 2 秒探针循环。

## 2. 为什么判"有条件通过"而不是"返工"

判据是**缺陷的性质**，不是缺陷的数量：

| 缺陷 | 性质 | 归属 |
|---|---|---|
| 1 host 不发现模块 | **接线未完成**——能力已实现（`declare`/`record_ready_probe`/`record_exit` 都在），只差调用方 | C4b |
| 2 缺 `[[bin]]` | **打包未完成**——各 crate 的核心实现都在，只差 `main.rs` | C4b |
| 3 catalog 缺 16 条路由 | **功能未完成**——这是 E1b 的正常进度，不是缺陷 | E1b |
| 4 熔断器不粘 | **语义混淆**——`Enable` 同时承担"自动重试"与"操作员启用" | C4b |

**没有一条是设计错误。** 三条是接线（C4b，已派出），一条是排期中的功能（E1b，W2）。

若把第 3 条当作"必须先在 W1 完成"的缺陷，则 P1 的语义会变成"要求 catalog 全部 29 条路由完成"，而 P1 的定义是"**垂直切片可以演示**"——验证的是架构能不能跑通，不是业务完整度。用前者当门槛，会让 W2 的全部工作（E1b 在里面）变成 W1 的前置，门槛失去"尽早发现架构问题"的作用。

## 3. 条件（P2 之前必须全部满足）

| 条件 | 负责卡 | 验收方式 |
|---|---|---|
| host 发现 `data/modules/*/module.json` 并 `declare`，按清单启动子进程 | C4b | `ps --ppid <host>` 非空；`/api/modules` 列出模块 |
| 2 秒探针循环；连续 3 次失败 → `degraded`，恢复 → `ready` | C4b | 状态转移测试 |
| 四个 crate 有 `[[bin]]`，支持 03 §3.1 的全部环境变量 | C4b | 各自独立启动并响应 `/internal/health` |
| `disabled` 粘住：60 秒后仍 `disabled`，仅操作员 `Enable` 可恢复 | C4b | kill 5 次后等待 60 秒断言仍 `disabled` |
| `mt-fs` 解包按 tar header 恢复模式位 | C4b | 可执行文件包的权限断言 |
| `hot_swaps` 落库 | C4b | 热替换后查 `runtime.db` |
| catalog 29 条路由全齐，`check_routes` 双向通过 | **E1b** | 重跑 `demo-p1` 场景 ②、③ |

## 4. 重评方式

**不需要新的验证会话。** C9 已经把 `rust/tools/demo-p1` 做成可重复执行的（六个场景 + 自清理），并且指出了哪四条断言应该自动转绿：

> 1.2 / 1.3 / 3.2b / 3.4 应当自动转绿；若没转绿说明接线与 demo 假设不一致，需在 C4a 里对齐。

C4b 与 E1b 落地后，重跑：

```bash
PATH="$HOME/.cargo/bin:$PATH" cargo run -p demo-p1 -- run --scenario all --out <dir>
```

断言数从 26/30 变成 30/30 即视为 P1 通过。若某条仍红，按 C9 的判断去对齐接线，而不是改 demo。

## 5. 我承担的风险

- **W2 会在这个状态下开始**：若接线缺陷另有更深原因（例如 `mt-proc` 的流式限制导致 host 无法聚合日志），会在 W2 中段暴露，返工成本高于现在。
- **第 3 条意味着"catalog 热替换"这个 P1 核心承诺在 W1 结束时未被真实验证**。C8 的热替换引擎本身是可用的（它正确拒绝了不合规的清单），但"替换后请求零失败"这条只在 demo 的合成模块上验证过。
- 减缓措施：C4b 与 E1b 都排进 W2 第一优先；`demo-p1` 保持可重复执行，P2 门槛以它的 30/30 为硬条件。

## 6. 一条必须传下去的技术结论

C9 发现的测量陷阱，我建议写进 `08-verification.md §5`：

**`mt-auth` 的 Basic 校验每请求跑 100,000 次 PBKDF2，实测 1.23 s/请求；同一路由 Bearer 是 0.8 ms。**

用 Basic 做压测测的是 KDF 不是平台——C9 第一版的 p99 是 5000 ms，正是这个原因。P2 之后的每一张性能卡都会踩，然后得出"Rust 比 Python 慢三个数量级"的错误结论。
