# FX-4 独立评审

> **第三轮正式复评通过。CRITICAL 0 · HIGH 0 · MEDIUM 0 · LOW 0。**
>
> 2026-11-28，实际被审 SHA `2ce52aa28c0f73d06798fa48567dc2b2ab99a666`。R1-01 已关闭，R1-02 和 R1-03 保持关闭。macOS arm64 62/62、Linux arm64 58/58、主工作区 ADR-016 五项通过。FX-4 满足独立评审门槛；总协调本地集成并复验后，C11 可依赖公共绑定入口。证据见 §5 第 3 轮。

### 第二轮记录

> **第二轮结论为需修改。CRITICAL 0 · HIGH 1 · MEDIUM 0 · LOW 0。C11 暂缓依赖。**
>
> 2026-11-28，实际被审 SHA `e4747bf6fabccdacce82877cc56ab10709ec6a90`。R1-02（下游独立锁）和 R1-03（首次写入前检查期限）已关闭。R1-01 已能保全宽授权目录里的节点，还需区分 Darwin 的“确认没有 ACL”和“读取目录属性失败”。逐项裁决和双平台验收见 §5。

### 首轮记录

> **首轮结论为需修改。CRITICAL 0 · HIGH 2 · MEDIUM 1 · LOW 0。**
>
> 第 1 轮，2026-11-28。被评审分支 `refs/heads/claude/fx4-ipc-fd9fb6`，实际被审 SHA `9c388b57d294943f1cd19c30b67ac3b3f5d5e456`。实现 `ced0856cbe616441d94cfbd75fd96840d9b7fe68`，共同基线 `ed644d7b9fbffe4ef890ae786b64285c4993d7d3`。评审分支 `refs/heads/claude/rv-fx4-ipc-3f55b6`。专项为 `rust-reviewer` 和 `security-reviewer`，均作静态审阅。下列命令由主评审独立执行。

**H9 可以关闭。** H8 客户端已经统一总期限和取消路径，首次写入还需一次到期检查。H10 在普通文件、活跃监听器和确认失效的临时端点上通过两平台实测，但 macOS 对目录有效写权限的判断仍有缺口。另外，主工作区的锁可直接使用，P1 验收工具的独立锁却已失效。三项的定位与复评条件见 §4。

## 1. 十步检查

| 步骤 | 结果与依据 |
|---|---|
| 1 改动归属 | `git diff --stat refs/heads/rust-refactor...HEAD` 对应 13 个文件，仅 `rust/crates/mt-ipc/**`、`lanes/C/FX-4.md`、协调者补交的 `rust/Cargo.lock`。 |
| 2 冻结区、契约和提交信息 | `git diff --quiet refs/heads/rust-refactor...HEAD -- backend/` 退出 0。文件清单没有金标、夹具、契约、规格、看板或其他任务卡。两条提交正文无工具署名。 |
| 3 测试强度 | 原有鉴权、解析及线路断言保留。测试临时目录改用 `tempfile`，新增 13 个单元和 5 个线路用例。未发现删测、新增忽略或放宽既有断言。RED 顺序有作者日志，提交本身包含测试与实现。 |
| 4 独立验收 | macOS 与 Linux arm64 上 `mt-ipc` 各 57/57，host 启动相关 9/9。主工作区及独立下游分别验证，见 §2。 |
| 5 规格抽查 | 对照 C7.review 的 H8–H10、03 §3 和 11 §2.3，逐项证据见 §3。 |
| 6 行为与契约 | 这些是 Rust 新增的本地进程机制，Python 没有对应的 UDS 入口。HTTP 方法、请求路径、内部令牌、响应载荷及存储格式未变。无 DIFF、CCR。 |
| 7 隔离与热替换 | `Server::bind` 已委托给公共绑定入口。现有服务仍有独立绑定代码，SDK 在 `rust/crates/sdk/src/runner.rs:523`，storaged 在 `rust/services/storaged/src/http.rs:382`，gateway、host、plugin-runner 分别在其 `main.rs:158`、`main.rs:93`、`module.rs:135`。采纳共享入口分属 C11、C11b、FX-5b、E6b。库本身没有代次、存储事务或检查点。 |
| 8 资源与安全 | 绝对截止时间包住请求 future，超限帧终止流，目录锁覆盖绑定事务；Darwin ACL 和到期写入边界见 §4。生产路径没有新增 `unsafe` 或后台遗留的 I/O 工作者。 |
| 9 代码质量 | `#![forbid(unsafe_code)]` 保留。新增最长文件 `bind.rs` 343 行。连接注入和小帧限额入口均为私有。保留的 `read_response` 跨 77 行；新增 `check_directory` 跨 59 行，路径、目录权限和链接递归收口于同一函数。 |
| 10 结论 | 需修改。独立工具无法按锁构建，macOS 私有目录条件不足。C14 继续负责 host 的调度与身份。 |

