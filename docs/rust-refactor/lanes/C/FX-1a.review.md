# FX-1a 网关独立评审

## 第 2 轮 · CCR-008 消费侧复评（2026-11-28）

**结论：通过 FX-1a 网关消费侧复评**（卡内剩余 CRITICAL 0 · HIGH 0 · MEDIUM 0 · LOW 0）。首评三项均已在本卡范围内关闭。真实旧卷自动升级和新卷持久建号继续作为发布前置条件。

受审分支 `refs/heads/claude/fx1a-gateway-8dc4c3`，提交 `af1782f1e4e46652f91ab20667539f6485af1d54`，源码 `71c90b94781fd46d12836623163f20a10cf64524`。两提交仅差作者任务卡。正式依据为 `a47109a` 中的 [CCR-008](../../ccr/CCR-008-legacy-env-admin-migration.md) 及配套 [CCR-006](../../ccr/CCR-006-first-setup-authority.md)。本轮保留首评历史，并在同一评审分支上将首评文件重放至作者提交上方；实跑的 Rust 树与 `af1782f` 一致。

### 首评发现逐项裁定

| 首评编号 | 本轮裁定 | 本轮证据与范围 |
|---|---|---|
| FX1a-R1-01 · CRITICAL | 已关闭 | `902e3cf` 将纯环境预配限定到确认缺文件的分支。现存 `{}`、显式双空身份与完整环境预配组合均拒启。磁盘用户名与可用哈希优先返回，缺文件时若给定 host，网关还要求它的身份快照明确为空。旧 host 缺首装标记可服务明确的既有身份，不能授予首装资格。实跑 `tests/startup_auth.rs:96,124,172,240,281`。 |
| FX1a-R1-02 · HIGH | 网关消费侧已关闭；真实旧卷自动升级仍是发布条件 | `97e0f26` 将旧版保存的非空用户名及显式空哈希交给 CCR-008。当前环境用户名须精确一致，口令须完整，环境哈希须为空。生产未提供受信适配器时，真实二进制在任何请求和监听前退出。受信适配器替身下，原账号登录返回 200，重复建号返回 409，原签名材料的会话可申请媒体 token，媒体凭据可到达播放路由。测试使用 Rust 签发兼容值；真实升级前签发的 token 仍需跨版本联验。见 `src/startup_auth.rs:157`、`src/startup_auth/legacy_tests.rs:111`。 |
| FX1a-R1-03 · LOW | 已关闭 | `tests/local_requests.rs:47` 分别验证 SDK 形状的单 token 播放、封面链接及重复键取末值。三次均逐项断言状态、内容、上游收到的原始目标。已重跑下载绑定、单次消费与分段 JSON 字节预算回归。 |

### 凭据、修订与监听

- **生产通道。** `src/main.rs:85` 传入 `None`，`src/startup_auth/legacy.rs:201` 在组装 `Candidate` 和调用 `post` 前返回恢复诊断。旧 host 的共享 token 客户端仅在 CCR-006 规定的分支读取 `/internal/config`。已保存且可用的磁盘管理员在读取环境前选定；同名空哈希的历史账户不会退回纯环境登录或首次建号。生产代码中没有 `TrustedHost` 适配器。
- **有效证明。** `legacy.rs:201` 通过同一 `TrustedHost` 取出网关代次、认证修订、期限和撤销通知。缺上下文、错代次或无效租约均阻止启用。只在响应为 HTTP 200、`verified` 为布尔真值、`auth_revision` 为与上下文相等的非负整数且租约仍有效时构建旧账号。签名材料沿用用户名与环境口令。实例身份来自所注入通道的双向认证；替身仅代表已确认的通道。
- **失效。** `legacy.rs:68,105,139` 对路由组装、身份相关请求、受保护响应帧检查同一租约。`src/main.rs:150` 将租约用于绑定以及服务循环，观察到失效时退出。`0612428` 让检查和真实分派使用同一条路径规范化函数。`71c90b9` 的模拟时钟断言要求通道断开在截止时间之前唤醒未完成校验；另有单独的到期与重新核验测试。`service.rs:373` 对受 host 管理的旧身份保守处理改密，持久写入接好前返回 503。
- **专项范围。** 本轮 Rust 与安全专项各自只读复核上述生产与替身路径，均通过消费侧评审。主评审独立运行测试和配置夹具。首轮指出的 host 原生路径传递边界仍见历史记录。

