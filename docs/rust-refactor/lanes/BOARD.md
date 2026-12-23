# 全局看板

> **唯一**的全局状态表，只由总协调修改（10 §7）。车道 `STATUS.md` 的“当前任务卡”表自 W2 起停止维护，保留为历史记录；它们在 2026-11-27 审计时已严重过时（例如 `E/STATUS.md` 仍把 E1a / E1b / E6 / E8 写成“待指派”）。
> 2026-12-22 复核 `4007b0f`，仍处 W2-0。Rust 测试通过 1,487 项、忽略 1 项，依赖审计出现 21 条安全公告及 4 个已撤回版本，进入 W2-1 前须处理。A9c 和 FX-5a 仅随[独立分支快照](../snapshots/2026-12-22/README.md)保留为补丁，均未合入。
> 上次集成盘点日期：2026-11-28。盘点起点 `rust-refactor@4cae0ef`，最近完整集成验收 `a4017ea`（FX-1b，10/10 项通过）。本阶段成果、关闭条件与 P2–P6 路径见[阶段交接](../HANDOFF-2026-11-28.md)。
> 卡状态机：待开始 → 已派发 → 计划待批 → 实现中 → 待评审 → 修改中 → 评审通过 → 已合并 → 已清理（另有：阻塞）
> “评审”一列：`通过（文件）` = 有 `<卡>.review.md` 且结论为通过；`未记录` = 卡级文件写“待评审”或没有评审结论文件；`门槛复跑` = 只有门槛报告里的总协调复跑，不等于独立评审。

## 0. 当前批次（2026-12-22 起，以本节为准）

用户批准 [路线图](../../ROADMAP.md)（ADR-020）后改为多车道并行，各车道一个工作树、一个分支 `rr/<车道>`，由总协调合并。下面 §2 是此前的派发记录，状态不再更新。

| 车道 | 范围 | 承接的卡 | 状态 |
|---|---|---|---|
| host | `services/host` | C13、C6a、C14、C15、FX-7、G2 | 已合并，含应用包选择、容器内重启与遗留子进程清理；镜像内已用默认部署方式走通；评审与复验完成 |
| sdk | `crates/sdk`、`crates/mt-ipc`；catalog、user-state | C11、C6b；E1d、E1c、FX-6、E2 | 完成 |
| storaged | `services/storaged`、`crates/{storage-api,mt-store}` | FX-5a、FX-5b、D3c、D3d | 完成 |
| gateway | `services/gateway`、`crates/mt-auth` | FX-1c、FX-1d、下载令牌、登录限速 | 完成，已评审；含损坏库的提示和静态文件预先压缩 |
| libs | `crates/{mt-fs,mt-proc,mt-net}`、`services/plugin-runner` | FX-2、FX-3、C7b、E6b | 完成 |
| naming | `crates/{mt-naming,mt-localmeta}`、`modules/{scan,watcher}` | E3、E4、E5 | 已合并，含 DIFF-134；改名后记录跟错影片已修并复验；复验新发现的 3 条少见情况（P2）与 P3 已修，完成 |
| plugins | `plugins/{tmdb,javdatabase}` | E7a–c、E9 | 完成 |
| play | `modules/{media-probe,playback,subtitles}` | E12、E13、E14 | 完成 |
| data | `modules/{backup,updater}` | E15、E16 | 已合并，评审问题已修并复验；复验新发现的 2 条 P2（内容不完整的镜像、更新刚开始时断电）与 P3 都已修，更新演练 16 项通过，完成 |
| metadata | `modules/metadata` | E10a–d | 刮削、手动操作、插件安装、TMDB 只读接口、DIFF-119、122、130 已合并，完成 |
| artwork | `modules/artwork` | E11 | 完成 |
| frontend | `frontend/` | F4–F7 中仍需要的部分、新功能界面 | 独立评审完成；播放页换集等“只换参数的跳转”已修并有 e2e；键盘与读屏、大页面已合并；两种后端的整套 e2e 通过，完成 |
| parity | `tools/parity/`、`rust/tools/contract-harness` | P2 门槛：新旧版逐接口对比、数据往返 | 完成：对比 1203 条请求无未登记差异，往返 174 项一致；之后合入的改名修改由完整检查重跑往返 |
| win | 分支 `rr/win-client` | R-6 | 完成，已推送；GitHub 的 Windows 环境里编译、打包、签名成功，156 项测试通过、1 项跳过（要连真实服务器）；安装和播放待人工确认 |
| 交付（总协调） | `Dockerfile.rust`、`scripts/`、CI | G1、G3、G4 | amd64 镜像通过整机验收（`scripts/test-rust-image.py`，默认部署与只读系统盘两种）；CI 改动已合并，随下一次推送生效 |

