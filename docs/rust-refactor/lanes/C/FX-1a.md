# FX-1a · 网关管理员启动判定、SDK 链接与本地 JSON

> C 车道，修复实现，M。工作树 `fx1a-gateway-8dc4c3`，分支 `claude/fx1a-gateway-8dc4c3`。起点 `a61a8e8`，当前受测源 `71c90b9`，集成基线 `a47109a`。CCR-006 与 CCR-008 的消费侧已返修，等待独立复评。

## 0. 计划

### 0.1 规则与测试

| 评审项 | 普通回归夹具 | 应观察到的结果 |
|---|---|---|
| R1-01 | 正常首次安装、完整环境预配、磁盘哈希与环境明文同时存在 | 首装向导可建号；环境预配可正常登录；磁盘哈希优先；既有账号建号仍为 409 |
| R1-01 | 读失败、无效 JSON、未知配置状态 | 在绑定公开监听前报告错误；不会向向导发布 `auth_configured: false` |
| R1-04 | 正常签发媒体、下载 token，对值按 SDK 形式编码 | 播放和封面正常；下载首次成功、再次拒绝；查询解码一次，同名取末值，上游 target 与其余绑定字节可逐字核对 |
| R1-08 | 已知长度与分段的普通 JSON、极小的测试字节预算 | 等于预算时成功，超过预算时 413，并停止读取后续片段；原有 422 信封继续有效 |

### 0.2 规格抽查

| 规则 | 冻结源码 | 核对 |
|---|---|---|
| 默认管理员字段为空 | `backend/app/config.py:75-77` | 一致 |
| 用户名和口令材料按非空判断 | `backend/app/config.py:106-107` | 一致 |
| 读入配置时只在文件存在时打开 | `backend/app/config.py:158-162` | 一致；并不能据此区分曾经存在的文件 |
| 非空磁盘用户名覆盖环境值 | `backend/app/config.py:167-169` | 一致 |
| 明文口令仅来自环境 | `backend/app/config.py:169` | 一致 |
| 密码材料以哈希优先 | `backend/app/auth.py:9` | 一致 |
| 未初始化登录返回 409 | `backend/app/routers/auth.py:22-23` | 一致 |
| 已初始化建号返回 409 | `backend/app/routers/auth.py:31-32` | 一致 |
| `need_auth` 始终为真 | `backend/app/routers/auth.py:44` | 一致 |
| 非空查询 token 优先于媒体请求头 | `backend/app/security.py:130` | 一致 |

### 0.3 契约缺口与裁定（CCR-006）

B8 §4.4 要求正当首次部署能建号。R1-01 要求配置缺失且管理员状态无法确定时关闭建号。现有 host 的 `ConfigFile::load` 将 `NotFound` 归为默认配置（`rust/services/host/src/config.rs:411-425`），`bootstrap_with_token` 先加载配置，再打开日志和 `runtime.db`，随后才创建 supervisor（`bootstrap.rs:199-238`）。supervisor 的既有传参见 `supervisor.rs:383-419`。网关据此能识别完整的环境预配，能拒绝读取与解析失败，但无法区分以下两个正常运维场景：

- 新数据卷第一次启动，尚无 `config.json`，没有环境预配；
- 曾使用的实例缺少 `config.json`，同样没有环境预配。

两者都可有 host 刚生成的日志、数据库与内部令牌。简单统计目录项、检查某个数据库文件或仅检查父目录存在，均不能证明管理员尚未创建。只用显式空配置作为建号依据则需要定义实际首次部署由谁提供该配置。总协调于 `eb832c9` 明确由部署初始化与 host 持有首装记录。[CCR-006](../../ccr/CCR-006-first-setup-authority.md) 约定受保护的 `GET /internal/config` 响应顶层有可选布尔 `first_setup_pending`。网关读取资格；host 写入时必须再确认资格、原子保存凭据并消费记录。

#### 首评返修：既有环境预配的来源证明（CCR-008 已批准）

冻结 `config.py:174-190` 的保存逻辑会把环境用户名和空哈希保存到盘上；`auth.py:19-28` 以环境口令验证。该正常旧卷与旧配置恢复后的文件可以逐字相同。现有 `/internal/config` 仅提供当前配置快照与版本；CCR-006 的 `first_setup_pending` 只表达首次建号资格，两个值都不能证明当前这对环境用户名、口令曾被此实例使用且尚未撤销。

