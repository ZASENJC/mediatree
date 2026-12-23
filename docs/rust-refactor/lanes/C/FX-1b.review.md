# FX-1b 网关 HTTP 流式代理独立评审

## R3-01 专项收尾复核 · 整卡通过

**2026-11-28，FX-1b 通过。CRITICAL 0 · HIGH 0 · MEDIUM 0 · LOW 0。** 第三轮唯一剩余项 R3-01 关闭，R2-01～06 复验通过。网关 328 项通过，行覆盖率 94.35%。完整工作区复跑 1487 项通过、1 项既有忽略。本轮签署适用于受审提交，合并后的组合态由总协调按 ADR-016 验收。

**受审对象**为 `423e80d3358dd9d3c266e5f2fa49c275437a2465`，直接父提交 `47cd701`，独立评审工作树的 `rust/services/gateway` 树为 `3d96e1219aa1ec5d054a01ff11eccb0c9094402b`。第三轮原签署保存在 `refs/heads/rr/review-FX-1b-gateway-streaming-r3` @ `2938509`。本次按 `10-orchestration.md` §6.3 复核唯一剩余 HIGH，重跑整卡验收与本地闸门。

### R3-01 · 已确认停服后的 503 首头时限 · 关闭

用第三轮相同的独立夹具，经正式 `build_router` 发出一个通过鉴权的 `GET /api/stream/5`。路由表已确认 playback 不可用，忙态由直接持有一个逻辑许可构成。上次 gzip-only 忙态在虚拟时钟 9,999 ms 仍无响应头，10,001 ms 检查时才取得 `503`。同一断言在本次源码上首次检查（0 ms）即通过，满足 `04-hot-swap.md` §7 的一秒时限。下表为本轮网关路由测试的响应头计时，随后实际读取正文。C9 另验从进程崩溃到路由感知与恢复的整机耗时。

| 客户端接受的编码 | API 许可 | 取得 `503` 响应头 | 客户端读到的正文 |
|---|---|---:|---|
| 仅 gzip | 忙 | 0 ms | 空，无 `Content-Type` 和 `Content-Encoding` |
| 仅 gzip | 空闲 | 0 ms | gzip 解压后与原 79 字节错误 JSON 逐字节相同 |
| identity | 忙 | 0 ms | 原错误 JSON，含 `module_unavailable` 和模块名 `playback` |
| 仅 br | 忙 | 0 ms | 空，无 `Content-Type` 和 `Content-Encoding` |

四种响应均保留 `Vary: accept-encoding` 与 `Access-Control-Allow-Origin: *`。反向对照覆盖协商层和正式路由。独立的本地 UDS 上游在路由表中为 ready，返回相同的 `503` 与 79 字节 JSON。夹具确认请求已占用等待名额，再推进虚拟时钟两秒，响应仍在等待。释放许可后，客户端取得完整 gzip 正文，解压与原文相同，并保留 `Retry-After: 17`、`Cache-Control: private`、CORS 和 Vary。既有测试另验证普通 10 秒等待上限、25 ms 路由期限及认证挑战字段。

Rust 与安全专项均核对了标记边界。`service.rs:439` 只在 `Resolution::Unavailable` 写入 `OfflineModule`。`compression/streaming.rs:101` 遇到此标记立即尝试取得许可，只有成功才设置 gzip 头并将许可交给编码器。`service/representation.rs:101` 在编码无法开始时恢复原错误状态与控制头。普通代理转发失败的 `service.rs:540` 返回相同信封，继续走 `gateway.rs:160` 的有界等待。

### R2-01～06 复验

| 原问题 | 本轮独立验收结果 |
|---|---|
| R2-01 慢上传 | 定向测试覆盖直连、网关 TCP/UDS。上轮独立 HTTP 夹具的 12 个对照也通过。客户端读完 `204/206` 再等待 1.4 秒补传，模块收齐 `ab`。明确断开时只收到 `a`。首轮双向 `200` 夹具在直连与网关 TCP 上均读到 `ready`、`done 2` 和正常结束。 |
| R2-02 停服错误、R2-03 最终 SPA | 真实网关 21 次 HTTP 请求覆盖停服、已登录及未登录的 SPA GET/HEAD 与预检。仅 3 次需要访问上游 `/api/version`。停服三种编码报价均得 `503`，已有重试及缓存字段得以保留。 |
| R2-04 稀疏 304、R2-05 日期与 Range | 预编码 Range 直连与网关各 14 个请求、各调用上游 14 次。普通日期矩阵 18 个请求及 10 个对照逐次检查，合计调用上游 28 次。独立双条件对照中，标签优先于日期，两侧响应字节与调用数一致。 |
| R2-06 本地资源存在性 | 现存及缺失静态文件带 `Range` 和 `If-None-Match: *` 的 GET/HEAD 均符合预期，4 次请求合计上游调用 0 次。 |

### 本轮 ADR-016 闸门

主评审在本机对受审源码使用 `MT_NET_OFFLINE=1 CARGO_NET_OFFLINE=true`，沿用第三轮评审专用编译缓存。`cargo deny` 使用本机公告缓存。定向测试、网关全套、工作区和覆盖率运行包含重复用例，以下计数分列。

```text
$ cargo fmt --all --check
[无输出，退出 0]
$ cargo check --locked -p gateway
[退出 0]
$ cargo clippy --workspace --all-targets --locked -- -D warnings
[退出 0]
$ cargo test --locked -p gateway --lib service::representation::error_admission_tests -- --nocapture
[3 passed / 0 failed]
$ cargo test --locked -p gateway --test slow_upload_http --test range_conditions --test final_representation --test proxy_transport --test duplex_http --test representation --no-fail-fast -- --nocapture
[62 passed / 0 failed]
$ cargo test --locked -p gateway --no-fail-fast
[328 passed / 0 failed / 0 ignored]
$ cargo deny --frozen check
advisories ok, bans ok, licenses ok, sources ok
$ cargo xtask check-all
all 6 checks passed. Red lines 1-4 are clean; the public allowlist and the route counts match contracts/routes.yaml.
$ cargo llvm-cov --locked -p gateway --summary-only --fail-under-lines 80
TOTAL                             8824               591    93.30%         696                50    92.82%        5432               307    94.35%           0                 0         -
```

**工作区首跑**为 1486 通过、1 失败、1 既有忽略。`host` 的 `a_killed_child_is_restarted_in_a_new_generation` 在 `services/host/tests/supervision.rs:211` 断言历史记录数时只读到第一代。它此前已确认内存中为第二代。宿主在 `supervisor.rs:1008` 先更新代次，随后在 `:1032` 写入启动记录，测试在两处之间读取符合这次观察。`host` 源码树与集成基线相同。

```text
thread 'a_killed_child_is_restarted_in_a_new_generation' (51309110) panicked at services/host/tests/supervision.rs:211:5:
generations: [GenerationRecord { module: "catalog", generation: 1, state: "crashloop", started_at: "2026-11-28 09:32:45", stopped_at: Some("2026-11-28 09:32:45"), exit_code: None }]
```

该宿主断言单独复跑通过。相同源码和命令的全工作区复跑通过，唯一忽略项为既有 schema 生成器。此次签署使用全量复跑结果，未使用 ADR-016 的历史豁免。