`rust/tools/demo-p1` 已删除，场景改为 `rust/services/host/tests/end_to_end.rs` 里对真实程序的测试。

DIFF-122（平铺存放的影片逐个刮削、根目录影片在首页可见）分三份：metadata 做刮削，storaged 车道做 `GET /api/loose-movies`，frontend 做首页显示。

## 1. 已合并（W0 / W1）

“合并提交”依据 `rust-refactor` 上带卡号的提交信息（squash 合并，所以 `git branch --no-merged` 不能用来判断）。

| 卡 | 内容 | 合并提交 | 评审 | 遗留 |
|---|---|---|---|---|
| A0 | 基线 | `7975fff` | — | — |
| A1 | 路由清单 | `c6ebae6` `0fdd025` | 门槛复跑（P0） | `A1.md:309` 的 `xtask check-routes` 欠账未回填（R1） |
| A2 | 前端调用对照 | `e6389c5` | 门槛复跑 | — |
| A3 | OpenAPI 3.1 | `93f8a95` | 门槛复跑 | — |
| A4 | 夹具生成器 | `b2841b3` `b31d2f3` `cbb4739` | 门槛复跑 | — |
| A5 | 金标数据库 | `5dcadcd` | 门槛复跑 | — |
| A6 | 请求语料 | `48e0426` | 门槛复跑 | — |
| A7 | 上游录制 | `0f2727e` `75b1193` `1d38bc3` | 门槛复跑 | — |
| A8 | 性能基线 | `0b087b4` | 门槛复跑 | — |
| A9 / A9b | DIFF 规则 | `b73e9c7` `ef062bb` `eb71cd3` / `56bbacb` | 门槛复跑 | — |
| A10 | contract-harness | `b66f3a6` | 门槛复跑 | — |
| B1 | 命名解析 spec | `111ef77` | 未记录 | E3 探索阶段抽查 |
| B2 | 扫描 spec | `2e50ae7` | 未记录 | E4 探索阶段抽查 |
| B3a | 元数据编排 spec | `16d2bf8` `5a4d7de` | 未记录（草稿） | E10a 探索阶段抽查 |
| B4 | TMDB spec | `db4919e` `e3152a6` | 未记录 | E7a 抽查 |
| B5 | Bangumi / Javdatabase spec | `6e166e9` | 未记录 | E9 抽查 |
| B6 | 目录查询 spec | `19fed69` | 未记录 | RV-6 / E1c 抽查 |
| B7 | 播放字幕 spec | `fcf3aef` | 未记录 | E12–E14 抽查 |
| B8 | 鉴权网关 spec | `fb8875b` | 未记录 | RV-1 |
| B9 | 更新器 spec | `5e6b3ba` | 未记录 | E16a 抽查 |
| B10 | 备份 spec | `605bbb0` | 未记录 | E15 抽查 |
| B11 | 前端清单 | `c5ee370` | 未记录 | — |
| C1 | workspace / xtask | `b5dc815` `72a3cee` `97f5e5a` `81f8551` | 未记录 | C12 补检 |
| C2 | contracts crate | `35b43de` `6e4fba2` | 未记录 | — |
| C3 | sdk | `316f35d` | 未记录 | C11 扩展 |
| C4 | host | `7e4232d` `11a5e62` `419b353` | RV-5 需修改 | 见 [RV-5 报告](C/C4.review.md) 与 W2 宿主修复分工 |
| C4b | 接线修复 | `f7ca6d0` | RV-5 需修改 | 与 C4 / C8 共用 [RV-5 报告](C/C4.review.md) |
| C5 | gateway | `213526a` | RV-1 阻断 | 网关分项修复状态见 §2；[原始评审](C/C5.review.md) |
| C7 | 共享库 | `720ed53`（接纳桩）；`mt-auth` 等实现代码随 `72a3cee` 入库（该提交信息标为 C1） | RV-2 需修改 | FX-4 已合入；其余见 [RV-2](C/C7.review.md) 与 §2 |
| C8 | 热替换 | `e1e10c5` | RV-5 需修改 | [RV-5](C/C4.review.md) 跟踪真实宿主接线、发布与回退 |
| C9 / C9b | P1 演示与门槛 | `dd46c5c` `00f6847` / `22770e2` | 验证卡 | 卡级文件头部仍写“不通过”（R1） |
| D1 | 迁移 | `b3fcf14` | 未记录 | — |
| D2 | 只读库 | `163a4c3` `af8781f` `6b7fd7b` | 未记录 | — |
| D3 | storaged | `70a7fab` | RV-3 阻断 | [RV-3](D/D3.review.md)，恢复与维护停写见 FX-5a |
| D3b | catalog 写命令 | `e23f84b` | RV-3 阻断 | [RV-3](D/D3.review.md)，目录写入意见由对应修复卡承接 |
| E1a | catalog 读 | `9420bfd` | 未记录 | RV-6 |
| E1b | catalog 写 | `97c62e7` | 未记录 | RV-6；`E1b.md` §5 阻塞已由 D3b 解除（R1） |
| E6 | plugin-runner | `dacb5a7` | RV-4 需修改 | 见 [RV-4](E/E6.review.md)，C7b / E6b 分项收口 |
| E8 | plugin-bangumi | `c550837` | 未记录 | 独立 workspace，xtask 扫不到（C12） |
| F1 | npm workspaces | `2ca1c50` `f5cdc24` | 未记录 | — |
| F2 | 前端 sdk | `fb6a4fc` | 未记录 | RV-7 |
| F3 | 应用壳 | `e1e10c5` | 未记录 | RV-7 |
| F4a | home / browse | `2856c5b` | 未记录 | RV-7 |

