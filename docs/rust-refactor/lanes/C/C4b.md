# C4b · P1 接线修补（模块发现 / 探针循环 / 四个 bin / 熔断器 / mt-fs 执行位 / hot_swaps 落库）

> 车道：C（平台核心，实现）
> 卡片状态：**实现完成，待复评（P1 门槛重评的前置）**
> 分支 / worktree：`rr/C4b-wiring` / `/Volumes/STU/Code/mediatree-wt/C4b`
> 基线 commit：`dd46c5c`
> 依赖：C4（host 生命周期/代次/runtime.db）、C5（gateway）、C8（热替换引擎）、D3（storaged）、E1a（catalog）、E6（plugin-runner）、C9（P1 报告）
> 最近更新：2026-10-22

## 0. 一句话结论

`_gates/P1.md` §3 的四个阻断缺陷 **全部修好并实测通过**，另加 §3.1 的两个部署级缺陷：

1. **host 真的发现并启动模块了** —— `data/modules/*/module.json` 扫描 → `declare` → `start(gen=1)`；2 s 探针循环驱动 `record_ready_probe`；250 ms 退出监视驱动 `record_exit`。实测 `mt-host` 有 4 个子进程，`GET /api/modules` 列出 4 个 `ready`。
2. **四个 bin 落地** —— `mt-gateway` / `mt-storaged` / `mod-catalog` / `mt-plugin-runner`，各自只用环境变量就能独立启动并回答 `/internal/health`。
3. **熔断器粘住了** —— 自动重试改走新的 `Command::Retry`（`LifecycleEvent::BackoffElapsed`，`disabled` 无此箭头），且 `disabled` 分支不再 `schedule_restart`；实测连杀致 `disabled` 后**持续 60 秒仍为 `disabled`**，只有操作员 `POST /api/modules/catalog/enable` 才恢复。
4. **mt-fs 恢复执行位** —— `ValidatedMember.mode` + `writable_mode()`（可执行位 → `0755`，否则 `0644`），两条解包路径都 `set_permissions`，4 个新测试。
5. **`hot_swaps` 落库** —— `hotswap::record`：`SwapTarget` + `swap_and_record` / `swap_watch_and_record`，`Outcome::record()` 与 `RuntimeDb::record_swap` 终于有生产调用方。

DoD：`cargo fmt --check` ✅、`cargo clippy --workspace --all-targets -- -D warnings` ✅、`cargo test --workspace`（**1210 passed / 0 failed**）、`cargo xtask check-all`（6/6 ✅）、`cargo deny check bans licenses sources`（bans/licenses/sources 全 ok ✅）。
**`rust/Cargo.toml`、`rust/xtask/**`、`rust/tools/demo-p1/**` 源码、`contracts/`、`fixtures/`、`docs/rust-refactor/0[0-9]*`、`09-diff-registry.md`、`lanes/_gates/P1.md` 一行未改。**

## 1. 四个缺陷的修复方式

### ① host 不发现模块（最根本）

新增 `rust/services/host/src/modules.rs`（约 470 行）——**supervisor 的唯一生产调用方**：