```text
$ cargo test --locked -p host --test supervision a_killed_child_is_restarted_in_a_new_generation -- --exact --nocapture
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 7 filtered out; finished in 1.02s
$ cargo test --workspace --locked --no-fail-fast
[1487 passed / 0 failed / 1 ignored]
test a_killed_child_is_restarted_in_a_new_generation ... ok
test the_exit_watcher_reports_a_killed_child_and_the_backoff_restarts_it ... ok
test write_schemas ... ignored, generator: run with --ignored to rewrite contracts/*.schema.json
```

独立证据已存入共享笔记 `FX-1b-review-final-423e80d-local-gates.tar.gz`，含 26 份日志及 10 份夹具文件，SHA-256 `2dd20f09302c70bc2b798b92aea7d36a370fbf69581a584669fd09fe93015d40`。另行核验作者归档 SHA-256 为 `811756926575be36a1402c93b53c9812b2150a4e52c0b75bdbeb0414347814ea`。受审提交与集成分支的共同起点为 `d306128`，本轮核对时 `refs/heads/rust-refactor` 为 `f19d954`，期间该分支网关目录无变动。评审分支相对 `423e80d` 仅新增本报告。

## 第三轮正式复评 · 阻断（历史）

**2026-11-28，CRITICAL 0 · HIGH 1 · MEDIUM 0 · LOW 0。** 第二轮六项原始失败对照现均通过。慢上传已可独立于最终应答完成，模块停服也会保留 `503`。剩余阻断是停服应答的时限：已确认 playback 不可用、客户端只接受 gzip、API 编码许可暂不可用时，网关在 1 秒内仍未返回响应头。业务规范要求此时 1 秒内返回 `503`，见 `04-hot-swap.md:110`、`08-verification.md:48`。

| 签署依据 | 核对结果 |
|---|---|
| 作者分支与源码 | `refs/heads/rr/C-FX-1b-gateway-streaming` @ `47cd701560971df91ee62e1ad3b75a78c1f61c3c`。产品 `e63ea4ca80e23442385247e1c2c2c82bcf468407`，作者末提交只更新 `FX-1b.md`。两者及当前评审源的 `rust` 树均为 `ea25ba72c0f4b6efdc6c6231d40138528b0ba68f`。 |
| 基线与归属 | 相对 `d306128` 核对完整作者差异，第三轮返修为 `4507f08..e63ea4c`。首两轮签署分别保留在 `refs/heads/rr/review-FX-1b-gateway-streaming-r1` @ `87963e0` 和 `refs/heads/rr/review-FX-1b-gateway-streaming-r2` @ `d783961`。本轮只更新本报告。 |
| 验证方法 | Rust 和安全专项独立静态读审。主评审从新目录编译正式二进制，重用前两轮的独立夹具，另补分块上传、组合条件 Range 和虚拟时钟检查。作者提供的两份标准库脚本读取源码并校验归档后，在相同二进制上另行运行。 |

### R2-01 至 R2-06 逐项裁定

| 第二轮编号 | 第三轮结论 | 本轮实际观察 |
|---|---|---|
| R2-01 · 提前 `204/206` 与慢上传 | **关闭** | 直接模块、网关 TCP、网关 UDS 均以模块已写完最终响应作为计时起点。无论先等 1.4 秒再补尾，还是客户端先读完应答再等 1.4 秒补尾，定长请求的模块均实际收到 `ab`；客户端主动关闭时只收到 `a`。另用主评审的分块上传夹具验证 204 与 206，先读到 HTTP 消息结束再补尾同样收齐，断开两种状态均只收 `a`。`proxy/body.rs:180`、`:207` 将余下上传交给持有原输入、上游和原期限的任务，`main.rs:175` 将真实 TCP/UDS 的连接关闭信号传入。 |
| R2-02 · 停服状态和控制头 | **状态码与控制头关闭；时限另记 R3-01** | 真实网关对缺席的 playback 在 identity、gzip-only、没有可接受正文的三种报价均返回 `503`，依次为原错误 JSON、可解码成同一 JSON 的 gzip、空正文。上游已有 `Retry-After: 120` 和 `Cache-Control: no-store, no-transform` 时均保留。编码许可等待到期、短路由期限到期时保留原状态、重试/挑战字段的可控夹具也通过。 |
| R2-03 · 最终 SPA | **关闭** | 已登录和未登录打开 `/favorites`，正式 TCP 对 GET/HEAD 按最终 HTML 协商，gzip 可解压回原文，identity 长度正确，无法满足报价返回空 `406`。`Vary: Accept-Encoding`、HEAD 空正文、SPA 特有 CORS 行为与普通 API/预检回归均通过。 |
| R2-04 · 预编码稀疏 304 | **关闭** | 对先前取得的同一预编码资源，匹配标签后无论区间有效或越界都得到 `304`。源站省略编码字段时保持省略，显式编码时保留；两者都保留与对应 200 一致的 ETag、修改日期、缓存控制和 Vary。 |
| R2-05 · 日期先于 Range | **关闭** | 匹配日期返回空 `304`；陈旧日期且范围有效时返回 `206` 和正确的 3 个编码字节。预编码直连及经网关各 14 个 GET，每个均只调用源站一次。另以相冲突的标签与日期实测，两条路径均由标签决定 `304` 或 `206`。`compression/metadata.rs:44` 将条件与区间一起交给源站。 |
| R2-06 · 本地静态存在性 | **关闭** | `Range + If-None-Match: *` 对已存在 CSS 的 GET/HEAD 返回 `304`、空正文和原缓存策略；缺失 CSS 返回 `404`。这 4 个请求总共调用上游 0 次。此处验收存在性和条件优先级。 |

### R3-01 · HIGH · 已确认离线的模块可能等候编码许可约 10 秒才发出 503

`service.rs:438` 已经知道模块不可用，直接创建本地错误响应，没有为该降级响应附上 1 秒的交付期限。客户端排除 identity、允许 gzip 时，错误信封进入 `service/representation.rs:89` 的编码分支。`compression/streaming.rs:101` 在发头前获取许可。若许可忙而有等待名额，`gateway.rs:156` 使用 `timeouts.rs:70` 定义的 `LOCAL_MS = 10_000`。到期后原错误状态及控制头确实能恢复，故原 R2-02 的状态码问题已解决。用户可见的剩余影响是播放器可能延后约十秒才知道模块已经离线。

**独立单请求对照。** 在仓库外用同一产品源码和同一构建的锁定依赖编译测试壳，只增加评审入口。接入正式 `build_router`、可正常鉴权的客户端和已确认 playback 不可用的空路由表，使用一个逻辑许可及 Tokio 虚拟时钟；没有并发负载，也未启动外部模块。每次只发一个 `GET /api/stream/5`，观察客户端何时能取到响应头。以下是失败检查与三组通过对照的原文：

```text
module=playback check_ms=0 headers=pending
module=playback check_ms=1000 headers=pending
module=playback check_ms=1001 headers=pending
module=playback check_ms=9999 headers=pending
module=playback headers_at_check_ms=10001 status=503 Service Unavailable
offline response headers unavailable at the contract's one-second checkpoint
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 162 filtered out; finished in 0.00s

offline offer="gzip, identity;q=0" permit_occupied=false ms=0 status=503 Service Unavailable
offline offer="identity" permit_occupied=true ms=0 status=503 Service Unavailable
offline offer="br, *;q=0" permit_occupied=true ms=0 status=503 Service Unavailable
```