## 2. 独立验收与对照

在本评审树的 `rust/` 运行，rustup stable `cargo 1.99.1`、`rustc 1.99.1`，`MT_NET_OFFLINE=1 CARGO_NET_OFFLINE=true`。原始输出保存在本工作树忽略的 `rust/target/fx4-review/` 下。包级与工作区命令直接读取被审提交的锁，未指定锁文件替代路径。下列为实际命令和输出节选。

```text
$ cargo +stable check --locked --offline -p mt-ipc
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 3.11s
$ cargo +stable fmt -p mt-ipc --check
$ cargo +stable clippy --locked --offline -p mt-ipc --all-targets -- -D warnings
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 1.41s
$ cargo +stable test --locked --offline -p mt-ipc --no-fail-fast
test result: ok. 40 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.02s
test result: ok. 17 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
$ cargo +stable llvm-cov --locked --offline -p mt-ipc --summary-only --fail-under-lines 80
TOTAL                            2281               361    84.17%         171                39    77.19%        1425               247    82.67%           0                 0         -
$ cargo +stable test --locked --offline -p host --lib bootstrap::tests --no-fail-fast
test result: ok. 9 passed; 0 failed; 0 ignored; 0 measured; 150 filtered out; finished in 0.13s
$ cargo +stable fmt --all --check
$ cargo +stable clippy --locked --offline --workspace --all-targets -- -D warnings
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 1m 04s
$ cargo +stable deny --offline check
advisories ok, bans ok, licenses ok, sources ok
$ cargo +stable xtask check-all
all 6 checks passed. Red lines 1-4 are clean; the public allowlist and the route counts match contracts/routes.yaml.
```

```text
$ cargo +stable test --locked --offline --workspace --no-fail-fast
test write_schemas ... ignored, generator: run with --ignored to rewrite contracts/*.schema.json
test no_request_fails_while_a_module_is_replaced_under_load ... ok
test a_killed_child_is_restarted_in_a_new_generation ... ok
```

主工作区 ADR-016 五项均退出 0。`workspace.log` 的 83 条 `test result:` 合计 **1,368 通过、0 失败、1 忽略**，与作者记录的最终总数一致。作者曾记录一次 host 负载热换失败，本轮首次全量即通过。两项格式检查均无输出。覆盖率为 **82.67% 行覆盖**，达到 I/O 模块的 80% 门槛。`deny` 使用本机公告库，4 类通过，另有 12 条 warning。机器未安装独立的 `cargo-audit`。

**Linux 实跑。** 评审者从同一提交和原锁交叉编译原有两组测试，在本机 Linux arm64 容器以 UID/GID 65534、禁网、无 capabilities、只读根和私有临时夹具执行。容器直接执行只读挂载的测试二进制。下列两行分别来自 `linux-wire.log` 和 `linux-mt_ipc.log`。

```text
$ CARGO_TARGET_DIR="$PWD/target/fx4-linux" CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld cargo +stable test --locked --offline --target aarch64-unknown-linux-musl -p mt-ipc --no-run --message-format=json
$ docker run --rm --pull=never --platform=linux/arm64 --network=none --read-only --user=65534:65534 --cap-drop=ALL --security-opt=no-new-privileges --tmpfs /tmp:rw,nosuid,nodev,mode=1777 --mount "type=bind,src=$executable,dst=/test,readonly" --entrypoint /test mariadb:10.11 --test-threads=2
test result: ok. 17 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.05s
test result: ok. 40 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.07s
```

`$executable` 表示 Cargo JSON 输出中的各测试可执行文件。作者在 `FX-4.md` §2 另行报告了 macOS 与 Linux arm64 各 57/57、行覆盖率 82.67%，作者当时使用验证锁副本。以上为本轮重新构建和运行的结果。未实跑 Linux amd64。额外对 `x86_64-pc-windows-msvc` 做了 `cargo +stable check --locked --offline` 对照，父提交已因 `std::os::unix` / `IpcStream` 编译失败，此提交报 `error[E0432]: unresolved import crate::socket::connect_async`。Windows 并非本卡部署目标，不计新增回归。其他 Unix 的目录锚定分支会显式返回 `Unsupported`（`bind.rs:121`）。