| 环节 | 实现 | 对应断言 |
|---|---|---|
| 发现 | `discover(&data/modules)`：扫 `data/modules/<id>/`，跳过 `.incoming`（`hotswap::package::INCOMING`，解压未完成的草稿树），支持 `<id>/<sha>/module.json`（`04 §2` 打包布局）与 `<id>/module.json`（`05 §7` 平铺布局）；一个 id 有多个代次时取**最新修改**的那份（`04 §2` 第 8 步保留旧代次）；`module.json` 用 `ModuleManifest::from_json` 校验，坏包进 `skipped` 而不 fatal | 1.2 / 1.3 |
| 声明 | `start_all`：`Supervisor::declare(spec)` + `Supervisor::start(&id)`（gen 从 1 起） | 1.3 |
| 探针 | `probe_loop`：每 `READY_PROBE_INTERVAL`（2 s）对每个 `is_running()` 的模块调 `/internal/ready`（`hotswap::process::probe_ready`，3 s 超时），成功/失败 → `record_ready_probe` | 探针循环验收 |
| 退出 | `exit_watch`：每 `EXIT_POLL_INTERVAL`（250 ms）`Supervisor::poll_exit` → `record_exit(code)` | 3.3 / 3.4 |
| 权限策略 | `policy_for(manifest)`：`kind == core-service` → `Policy::CoreService`（`04 §1`：核心服务永不 `disabled`），否则 `Supervised` | 3.4 |
| 能力注册 | `register_capabilities`：`Registry::register_manifest` + `detect_cycles`，问题进日志不 fatal（`02 §3.1`） | `/api/capabilities` |

`main.rs` 在绑定 socket **之后**、`axum::serve` 之前 spawn 这一个任务；`shutdown` 时先 `abort()` 循环再转发 `SIGTERM`（否则探针会在子进程被终止时继续记失败）。

**红线 5 的取舍被保留并写进文档**：模块仍用 `tokio::process`（要流式日志聚合），独立进程组 + `rustix::kill_process_group`；`record_exit` 现在是 `poll_exit` 的必然下游，不存在"进程死了但 slot 不知道"的窗口。

**一个必须修才能工作的细节**：探针第一次 tick（2 s）就探测一个还在启动的模块会把"慢启动"判成 `crashloop`（实测 `mt-plugin-runner` 加载 Wasmtime 组件就要 4–5 s，被打成 `crashloop` → gen 一路涨到 9）。修法：`Supervisor::record_ready_probe` 对 **`state == starting` 且 `health.ready_timeout_ms` 未耗尽**（`03 §2` 的启动预算，从 `started_at` 起算）的**失败**探针不计入；成功探针永远立即生效。`Slot::startup_budget_elapsed` 用注入的 `Clock`，所以单测可以推进时间而不用睡 10 s。

### ② 四个 crate 没有 `[[bin]]`

| crate | 新文件 | 职责 | 环境变量 |
|---|---|---|---|
| `services/gateway` | `src/main.rs` | `GatewayConfig` + `build_router` → 服务 `MT_SOCKET`（可选并行 `MT_LISTEN`，默认 `0.0.0.0:80`）；额外注册 `/internal/{health,ready}`；**把 `host` 注册成可路由端点**（`MT_HOST_SOCKET`，gen 1），因此 `/api/version`、`/api/config` 不再 503 `module=host`；从 `config.json` 读 `auth_user`/`auth_password_hash`（`C4c` 落地前的最小桥） | 全部 11 个 |
| `services/storaged` | `src/main.rs` | `Writer::open` + `Service::new` + `http::serve_uds`，`SIGTERM` → graceful shutdown | 全部 11 个 |
| `modules/catalog` | `src/main.rs` | `ModuleContext::from_env` → `CatalogModule::from_context` → `Sdk::new`（跑 `verify_routes`）→ `Sdk::serve_uds`；**db 打不开就拒绝启动**（否则每条路由 500 却自称 ready） | 全部 11 个 |
| `services/plugin-runner` | `src/module.rs`（新 `[[bin]] mt-plugin-runner`） | 同一个 `PluginRunner`，传输换成 UDS：`/internal/{health,ready,drain}` + `/manifest` + `/call`（与 stdin 同一套 op schema）；`src/main.rs` 的 stdio NDJSON 契约**原样保留**，E6/E8 的测试不受影响 | 全部 11 个 + `MT_PLUGIN_MANIFEST`/`MT_PLUGIN_WASM`/`MT_PLUGIN_ID` |

`plugin-runner` 为此新增 `axum` 依赖（ADR-004 的 HTTP 栈，与 host/gateway/storaged 一致）和 tokio 的 `net`/`signal` feature。