这是响应头的虚拟时间测量。9.999 秒仍为 pending，10.001 秒检查时已返回；没有把检查时刻当作精确唤醒时间。现有 `expired_encoding_work_keeps_the_original_error_and_retry_fields` 在 10 秒本地预算或 25 毫秒测试期限到达时检查原状态和头字段，没有断言本地生成的模块离线响应何时交付。**返修验收**：对已确认离线的模块，编码空闲时发送可接受的错误信封；若编码不能及时开始，应在 1 秒预算内交付已有 `503`，并保留适用的重试、缓存和 CORS 字段。该结果不代替整机 C9 的崩溃与恢复测试。

### 独立实测的证据边界

- 第二轮主评审夹具 `ordinary_http.py` 的 15 个判断在新二进制上全部通过，首轮标准 Axum 双向 `200` 对照也再次完整读到 `done 2`。新增的 12 次固定/未知长度上传与明确断开检查均通过。
- 普通日期矩阵 18 项和标签/表示等 10 项对照在主评审独立夹具上逐次核实，共 28 次上游调用。另行重跑作者所附夹具，得到相同计数，预编码 Range 直连和网关各为 14/14，四次本地静态请求为 4/0。另一个正式入口夹具完成 21 次 HTTP 请求，其中 3 次访问上游 `/api/version`。
- Rust 专项静态确认上传继续持有原期限，明确断连可取消写入；在模块只关闭响应方向时，网关保留其继续读上传的能力。零期限且双方仍打开的连接可继续等待，实际半关闭后识别完全关闭的时序依赖目标平台。已实测本机 macOS，未验证 Linux 内核上的时序。
- 安全专项提出一个 R2-05 边界：若上游忽略 Range 和日期条件并返回完整预编码 200，网关现保留这个结果。主评审增加直连对照，确认字段均传到源站，两侧都返回逐字节相同的完整 `200`，每次只调用上游一次。按 `03-contracts.md:122` 的透传要求和本卡对照标准，此行为不计为缺陷。
- 本轮没有使用真实媒体数据、外网站点、真实负载、共享缓存或多模块部署。真实 TCP/UDS 证据验证状态和字节；R3-01 的忙时延迟来自单许可、受控时钟夹具。

### 第三轮闸门及证据归档

在 `rust/` 下使用 `MT_NET_OFFLINE=1 CARGO_NET_OFFLINE=true`、独立 `CARGO_TARGET_DIR` 与 `rustup run stable`。下列定向与全量测试重叠，通过数不累加。

```text
$ cargo fmt --all --check
[无输出，退出 0]
$ cargo build --locked -p gateway --bin mt-gateway
[退出 0，真实 HTTP 对照使用此二进制]
$ cargo check --locked -p gateway
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 3.19s
$ cargo clippy --workspace --all-targets --locked -- -D warnings
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 27.12s
$ cargo test --locked -p gateway --test slow_upload_http --test range_conditions --test final_representation --test proxy_transport --test duplex_http --test representation --no-fail-fast -- --nocapture
[62 passed / 0 failed / 0 ignored]
$ cargo test --locked -p gateway --lib expired_encoding_work_keeps_the_original_error_and_retry_fields -- --nocapture
test service::representation::error_admission_tests::expired_encoding_work_keeps_the_original_error_and_retry_fields ... ok
$ cargo test --locked -p gateway --no-fail-fast
test the_b8_matrix_has_no_unexplained_rows ... ok
[326 passed / 0 failed / 0 ignored；B8 矩阵 1311 格]
$ cargo test --workspace --locked --no-fail-fast
[首次：1484 passed / 1 failed / 1 ignored]
test offline_mode_refuses_a_real_connection_and_opens_no_socket ... FAILED
transport must observe the flag
error: test failed, to rerun pass `-p mt-net --test offline_and_redirects`
$ cargo test --locked -p mt-net --test offline_and_redirects offline_mode_refuses_a_real_connection_and_opens_no_socket -- --exact --nocapture
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 4 filtered out; finished in 0.21s
$ cargo deny --frozen check
advisories ok, bans ok, licenses ok, sources ok
$ cargo xtask check-all
all 6 checks passed. Red lines 1-4 are clean; the public allowlist and the route counts match contracts/routes.yaml.
$ git diff --check d306128..47cd701
$ git diff --quiet d306128..47cd701 -- backend contracts fixtures tools/golden frontend docs/rust-refactor/specs rust/Cargo.toml rust/Cargo.lock
[两条均无输出，退出 0]
```

首跑失败发生在 `crates/mt-net/tests/offline_and_redirects.rs:126`，位于实际发请求之前；同一测试进程的 `:122` 和 `:154` 会设置和移除同一个环境变量，存在并行执行顺序影响断言的条件。该目录相对集成基线无改动，未据此推断有请求外发。ADR-016 闸门与另加的 R3-01 产品断言分别记录，不申请豁免。

```text
$ cargo test --workspace --locked --no-fail-fast
[相同源码、相同命令复跑：1485 passed / 0 failed / 1 ignored]
test offline_mode_refuses_a_real_connection_and_opens_no_socket ... ok
test the_exit_watcher_reports_a_killed_child_and_the_backoff_restarts_it ... ok
test write_schemas ... ignored, generator: run with --ignored to rewrite contracts/*.schema.json
$ cargo llvm-cov --locked -p gateway --summary-only --fail-under-lines 80
TOTAL                             8809               592    93.28%         695                50    92.81%        5421               308    94.32%           0                 0         -
```

Lines 覆盖率为网关 **94.32%**、`connection.rs` **96.83%**、`proxy/upload.rs` **85.89%**、`service/representation.rs` **98.40%**。第三轮独立归档 `FX-1b-review-r3-47cd701-local-gates.tar.gz` 含 25 份原始日志和 4 个小型评审夹具，SHA-256 `d562ae039eee8e860541efd149101728a0e0fcf234db7b1849390913f7d4dc77`；作者归档另存，校验值 `9e5fdeacb0f76c44de56b52dc51a88d2d1fac7c3daa74075b15671f7e2ccb6f8`。收尾核对时本地 `refs/heads/rust-refactor` 仍为 `d306128`，作者分支仍为 `47cd701`。第三轮正式复评的剩余项为 R3-01，交总协调按 `10-orchestration.md` §6.3 处置。

## 第二轮复评 · 阻断（历史）

**2026-11-28，CRITICAL 0 · HIGH 2 · MEDIUM 4 · LOW 0。** 首轮两项 HIGH 均已关闭。标准模块现在能收完普通双向上传并交付最终结果，暂停静态下载也给 API 留有独立 gzip 许可。真实 HTTP 对照仍发现两个会影响用户判断的问题：模块提前给出 `204` 后，网关可能截掉它仍在读取的上传；模块不可用时，编码协商可能把 `503` 改成 `406`。此外有四项表示或条件响应问题。六项按根因计数，交叉影响的首评编号不重复累计。

