# FX-1b · 网关代理的 HTTP/1.1 传输、期限与压缩

C 车道，规模 M。分支 `rr/C-FX-1b-gateway-streaming`，独立起点 `894b96f`，已包含 FX-1a（`c7c7156`）及 FX-4（`6040632`）。原 FX-1a 作者分支保留。首评 `87963e0` 与第二轮 `d783961` 的返修记录均在 §4。第三轮受测源码 `e63ea4c`，集成基线 `d306128`。第三轮复评 `2938509` 关闭 R2-01～06，唯一剩余项 R3-01 的专项返修及一秒验收见 §4 末尾。

## 0. 实施计划

| C5 评审项 | 正常业务与回归判据 |
|---|---|
| R1-05 | 在临时 UDS 上用标准 HTTP 服务读同一小份已知长度 / 未知长度的上传，并核对分段到达、定长与分块边界。 |
| R1-06 | 对比定长、合法关闭定界、分块响应的实收字节。HEAD、204、304 无正文；有长度约定的连接提前结束须报告读取错误。 |
| R1-07 | 从连接开始共用一个绝对期限，包含上传、首头、响应正文。正常路由按表取期限；零期限的路由允许跨越原统一 300 秒等待；取消释放 UDS。 |
| R1-17 | 单个上游 HTTP 块可分多次交付，第一段抵达后即可读取；逐段累计元数据预算，正文缓冲不由声明块长决定。 |
| R1-18 | 仅在 DIFF-013 允许时压缩；小分段 gzip、解压校验、背压及取消。已编码、206、媒体及备份字节流透传。 |

**规格抽查。** 普通列表 `/api/folders` 的 120000 ms、`/api/backup` 的 0、`/api/restore` 的 0、`/api/restore/upload` 的 0、`/api/stream/{movie_id}` 的 0 逐行取自 `contracts/routes.yaml`。读取普通视频、完整视频的 `Content-Length`、Range 的 206、Range 的 `Content-Range` / `Content-Length`、转码的流式响应，分别与 `backend/app/routers/media.py:51` 和 `backend/app/stream.py:79,112,144,147,238` 一致。上传入口为 `backend/app/routers/backup.py:142`。Python 直连处理器没有 Rust 进程间 UDS 跳，这一跳的正确性以标准 HTTP 解码及应用层字节相同为准。压缩按 B8 §9 和已批准 DIFF-013；超时按 `02-architecture.md` §7。此前 `timeouts.rs` 的首头专用说明与 R1-07 的总期限要求冲突，本卡同步修正。

**范围与实现。** 仅改网关，将无界的正文收集和整块分配替换为按需读取；使用已有 Tokio、Axum、bytes、flate2 与 futures 组件。计划覆盖 `proxy.rs` 及私有传输模块、`service.rs`、`compression.rs`、`timeouts.rs` 和网关测试。新增生产文件目标每个不超过 400 行；独立测试文件按验收入口组织，均不超过 800 行。风险在消息体结束语义、已提交响应头后的超时、压缩后长度与释放上游的时机。公开路由、模块路由契约与冻结区均无需修改，暂无 CCR。

### 0.5 首评返修的共享依赖接纳

完全排除 identity 的日期条件请求须先取得资源的实际表示元数据，才能区分 304、200 与 406。为保持单次真实上游调用并支持标准三种 HTTP 日期格式，请共享依赖所有者接纳 `httpdate.workspace = true`。`httpdate 1.0.3` 已由 Hyper 锁定，只需为 gateway 声明直接依赖；本卡不自行修改 workspace 依赖表或共享锁文件。总协调在 `0b09fcb` 接纳该依赖，并同步两个工作区锁文件。本卡基于此提交后继续；未在作者提交中改变共享依赖或锁文件。此项不改变任何跨服务协议。

## 1. 进展与验收

