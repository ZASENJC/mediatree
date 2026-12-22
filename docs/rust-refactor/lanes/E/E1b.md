# E1b · `catalog` 写路径（16 条写路由，29 条全齐）

> 卡：E1b（E1 的中段）｜车道：E（业务模块）｜分支：`rr/E1b-catalog-write`｜worktree：`/Volumes/STU/Code/mediatree-wt/E1b`
> 基线 commit：`f7ca6d0ff2939f7cb68718422435f2e7be824e43`（C4b 之后）
> 输入：`03-contracts.md` §4.1 / §4.2、`02-architecture.md` §2.2 / §3.2 / §4、`05-data-compat.md` §1、
> `06-collaboration.md` 红线 2–6、`09-diff-registry.md`（DIFF-019 / 030 / 051 / 062）、
> `specs/catalog-queries.md`（B6）§2.9–2.13 / §4.2 / §6.5、`rust/modules/catalog/`（E1a）、
> `rust/services/storaged/`（D3）、`rust/crates/storage-api/`（D3）、`fixtures/http-corpus/`（A6）
> 状态：**路由与 `module.json` 完成；14/16 条写命令 storaged 未实现 → 见 §5 阻塞**
> 记录时间：2026-10-23

## 1. 做了什么

### 1.1 差集核对（以 `contracts/routes.yaml` 为准）

从 `contracts/routes.yaml` 筛 `owner: catalog` 得 **29 条**，与 E1a 的 13 条读路由做差集，缺 **16 条**，与任务卡给的清单**逐条一致**（无差异）：

| # | 路由 | 方法 | 命令（03 §4.2） |
|---|---|---|---|
| 1 | `/api/setup/save` | POST | `catalog.setup.save` |
| 2 | `/api/library-settings` | POST | `catalog.library_settings.save` |
| 3 | `/api/folder/edit` | PUT | `catalog.folder.edit` |
| 4 | `/api/folder/delete` | POST | `catalog.folder.delete`（**带租约**） |
| 5 | `/api/folder/watched` | POST | `catalog.folder.set_watched` |
| 6 | `/api/folder/specials` | POST | `catalog.folder_specials.set` |
| 7 | `/api/movies/{movie_id}` | PUT | `catalog.movie.edit` |
| 8 | `/api/movies/{movie_id}` | DELETE | `catalog.movie.delete` |
| 9 | `/api/library-passwords` | POST | `catalog.library_passwords.set` |
| 10 | `/api/categories` | POST | `catalog.categories.create` |
| 11 | `/api/categories/{cat_id}` | PUT | `catalog.categories.update` |
| 12 | `/api/categories/{cat_id}` | DELETE | `catalog.categories.delete` |
| 13 | `/api/movies/{movie_id}/tags` | POST | `catalog.tags.add` |
| 14 | `/api/movies/{movie_id}/tags/{tag}` | DELETE | `catalog.tags.remove` |
| 15 | `/api/review-queue/{movie_id}/approve` | POST | `catalog.review.approve` |
| 16 | `/api/review-queue/clear` | POST | `catalog.review.clear` |

### 1.2 产出清单