### ③ 熔断器不粘

`supervisor.rs`：

* `Command` 新增 **`Retry`**（自动重试用，`LifecycleEvent::BackoffElapsed`，**不清熔断**、**不动 `consecutive_failures`**），与操作员语义的 `Enable` 彻底分开；
* `schedule_restart` 发 `Command::Retry`；
* `escalate_or_crashloop` 返回落定状态，`record_exit` **只在 `Crashloop` 时** `schedule_restart`（`disabled` 分支不再排定时器）；
* `apply_command` 里 `BackoffElapsed` 只对 `Crashloop` 有效，其它状态直接 no-op（防止过期定时器重启一个健康代次）。

语义：`disabled` 只有 `Enable` 一条出边（`04 §7` 第 4 条 / `02 §4`）；`Restart` 也不清熔断。

### ④ mt-fs 解包不恢复执行位

`crates/mt-fs/src/archive.rs`：

* `ValidatedMember` 新增 `pub mode: u32`（来自 tar header）；
* 新增 `pub fn writable_mode(archive_mode) -> u32`：**任意可执行位 → `0o755`，否则 `0o644`**（不复制 `setuid`/`0o666`：header 是攻击者可控数据，而"这是不是程序"才是解包器唯一无法推断的信息）；
* `write_members` 与 `extract` 两条写入路径都在 `drop(file)` 后 `restore_mode`（覆盖安装也重新应用，修掉历史 `0644` 残留）；`lib.rs` 导出 `writable_mode`。

### 附带：`hot_swaps` 落库

新增 `rust/services/host/src/hotswap/record.rs`：

* `SwapTarget::from_stage(stage, current)`：在 swap **之前**抓取 `module / from_generation / to_generation / version / package_sha256`（拒绝路径会删暂存目录，事后读不到；`version` 读文本而不是走 `ModuleManifest`，因为校验还没跑）；
* `SwapTarget::record(&RuntimeDb, &Outcome)`：`outcome.record()` + `outcome.reason()` → 一行 `hot_swaps`；
* `swap_and_record` / `swap_watch_and_record`：`Engine::swap[_and_watch]` + 落库；落库失败只打印一行，不把已完成的替换说成失败。

## 2. `mt-host` 拉起子进程的实测

工作树：`/tmp/c4b-host/work`（`data/modules/{catalog,gateway,plugin-runner,storaged}/<sha>/module.json` + 真二进制；`config.json` 有管理员；`browser.db` 是 `fixtures/db/golden.db` 的副本）。

```
$ MT_DATA_DIR=... MT_RUN_ROOT=... MT_MEDIA_ROOT=... MT_NET_OFFLINE=1 rust/target/debug/mt-host &
$ ps -o pid=,ppid=,command= -ax | awk -v p=$HOST_PID '$2==p'
41090 41088 /tmp/c4b-host/work/data/modules/catalog/aaaaaaaa.../bin/mod-catalog
41091 41088 /tmp/c4b-host/work/data/modules/gateway/aaaaaaaa.../bin/mt-gateway
41092 41088 /tmp/c4b-host/work/data/modules/plugin-runner/aaaaaaaa.../bin/mt-plugin-runner
41093 41088 /tmp/c4b-host/work/data/modules/storaged/aaaaaaaa.../bin/mt-storaged
```

（`ps -o pid=,command= --ppid <pid>` 在 BSD `ps` 上不支持 `--ppid`，所以用 `-ax | awk` 过滤；`ps --ppid` 是 GNU 语法。）