- 2026-11-28：确认工作树干净，从 `refs/heads/rust-refactor` 新建独立分支。对照组在基线运行完整的 15 项 UDS 传输用例，5 通过、10 项预期失败。普通 `103` 后接最终应答、未知长度 gzip 的首段交付另有红灯。
- R1-05：从解帧后的 `Body` 建立本跳边界。可信长度按实际字节计数，未知长度实际写入 chunk 帧和结束块。标准 Axum 处理器同时检查 `Content-Length: 2` / `Transfer-Encoding: chunked` 互斥和 `a`、`b` 的分步到达。提前返回成功时并行传输剩余上传和响应；提前拒绝则关闭上传方向，同时保留上游最终状态和响应体。
- R1-06 / R1-17：正文解码器基于 `BufReader` 分段读取，一次最多 32 KiB，出站队列限 1 帧。chunk size、剩余字节、分隔符及 trailers 分开处理；即便声明块尚未读完，也能交付当前可用的字节。单行和整段 trailer 分别受 64 KiB 元数据预算约束。HTTP 头按字节解析，保留响应字段字节，逐跳字段不跨连接。关闭定界按实收到的字节正常结束；定长/分块截断产生正文错误。完整定长末帧已入队即可释放已读完的上游连接。既有 `Reply::chunked` 夹具补齐结束块；原 3 个完整性用例不再靠把截断当成功才能通过。
- R1-07：路由绝对期限由连接起算，沿上传、最终响应头、正文、gzip 前缀探测和压缩后的帧持续生效。有限期上传/首头超时沿用模块不可用信封，发头后超时使用正文错误。零期限可以跨过虚拟时钟 301 秒再收首头或尾段。消费者放弃响应时，取消读取任务、上传和 UDS。已在期限内交付的完整正文保持正常 EOF，排队未交付的帧到期后不再作为成功数据返回。
- R1-18：每响应阈值探测最多复制 256 B；每个 gzip 阻塞作业最多取 32 KiB 输入，只在下游取下一帧时推进，编码器跨帧保持同一个 gzip member。协商后的压缩表示移除原始 `Content-Length`。上游已编码、媒体、备份和 206 响应透传。双向上传收到早应答时，未知长度的响应立即透传，避免双方都要先看到对方的下一段。以上预算是传输/编码层的字节预算，不是进程 RSS 测量。

## 2. 验收证据

在 `rust/` 下用 `MT_NET_OFFLINE=1` 运行。初次失败与修复后原文节选：

```text
$ cargo test --locked -p gateway --test proxy_transport
[基线]
test unknown_length_upload_streams_to_axum ... FAILED
test close_delimited_body_is_complete ... FAILED
test chunked_body_reports_early_close ... FAILED
test chunk_prefix_arrives_before_tail ... FAILED
test deadline_expires_during_upload ... FAILED
test deadline_for_headers_includes_upload_time ... FAILED
test deadline_for_body_includes_header_time ... FAILED
test zero_deadline_allows_late_headers ... FAILED
test result: FAILED. 5 passed; 10 failed; 0 ignored; 0 measured; 0 filtered out; finished in 2.01s
$ cargo test --locked -p gateway --test proxy_headers
[基线]
  left: 103
 right: 200
$ cargo test --locked -p gateway --lib compression::streaming_tests
[实现前专项] 3 passed; 6 failed
$ cargo test --locked -p gateway --test proxy_transport --test proxy_headers --no-fail-fast
[额外的双工与期限边界加入后]
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
test result: ok. 23 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s
```

## 2.1 首评送审时的源码闸门

最终源码 `c3c6a1d`，环境 `MT_NET_OFFLINE=1 CARGO_NET_OFFLINE=true`。网关完整套件 **277 passed / 0 failed / 0 ignored**，其中包括 25 个 `proxy_transport` 场景、真实 TCP 集成、gzip HEAD 与 B8 的 1311 格。工作区 **1436 passed / 0 failed / 1 ignored**，唯一忽略项是既有 schema 生成器。网关行覆盖率 **93.99%**，分块正文读取 **95.40%**，流式压缩 **100.00%**。这些覆盖率按 llvm-cov 的 Lines 列计算。

```text
$ cargo fmt --all --check
$ cargo clippy --workspace --all-targets --locked -- -D warnings
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 6.97s
$ cargo test -p gateway --locked --no-fail-fast
test the_b8_matrix_has_no_unexplained_rows ... ok
$ cargo test --workspace --locked --no-fail-fast
test write_schemas ... ignored, generator: run with --ignored to rewrite contracts/*.schema.json
test the_exit_watcher_reports_a_killed_child_and_the_backoff_restarts_it ... ok
$ cargo deny --frozen check
advisories ok, bans ok, licenses ok, sources ok
$ cargo xtask check-all
  . totals: 103 rows, 101 handler functions, 11 public rows
all 6 checks passed. Red lines 1-4 are clean; the public allowlist and the route counts match contracts/routes.yaml.
$ cargo llvm-cov -p gateway --locked --summary-only --fail-under-lines 80
compression/streaming.rs          191                 6    96.86%          16                 0   100.00%         107                 0   100.00%           0                 0         -
proxy/body.rs                     262                24    90.84%          29                 3    89.66%         174                 8    95.40%           0                 0         -
TOTAL                            7797               559    92.83%         602                47    92.19%        4794               288    93.99%           0                 0         -
```