### 本轮独立验证

主评审在当前工作树 `rust/` 使用 rustup 的 `cargo 1.99.1`，设置 `MT_NET_OFFLINE=1`、`CARGO_NET_OFFLINE=true`，复用本评审独占的大盘编译缓存。`git diff --exit-code 71c90b9..af1782f -- rust/`、`git diff --exit-code a47109a..af1782f -- backend/ fixtures/ tools/golden/ contracts/ docs/rust-refactor/specs/`、`git diff --check a47109a..af1782f` 均返回 0。作者卡的所有文件改动限于网关和卡级文档；Cargo 仅为测试启用已有 Tokio 的 `test-util`。

```text
$ cargo test -p gateway --locked --test startup_auth --test local_requests --no-fail-fast
test sdk_media_links_reach_playback_and_artwork_with_original_target ... ok
test existing_empty_config_cannot_reactivate_environment_credentials ... ok
test a_saved_environment_username_without_trusted_migration_requires_recovery ... ok
test result: ok. 10 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.84s
$ cargo test -p gateway --locked --bin mt-gateway startup_auth::legacy_tests
test startup_auth::legacy_tests::lost_trusted_channel_cancels_a_pending_verification_before_activation ... ok
test startup_auth::legacy_tests::trusted_migration_preserves_login_and_existing_token_families ... ok
test result: ok. 7 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.93s
```

定向回归共 20 项（10 项真实网关启动、3 项组装后的 router、7 项迁移消费测试）。另以临时目录运行冻结的 `Settings.save_config` 原函数体生成十键配置，保留相同的环境用户名与口令，启用回环 TCP 配置，旁接仅计连接的模拟 host。正式二进制返回的诊断未含候选用户名或口令，退出后配置与原字节相同。此项只验证本轮生产入口的拒绝路径。

```text
saved_keys=10 gateway_exit=1 host_connection=False gateway_socket=False listener_logged=False config_unchanged=True
mt-gateway: 无法确认旧版环境管理员的可信来源或当前认证修订。请核实原实例的迁移记录或恢复配置。
```

另以完整 PBKDF2 持久身份和不同的旧环境用户名启动真实网关，两次运行使用同一临时卷。第一次正常登录并签发媒体 token；重启后，原会话可继续申请媒体 token，原媒体链接通过鉴权后得到 `playback` 未部署的 503。该检查覆盖磁盘哈希优先和网关重启；CCR-008 的生产升级另列下节。

```text
persisted_hash_login=200 before_restart_mint=200 after_restart_previous_session=200 after_restart_previous_media=503 module=playback config_unchanged=True
```

### 本轮闸门与作者证据对照

独立运行 `cargo fmt --all --check`、`cargo clippy --workspace --all-targets --locked -- -D warnings` 和 `cargo test -p gateway --locked --no-fail-fast` 均通过。网关合计 234 passed / 0 failed / 0 ignored，已包含上述 20 项定向用例。B8 矩阵执行 1311 格，冻结金标的会话与媒体向量通过。

```text
$ cargo clippy --workspace --all-targets --locked -- -D warnings
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 12.11s
$ cargo test -p gateway --locked --no-fail-fast
test the_b8_matrix_has_no_unexplained_rows ... ok
test the_gateway_reproduces_the_goldens_own_session_and_media_vectors ... ok
```

本轮默认并发的全工作区首跑返回 0，1370 passed / 0 failed / 1 ignored，唯一忽略项是现有 schema 生成器。host 的 PID 用例本轮通过。`deny` 四类检查、`xtask` 六项检查、覆盖率阈值均通过；网关行覆盖率 93.56%，新增迁移模块 97.93%。七项 Rust 闸门及两个定向命令均成功。

