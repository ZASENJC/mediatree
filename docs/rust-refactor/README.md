# MediaTree Rust 模块化重构 —— 总入口

> **当前处于 W2-0 平台整固阶段。** P0 基线和 P1 演示切片已通过；P2 的目录与用户状态验收尚待完成。生产仍使用 Python。本次复验和未合入工作见 [2026-12-22 独立分支快照](snapshots/2026-12-22/README.md)，历史验收见 [2026-11-28 阶段交接](HANDOFF-2026-11-28.md)，各卡最新状态见 [全局看板](lanes/BOARD.md)。
> 全局视图见[架构地图](../ARCHITECTURE.md)，文档索引见[文档地图](../README.md)，执行顺序见[路线图](../ROADMAP.md)。
> 基线：MediaTree `1.1.01`，commit `7975fff`（`chore: freeze 1.1.01 baseline and add rust refactor plan`，含原工作区的 `scanner.py` / `updater.py` / `config.py` 安全改动，见 [00-decisions.md](00-decisions.md#adr-011-基线-commit-已确定a0-完成)）
> 适用对象：参与本次重构的所有 agent 与工程师。**开工前必须按顺序读完本目录。**

## 这次要做什么

把 `backend/app` 的 Python 后端整体重写为 Rust，并同时把后端和前端都改造成：

- **模块化**：每个业务模块有自己的职责、接口、状态和生命周期，可以独立构建、启停、升级和回退；
- **互不干扰**：一个模块出故障，只影响它自己和明确依赖它的功能；
- **热插拔**：兼容的模块更新不需要重启整个服务，正在进行的播放不会中断。

前端保留 React / TypeScript，改造成“应用壳 + 独立构建的功能包”。

## 已定决策（不再讨论）

| 编号 | 决策 | 详见 |
|---|---|---|
| ADR-001 | 整体切换：Rust 全部完成后用数据库副本做影子对比，再通过一次完整镜像更新切换；过渡期 Python 与 Rust 不同时写正式数据 | [00-decisions.md](00-decisions.md) |
| ADR-002 | 已知缺陷不在 Python 中修复，由 Rust 版修复，并登记到修复差异清单 | [09-diff-registry.md](09-diff-registry.md) |
| ADR-003 | 规划文档放在本目录；Python 后端进入冻结期 | [06-collaboration.md](06-collaboration.md#7-python-冻结规则) |

## 产品负责人从这里开始

不写代码、只负责派发 agent 和拍板的人，直接看 [RUNBOOK.md](RUNBOOK.md)：怎么启动总协调、怎么派发任务卡、怎么转交消息、怎么判断进度是否可信。总协调能自己派发子会话时（ADR-014），你只需按批次批准、回答选择题，流程见 [10-orchestration.md](10-orchestration.md) §8–§9。

## 阅读顺序

| 顺序 | 文件 | 谁必须读 | 内容 |
|---|---|---|---|
| 1 | [00-decisions.md](00-decisions.md) | 所有人 | 决策记录与待决事项 |
| 2 | [01-findings.md](01-findings.md) | 所有人 | 现有代码的事实与缺陷证据 |
| 3 | [02-architecture.md](02-architecture.md) | 所有人 | 目标架构、模块边界、路由归属、降级规则、目录布局 |
| 4 | [03-contracts.md](03-contracts.md) | 实现者、契约负责人、评审者 | 模块清单、IPC、存储命令、事件、WIT、前端 SDK |
| 5 | [04-hot-swap.md](04-hot-swap.md) | host / gateway / 前端壳实现者、验证者 | 热替换状态机、崩溃恢复、更新分档 |
| 6 | [05-data-compat.md](05-data-compat.md) | 所有写存储或缓存的人 | 必须逐字节兼容的数据格式与回退保证 |
| 7 | [06-collaboration.md](06-collaboration.md) | 所有人 | 多 agent 协作规则、红线、分支、完成定义、提示词模板 |
| 8 | [07-workstreams.md](07-workstreams.md) | 所有人（找自己的任务卡） | 车道、波次、任务卡 |
| 9 | [08-verification.md](08-verification.md) | 验证者、评审者、实现者 | 测试体系、对比工具、验收场景 |
| 10 | [09-diff-registry.md](09-diff-registry.md) | 所有人 | 允许的行为差异清单 |
| 11 | [10-orchestration.md](10-orchestration.md) | 总协调；所有子会话读 §2.3、§3、§7 | 自动编排：子会话参数、流水线（探索 → 重构 → 优化 → 评审 → 合并）、简报模板、事件循环、评审十步法 |
| 12 | [11-w2-plan.md](11-w2-plan.md) | 所有人（W2 期间找自己的卡） | W2 整固卡、批次、可写路径、需用户拍板的事、审计证据 |
| 13 | [12-optimization.md](12-optimization.md) | 实现者、优化者、评审者 | 优化登记表：结构类（复制前先修）、性能类（测量后再做）、流程类 |

模板与登记文件：

- [lanes/BOARD.md](lanes/BOARD.md)：全局看板（W2 起唯一的状态表，只由总协调维护）
- [lanes/_CARD_TEMPLATE.md](lanes/_CARD_TEMPLATE.md) / [lanes/_REVIEW_TEMPLATE.md](lanes/_REVIEW_TEMPLATE.md)：卡级文件与评审文件模板
- [lanes/_orchestrator/LOG.md](lanes/_orchestrator/LOG.md)：编排日志
- [specs/_TEMPLATE.md](specs/_TEMPLATE.md)：规格提取文档模板（规格探索者使用）
- [lanes/_STATUS_TEMPLATE.md](lanes/_STATUS_TEMPLATE.md)：车道状态模板（每个车道一份）
- [ccr/_TEMPLATE.md](ccr/_TEMPLATE.md)：契约变更请求模板
- [python-drift.md](python-drift.md)：冻结期对 Python 的例外修改登记
- [blockers.md](blockers.md)：跨车道阻塞登记

## 角色入口

| 角色 | 先读 | 然后 |
|---|---|---|
| 总协调 | 全部 | 按 [07-workstreams.md](07-workstreams.md) 派发任务卡，维护 [00-decisions.md](00-decisions.md) |
| 契约负责人 | 02、03、05 | 负责 C2 / A3 / F2，审批 `ccr/` |
| 规格探索者 | 01、05、specs 模板 | 领取 B 车道任务卡，只读 Python，产出 `specs/*.md` 和金标 |
| 实现者 | 02、03、06、自己的 spec | 领取 C / D / E / F / G 车道任务卡 |
| 优化者 | 08 | 只在对应模块金标全绿后介入 |
| 评审者 | 03、05、06、09 | 按 [06-collaboration.md](06-collaboration.md#6-评审规则) 执行 |
| 验证者 | 04、08 | 运行对比工具、隔离与热替换演练 |

## 术语

| 术语 | 含义 |
|---|---|
| 模块（module） | 一个独立的 Rust 原生业务进程，例如 `mod-catalog` |
| 插件（plugin） | 一个 Wasm Component，例如 `plugin-tmdb`，由 `plugin-runner` 进程承载 |
| 功能包（feature） | 一个独立构建的前端 ESM 包，例如 `feature-home` |
| 代次（generation） | 同一模块某次启动的实例编号；热替换就是把路由从旧代次切到新代次 |
| 车道（lane） | 一组由同一 agent 或小组负责的任务与目录 |
| 任务卡 | [07-workstreams.md](07-workstreams.md) 中带编号的任务，例如 `E1` |
| 金标（golden） | 用冻结的 Python 版本跑出来的期望输出，Rust 必须与它一致 |
| DIFF | 经批准的行为差异，登记在 [09-diff-registry.md](09-diff-registry.md) |
| CCR | 契约变更请求，放在 `ccr/` |
| ADR | 架构决策记录，放在 [00-decisions.md](00-decisions.md) |

## 与已有材料的关系

- [rust-migration-assessment](../archive/rust-migration-assessment.md) 是早期可行性评估，仅作背景材料。其中与本目录冲突的部分（插件方案 A、使用 sqlx、“读接口 diff <2%”门槛、PyO3 折中等）**以本目录为准**。
- `~/Downloads/PLAN.md`（用户提供的原规划）的方向被本目录吸收并细化；优化点见 [00-decisions.md](00-decisions.md#对原规划的优化)。
- `CLAUDE.md` / `AGENTS.md` 仍然描述当前 Python 架构。切换完成前，它们对 `backend/app` 的描述继续有效；切换时由 G7 任务卡统一改写。
