# FX-4 · 内部通信的调用期限、事件帧与安全绑定

车道 C，实现，规模 S。分支 `claude/fx4-ipc-fd9fb6`，起点 `a61a8e8`。输入为 C7.review 的 H8 客户端部分、H9、H10，及 `03-contracts.md` §3。host 的 H8 调度变更归 C14。

## 0. 计划

| 规则与核对位置（起点） | 验收方法 |
|---|---|
| H8。`client.rs:114–137` 的连接和多次读写属于一次调用。`services/host/src/bootstrap.rs:344` 使用同步入口。 | 通过现有 `get` / `post` 验证总期限；用可控时间验证分段传输、等待取消与重试。 |
| H9。`ndjson.rs:43–58,81–91` 的读写器都应接受最大合法载荷。 | 检查 EOF、LF、CRLF、空行、最大载荷和超限时的读取计数。 |
| H10。`server.rs:193–204,315–324` 绑定前要检查目录、目标归属和类型，只回收已确认失效的 socket。 | 在测试专属目录中，通过正常绑定入口检查原文件、监听器、失效 socket 和同时启动的实例。 |

这三条为 Rust 进程间机制，冻结的 Python 没有对应入口。没有规格勘误、对外线路或共享数据契约变更。H10 的公共 Rust 绑定函数供后续运行骨架复用。

共享文件交接（ADR-015）。本卡只提交 `mt-ipc` 与本任务卡。集成者在合并时为 `Cargo.lock` 的 `mt-ipc` 条目增加 `rustix`、`tokio`、`tempfile`（测试用）三条已有依赖边。已在独立验证锁副本中确认只有这三行变动，未增删包或更新版本。提交原样配合旧锁使用 `--locked` 会被 Cargo 拒绝。

文件计划：`src/client.rs` 与新的内部期限模块（各少于 400 行），`src/ndjson.rs`（少于 300 行），新的绑定模块（少于 300 行）与 `src/server.rs`、`src/lib.rs` 的入口委托，`Cargo.toml`、crate README、单元与线路测试（每份少于 500 行）。三项主要边界是重试刷新期限、分块 CRLF 的额外字节、两个实例同时回收旧 socket。没有独立性能优化。

## 1. 进展

- 2026-11-28 核对基线、上述调用路径与 `11-w2-plan.md` §2.3 的卡间分工。
- H8。`get`、`post`、`send` 及新增可取消的 `send_async` 共用请求实现。非阻塞连接、重试、写入与解析响应都在同一绝对期限内，定时器和连接同时就绪时优先超时。兼容同步入口由临时运行时驱动，调用完成时回收。host 的同步调用点仍在 `bootstrap.rs:353`，宿主异步任务改用异步入口归 C14。
- H9。读取器在消费之前限制字节数，在恰好读到上限后的 CR 时最多再看一个字节。按 UTF-8 载荷字节计费，允许 LF、CRLF 及无换行的最后一帧。超限即结束读取，避免将残段交给订阅者。写端在任何扫描、写入前检查大小。
- H10。`Server::bind` 委托 `mt_ipc::bind(&Endpoint, bool)`。后者锁定私有目录 inode，以打开目录的内核引用完成绑定与探测。确认属主、类型、两类非阻塞探测均拒绝连接、inode 复核相同后，才相对于持锁目录删除。Linux 与 macOS 的新 socket 均为 `0600`。C11 可将监听器切换为非阻塞后传给 Tokio。

## 2. 验收证据

2026-11-28，rustup stable，`cargo 1.99.1`。原始日志保存在本 worktree 的 `rust/target/fx4/`。测试只使用临时夹具；Linux 实测使用一次性 arm64 容器，禁网、用户 `65534:65534`、无 capabilities、根文件系统只读，只从宿主只读挂载测试二进制。

### RED

以下是添加回归后、修改实现前运行 `cargo +stable test --offline --locked --no-fail-fast -p mt-ipc` 的输出节选。

```text
test ndjson::tests::maximum_writer_payload_round_trips_with_lf_or_crlf ... FAILED
test result: FAILED. 27 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.03s

test zero_call_budget_expires_before_connecting ... FAILED
test preserves_existing_files_and_symlinks ... FAILED
test verifies_existing_directory_even_when_creation_is_disabled ... FAILED
test duplicate_bind_preserves_the_live_inode_and_acceptor ... FAILED
test result: FAILED. 13 passed; 4 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
```

