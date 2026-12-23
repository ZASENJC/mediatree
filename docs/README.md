# 文档地图

> 更新：2026-12-23。新增、移动或废弃文档时同步改本页。

## 1. 从哪里读起

| 你要做的事 | 先读 |
|---|---|
| 部署或使用 MediaTree | [文档站](https://zasenjc.github.io/mediatree/)，源文件在 `docs-site/` |
| 了解项目现状和方向 | [架构地图](ARCHITECTURE.md) → [路线图](ROADMAP.md) |
| 搭开发环境、跑测试 | [CONTRIBUTING](../CONTRIBUTING.md) |
| 改生产版（Python） | [CLAUDE.md](../CLAUDE.md)，注意冻结规则 |
| 参与 Rust 重构 | [重构总入口](rust-refactor/README.md)，按其中的顺序读 |
| 批准、派发、拍板 | [路线图 §3](ROADMAP.md)、[RUNBOOK](rust-refactor/RUNBOOK.md)、[看板](rust-refactor/lanes/BOARD.md) |

## 2. 同一件事以谁为准

| 主题 | 唯一依据 | 说明 |
|---|---|---|
| 决策 | [00-decisions](rust-refactor/00-decisions.md) | 推翻要新增 ADR |
| 当前进度 | [看板](rust-refactor/lanes/BOARD.md) | 各车道 `STATUS.md` 自 W2 起冻结，只作历史 |
| 执行顺序 | [ROADMAP](ROADMAP.md) | 2026-12-22 批准；[11-w2-plan](rust-refactor/11-w2-plan.md) 提供卡片细节 |
| 任务卡定义 | [07-workstreams](rust-refactor/07-workstreams.md) | 与 11 冲突时以 11 为准，顺序以 ROADMAP 为准 |
| 接口 | `contracts/` 下的机器可读文件 | [03-contracts](rust-refactor/03-contracts.md) 是说明，改动须先有 CCR |
| 与 Python 不同的行为 | [09-diff-registry](rust-refactor/09-diff-registry.md) + `contracts/diff-rules.yaml` | 未登记即视为缺陷 |
| 生产版架构与发布规则 | [CLAUDE.md](../CLAUDE.md)、[AGENTS.md](../AGENTS.md) | 切换时换成 [cutover/](rust-refactor/cutover/) 里的同名文件 |
| 部署、配置、升级、API | `docs-site/guide/`、`docs-site/reference/` | 已按 Rust 版改写，切换时发布；中文为准，英文、日文随之更新 |
| 主题开发、插件开发 | `docs-site/development/` | 只有中文 |

## 3. 重构文档 `docs/rust-refactor/`

| 类别 | 文件 | 性质 |
|---|---|---|
| 规划 | `00`–`05` 决策、现状、架构、契约、热替换、数据兼容 | 现行规则 |
| 协作 | `06` 协作规则、`08` 验证、`10` 编排、`RUNBOOK` | 现行规则 |
| 计划 | `07` 任务卡、`11` W2 计划、`12` 优化登记 | 现行 |
| 登记 | `09` 差异、`ccr/`（契约变更）、`blockers`、`python-drift` | 持续追加 |
| 规格 | `specs/`（13 份） | 从冻结 Python 提取，实现与验收的依据 |
| 证据 | `lanes/<车道>/<卡>.md` 与 `.review.md` | 每张卡的记录，只追加 |
| 切换 | [cutover/CLAUDE.md](rust-refactor/cutover/CLAUDE.md)、[cutover/AGENTS.md](rust-refactor/cutover/AGENTS.md) | 切换时替换根目录两份的草稿，替换前的核对项写在文件开头 |
| 门槛 | `lanes/_gates/` | P0、P1 已通过，P2–P6 待验 |
| 日志 | `lanes/_orchestrator/` | 编排日志与产品决策单 |
| 交接 | [HANDOFF-2026-11-28](rust-refactor/HANDOFF-2026-11-28.md)、[snapshots/2026-12-22](rust-refactor/snapshots/2026-12-22/README.md) | 时点记录；快照内含两份未合入的补丁，**勿删** |

规格与对应的实现：

| 规格 | 供谁使用 |
|---|---|
| `naming`、`scan` | E3、E4、E5 |
| `metadata-orchestration`、`metadata-merge`、`metadata-manual` | D3c/d、E10、E11 |
| `tmdb`、`bangumi-javdb` | E7、E8、E9 |
| `catalog-queries` | E1、E2 |
| `playback-subtitles` | E12、E13、E14 |
| `auth-gateway` | C5、C15、FX-1 |
| `backup`、`updater-delivery` | E15、E16、G2、G3 |
| `frontend-inventory` | F 车道 |

## 4. 其他文档

| 位置 | 内容 | 状态 |
|---|---|---|
| `docs-site/`、`README.md`、`README_en.md` | 用户与开发者文档，中 / 英 / 日（README 没有日文） | 写的是 Rust 版；文档站由 `docs-pages.yml` 发布，切换前不要发布 |
| `docs/archive/` | 已完成或被取代的规划 | 历史，见[目录](archive/README.md) |
| `backend/docs/tmdb-integration-plan.md` | TMDB 接入规划 | 历史；`backend/` 冻结，留在原处 |
| `rust/README.md`、`frontend/README.md` 及各 crate / 包内 README | 就近说明 | 现行，随代码更新 |
| `CHANGELOG.md`、`CHANGELOG_zh-CN.md` | 版本历史 | 随发布更新 |

## 5. 维护约定

- 新文档先看 §2：主题已有唯一依据的，改那一份，不要另写。
- 只对某个时点成立的内容（盘点、交接）写明日期和 commit，写完不再改；最新状态放看板。
- 规划完成或被取代后移入 `docs/archive/`，并在其目录里写明被什么取代。
- 文档里不写某台机器的绝对路径；机器相关的内容放 [CONTRIBUTING](../CONTRIBUTING.md)。