**锁文件。** `git diff ed644d7 9c388b5 -- rust/Cargo.lock` 仅在 `mt-ipc` 增加 `rustix`、`tempfile`、`tokio` 三行。仓库原锁 Git blob 为 `2fba243a154974eb4caaa783ec4de0177367d57f`。P1 工具另有独立锁，运行下列三个入口均在依赖解析阶段退出 101。

```text
$ cargo +stable metadata --manifest-path tools/demo-p1/Cargo.toml --locked --offline --filter-platform aarch64-apple-darwin --format-version 1 >/dev/null
$ cargo +stable clippy --manifest-path tools/demo-p1/Cargo.toml --offline --locked --all-targets -- -D warnings
$ cargo +stable test --manifest-path tools/demo-p1/Cargo.toml --locked --offline --no-fail-fast
error: cannot update the lock file /Volumes/STU/Code/mediatree/.claude/worktrees/rv-fx4-ipc-3f55b6/rust/tools/demo-p1/Cargo.lock because --locked was passed to prevent this
```

该工具的 `cargo +stable fmt --manifest-path tools/demo-p1/Cargo.toml --all --check` 通过。用 `git archive ed644d7` 的副本执行同一 `metadata` 命令退出 0；用 `9c388b5` 的独立副本离线生成工具锁后，再加 `--locked` 也退出 0。副本差异仅新增 `mt-ipc → rustix`、`mt-ipc → tokio`，下游不需要 `tempfile` 开发依赖。其余三份独立锁（bangumi、hello-scraper、contract-harness）按同一目标离线解析通过。

## 3. 生产入口与规格抽查

以下短路径相对 `rust/crates/mt-ipc/`。这些规则来自 Rust IPC 契约或 C7 的边界要求，Python 对照均不适用。

| 项 | 入口、断言与结论 |
|---|---|
| H8 同步兼容 | `get`、`post` 到 `send`；`send` 在创建临时运行时前计算唯一 deadline，`send_async` 在首次被轮询时计算。两者均走 `client.rs:121`。真实 UDS 的 `wire.rs:154` 验证正常 GET，`:129` 验证零期限 POST。独立的 `socket::connect` 只给建连设限，成功后交还阻塞流。 |
| H8 重试与取消 | `socket.rs:207` 只在连接阶段对 `WouldBlock` / `Interrupted` 稍后重试，尚未写请求。`socket.rs:239` 校验同一 deadline 内的重试次数。`client/deadline_tests.rs:21,41,67,87,106` 覆盖建连挂起、阻塞写、分段读、任务继续推进、取消后对端收到 EOF，以及整刻同时就绪。`deadline.rs:26` 优先处理已就绪的计时器。首次写入的子毫秒边界见 R1-03。 |
| H8 生产 host | `rust/services/host/src/bootstrap.rs:344,353,390` 从真实 UDS 构造客户端，仍在异步任务中调用同步 `send`；兼容桥 `deadline.rs:49` 在当前线程等待作用域线程退出。单次库调用受限，host 外层 30 秒预算与相邻任务调度归 C14。本卡通过的 9 个 host 测试包含写者缺失、重试终止和迁移标记。 |
| H9 定界 | `ndjson.rs:56,65,81,94` 在缓冲读取前加 `Take(limit+1)`，只在末位可能是 CRLF 的 CR 时额外前瞻一个字节。按 UTF-8 字节计数，支持 LF、CRLF、EOF 末帧，跳过空行。保留旧版对帧尾额外 CR 的修剪；该字节仍计入预算，本库写端拒绝载荷内 CR/LF。 |
| H9 上限 | `ndjson.rs:162,188,200` 覆盖 1 MiB 多字节载荷在两种分隔符下往返、单字节分块、无换行末帧、超限时游标位置，以及超限后再次读取返回 `None`。`write_line` 先检查大小，超限时输出保持为空。源码搜索未发现 crate 外调用该读写器的生产路径，SDK 的事件客户端有独立实现。 |
| H10 新建与保全 | `server.rs:191` 委托公共 `bind`。`bind.rs:35,54,64` 验证目录链和直接父目录、持有目录 inode 的排他锁、设置 `0600`。`wire.rs:55,69,115,272` 验证普通文件内容、符号链接目标、活跃监听器 inode 与实际 accept、两种 `create_parent` 设置、目录 `0700` 和节点 `0600`。 |
| H10 失效回收 | `bind.rs:224,232,251` 要求有效 UID 的 socket，经 datagram 和 stream 两种非阻塞探测均得到 `ECONNREFUSED`，并二次比对设备及 inode，再相对持锁目录删除。`EPROTOTYPE` 或成功按占用处理，其余错误保留原节点。`wire.rs:88` 验证两个协作绑定者面对一个失效端点时只有一个成功，另一个收到 `AddrInUse`。 |
| H10 平台差异 | Linux 通过 `/proc/self/fd` 锚定，Apple 通过核对设备和 inode 的 `/.vol` 锚定；`bind.rs:264,274,294,321` 覆盖引用路径长度、运行根、系统别名和目录改名。普通活跃监听器的探测未向接受队列插入连接。繁忙队列与仅绑定尚未监听的端点未做动态验证，不据此推断误删。Darwin 有效权限另见 R1-01。 |