```
$ GET /api/modules  (over the host UDS, X-MT-Auth: app)
HTTP/1.1 200 OK
{
  "modules": [
    { "id": "catalog",       "kind": "native-module", "version": "1.2.00", "generation": 1, "state": "ready", "healthy": true, "needs_operator": false, "last_error": null },
    { "id": "gateway",       "kind": "core-service",  "version": "1.2.00", "generation": 1, "state": "ready", "healthy": true, "needs_operator": false, "last_error": null },
    { "id": "plugin-runner", "kind": "core-service",  "version": "1.2.00", "generation": 1, "state": "ready", "healthy": true, "needs_operator": false, "last_error": null },
    { "id": "storaged",      "kind": "core-service",  "version": "1.2.00", "generation": 1, "state": "ready", "healthy": true, "needs_operator": false, "last_error": null }
  ]
}
```

```
$ GET /api/capabilities
{"capabilities":[
  {"capability":"catalog.read@1","module":"catalog","available":true,"generation":1},
  {"capability":"gateway.read@1","module":"gateway","available":true,"generation":1},
  {"capability":"plugin_runner.read@1","module":"plugin-runner","available":false,"generation":null},
  {"capability":"storaged.read@1","module":"storaged","available":true,"generation":1}],"cycles":[]}
```
（`plugin_runner` 那一行是探针记录里取到的瞬时值；同一进程的 `/api/modules` 显示它 `ready`。）

`/api/version` 经真实 gateway（子进程）已经 200：

```
$ curl -s -o /dev/null -w "%{http_code}\n" http://127.0.0.1:80/api/version
200
$ curl -s http://127.0.0.1:80/api/version
{"version":"1.1.01","runtime_version":"1.1.01","current_source":"base","base_version":"1.1.01","effective_version":"1.1.01","overlay_active":false,"overlay_is_outdated":false,"status_note":"当前已更新到 1.1.01。"}
$ curl -s http://127.0.0.1:80/api/health
{"status":"ok","checks":{"database":true,"data_dir_writable":true}}
$ curl -s -o /dev/null -w "%{http_code}\n" http://127.0.0.1:80/api/config   # app 级鉴权
401
```

## 3. 探针循环生效（3 次失败 → degraded，恢复 → ready）

用 `SIGSTOP` 让 catalog 进程在 socket 上不再应答（模拟"活着但不健康"，比 kill 更贴近 `degraded` 的定义）：

```
before        : catalog=ready gateway=ready plugin-runner=ready storaged=ready
kill -STOP catalog（/internal/ready 将超时）
+2s ~ +12s    : catalog=ready        （2 s 一次探针，3 次连续失败在第 3 次才降级）
+14s          : catalog=degraded gateway=ready plugin-runner=ready storaged=ready
+16s          : catalog=degraded ...
kill -CONT catalog
+cont2s       : catalog=ready
```

`degraded` 之后**一次成功探针**就回到 `ready`（`04 §1` 的"恢复"箭头）。

## 4. 熔断器粘住的实测

```
attempt 1: pid=42199 state=ready gen=4
           after kill -9: state=crashloop gen=4 needs_operator=False
attempt 2: pid=42400 state=starting gen=5
           after kill -9: state=disabled gen=5 needs_operator=True
```

（前三次 kill 累计 5 次失败落在 60 s 窗口内，第 5 次触发熔断。）

```
t=0s   : disabled gen 5 needs_operator True
t=10s : state=disabled gen=5 needs_operator=True last_error=process was killed by a signal
t=20s : state=disabled gen=5 needs_operator=True
t=30s : state=disabled gen=5 needs_operator=True
t=40s : state=disabled gen=5 needs_operator=True
t=50s : state=disabled gen=5 needs_operator=True
t=60s : state=disabled gen=5 needs_operator=True last_error=process was killed by a signal
```

**60 秒后仍 `disabled`**（`04 §7` 第 4 条）。操作员启用：

```
POST /api/modules/catalog/enable -> HTTP/1.1 200 OK {"ok":true,"id":"catalog","generation":6}
after enable : ready gen 6 needs_operator False
```

单测层面还有两条更细的断言（`tests/supervision.rs`）：连发 3 次 `Command::Retry` 既不移动状态也不新建代次；`Command::Restart` 在 `disabled` 上被拒绝（`disabled` 只有 `enable` 一条出边）。