```text
$ cargo test --workspace --locked --no-fail-fast
test the_exit_watcher_reports_a_killed_child_and_the_backoff_restarts_it ... ok
test write_schemas ... ignored, generator: run with --ignored to rewrite contracts/*.schema.json
$ cargo xtask check-all
all 6 checks passed. Red lines 1-4 are clean; the public allowlist and the route counts match contracts/routes.yaml.
$ cargo deny --frozen check
advisories ok, bans ok, licenses ok, sources ok
$ cargo llvm-cov -p gateway --locked --summary-only --fail-under-lines 80
startup_auth/legacy.rs            229                 8    96.51%          20                 0   100.00%         145                 3    97.93%           0                 0         -
TOTAL                            6941               505    92.72%         487                39    91.99%        4208               271    93.56%           0                 0         -
```

本评审的 13 份日志（含两个临时卷检查及退出码）存于共享笔记 `FX-1a-review-af1782f-local-gates.tar.gz`，SHA-256 `0f3a7da8e5b7d173a52c2372ccf00a56b5260fdce095099f3a6fc54996a28ba5`。收尾时作者分支仍指向 `af1782f`，集成分支到 `2457530` 相对 `a47109a` 在网关与 CCR-008 上的 diff 为空。

作者历史记录单列。复核共享归档 `FX-1a-CCR008-71c90b9-evidence.tar.gz`（SHA-256 `309cfebe690ecfafdd4b5ad7e4b803ecee320a7fd3324862658f74c6762333e2`），其中 `fx1a-r3-submit-workspace.log` 的 host 用例 `the_exit_watcher_reports_a_killed_child_and_the_backoff_restarts_it` 失败，原文 `new pid`，合计 1369 passed / 1 failed / 1 ignored。`fx1a-r3-rerun-workspace.log` 同一用例通过，合计 1370 passed / 0 failed / 1 ignored。

### 真实部署仍待联验

**旧卷自动升级。** G2 须核实旧实例确实仍使用候选账号与口令；C14 须双向确认本实例 host 与当前网关代次；C15 须在读取正文前鉴权，在同一权威修订下核验并可靠撤销。FX-1d 接通改密、账号替换及恢复发生时的失效顺序。联验须使用真实旧卷和升级前签发的未过期 token，验证正常登录与播放、无需手工重置，并覆盖改密或恢复与启动并发、重启、恢复旧备份后撤销记录仍有效。本轮未运行该链路。

**新卷首次建号。** G2 新卷记录、C15 的条件写入和资格消费、FX-1d 建号返回会话仍待实机联验。当前模拟 host 可授权显示向导；缺持久写入时，提交有效表单仍返回 503。两条发布条件分别保留。

## 第 1 轮 · 历史记录（`ad26e77`）

**结论：阻断**（卡内 CRITICAL 1 · HIGH 1 · MEDIUM 0 · LOW 1）。R1-01 消费侧对两类旧卷作出了错误的身份判定。R1-04 的链接处理和 R1-08 的请求正文字节限制通过。新卷成功建号及重启后的身份仍待 C15、FX-1d、G2 联验。

| 评审信息 | 实际范围 |
|---|---|
| 日期、工作树 | 2026-11-28，`rv-fx1a-gateway-1d72bf`，独立于实现者 |
| 受审分支 | `refs/heads/claude/fx1a-gateway-8dc4c3` @ `ad26e77074405e2c5226ce0e078d531766d17171` |
| 基线与提交 | 与 `refs/heads/rust-refactor` 的共同祖先 `ed644d7`；`c7ec568` 计划、`8b3639f` 实现、`ad26e77` 测试与证据。集成分支后续至 `d264435` 的变化未涉及网关、host 源码或 CCR-006 |
| 独立专项 | `security-reviewer` 与 `rust-reviewer` 均只读检查；主评审另行运行真实网关、普通配置夹具、SDK 与本地闸门 |
| 规范依据 | [CCR-006](../../ccr/CCR-006-first-setup-authority.md)、[B8](../../specs/auth-gateway.md)、[C5 原评审](C5.review.md)、[W2 范围](../../11-w2-plan.md)、[数据兼容 §3](../../05-data-compat.md)、[DIFF-003/004/006](../../09-diff-registry.md) |