| 路径 | 内容 |
|---|---|
| `src/routes.rs` | **重写**：`Route {id, method, path}` + 29 个常量 + `READ_ROUTES[13]` + `WRITE_ROUTES[16]` + `ROUTES[29]` + `CONTRACT_ROUTE_COUNT = 29`；`is_write()` 按表成员判定而不是按方法（`library_verify` 是 POST 但不是写） |
| `src/write.rs` | **新增**：storaged 写路径。`Command`（名字/列组/fenced）+ `commands`（§4.2 的 16 个名字）+ `leases`、`WriteTransport` 试（`UdsTransport` 生产实现 / `UnconfiguredTransport` / `RecordingTransport`）、`EventPublisher` 试（`HostPublisher` / `NullPublisher`）、`ulid_now` / `iso8601_now` / `civil_from_days`、`write_failure`（503 vs 500 的映射） |
| `src/writes.rs` | **新增**：16 个 handler + `with_library_lease`（acquire → fenced 命令 → release，全路径释放） |
| `src/state.rs` | **重写**：`Catalog` 增加 `writer: Arc<dyn WriteTransport>`、`events: Arc<dyn EventPublisher>`、`identity: String` |
| `src/module.rs` | **重写**：29 条 `handler_for` 分派 + `with_events` 构造 + `request_state` 带 writer/events/identity |
| `src/manifest.rs` | **重写**：从 `ROUTES` 生成 29 行 manifest + `catalog_manifest_json()`（`module.json` 的唯一来源） |
| `module.json` | **新增**：29 行，`check-routes` 双向通过 |
| `src/failure.rs` | `Failure::Unavailable`（503 `storage_unavailable`，`02 §4`） |
| `src/http.rs` | `compact_error` 的 503 信封拼接修正（`detail` 在前、`code` 在后） |
| `src/body.rs` | `Body::pairs()`（保序，`save_category` 的 echo 需要） |
| `src/handlers.rs` | `require_enabled_media_root` 设为 `pub`（写侧 5 条复用） |
| `tests/writes.rs` | **新增** 58 个用例：16 条路由各 正常/边界/错误 + DIFF-030 / DIFF-019 / 租约 / 事件 |
| `tests/manifest_file.rs` | **新增** 3 个用例：`module.json` 与生成函数**逐字节**相等 |
| `tests/http_routes.rs`、`tests/wiring.rs` | 适配到 29 条（读语料继续只覆盖读的 13 条） |

## 2. `module.json` 与 `check-routes`

命令：

```
$ cd rust && PATH="$HOME/.cargo/bin:$PATH" cargo xtask check-routes
== check-routes [ok] ==
  . contract: contracts/routes.yaml  schema: Some(1)  contract_version: Some("1.0.0")  baseline: Some("7975fff6be395f3505728a189ac67b1c86ff1b74")
  . artwork: 9 rows / 9 handler functions
  . backup: 3 rows / 3 handler functions
  . catalog: 29 rows / 29 handler functions
  . gateway: 6 rows / 6 handler functions
  . host: 3 rows / 3 handler functions
  . media-probe: 1 rows / 1 handler functions
  . metadata: 27 rows / 27 handler functions
  . playback: 3 rows / 3 handler functions
  . scan: 3 rows / 3 handler functions
  . subtitles: 11 rows / 9 handler functions
  . updater: 5 rows / 5 handler functions
  . user-state: 3 rows / 3 handler functions
  . totals: 103 rows, 101 handler functions, 11 public rows
  104 item(s) inspected, no findings
```

E1a 那行 `no module.json manifests yet` 的 note 已经消失 —— 现在 `check-routes` 真的在读 `rust/modules/catalog/module.json` 并与契约**双向**比对（缺行 / 多行都是 finding）。

`module.json` 的生成方式（它由代码生成，不手写）：

```
$ cd rust && cargo run -q -p catalog --example dump_manifest > modules/catalog/module.json
$ cat rust/modules/catalog/module.json    # 67 行，29 条 routes，storage.commands = ["catalog.*", "lease.*"]
```

`tests/manifest_file.rs::the_shipped_manifest_is_the_generated_document` 断言磁盘文件与 `manifest::catalog_manifest_json()` **逐字节**相等，所以 `module.json` 不能与代码漂移。C8 的 `staging::check_routes` 要求 `auth` / `timeout_ms` / `stream` 也一致，这三项同样是生成值（`app` / `120000` / `false`），`every_route_requires_app_auth` 逐个断言。

## 3. DIFF-030 / DIFF-019 写侧

### 3.1 事实先摆清楚

这两条 DIFF 的修复位置是 **`services/storaged` 里的 SQL**（`COALESCE(content_role,'main') != 'special'`）。本卡的范围**禁止**改 `rust/services/**` 与 `rust/crates/**`，而红线 3 禁止模块写 SQL、只读连接还带 `query_only=1`。因此模块侧能做且只能做的是**把过滤意图作为命令参数发出**，测试断言的是"模块确实这么发"。