受审作者分支 `refs/heads/rr/C-FX-1b-gateway-streaming` @ `3a3243037f7793e897267e71d105a45be0ebe1eb`，产品源码 `c83b2262bd8ee8f207715886ef725acdb43d2ac6`，集成基线 `0b09fcb`。作者分支相对源码只多任务卡证据，评审工作树、作者分支、产品源码的 `rust` 树对象均为 `85d745bf7a39680261a0c2a9a60237e1b61e8d6f`。按 `10-orchestration.md` §6.3 评审 `4c1b2f7..c83b226` 的返修并重跑验收。首轮签署保留在 `refs/heads/rr/review-FX-1b-gateway-streaming-r1` @ `87963e0`。Rust 与安全专项均独立只读审查，以下运行结果由主评审取得。

### 首轮六项的逐项裁定

| 首评编号 | 本轮裁定 | 核实结果 |
|---|---|---|
| FX1b-01 双向 `200` 尾段 | **关闭** | 同一个锁定版本 Axum 服务先返回 `ready`、收齐 2 字节后返回 `done 2`。首轮失败的原客户端与服务夹具直接复用，直连 UDS 和生产网关 TCP 都读到最终结果及正常 HTTP 结束。正式入口的自动化三方对照也通过。 |
| FX1b-02 编码许可隔离 | **关闭** | `gateway.rs:184` 分成静态与 API 两池，`service/representation.rs:80` 按规范化路径选池，编码许可在发 gzip 头前取得。生产 router 单席夹具停在 CSS 首帧，虚拟时钟前进 121 秒，API 仍用自己的许可返回可解压的 JSON；CSS 最终完整解压，两池许可均归还。有限等待、取消与排队边界也已实跑。 |
| FX1b-03 提前 `204/206` | **保持打开，升为 HIGH** | 模块已结束请求时，标准 HTTP 三方对照均能读完 `204/206`。模块仍在读时，0.15 秒间隔两侧都收到 `ab`，1.4 秒间隔直连仍收到 `ab`、经网关只收到 `a`。对客户端两者均为 `204`。见 R2-01。 |
| FX1b-04 可接受编码 | **部分关闭** | `gzip;Q=0` 正确选 identity；两个字段 `br`、`gzip` 正确选 gzip。小正文禁用 identity、权重、通配和预编码测试通过。模块降级与最终 SPA HTML 仍有例外，见 R2-02、03。 |
| FX1b-05 `Vary` | **部分关闭** | 真实 host 的 GET、HEAD、普通 304 对 identity 和 gzip 均保留 `Origin` 并声明 `Accept-Encoding`；`Vary: *` 用例通过。外层替换的 SPA HTML 缺失该维度，见 R2-03。 |
| FX1b-06 验证器与条件响应 | **部分关闭** | 真实 416 B 资源在 identity 下保留强标签，在 gzip 下返回同一 opaque-tag 的弱标签；普通 GET/HEAD、匹配的标签和日期均返回所选表示的元数据。变换移除源摘要有集成断言。两个预编码 Range 组合及本地静态条件仍不正确，见 R2-04～06。 |

### 返修清单

位置相对 `rust/services/gateway/`，行号对应 `c83b226`。下表六项均经真实 `mt-gateway` TCP 入口核实。上游和资源是临时本地夹具。

| 编号 / 级别 | 普通请求的实际结果 | 原因与返修验收 |
|---|---|---|
| **R2-01 · HIGH**（FX1b-03） | 模块读入首字节，发完 `204` 继续读第二字节。以模块已写出响应为起点，停 1.4 秒后继续上传，直连收齐 2 B，经网关只收 1 B 并读到 EOF。客户端发送第二字节成功，看到的响应仍是模块给出的 `204`。 | `proxy/upload.rs:16`、`:44`、`:58` 把 1 秒未写入当作收尾成功，`proxy.rs:257` 据此释放未完成上传。分段间隙不能证明模块停止接收。分开处理最终响应可交付与请求接收完成。验收须同时保住已停止消费的模块可提前返回，以及仍在消费的模块能在路由期限内收完慢上传。 |
| **R2-02 · HIGH**（FX1b-04） | 正常已认证客户端访问未部署的 playback。相同 `/api/stream/5` 请求接受 identity 时得到约定的 `503`，只接受 gzip 时得到空 `406`。客户端丢失“模块暂不可用”的重试信号。 | `service.rs:462` 生成降级响应，字节流路径排除转换，`service/representation.rs:39` 在处理既有 5xx 之前改写状态。保留 `04-hot-swap.md:110` 规定的 `503`；内容根据客户端可接受的表示处理。用同一模块停服状态覆盖两种报价。 |
| **R2-03 · MEDIUM**（FX1b-04/05） | 已认证客户端打开 `/favorites`，只接受 gzip，得到 `200`、413 B 未压缩的首页 HTML，既无 `Content-Encoding` 也无 `Vary`。 | `service.rs:78` 先协商内层应答，`:653` 至 `:662` 再替换为最终 HTML。对浏览器实际接收的表示执行协商与缓存头处理，保持既有 SPA、鉴权、CORS 行为。用普通深链 GET/HEAD 验证 gzip、identity 和不可满足的报价。 |
| **R2-04 · MEDIUM**（FX1b-06） | 客户端先取到源模块预编码的 gzip 和强 ETag。随后携带该标签、Range 及原报价请求同一资源。模块按条件返回合法的无编码字段 304：直连得到 `304`，经网关得到 `406`。 | `compression/metadata.rs:44`、`:72` 将条件随 Range 转给源端；`compression.rs:149` 至 `:167` 对没有表示字段的 304 无法判定已缓存编码。以同一选定表示重验证，不能仅凭稀疏 304 把先前可接受的资源拒绝。 |
| **R2-05 · MEDIUM**（FX1b-06） | 同一预编码资源使用匹配的 `If-Modified-Since` 和 Range；直连得到 `304` 和 0 B，经网关却得到 `206` 和 3 B。 | `compression/metadata.rs:53` 移走日期条件但保留 Range，使源模块直接处理分段请求。`service/representation.rs:50` 只对 `200` 补做日期比较。让条件在分段前求值，验证匹配日期时返回 304、已修改时返回正确区段。 |
| **R2-06 · MEDIUM**（FX1b-06） | 本机已有的 480 B CSS，对 `If-None-Match: *` 返回正确的 `304`。同一缓存读取再带合法 Range，却收到整份 CSS 和 `200`。`*` 的存在性判断不需要文件有 ETag。 | `compression/metadata.rs:44`、`:72` 将条件交给下层，而本地静态入口 `service.rs:113`、`static_files.rs:162` 只接收方法和路径。由能确定本地资源存在性的一层执行条件判断，覆盖实际存在和缺失的资源。 |

### 独立证据与验收边界

**原失败对照。** 首评的标准 Axum 服务与客户端保持原样，仅替换网关为本轮新构建的产品二进制：

```text
direct_axum status= 200 prefix= b'ready\n' suffix= b'done 2\n'
production_tcp status= 200 prefix= b'ready\n' suffix= b'done 2\n'
```