边界细化时另有两次 RED。模拟时间恰好到期的连接曾写出请求，修复后对端收到零字节。节点权限测试在默认 umask 下测得 `0755`，实现改为在返回监听器前设置 `0600`。

```text
$ cargo +stable test --locked --offline -p mt-ipc a_connection_ready_at_the_deadline
test client::deadline_tests::a_connection_ready_at_the_deadline_never_starts_a_write ... FAILED
assertion failed: bytes.is_empty()
$ cargo +stable test --locked --offline -p mt-ipc the_run_directory_is_private
test the_run_directory_is_private ... FAILED
assertion `left == right` failed
  left: 493
 right: 384
```

### GREEN

包级验证使用 `CARGO_RESOLVER_LOCKFILE_PATH="$PWD/target/fx4/Cargo.lock"`，从工作区锁复制并离线解析。工作区验证使用 `git checkout-index` 检出的独立测试副本，覆盖本卡源码及这份验证锁，保证独立插件工作区仍使用自己的锁。下列为命令及原始输出节选。

```text
$ cargo +stable test --locked --offline -p mt-ipc -q
test result: ok. 40 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.02s
test result: ok. 17 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
$ cargo +stable llvm-cov --offline --locked -p mt-ipc --summary-only --fail-under-lines 80
TOTAL                            2281               361    84.17%         171                39    77.19%        1425               247    82.67%           0                 0         -
$ CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld cargo +stable test --locked --offline --target aarch64-unknown-linux-musl -p mt-ipc --no-run --message-format=json
    Finished `test` profile [unoptimized + debuginfo] target(s) in 2.30s
```

Linux 两个测试可执行文件分别作为容器入口，以 `--test-threads=2` 执行，输出如下。

```text
test result: ok. 17 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s
test result: ok. 40 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.03s
```

工作区一次复验中 `host` 的负载热换用例失败。该用例的请求使用 `services/host/tests/hot_swap.rs:724` 自建 UDS 客户端。按相同断言单独复跑通过，保留失败输出。

```text
11987 requests succeeded and 3 failed: ["no head end in \"\"", "no head end in \"\"", "no head end in \"\""]
$ cargo +stable test --locked -p host --test hot_swap no_request_fails_while_a_module_is_replaced_under_load
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 26 filtered out; finished in 0.42s
```

### 工作区闸门

```text
$ cargo +stable fmt --all --check
$ cargo +stable clippy --locked --workspace --all-targets -- -D warnings
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.98s
$ cargo +stable deny --offline check
advisories ok, bans ok, licenses ok, sources ok
$ cargo +stable xtask check-all
all 6 checks passed. Red lines 1-4 are clean; the public allowlist and the route counts match contracts/routes.yaml.
$ cargo +stable test --locked --workspace --no-fail-fast
test no_request_fails_while_a_module_is_replaced_under_load ... ok
```

五项均以 0 退出。按最后一份 `workspace.log` 的 83 条 `test result:` 汇总为 1,368 通过、0 失败、1 项原有忽略。`git diff --check`、受保护路径检查均通过。未触及前端与独立工具工作区。

## 3. DIFF / CCR

均无。

## 4. 独立评审

本卡独立 Rust、代码质量和安全专项复评均通过。Rust 评审复跑了路径和权限用例。安全评审为静态复核。正式卡级评审文件由总协调派发的评审者维护。

| 专项 | 意见与处理 |
|---|---|
| Rust | 增加正式运行根 `0700` 与有效 UID 检查、连接重试的可控时钟断言、目录形式端点拒绝及内核引用加文件名的长度边界。 |
| 安全 | 让探测、绑定与清理锚定同一目录；逐跳校验系统别名，并按设备号与 inode 识别间接抵达的运行根。请求头与 NDJSON 载荷均在扫描和分配前检查长度。 |
| 调用兼容 | 精确 CRLF 前瞻使用可重试 `Interrupted` 的 `read_exact`。并发绑定断言精确要求一个成功、一个 `AddrInUse`。同步 host 调用保持兼容。 |

### 正式首评退改（`81d5dee`）

本轮基于 `6f4f3b7`，原树使用已提交的两份锁文件。协调者以 `9c388b5` 同步主锁，以 `6f4f3b7` 在 `tools/demo-p1/Cargo.lock` 只补 `mt-ipc → rustix, tokio`。本次未修改任何锁文件。