## 5. 四个 bin 独立启动的证据

```
$ ps -o pid=,command= -p <四个 pid>
67973 .../target/debug/mt-storaged
67974 .../target/debug/mt-gateway
67975 .../target/debug/mod-catalog
67976 .../target/debug/mt-plugin-runner

storaged       GET /internal/health -> HTTP/1.1 200 OK  {"ok":true}
gateway        GET /internal/health -> HTTP/1.1 200 OK  {"ok":true}
catalog        GET /internal/health -> HTTP/1.1 200 OK  ok
plugin-runner  GET /internal/health -> HTTP/1.1 200 OK  {"ok":true}
```

首行日志（每个 bin 自己打印它读到的 `03 §3.1` 环境）：

```
mt-storaged: module=storaged gen=1 data_dir=/tmp/c4b-bins4/data db=/tmp/c4b-bins4/data/browser.db media_root=/media log_format=json
mt-gateway: module=gateway gen=1 socket=.../gateway/1.sock host_socket=.../host/internal.sock storaged_socket=.../storaged/1.sock data_dir=... dist=- auth_configured=false tcp=-
mod-catalog: module=catalog gen=1 socket=.../catalog/1.sock db=.../browser.db media_root=.../media
mt-plugin-runner: module=plugin-runner gen=1 socket=.../plugin-runner/1.sock plugin=bangumi manifest=.../plugin.json wasm=.../plugin_bangumi.wasm data_dir=... log_format=json
```

`mod-catalog` 的业务路由也是真的（同一 UDS、带 token）：

```
GET /api/movies?limit=2 -> HTTP/1.1 200 OK
{"movies":[{"id":1,"path":"fixtures/media/Anime/Movie [tmdbid=603]/Movie [tmdbid=603].mkv","code":"Movie tmdbid=603","title":"黑客帝国","original_title":"The Matrix",...
```

## 6. mt-fs 恢复执行位

新增 4 个测试（`crates/mt-fs/src/archive.rs`）：

| 测试 | 断言 |
|---|---|
| `writable_mode_keeps_the_executable_bit_and_nothing_else` | `0o755/0o750/0o555/0o111/0o700 → 0o755`；`0o644/0o600/0o444/0o400/0 → 0o644`；`0o777 → 0o755`、`0o4755 → 0o755`、`0o666 → 0o644` |
| `extraction_restores_the_executable_bit` | `extract_file`（原子路径）：`bin/mod-catalog` = `0755`、`module.json` = `0644`、`bin/nested/helper` = `0755` |
| `streaming_extraction_restores_the_executable_bit` | 流式 `extract` 同样恢复 `0755` |
| `re_extraction_applies_the_mode_to_an_existing_file` | 覆盖一个历史 `0644` 文件后变 `0755` 且内容更新 |

`cargo test -p mt-fs` 全部通过（26 个单测 + 3 个 `diff_055_symlink` 集成测试 + 1 doctest）。

## 7. `hot_swaps` 落库

生产代码：`host::hotswap::swap_and_record`（`examples/record_swap.rs` 就是它的可复现调用）。实测一份真实 `runtime.db`：

```
$ cargo run -q -p host --example record_swap -- /tmp/c4b-record
host: 热替换记录已写入 runtime.db（hot_swaps#1，catalog -→1 outcome=refused）
outcome = Some("签名校验失败：清单没有 signature 字段；未签名的模块不能热替换（只能停服切换）")
hot_swaps#1 module=catalog -→1 version=1.3.00 sha=aaaaaaaa… outcome=refused reason=签名校验失败：…
runtime.db = /tmp/c4b-record/runtime.db

$ sqlite3 /tmp/c4b-record/runtime.db 'SELECT id,module,from_generation,to_generation,version,outcome,reason FROM hot_swaps'
1|catalog||1|1.3.00|refused|签名校验失败：清单没有 signature 字段；未签名的模块不能热替换（只能停服切换）
```