门槛：P0 通过（`d4cea4e`）；P1 通过（`00f6847`，37/37，见 `_gates/P1.md` 附录 D）。

## 2. W2（计划见 [../11-w2-plan.md](../11-w2-plan.md)）

| 批次 | 卡 | 子会话 | 状态 | 前置（未满足的） | 备注 |
|---|---|---|---|---|---|
| W2-0a | C10 依赖安全升级 | `c10-impl` | 已本地合入 `a61a8e8`，集成复验 18/18 通过 | — | [评审通过](C/C10.review.md)，0 CRITICAL、0 HIGH、1 MEDIUM。独立 P1 全场景 37/37；此前 5 对性能样本不足以确定负载来源或排除回退 |
| W2-0a | B3b 字段合并 spec | `b3b-spec` | 已合入 `db7131d` | — | [复评通过](B/B3b.review.md)；072…079 已按 ADR-019 由 A9d 同步至集成分支 |
| W2-0a | B3c 手动刮削 spec | `b3c-spec` | 已合入 `60f85ee` | — | [三评通过](B/B3c.review.md)，集成分支 66 例离线双跑一致。080…087 已按 ADR-019 由 A9d 同步至集成分支 |
| W2-0a | RV-1 gateway | `rv1-gateway` | 已合并（评审文件 `ab990ae`） | — | 阻断：CRITICAL 1 · HIGH 10 → FX-1a/b/c |
| W2-0a | RV-2 共享库 | `rv2-shared` | 已合并（评审文件 `ab990ae`） | — | 需修改：HIGH 10 → FX-2/3/4、C7b、C14 |
| W2-0a | RV-3 storaged | `rv3-storaged` | 已合并（评审文件 `ab990ae`） | — | 阻断：CRITICAL 4 · HIGH 14 → FX-5a/b、FX-6、C14 |
| W2-0a | RV-4 plugin-runner | `rv4-plugin` | 报告已收录 `96d7515`，需修改 | 修复与复评 | [RV-4](E/E6.review.md)：56/56 项选定测试；11 HIGH、7 MEDIUM 已分给 C7b / E6b |
| W2-0a | 用户决策 D-1…D-8 | — | 已完成（2026-11-27） | — | ADR-017；`_orchestrator/DECISIONS-W2-0a.md` |
| W2-0a | A9c 决定落到 09 与契约 | `a9c-diff` | 卡级通过，合并阻断 | 非豁免的 host wiring 失败 | 三评 `4d0a22d` 签署 `1ca36c4`；R2-01 已关闭。候选 A9c 需独立解除集成失败再合入 |
| W2-0a | A9d 单片重刮、封面和清理决定 | `a9c-diff`（续用） | 已本地合入 `9ea4414` | — | [二评签署](A/A9d.review.md) `5c7998b`，三项关闭；集成复验 10/10，通过 1393、忽略 1。A9c 的合并阻断单列。 |
| W2-0a | R1 文档同步 | 总协调 | 部分完成 | 后续仍按 11 §2.1 逐项核对 | 已更新入口、看板、门槛索引和阶段交接；历史占位说明与卡级欠账尚待核销 |
| W2-0b | C11 sdk 运行骨架 | `c11-impl` | 独立会话已提议，尚未启动 | 启动时核实实际分支与模型 | FX-4 依赖已满足；以包含 `6040632` 的集成版本为基线 |
| W2-0b | C12 本地闸门与 xtask 补检 | `c12-impl` | 待开始 | C10 | |
| W2-0b | C13 监管测试时好时坏 | `c13-impl` | 独立会话已提议，尚未启动 | 启动后核验集成基线与模型 | 优先核对 RV-5 的 46/50 与非豁免 wiring，用各自的回归证据验收 |
| W2-0b | C6a 任务与事件（host） | `c6a-impl` | 待开始 | C13 | |
| W2-0b | C7b mt-net 收口（含 H5，DIFF-091） | `c7b-impl` | 待开始（已批准） | C10 | 名额空出后 |
| W2-0b | C9c demo-p1 场景 2 测法稳健性（新） | `c9c-impl` | 待开始 | C10 | P2 门槛之前完成 |
| W2-0b | FX-1a → 1b → 1c → 1d 网关 | `fx1-gateway` | FX-1a 已合入；FX-1b 专项签署通过，本地集成 `a4017ea` | FX-1c 等 C6a 与路由发布 CCR | [FX-1b 签署](C/FX-1b.review.md) `6dd5574` 审 `423e80d`，R3-01 关闭。后续仍须以真实宿主拉起各进程做 P2 联验。 |
| W2-0b | FX-2 mt-fs | `fx2-mtfs` | 待开始（已批准） | C10 | H1–H4 |
| W2-0b | FX-3 mt-proc | `fx3-mtproc` | 待开始（已批准） | C10 | H6、H7 |
| W2-0b | FX-4 mt-ipc | `fx4-mtipc` | 已合入 `6040632`，集成复验通过 | — | [第三轮签署](C/FX-4.review.md)；组合态 macOS mt-ipc 62/62、demo-p1 单测 8/8；host 侧 H8 仍归 C14 |
| W2-0b | FX-5a → 5b storaged | `fx5-storaged` | 额度中断，保留原 worktree | 作者通道 429，最早 2026-12-03 14:45 UTC 可重试 | 维护守卫提交 `e5f9444`；恢复/快照还有 9 个 tracked 改动与 7 个未跟踪文件，未达交付 |
| W2-0b | C14 内部通道可信身份 | `c14-impl` | 待开始 | FX-4、FX-5b、C11、C13、C6a、CCR | D05、D06 host 部分、D13、H8 host 部分 |
| W2-0b | C15 host 受信配置写入接口（新） | `c15-impl` | 待开始 | C14、CCR | 供 FX-1d（R1-02）与 FX-6（B01） |
| W2-0b | RV-5 / RV-6 / RV-7 | `rv5-host` `rv6-catalog` `rv7-frontend` | RV-5 报告已入库 `1d990f8`，RV-6/7 待派 | 宿主修复与复评 | [RV-5](C/C4.review.md)：27 HIGH、3 MEDIUM，8/9 项验收；C13 单例 46/50 |
| W2-0b | FX-7a / FX-7b 宿主修复 | 待派 | 待开始 | host 单写者顺序见 11 §2.4 | 其余 RV-5 问题按 §2.3 分交 C13、C6a/b、C14、C15 |
| W2-0c | C11b 服务改用骨架 | `c11b-impl` | 待开始 | 按 11 §2.4 各 crate 的占用顺序 | |
| W2-0c | C6b sdk 任务 / 事件客户端 | `c6b-impl` | 待开始 | C6a、C11 | |
| W2-0c | E1d catalog 样板整固 | `e1d-impl` | 待开始 | C11、C12 | |
| W2-0c | E6b plugin-runner 改走 mt-net | `e6b-impl` | 待开始 | C7b、C11、C12 | |
| W2-0c | FX-6 catalog 写入与 Python 对齐 | `e1d-impl`（续用） | 待开始 | E1d、C14、C15 | B01–B04 |
| W2-1 | E1c · E2 · E3 · E12 · E7a/b/c · E9 · D3c → D3d · F4b…F4g | 见 11 §3.2 | 待开始 | W2-0 出口；相关卡需 A9c 合入（B3b/B3c 已合入） | |
| W2-2 | E4 · E5 · E10a–d · E11 · E13 · E14 · F5a · F6a–c | 见 11 §3.3 | 待开始 | P2；E10a 需 D3c，E11 需 D3d（D-4、D-5 已定稿） | |
| W2-3 | E15 · E16a–c · F5b · F7 · F8 · G4a | 见 11 §3.4 | 待开始 | P3 / P4 | |