## 4. 问题与复评条件

| 编号 | 级别 | 定位、影响与所需修改 |
|---|---|---|
| R1-01 · H10 | **HIGH** | `src/bind.rs:45,194,201,251`。Darwin 的有效目录权限还包括扩展 ACL。即便属主及 `0700` 符合预期，ACL 仍能向其他主体授予增删目录项的权限。当前代码接受这种目录，随后按名字修改节点权限或回收旧端点；目录锁仅约束遵守同一锁的启动者，inode 复核与删除也并非一个原子操作。普通文件与监听器的保全因而依赖未检查的前提。依据为本机 Darwin `chmod(1)` 的 `delete`、`add_file`、`delete_child` 和 ACL 继承规则。请在 Darwin 确认与目录项变更相关的有效权限，或在无法确认时拒绝绑定/自动回收。用权限只读判定或私有临时目录的普通 ACL 夹具，断言宽授权时保留既有节点，正常私有目录仍能启动。 |
| R1-02 · 下游锁 | **HIGH** | `rust/tools/demo-p1/Cargo.toml:15,22`、`rust/tools/demo-p1/Cargo.lock:667`。P1 工具经 host/gateway 引用共享库，独立锁仍只列 `subtle`。父提交能离线解析，本次原树的锁定 Clippy 和测试都无法启动。请由共享锁所有者补上 §2 验证的两条运行依赖边。复评应在仓库原树运行该工具的 `--locked --offline` 检查与测试。 |
| R1-03 · H8 客户端 | **MEDIUM** | `src/client.rs:129,132`、`src/deadline.rs:22,26,31`。初次检查与操作最终返回之间，只依靠外层定时器切换；连接完成后立即写首个请求字节。Tokio 1.54.1 的 `src/runtime/time/source.rs:17` 将期限向上取整至毫秒。连接在精确截止时刻之后、计时器就绪之前恢复，或一次轮询跨过截止时刻时，写阶段可能仍被启动，调用方最终却得到 `TimedOut`。`deadline_tests.rs:87` 的两路 `sleep_until` 共享整秒唤醒。请在连接返回、准备开始写入前核对同一绝对时刻，用可控时钟验证这两个时刻分离时写入计数为零。已发送的请求仍可能由对端完成。 |

## 5. 复评记录

### 第 2 轮 · 2026-11-28

复评对象 `refs/heads/claude/fx4-ipc-fd9fb6@e4747bf6fabccdacce82877cc56ab10709ec6a90`，与首轮 `9c388b5` 比较两个提交。`6f4f3b7` 只补 P1 工具锁，`e4747bf` 修正 Darwin 权限与写入前的期限检查。实跑时，评审工作树与被审树只差首轮报告，源码和两份锁完全相同。第 1–4 节保留首轮结论及当时的行号。

| 首评项 | 复核证据 |
|---|---|
| R1-01 · Darwin 目录权限 | `bind.rs:210` 在继续遍历前检查当前祖先 ACL。`:37` 打开直接父目录并加锁，`:41–48` 在同一描述符上复核有效 UID、`0700` 和私有目录 ACL，通过后才绑定或回收。其他主体的目录项变更授权被拒绝。原有普通文件、符号链接和监听器保全测试在两平台均通过。独立 macOS 测试还验证了直接父目录和更高祖先授予 `add_file` 时旧节点的设备号与 inode 保留，空目标不创建；仅服务用户获写授权、仅授予 `readattr`、祖先可穿越但不可列出的合法配置均可正常连接。对应 `tests/darwin_acl.rs:23,57,80`。 |
| R1-02 · P1 工具锁 | `rust/tools/demo-p1/Cargo.lock:667` 的增量仅含 `rustix` 和 `tokio`，文件 Git blob 为 `541d72db71f0db35d45099a95a46a6aa48450565`。主锁沿用 `2fba243a`。以工具自己的 manifest 和仓库原锁执行离线解析、格式、全目标 Clippy 和测试，8/8 通过。 |
| R1-03 · 写入前的期限 | `client.rs:132–136` 在连接返回后、首次写请求头前再次检查相同的 `end`。`deadline.rs:16` 用 `Instant::now() >= deadline` 判定到期。`client/deadline_tests.rs:106` 将期限设为 100 µs，令连接在 200 µs 就绪，断言 `TimedOut`、对端读到 EOF 且零字节。macOS、Linux 各通过一次。该断言覆盖连接就绪时已过期的边界，已发送请求的后续处理仍由对端决定。 |