首轮提出的契约请求如下。总协调于 `a47109a` 批准并定稿 [CCR-008](../../ccr/CCR-008-legacy-env-admin-migration.md)，具体端点、修订消费和当前联验状态见 §4。

- **生产者**：可信本地迁移流程在能够验证旧实例身份且配置来源、代次可靠时，将“当前实例、账号、有效凭据校验材料、代次”登记在 host 专属存储中。缺少可信来源时进入本地恢复；找不到旧记录、仅从恢复后的 `config.json` 和环境重新比对均不能补发。host 在改密、替换账号和恢复时撤销旧资格，回滚旧备份不得恢复其有效性。
- **消费者及建议形态**：只在旧版磁盘用户名非空、哈希明确为空，且磁盘用户名与完整环境预配的用户名完全相同时，网关才可请求受保护的、仅限本实例网关的校验。建议由 host 在本地 UDS 上核对网关提交的候选用户名、候选口令与可信迁移记录，返回请求对应的 `verified: true|false`；候选值不进入 URL、日志、事件、普通模块配置响应。host 的肯定答复绑定实际请求中的账号和口令、当前实例及未撤销代次。若使用其他传输或字段，须提供等价绑定，不能只证明同名用户名。并发改密、恢复与旧应答失效由生产者和消费者在联验中核对。
- **失败与兼容**：旧 host、缺字段、响应格式错误、无记录、已撤销、账号或口令不匹配、代次冲突一律拒绝此类旧卷启动并提示本地迁移或恢复。肯定回复只授权这对既有预配凭据登录，重复建号仍为 409；继续用原 `user:auth_pass` 签名材料以保持合法既有 token 兼容。持久哈希始终优先。普通 `{}` 或显式双空凭据的已有文件不属于此历史数据形状。只有实际 `NotFound` 才走 CCR-006 的无文件预配分支。

### 0.4 规格勘误

B8 §6.4 第 3 条概括 `auth_password_hash` 的空字符串不会覆盖环境值。冻结 `config.py:167-170` 的 `elif` 实际只排除 `auth_user` 和 `auth_pass`，显式空字符串形式的 `auth_password_hash` 会落入 `setattr`。本实现保留该覆盖顺序。判断能否进入首装时仍检查原始环境字段，半份环境身份不会授权建号。

### 0.5 范围

公开白名单、签名格式、SDK 和上游原始请求目标保持现有契约。R1-02 的凭据持久化属于 FX-1d。首装权威记录与写入由 C15 提供，消费后的持久建号由 FX-1d 接入，G2 负责新卷初始化。

### 0.6 文件计划

网关 `src/main.rs` 的启动凭据读取、`src/service.rs` 的请求边界及其私有辅助模块、本 crate 的回归测试。新文件每个预计少于 200 行，不新增第三方依赖。现有 `service.rs` 已超过 800 行，本次计划通过移出局部读取逻辑缩短它。

### 0.7 风险与规模

最大不确定性为已有卷与新卷的区分。查询解码需保留原始签名绑定，JSON 读取需按实际片段累计。规模 M，首次安装判据跨越本卡写入范围时单列 CCR。

## 1. 进展

- 2026-11-28　核对 C5 评审、B8、冻结配置与网关、host 启动链；记录首次安装契约缺口。

- 2026-11-28　真实网关进程、UDS 模拟 host、进程内媒体模块与微小正文预算先写回归；首轮 7 项出现 6 个预期红灯。补充重复查询键及建号未持久化的红灯后实施修复。
- 2026-11-28　网关在监听前判定磁盘管理员、环境预配、可信待首装与未知状态。配置解析、文件类型、身份类型或匹配出错时不加载管理员默认值；拒绝日志不输出凭据。账号正常时重复建号沿用 409。有效首装记录当前只能显示向导，提交合法表单返回既有 `503 module_unavailable`（host），且没有账号状态变更或 token 返回。
- 2026-11-28　查询按表单规则解码一次，同名取末值；原始 URI 保持透传；绑定只移除实际出示的末个 `dl`。本地 JSON 复用 Axum 默认 2 MiB 字节限制，限额内保留原有 422 结构；固定长度及未知长度的分段正文均在超额时返回 413。代理上传继续流式转发。
- 2026-11-28　静态审查后新增缺文件但 host 已知旧身份、环境仅有哈希、残缺磁盘身份、损坏哈希、下载链接已有同名参数的回归。磁盘身份完整时直接采用持久哈希；数据根与 host socket 路径按原生 OS 路径读取。