**我不会把参数断言说成"DIFF-030 已生效"。** 真正的生效证据（特殊集行字段不变）需要 D3 补命令，见 §5。

### 3.2 模块侧的证据（测试原文）

`tests/writes.rs`：

```
$ cd rust && cargo test -p catalog --test writes diff_
test diff_019_review_queue_clear_skips_specials ... ok
test diff_051_categories_update_without_a_name_is_a_400 ... ok
test diff_051_categories_create_without_a_name_is_a_400 ... ok
test diff_030_folder_edit_asks_storaged_to_skip_specials ... ok
test result: ok. 4 passed; 0 failed; 0 ignored; 0 measured; 54 filtered out; finished in 0.00s
```

四条与特殊集策略相关的断言：

| 用例 | 命令 | 断言 |
|---|---|---|
| `diff_030_folder_edit_asks_storaged_to_skip_specials` | `catalog.folder.edit` | `args.include_specials == false` |
| `every_folder_scoped_command_states_its_specials_policy` | `folder.edit` / `folder.set_watched` / `review.clear` / `folder.delete` | 前三条 `false`，`folder.delete` 是 `true` |
| `diff_019_review_queue_clear_skips_specials` | `catalog.review.clear` | `args.include_specials == false` |
| `folder_delete_is_the_one_command_that_includes_specials` | `catalog.folder.delete` | `args.include_specials == true`（DIFF-030 明示的例外：显式删目录时特殊集一起删） |

`include_specials` 的完整传递表（写进 §5 给 D3）：

| 命令 | `include_specials` | 依据 |
|---|---|---|
| `catalog.folder.edit` | `false` | **DIFF-030**（`scanner.py:1751` 缺过滤） |
| `catalog.review.clear` | `false` | **DIFF-019**（`database.py:1513` 无 WHERE） |
| `catalog.review.approve` | `false` | DIFF-019（approve 按 id，过滤无实际影响，但策略一致） |
| `catalog.folder.set_watched` | `false` | Python 已带过滤（`database.py:1185`），保真 |
| `catalog.folder.delete` | `true` | DIFF-030 的**例外**：用户显式删整个目录 |

## 4. `folder.delete` 的租约证据

`03 §4.2` 只给 catalog 标了一个"需要租约"的命令：`catalog.folder.delete`。实现是 `writes::with_library_lease`：`lease.acquire` → 带 fence 的删除 → `lease.release`，释放走**全路径**（成功、失败、无 fence 三种都有测试）。

```
$ cd rust && cargo test -p catalog --test writes folder_delete
test folder_delete_requires_a_folder ... ok
test folder_delete_refuses_a_grant_without_a_fence ... ok
test folder_delete_releases_the_lease_when_the_delete_fails ... ok
test folder_delete_without_storaged_is_a_503_and_touches_nothing ... ok
test folder_delete_takes_and_releases_a_lease ... ok
test folder_delete_is_the_one_command_that_includes_specials ... ok
test result: ok. 6 passed; 0 failed; 0 ignored; 0 measured; 52 filtered out; finished in 0.01s
```

`folder_delete_takes_and_releases_a_lease` 断言的是**线上顺序与 fence 值**：

```rust
assert_eq!(
    calls.iter().map(|call| call.name.as_str()).collect::<Vec<_>>(),
    ["lease.acquire", "catalog.folder.delete", "lease.release"],
);
assert_eq!(args(&calls[0])["scope"], "library:/media/library");
assert_eq!(args(&calls[0])["holder"], "catalog@7");
assert!((1_000..=600_000).contains(&ttl));                     // storaged 的 TTL 边界
assert_eq!(calls[1].fence.map(|f| f.value()), Some(11));        // 删除在授予的 fence 下
assert_eq!(args(&calls[2])["fence"], 11);                       // 释放同一个 fence
```

三条负面证据：