**普通 HTTP 对照。** 本轮使用标准库 HTTP 客户端和临时 UDS 模块。第一次从客户端开始计时，未锚定模块发头，1.4 秒对照两边均收齐，不能据此判断发头后的间隙。改为等待模块确认已写出 204 后再计时，连续两轮得到相同结果。`checked-controls.log` 中 `False` 为下列业务断言未满足，整个检查退出 1：

```text
upload direct interval 0.15 status 204 client_tail sent module_received b'ab'
upload tcp_gateway interval 0.15 status 204 client_tail sent module_received b'ab'
upload direct interval 1.4 status 204 client_tail sent module_received b'ab'
upload tcp_gateway interval 1.4 status 204 client_tail sent module_received b'a'
direct preencoded+range If-None-Match status 304 tag "sample-v3" bytes 0
preencoded+range+tag GET status 406 tag None coding None vary Origin, accept-encoding len 0 bytes 0
direct preencoded+range If-Modified-Since status 304 tag "sample-v3" bytes 0
preencoded+range+date GET status 206 tag "sample-v3" coding gzip vary Origin, accept-encoding len 3 bytes 3
module-offline-identity /api/stream/5 status 503 coding None bytes 79 vary accept-encoding
module-offline-gzip /api/stream/5 status 406 coding None bytes 0 vary accept-encoding
spa-gzip /favorites status 200 coding None bytes 413 vary None
asset-conditional /assets/sample.css status 304 coding None bytes 0 vary accept-encoding
asset-conditional-range /assets/sample.css status 200 coding None bytes 480 vary accept-encoding
```

**专项边界。** Rust 专项确认双向 `200` 的 FIN 和静态/API 许可隔离已修复，并定位剩余上传的静默收尾分支。安全专项定位降级、SPA、静态条件和延后日期判断，主评审逐项验证，并单独对照预编码资源的匹配标签。现有固定/未知长度上传、关闭定界、截断、绝对期限、零期限、取消、首帧、普通 Range/HEAD 回归均包含在重跑套件中。本轮未使用真实媒体库或外网站点，未做并发负载、RSS、Linux 实机、共享缓存代理或 FX-1c 模块发布联验。许可隔离的断言不衡量两个池的 CPU 调度延迟。

### FX1b-06 补充验收 · 普通日期重验证通过

同一产品源码 `c83b226` 和独立构建的 `mt-gateway`，锁定 `httpdate 1.0.3`。使用真实 TCP、标准库 HTTP 客户端及临时 UDS 模块，对 GET 和 HEAD 各执行九行日期矩阵。仓库测试 `tests/representation.rs:577` 在每一对 GET/HEAD 完成后断言两次上游调用。补测在**每个请求前后**读取模块调用记录，并断言新增一次、方法与目标资源均正确。18 个日期请求与 10 个普通表示及标签优先级对照全部通过，共 28 次上游调用。

| `If-Modified-Since` 与源表示（仅接受 gzip） | GET / HEAD 实际状态 | 交付结果 |
|---|---|---|
| 同一秒，分别使用 IMF-fixdate、RFC 850、asctime | 三种均为 304 / 304 | 保留 `Last-Modified`、gzip 弱 ETag，正文为空 |
| 条件时间比修改时间晚 1 秒 | 304 / 304 | 与相等时间的结果一致 |
| 条件时间比修改时间早 1 秒 | 200 / 200 | GET 解压后为完整 480 B；HEAD 无正文 |
| 缺少 `Last-Modified`、条件日期无效、修改日期无效 | 三种均为 200 / 200 | 保留选定表示，未提前返回 304 |
| 仅有 identity 的 JPEG，条件时间相等 | 406 / 406 | 空正文，无源 ETag 或摘要 |

普通 GET、HEAD 与匹配条件都保留 `Vary: Origin, Accept-Encoding`。identity GET 的强 ETag、480 B 长度、`Content-Digest`、`Repr-Digest`、`Digest`、`Content-MD5` 与源表示一致；identity HEAD 和按标签生成的 304 无正文，保留表示摘要。gzip GET 的 55 B 压缩内容解压为同一源正文，GET/HEAD/304 使用相同弱 ETag，省略源长度及四个源摘要。标签与日期同时出现时，陈旧标签搭配匹配日期得到 200，当前标签搭配陈旧日期得到 304，GET/HEAD 均逐次验证。

```text
matrix=18 controls=10 upstream_calls=28 result=pass
$ cargo test --locked -p gateway --test representation --test duplex_http --test proxy_transport --test streaming --test tcp --no-fail-fast
[3 + 30 + 12 + 17 + 4 = 66 passed / 0 failed / 0 ignored]
```

补测覆盖普通条件请求。第二轮对预编码资源**同时带 Range** 的真实入口对照仍见 R2-04、R2-05：匹配标签和匹配日期时直连均为 304，经网关分别为 406 和 206。本次增补的两份原始日志归档 `FX-1b-review-r2-date-c83b226.tar.gz`，SHA-256 `cd58bd1ea14b7545be4ec058902c1df3ad02befa6378302eee10778aa5740016`。本卡维持第二轮阻断结论。

### 第二轮离线闸门

主评审使用全新构建目录，`MT_NET_OFFLINE=1 CARGO_NET_OFFLINE=true`，`rustup run stable` 启动 Cargo 1.99.1 / rustc 1.99.1。下列统计取各测试程序的 `test result` 汇总；定向用例、网关、全工作区与覆盖率运行的通过数分别计，不相加。

```text
$ cargo fmt --all --check
[无输出，退出 0]
$ cargo build --locked -p gateway --bin mt-gateway
[退出 0，独立 HTTP 对照使用此二进制]
$ cargo check --locked -p gateway
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 3.21s
$ cargo clippy --workspace --all-targets --locked -- -D warnings
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 27.48s
$ cargo test --locked -p gateway --test proxy_transport --test representation --test duplex_http --test gzip_head --test streaming --no-fail-fast
[63 passed / 0 failed / 0 ignored]
$ cargo test --locked -p gateway --test duplex_http --test representation --test proxy_headers --no-fail-fast -- --nocapture
duplex production binary: complete response and normal HTTP EOF
empty production binary: complete response and normal HTTP EOF
partial production binary: complete response and normal HTTP EOF
[17 passed / 0 failed / 0 ignored]
$ cargo test --locked -p gateway --lib compression::streaming_tests -- --nocapture
[20 passed / 0 failed / 0 ignored；包含三项 admission 用例。最初按文件名 admission_tests 过滤实际匹配零项，不计入验收]
$ cargo test --locked -p gateway --no-fail-fast
test compression::streaming_tests::paused_static_text_leaves_admission_for_an_independent_api_response ... ok
test a_strong_validator_round_trips_opaque_octets_to_the_module ... ok
[304 passed / 0 failed / 0 ignored；B8 矩阵 1311 格]
$ cargo test --workspace --locked --no-fail-fast
test write_schemas ... ignored, generator: run with --ignored to rewrite contracts/*.schema.json
test the_exit_watcher_reports_a_killed_child_and_the_backoff_restarts_it ... ok
[1463 passed / 0 failed / 1 ignored]
$ cargo deny --frozen check
advisories ok, bans ok, licenses ok, sources ok
$ cargo xtask check-all
all 6 checks passed. Red lines 1-4 are clean; the public allowlist and the route counts match contracts/routes.yaml.
$ git diff --check 0b09fcb..3a32430
$ git diff --quiet 0b09fcb..3a32430 -- backend/ contracts/ fixtures/ tools/golden/ frontend/ docs/rust-refactor/specs/ rust/Cargo.lock rust/Cargo.toml
[两条均无输出，退出 0]
```