`git diff --quiet refs/heads/rust-refactor...HEAD -- ../backend ../contracts ../fixtures ../frontend Cargo.lock Cargo.toml` 与 `git diff --check refs/heads/rust-refactor...HEAD` 均在 `rust/` 下静默返回 0。19 份原始日志存于共享笔记 `FX-1b-c3c6a1d-evidence.tar.gz`，SHA-256 为 `617bfba167e24d53c811704aeb305af7ec1d57d115f241bdce92bb19c5db5cc1`。本轮覆盖本地 HTTP/UDS、可控时钟与良性夹具；未做生产负载压测。

## 3. DIFF / CCR

沿用 DIFF-013，未提出协议变更。

## 4. 评审

初轮专项采用 Rust 与安全静态审查，另以普通 HTTP 对照确认问题。两项审查都指出提前应答时上传任务的生命周期、定长末帧的 UDS 释放，以及已排队数据不能越过期限。四项小夹具先失败（提前成功、提前拒绝、末帧释放、过期首帧），修正后转绿。综合审查另指出定长与未知长上传需要直接检查上游收到的分帧头，现已在标准 Axum handler 中验证。

复核补充了三项失败用例：完整 `2xx` 响应先结束时仍要驱动剩余上传、末帧按时交付后确认 EOF 不应误报超时、双向传输的未知长度响应头不可等阈值探测。这三项均已对照红绿。对压缩后框架可能持有的前缀或输出片，通过 `RouteDeadline` 复用绝对期限；普通完整消息的稳定 EOF 单独断言。网关去除跳级头，原始响应字段的合法非 UTF-8 字节有测试。一次性请求上传发送完毕可按 CL/终块判断，正常交互不依赖读到连接 EOF；遇到提前拒绝则半关闭上传，允许模块结束响应。

**协议范围**：网关能消费临时 `1xx` 后的最终状态；当前 Axum 出站接口仅提交一个最终响应，未向客户端额外发送上游 `103` Early Hints。现有业务路由不要求升级为其他协议（`101`）或向客户端传递 trailer 字段。尾部作为 HTTP 分帧元数据按预算读取；媒体字节、状态和 Range 元数据按断言透传。此项目未引入跨服务协议或改动公开路由。

复核还将流式编码器的持有数量限定在每个网关进程的 `available_parallelism()`（不可用时为 1）。同一许可覆盖编码、排队和最后清理，取消时仍在等待的请求释放源。1 个许可与 1 个阻塞线程的夹具先检出提前归还，随后通过。HTTP 的 `Cache-Control: no-transform`（请求或响应、多字段）维持原表示。HEAD 共用 GET 的可判断协商条件并省略未知编码长度；额外的实际路由用例抓出并修复了 Axum 自动补 `Content-Length: 0`。未知长度的普通列表最多探测 256 B 后决定，未知长度且响应先于上传的情况直接应答。

安全专项在 `745ca10` 对上轮问题复核通过。Rust 专项在同一版本仍报告两项阻断：真实 HTTP 驱动提前收到无正文 `204` 时可能取消上传；客户端发出一个 gzip 帧后暂停轮询时，超时后仍可能持有编码许可。两项均由良性用例证实并修正。无正文或需严格定长的早应答在原期限内完成上传后才交给 HTTP 驱动。有限期压缩输出另有独立定时任务，可在下游暂停时释放源、安排销毁编码器并归还许可；按时交付的 gzip 尾帧有稳定的 EOF 终态。

```text
[末轮红灯]
$ cargo test --locked -p gateway --test proxy_transport early_no_content_through_http
a bodyless acknowledgment cannot be handed to the edge before upload completion
$ cargo test --locked -p gateway --lib route_deadline_releases_a_stalled_gzip
stalled response releases codec on deadline: Elapsed(())
$ cargo test --locked -p gateway --lib delivered_gzip_footer
assertion failed: reply.body_mut().frame().await.is_none()
[末轮绿色专项，随后提交 c3c6a1d]
$ cargo test -p gateway --locked --lib --test proxy_transport --test gzip_head --no-fail-fast
test result: ok. 150 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 4.65s
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s
test result: ok. 25 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.06s
```

实际受测源为 `c3c6a1de265b5ab31ad3ad0328e90bb9d7ef672f`，集成基线 `0a7a8e1`。Rust 专项对该源的两项末轮阻断完成静态复核，判定提前无正文/Range 应答和空闲编码器回收、末帧 EOF 均已修正。卡级结论交给独立评审。


### 首轮独立评审 `87963e0` 的返修

受审父提交为 `8c81d75`，对应上一轮源码 `c3c6a1d`。本轮继续在 `refs/heads/rr/C-FX-1b-gateway-streaming` 上实施，没有修改原 FX-1a 作者分支。下列为复评输入，关闭裁定归原独立评审。