| 用例 | 场景 | 断言 |
|---|---|---|
| `folder_delete_releases_the_lease_when_the_delete_fails` | 删除返回 `501`（D3 的预留名） | 仍然发出 `lease.release`，fence 一致 |
| `folder_delete_refuses_a_grant_without_a_fence` | `lease.acquire` 答 `{"scope":...}` 无 `fence` | 只发了 acquire，**不发** delete、**不发** release（不伪造 fence、不释放没拿到的租约）|
| `folder_delete_without_storaged_is_a_503_and_touches_nothing` | 无 writer | 503 `storage_unavailable`，第一条命令就是 acquire 并失败 |

## 5. **阻塞：storaged 只有 4/16 条 catalog 写命令**

> **已解除**：D3b（`e23f84b`）补齐了其余 14 条写命令。下文是当时的记录。

这是本卡最重要的发现，也是任务卡的前提与实际不符之处。

### 5.1 逐条状态（以 `rust/crates/storage-api/src/command.rs` 为唯一权威）

| 命令 | `storage-api` 注册表 | 实现 | 路由今天会得到 |
|---|---|---|---|
| `catalog.tags.add` | ✅ | ✅ | **真正落库** |
| `catalog.tags.remove` | ✅ | ✅ | **真正落库** |
| `catalog.folder.delete` | ✅（`CatalogFolderDelete`） | ❌ `implemented: false` | `501 not_implemented` |
| `catalog.setup.save` | ✅（`CatalogSetupSave`） | ❌ `implemented: false` | `501 not_implemented` |
| `catalog.library_settings.save` | ❌ 不在枚举里 | — | `400 unknown_command` |
| `catalog.library_passwords.set` | ❌ | — | `400 unknown_command` |
| `catalog.folder.edit` | ❌ | — | `400 unknown_command` |
| `catalog.folder.set_watched` | ❌ | — | `400 unknown_command` |
| `catalog.folder_specials.set` | ❌ | — | `400 unknown_command` |
| `catalog.movie.edit` | ❌ | — | `400 unknown_command` |
| `catalog.movie.delete` | ❌ | — | `400 unknown_command` |
| `catalog.categories.create` | ❌ | — | `400 unknown_command` |
| `catalog.categories.update` | ❌ | — | `400 unknown_command` |
| `catalog.categories.delete` | ❌ | — | `400 unknown_command` |
| `catalog.review.approve` | ❌ | — | `400 unknown_command` |
| `catalog.review.clear` | ❌ | — | `400 unknown_command` |

`docs/rust-refactor/lanes/D/D3.md:37,41` 的记录与此一致：D3 只把 `catalog.tags.*` 标了 ✅，其余全标「⏳ 预留」。任务卡里"storaged 已实现 `catalog.*` 命令"这一前提不成立。

### 5.2 为什么不自己写

任务卡明确写着"若 storaged 缺你需要的命令，**报告而不是自己写 SQL**"；红线 3 也把 SQL 限制在 `services/storaged` / `crates/mt-store` / `services/host`，这三个都在本卡的禁改范围内。

### 5.3 因此，验收 4 / 5 的"端到端"部分未达成

| 验收项 | 状态 |
|---|---|
| 1 · 29 条路由全部注册、`check-routes` 通过 | ✅ 达成（§2） |
| 2 · `module.json` 存在且被接受 | ✅ 达成（§2） |
| 3 · 写路由各自有正常/边界/错误测试 | ✅ 达成（58 个用例） |
| 4 · DIFF-030：对 `Show` 改封面后 `Show/sp` 字段不变 | ⚠️ **未端到端达成**：本卡范围内无法触发该 SQL（§3.1 / §5.1）。模块侧参数已就位并有断言 |
| 5 · DIFF-019 写侧：`pending_review` 不打特殊集 | ⚠️ 同上；且 `pending_review` 的**打标**由 `metadata.mark_pending_review`（E10）拥有，本卡只拥有 approve/clear |
| 6 · `folder.delete` 使用租约 | ✅ 达成（§4） |

### 5.4 给 D3 的最小补齐清单

14 条命令体 + 每条的 `COALESCE(content_role,'main') != 'special'` 过滤（依 `include_specials` 取值），逐条对应：