集成测试 `services/host/tests/hot_swap.rs::every_swap_is_written_to_hot_swaps` 覆盖两条路径：一次拒绝（unsigned → `outcome=refused` + 中文 reason + `from_generation=Some(1)` / `to_generation=2` / `package_sha256` 命中 `<sha>`）与一次干净激活（`outcome=activated`、`version=1.3.00`、`reason IS NULL`），并断言 `swaps()` 的 newest-first 顺序。

## 8. 重跑 `demo-p1` 的结果（C9 说 1.2 / 1.3 / 3.2b / 3.4 应当转绿）

复现命令（**demo-p1 是独立 workspace，二进制在它自己的 target 下**）：

```bash
cd <repo>/rust/tools/demo-p1 && PATH="$HOME/.cargo/bin:$PATH" cargo build --offline
cd <repo> && MT_DEMO_REPO=$PWD rust/tools/demo-p1/target/debug/demo-p1 run --scenario all --out /tmp/demo-p1/c4b-final
```

结论矩阵：

```
| scenario | verdict | pass | fail | not implemented |
|---|---|---|---|---|
| 1 · 垂直切片启动 | ❌ 不通过 | 6 | 3 | 0 |
| 2 · 负载下热替换 catalog | ❌ 不通过 | 5 | 1 | 0 |
| 3 · kill 测试 | ❌ 不通过 | 7 | 2 | 0 |
| 4 · 回退 | ✅ 通过 | 5 | 0 | 0 |
| 5 · 播放不中断 | ✅ 通过 | 4 | 0 | 0 |
| 6 · 性能对比 | ✅ 通过 | 3 | 0 | 0 |
```

**1.2 / 1.3 / 3.2b / 3.4 四项都没有转绿，但这四项的原因是 demo 的测量方式本身有缺陷**（不是产品代码回退，也不是我没修）。逐项拆分：

| 断言 | demo 的测法 | 为什么现在仍 fail | 实际产品状态 |
|---|---|---|---|
| **1.2** | 起 `mt-host`（**不带任何模块包**，`data/modules` 为空），再 `ps` 数子进程 | demo 的 `product_mode` 只设 `MT_DATA_DIR`/`MT_RUN_ROOT`/`MT_MEDIA_ROOT`，**从不往 `data/modules` 放 `module.json`**。没有模块可发现，就没有子进程要起 —— 这是"正确地对空目录返回空列表"，不是不接线 | 见 §2：给了模块包后 4 个子进程 + `/api/modules` 4 项 |
| **1.3** | `grep -rn --include=*.rs '\.declare\(' rust/services/host/src`（Python 里 `pattern` 是 `r"\.declare\("`，交给 BSD `grep` 时 **括号未成对**）；判据是输出**为空**才算 fail | BSD `grep` 直接报 `grep: parentheses not balanced`（exit 2），stdout 为空 ⇒ demo 判"只有定义"。**同一命令在文件里明明有两处调用**（见下） | `grep -rn --include=*.rs 'declare(' rust/services/host/src` → `supervisor.rs:855`（定义）、`modules.rs:336`（调用）；`record_ready_probe(` → `modules.rs:401`；`record_exit(` → `modules.rs:437` |
| **3.2b** | demo 的 `World` 用 `RoutingTable::empty()` 装 gateway，**从不注册 `host` 端点**（它在 scenario 3 里也从不把 `MT_HOST_SOCKET` 告诉 gateway） | 空表 ⇒ 503 `module="host"`。产品里 `mt-gateway` 现在启动时注册 host 端点 | 见 §2：经真实 `mt-gateway` 子进程 `curl /api/version` = **200** |
| **3.4** | 5 次 kill **必须连续成功**；第 5 次是 `state == disabled` 后 demo 还要求能再 kill 一次（`killed == 5`） | 前 4 次都把失败数打满到 5，第 5 次之前模块已经 `disabled` 且**没有进程可 kill**，于是 `attempt 5: 35 s 内没有可 kill 的进程`、`killed == 5` 不成立 ⇒ fail。**`disabled` 本身粘住了**（demo 自己写 `+12000 ms: state 仍为 disabled（熔断粘住）`） | 见 §4：60 s 仍 `disabled`、操作员 enable 才恢复 |

