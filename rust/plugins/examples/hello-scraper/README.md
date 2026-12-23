# hello-scraper

`mediatree:scraper@1` 的**参考实现**，由任务卡 **E6** 加入。它不是产品插件，而是
`plugin-runner` 的测试夹具：所有验收用例（资源限制、网络白名单、缓存语义、
`config-get` 范围、single-flight 隔离、请求间隔）都跑在这个**真编译出来的**
Wasm Component 上，而不是 mock。

## 为什么它是独立的 workspace root

`rust/Cargo.toml` 的 `members` 里**没有**它，`Cargo.toml` 自带 `[workspace]`。
这与 `rust/tools/contract-harness` 是同一个形状，理由有三条：

1. 它只能编译到 `wasm32-wasip2`。作为 workspace 成员的话，`cargo build --workspace`
   会试图用 host target 编译它，而 `cdylib` 在 host 上产出的是普通动态库，不是
   component。
2. 它是测试夹具，不是产品 crate，不需要被 `cargo clippy --workspace --all-targets`
   和 `cargo test --workspace` 覆盖。
3. `cargo xtask check-owners` 认这个形状：声明了 `[workspace]` 的目录被记为
   "a separate workspace root, so it is not a member"，只留一条 note，不报 finding。

**这不是被迫的**：把代码全部包在 `#[cfg(target_arch = "wasm32")]` 里也确实能作为
成员通过 clippy（C1 实测）。选择独立 root 是为了上面三条，不是为了绕过检查。

## 构建

```sh
rustup target add wasm32-wasip2
cd rust/plugins/examples/hello-scraper
cargo build --release --target wasm32-wasip2
```

产物：`target/wasm32-wasip2/release/hello_scraper.wasm`（约 100 KB）。

`plugin.json` 是它的清单：白名单 `127.0.0.1:8080` / `api.example.test`、可读配置键
`hello.api_key`、缓存上限 3600 秒、内存 64 MiB、单次调用 30 秒、并发 4。

## 场景开关（通过 `search` 的 query 选择）

WIT 契约是冻结的（`rust/plugins/wit/` 属契约负责人），所以测试钩子不能加参数，
只能编码进 query。每个场景都写在 `src/lib.rs` 的模块文档里：

| query | 行为 | 覆盖的验收项 |
|---|---|---|
| 任意普通字符串 | 返回 `limit` 个候选 | 基本调用路径 |
| `err:not-found` / `err:rate-limited` / `err:unauthorized` / `err:invalid` / `err:<msg>` | 对应的 `scrape-error` 变体 | 错误映射 |
| `http:<url>` | 发起一次 `http-fetch`，把结果编码进错误消息 | 网络白名单 / 重定向 / 响应体上限 |
| `wait:<ms>:<url>` | 同上，但请求的 `timeout-ms` 是 `<ms>`；`http:` 填 0，即用户设置的时限 | 请求时限 |
| `io:<key>` | `cache-get` → `cache-put` → `cache-get`，附带 `config-get` | 缓存命中/未命中 / bypass |
| `get:<key>` | 只 `cache-get` | 过期判定 |
| `put:<key>=<value>` | 只 `cache-put` | 空结果 DELETE / `""` `0` `false` 落库 |
| `ttl:<key>=<n>` | 带显式 TTL 的 `cache-put` | TTL 截断 |
| `cfg:<key>` | 只 `config-get` | `config_keys` 范围 |
| `hog` / `hog:<MiB>` | 一直分配到 host 拒绝为止，报告分配了多少字节 | 内存上限 |
| `hog-hard` | 一次要 512 MiB 并写满，不处理分配失败，实例随之中止 | 内存上限（插件异常退出） |
| `mem` | 同 `hog`，另外报告线性内存页数 | 内存上限（页级证据） |
| `spin` | 死循环 | fuel / epoch 超时 |
| `slow` / `slow:<ms>[:<tag>]` | busy-wait 指定毫秒 | 并发上限 |
| `id:<tag>` | 返回带调用计数器的候选 | single-flight |

`detail("missing")` 返回 `None`；`episodes("empty", …)` 返回空数组。

## 为什么用 busy-wait 而不是 `thread::sleep`

宿主构造 WASI 上下文时用了 `allow_blocking_current_thread(false)`：插件里的阻塞
sleep 会**立即返回**而不是真的挂起线程。这是设计意图——E6 的规则是"插件不得自己
sleep，请求间隔由宿主执行"（B5 Q1），同时保证 epoch 截止时间对插件始终生效（一个
卡在宿主调用里的线程无法被 epoch tick 中断）。

## 相关文档

- WIT 契约：`rust/plugins/wit/mediatree-scraper.wit`
- 宿主实现：`rust/services/plugin-runner/`
- 规格：`docs/rust-refactor/03-contracts.md` §8、`specs/tmdb.md`（B4）、
  `specs/bangumi-javdb.md`（B5）