1. `catalog.library_settings.save` — `save_library_settings`（`database.py:1303`）
2. `catalog.library_passwords.set` — `set_library_password`（`:1248`）
3. `catalog.folder.edit` — `edit_folder_movies`（`scanner.py:1751`）**+ DIFF-030 过滤**
4. `catalog.folder.set_watched` — `set_folder_tag`（`:1176`，已有过滤）
5. `catalog.folder_specials.set` — `set_folder_specials_visibility`（`:1009`）
6. `catalog.movie.edit` — `main.py:741` 的五列 UPDATE
7. `catalog.movie.delete` — `delete_movie`（`:1216`）
8. `catalog.categories.create` — `save_category`（`:1141`）→ 必须回传 `id`
9. `catalog.categories.update` — 同上
10. `catalog.categories.delete` — `delete_category`（`:1155`）
11. `catalog.review.approve` — `approve_review_item`（`:1503`）
12. `catalog.review.clear` — `clear_review_queue`（`:1513`）**+ DIFF-019 过滤**
13. `catalog.folder.delete` — `delete_folder_movies`（`:1766`，**不过滤**）→ 支持 fence
14. `catalog.setup.save` — 逐库 `save_library_settings`

补完之后本卡的 58 个用例**无需改动**即可验证命令名与参数；只需新增"特殊集行确实未变"的端到端用例。

## 6. 其余实现判断（供评审）

### 6.1 为什么 `write.rs` 自己写信封，而不是用 `mt_ipc::InternalClient`

两个缺口，都在本卡不能改的文件里：

1. `mt_ipc::InternalClient` 只发 `X-MT-Internal-Token` 与 `X-MT-Request-Id`，**没有** per-call header 参数；而 storaged 的 owner 校验（`services/storaged/src/http.rs:318` `authorize_owner`）读的是 **`X-MT-Module`**。缺这个头，所有写都是 `403 owner_mismatch`。
2. `sdk::ModuleContext`（C3）读了 `03 §3.1` 的十一个变量，但**没有** `MT_STORAGED_SOCKET` 字段，所以模块得自己解析。

`UdsTransport::frame` 因此复刻了 `mt-ipc` 的 header 集合再加 `X-MT-Module`，并有测试断言这三个头都在。上面任一缺口补上后，删 `frame` 一处即可，调用方只看 `WriteTransport`。

### 6.2 为什么命令名是本卡的常量，不是 `CommandName`

`storage_api::CommandName` 是 D3 拥有的**封闭枚举**，今天只注册了 16 条里的 4 条。`write::commands` 因此用**契约 §4.2 的名字**做常量，另有：
* `Command::registered()` 转调 `CommandName::parse`（唯一真相仍在 D3）；
* `the_command_table_matches_the_storage_api_registry` 断言两者一致：注册表知道的 catalog 名字必须都在本表，本表能解析的名字 owner / lease 必须与注册表相同。

这样改名会挂测试，而不是在生产里变成 400。

### 6.3 事件：`setup.completed` / `library.settings_changed` 真的发了

`07-workstreams.md` row E1 的验收包含"`setup/save` 发布 `setup.completed`"，`02 §3.2` 把它列为 `api_setup_save` 里 `create_task` 的替代。实现：

* `write::EventPublisher` 试（`HostPublisher` 走 `POST /internal/events/publish`，`NullPublisher` 用于进程内挂载）；
* `setup_save` 发 `setup.completed`（key `library:<media_root>`），`library_settings_save` 发 `library.settings_changed`（key `library:<media_root>`，data 带**原始**的 `scraper`，DIFF-062 的取消动作由消费方做）；
* 发布失败**不让写失败**：写已经提交，回 503 会诱导客户端重试一次已完成的设置变更；`a_publish_failure_does_not_fail_the_write` 断言这一条。

`ulid_now` / `iso8601_now` 在模块里复刻（`contracts` 无 `rand`，`services/host` 不可依赖），`a_generated_id_is_a_valid_ulid` 用 `contracts::events::is_ulid` 判定，`civil_dates_match_the_epoch` 覆盖闰日与负天数。

### 6.4 `Failure::Unavailable` 为什么必要