## 2. 验收证据

在此工作树的 `rust/` 下运行，`MT_NET_OFFLINE=1`。实现提交 `8b3639f`，基线 `ed644d7`（含已批准的 CCR-006）。

**测试先行的输出节选**

```text
$ cargo test -p gateway --test startup_auth --test local_requests --locked --no-fail-fast
test local_json_enforces_the_budget_while_reading_frames ... FAILED
  left: 409
 right: 413
test sdk_media_links_reach_playback_and_artwork_with_original_target ... FAILED
test sdk_download_link_retains_raw_binding_and_is_single_use ... FAILED
  left: 401
 right: 200
test complete_environment_admin_can_log_in_with_or_without_a_file ... FAILED
test only_explicit_disk_fields_and_authoritative_host_pending_enter_setup ... FAILED
test unreadable_or_malformed_config_refuses_start_even_with_env ... FAILED
test saved_hash_and_user_take_precedence_over_environment ... ok

$ cargo test -p gateway --lib query_lookup_decodes_names_and_values_once_and_takes_the_last
  left: Some("a")
 right: Some("b +%3A")
$ cargo test -p gateway --test auth_flow an_uninitialised_install_issues_no_tokens
  left: 200
 right: 503
```

**针对性回归**

```text
$ cargo test -p gateway --test local_requests --test startup_auth --locked --no-fail-fast
test local_json_enforces_the_budget_while_reading_frames ... ok
test sdk_download_link_retains_raw_binding_and_is_single_use ... ok
test sdk_media_links_reach_playback_and_artwork_with_original_target ... ok

$ cargo test -p gateway --test startup_auth --locked
test pending_requires_empty_environment_credentials ... ok
test a_non_utf8_location_never_selects_another_identity_source ... ok
test missing_file_needs_complete_env_and_no_known_host_identity ... ok
test only_explicit_disk_fields_and_authoritative_host_pending_enter_setup ... ok
test complete_environment_admin_can_log_in_with_or_without_a_file ... ok
test unreadable_or_malformed_config_refuses_start_even_with_env ... ok
test saved_hash_and_user_take_precedence_over_environment ... ok
```

**本地闸门**

```text
$ cargo fmt --all --check
$ cargo deny check
advisories ok, bans ok, licenses ok, sources ok
$ cargo xtask check-all
  . totals: 103 rows, 101 handler functions, 11 public rows
all 6 checks passed. Red lines 1-4 are clean; the public allowlist and the route counts match contracts/routes.yaml.
$ git diff --quiet refs/heads/rust-refactor...HEAD -- ../backend
$ git diff --check refs/heads/rust-refactor...HEAD
```

上述两个 Git 检查和格式检查静默返回 0。`cargo test -p gateway --locked --no-fail-fast` 在 `8b3639f` 为 223 passed / 0 failed / 0 ignored，包含 `the_b8_matrix_has_no_unexplained_rows` 的 1311 格及金标 token 套件。随后又为原生 OS 路径与旧环境口令添加直接回归。对照轮 `cargo test --workspace --locked --no-fail-fast` 出现一次宿主重启 PID 断言，实际输出节选如下。该项单独复跑已通过。

```text
test the_exit_watcher_reports_a_killed_child_and_the_backoff_restarts_it ... FAILED
thread 'the_exit_watcher_reports_a_killed_child_and_the_backoff_restarts_it' (48564001) panicked at services/host/tests/wiring.rs:311:58:
new pid
test result: FAILED. 3 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.04s
$ cargo test -p host --test wiring the_exit_watcher_reports_a_killed_child_and_the_backoff_restarts_it --locked
test the_exit_watcher_reports_a_killed_child_and_the_backoff_restarts_it ... ok
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 3 filtered out; finished in 1.06s
```