## 1. 十步检查

| 步骤 | 结果与证据 |
|---|---|
| 1 越界 | 三点 diff 仅含 `rust/services/gateway/**` 与本卡 `FX-1a.md`，共 10 个文件。 |
| 2 冻结区与归属 | `fixtures/`、`tools/golden/`、`contracts/`、`specs/`、`backend/` 比对为空。未改共享依赖、看板或他卡；三个提交正文符合署名要求。 |
| 3 测试削弱 | 未添加 `#[ignore]` 或放宽已有超时。原先断言仅内存建号成功的测试改为 503 并确认身份未变，符合 CCR-006。查询的首值断言改为末值，符合冻结端语义。预配管理员测试有错误预期与缺项，见 §4。 |
| 4 本地验证 | 闸门原文节选与额外配置验证见 §2。 |
| 5 规格抽查 | B8、批准差异、冻结源码与对应测试见 §3。 |
| 6 行为等价 | 完整磁盘身份、已配置账号重复建号、合法签发链接、大于限额与预算内空正文等分支已核对。旧版正常落盘后的预配账号不能启动。此次没有列表、详情或 SQL 返回形态改动。 |
| 7 隔离与热替换 | 没有新增模块依赖、SQL、共享状态或 `state_version`。启动判定在运行时与两个监听器创建前完成（`main.rs:82,148,161,168`）。网关套件包含 `a_route_snapshot_swap_does_not_disturb_a_loaded_guard` 和 `a_client_disconnect_closes_the_upstream_socket`。未执行独立 P1 故障演练。 |
| 8 资源与安全 | 本地 JSON 由 Axum 有界 `Bytes` 读取；流式代理仍接收原始 `Body`。测试的 2 字节是请求预算，生产默认 2 MiB；两者均指单请求输入字节。新启动错误仅含原因类别，未输出用户名、密码、哈希或 token。网关先验证数据根，受保护的 `/internal/config` 提供首装快照；仍有环境预配分支漏查冲突。 |
| 9 Rust 质量 | 两个 crate 入口均 `forbid(unsafe_code)`。新增生产文件为 49、75、151 行，辅助函数作用域为私有或 `pub(super)`；`service.rs` 缩至 768 行。`proxy_route` 为既有长函数。新增测试通过子进程、UDS 和 router 请求观察行为。 |
| 10 结论 | R1-01 读取侧退回。保持当前持久化写入与正式首装的下游分工。 |

## 2. 独立实测与命令

在本评审工作树的 `rust/` 下使用 `PATH="$HOME/.cargo/bin:$PATH"`、`MT_NET_OFFLINE=1`、`CARGO_NET_OFFLINE=true`；独立 `CARGO_TARGET_DIR` 位于 `/Volumes/STU`。`rustup show active-toolchain` 为 `stable-aarch64-apple-darwin`，`cargo -V` 为 `cargo 1.99.1 (5f94df478 2026-08-27)`。

**7 项 Rust 闸门全部返回 0。** 网关合计 **224 passed / 0 failed / 0 ignored**，全工作区 **1360 passed / 0 failed / 1 ignored**，忽略项是显式运行才会改写契约的既有生成器。B8 矩阵实际执行 1311 格。`cargo deny --frozen` 使用本机缓存公告库做四类检查，其中有重复版本和许可配置提示。覆盖率按 Lines 列计算，网关 **92.94%**，启动判定文件 **93.04%**。以下为本轮命令与输出节选。