| 编号 | 修复与普通业务验收 |
|---|---|
| FX1b-01 · HIGH | 成功发送 `Content-Length` 或终块后，保留 UDS 的读方向，避免过早 FIN 让标准 Hyper 模块终止发送响应。Python 标准库 `http.client` 先读 `progress` 再发送最后一个上传字节，仍能读到 `result` 和正常 HTTP EOF。两字节夹具分别走同一锁定版本 Axum 的直连 TCP、真实 TCP 网关路由和 `mt-gateway` 二进制的临时 UDS。 |
| FX1b-02 · HIGH | 静态与 API 各有独立许可，编码器、清理和等待队列均有上限。单核各 1 席，总额 `max(2, available_parallelism)`；每类 S 席最多排队 S 个，等待预算 `LOCAL_MS`（10 秒）。无席且队列已满、等候到期均返回无正文 503。已取得的许可从承诺 gzip 头前持续到实际清理完毕。正常 CSS 暂停在首帧，将可控时钟推进 121 秒，独立 API 在只接受 gzip 时仍返回完整 JSON；静态响应恢复后也完整解压。未以负载制造资源饱和。 |
| FX1b-03 · MEDIUM | 根据完整消息、上传写入进度及上游连接方向收尾。提前 206 保留 `Content-Range` 与长度；上传未完成时只扣最后 1 字节，其余即时交付。仅关闭响应写侧的模块仍能从请求读侧收到尾字节。一个不再消费、已给出完整响应的模块不需要客户端先交出尾部。对无法从连接判断意图的情况，留 1 秒上传**写入静默**窗口，此时响应已完成；实际写入会续期，原总期限仍优先。如果整秒没有载荷写入，网关交付最终结果并结束尚未发送的上传。这是本轮的收尾选择，不是新的首头/流媒体期限。 |
| FX1b-04 · MEDIUM | 合并同名报价行，按大小写无关的编码和 `q` 解析合法权重、明确拒绝与通配。短正文、双向早应答均尊重 gzip-only，已编码与 Range 响应只在实际表示可接受时透传。无法满足报价时返回无正文 406。 |
| FX1b-05 · MEDIUM | 可协商表示的 gzip、identity、HEAD 和条件响应均声明 `Vary: Accept-Encoding`；保留已有维度，原有 `*` 保留。通过出站头检查；未部署共享缓存。 |
| FX1b-06 · MEDIUM | gzip 使用原 opaque-tag 的弱 ETag，移除强字节等价及原长度、摘要。identity 保留原强标签；源站强条件及原始标签字节可往返。可本地判断的 If-None-Match 在资源查找和表示选择后比较；304 不含响应正文，不把 200 的内容摘要或 identity 长度错用于 gzip。 |

**红绿证据**：首轮原实现中三条标准 HTTP 直连均通过，真实网关入口分别在读取最终结果时 `IncompleteRead(0 bytes read)`、等待 204/206 首头时 `TimeoutError: timed out`。在修复后的三个入口均得到完整结果。附加回归由失败转绿：206 最末读取片段阻塞首字节、仅半关闭导致尾部被丢弃、已知最终结果时双方持续空等，以及合法的含非 ASCII 字节强 ETag 回传变成 412。原分块截断、可控绝对期限、取消、单槽背压与真实 Range 样例均保留。


**专项审查与补充边界。** Rust 复核确认成功上传不再主动关闭写半部，定长早 206 只需保留最后 1 B；仅半关闭、仍在读取尾部的普通 UDS 有双方向断言。安全复核指出无法从半关闭本身证明对端不再读，静态池内的等待也需要约束。实际写入续期的有界静默窗口、零字节探测只在明确写错时提早结束、等待席位及 10 秒本地预算均已定点静态复核。真实发行网关与前述直连对照一致。表示专项还补充了 `If-Match: *` 的资源存在性、只接受 gzip 时 JPEG 的日期 406、未知长度 HEAD 标签不能与可能为 identity 的强 GET 标签冲突，以及非 ASCII 验证器按原始字节回送。`If-None-Match` 优先于日期；在必须确认源表示时，一次上游选择后按已接纳的 `httpdate 1.0.3` 解析 singleton IMS / Last-Modified。相等/较新、已修改、缺字段、无效及不同标准日期写法分别断言。无需重放已授权请求。真实 HTTP 与条件表示测试使用临时本机模块，无生产部署、共享缓存实机、生产 RSS/并发负载、线上发生率或 Linux 实机测量。


**来源与现场。** 本轮实际受测源码为 `c83b2262bd8ee8f207715886ef725acdb43d2ac6`，从 `0b09fcb` 集成基线构建。`git diff --quiet refs/heads/rust-refactor...HEAD -- ../backend ../contracts ../fixtures ../frontend Cargo.toml Cargo.lock tools/demo-p1/Cargo.lock` 与 `git diff --check refs/heads/rust-refactor...HEAD` 在 `rust/` 下退出 0。原 `refs/heads/claude/fx1a-gateway-8dc4c3` 保持 `af1782f`。

