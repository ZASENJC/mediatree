# plugin-runner

一个 Wasm 插件一个进程（ADR-005），承载 `mediatree:scraper@1` Component
（ADR-008）。由任务卡 **E6** 实现。

## 目录结构

| 文件 | 职责 |
|---|---|
| `src/lib.rs` | 公开面：`PluginRunner`、`Manifest`、`NetPolicy`、`CacheStore` 等 |
| `src/bindings.rs` | `bindgen!` 生成 `mediatree:scraper@1` 的宿主侧绑定 |
| `src/manifest.rs` | 解析并**校验** `plugin.json`；拒绝非 wasm 插件、`fs`/`exec` 授权、逃逸的 `entry` |
| `src/runtime.rs` | Wasmtime 宿主：`StoreLimits`、fuel + epoch、并发信号量、五个导出的调用路径、单次调用的 store 数据 |
| `src/net.rs` | 网络策略：白名单、宿主侧逐跳重定向、8 MiB 响应上限、`min_interval_ms` |
| `src/cache.rs` | `cache-get` / `cache-put` 的存储与 B4 语义（空 → DELETE、TTL 截断、UTC 过期） |
| `src/singleflight.rs` | 按插件隔离的 single-flight，替代 Python 的 `_task_cache` |
| `src/json.rs` | WIT 值类型 ↔ JSON 的映射，键名与 WIT 字段名逐字一致 |
| `src/main.rs` | 每插件进程的入口：`--self-check` 与 NDJSON 请求循环 |
| `tests/` | 用 `rust/plugins/examples/hello-scraper` 的真 wasm 跑验收 |

## 契约 → 实现的对应关系（03-contracts.md §8）

| WIT | 实现 | 强制执行点 |
|---|---|---|
| `http-fetch` | `net::fetch_with_policy` | 白名单（`check_url`）→ 每跳都查 → 8 MiB（读取时即截断）→ `min_interval_ms`（start-to-start） |
| `cache-get` | `PluginState::cache_get` | `bypass_cache` 为真时**直接返回 None，不碰存储** |
| `cache-put` | `PluginState::cache_put` | **照常写入**；`null`/`{}`/`[]` → DELETE；`""`/`0`/`false` 真的落库；TTL 由 `cache.max_ttl_secs` 截断 |
| `config-get` | `PluginState::config_get` | `PluginRunner::load` 就把配置过滤成 `config_keys`，越界的键在内存里根本不存在 |
| `log` | `PluginState::log` | 映射到 `tracing`，单条截断 2000 字符 |
| `now-unix` | `PluginState::now_unix` | 注入的 `Clock`（测试用假时钟） |
| `search` / `detail` / `resolve` / `episodes` / `extras` | `PluginRunner` 的同名方法 | 并发信号量 → `spawn_blocking` → 每调用一个 `Store` |

## 资源限制

| 限制 | 默认 | 来源 | 实现 |
|---|---|---|---|
| 线性内存 | 64 MiB | 02-architecture.md §7 | `StoreLimits::memory_size` |
| 单次调用时长 | 30 s | 同上 | `set_fuel`（兜底）+ `set_epoch_deadline`（真正的墙钟） |
| 每插件并发 | 4 | 同上 | `tokio::sync::Semaphore` |
| 响应体 | 8 MiB | 同上 | `Transport::send(request, max_bytes)`，读取时即检查 |
| 重定向跳数 | 5 | 本卡 | `net.max_redirects` |

`fuel` 只是兜底：epoch 每 50 ms 走一格，`call_timeout_ms` 换算成格数。`fuel` 的
系数按实测校准成 2×10⁸/ms，保证异常长的循环也是**先被 wall clock 打断**——否则
30 秒预算会悄悄变成几十毫秒。

每次调用都新建 `Store`，所以上面每一条都是"按调用"生效：四个并发调用不会共享
64 MiB，一次 trap 也不会污染下一次调用。`Engine` 和 `Component` 只在进程启动时
构造一次，所以每次调用只付实例化的代价。