| 首评项 | 实现与验收 |
|---|---|
| R1-01（HIGH） | Darwin 逐级以 `O_SEARCH` 检查祖先 ACL。对直接父目录先加锁，再在同一描述符检查有效 UID、`0700` 模式与 ACL。可能扩大其他主体修改权限的授权触发拒绝，未知状态返回错误。通过原生 `acl_get_fd` 读取，ACL 及 qualifier 由 RAII 释放。只读元数据授权、服务有效 UID 对应的专用授权及可穿越的 `0111` 祖先均有正常用例。夹具在独立私有目录中设置 ACL，无其他主体参与，无竞争复现。 |
| R1-02（HIGH） | 在原工作树以 `--locked --offline` 直接运行 `demo-p1` 的 Clippy 和单元测试，使用其原锁及真实下游依赖。 |
| R1-03（MEDIUM） | 连接返回、第一次写请求头之前以同一 `Instant` 再查精确到期条件。暂停时钟下设置 100 µs 期限并让连接在 200 µs 就绪；调用超时、对端收到零字节。 |

**RED**。下列是 `cargo +stable test --locked --offline -p mt-ipc --no-fail-fast` 在原实现上的实际输出节选。

```text
test client::deadline_tests::connect_ready_between_the_precise_deadline_and_timer_tick_writes_nothing ... FAILED
expired call wrote 134 bytes
test acl_namespace_grants_preserve_existing_node_and_prevent_creation ... FAILED
```

**GREEN**。下列为最终源码在本工作树的输出节选。Linux arm64 通过静态 musl 测试二进制在断网、无特权、只读根的一次性容器执行，Darwin 专属测试在 Linux 目标上为 0 项。

```text
$ cargo +stable test --locked --offline -p mt-ipc -q
test result: ok. 41 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.04s
test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s
test result: ok. 17 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
$ cargo +stable clippy --manifest-path tools/demo-p1/Cargo.toml --locked --offline --all-targets -- -D warnings
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 1.21s
$ cargo +stable test --manifest-path tools/demo-p1/Cargo.toml --locked --offline --no-fail-fast
test result: ok. 8 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
$ cargo +stable llvm-cov --locked --offline -p mt-ipc --summary-only --fail-under-lines 80
TOTAL                            2403               373    84.48%         178                40    77.53%        1485               253    82.96%           0                 0         -
```

```text
$ CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld cargo +stable test --locked --offline --target aarch64-unknown-linux-musl -p mt-ipc --no-run --message-format=json
    Finished `test` profile [unoptimized + debuginfo] target(s) in 0.60s
$ docker run ... --entrypoint /ipc-test <本机 arm64 镜像> --test-threads=2
test result: ok. 17 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
test result: ok. 41 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.03s
```

工作区原锁五项闸门均以 0 退出。`r1-ws-test.log` 的 84 个测试组共 1,372 通过、0 失败、1 项原有忽略。源目录下实际命令与摘要如下。

```text
$ cargo +stable fmt --all --check
$ cargo +stable clippy --locked --offline --workspace --all-targets -- -D warnings
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 1.15s
$ cargo +stable test --locked --offline --workspace --no-fail-fast
$ cargo +stable deny --offline check
advisories ok, bans ok, licenses ok, sources ok
$ cargo +stable xtask check-all
all 6 checks passed. Red lines 1-4 are clean; the public allowlist and the route counts match contracts/routes.yaml.
```

实现侧代码、Rust FFI 和安全专项独立复核通过。正式卡级复评由原评审者执行。原始输出在 `rust/target/fx4/r1-*.log`。

### 正式二评退改（`2e3b3a7`）

R1-01 的剩余问题是 Darwin 上 `acl_get_fd` 同时用 `NULL/ENOENT` 表示无 ACL 和底层读取失败。本轮以 `e4747bf` 为基线，在同一个打开的目录描述符上调用 `fstatx_np`。只有读取成功才检查这份 `filesec_t` 快照中的 `FILESEC_ACL`；`filesec_query_property` 成功并返回零存在标记时确认无 ACL，非零时从同一快照取得并检查 ACL。任何一步的系统错误（包括 `ENOENT`）原样返回，发生在首次绑定或回收之前。快照和取得的 ACL 分别使用 `filesec_free` 和 `acl_free` 释放。本轮沿用两份已提交的锁文件及原精确期限实现，DIFF、CCR 均无。

