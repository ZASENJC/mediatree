# 车道 B · 规格提取 状态

> 基线 commit：`7975fff6be395f3505728a189ac67b1c86ff1b74`
> 负责目录：`docs/rust-refactor/specs/`、`tools/golden/`、`fixtures/golden/`
> 典型角色：规格探索者（**只读** Python / 前端源码，不得修改 `backend/`、`frontend/`）
> 统一验收：金标脚本用 `python3.11 -I` 跑两次 sha256 一致；每条规则附 `file:line`；可疑行为以“待批准”登记到 `09-diff-registry.md`

## 当前任务卡

| 卡 | 角色 | 分支 / worktree | 状态 | 备注 |
|---|---|---|---|---|
| B1 | 规格探索者 | `rr/B-B1-naming` | 完成 | 477 样本；5 处 lookaround 有反证 |
| B2 | 规格探索者 | `rr/B-B2-scan-spec` | 完成 | 23 函数 / 124 处 file:line；清理 21 场景 |
| B6 | 规格探索者 | `rr/B-B6-catalog-queries` | 完成 | 三个悬案结论；14 条 DIFF |
| B11 | 规格探索者 | `rr/B-B11-frontend-inventory` | 完成 | 推翻 CLAUDE.md 的 sortOptions 误判 |
| B3a | 规格探索者 | `rr/B3a-metadata-orchestration` | 进行中 | 元数据编排 |
| B4 | 规格探索者 | `rr/B4-tmdb-spec` | 进行中 | TMDB 数据源 |
| B5 | 规格探索者 | `rr/B5-bangumi-javdb` | 进行中 | Bangumi / Javdatabase |
| B7 | 规格探索者 | `rr/B7-playback-subtitles` | 进行中 | 播放 / 探测 / 字幕 |
| B8 | 规格探索者 | `rr/B8-auth-gateway` | 排队中 | 待并发名额 |
| B9 | 规格探索者 | `rr/B9-updater-delivery` | 进行中 | 更新器与交付 |
| B10 | 规格探索者 | `rr/B10-backup-spec` | 排队中 | 待并发名额 |

> 卡级证据见同目录 `<卡号>.md`（ADR-012）。本文件只作索引与结论，由总协调在合并后维护。

## 进展
- 2026-10-21 A0：基线 commit `7975fff` 确定。**B 车道所有 spec 与金标必须在 `MANIFEST.json` 中写入该 commit**；`01-findings.md` 的行号以该 commit 为准。
- 2026-10-21 A0：确认 `01-findings.md` §0 的原“P0 前置条件”（基线未定、不得生成金标）已解除，可以开工。

## 验证证据（必须贴实际命令与输出原文，不得概括）
```
（B 车道尚未开工，暂无本车道的验收输出）

基线事实（A0 提供，供 B 车道对照）：
$ cd backend && PYTHONPATH=. python3.11 -m unittest discover -s tests -p 'test_*.py'
Ran 368 tests in 17.849s
OK
```

## 依赖的契约版本 / spec
- contracts：B 车道**消费** A 车道的契约，不产出契约
- 应交出的 spec：`specs/naming.md`(B1)、`specs/scan.md`(B2)、`specs/metadata.md`(B3)、`specs/tmdb.md`(B4)、`specs/bangumi-javdb.md`(B5)、`specs/catalog-queries.md`(B6)、`specs/playback-subtitles.md`(B7)、`specs/auth-config-gateway.md`(B8)、`specs/updater.md`(B9)、`specs/backup.md`(B10)、`specs/frontend-inventory.md`(B11)

## 引用的 DIFF / CCR
- B1 需处理 lookaround 正则改写。**已核实实际数量**：`anime_naming.py` 有 29 处正则、`title_match.py` 有 45 处；`title_match.py` 有 5 行含 lookaround（`(?=` 2、`(?!` 3、`(?<` 3，按出现次数计 8）。全 `backend/app` 范围 lookaround 共 15 处，分布在 `title_match.py`、`subtitles.py`、`tmdb.py`（后两者归 B7 / B4）。改写方案若无法等价，需立 CCR 或新增 ADR（ADR-004 已禁止 `fancy-regex`）。
  - 文档差异提示：`07-workstreams.md` B1 行写的是“10 处 lookaround”，与实测的 5 行 / 8 次 / 全库 15 处不一致。以实测为准，A0 未擅自改 07（属规划文档，改动应走 CCR 或由总协调确认）。B1 agent 应在 spec 中记录这个差异。
- B6 需对 `03-contracts.md` §4.2 末尾的悬案给出结论：收藏 / 已看状态存在 `tags`（`favorite` / `watched`）还是 `user_data`（`is_favorite` / `played`）。**这个结论会决定 `favorite` / `played` 写入命令归 catalog 还是 user-state，E1 / E2 在它出来前不得开工相关写入**
- B7 需对 F-13（字体上传保存为临时文件名）给出建议，对应 DIFF-016 目前为“待批准”
- B9 需覆盖 `backend/tests/test_docker_update_safety.py` 的全部用例（该文件已在基线提交中入库）

## 阻塞
- 无。原 blocker #1（基线未定）已解决。
- 注意：B 车道全部卡都是只读，彼此不冲突，但**同一模块的规格探索者与实现者不能是同一个 agent**（06 §1）。派发 E 卡时要避开对应的 B 卡 agent。

## 下一步
- 用户开启 B1、B6、B11 三个会话（提示词已由总协调给出，worktree 已就绪）。这三张卡分别喂给 E3、D2/E1、F1，是 W0 里最关键的三条规格。
- B11 完成后 F1 才能开工；B6 完成后 D2 与 E1 才能开工。
- B2 需要等 A4 的夹具清单，建议第 2 批派发。
