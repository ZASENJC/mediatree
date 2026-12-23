# 车道 C · 平台核心 状态

> 基线 commit：`7975fff6be395f3505728a189ac67b1c86ff1b74`
> 负责目录：`rust/Cargo.toml`、`rust/xtask/`、`rust/crates/{contracts,sdk,mt-ipc,mt-proc,mt-net,mt-fs,mt-auth}`、`rust/services/{host,gateway}`
> 典型角色：实现者
> 说明：`rust/crates/contracts` 与 `rust/services/host` 的部分路径同时受契约负责人约束（06 §3 红线 1），改动需走 CCR。

## 当前任务卡

| 卡 | 角色 | 分支 / worktree | 状态 | 备注 |
|---|---|---|---|---|
| C1 | 实现者 | `rr/C1-workspace` | 完成 | 7 个 xtask 真实现 + 负向验证 |
| C2 | 契约负责人 | `rr/C2-contracts-crate` | 进行中 | contracts crate |

> 卡级证据见同目录 `<卡号>.md`（ADR-012）。本文件只作索引与结论，由总协调在合并后维护。

## 进展
- 2026-10-21 A0：基线 commit 确定，C 车道尚未开工。C1 是 W0 里唯一的 C 卡，因为 C2 依赖 A1 / A3，C3 依赖 C1+C2，其余 C 卡全部排在 W1。
- 2026-10-21 A0：`00-decisions.md` ADR-011 已把关键行为基线（Docker 更新安全、清理保护）固化进 commit，C7 / C4 实现时以 `backend/tests/test_docker_update_safety.py` 为对照。

## 验证证据（必须贴实际命令与输出原文，不得概括）
```
（C 车道尚未开工，暂无本车道的验收输出）
```

## 依赖的契约版本 / spec
- contracts：C1 不需要；C2 需要 `contracts/routes.yaml`(A1) + `contracts/openapi.yaml`(A3) + A6 语料
- specs：C 车道主要消费 B8（鉴权、配置、网关行为），C5 的验收标准就是 B8 的请求矩阵

## 引用的 DIFF / CCR
- C4 实现 DIFF-006（config.json 原子写入；读取失败拒绝启动）、DIFF-009（`media_root=''` 一次性迁移）、DIFF-015（`/api/version` 由 host 提供）
- C5 实现 DIFF-003（下载 token）、DIFF-004（未初始化拒绝签发 / 校验 token）、DIFF-013（JSON gzip，**当前待批准，C5 开工前需总协调定稿**）
- C7 需保证能用 Python 签发的 token 校验通过（05 §2）

## 阻塞
- C5 若要在 W1 开工，DIFF-013 必须先从“待批准”变“已批准”，否则按 Python 原行为（不压缩）实现。
- C2 被 A1 / A3 / A6 串住，A1 拖期会直接推后 C2 → C3 → C4/C5 → 整条平台链。

## 下一步
- 第 1 批派发 C1（只依赖 A0，不依赖任何 A 卡），让 workspace 骨架先立起来，否则 W1 的 C 卡无处落地。
- W1 派发 C4a（监管）+ C7（共享库），这两张是 E 车道的前置。
