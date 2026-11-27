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
| 2026-11-27 | 提交 | — | 规划文档提交为 `bedb64a`（用户要求，本地，不推送） |
| 2026-11-27 | 批准 | W2-0a | 用户：“Start W2-0a”。授权 A-1…A-4 与决策 D-1…D-8 尚未答复 |
| 2026-11-27 | 派发 | W2-0a | 基于 `rust-refactor`@`bedb64a`，fresh、effort xhigh、独立 worktree、模型继承（无名为 Astra 的预设）：`c10-impl`、`b3b-spec`、`b3c-spec`、`rv1-gateway`、`rv2-shared`、`rv3-storaged`（会话 id 见 BOARD §3）。并发：编译型 4/4，总数 6/6 |
| 2026-11-27 | 纠正 | W2-0a 全部 | 用户：Astra 是另一个模型，不要用当前模型。六个子会话都在 `mythos-magpie-7800070201[1m]`（与总协调相同）。RV-1 的进行中一轮已停止，其余五个已空闲；在切到 Astra 之前不再续跑。app 可选的模型 id 为不透明编号，无法从 id 判断哪个是 Astra，请用户在一个子会话的模型菜单里选定后由总协调读取 id |
| 2026-11-27 | 模型 | W2-0a 全部 | 用户在 C10 里选了 Astra 并续跑；`get_session` 读到 id 为 `mythos-magpie-0385862194[1m]`、effort xhigh。另外五个（b3b-spec、b3c-spec、rv1-gateway、rv2-shared、rv3-storaged）由总协调切到同一 id，并逐个发“从中断处继续”。六个子会话此前在 Opus 上做的几分钟工作留在各自 worktree，由它们自行核对后续做。10 §2 改为“启动握手”：先就绪、切模型、再开始，保证以后新会话的实际工作一开始就在 Astra 上 |
| 2026-11-27 | 决策 | D-1…D-8 | 用户答复：23 条 DIFF 全部按推荐（13 照原样、8 修复、041/070 暂缓）；OPEN-3 改为立即返回（新 DIFF-090）；OPEN-4 默认；授予 A-1…A-4；安装覆盖率工具与 Playwright；清理旧 worktree。记录为 ADR-017；09 与契约的同步交给新卡 A9c，以免 `validate_diff_rules.py` 因状态不一致失败 |
| 2026-11-27 | 核对 | OPEN-3 | 前端唯一调用点 `frontend/features/settings/Settings.tsx:451` 不等待 `/api/scan` 的返回值、改为轮询 `/api/scan/status`，所以“立即返回”对 Web 与 APK 无影响；只影响把它当成“扫描完成才返回”的外部脚本 |
| 2026-11-27 | 工具 | — | `cargo-llvm-cov 0.9.2` 装入 `~/.cargo/bin`（附 `llvm-tools-preview`，构建目录在 `/Volumes/STU/Code/mediatree-targets/_tools`）；Playwright 1.65.1 的 Chromium 装在 `/Volumes/STU/Code/mediatree-targets/ms-playwright`（589 MB），因系统盘只剩约 4.7 GiB 而未用默认位置 |
| 2026-11-27 | 清理 | D-8 | `/Volumes/STU/Code/mediatree-wt/` 共 44 个旧 worktree：41 个干净的已用 `git worktree remove` 删除（回收 1131 MiB），分支全部保留；C3（`rust/Cargo.lock` 有改动）、F3、F4a（各有一个未跟踪的证据目录）有未提交内容，按授权范围未删 |
| 2026-11-27 | 核对 | 决策记录 | 独立核对（只读子代理）：分类与答复一致；补充 4 处——ADR-017 加回退约束与 `main` 证据（推翻了提问时“旧前端需要适配”的错误说明）；ADR-014 的模型改为 Astra；E7a、E9、E10a 前置补 A9c；旧 worktree 实为 44 个，`/tmp` 旧产物未问、未处理。R1 中 OPEN-3/4 截止卡号一项划为过时 |
| 2026-11-27 | 扩权 | C10 / `c10-impl` | C10 请求对独立 workspace 中原本就没格式化的 10 个 .rs 运行 rustfmt（hello-scraper 1 个、demo-p1 9 个；其余 19/21 项已通过）。总协调在 `d366a64` 上复跑 `cargo fmt --check -l` 确认正是这 10 个，批准：只限 `cargo fmt`、单独 style 提交、贴 diff 与前后 fmt 输出、重跑两个 workspace 的测试，超出这 10 个就停下再问 |
| 2026-11-27 | 收件 | RV-1 / RV-2 / RV-3 | 三份补评审完成：RV-1 网关阻断（CRITICAL 1 · HIGH 10）、RV-2 共享库需修改（HIGH 10）、RV-3 storaged 阻断（CRITICAL 4 · HIGH 14）。核对：三个分支都只新增各自的评审文件，提交信息无禁用字样。评审文件已入库 `ab990ae`；RV-2、RV-3 的 `rust/target` 已删（回收约 9 GiB，`/Volumes/STU` 剩 34 GiB） |
| 2026-11-27 | 核实 | RV-1 / RV-3 | 总协调抽查原文：R1-01 属实（`gateway/src/main.rs:294-322`：config.json 缺失、解析失败或 `auth_user` 为空都返回 `uninitialized`）；R1-03 属实（`main.rs:111-127` 只注册 host）；demo-p1 场景 2 用 `World::start` 在进程内装配网关与 storaged（`world.rs:16-30`），所以 P1 的热替换结论不覆盖真实网关二进制；D04 属实（`storaged/src/service.rs:405-421` 授权用信封里的库，SQL 用 `request.args`） |
| 2026-11-27 | 规划 | FX | 按目录合卡：FX-1a/b/c 网关、FX-2 mt-fs、FX-3 mt-proc、FX-4 mt-ipc、FX-5a/b storaged、FX-6 catalog（E1d 之后）、新卡 C14（内部通道可信身份，需 CCR）；H5 并入 C7b。P2 门槛加一条：真实二进制重跑 demo 场景 1–3。11 §2.3、§2.4；10 §6.4 同步。FX 与 W2-0b 需用户批准 |
| 2026-11-27 | 收件 | B3b / B3c | 规格完成：B3b `a886ee3`（DIFF-072…079），B3c `96b681b`（DIFF-080…087）。改动全部在各自可写路径内，提交信息合规。独立评审排在测量窗口之后（W2-0a 已批准）；16 条新 DIFF 在评审后整理给用户定稿 |
| 2026-11-27 | 窗口 | C10 | C10 报告 P1 2.3 两次未达标（p99 +350.6% · load 139.48；+256.6% · load 11.25），其余 20/21 通过。开独占测量窗口：A = 升级前 bedb64a 的 release 产品二进制，B = 7be97e3，测量工具固定为同一个 demo-p1，交替 5 对，只跑场景 2，load > 6 时等待；最后在 B 上跑一次全场景。判定规则 1/2/3 见发给 C10 的消息。窗口内不派发任何会话。开窗时 load 3.25，本机另有用户自己的程序在跑 |
| 2026-11-27 | 纠正 | C10 测量设计 | C10 指出：场景 2 的模块由 demo 自身 `current_exe()` 拉起（`world.rs:463`、`:859`），网关、storaged、host 链接进 demo 进程，`MT_DEMO_BIN_DIR` 只影响 `artifacts.rs`；按原设计固定 B 的 demo 会测成 B/B。总协调核实属实，改为交替运行 bedb64a 与 7be97e3 各自构建的 demo-p1 release，规则不变。两份 demo 锁文件的 tokio 都是 1.54.1，差别只有 rusqlite 0.38.0→0.41.1、libsqlite3-sys 0.36.0→0.39.1、hashlink、rustix 与 path 依赖里的 API 迁移改动，回退排查从 SQLite 查起（更正上一条消息里“最可疑是 tokio”的说法） |
| 2026-11-27 | 核对 | FX 计划 | 独立核对（只读子代理）发现四类问题，已修正 11 §2.3、§2.4、§3.1、§4 与 BOARD：① 写者规则改为“同一 crate 同一时间一个写者”，C13 → C6a 串行，FX-1c 与 C14 争用 host、先就绪先做，FX-6 排在 C14 之后；② 修复点超出可写路径的（R1-02、B01 需要 host 写 config.json；D13 在 storaged；FX-1c 要改 host `http.rs`）补了路径或改了归属，新增 C15（host 受信配置写入接口），R1-02 拆为 FX-1d；③ 去掉两处依赖问题：C11 改为排在 FX-4 之后并调用修好的 `mt-ipc::bind`，D06 拆开（storaged 用每次启动的随机 epoch，host 代次部分归 C14），D12 改为 storaged 自持写者文件锁，消除 FX-5b 与 C14 互等；④ 两项用户能感知的行为变化（H5 出网地址检查、D08 拒绝含孤立记录的备份）列为 D-9、D-10，等用户决定 |
| 2026-11-27 | 决策 | W2-0b、D-9、D-10 | 用户批准 W2-0b（按 `a6e1f9f` 修正后的计划）；D-9：出网地址检查只对第三方插件生效 → DIFF-091；D-10：含孤立记录的旧备份照常恢复、原样保留并报告数量 → DIFF-092。记为 ADR-018；两条新 DIFF 交给 A9c 一并写入 09 与契约。W2-0b 从 C10 合并后开始派发，测量窗口内不派发 |
| 2026-11-27 | 裁定 | C10 P1 2.3 | C10 的独占 A/B 对照（`45b61a8`，§2.8）：A 通过 4/5（中位 +10.6%），B 通过 3/5（中位 +24.1%），B 最后全场景 37/37，22,019 个请求零失败；开窗前定的三条规则都没覆盖。总协调复算：三次失败（A1、B2、B8）都出在运行期间 1 分钟负载从约 5 升到约 15 的轮次；负载全程 ≤ 6 的 6 轮两组都是 3/3（中位 A +10.6%、B +17.1%）；中位数差的置换检验 p=0.43，Mann-Whitney U(B>A)=18/25（p≈0.31）。裁定：不归因于升级，C10 进入独立评审。这是看到数据之后的裁定，已要求 C10 在卡级文件写明。剩余风险：5 对样本排除不了 15 个百分点以内的小幅回退，由新卡 C9c（运行中负载超标即作废重测）与 P2 门槛的真实二进制复测承接。独占窗口结束 |
| 2026-11-28 | 收件 | C10 | C10 交付 `cc12d62`：只改卡级文件，补记总协调裁定（§2.8 末，注明在开窗前规则之外），状态待评审，验收 21/21；提交信息无禁用字样。评审要等用户发消息后派发 |