**平台实现。** Darwin 的新增 FFI 仅位于 `src/darwin_acl.rs`。对照本机 SDK 的 `sys/acl.h`、`sys/fcntl.h` 和 `membership.h`，目录用 `O_SEARCH | O_NOFOLLOW` 检查，权限掩码为 64 位，主体标识为 16 字节 UUID。ACL 和 qualifier 分别由 `AclAllocation` 接管，每份分配只释放一次，借用的 entry 在 ACL 存活时读取。Linux 继续使用原有属主、模式和目录句柄逻辑。安全保证以启动者遵守同一目录锁为前提。

**Darwin 的错误返回。** macOS 27.2.1 在 `0700` 临时目录下，对无 ACL 的普通目录返回 `empty NULL ENOENT`；对只有一条 `readattr` 授权的目录返回 `readattr entries 1 end EINVAL`。这只验证两种正常状态。Apple 公开 Libc `71bbe350` 的实现显示，仓库使用的 `ACL_FIRST_ENTRY`、`ACL_NEXT_ENTRY` 对有效且保持存活的库内 ACL 分别访问第一条、下一条，空表和末尾都进入索引越界的 `EINVAL` 分支。Rust 保持此 ACL 的所有权，未构造或改写其内部布局。[Apple acl_entry.c](https://github.com/apple-oss-distributions/Libc/blob/71bbe350ab79eef58113991d817ccc6165061a64/posix1e/acl_entry.c#L115-L145)

对 `ENOENT`，`acl_get_fd` 先调用针对 fd 的 `fstatx_np`，成功后才读取 `FILESEC_ACL`。无 ACL 时，`statx1` 清除该属性，`filesec_get_property` 对缺失属性设置 `ENOENT`。因此“无 ACL”确实可以产生该返回值；底层状态查询失败也从同一个 `acl_get_fd` 空指针出口返回。[Apple acl_file.c](https://github.com/apple-oss-distributions/Libc/blob/71bbe350ab79eef58113991d817ccc6165061a64/posix1e/acl_file.c#L66-L89) · [Apple statx_np.c](https://github.com/apple-oss-distributions/Libc/blob/71bbe350ab79eef58113991d817ccc6165061a64/sys/statx_np.c#L165-L215) · [Apple filesec.c](https://github.com/apple-oss-distributions/Libc/blob/71bbe350ab79eef58113991d817ccc6165061a64/gen/filesec.c#L148-L162)

**R1-01 仍有一项 HIGH。** `src/darwin_acl.rs:50–57` 将整个 `acl_get_fd` 的 `NULL / ENOENT` 直接转为 `Ok(())`。即使进程持有有效目录 fd，Darwin VFS 读取底层属性仍可能失败。XNU 的扩展 stat 在取得 vnode 后调用 `vnode_getattr` 并传播错误。Apple 的 SMB 实现是一个有源码依据的例子：属性缓存未命中会查询服务器，远端对象或路径不存在均映射为 `ENOENT`，该查询错误可以一路返回给 `acl_get_fd`。这时绑定代码放行了未完成的权限检查。此结论没有观察到后续绑定、改权或删除成功，也没有据此推断 APFS 的正常目录会发生误删。[XNU fd 分派](https://github.com/apple-oss-distributions/xnu/blob/f6217f891ac0bb64f3d375211650a4c1ff8ca1ea/bsd/kern/kern_descrip.c#L5512-L5528) · [XNU 属性查询](https://github.com/apple-oss-distributions/xnu/blob/f6217f891ac0bb64f3d375211650a4c1ff8ca1ea/bsd/vfs/vfs_vnops.c#L1541-L1549) · [SMB 属性刷新](https://github.com/apple-oss-distributions/smb/blob/a4320c1ed655fe99ca882a43c84cd820ea10d2af/kernel/smbfs/smbfs_vnops.c#L143-L180) · [SMB 错误映射](https://github.com/apple-oss-distributions/smb/blob/a4320c1ed655fe99ca882a43c84cd820ea10d2af/kernel/netsmb/smb_subr.c#L133-L137)

**关闭条件。** 在同一目录 fd 上分开判定两步：先确认扩展属性查询成功，再判断查询结果中是否存在 ACL（例如 `fstatx_np` 成功后用 `filesec_query_property`）。前一步失败时应在首次绑定前返回错误。用受控的属性读取结果区分“成功且无 ACL”和“读取失败且错误为 `ENOENT`”，分别断言前者可绑定、后者保全原节点。Rust 专项与安全专项分别核对了 ACL 和 qualifier 的 FFI 生命周期；安全专项结合 Apple Libc 源码确认了有效 ACL 的 `EINVAL` 结束条件。R1-02、R1-03、H9 均已关闭。

**本轮独立运行。** rustup stable 1.99.1，`MT_NET_OFFLINE=1 CARGO_NET_OFFLINE=true`，macOS 包级用例在本轮新建的 `0700` 临时目录下运行。记录位于 `rust/target/fx4-r2-review/`、`rust/target/fx4-r2-demo/logs/`、`rust/target/fx4-r2-linux-logs/`。下列为评审者的命令与输出节选。

```text
$ cargo +stable check --locked --offline -p mt-ipc
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.81s
$ cargo +stable fmt -p mt-ipc --check
$ cargo +stable clippy --locked --offline -p mt-ipc --all-targets -- -D warnings
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.57s
$ cargo +stable test --locked --offline -p mt-ipc --no-fail-fast
test result: ok. 41 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.02s
test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s
test result: ok. 17 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
$ cargo +stable llvm-cov --locked --offline -p mt-ipc --summary-only --fail-under-lines 80
TOTAL                            2403               372    84.52%         178                40    77.53%        1485               253    82.96%           0                 0         -
$ cargo +stable test --locked --offline -p host --lib bootstrap::tests --no-fail-fast
test result: ok. 9 passed; 0 failed; 0 ignored; 0 measured; 150 filtered out; finished in 0.14s
$ cargo +stable metadata --manifest-path tools/demo-p1/Cargo.toml --locked --offline --filter-platform aarch64-apple-darwin --format-version 1 >/dev/null
$ cargo +stable fmt --manifest-path tools/demo-p1/Cargo.toml --all --check
$ cargo +stable clippy --manifest-path tools/demo-p1/Cargo.toml --locked --offline --all-targets -- -D warnings
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 6.93s
$ cargo +stable test --manifest-path tools/demo-p1/Cargo.toml --locked --offline --no-fail-fast
test result: ok. 8 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
$ CARGO_TARGET_DIR="$PWD/target/fx4-linux" CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld cargo +stable test --locked --offline --target aarch64-unknown-linux-musl -p mt-ipc --no-run --message-format=json
$ docker run --rm --pull=never --platform=linux/arm64 --network=none --read-only --user=65534:65534 --cap-drop=ALL --security-opt=no-new-privileges --tmpfs /tmp:rw,nosuid,nodev,mode=0700,uid=65534,gid=65534 --mount "type=bind,src=$executable,dst=/test,readonly" --entrypoint /test mariadb:10.11 --test-threads=2
test result: ok. 41 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.03s
test result: ok. 17 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
```

Linux 使用本轮重新构建的 musl 二进制。Linux 上 Darwin 专属目标编入 0 项，macOS 实际执行该目标的 3 项。`FX-4.md` 记录的作者 RED 由作者运行；评审者独立执行修订版本的 GREEN。两平台测试计数及 82.96% 行覆盖率与作者记录一致。H8 的 host 调度仍归 C14。

**ADR-016。** 以下五项全部退出 0。`workspace.log` 中 84 个测试组合计 **1,372 通过、0 失败、1 原有忽略**，与作者本轮总数一致。被忽略的是手动生成契约文件的 `write_schemas`。冻结区和额外契约差异为空。

```text
$ cargo +stable fmt --all --check
$ cargo +stable clippy --locked --offline --workspace --all-targets -- -D warnings
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 1.71s
$ cargo +stable test --locked --offline --workspace --no-fail-fast
test write_schemas ... ignored, generator: run with --ignored to rewrite contracts/*.schema.json
test no_request_fails_while_a_module_is_replaced_under_load ... ok
test a_killed_child_is_restarted_in_a_new_generation ... ok
$ cargo +stable deny --offline check
advisories ok, bans ok, licenses ok, sources ok
$ cargo +stable xtask check-all
all 6 checks passed. Red lines 1-4 are clean; the public allowlist and the route counts match contracts/routes.yaml.
```

### 第 3 轮 · 2026-11-28

实际被审 SHA `2ce52aa28c0f73d06798fa48567dc2b2ab99a666`，父提交 `e4747bf6fabccdacce82877cc56ab10709ec6a90`。本轮增量只涉及 `mt-ipc` 的绑定、Darwin ACL 实现和对应回归，以及作者卡级记录。评审树与被审树的差异只有本报告。

| 项目 | 复核结果 |
|---|---|
| R1-01 · 属性读取失败 | 正式 `bind` 选用 `darwin_acl::check`，在持锁父目录的同一 fd 上检查，然后才尝试绑定或回收。祖先检查也使用同一属性读取实现。`FileSecurity::read` 遇到 `fstatx_np` 非零返回就捕获原始 `errno` 并退出，`ENOENT` 同样返回给调用方。`filesec_query_property` 和 `filesec_get_property` 各自的失败也会终止流程。见 `src/bind.rs:29,52,60,223`、`src/darwin_acl/filesec.rs:49,65,71`。 |
| R1-01 · 确认没有 ACL | `fstatx_np` 成功后，在新取得的同一个 `filesec_t` 上查询 `FILESEC_ACL`。只有查询成功且 `present == 0` 才返回 `None`。属性存在时，取出 ACL，拒绝异常空指针，沿用前轮的条目规则。见 `src/darwin_acl.rs:55`、`src/darwin_acl/filesec.rs:57`。 |
| R1-01 · 节点保全 | `src/darwin_acl/tests.rs:23` 使用真实 `0700` 临时目录并核对传入的 fd 指向该目录。失败分支仅将原生属性读取替换为 `-1` 并设置线程 `errno=ENOENT`。空目标保持为空，已有失效 socket 的设备号、inode、模式均保留。成功分支通过真实 `fstatx_np` 确认没有 ACL，随后回收原端点，实际完成 `connect` 和 `accept`。这是受控属性读取失败，未实跑 SMB 故障。 |
| R1-02 · 保持关闭 | 两份锁的 Git blob 仍为 `2fba243a`（主工作区）、`541d72db`（`demo-p1`）。本轮在原树以工具自身的锁重新解析依赖，全目标 Clippy 与测试通过。 |
| R1-03 · 保持关闭 | 本轮未动 `client.rs`、`deadline.rs` 或其测试。精确期限 100 µs、连接 200 µs 就绪、对端收到零字节的原用例在 macOS 和 Linux 均通过。H8 的 host 调度仍归 C14。 |

**本轮独立验收。** 在评审树 `rust/` 使用 rustup stable 1.99.1 和仓库原锁，`MT_NET_OFFLINE=1 CARGO_NET_OFFLINE=true`。以下为评审者实跑的命令与原始输出节选。作者记录的 RED 未计入评审者实跑数。

**macOS arm64** 通过 62/62，行覆盖率 83.38%。现有 3 项 ACL 测试还验证宽授权父目录或祖先被拒绝，以及合法授权仍能绑定。host 启动相关测试 9/9。日志位于 `rust/target/fx4-r3-review/`。

```text
$ cargo +stable check --locked --offline -p mt-ipc
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.75s
$ cargo +stable fmt -p mt-ipc --check
$ cargo +stable clippy --locked --offline -p mt-ipc --all-targets -- -D warnings
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.46s
$ cargo +stable test --locked --offline -p mt-ipc --lib confirmed_absence_allows_bind_but_an_enoent_query_preserves_the_node
test darwin_acl::tests::confirmed_absence_allows_bind_but_an_enoent_query_preserves_the_node ... ok
$ cargo +stable test --locked --offline -p mt-ipc --no-fail-fast
test result: ok. 42 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.02s
test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s
test result: ok. 17 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
$ cargo +stable llvm-cov --locked --offline -p mt-ipc --summary-only --fail-under-lines 80
TOTAL                            2466               377    84.71%         185                41    77.84%        1522               253    83.38%           0                 0         -
$ cargo +stable test --locked --offline -p host --lib bootstrap::tests --no-fail-fast
test result: ok. 9 passed; 0 failed; 0 ignored; 0 measured; 150 filtered out; finished in 0.14s
```

**Linux arm64** 通过 58/58。原锁交叉编译后，在禁网、无 capabilities、只读根的本机 Linux 容器中以 UID/GID 65534 运行，临时目录 `0700`。Darwin 专属测试目标为 0 项。日志位于 `rust/target/fx4-r3-linux-logs/`。另为 Intel macOS 交叉链接了三个测试程序，`nm -u` 核对其均导入 `_fstatx_np$INODE64`；Intel 只计链接检查。

```text
$ cargo +stable clippy --locked --offline --target aarch64-unknown-linux-musl -p mt-ipc --all-targets -- -D warnings
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 2.04s
$ CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld cargo +stable test --locked --offline --target aarch64-unknown-linux-musl -p mt-ipc --no-run --message-format=json
$ docker run --rm --pull=never --platform=linux/arm64 --network=none --read-only --user=65534:65534 --cap-drop=ALL --security-opt=no-new-privileges --tmpfs /tmp:rw,nosuid,nodev,mode=0700,uid=65534,gid=65534 --mount "type=bind,src=$executable,dst=/test,readonly" --entrypoint /test mariadb:10.11 --test-threads=2
test result: ok. 41 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.03s
test result: ok. 17 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s
$ cargo +stable test --locked --offline --target x86_64-apple-darwin -p mt-ipc --no-run --message-format=json
```

**P1 独立锁**。原树 `metadata`、格式、Clippy 和 8 项测试均通过。日志位于 `rust/target/fx4-r3-demo-logs/`。

```text
$ cargo +stable metadata --manifest-path tools/demo-p1/Cargo.toml --locked --offline --filter-platform aarch64-apple-darwin --format-version 1 >/dev/null
$ cargo +stable fmt --manifest-path tools/demo-p1/Cargo.toml --all --check
$ cargo +stable clippy --manifest-path tools/demo-p1/Cargo.toml --locked --offline --all-targets -- -D warnings
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.96s
$ cargo +stable test --manifest-path tools/demo-p1/Cargo.toml --locked --offline --no-fail-fast
test result: ok. 8 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
```

**ADR-016 与最终裁决。** 五项均退出 0。`workspace.log` 的 84 组 `test result:` 合计 **1,373 通过、0 失败、1 项原有忽略**。`write_schemas` 为手动生成契约文件的用例。源码及原锁的冻结区检查通过。工作区计数、两平台包级计数和行覆盖率均与作者记录一致。

```text
$ cargo +stable fmt --all --check
$ cargo +stable clippy --locked --offline --workspace --all-targets -- -D warnings
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 1.46s
$ cargo +stable test --locked --offline --workspace --no-fail-fast
test write_schemas ... ignored, generator: run with --ignored to rewrite contracts/*.schema.json
test no_request_fails_while_a_module_is_replaced_under_load ... ok
test a_killed_child_is_restarted_in_a_new_generation ... ok
$ cargo +stable deny --offline check
advisories ok, bans ok, licenses ok, sources ok
$ cargo +stable xtask check-all
all 6 checks passed. Red lines 1-4 are clean; the public allowlist and the route counts match contracts/routes.yaml.
```

安全专项复核了同一目录 fd 的失败传播和绑定顺序；Rust 专项核对了 Apple ABI 和所有权。`rustix::fs::Stat` 与 Darwin `libc::stat` 对应，快照由 `filesec_free` 释放，提取的独立 ACL 由 `acl_free` 释放，系统错误在析构前捕获。两项专项均通过。属性查询与 ACL 提取自身返回错误时的处理以静态审阅核实。**本轮关闭 R1-01，三项首评问题全部关闭。** 裁决仅覆盖 FX-4，C14 的 host 调度和集成后的 ADR-016 仍按各自分工执行。DIFF、CCR 均无。

## 自查

| 轮次 | 量 | 质 | 关联 | 方式 |
|---|---|---|---|---|
| 首轮 | 保留门槛所需命令和关键原文 | 区分双平台实跑、作者历史记录与静态条件 | 主锁、P1 独立锁、host 职责分别定位 | 每条退改给出可核查的复评条件 |
| 第二轮 | 逐项复核首评三条及全量闸门 | 原锁实跑，分开记录 Apple 源码与普通权限夹具 | 复评限于 `9c388b5..e4747bf`，保留 C14 分工 | 最新裁决放在文件开头，历史问题保留原行号 |
| 第三轮 | 复核 R1-01 与两项已关闭问题 | 区分真实无 ACL、错误替身、双平台运行与 Intel 链接 | 结论对应 `2ce52aa`，集成后闸门归总协调 | 顶部给出当前裁决，§5 保留两轮复评证据 |