```text
$ cargo fmt --all --check
$ cargo test -p gateway --locked --no-fail-fast
test local_json_enforces_the_budget_while_reading_frames ... ok
test sdk_media_links_reach_playback_and_artwork_with_original_target ... ok
test sdk_download_link_retains_raw_binding_and_is_single_use ... ok
test the_b8_matrix_has_no_unexplained_rows ... ok
test missing_file_needs_complete_env_and_no_known_host_identity ... ok
$ cargo clippy --workspace --all-targets --locked -- -D warnings
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 58.33s
$ cargo test --workspace --locked --no-fail-fast
test the_exit_watcher_reports_a_killed_child_and_the_backoff_restarts_it ... ok
test write_schemas ... ignored, generator: run with --ignored to rewrite contracts/*.schema.json
$ cargo xtask check-all
  . totals: 103 rows, 101 handler functions, 11 public rows
all 6 checks passed. Red lines 1-4 are clean; the public allowlist and the route counts match contracts/routes.yaml.
$ cargo deny --frozen check
advisories ok, bans ok, licenses ok, sources ok
$ cargo llvm-cov -p gateway --locked --summary-only --fail-under-lines 80
startup_auth.rs                   227                22    90.31%          15                 1    93.33%         115                 8    93.04%           0                 0         -
TOTAL                            6577               496    92.46%         456                44    90.35%        3967               280    92.94%           0                 0         -
```

格式检查无输出。从仓库根运行的 `git diff --quiet refs/heads/rust-refactor...ad26e77 -- backend/`、`git diff --exit-code refs/heads/rust-refactor...ad26e77 -- fixtures/ tools/golden/ contracts/ docs/rust-refactor/specs/ backend/` 和 `git diff --check refs/heads/rust-refactor...ad26e77` 均静默返回 0。本轮未改前端或独立 workspace，未运行它们的构建套件。与实现卡 §2 末轮的通过数、覆盖率和架构检查一致；作者记录的历史 host PID 断言在本轮通过。

共享笔记留存本轮 7 份完整日志：`FX-1a-review-ad26e77-local-gates.tar.gz`，SHA-256 `5d7d85c1998e65548d1a7a214ad5da99d9cf0e9b3eafbcfb6f58d4ccbd839e4e`。

**真实网关与旧 host 快照。** 主评审以临时空数据目录、完整环境预配与普通模拟 host 启动本次编译的 `mt-gateway`。模拟 host 通过受保护的 UDS 返回现有 `version/config` 格式，两个身份字段显式为空，省略 `first_setup_pending`。经网关 UDS 提交正确账号、重复建号、空正文与未写完的 JSON，得到：

```text
old_host_snapshot_reads=1 status=200 auth_configured=True login=200 setup=409
body 422 missing ['body']
body 422 json_invalid ['body', 0]
```

**正常老配置的升级。** 从冻结 `backend/app/config.py` 的 AST 提取原样的 `Settings.save_config` 函数体，在只带测试字段的对象上调用，生成 10 键 `config.json`。其 `auth_user` 与环境用户名相同、`auth_password_hash` 为空，完整环境预配一直保留。使用该普通临时卷启动真实网关，指定回环 TCP 的系统分配端口。进程在建立 UDS、TCP 前退出。这里执行了原序列化函数和网关二进制，未启动 Python 服务。

```text
save_config: keys=10 user_matches_env=True empty_hash=True
gateway exit=1 uds_exists=False tcp_listen_log=False
mt-gateway: 无法确认管理员状态，网关拒绝启动。请检查 config.json、环境预配与 host 的首装记录。
```

完整 Python `Settings` 模块未加载。本地 `python3.11 -I` 报 `ModuleNotFoundError: No module named 'pydantic_settings'`；`uv run --offline --no-project --python 3.11 --with 'pydantic-settings==2.14.2'` 的原因为 `Because pydantic-settings was not found in the cache and you require pydantic-settings==2.14.2, we can conclude that your requirements are unsatisfiable.`

**SDK 与代理。** Node 直接加载工作树 `frontend/sdk/context/media.ts` 的 `createMediaService`，给签发接口注入普通夹具值。实际 `resolve` / `downloadUrl` 的输出如下。网关测试另以网关自行签发的值走组装后的 router 与模拟播放、封面、备份模块，断言上游原始 target、响应内容与重复下载 401。这两组证据覆盖链接生成和网关消费；未启动浏览器或真实媒体模块。