最终套件在包含原生 OS 输入回归的工作树上实跑，网关 **224 passed / 0 failed / 0 ignored**，全工作区 **1360 passed / 0 failed / 1 ignored**。唯一 ignored 是原有 schema 生成器。覆盖率按 `cargo llvm-cov` 汇总的 Lines 列计算，网关 **92.94%**，其中 `startup_auth.rs` **93.04%**。

```text
$ cargo clippy --workspace --all-targets --locked -- -D warnings
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.56s
$ cargo test --workspace --locked --no-fail-fast
test write_schemas ... ignored, generator: run with --ignored to rewrite contracts/*.schema.json
test the_exit_watcher_reports_a_killed_child_and_the_backoff_restarts_it ... ok
$ cargo llvm-cov -p gateway --locked --summary-only --fail-under-lines 80
startup_auth.rs                   227                22    90.31%          15                 1    93.33%         115                 8    93.04%           0                 0         -
TOTAL                            6577               496    92.46%         456                44    90.35%        3967               280    92.94%           0                 0         -
```

共享笔记中的 `FX-1a-8b3639f-evidence.tar.gz` 包含原始验收日志，SHA-256 为 `5fb904c5e19e8cb144545595eabecdf2c4ba06b412a33da2a6f0ae50da91c144`。

R1-04、R1-08 的路由验收完成；R1-01 读取侧已用真实网关与模拟 host 验收。实际新卷资格产生、原子保存与消费、成功建号后的重启及还原、并发与中断仍须 C15 / FX-1d / G2 联验。

## 3. DIFF / CCR

沿用 DIFF-003、004、006。CCR-006 由总协调登记并批准，本卡实现读取侧；R1-01 端到端待联验。

## 4. 评审回复

已静态复核凭据来源、SDK 查询绑定和软字节预算，修正事项与验收结果见 §2。独立卡级评审由总协调派发。

### 首评 `41ade95` 的返修

| 项目 | 处理与验收边界 |
|---|---|
| FX1a-R1-01 · CRITICAL | 将纯环境凭据的选择限定到文件读取明确返回 `NotFound` 的分支。显式双空字段和 `{}` 均不接纳环境身份；对无 host、host 双空且 pending 真/假、host 记得已有身份分别断言监听前退出。缺文件并有完整环境的正常登录仍通过。 |
| FX1a-R1-02 · HIGH | 冻结版 `save_config` 的十键普通配置已建回归。磁盘用户名与环境同名但哈希为空，旧 host 或带 `first_setup_pending: false` 的 host 都无法佐证该口令未撤销，当前启动失败并提示迁移或恢复。该轮未实现肯定式兼容。随后获批 CCR-008，消费侧结果及尚未完成的真实迁移联验见下节。 |
| FX1a-R1-03 · LOW | 播放与封面的正常链接各自使用 SDK 的单个编码 token。重复键另用一条查询验证末值语义；三条都断言响应字节与上游原始 target。 |

```text
$ cargo test --locked -p gateway --test startup_auth existing_empty_config_cannot_reactivate_environment_credentials
[修复前]
test existing_empty_config_cannot_reactivate_environment_credentials ... FAILED
assertion failed: start(dir.path(), &env, None).await.is_none()
$ cargo test --locked -p gateway --test startup_auth --test local_requests --no-fail-fast
[修复后]
test existing_empty_config_cannot_reactivate_environment_credentials ... ok
test a_saved_environment_username_without_trusted_migration_requires_recovery ... ok
test missing_file_allows_a_complete_environment_admin_to_log_in ... ok
test sdk_media_links_reach_playback_and_artwork_with_original_target ... ok
test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
test result: ok. 9 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.87s
```

**返修源 SHA `f4bed865f575d674c83bef3465289781c0e5a933`**，集成基线 `379c25d`。该源提交的完整网关套件 **226 passed / 0 failed / 0 ignored**，B8 回放 1,311 格。整个 Rust 工作区 **1362 passed / 0 failed / 1 ignored**，唯一忽略项为现有 schema 生成器。格式、Clippy、依赖与架构闸门全部通过，冻结区和共享契约比对为空。