`03 §1.1` 的 503 行是 Python 从未产生的唯一形态（分进程架构新增）。写路由在 storaged 不可达时必须回 `503 storage_unavailable` 而不是 500：前端对 503 重试、对 500 认为是请求错误。

顺带修了 `http::compact_error` 的一个真实缺陷：它用 `insert_str(1, …)` 拼接 `code`，会把 `{"detail":...}` 变成 `{,"code":...detail...}`。原来是死代码（读路由不产生 503），E1b 第一次让它跑到就炸了 —— 现在改成"去掉尾部 `}` → 追加 `,"code":...` → 补 `}`"，并有 503 的逐字节断言。

## 7. 验收证据

### 7.1 DoD（全部实际执行）

```
$ cd rust && cargo fmt --check
（无输出，exit 0）

$ cd rust && cargo clippy --workspace --all-targets -- -D warnings
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 31.78s
（0 warning / 0 error）

$ cd rust && cargo test --workspace
（1295 个测试通过，0 FAILED；各 test result 行为 ok）

$ cd rust && cargo xtask check-all
== summary ==
  check-owners   ok    21 item(s) inspected, 0 finding(s)
  check-deps     ok    1 item(s) inspected, 0 finding(s)
  check-sql      ok    94 item(s) inspected, 0 finding(s)
  check-globals  ok    142 item(s) inspected, 0 finding(s)
  check-routes   ok    104 item(s) inspected, 0 finding(s)
  check-public   ok    103 item(s) inspected, 0 finding(s)
all 6 checks passed. Red lines 1-4 are clean; the public allowlist and the route counts match contracts/routes.yaml.

$ cd rust && cargo deny check bans licenses sources
bans ok, licenses ok, sources ok
```

`check-sql` 的 94 个文件里包含新增的 `write.rs` / `writes.rs` / `tests/writes.rs`：模块侧没有任何语句文本，写全部走 `POST /cmd/<name>`。

### 7.2 catalog 自身的测试

```
$ cd rust && cargo test -p catalog
     Running unittests src/lib.rs
test result: ok. 89 passed; 0 failed; 0 ignored
     Running tests/diffs.rs
test result: ok. 14 passed; 0 failed          ← E1a 的 DIFF-019/021/061 读侧，未回退
     Running tests/golden_routes.rs
test result: ok. 1 passed; 0 failed           ← B6 金标 64 数据集
     Running tests/http_routes.rs
test result: ok. 19 passed; 0 failed          ← A6 读语料 25 例
     Running tests/manifest_file.rs
test result: ok. 3 passed; 0 failed           ← module.json 逐字节
     Running tests/wiring.rs
test result: ok. 6 passed; 0 failed           ← SDK 挂载 / 401 / X-MT-Auth
     Running tests/writes.rs
test result: ok. 58 passed; 0 failed          ← E1b 新增
```

`tests/writes.rs` 的覆盖方式（`every_write_route_has_a_case_here` / `corpus_write_cases_cover_the_same_routes` 两个用例守着）：

| 路由 | 正常 | 边界 | 错误 |
|---|---|---|---|
| `setup_save` | 转发 token + 库列表，发 `setup.completed` | 无 token → 空串；legacy `tmdb_token` | body 非对象 → 422 |
| `library_settings_save` | 五列上送，`scraper` 不预归一 | 保留 `password_hash` | 缺 `media_root` → 400 |
| `folder_edit` | 只发白名单三列 | 空串/0 视为"无字段" | `folder required` / `No fields to update` / `media_root disabled` |
| `folder_delete` | 租约三段 + `deleted` | 未知目录仍 200 | 缺 `folder`；无 fence 拒绝；无 storaged → 503 |
| `folder_watched` | 默认 `watched=true` | 空 `media_root` 跳过校验 | 缺 `folder` → 400 |
| `folder_specials.save` | 回 GET body（含库内 `special_count`） | `bool()` 的五种真值形态 | 缺 `folder` → 400 |
| `movie_edit` | 只发五列（`path`/`id` 拒绝） | `null` 也算字段；未知 id 仍 200 | `No fields to update` |
| `movie_delete` | 发 id | 未知 id 仍 200 | 非整数 id → 422 |
| `library_passwords.save` | 明文密码上送（存储侧哈希） | 空密码=删行 | 缺 root → 裸 400 |
| `categories.create` | echo 顺序 `name, movie_ids, id` | 无 `movie_ids` → `[]` | **DIFF-051** 缺 name → 400 |
| `categories.update` | 路径 id 覆盖 body id | 未知 id 仍 echo | DIFF-051 → 400 |
| `categories.delete` | 发 id | 未知 id 仍 200 | 非整数 → 422 |
| `movie_tags.add` | 发 tag | — | 空 tag → 裸 400 |
| `movie_tags.remove` | 解码后的 tag | — | 非整数 movie_id → 422 |
| `review_queue.approve` | 发 id + `include_specials:false` | 未知 id 仍 200 | 非整数 → 422 |
| `review_queue.clear` | **DIFF-019** `include_specials:false` | — | — |