```text
$ cargo test --locked -p gateway --test duplex_http --test representation --test gzip_head --test proxy_headers --test proxy_transport --no-fail-fast -- --nocapture
[直连标准 Axum、同一网关 router 的 TCP 入口、发行二进制 UDS；以下为同一组输出节选]
duplex direct: complete response and normal HTTP EOF
duplex gateway: complete response and normal HTTP EOF
duplex production binary: complete response and normal HTTP EOF
empty production binary: complete response and normal HTTP EOF
partial production binary: complete response and normal HTTP EOF
```

五个测试程序分别 3、1、2、30、12 项通过（按实际日志中 `duplex_http`、`gzip_head`、`proxy_headers`、`proxy_transport`、`representation` 排列）。另执行 `cargo test --locked -p gateway --lib compression::streaming_tests -- --nocapture` 得到 `20 passed; 0 failed; 0 ignored; 136 filtered out`。其中每类单席的小预算夹具确认发头前持有许可，取消和清理后归还。源码静态复核确认协商四项补充均已处理；不替代独立复评。

```text
$ cargo fmt --all --check
$ cargo check --locked -p gateway
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 14.36s
$ cargo clippy --workspace --all-targets --locked -- -D warnings
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.36s
$ cargo deny --frozen check
advisories ok, bans ok, licenses ok, sources ok
$ cargo xtask check-all
all 6 checks passed. Red lines 1-4 are clean; the public allowlist and the route counts match contracts/routes.yaml.
```


**本轮 ADR-016 最终结果。** 在上述 `c83b226` 上，独立网关全套 **304 passed / 0 failed / 0 ignored**，含冻结 B8 的 1311 格。全工作区 **1463 passed / 0 failed / 1 ignored**，唯一忽略项是原有的 schema 写入生成器；宿主重启 PID 断言本轮通过。`cargo llvm-cov` 网关总行覆盖率 **94.05%**（按 Lines 列），流式压缩 **100.00%**，协商解析 **95.24%**，表示元数据 **95.12%**。依赖公告由离线缓存的 `cargo deny --frozen check` 检查，未使用豁免。

```text
$ cargo test -p gateway --locked --no-fail-fast
test the_b8_matrix_has_no_unexplained_rows ... ok
test a_strong_validator_round_trips_opaque_octets_to_the_module ... ok
test date_validation_requiring_an_encoding_uses_one_origin_selection ... ok
$ cargo test --workspace --locked --no-fail-fast
test write_schemas ... ignored, generator: run with --ignored to rewrite contracts/*.schema.json
test the_exit_watcher_reports_a_killed_child_and_the_backoff_restarts_it ... ok
$ cargo llvm-cov --locked -p gateway --summary-only --fail-under-lines 80
compression/metadata.rs            232                10    95.69%          21                 0   100.00%         123                 6    95.12%           0                 0         -
compression/negotiation.rs         149                 7    95.30%          17                 1    94.12%          84                 4    95.24%           0                 0         -
compression/streaming.rs           210                 6    97.14%          21                 0   100.00%         123                 0   100.00%           0                 0         -
TOTAL                             8470               595    92.98%         665                47    92.93%        5231               311    94.05%           0                 0         -
```

共享笔记 `FX-1b-review-fixes-c83b226-evidence.tar.gz` 保存本轮 24 份原始日志，SHA-256 `2dbbebf8c1213d254bfad00eceaa7e336394edeff55746132a44a91eff1b5218`。六项均已提交产品源码和对应验收，是否关闭由原独立评审复核。


### 第二轮独立复评 `d783961` 的返修（第三轮送审）

第二轮签署的是作者 HEAD `3a32430`、产品源码 `c83b226`。以下证据与 §4 前一轮的 1 秒静默窗口分开记录。本轮完全移除该窗口；短暂或长时间静默均不推断上传成功。