## 3. 子会话交接索引

模型一律为 Astra（`mythos-magpie-0385862194[1m]`），推理强度 xhigh（10 §2）。worktree 在 `/Volumes/STU/Code/mediatree/.claude/worktrees/<分支名去掉 claude/ 前缀>`。

| 子会话 | 会话 id | 卡 | 角色 | 分支 | 模型 | 本轮状态 | 最近更新 |
|---|---|---|---|---|---|---|---|
| `c10-impl` | `local_efed9ae8-6e11-40b5-9899-aa6ed5b0174b` | C10 | 实现 | `claude/rr-c10-deps-492049` | Astra（用户手动切换后续跑） | 已本地合入 `a61a8e8` | 2026-11-28 |
| `b3b-spec` | `local_ff5e0826-860f-4daf-8e3f-17c4cadda5a5` | B3b | 规格探索（DIFF-072…079） | `claude/rr-b3b-merge-8e7696` | Astra | 已合入 `db7131d` | 2026-11-28 |
| `b3c-spec` | `local_20a9d09c-93fa-4e19-8d69-8ccaf997f8f7` | B3c | 规格探索（DIFF-080…087） | `claude/rr-b3c-manual-bb5f7b` | Astra | 已合入 `60f85ee` | 2026-11-28 |
| `rv1-gateway` | `local_f324e3b5-2ae0-4970-8925-4b67043bdeca` | RV-1（C5） | 评审 | `claude/rv-c5-eaca6f` | Astra | 完成，评审文件已入库 | 2026-11-27 |
| `rv2-shared` | `local_a4f2ff7c-f6ed-4485-bbc7-7d8ebcd6f597` | RV-2（C7） | 评审 | `claude/rv-c7-e731f8` | Astra | 完成，评审文件已入库，构建缓存已删 | 2026-11-27 |
| `rv3-storaged` | `local_f655d56b-3106-42ae-9983-fa61dd4f5f0c` | RV-3（D3/D3b） | 评审 | `claude/rv-d3-31c8c5` | Astra | 完成，评审文件已入库，构建缓存已删 | 2026-11-27 |
| `c10-rev` | `local_3eca5259-d87c-4694-8144-12b3d8fe3756` | C10 | 评审 | `claude/rv-c10-b5ae75` | Astra | 评审通过 `818d3a1` | 2026-11-28 |
| `b3b-rev` | `local_e3529cce-5ab3-4e9f-8d18-83181d179b41` | B3b | 评审 | `claude/rv-b3b-a8f960` | Astra | 复评通过 `9bf43f1` | 2026-11-28 |
| `b3c-rev` | `local_09b7ca87-1039-4f42-805a-f27d5855fc50` | B3c | 评审 | `claude/rv-b3c-ec9126` | Astra | 三评通过 `62bfc75` | 2026-11-28 |
| `a9c-diff` | `local_b4d84943-1c21-40ba-b27c-42c909fc3fd8` | A9d | 实现 | `rr/A-A9d-adr019` | Astra | A9d 已本地合入 `9ea4414` | 2026-11-28 |
| `a9c-rev` | `local_61220e77-807f-4434-a194-e5d9e4c1cdc6` | A9d | 评审 | `rr/review-A9d-adr019` | Astra · xhigh | A9d 二评通过 `5c7998b`；A9c 原签署仍独立 | 2026-11-28 |
| `fx5-storaged` | `local_cce5bf59-5d46-43c2-a4d6-b36f40ad8c38` | FX-5a | 实现 | `claude/fx5a-storage-8dd421` | Astra · xhigh | 429 中断，保留未提交代码，见 LOG | 2026-11-28 |
| `fx1-gateway` | `local_febe5337-eb07-422c-aa73-bcf9a9d14ef6` | FX-1b | 实现 | `rr/C-FX-1b-gateway-streaming` | Astra · xhigh | 实现 `423e80d` 已签署，本地集成 `a4017ea` | 2026-11-28 |
| `fx4-mtipc` | `local_b4948132-64a0-4dad-9b09-52e417829fd7` | FX-4 | 实现 | `claude/fx4-ipc-fd9fb6` | Astra · xhigh | 已合入 `6040632` | 2026-11-28 |
| `rv4-plugin` | `local_14989930-3d3a-44f7-8a20-2526d83316dd` | RV-4 | 评审 | `claude/rv-plugin-runtime-6f8eb3` | Astra · xhigh | 报告已入库 `96d7515`，受审 `a61a8e8` | 2026-11-28 |
| `rv5-host` | `local_dbde932d-7cc5-463a-adf0-feaf3829e8b4` | RV-5 | 评审 | `claude/rv-host-lifecycle-9c7c5f` | Astra · xhigh | 评审已归档至集成分支 `1d990f8` | 2026-11-28 |
| `fx1a-rev` | `local_6e9cdebd-b91f-47d2-ad6c-473383250270` | FX-1b | 评审 | `rr/review-FX-1b-gateway-streaming` | Astra · xhigh | 专项签署 `6dd5574`，R3-01 关闭 | 2026-11-28 |
| `fx4-rev` | `local_f5846a8a-783c-4079-8583-56ec53812d73` | FX-4 | 评审 | `claude/rv-fx4-ipc-3f55b6` | Astra · xhigh | 三评通过 `287ab65` | 2026-11-28 |

## 4. 并发与资源

| 项 | 当前 | 上限 |
|---|---|---|
| 编译 Rust 的子会话 | FX-1b 作者与评审已交件 | 4 |
| 子会话总数 | 本批子会话均已交件或中断；C11、C13 仍为待启动提议 | 6 |
| `/Volumes/STU` 剩余 | 67 GiB（2026-11-28，本轮开始） | 低于 20 GiB 停止派发编译型会话 |
| 系统盘剩余 | 14 GiB（2026-11-28） | 构建产物和浏览器缓存放在外置盘 |
| 旧 worktree `/Volumes/STU/Code/mediatree-wt/` | 剩 C3、F3、F4a 三个（有未提交内容，未删）；其余 41 个已删，分支保留 | — |
| 开发工具 | `cargo-llvm-cov 0.9.2`；Playwright Chromium（`PLAYWRIGHT_BROWSERS_PATH=/Volumes/STU/Code/mediatree-targets/ms-playwright`） | — |
