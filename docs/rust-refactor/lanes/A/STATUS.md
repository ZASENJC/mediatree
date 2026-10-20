# 车道 A · 契约基线 状态

> 基线 commit：`7975fff6be395f3505728a189ac67b1c86ff1b74`（`main`，`rust-refactor` 从该 commit 拉出）
> 负责目录：`contracts/`、`fixtures/`、`tools/golden/`（与 B 车道共用）、`rust/tools/contract-harness/`、`rust/tools/fixture-gen/`
> 典型角色：契约负责人 + 验证者

## 当前任务卡

| 卡 | 负责人 | 分支 / worktree | 状态（待开始 / 进行中 / 评审中 / 完成 / 阻塞） | 最近更新 |
|---|---|---|---|---|
| A0 | 总协调 | `rust-refactor`（主工作区） | 完成 | 2026-10-21 |
| A1 | 待指派（契约负责人） | `rr/A-A1-routes` / `/Volumes/STU/Code/mediatree-wt/A1` | 待开始 | 2026-10-21 |
| A2 | 待指派 | 待建 | 待开始（依赖 A1） | 2026-10-21 |
| A3 | 待指派 | 待建 | 待开始（依赖 A1、A6） | 2026-10-21 |
| A4 | 待指派（验证者） | `rr/A-A4-fixture-gen` / `/Volumes/STU/Code/mediatree-wt/A4` | 待开始 | 2026-10-21 |
| A5 | 待指派 | 待建 | 待开始（依赖 A4、A7） | 2026-10-21 |
| A6 | 待指派（契约负责人） | 待建 | 待开始（依赖 A1、A5） | 2026-10-21 |
| A7 | 待指派（验证者） | `rr/A-A7-upstream-capture` / `/Volumes/STU/Code/mediatree-wt/A7` | 待开始 | 2026-10-21 |
| A8 | 待指派 | 待建 | 待开始（依赖 A4） | 2026-10-21 |
| A9 | 待指派（契约负责人） | 待建 | 待开始（依赖 A1） | 2026-10-21 |
| A10 | 待指派 | 待建 | 待开始（依赖 A6、A9） | 2026-10-21 |

## 进展
- 2026-10-21 A0：用户批准基线方案 B，基线提交 `7975fff` 落到 `main`（31 个文件）；`rust-refactor` 从该 commit 创建；ADR-011 记录基线；`blockers.md` 第 1 条改为“已解决”。
- 2026-10-21 A0：基线测试在 `7975fff` 上跑通（368 tests / OK），`compileall` 通过。
- 2026-10-21 A0：`git worktree` 建立在 `/Volumes/STU/Code/mediatree-wt/{A1,A4,A7,B1,B6,B11}`，分支从 `rust-refactor` 拉出。**第一张真正动代码的提交尚未产生**，所以 `rust-refactor` 与基线 commit 仍相同。

## 验证证据（必须贴实际命令与输出原文，不得概括）
```
$ cd backend && PYTHONPATH=. python3.11 -m unittest discover -s tests -p 'test_*.py'
----------------------------------------------------------------------
Ran 368 tests in 17.849s

OK

$ python3.11 -m compileall -q backend/app
（无输出，exit 0）
```
以上为 A0 产出的基线证据；A1–A10 各自开工后按卡追加。

## 依赖的契约版本 / spec
- contracts：尚未产出（A1 生成 `contracts/routes.yaml` 后升为 v0.1.0）
- specs：A4 需要等 B1（命名）、B2（扫描）出规格后才能定夹具覆盖面

## 引用的 DIFF / CCR
- 无（A 车道目前只登记和读取 DIFF，不新增）

## 阻塞
- 无。A0 已解除原 blocker #1。

## 下一步
- 派发 A1（路由清单）。注意 A2 / A3 / A6 / A9 / A10 全部串在 A1 后面，A1 是关键路径第一环。
- 派发 A4（夹具媒体生成器）。A4 不依赖 A1，可与 A1 并行；但它需要先看到 B1 的命名金标输入清单，A4 agent 应在 STATUS 里说明它用了哪些文件类型清单。
- A7 可与 A1、A4 并行（只依赖 A0）。
- A5 需要 A4 + A7 都完成，最早进第 2 批。