```text
$ cargo fmt --all --check
$ cargo clippy --workspace --all-targets --locked -- -D warnings
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 1.25s
$ cargo test -p gateway --locked --no-fail-fast
test the_b8_matrix_has_no_unexplained_rows ... ok
$ cargo test --workspace --locked --no-fail-fast
test write_schemas ... ignored, generator: run with --ignored to rewrite contracts/*.schema.json
$ cargo deny --frozen check
advisories ok, bans ok, licenses ok, sources ok
$ cargo xtask check-all
all 6 checks passed. Red lines 1-4 are clean; the public allowlist and the route counts match contracts/routes.yaml.
$ cargo llvm-cov -p gateway --locked --summary-only --fail-under-lines 80
startup_auth.rs                   242                26    89.26%          16                 1    93.75%         124                 8    93.55%           0                 0         -
TOTAL                            6592               500    92.42%         457                44    90.37%        3976               280    92.96%           0                 0         -
```

本轮 8 份原始日志存于共享笔记 `FX-1a-r2-f4bed86-evidence.tar.gz`，SHA-256 `16b1eb698f2cd2bc38e8c7561e491f67122a09179e801fa0182fbab7ede9c56b`。这是 CCR-008 获批前的返修记录；CRITICAL 的独立复评与 HIGH 的最新边界见下节。

### CCR-008 消费侧返修

`credentials` 从临时十键配置进入 `StartupAuth::router` 的良性回归覆盖正常旧卷。仅在磁盘显式非空用户名、空字符串哈希、完整同名环境预配、无冲突哈希时提交本地候选。候选不取自公开请求。受信适配器须来自 C14 的本实例双向通道，本轮用进程内替身实现同一接口。适配器在出示候选前提供已认证的网关代次、不可续用的有限期限及撤销通知。普通 `InternalClient` 没有实现此接口，生产装配明确不提供替代通道。旧 host 模拟器上放置肯定字段时，真实网关仍在监听前退出，模拟器收到 **0 个请求**。

专用适配器异步 POST `/internal/auth/verify-legacy-env`，正文仅含 `username`、`password`。只有 HTTP 200、`verified: true`、非负整数 `auth_revision` 与已订阅的活跃修订相符，才生成绑定该修订的路由。撤销、断连或期限到达会取消等待中的校验；在路由组装及监听启动时再次检查原证明。修订保护同时覆盖待收正文的请求、受保护的响应帧和运行中的监听器。出示一次的证明不能通过延长时钟、恢复旧修订号或更换网关代次继续使用。已失效进程退出，重新启用须重新核验。普通公开资源及 CORS 预检不依赖旧管理员身份。旧预配账号改密在 host 的原子写入接好前保守返回 503。

正向验收包括真实网关路由上的登录成功、重复建号 409、按冻结材料 `username:auth_pass` 签发的旧会话和媒体 token 继续有效。负向和并发验收覆盖缺字段、错误类型、拒绝回复、缺少适配器、错代次、迟到回复、待收正文时撤销、活动受保护流中断、通道无回复后断开、已过期的证明不能因同修订的新证明而复活。候选、签名材料和迁移证明均未写入日志或配置。

本次对照中，未接生产的受信适配器使用同步替身的第一版无法主动唤醒挂起的读取，响应头返回后的媒体帧也缺少修订检查。普通分段夹具先出现 `revocation wakes a pending read: Elapsed(())` 与 `assertion failed: response.body_mut().frame().await.unwrap().is_err()`，修正后两项通过。专项评审有一次额外运行既有套件及其临时 UDS 夹具；最终闸门与覆盖率取本卡在源提交上的实跑记录。

**仍待生产联验**：C14 的对端及代次验证、C15 的权威证明生成和撤销、G2 在受控升级时核实原实例，及改密/恢复/重启竞争。消费者替身通过不能解除真实旧卷自动升级的发布阻断。真正新卷首次建号继续按 CCR-006 由 C15 / FX-1d / G2 联验。普通双监听的优雅停机排空仍为既有 R1-19，超出本卡范围。

实现及测试源 SHA 为 `71c90b94781fd46d12836623163f20a10cf64524`。测试专用的 Tokio `test-util` 用于冻结时钟，未增加运行时依赖，锁文件无变更。测试先确认读正文的任务已经挂起再撤销或推进时钟；只断开通道的用例额外断言结束时仍早于原期限。两者均能独立核对唤醒原因。最终版统一了修订保护与实际路由分派的路径规范化入口。