| R2 项 | 返修与实测判据 |
|---|---|
| 01 · HIGH | 上游最终状态与已解码的正文、最后一个 Range 字节和正常 EOF 可立即交付。完整应答之后，仍打开的请求体及 UDS 写方向继续独立传输，直到实际输入结束、取消、对端关闭/写失败或原路由绝对期限。标准 HTTP 模块设置**已发头并刷新**的屏障，然后读上传尾部；以此为起点间隔 1.4 秒，直连和发行网关后模块均收到 `ab`。客户端先读完 204/206 再送尾部也分别核对实收。上轮断言“必须扣住最后一字节/204 不能先交付”改为断言完整应答先到，并保留模块实收尾字节的证据。 |
| 02 · HIGH | playback 明确离线时，identity 与 gzip-only 均得 503，原 JSON 信封字节相同（后一种解压后比对）；第三种无可接受正文的报价保留 503 并返回空正文。模块的 `Retry-After`、`Cache-Control`、CORS 和 `Vary` 有单独对照；无正文时清理实体元数据。正常不存在的 API 保留 404，未认证保留 401，不与模块离线混淆。 |
| 03 · MEDIUM | 对最终可见 HTML 协商；认证和未认证的深链覆盖 GET 与 HEAD，gzip 解压后与首页相同，identity 原字节相同，报价无解为 406。`Vary: Accept-Encoding` 在两个成功变体与 406 均检查，预检仍短路，回退 HTML 继续遵守 DIFF-069 省略 CORS 的行为。 |
| 04 · MEDIUM | 标准 Axum 源站预编码 gzip 的强 ETag，先取完整表示再带 Range 和命中标签，网关让源站对同一报价先验证。源站稀疏 304 不把缺少 `Content-Encoding` 解释为 identity；提供了编码则原样保留。核对 304、空正文、ETag、Vary 及缓存控制。 |
| 05 · MEDIUM | 对同时带 Range 和日期的请求，一次调用将相关条件原样交给源模块。源模块先比较日期，再处理范围。匹配日期（含越界范围）304，陈旧日期返回正确的 206、Content-Range 和编码后的三个字节。普通 18 行日期矩阵和 10 行表示/优先级对照按**每个请求**断言上游调用只增 1，方法及目标相同。 |
| 06 · MEDIUM | 本地静态完整 200 仍可验证原 If-None-Match；`*` 检查已存在，无需文件具有 ETag。已有 CSS + `*` + Range 的 GET 和 HEAD 均为无正文 304，缺失文件保持 404。不会先读取/重放第二次源模块响应。 |


**R2-01 的生命周期与实测边界。** `BodyStream` 在响应未收齐时仍拥有取消两方向的任务；收到完整最终响应后，上传接管请求体、上游 Unix socket 与原绝对期限。实际 TCP/UDS 连接通过 `TrackedListener` 的 `ConnectInfo<ConnectionClosed>` 发布 I/O 对象销毁或终止性传输错误，写入等待也受这个信号约束。单向读 EOF 不是整条连接关闭。完整消息之后若模块只关闭响应写半部，网关用不改变上传字节的探测识别明确的对端关闭；不确定时继续等待输入、连接通知或原期限。真实 TCP/UDS 两字节请求已分别覆盖“先等 1.4 s 再送尾部”、“先收完整应答再送尾部”、“先收 EOF 再等 1.4 s 送尾部”；模块实际报告 `ab`。显式中止上传则实际报告 `a` 和输入结束。单字节 Tokio writer 的受控阻塞用例验证被处置的 HTTP 连接可以取消已有写等待；没有用大数据量填满真实套接字。**没有测量**任意远端物理离线到内核/HTTP 驱动确认断连之间的延迟，或没有可观察传输事件的静默对端在生产中的发生率。零期限继续允许真正在线的用户暂停上传。

**R2-04～06 的证据边界。** Range 条件中缺少 `Content-Encoding` 的源站 304 表示重新验证成功而省略字段，不据此生成 identity 或 gzip，也不查询未验证的本地缓存。实测在同一个源站、相同报价、同一已获取的预编码资源上对比两条路径，每次请求只调用上游一次。304 的 ETag、Last-Modified、Cache-Control 和 Vary 同时与该 URL 的 200 及直连 304 逐字段核对。已有 CSS 与缺失 CSS 的四次本地请求均未触达源模块；此项不等同于实现本地静态分段下载。未实测第三方缓存代理、Linux 主机、生产负载、RSS 或热替换。

**R2-02/03 的额外验证。** 对已经判定的 4xx/5xx，编码前保留原状态和非实体控制头。仅当编码失败替换了原应答时，使用这份无正文回退，一般资源不复制这份元数据。小许可/虚拟时间夹具占用一席，测到原来 `Retry-After: 120` 丢失的红灯；修正后分别核对等待准入到期的 503、25 ms 路由期限到达的 429 和 401，并检查挑战、`Cache-Control`、Vary、CORS 与空正文。`Retry-After` 在原错误没有该字段时仍省略；测试没有给原服务凭空加重试时长。普通拒绝和模块暂不可用仍是两个不同的错误。安全与 Rust 专项的静态结论分别检查了此回退、真实连接通知、绝对期限和写阻塞时取消；这些审读结论不替代线上测量。

**第三轮复评输入。** 已从本卡作者分支 rebase 到 `refs/heads/rust-refactor@d306128`，实际受测源码 `e63ea4ca80e23442385247e1c2c2c82bcf468407`。`backend/`、`contracts/`、`fixtures/`、前端、共享依赖/锁文件相对该基线均无改动。原 FX-1a 作者分支保持 `af1782f`。