```text
$ cargo llvm-cov --locked -p gateway --summary-only --fail-under-lines 80
TOTAL                             8470               595    92.98%         665                47    92.93%        5231               311    94.05%           0                 0         -
```

网关 Lines 覆盖率 **94.05%**，流式压缩 **100.00%**，编码协商 **95.24%**，表示元数据 **95.12%**。本轮自动闸门与作者所报数字一致，无豁免。评审者独立原始日志共 19 份，归档 `FX-1b-review-r2-3a32430-local-gates.tar.gz`，SHA-256 `6727211b7dc031f2d3a362aba37859fd9abfd0cf1d8ead524a121b0c4607fd7f`。作者的 24 份日志另存 `FX-1b-review-fixes-c83b226-evidence.tar.gz`，SHA-256 `2dbbebf8c1213d254bfad00eceaa7e336394edeff55746132a44a91eff1b5218`。DIFF-013 沿用，本轮未改契约。第二轮自查区分了源码判断、缺少发头屏障的初测、同步后的两组有效对照及已运行的原有回归。

## 第一轮签署（历史）

**结论：阻断。** 第 1 轮，2026-11-28。CRITICAL 0 · HIGH 2 · MEDIUM 4 · LOW 0。普通上传后才应答的模块工作正常。标准 Axum 模块若先返回进度、收完上传后再给出结果，真实网关会丢失最后的处理结果。另有一项共享 gzip 编码许可的可用性问题，由源码确认持有关系，影响未做负载实测。

| 签署对象 | 本轮核对值 |
|---|---|
| 作者分支 | `refs/heads/rr/C-FX-1b-gateway-streaming` @ `8c81d7584c8a261646a27cccd211ed6924228f2b` |
| 产品源码 | `c3c6a1de265b5ab31ad3ad0328e90bb9d7ef672f`。与作者分支末提交仅差任务卡，两者的 `rust` 树均为 `6d421b88bf6f83351c6d8a7ca4bd411bdd1329d4` |
| 比较起点 | `0a7a8e1`，也是作者分支与本轮核对的 `rust-refactor` 的 merge base |
| 独立评审分支 | `refs/heads/rr/review-FX-1b-gateway-streaming`。前卡 `refs/heads/claude/rv-fx1a-gateway-1d72bf` 保留在 `27cdeca` |
| 专项 | Rust 专项审读上传、响应和 UDS 所有权。安全专项审读编码协商、缓存、许可持有与取消。主评审独立运行闸门、真实入口和时钟对照 |

## 1. C5 五项验收

| 原编号 | 裁定 | 独立依据 |
|---|---|---|
| R1-05 上传分帧、早应答 | **部分通过，保持打开** | 固定长度与未知长度上传均在标准解码器得到相同字节，HTTP 两跳的分帧正确。成功早应答后仍有正文的标准模块在真实 TCP 网关后丢失尾段，见 FX1b-01。无正文早应答的等待边界见 FX1b-03。 |
| R1-06 读到 EOF 与截断 | **原解码缺陷关闭** | 真实网关把关闭定界的 492 B 逐字节完整交付。定长、分块的提前结束均报告读取错误。生产 router 的上游中断后，已交付的首帧可读，后续读取报错。FX1b-01 是上传方向触发的中断，不能以解码正确视为业务成功。 |
| R1-07 单一绝对期限、零期限及取消 | **原代理期限缺陷关闭** | 完整 router 的目录路由在发头前用 70 秒、收到首帧后再用 51 秒即报错；播放路由在头部、尾部各等 301 秒仍得到完整字节。两条路由都观察到上游回收。真实 TCP 下载断连用例也通过。静态资源自己的编码许可生命周期见 FX1b-02。 |
| R1-17 首帧与背压 | **关闭** | 两字节的一个上游 chunk 分两次送达，router 在模块给出第二字节前交付 `a`。`proxy/body.rs:108` 先申请容量为 1 的队列槽，再读正文。每次最多复制 32 KiB，块剩余量按实际读数递减。分块行和 trailer 预算独立于正文块长。 |
| R1-18 压缩、协商、Range/HEAD | **部分通过，保持打开** | 阈值前缀为 256 B，编码分片最多 32 KiB，阻塞作业移出异步线程。解压字节一致，真实 206、已编码正文与 gzip HEAD 的长度正确。共享许可和协商元数据仍有问题，见 FX1b-02、04、05、06。 |

## 2. 维护者需处理的问题

以下位置均相对 `rust/services/gateway/`，对应 `c3c6a1d`。同一原因只计一次。