```text
/api/stream/5?token=media%3Afixture
/api/cover/5?token=media%3Afixture
/api/backup?backup_type=full&dl=download%3Afixture
```

## 3. 规格覆盖抽查

下表 `src/`、`tests/` 相对 `rust/services/gateway/`，Python 路径相对 `backend/app/`。

| B8 / 契约规则 | 冻结依据 | 网关测试或独立证据 | 结论 |
|---|---|---|---|
| §6.5 用户名与口令材料使用非空真值 | `config.py:106` | `src/auth.rs:446` | 通过 |
| §3.1、§5.3 持久哈希优先，即使环境仍有旧值 | `auth.py:9,21` | `tests/startup_auth.rs:129` | 通过；磁盘身份在环境解码之前选定 |
| §6.4、§6.5 完整环境预配管理员可登录 | `config.py:75,167,186`，`auth.py:28` | `tests/startup_auth.rs:96,195`、§2 正常落盘配置 | 缺文件正常；旧版已保存配置失败 |
| §3.5 既有身份重复建号返回 409 | `routers/auth.py:31` | `tests/startup_auth.rs:119,144`、§2 旧 host | 通过 |
| §3.5 status 报告是否设有管理员，`need_auth` 恒真 | `routers/auth.py:44` | `tests/startup_auth.rs:109,271` | 通过 |
| §3.5 未初始化的登录返回 409 | `routers/auth.py:22` | `src/local.rs:429`、`tests/startup_auth.rs:277` | 通过 |
| §4.4 / DIFF-004 未配置时不签发会话或媒体 token | `security.py:62`、`routers/auth.py:20`，按 DIFF 修正 | `tests/auth_flow.rs:180`、`tests/matrix.rs:458` | 通过 |
| §6.4 / DIFF-006 配置损坏应阻止启动 | `config.py:158,171`，按 DIFF 修正 | `tests/startup_auth.rs:167` 以实际二进制验证读错、类型错及 JSON 坏 | 通过；错误先于监听 |
| CCR-006 明确未配置并获 host 布尔确认才进入首装 | 对应 `routers/auth.py:29` 的新判据 | `tests/startup_auth.rs:221,236` | 缺字段、假、类型错误、环境残缺均不授权；有资格时建号提交目前返回 503 |
| §3.4 媒体 token 按查询值 / 请求头顺序取用，查询解码一次 | `security.py:127` | `src/auth.rs:508`、`src/service.rs:750`、`tests/local_requests.rs:31` | 通过，同名取末值且保留原始转发目标 |
| DIFF-003 下载绑定原始方法与路径，一次核销 | `routers/backup.py` 的链接下载，新增令牌行为见 DIFF-003 | `tests/local_requests.rs:62`、`src/auth.rs:573`、SDK `context/media.ts:186` | 通过，除最后一个 `dl` 外其余查询片段保留原字节 |
| R1-08 本地 JSON 有界读取，预算内保留原 422 | `routers/auth.py:18,29` 的 `data: dict` | `tests/local_requests.rs:87`、§2 真实网关小请求 | 通过。定长、未知长均超额返回 413；分段超额后不再读取后续帧 |

## 4. 问题与退改判据