回归使用了 `0700` 私有目录。成功对照通过真实系统调用确认无 ACL，随后成功回收旧端点并完成连接。失败对照只替换 `fstatx_np` 的原生调用，让它在当前线程设置 `errno = ENOENT` 并返回 `-1`。同一绑定流程把原始系统错误返回给调用方；没有目标时不产生节点，已有失效 socket 的设备号、inode 与权限全部保留。未模拟目录竞争。

**macOS arm64**。保留旧错误分类时，回归先因错误分支返回了监听器而失败。以下为 `rust/target/fx4/r2-red.log`、`r2-macos.log` 和 `r2-cov.log` 的原始输出节选。最终 62 项测试通过，包含原精确截止时刻用例。另已交叉链接 Intel macOS 三个测试程序，导入符号为 `_fstatx_np$INODE64`，未将链接计作 Intel 实跑。

```text
$ cargo +stable test --locked --offline -p mt-ipc confirmed_absence_allows_bind_but_an_enoent_query_preserves_the_node
test darwin_acl::tests::confirmed_absence_allows_bind_but_an_enoent_query_preserves_the_node ... FAILED
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 41 filtered out; finished in 0.00s
$ cargo +stable test --locked --offline -p mt-ipc --no-fail-fast
test darwin_acl::tests::confirmed_absence_allows_bind_but_an_enoent_query_preserves_the_node ... ok
test result: ok. 42 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.04s
test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s
test result: ok. 17 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
$ cargo +stable llvm-cov --locked --offline -p mt-ipc --summary-only --fail-under-lines 80
TOTAL                            2466               378    84.67%         185                41    77.84%        1522               253    83.38%           0                 0         -
```

**Linux arm64**。使用原锁交叉编译，随后在禁网、UID/GID 65534、无 capabilities、只读根、私有临时目录的一次性容器中运行两个实际测试目标。Darwin 专属测试编译为 0 项。共 58 项通过，原始证据在 `r2-linux-test.log`。

```text
$ cargo +stable clippy --locked --offline --target aarch64-unknown-linux-musl -p mt-ipc --all-targets -- -D warnings
$ CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld cargo +stable test --locked --offline --target aarch64-unknown-linux-musl -p mt-ipc --no-run --message-format=json
test client::deadline_tests::connect_ready_between_the_precise_deadline_and_timer_tick_writes_nothing ... ok
test result: ok. 41 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.03s
test result: ok. 17 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s
```

**ADR-016**。最终源码在原树和已提交的锁文件上执行五项均退出 0。`rust/target/fx4/r2-ws-test.log` 中 84 组汇总为 1,373 通过、0 失败、1 项原有忽略。Rust、代码质量和安全专项已复核；正式第三轮由原评审者执行。

```text
$ cargo +stable fmt --all --check
$ cargo +stable clippy --locked --offline --workspace --all-targets -- -D warnings
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 1.47s
$ cargo +stable test --locked --offline --workspace --no-fail-fast
test write_schemas ... ignored, generator: run with --ignored to rewrite contracts/*.schema.json
test no_request_fails_while_a_module_is_replaced_under_load ... ok
test a_killed_child_is_restarted_in_a_new_generation ... ok
$ cargo +stable deny --offline check
advisories ok, bans ok, licenses ok, sources ok
$ cargo +stable xtask check-all
all 6 checks passed. Red lines 1-4 are clean; the public allowlist and the route counts match contracts/routes.yaml.
```

**P1 独立锁**。原树原锁的格式检查、离线锁定 Clippy 和测试通过。

```text
$ cargo +stable clippy --manifest-path tools/demo-p1/Cargo.toml --locked --offline --all-targets -- -D warnings
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.77s
$ cargo +stable test --manifest-path tools/demo-p1/Cargo.toml --locked --offline --no-fail-fast
test result: ok. 8 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
```

## 5. 卡外分工

C14 负责 host 迁移调度与内部身份。C11、C11b 和 FX-5b 将现有服务的绑定调用逐步迁至公共入口。C7 评审的 M10–M13（诊断脱敏、身份类型、字段语法校验与残缺响应处理）未列入本次 H8–H10 的关闭范围。