| 编号 / 严重性 | 位置 | 正常业务影响与证据 | 修正与验收判据 |
|---|---|---|---|
| **FX1b-01 · HIGH** | `src/proxy/body.rs:179`、`src/proxy.rs:216`、`:227`；`tests/proxy_transport.rs:393` | 普通双向上传。标准 Axum 模块先发 `200` 和进度，收完两个请求字节后发送处理结果。直连完整返回，经真实网关仅收到进度，客户端读尾段报 `IncompleteRead`。待完成上传在成功分支 `drop(writer)`，Tokio 对写半部发 FIN；上传先完成的分支却用 `forget()` 保持连接。锁定的 Hyper 1.12.0 默认在应答仍进行时把该 EOF 当作断连。既有手写 UDS 用例主动等 FIN 才回正文，覆盖不了标准服务器的行为。 | 在成功上传已由 `Content-Length` 或终块正确结束后，让响应读方向保有对应连接到消息真正结束。取消、拒绝与到期仍要释放。用标准 Axum 模块和真实 HTTP 客户端做直连与经网关对照，两侧均要读到最终结果及正常 EOF。 |
| **FX1b-02 · HIGH** | `src/service.rs:111`、`:523`、`:734`；`src/gateway.rs:178`；`src/compression/streaming.rs:114`、`:169` | 静态 JS/CSS 的压缩与模块 JSON 共用编码许可。静态路径没有代理响应携带的 `RouteDeadline`。在两个输出帧之间，下游暂停时，静态响应状态会继续持有许可，直至继续、完成或取消。池中许可被此类正常慢下载持有期间，独立 JSON 请求仍可能先发 gzip 响应头，继而等不到编码许可并在发出首帧前超时。源码已确认共享、持有及有限期请求的退出分支。现有空闲回收测试手工提供了 `RouteDeadline`。**未实测跨请求饱和、生产发生率或 RSS**。 | 在提交表示头之前解决编码资源的可用性，或为本地静态传输提供与其业务相符的释放/隔离策略。保留总资源上限、取消语义及客户端编码约束。通过可控许可与时钟的单元级验收，确认静态响应暂缓交付时独立 API 仍有可用响应路径。 |
| **FX1b-03 · MEDIUM** | `src/proxy.rs:213`、`src/proxy/upload.rs:81`；`tests/proxy_transport.rs:623` | 上游提前返回无正文 `204` 时，网关要等上传结束才把最终响应交给 HTTP 客户端。现有真实 HTTP 用例直接确认推迟交付，且假定客户端继续发送、模块继续读取。若模块已完成处理并停止消费剩余请求，上传背压就会推迟已知的最终状态，普通路由还可能把它变成超时。源码同样在早 `206` 下串行等待。未对模块停止读取后的持续等待作实测。 | 区分业务上仍要完整接收上传与模块已结束请求的状态。既要保住仍在消费的已接收字节，也要能交付已终止上传的最终结果。补充小型标准 HTTP 对照，保留现有 `204` 完整上传回归。 |
| **FX1b-04 · MEDIUM** | `src/compression.rs:86`、`:102`、`:160` | 生产 TCP 上，`gzip;q=0` 得到 identity，合法的 `gzip;Q=0` 却得到 gzip。分成两个同名字段的正常报价 `br`、`gzip` 也未按项目策略采用 gzip。代码只读第一个字段并区分权重参数名大小写。原有协商分支在起点已存在。对明确排除 identity 的请求，阈值与双向透传分支同样没有核对可接受性，此点为源码检查。 | 合并同名字段，按 HTTP 权重和大小写规则解析，再依照实际可接受的表示作选择。用大小写、分行与普通单行输入验证合法协商，校验响应实际编码。 |
| **FX1b-05 · MEDIUM** | `src/compression.rs:123`、`:278`；`src/service.rs:740` | 同一 URL 具有两种表示。真实 GET 的 identity 只有上游 `Vary: Origin`，gzip GET 和 HEAD 则附加 `Accept-Encoding`。起点已存在只在编码侧补 `Vary` 的行为。允许共享缓存的资源可能在后续请求上复用错误变体；本轮核实了出站头，未部署共享缓存。 | 对可协商资源的一致响应补全 `Vary`，保留已有维度及 `*`，检查 GET、HEAD 与相应的条件请求。 |
| **FX1b-06 · MEDIUM** | `src/service.rs:540`；`src/compression.rs:192`、`:272`；`src/proxy.rs:373` | 标准临时模块给 identity 字节设置强 `ETag`。经生产入口，492 B 原文和 54 B gzip 表示都带完全相同的强标签。强等价不能同时代表这两组字节。源码还会保留上游针对原始消息的内容摘要，以及上游 304 所声明的原始长度。后两项未实测，也未确认现有业务模块发出那些可选字段。 | 转换表示时处理强验证器、内容摘要及相关条件响应头。测试同一 URL 的 identity/gzip/HEAD，确保标签与所指表示一致，304 的选取及长度与相应的 200 一致。 |

## 3. 主评审亲自执行的离线检查

使用本 worktree 的 `rust/`、独立 `CARGO_TARGET_DIR`，`MT_NET_OFFLINE=1`、`CARGO_NET_OFFLINE=true`。以下命令均由 `rustup run stable` 启动。`cargo 1.99.1`、`rustc 1.99.1`。277 项网关用例包含在工作区统计中，不重复相加。

```text
$ cargo fmt --all --check
[无输出，退出 0]
$ cargo check --locked -p gateway
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 5.78s
$ cargo clippy --workspace --all-targets --locked -- -D warnings
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 27.93s
$ cargo test --locked -p gateway --test proxy_transport --test proxy_headers --test streaming --test gzip_head --no-fail-fast
[四个测试程序分别通过 25、1、17、1 项，合计 44，无失败和忽略]
$ cargo test --locked -p gateway --no-fail-fast
test the_b8_matrix_has_no_unexplained_rows ... ok
[277 passed / 0 failed / 0 ignored；矩阵断言 1311 格]
$ cargo test --workspace --locked --no-fail-fast
test write_schemas ... ignored, generator: run with --ignored to rewrite contracts/*.schema.json
test the_exit_watcher_reports_a_killed_child_and_the_backoff_restarts_it ... ok
[1436 passed / 0 failed / 1 ignored]
$ cargo deny --frozen check
advisories ok, bans ok, licenses ok, sources ok
$ cargo xtask check-all
all 6 checks passed. Red lines 1-4 are clean; the public allowlist and the route counts match contracts/routes.yaml.
$ cargo llvm-cov --locked -p gateway --summary-only --fail-under-lines 80
compression/streaming.rs          191                 6    96.86%          16                 0   100.00%         107                 0   100.00%           0                 0         -
proxy/body.rs                     262                24    90.84%          29                 3    89.66%         174                 8    95.40%           0                 0         -
TOTAL                            7797               559    92.83%         602                47    92.19%        4794               288    93.99%           0                 0         -
$ git diff --check refs/heads/rust-refactor...8c81d75
$ git diff --quiet refs/heads/rust-refactor...8c81d75 -- backend/
[两条均无输出，退出 0]
```

覆盖率取 Lines 列：网关 93.99%，分块读取 95.40%，流式压缩 100.00%。独立闸门结果与作者归档一致。本机没有独立 `cargo-audit` 可执行文件，依赖公告由上述 `cargo deny --frozen check` 实跑。此次没有涉及独立插件 workspace 或前端。无闸门豁免。

### 真实进程与标准客户端对照

正式 `mt-gateway` 仅绑定临时本机 TCP/UDS 和临时身份配置。`POST /api/config`、`GET/HEAD /api/version` 使用生产路由表发布的 host 端点。上游均为本地模拟，正文为 2～492 B。`wire.log` 记录的选择结果包括预期偏差，脚本退出码不代替逐行判读。

```text
upload bytes= 16 content_length= 16 transfer= None
upload bytes= 16 content_length= None transfer= chunked
GET close 'identity' status= 200 body_bytes= 492 coding= None length= None vary= Origin etag= "source-v1" content_range= None
GET fixed 'gzip' status= 200 body_bytes= 54 coding= gzip length= None vary= Origin, accept-encoding etag= "source-v1" content_range= None
HEAD fixed 'gzip' status= 200 body_bytes= 0 coding= gzip length= None vary= Origin, accept-encoding etag= "source-v1" content_range= None
GET fixed 'gzip' status= 206 body_bytes= 5 coding= None length= 5 vary= Origin etag= "source-v1" content_range= bytes 2-6/492
GET encoded 'gzip' status= 200 body_bytes= 37 coding= gzip length= 37 vary= Origin etag= "source-v1" content_range= None
GET fixed 'gzip;q=0' status= 200 body_bytes= 492 coding= None length= 492 vary= Origin etag= "source-v1" content_range= None
GET fixed 'gzip;Q=0' status= 200 body_bytes= 54 coding= gzip length= None vary= Origin, accept-encoding etag= "source-v1" content_range= None
GET fixed ['br', 'gzip'] status= 200 body_bytes= 492 coding= None length= 492 vary= Origin etag= "source-v1" content_range= None
```

双向对照使用同一个锁定版本 Axum 0.8.9 服务、同一份请求与相同连接语义。第一次临时客户端在读头后调用 `HTTPConnection.send`，Python 已分离 `Connection: close` 的连接，随后新建了连接。两组均为 `TimeoutError('timed out')`，该轮作为夹具错误存档。修正客户端以保留原连接，从该连接发送最后一字节后，得到以下有效对照，检查退出 1：