```text
$ cargo fmt --all --check
$ cargo check --locked -p gateway
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 16.66s
$ cargo clippy --workspace --all-targets --locked -- -D warnings
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 3.22s
$ cargo deny --frozen check
advisories ok, bans ok, licenses ok, sources ok
$ cargo xtask check-all
  . totals: 103 rows, 101 handler functions, 11 public rows
all 6 checks passed. Red lines 1-4 are clean; the public allowlist and the route counts match contracts/routes.yaml.
```


**固定源上的发行二进制实测节选**（完整出站响应及每次请求断言见日志）。

```text
gateway TCP: HTTP 204, read-then-slow, module received b'ab'
gateway TCP: HTTP 206, read-then-slow, module received b'ab'
gateway UDS: HTTP 206, read-then-slow, module received b'ab'
gateway TCP: HTTP 204, explicit disconnect, module received b'a'
GET /api/stream/5 auth=1 offer='identity' status=503 coding=None bytes=79 length=79 vary=accept-encoding ACAO=* retry=None
GET /api/stream/5 auth=1 offer='gzip, identity;q=0' status=503 coding=gzip bytes=109 length=None vary=accept-encoding ACAO=* retry=None
GET /api/stream/5 auth=1 offer='br, *;q=0' status=503 coding=None bytes=0 length=0 vary=accept-encoding ACAO=* retry=None
GET /favorites auth=1 offer='gzip, identity;q=0' status=200 coding=gzip bytes=74 length=None vary=accept-encoding ACAO=None retry=None
HEAD /favorites auth=1 offer='gzip, identity;q=0' status=200 coding=gzip bytes=0 length=None vary=accept-encoding ACAO=None retry=None
wire_requests=21 upstream_version_requests=3 result=pass
matrix=18 controls=10 upstream_calls=28 transport=mt-gateway-TCP/HTTP-over-UDS result=pass
ranges mode=direct client_requests=14 upstream_calls=14 gzip_bytes=45 result=pass
ranges mode=gateway client_requests=14 upstream_calls=14 gzip_bytes=45 result=pass
static=4 upstream_calls=0 result=pass
```


**本轮 ADR-016 收尾。** 在 `e63ea4c` 网关 **326 passed / 0 failed / 0 ignored**，工作区 **1485 passed / 0 failed / 1 ignored**；唯一忽略项为既有 schema 生成器。完整鉴权矩阵 1311 格及宿主重启 PID 断言通过。网关 Lines 行覆盖率 **94.32%**。无闸门豁免。本次 62 个定向测试包含在网关总数内。压缩许可不可用和短路由期限的错误控制头回退另由 `expired_encoding_work_keeps_the_original_error_and_retry_fields` 覆盖。

```text
$ cargo test -p gateway --locked --no-fail-fast
test the_b8_matrix_has_no_unexplained_rows ... ok
$ cargo test --workspace --locked --no-fail-fast
test write_schemas ... ignored, generator: run with --ignored to rewrite contracts/*.schema.json
test the_exit_watcher_reports_a_killed_child_and_the_backoff_restarts_it ... ok
$ cargo llvm-cov --locked -p gateway --summary-only --fail-under-lines 80
compression/streaming.rs           210                 6    97.14%          21                 0   100.00%         123                 0   100.00%           0                 0         -
connection.rs                      233                 6    97.42%          23                 1    95.65%         126                 4    96.83%           0                 0         -
proxy/upload.rs                    264                42    84.09%          20                 2    90.00%         163                23    85.89%           0                 0         -
service/representation.rs          176                 4    97.73%           9                 0   100.00%         125                 2    98.40%           0                 0         -
TOTAL                             8809               592    93.28%         695                50    92.81%        5421               308    94.32%           0                 0         -
```

共享笔记 `FX-1b-third-review-e63ea4c-evidence.tar.gz` 保存 20 份日志、2 个本机标准库 HTTP 对照脚本；SHA-256 `9e5fdeacb0f76c44de56b52dc51a88d2d1fac7c3daa74075b15671f7e2ccb6f8`。R2-01～06 均提交第三轮正式复评，是否通过及能否合入由独立评审与总协调分别裁定。

### 第三轮复评 `2938509` 的专项返修 · R3-01

**R3-01 · 已改，待原评审专项签署。** 父提交 `47cd701`，本提交受测 `rust/services/gateway` 树为 `3d96e1219aa1ec5d054a01ff11eccb0c9094402b`。`04-hot-swap.md` §7 要求在一秒内报告模块离线。路由表返回 `Resolution::Unavailable` 时，网关在响应扩展里记录这次判断。对于需要 gzip 的此类错误信封，网关立即尝试取得当前 API 编码许可。许可空闲时发送原 JSON 的 gzip 表示，许可忙时沿用原 503 和适用的控制头，省去不可接受的正文。普通响应继续按原准入预算排队。`OfflineModule` 是进程内扩展，唯一写入点在鉴权后的路由判定；HTTP 头不参与该判断。