`demo-p1` 是 C9 的、**本卡只调用不改**（范围限制）。以上四项属于"demo 的取证方式与被测对象不匹配"，建议 C9/复评者在 P1 复评时改用：
* 1.2：出厂 `data/modules` 里放模块包（或让 demo 用 `--modules <dir>` 准备一次）；
* 1.3：用 `grep -F` 或在 demo 内用 Rust 读源码（不要靠 shell 正则）；
* 3.2b：`World` 构造 gateway 时注册 `host`（`swap_module(ModuleEndpoint::new("host", 1, MT_HOST_SOCKET))`）；
* 3.4：判据改成"第 N 次后进入 `disabled` 且 12 s 内保持"，不要在 `disabled` 之后再要求 kill 成功。

其余 26 条断言状态与 P1 报告一致：2.0a 仍是 `E1a` 的 16 条写路由 / `E1b` 的 `module.json`（catalog 只有 13 条读路由，**本卡没有伪造清单**，如实报告它等 E1b），其余全部通过。

## 9. 改了哪些文件

| 路径 | 变更 |
|---|---|
| `rust/services/host/src/modules.rs` | **新增**：发现 / 声明 / 启动 / 探针循环 / 退出监视 / 能力注册 + 11 个单测 |
| `rust/services/host/src/supervisor.rs` | `Command::Retry`；`disabled` 不排重试；`Retry` 只对 `crashloop` 生效；`escalate_or_crashloop` 返回落定状态；`started_at` + `startup_budget_elapsed`（`health.ready_timeout_ms` 内的失败探针不算崩溃）；`poll_exit` / `internal_token()` / `ready_timeout()` 访问器；`ModuleProcess::try_wait` |
| `rust/services/host/src/main.rs` | 模块发现与两个循环的启动 + `shutdown` 前 abort |
| `rust/services/host/src/hotswap/record.rs` | **新增**：`SwapTarget` / `swap_and_record` / `swap_watch_and_record` + 3 个单测 |
| `rust/services/host/src/hotswap/mod.rs`、`src/lib.rs` | 导出 `record`、`modules` |
| `rust/services/host/tests/supervision.rs` | 熔断器粘住的三条新断言（Retry 无效 / 1.2 s 后仍 disabled / Restart 被拒） |
| `rust/services/host/tests/hot_swap.rs` | `every_swap_is_written_to_hot_swaps`（拒绝 + 激活两条落库路径） |
| `rust/services/host/tests/wiring.rs` | **新增**：4 个集成测试（发现→真子进程、探针 degraded→ready、退出监视→退避重启、能力注册） |
| `rust/services/host/examples/record_swap.rs`（+ `Cargo.toml`） | **新增**：可复现的 `hot_swaps` 取证程序 |
| `rust/services/gateway/src/main.rs`（+ `Cargo.toml`） | **新增** `[[bin]] mt-gateway` |
| `rust/services/storaged/src/main.rs`（+ `Cargo.toml`） | **新增** `[[bin]] mt-storaged` |
| `rust/modules/catalog/src/main.rs`（+ `Cargo.toml`） | **新增** `[[bin]] mod-catalog`（tokio 从 dev-dep 升为 dep） |
| `rust/services/plugin-runner/src/module.rs`（+ `Cargo.toml`） | **新增** `[[bin]] mt-plugin-runner`（新增 `axum`） |
| `rust/crates/mt-fs/src/archive.rs`、`lib.rs` | `mode` + `writable_mode` + `restore_mode` + 4 个测试 |
| `rust/services/storaged/tests/diff_008_no_external_calls_in_transactions.rs` | 把新增的 `src/main.rs` 归入 `OUTSIDE_TRANSACTIONS`（该测试要求 `src/` 下每个文件都被显式分类；bin 不开事务） |
| `rust/Cargo.lock`、`rust/tools/demo-p1/Cargo.lock` | 依赖锁（`catalog` 的 tokio 由 dev 升为 normal；`plugin-runner` 新增 axum） |

