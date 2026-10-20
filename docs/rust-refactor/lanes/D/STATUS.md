# 车道 D · 存储 状态

> 基线 commit：`7975fff6be395f3505728a189ac67b1c86ff1b74`
> 负责目录：`rust/crates/{storage-api,mt-store}`、`rust/services/storaged`
> 典型角色：实现者（需要 database / rust 双重评审）

## 当前任务卡

| 卡 | 内容 | 负责人 | 分支 / worktree | 状态 | 最近更新 |
|---|---|---|---|---|---|
| D1 | 迁移移植（`init_schema` 的幂等 ALTER / CREATE + 错误容忍） | 待指派 | 待建 | 待开始（依赖 C1） | 2026-10-21 |
| D2 | 只读库（`open_readonly`、authorizer、类型化查询、`py_json_dumps`） | 待指派 | 待建 | 待开始（依赖 C1、B6） | 2026-10-21 |
| D3 | storaged（命令分发、批量事务、租约 fencing、snapshot / restore） | 待指派 | 待建 | 待开始（依赖 D1、C3、C2） | 2026-10-21 |

## 进展
- 2026-10-21 A0：基线 commit 确定。D 车道尚未开工。
- 2026-10-21 A0：数据兼容的硬约束已确认（05 §1）：**表结构不变、禁止新增表 / 列 / 索引 / 触发器**，所有新数据写 `runtime.db`。D1 的验收就是“表结构导出与 Python 完全一致”。

## 验证证据（必须贴实际命令与输出原文，不得概括）
```
（D 车道尚未开工，暂无本车道的验收输出）
```

## 依赖的契约版本 / spec
- contracts：`rust/crates/storage-api` 归契约负责人 + D 车道共同所有，命令定义改动需 CCR
- specs：D2 逐条依赖 B6（`database.py` 全部查询函数与排序 / 分页语义）

## 引用的 DIFF / CCR
- D1 实现 DIFF-009（`DELETE FROM movies WHERE media_root=''` 改为一次性迁移并打标记）
- D3 实现 DIFF-007 的存储侧（恢复前暂停写入、校验 `integrity_check`、清理 `-wal` / `-shm`）
- D3 需落实 ADR-006：读直连 + authorizer，写集中；`BEGIN IMMEDIATE` 短事务，**事务内禁止任何网络或外部进程调用**（DIFF-008）

## 阻塞
- D2 被 B6 串住；B6 的结论（收藏 / 已看状态落在 `tags` 还是 `user_data`）也会影响 D3 命令划分，见 `03-contracts.md` §4.2 末段。
- D3 需要 C3 的 sdk 才能起服务，属 W1 依赖链。

## 下一步
- 第 1 批不派发 D 卡（D1 依赖 C1）。计划：C1 完成后立刻派 D1（S 卡，很快）。
- B6 出规格后派 D2；D3 排在 W1。