## 为什么调用路径是同步的

WIT 的导出是同步函数（`search: func(...)`，没有 `async`），Wasmtime 因此需要同步
`Store`，而同步 `Store` 里的 host import 不能 `await`。于是：

- 30 秒墙钟用 Wasmtime 的 **epoch** 机制，而不是 `tokio::time::timeout`；
- HTTP 用 `reqwest` 的 blocking client；
- 调用整体丢到 `spawn_blocking`，不阻塞运行时，并发信号量仍在异步侧。

两条限制都是硬的：死循环在下一次循环回边被 epoch 打断，超 64 MiB 的分配直接 trap。

## 与 C7 的衔接（`mt-net` / `mt-proc`）

06 红线 5 要求出网走 `mt-net`。E6 落地时 `crates/mt-net` 仍是 C7 的占位 crate
（`CRATE_IS_PLACEHOLDER`），所以这里直接用了 `reqwest`，但**把网络收在一个 trait 后面**：

```rust
pub trait Transport {
    fn send(&self, request: &HttpRequest, max_bytes: u64) -> Result<HttpResponse, String>;
}
```

白名单、逐跳重定向、响应上限、请求间隔这些**策略**都在本 crate 里，测试也是按这些
策略断言的；C7 落地后只需把 `ReqwestTransport` 换成 `mt-net` 的实现，策略与测试
都不用动。这一点写在 `Cargo.toml` 和 `net.rs` 的注释里，不是口头约定。

## 缓存为什么不是 SQLite

02 §5 把插件缓存放在 `data/plugins/cache/<name>.db`。但 06 红线 3 禁止
`services/storaged` / `crates/mt-store` / `services/host` 之外的任何 crate 出现 SQL
或 `rusqlite`（`cargo xtask check-sql` 逐文件扫描），`plugin-runner` 不在白名单里。
所以缓存放在 `CacheStore` trait 后面：出厂实现 `FileCacheStore` 是"一个条目一个
JSON 文件"，同样可以随使随丢；将来由 `mt-store` 提供 SQLite 后端时替换实现即可，
语义层（`runtime.rs` 的 `cache_get`/`cache_put`）不用改。

## 与 C4 的衔接（进程边界）

`src/main.rs` 已经是"一个插件一个进程"，但目前用 **NDJSON over stdin/stdout**
通信。03-contracts.md §3 的 UDS + `X-MT-*` 内部头属于 C4/C5 的传输层；C4 落地后
把 stdio 循环换成 UDS server 即可，`runtime.rs` 一行不用改。

## 测试

```sh
cd rust && cargo test -p plugin-runner
```

集成测试需要 `wasm32-wasip2` target 和已经编译好的示例组件；测试里的
`tests/support/mod.rs` 会自己 `cargo build` 一次。**目标缺失时测试会打印
`SKIP: …` 并跳过**，不会伪装成通过。

| 文件 | 覆盖 |
|---|---|
| `tests/resources.rs` | 内存上限（含页级证据）、epoch 超时、并发上限、trap 后可恢复 |
| `tests/host_capabilities.rs` | 白名单、越界主机的每一跳重定向、响应体上限、缓存 bypass/空值/TTL/过期、`config-get` 范围 |
| `tests/single_flight.rs` | 同插件同键合并、不同插件不合并、bypass 不合并、错误也共享 |
| `tests/rate_limit.rs` | `min_interval_ms` 是 start-to-start，且由宿主执行 |

## 明确不做的事

- **跨源回退链**（`auto`、`bangumi` → `tmdb_*_search`）：属 metadata（B3a）。
- **刮削结果"放行"判定**、`pending_review`、`review_candidates`：属 metadata。
- **剧集写库**：插件只出 `episodes` 数据，写入是 storaged 的命令。
- **插件自己 sleep 做限速**：间隔由宿主的 `NetPolicy` 执行。

所有者车道见 `docs/rust-refactor/07-workstreams.md` 第 1 节；`cargo xtask check-owners`
会检查本 README 仍然存在。