另有两条端到端分派测试（`the_write_routes_are_wired_to_their_handlers`、`the_leased_route_answers_through_the_router`）：经 `business_router` 真发请求，断言"每条 URL 落到正确的命令"——一个 `PUT /api/folder/edit` 派发到 `folder_delete` 的 bug 会在这里挂，而不是在生产里删库。

## 8. demo-p1 重跑（C9 的，**未改动**）

命令（`demo-p1` 不是 `rust/` 工作区成员，需从自身目录构建；`--out` 在 /tmp 下，不污染仓库）：

```
$ cd rust/tools/demo-p1 && PATH="$HOME/.cargo/bin:$PATH" cargo run -q -- run --scenario all --out /tmp/e1b-demo
```

**实际输出**（末尾原文）：

```
demo-p1: scenario 1 => ❌ 不通过
demo-p1: swap FAILED while under load: Supervisor::take_process("catalog") returned None
demo-p1: scenario 2 => ❌ 不通过
demo-p1: scenario 3 => ❌ 不通过
demo-p1: scenario 4 => ✅ 通过
demo-p1: scenario 5 => ✅ 通过
demo-p1: scenario 6 => ✅ 通过

demo-p1: verdict = ❌ 不通过
demo-p1: evidence = /tmp/e1b-demo
demo-p1: 1 process(es) still running after the run:
27761 /tmp/e1b-demo/work/scenario2/data/modules/catalog/…/bin/mod-catalog
demo-p1: refusing to clean /tmp/e1b-demo/work (not a demo-p1 work dir)
```

汇总表（`/tmp/e1b-demo/summary.md`）：

| scenario | verdict | pass | fail | not implemented |
|---|---|---|---|---|
| 1 · 垂直切片启动 | ❌ 不通过 | 3 | 4 | 1 |
| 2 · 负载下热替换 catalog | ❌ 不通过 | 5 | 1 | 0 |
| 3 · kill 测试 | ❌ 不通过 | 7 | 2 | 0 |
| 4 · 回退 | ✅ 通过 | 5 | 0 | 0 |
| 5 · 播放不中断 | ✅ 通过 | 4 | 0 | 0 |
| 6 · 性能对比 | ✅ 通过 | 3 | 0 | 0 |

### 8.1 与 E1b 直接相关的两条断言（**本卡造成的转绿**）

| 断言 | P1 报告（C9） | 本次重跑 |
|---|---|---|
| **2.0a** 出厂代码下 catalog 的热替换可以被激活 | ❌ 被拒绝（13/29） | ✅ **通过**：`激活成功（契约 29 条 / 出厂清单 29 条）` |
| 2.0b 引擎校验缺一不可（这是 2.0a 的**原因**，不是缺陷） | ✅ | ❌ **变为不通过**：`缺失 0 条 · 原因含「路由与契约不一致」=false` |

**2.0b 的变化是预期的、正确的**：那条断言的语义是"验证器会因缺行而拒绝"，它要的是 `missing > 0`。E1b 补齐 29 条后 `missing == 0`，所以它必然会红 —— 这是 C4b 已查明的 demo 测法问题（断言把"缺陷存在"写成了通过条件）。我按任务卡要求**只报告 demo 的实际输出，不改 demo**。