```text
$ cargo test -p gateway --bin mt-gateway --test startup_auth --locked
test startup_auth::legacy_tests::mismatched_or_partial_environment_is_never_posted ... ok
test startup_auth::legacy_tests::lost_trusted_channel_cancels_a_pending_verification_before_activation ... ok
test startup_auth::legacy_tests::only_current_typed_positive_reply_can_activate ... ok
test startup_auth::legacy_tests::revocation_during_body_read_and_expiry_block_new_auth_decisions ... ok
test startup_auth::legacy_tests::expired_proof_wakes_idle_work_and_needs_fresh_verification ... ok
test startup_auth::legacy_tests::revoking_a_legacy_revision_stops_protected_response_frames ... ok
test startup_auth::legacy_tests::trusted_migration_preserves_login_and_existing_token_families ... ok
```

该轮两次默认并发全量运行（`0612428`、`71c90b9`）均为 1369 passed / 1 failed / 1 ignored；两次均为宿主的同一个 PID 断言。原始实现源 `97e0f26` 上的对照全量为 1370 passed / 0 failed / 1 ignored。该用例在等待模块进入 Starting 后立刻读取 PID，位于 `services/host/tests/wiring.rs:307-311`。卡内未更改 host 或放宽断言。该失败原文节选如下。

```text
test the_exit_watcher_reports_a_killed_child_and_the_backoff_restarts_it ... FAILED
thread 'the_exit_watcher_reports_a_killed_child_and_the_backoff_restarts_it' (49254538) panicked at services/host/tests/wiring.rs:311:58:
new pid
test result: FAILED. 3 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.03s
```

在最终源 `71c90b9` 单独复跑该宿主用例为 `1 passed; 0 failed; 0 ignored; 3 filtered out`。网关完整回归 **234 passed / 0 failed / 0 ignored**，包括 B8 的 1311 格。网关行覆盖率 **93.56%**，新增 CCR-008 消费边界 **97.93%**。格式检查、公开路由/架构、完整依赖审计、Clippy 及冻结区比对均为绿。

```text
$ cargo fmt --all --check
$ cargo clippy --workspace --all-targets --locked -- -D warnings
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.33s
$ cargo test -p host --test wiring --locked the_exit_watcher_reports_a_killed_child_and_the_backoff_restarts_it
test the_exit_watcher_reports_a_killed_child_and_the_backoff_restarts_it ... ok
$ cargo test -p gateway --locked --no-fail-fast
test the_b8_matrix_has_no_unexplained_rows ... ok
$ cargo deny --frozen check
advisories ok, bans ok, licenses ok, sources ok
$ cargo xtask check-all
all 6 checks passed. Red lines 1-4 are clean; the public allowlist and the route counts match contracts/routes.yaml.
$ cargo llvm-cov -p gateway --locked --summary-only --fail-under-lines 80
startup_auth/legacy.rs            229                 8    96.51%          20                 0   100.00%         145                 3    97.93%           0                 0         -
TOTAL                            6941               505    92.72%         487                39    91.99%        4208               271    93.56%           0                 0         -
```

最终源 `71c90b9` 单线程工作区复跑也出现同一个 `new pid` 断言（1369 / 1 / 1）。同一 SHA 最后一次完整默认并发命令 `MT_NET_OFFLINE=1 CARGO_NET_OFFLINE=true cargo test --workspace --locked --no-fail-fast` 返回 **0，1370 passed / 0 failed / 1 ignored**，包括上述 host 用例；唯一忽略项是既有 schema 生成器。`services/host/tests/wiring.rs` 与 `a47109a` 的 Git blob 相同。未申请豁免，保留失败轮原文。

本轮 17 份红绿日志与闸门原文存于共享笔记 `FX-1a-CCR008-71c90b9-evidence.tar.gz`，SHA-256 `309cfebe690ecfafdd4b5ad7e4b803ecee320a7fd3324862658f74c6762333e2`。本轮消费侧验收交独立复评；FX1a-R1-01 的 CRITICAL 及 FX1a-R1-02 的 HIGH 均由独立评审决定是否关闭。

## 5. 卡外发现

R1-02 由 FX-1d 处理。R1-14 的 422 类型与偏移等已有差异仍在 C5 评审清单；本卡保留预算内原有响应。
