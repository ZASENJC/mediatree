# 车道 G · 交付与切换 状态

> 基线 commit：`7975fff6be395f3505728a189ac67b1c86ff1b74`
> 负责目录：`Dockerfile.rust`（切换时改名为 `Dockerfile`）、`docker/`、`scripts/`、`.github/workflows/`、根目录文档
> 典型角色：实现者 + 总协调
> **红线 10**：本车道可以**修改** release workflow 文件，但任何人**不得触发**它、不得推 DockerHub 镜像、不得创建 GitHub Release——这些只能由用户亲自执行或明确书面授权。

## 当前任务卡

| 卡 | 内容 | 依赖 | 负责人 | 状态 | 规模 |
|---|---|---|---|---|---|
| G1 | Rust 多架构 Dockerfile（cargo-chef、amd64/arm64、保留构建参数与运行约定） | C*、E* | 待指派 | 待开始（W3） | M |
| G2 | host 担任 entrypoint（应用包选择规则、旧 Python 包回退） | C4 | 待指派 | 待开始（W3） | S |
| G3 | 应用包构建 / 签名 / 发布适配（`base_api: 2`、ed25519、`release-tag.yml` 仅改文件不触发） | G1、E16 | 待指派 | 待开始（W3） | M |
| G4 | CI（Rust fmt/clippy/test/deny/xtask + 前端 + harness 冒烟） | C1、F7、A10 | 待指派 | 待开始（W3） | S |
| G5 | 影子对比（生产库副本 + 脱敏请求回放，≥ 2 周） | 全部 E、F | 待指派 | 待开始（W3） | M |
| G6 | 切换演练（Python 1.1.x → Rust 1.2.00 → 回退 Python，核对三表哈希） | G1、G2、G3 | 待指派 | 待开始（W3） | M |
| G7 | 文档同步（改写 CLAUDE.md / AGENTS.md / README* / CHANGELOG*，移除 `backend/`） | G6 | 待指派 | 待开始（W3） | S |

## 进展
- 2026-10-21 A0：基线 commit 确定。G 车道全部在 W3，W0 不派发。
- 2026-10-21 A0（交付纪律，适用于整个重构期）：
  - 不推送、不发布、不触发 `.github/workflows/release-tag.yml`、不推 DockerHub 镜像。
  - 基线提交 `7975fff` 只在本地，`main` 领先 `origin/main` 一个提交。
  - 版本号仍是 `1.1.01`，**未改 VERSION、未创建 GitHub Release**。切换版本号按 OPEN-1 在 G3 前定稿（建议 `1.2.00`）。

## 验证证据（必须贴实际命令与输出原文，不得概括）
```
（G 车道尚未开工，暂无本车道的验收输出）

基线事实（A0 提供）：
$ git log --oneline -1
7975fff chore: freeze 1.1.01 baseline and add rust refactor plan
$ git rev-parse --abbrev-ref --symbolic-full-name @{u}
origin/main      （本地领先 1 个提交，未推送）
```

## 依赖的契约版本 / spec
- contracts：G3 的 `manifest.json` 结构依赖 C2 产出的 `contracts/manifest.schema.json`
- specs：G3 依赖 B9（更新器与交付）；G2 依赖 `05-data-compat.md` §7

## 引用的 DIFF / CCR
- G3 涉及 ed25519 签名与 `base_api: 2`，属破坏性契约变更，必须走 CCR 并由总协调批准
- G6 必须验证 `05 §8` 的六条回退保证全部成立
- G7 要把 `docs/rust-refactor/` 状态改为“已完成”，并处理 `README.md` / `AGENTS.md` 里“Until cutover, the rest of this file keeps describing the live Python backend”的措辞

## 阻塞
- 无（尚未开工）。
- 提前提示：G3 / G6 需要用户本机执行或明确授权才能触碰 release 与 DockerHub；届时由总协调出逐步清单交用户执行（RUNBOOK §10）。

## 下一步
- W0 不派 G 卡。
- 建议在 W1 末尾先让 G4（CI）开工，让 `rust-refactor` 分支的 CI 尽早全绿，而不是拖到 W3。