### 8.2 与 E1b 无关、仍红的四条（归属其他卡，C4b 已查明其测法问题）

| 断言 | 观察 | 归属 |
|---|---|---|
| 1.2 host 拉起四个子进程 | `mt-host 没有任何子进程：它只启动了自己` | C4b（host 发现模块）/ G2 |
| 1.3 Supervisor 注册与探针有生产调用方 | `三者在 services/host/src 里只有定义，没有任何调用方` | C4b |
| 1.4 gateway/storaged/catalog 是可执行二进制 | demo 报 `只有 0 处 [[bin]]` | demo 读的是 `rust/Cargo.toml`，而 C4b 已在各 crate 加 `[[bin]]`；属 demo 测法问题 |
| 1.7 plugin-runner + bangumi wasm | 缺 `plugin-runner` 二进制与 `plugin_bangumi.wasm` | C9 环境准备（需 `cargo build --workspace` 与 wasm 构建） |
| 1.8 frontend/dist 存在 | `frontend/dist 不存在` | F1/F3/F4a（需 `npm run build`） |
| 3.2b `/api/version` 在 catalog 崩溃期间可用 | `503 module=host`（host 不是可路由端点） | C4 / C5 |
| 3.4 连续 kill 5 次后 `disabled` 且保持 | 第 4 次就 `disabled`，第 5 次没进程可 kill → "没能连续 kill 5 次" | C4b（熔断语义已修，demo 的循环假设没跟上） |

**结论：E1b 承诺的两条（29 条清单被 C8 接受、2.0a 转绿）已达成；剩余红项没有一条由本卡引入。**

## 9. 未做 / 留给后续卡

| 项 | 原因 | 归属 |
|---|---|---|
| 14 条 storaged 命令体 | 本卡禁改 `services/**`、`crates/**`，且红线 3 禁模块写 SQL；任务卡要求"报告而不是自己写" | **D3（§5.1 有逐条台账）** |
| DIFF-030 / DIFF-019 的端到端生效证据 | 依赖上一条 | D3 之后由 E1b 复验或 E10 覆盖 |
| `library_verify` 的哈希透明升级写回 | 需要 `catalog.library_passwords.upgrade` 一类命令；E1a 已登记为"只报告不落库" | E1c |
| DIFF-064 的 `scraper_fallback_from` | 需要 `library_settings` 的**原始** scraper 值，E1c 的字段设计 | E1c |
| DIFF-062 的"设 `none` 真的取消" | 本卡只发 `library.settings_changed`；取消与清空在 E10 / E5 的消费侧 | E10、E5 |
| `catalog.folder.edit` 的封面/背景变体 | 那两条路由是 `artwork.folder_cover` / `artwork.folder_backdrop`（owner `artwork`），不在 catalog | E11 |

## 10. 提交与检查器状态

* 分支 `rr/E1b-catalog-write`，基线 `f7ca6d0`；**未 push、未开 PR、未合并**。
* 改动范围：仅 `rust/modules/catalog/**` 与 `docs/rust-refactor/lanes/E/E1b.md`。
  * `rust/Cargo.lock` 因新增 `storage-api` 依赖自动更新（一行），这是 `cargo` 的衍生物，无法回避。
  * `rust/tools/demo-p1/Cargo.lock` 曾被 demo 构建改动，**已 `git checkout` 还原**（C9 的文件不在本卡范围）。
* 未修改：`rust/Cargo.toml`、`rust/xtask/**`、`rust/crates/**`、`rust/services/**`、`rust/tools/demo-p1/**`、`contracts/`、`fixtures/`、`backend/`、`frontend/`、`docs/rust-refactor/0[0-9]*`、`09-diff-registry.md`、`lanes/_gates/**`、`lanes/E/STATUS.md`。
* 检查器：`check-all` 六项全绿；`cargo-deny` 三项全绿；`clippy -D warnings` 零告警。