| 编号 | 级别 | 证据与影响 | 退改判据 |
|---|---|---|---|
| FX1a-R1-01 | **CRITICAL** | `src/startup_auth.rs:33,129,133`。磁盘有可读配置但未给出管理员时，环境分支仍可直接选用环境身份；只有文件缺失才查 host。恢复旧配置后运行中的 host 即便保有原管理员快照，此分支也不读取它。旧环境身份可能重新取得管理员权限。`tests/startup_auth.rs:96` 将空身份文件和确实缺文件合并为同一成功预期，与 CCR-006 第 21 行的条件不符。结论来自源码与既有测试。 | 按 CCR-006 分开文件缺失、已存在但空、不可读或矛盾等状态。缺少可信来源时保留卷并在监听前给出恢复诊断。分别覆盖缺文件且环境完整、已存在的空身份配置或 `{}`、host 保有既有身份这几类组合。 |
| FX1a-R1-02 | **HIGH** | `src/startup_auth.rs:33,118`。旧版环境预配实例从设置页正常保存后，会留下**同名磁盘用户名和空哈希**，明文仅在环境。`backend/app/main.py:394` 调用 `config.py:174` 写出该形状；冻结登录使用 `auth.py:28`，基线网关 `ed644d7:main.rs:321` 也支持。新网关在读取环境前拒绝，导致整个实例无法监听。`tests/startup_auth.rs:176` 的夹具使用不同的环境用户名，未覆盖正常同名升级。 | 将这类正常历史数据纳入升级验收。请契约负责人明确可验证的预配来源或受信迁移流程；用户名相同本身不足以证明环境密码仍有效。在符合 CCR-006 的来源确认后，原预配账户应可登录，已有持久哈希或来源冲突时继续保守处理。 |
| FX1a-R1-03 | **LOW** | `tests/local_requests.rs:47` 测试媒体模块时总是手工构造两个同名 token。SDK 的 `frontend/sdk/context/media.ts:165` 检测到字面 `token=` 后即保留原链接。该测试覆盖重复参数及取末值；SDK 日常发送的是单个编码值。 | 分别测试 SDK 形状的单 token 播放与封面链接，以及独立的重复键输入。保持对上游 target 和内容的断言。 |

**专项归并。** 安全专项指出环境分支略过已知持久身份，主评审核对 CCR-006 第 16–23 行与生产控制流后列为 CRITICAL。Rust 专项追到冻结配置写入路径，主评审用 §2 临时卷核实合法升级失败，列为 HIGH。两专项对 R1-04 的解码、签名绑定和 R1-08 的字节预算结论一致。R1-14 的非对象 JSON 和解析错误固定偏移仍见 C5 既有记录。

**原生路径的证据边界。** 网关直接启动时 `main.rs:232,281` 保留 `MT_DATA_DIR`、`MT_HOST_SOCKET` 的原生字节。生产 host 在 `host/src/bootstrap.rs:68` 以 Unicode 读取数据根，`host/src/supervisor.rs:392,401` 将路径转为显示字符串；网关 `main.rs:129` 注册正式 host 代理端点也使用显示字符串。对于允许非 UTF-8 路径的系统，启动检查和后续代理可能定位到不同位置。此项为源码核对。路径转换在基线已存在，建议由 host / 网关路径所有者在部署联验时核实，卡内计数未重复计入。

## 5. 复评与后续联验

首次独立评审。FX-1a 复评先核对两条旧卷身份分支及原生产配置形状，再重跑本地闸门。现有真实 host 在 `host/src/http.rs:496` 返回 `version/config`、未提供首装字段；网关可服务明确已有的身份，缺字段不会启动首装。模拟 host 的 `first_setup_pending=true` 只证明网关能显示首装状态，`src/service.rs:247` 对合法表单返回 `503 module_unavailable`，身份快照保持未配置。真实新卷的可信记录由 G2 对接，条件持久写入与记录消费由 C15 提供，FX-1d 接通成功建号。并发提交、中断恢复、成功后的 host / 网关重启与 Python 回退均未在本次执行。

## 自查

| 轮次 | 量 | 质 | 关联 | 方式 |
|---|---|---|---|---|
| 第 1 轮，未满 20 轮对话 | 仅列卡内问题及必要的交接边界 | 标明静态结论、独立执行、夹具代替范围及未执行项 | 对齐 R1-01、04、08 | 按旧卷来源、实际结果、修正判据分列 |
| 第 2 轮，未满 20 轮对话 | 保留两轮裁定和对应源码 | 区分真实网关、受信替身与尚待实机验证的能力 | 逐项回应首评与 CCR-008 | 说明哪些问题在本卡关闭，哪些仍是发布条件 |
