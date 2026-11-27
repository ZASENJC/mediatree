# 编排日志

> 每次派发、合并、退回、升级给用户、自查各一行，只追加不改写（10 §7）。
> 格式：`<日期> <事件> <卡 / 子会话> <要点>（<证据位置>）`

| 日期 | 事件 | 卡 / 子会话 | 要点 |
|---|---|---|---|
| 2026-11-27 | 审计 | — | `rust-refactor`@`00f6847` 全量本地检查：fmt / clippy / xtask 通过；`cargo deny` advisories 失败（19 vulnerability、1 unsound、1 yanked）；host `supervision` 测试 3 次中 1 次失败。证据：`11-w2-plan.md` §6.1 |
| 2026-11-27 | 审计 | — | 规划文档与仓库不一致：车道 STATUS 停在 W0 初期；`rust/Cargo.toml` 与占位 README 卡号 12 处错位；README 状态行过时；CCR-005 未回写 03 §2；OPEN-3/4 截止卡号用旧编号；P1 报告旧结论未标取代；07 W2 行漏 E16；C6、B3b、B3c 未做；23 条 DIFF 待批准。处理：R1 卡（`11-w2-plan.md` §2.1） |
| 2026-11-27 | 审计 | — | 代码层：启动代码 4 份重复、catalog / gateway 无日志 subscriber、catalog 写路径阻塞 I/O、plugin-runner 绕过 mt-net、红线 5/7/13 无检查、`workspace.dependencies` 未使用。处理：`12-optimization.md` O-01…O-11 |
| 2026-11-27 | 规划 | — | 新增 `10-orchestration.md`、`11-w2-plan.md`、`12-optimization.md`、`lanes/BOARD.md`、`lanes/_CARD_TEMPLATE.md`、`lanes/_REVIEW_TEMPLATE.md`、ADR-014/015/016（均为“提议”），待用户批准 |
| 2026-11-27 | 评审 | 规划文档 | 独立评审（只读子代理）：1 CRITICAL（规划未提交，子会话 worktree 看不到）、5 HIGH（合并步骤会抹掉未提交改动且 `git commit` 无 `-m`；storaged 缺 `metadata.*`/`artwork.*` 写命令且无卡承接；F4/F5 验收依赖晚排的 Playwright 与 E15；ADR-014 未写明取代 06 哪些条目）、11 MEDIUM、3 LOW。已全部修正：10 §2.3/§3.0/§3.1/§3.5/§4.2/§4.4/§4.5/§5.5/§6.2/§6.4；11 新增 D3c/D3d、F5 拆 a/b、补前置与路径；ADR-014/015/016 补取代条目、`frontend/sdk/*`、覆盖率处理；12 与 BOARD 改正数字。未采纳 1 条：评审建议把 `SendMessage` 改为 `send_message`，但桌面版规定给子会话发后续消息用 `SendMessage` + `local_…` id，保留原写法并补充说明 |