**单请求亲测。** 通过 `build_router` 发送带有效会话的 `GET /api/stream/5`，路由表中 playback 缺席。每行只有一个请求，忙态由测试直接持有一个逻辑许可构成。Tokio 虚拟时钟的计时区间从提交请求到取得响应头，读取和校验正文另行进行。

| `Accept-Encoding` | API 许可 | 修复前首头耗时 | 修复后首头耗时 | 实收响应 |
|---|---|---:|---:|---|
| `identity` | 忙 | 0 ms | 0 ms | 503，原 79 B JSON |
| `gzip, identity;q=0` | 空闲 | 0 ms | 0 ms | 503，gzip 解压后与原 JSON 逐字节一致 |
| `br, *;q=0` | 忙 | 0 ms | 0 ms | 503，0 B |
| `gzip, identity;q=0` | 忙 | **10,000 ms** | **0 ms** | 503，0 B |

四行均核对 `Vary: accept-encoding` 与 `Access-Control-Allow-Origin: *`，空响应同时核对省略 `Content-Type` 和 `Content-Encoding`。反向对照将同一 503 信封直接交给协商层，未写入离线路由标记；持有许可两秒时响应仍在等候，释放后正常交付原错误的 gzip 正文。另以既有用例验证通用 10 秒准入、25 ms 路由期限和原有 `Retry-After`、`WWW-Authenticate`、缓存及 CORS 头。上述忙态数据来自进程内正式路由与虚拟时钟。二进制 HTTP 对照使用空闲编码器；本轮没有测量生产网络延迟或执行 C9 整机崩溃恢复。

**R2-01～06 复验。** 以下为同一网关源码树上的命令，使用 `MT_NET_OFFLINE=1 CARGO_NET_OFFLINE=true`。

```bash
cargo test --locked -p gateway --lib service::representation::error_admission_tests -- --nocapture
cargo test --locked -p gateway --test slow_upload_http --test range_conditions --test final_representation --test proxy_transport --test duplex_http --test representation --no-fail-fast -- --nocapture
```

六个定向测试程序合计 62 项通过。客户端读完整个 204/206 后暂停再发送尾字节，直连和网关 TCP/UDS 的模块均收到 `ab`。21 个真实 TCP 请求再次核对 503 错误、控制头、SPA 及预检。日期/普通对照的 28 个请求逐个检查只访问上游一次。

```text
wire_requests=21 upstream_version_requests=3 result=pass
matrix=18 controls=10 upstream_calls=28 transport=mt-gateway-TCP/HTTP-over-UDS result=pass
ranges mode=direct client_requests=14 upstream_calls=14 gzip_bytes=45 result=pass
ranges mode=gateway client_requests=14 upstream_calls=14 gzip_bytes=45 result=pass
static=4 upstream_calls=0 result=pass
```

**本轮本地闸门。** 网关 328 项通过。工作区 1487 项通过，0 项失败，1 项既有 schema 生成器忽略。鉴权矩阵和宿主重启断言均通过。定向用例已计入全量结果。

```text
$ cargo fmt --all --check
[无输出，退出 0]
$ cargo check --locked -p gateway
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.78s
$ cargo clippy --workspace --all-targets --locked -- -D warnings
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 2.96s
$ cargo deny --frozen check
advisories ok, bans ok, licenses ok, sources ok
$ cargo xtask check-all
all 6 checks passed. Red lines 1-4 are clean; the public allowlist and the route counts match contracts/routes.yaml.
$ cargo test --locked -p gateway --no-fail-fast
test the_b8_matrix_has_no_unexplained_rows ... ok
$ cargo test --workspace --locked --no-fail-fast
test write_schemas ... ignored, generator: run with --ignored to rewrite contracts/*.schema.json
test the_exit_watcher_reports_a_killed_child_and_the_backoff_restarts_it ... ok
$ cargo llvm-cov --locked -p gateway --summary-only --fail-under-lines 80
TOTAL                             8824               591    93.30%         696                50    92.82%        5432               307    94.35%           0                 0         -
```

网关行覆盖率 **94.35%**。冻结区与补丁空白检查通过。共享笔记 `FX-1b-R3-01-3d96e12-evidence.tar.gz` 保存 15 份日志和 2 个标准库 HTTP 对照脚本，SHA-256 `811756926575be36a1402c93b53c9812b2150a4e52c0b75bdbeb0414347814ea`。
