# 车道 E · 业务模块 状态

> 基线 commit：`7975fff6be395f3505728a189ac67b1c86ff1b74`
> 负责目录：`rust/modules/<id>/`、`rust/plugins/<name>/`、`rust/services/plugin-runner`、`rust/crates/{mt-naming,mt-localmeta}`
> 典型角色：每个模块一名实现者
> 硬性要求：每个模块都必须附 kill 测试与热替换测试（06 §5 + 04 §7）

## 当前任务卡

| 卡 | 模块 | 依赖 | spec | 负责人 | 状态 | 规模 |
|---|---|---|---|---|---|---|
| E1 | catalog（a 读 / b 写 / c 库设置与密码） | C3、D2、D3、B6 | B6 | 待指派 | 待开始（W1 只做读路径） | XL |
| E2 | user-state | D3、B6 | B6 | 待指派 | 待开始 | M |
| E3 | mt-naming + mt-localmeta | C1、B1、B2 | B1、B2 | 待指派 | 待开始 | L |
| E4 | scan | E3、D3、C6 | B2 | 待指派 | 待开始 | L |
| E5 | watcher | C6、E4 | B2 | 待指派 | 待开始 | M |
| E6 | plugin-runner + WIT 宿主 | C3、C7、C2 | 03 §8 | 待指派 | 待开始 | L |
| E7 | plugin-tmdb | E6、B4 | B4 | 待指派 | 待开始 | XL |
| E8 | plugin-bangumi | E6、B5 | B5 | 待指派 | 待开始 | M |
| E9 | plugin-javdatabase | E6、B5 | B5 | 待指派 | 待开始 | M |
| E10 | metadata（a 编排 / b 手动与应用 / c 插件管理 / d TMDB 透传） | E6、D3、C6、B3 | B3 | 待指派 | 待开始 | XL |
| E11 | artwork | D3、C7、B2、B3 | B2 / B3 | 待指派 | 待开始 | L |
| E12 | media-probe | C7、B7 | B7 | 待指派 | 待开始 | S |
| E13 | playback | C7、E12、B7 | B7 | 待指派 | 待开始 | L |
| E14 | subtitles | C7、E12、B7 | B7 | 待指派 | 待开始 | L |
| E15 | backup | D3、C6、B10 | B10 | 待指派 | 待开始 | M |
| E16 | updater（a 版本与基线 / b 应用包 / c Docker 回放） | C8、B9 | B9 | 待指派 | 待开始 | XL |

## 进展
- 2026-10-21 A0：基线 commit 确定。E 车道全部排在 W1 / W2，W0 不派发 E 卡。
- 2026-10-21 A0：`backend/tests/test_docker_update_safety.py` 已随基线入库，E16 的全部用例要改写为 Rust 表驱动测试并通过。
- 2026-10-21 A0：`scanner.py` 的清理保护与 `updater.py` 的镜像回放保真已随时间进入基线 commit，E4 / E16 的行为基线以 `7975fff` 为准。

## 验证证据（必须贴实际命令与输出原文，不得概括）
```
（E 车道尚未开工，暂无本车道的验收输出）
```

## 依赖的契约版本 / spec
- contracts：E 卡消费 A 车道的 `routes.yaml` / `openapi.yaml`；插件接口消费 `rust/plugins/wit`（契约负责人所有）
- specs：E1/E2 ← B6；E3/E4/E5/E11 ← B2；E7 ← B4；E8/E9 ← B5；E10 ← B3；E12/E13/E14 ← B7；E15 ← B10；E16 ← B9

## 引用的 DIFF / CCR
- E3：不使用 `fancy-regex`（ADR-004）
- E4：DIFF-005 归 E5，但清理保护与 `cleanup_skipped` 的语义归 E4
- E5：DIFF-005（watcher 溢出合并排队）
- E9：Javdatabase 请求间隔 ≥ 3 秒（内部策略，不暴露为用户配置）
- E10：DIFF-008（封面下载移出写事务）、DIFF-014（旧 Python 插件显示“需要迁移”）
- E11：DIFF-008、DIFF-010（探测与截图异步 + 限流）
- E12/E13/E14：DIFF-010；E13 另有 DIFF-001（Range 语义）
- E15：DIFF-002（备份含 WAL、流式）、DIFF-007（恢复暂停写入）
- E16：DIFF-006 的 Docker 侧、三档判定（04 §5）、日志脱敏

## 阻塞
- 无本车道内部阻塞；E 卡大量串在 B 车道规格和 C/D 平台之后。
- 提醒：**同一模块的规格探索者与实现者不能是同一个 agent**（06 §1）。

## 下一步
- W0 不派 E 卡。P1 门槛需要的最小垂直切片是：host + gateway + storaged + catalog（读）+ plugin-bangumi + home 功能包，对应 E1a、E8、F4(home)、C4、C5、C9。
- 建议在 W0 中后段就把 E1a / E8 的规格评审提前做掉，避免 W1 等规格。