```text
application received 2 bytes
direct_axum status= 200 prefix= b'ready\n' suffix= b'done 2\n'
application received 2 bytes
production_tcp status= 200 prefix= b'ready\n' read_error= IncompleteRead(0 bytes read)
```

### 生产 router 与可控时钟

另以 `build_router` 组装实际路由、临时本地 UDS 模块和小请求。控时只在明确的 HTTP 读写边界推进，保留真正的路由查表、鉴权、头处理和流式正文。普通目录路由发头后超时，消费者得到正文错误。播放路由收到首字节后，分别验证完整结束、上游截断与消费者取消。每例上游都观察到 EOF。

```text
finite: /api/folders status=200 OK prefix=a advance_before=70s advance_after=51s upstream_eof=0 outcome=ok
unlimited: /api/stream/5 status=200 OK prefix=a advance_before=301s advance_after=301s upstream_eof=0 outcome=ok
truncated: /api/stream/5 status=200 OK prefix=a advance_before=0s advance_after=0s upstream_eof=0 outcome=ok
cancel: /api/stream/5 status=200 OK prefix=a advance_before=0s advance_after=0s upstream_eof=0 outcome=ok
```

独立归档 `FX-1b-review-8c81d75-local-gates.tar.gz`（共享笔记目录，14 个文件），SHA-256 `5d1bf41b211d299e7d838db8d805ae945fbb5a0221ec56bf9641c40b7f67a961`。作者归档 `FX-1b-c3c6a1d-evidence.tar.gz` 的 SHA-256 为 `617bfba167e24d53c811704aeb305af7ec1d57d115f241bdce92bb19c5db5cc1`，仅供对照。

## 4. 十步检查与规格抽查

| 步骤 | 独立检查 |
|---|---|
| 1 越界 | 作者差异位于 `rust/services/gateway/**` 和本卡任务文件。评审提交只收本文件。 |
| 2 冻结与提交 | fixtures、金标、契约、spec、Python、前端、Rust 根依赖文件无差异。核查三条作者提交消息，无额外署名；未改看板或其他卡。 |
| 3 测试削弱 | `Reply::chunked` 补齐正常消息的结束块；普通替身仅按长度接收，未知长度上传另经标准解码。既有 `streaming.rs` 只改注释。无新增忽略项或放宽断言。早应答夹具对 FIN 的假设见 FX1b-01。 |
| 4 本地验收 | 见 §3。自动闸门通过，独立双工对照失败。 |
| 5 规格覆盖 | 见下表，核对 `03-contracts.md` §3、`02-architecture.md` §7、B8 §9、`contracts/routes.yaml` 与冻结处理器。 |
| 6 行为等价 | gzip 比较解压后的完整正文，已编码正文比较原始字节。代理没有解析或重序列化列表、详情 JSON，数据库 TEXT 与布尔类型本轮无变化。 |
| 7 隔离 | 本卡涉及网关传输层，复用原有 UDS 与代次端点。没有新增模块依赖、外部进程、SQL 或对外连接逻辑；工作区现有进程监管用例随套件执行。 |
| 8 资源与安全 | 分块读取、队列、阈值探测和 gzip 单片预算都有源码与小夹具依据。客户端取消和有限期编码器回收有测试，静态路径仍见 FX1b-02。 |
| 9 Rust 质量 | `proxy/body.rs` 252 行，`proxy/upload.rs` 100 行，`compression/streaming.rs` 181 行；最长新增测试文件 645 行。`proxy::forward` 和 `parse_head` 超过 50 行，前者合并控制了上传与应答两种完成顺序，返修时应明确连接所有权。 |
| 10 裁定 | 本轮阻断。复评优先独立验证 FX1b-01 与 FX1b-02，同时核对早应答和表示协商的修正。 |

| 业务规则与来源 | 现有用例或独立对照 | 裁定 |
|---|---|---|
| 恢复上传保持字节、大小未知也可传。`backend/app/routers/backup.py:141`、`03-contracts.md:122` | 标准 Axum 的 fixed/unknown 上传 + 真实 TCP 的 16 B 两种分帧 | 普通上传通过；早应答单列 |
| 整段视频长度与字节正确。`backend/app/stream.py:112` | `fixed_body_is_complete`、`a_byte_stream_arrives_whole_and_intact` | 通过 |
| 流式转码允许未知长度。`backend/app/stream.py:238` | 真实 TCP 关闭定界 492 B、`close_delimited_body_is_complete` | 通过 |
| Range 请求传到播放模块。`backend/app/routers/media.py:51`、`backend/app/stream.py:122` | `the_range_request_header_reaches_the_module_untouched` | 通过 |
| 206 保留范围和区间长度。`backend/app/stream.py:147`、B8 §9 | `a_range_request_over_tcp_returns_206_with_the_right_headers`、真实 5 B 区间 | 通过 |
| 备份及媒体保持字节表示。`backend/app/routers/backup.py:53`、B8 §9 | 网关策略用例、`encoded_partial_and_byte_stream_responses_do_not_probe_or_transform`、真实预编码应答 | 通过 |
| 合法 JSON/text 协商 gzip。Python 无对应编码层，差异按 DIFF-013 | `unknown_length_delivers_decodable_prefix_at_threshold_before_eof`、真实 HTTP 协商表 | 普通 gzip 字节正确，见 FX1b-04 至 06 |
| HEAD 只有表示元数据，保留 GET 能确定的字段。B8 §8、§9 | `gzip_head` 的静态资源及独立真实 host 应答 | 已知长度的 gzip HEAD 通过 |
| 普通 JSON 期限 120000 ms。`contracts/routes.yaml:264`、`02-architecture.md:205` | `deadline_for_headers_includes_upload_time`、`deadline_for_body_includes_header_time`、完整 router 70 + 51 秒 | 通过 |
| 播放、备份与恢复等契约项取零期限。`contracts/routes.yaml:1597`、`:1645`、`:1664` | 契约逐行策略测试，播放 router 301 + 301 秒 | 通过 |

## 5. 签署边界与自查

本轮覆盖真实网关进程、本机 TCP/UDS、标准 HTTP 库、测试路由表和可控时钟。catalog/playback 的时钟用例使用临时代次端点；正式多模块发布与热替换归 FX-1c。未使用真实媒体库、外网站点、生产负载或大规模并发。未单独实测共享缓存、304 条件请求、双向上传期间真实 TCP 客户端退出与代理间 1xx 转发。现有用例检查消费 `103` 后的最终应答。未执行整机上线、合并或推送。

收尾核对时，本地 `refs/heads/rust-refactor` 为 `39fff88`，相对共同起点的 `rust/services/gateway`、`contracts/routes.yaml` 和 B8 规格没有差异。本报告签署对象为表中作者提交。

| 轮次 | 量 | 质 | 关联 | 方式 | 下一轮 |
|---|---|---|---|---|---|
| 第 1 轮 | 以五项原编号汇总 | 分开标明实测、静态判断和无效夹具 | 仅网关普通 HTTP 行为 | 保留失败原文、直连基准与完整日志 | 按六项编号与真实入口复验 |