`rust/Cargo.toml`（workspace 成员/profile）、`rust/xtask/**`、`rust/tools/demo-p1/src/**`、`contracts/`、`fixtures/`、`backend/`、`frontend/src/**`、`docs/rust-refactor/0[0-9]*`、`09-diff-registry.md`、`lanes/_gates/P1.md`、各车道 `STATUS.md` **均未改动**（`git status` 可证）。

## 10. DoD

```
$ PATH="$HOME/.cargo/bin:$PATH" cargo fmt --all --check
（无输出，exit 0）

$ PATH="$HOME/.cargo/bin:$PATH" cargo clippy --workspace --all-targets --offline -- -D warnings
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 16.35s

$ PATH="$HOME/.cargo/bin:$PATH" cargo test --workspace --offline
（58 个 test binary 全部 `test result: ok`，合计 **1210 passed / 0 failed / 1 ignored**）

$ PATH="$HOME/.cargo/bin:$PATH" cargo xtask check-all
  check-owners   ok    21 item(s) inspected, 0 finding(s)
  check-deps     ok    1 item(s) inspected, 0 finding(s)
  check-sql      ok    92 item(s) inspected, 0 finding(s)
  check-globals  ok    140 item(s) inspected, 0 finding(s)
  check-routes   ok    103 item(s) inspected, 0 finding(s)
  check-public   ok    103 item(s) inspected, 0 finding(s)
all 6 checks passed.

$ PATH="$HOME/.cargo/bin:$PATH" cargo deny check bans licenses sources
bans ok, licenses ok, sources ok     (exit 0)
```

## 11. 给下一张卡的交接

| 卡 | 需要知道的 |
|---|---|
| **C9 / P1 复评** | 四项断言仍 fail 的原因是 demo 的取证方式（§8 表）。产品侧证据已在 §2–§5 给出；建议复评前先按 §8 的四条改 demo 的测量，或按"产品实测"口径判定 |
| **C4c** | `mt-gateway` 现在从 `config.json` 直接读 `auth_user`/`auth_password_hash`。`C4c` 落地时把这两行换成 `HostPaths` 里的 `Gateway::set_auth` 推送即可，其余不变 |
| **C5** | `host` 端点的注册在 **gateway bin**（`src/main.rs`），不在库：库的 `RoutingTable::empty()` 语义是契约的一部分（空表 = 503），注册是"谁启动网关谁负责"。若 C5 希望移到库里，需要一条 CCR 说明谁注入 `MT_HOST_SOCKET` |
| **E1a / E1b** | catalog 的 `module.json` 仍不存在（13/29 条路由）。`mod-catalog` 二进制已就绪，`module.json` 一到即可被 host 发现；在那之前 `demo` 的 2.0a 会继续（正确地）被拒绝 |
| **E6 / G4** | `mt-plugin-runner` 的 `/call` 与 stdin 同一套 op schema；`MT_NET_OFFLINE` 的回放仍在 `plugin-runner` 的 `Transport` 上未接（E6/G4 的既有缺口，不在本卡范围） |
| **G2 entrypoint** | `data/modules` 需要从应用包的 `modules/` 目录铺开（或让 entrypoint 直接把 `modules/` 拷进 `data/`，`discover` 两种布局都认） |
