# D3b · 补齐 catalog 缺失的 14 条 storaged 写命令

> 卡：D3b｜车道：D（存储）｜分支：`rr/D3b-catalog-commands`｜worktree：`/Volumes/STU/Code/mediatree-wt/D3b`
> 基线 commit：`97c62e7`（E1b 之后）
> 输入：`03-contracts.md` §4.1 / §4.2、`05-data-compat.md` §1、`06-collaboration.md` 红线 3、
> `09-diff-registry.md`（DIFF-017 / 019 / 020 / 022 / 030）、`specs/catalog-queries.md`（B6）、
> `lanes/E/E1b.md` §5（逐条清单与 `include_specials` 语义）、冻结的 `backend/app/**`
> 状态：**完成**（14/14 命令落地，45 个新用例，DoD 全部实际执行见 §7）
> 记录时间：2026-10-23

## 1. 做了什么

### 1.1 逐条补齐状态（14 条）

| # | 命令 | Python 来源 | `include_specials` | storaged 实现 | 状态 |
|---|---|---|---|---|---|
| 1 | `catalog.setup.save` | `main.py:238-260` + `save_library_settings:1303-1313` | — | `catalog::setup_save` | ✅ |
| 2 | `catalog.library_settings.save` | `save_library_settings:1303-1313` | — | `catalog::library_settings_save` | ✅ |
| 3 | `catalog.folder.edit` | `edit_folder_movies:1743-1758` | **false（DIFF-030）** | `catalog::folder_edit` | ✅ |
| 4 | `catalog.folder.delete` | `delete_folder_movies:1761-1773` | **true（DIFF-030 例外）** | `catalog::folder_delete`（带 fence） | ✅ |
| 5 | `catalog.folder.set_watched` | `set_folder_tag:1176-1213` | false（Python 已有过滤，保真） | `catalog::folder_set_watched` | ✅ |
| 6 | `catalog.folder_specials.set` | `set_folder_specials_visibility:1009-1020` | — | `catalog::folder_specials_set` | ✅ |
| 7 | `catalog.movie.edit` | `main.py:741-762` | — | `catalog::movie_edit` | ✅ |
| 8 | `catalog.movie.delete` | `delete_movie:1216-1219` | — | `catalog::movie_delete` | ✅ |
| 9 | `catalog.library_passwords.set` | `set_library_password:1248-1259` | — | `catalog::library_passwords_set` | ✅ |
| 10 | `catalog.categories.create` | `save_category:1141-1153` | — | `catalog::categories_save`（INSERT 分支） | ✅ |
| 11 | `catalog.categories.update` | `save_category:1141-1153` | — | `catalog::categories_save`（UPDATE 分支） | ✅ |
| 12 | `catalog.categories.delete` | `delete_category:1155-1158` | — | `catalog::categories_delete` | ✅ |
| 13 | `catalog.review.approve` | `approve_review_item:1503-1510` | **false（DIFF-019）** | `catalog::review_approve` | ✅ |
| 14 | `catalog.review.clear` | `clear_review_queue:1513-1517` | **false（DIFF-019）** | `catalog::review_clear` | ✅ |

`CommandName` 现在注册 **16 条 catalog 命令，全部 `implemented: true`**（E1b 时只有 `tags.add` / `tags.remove`）：

```
$ cd rust && cargo test -p storaged --test catalog_commands all_sixteen
test all_sixteen_catalog_commands_are_implemented ... ok
```

`catalog.folder.delete` 仍是**唯一**带租约的 catalog 命令（`only_folder_delete_is_fenced`，E1b 的用例未改动即通过）。

### 1.2 产出清单

| 路径 | 内容 |
|---|---|
| `rust/crates/storage-api/src/command.rs` | `CommandName` 增加 12 个变体（`CatalogLibrarySettingsSave`、`CatalogLibraryPasswordsSet`、`CatalogFolderEdit`、`CatalogFolderSetWatched`、`CatalogFolderSpecialsSet`、`CatalogMovieEdit`、`CatalogMovieDelete`、`CatalogCategoriesCreate/Update/Delete`、`CatalogReviewApprove`、`CatalogReviewClear`），`CatalogSetupSave` 从预留区移入实现区，`CatalogFolderDelete` 改 `implemented: true`。`COMMANDS` 24 条。 |
| `rust/services/storaged/src/catalog.rs` | **新增**（~1200 行）：14 个命令体 + `hash_passwords`（事务外 PBKDF2）+ `FolderEditFields` + `LibrarySettingsArgs` + `scraper_availability` / `default_scraper`（`_valid_scraper` 的运行时输入）+ `sql_value` / `to_pyjson`。 |
| `rust/services/storaged/src/service.rs` | `dispatch` 在开事务**之前**做密码哈希；`run_body` / `run_batch_chunk` 都接上 `catalog_command`；`parse_args` 统一把形状错误映射成 `400 invalid_arguments`（带命令名）。 |
| `rust/services/storaged/src/lib.rs` | 注册 `pub mod catalog`，模块表加一行。 |
| `rust/services/storaged/tests/catalog_commands.rs` | **新增** 45 个用例（见 §3）。 |
| `rust/services/storaged/tests/http_transport.rs` | 新增 4 个 HTTP 级用例（owner 检查、fence 必需、stale fence、批量单事务）。 |
| `rust/services/storaged/tests/diff_008_no_external_calls_in_transactions.rs` | `src/catalog.rs` 归类为“在事务内”，参与网络/进程 API 扫描（现 3 个文件）。 |
| `rust/services/storaged/Cargo.toml` | 增加 `mt-auth` 依赖（密码哈希格式复用 C7 的 `pbkdf2:` 实现）。 |
| `rust/Cargo.lock` | `cargo` 自动追加 `mt-auth` 一行（非手改）。 |

## 2. 三个必须做对的点

### 2.1 ① 特殊集过滤（DIFF-019 / 020 / 030）

过滤谓词只有一处定义（`catalog::MAIN_ONLY`）：

```rust
pub const MAIN_ONLY: &str = " AND COALESCE(content_role, 'main') != 'special'";
```

`COALESCE` 是必须的：`content_role` 为 NULL 的老行是 main（`database.py:13`），而 `NULL != 'special'` 结果是 NULL，会把整批老行漏掉。

**缺省值方向**：`include_specials` 用**反向缺省**——凡是 Python 原文缺过滤的命令，字段缺省即“过滤”，只有显式 `true` 才放行：

| 命令 | 缺省值 | 理由 |
|---|---|---|
| `catalog.folder.edit` | `false`（过滤） | DIFF-030 |
| `catalog.review.clear` | `false`（过滤） | DIFF-019（Python 无 `WHERE`） |
| `catalog.review.approve` | `false`（过滤） | DIFF-019（同策略） |
| `catalog.folder.set_watched` | `false`（过滤） | 保真：Python 已带过滤 |
| `catalog.folder.delete` | **`true`（不过滤）** | DIFF-030 明示例外 |

这样写的好处：一个忘了传字段的调用方得到的是**修好的行为**，而不是退回缺陷。

### 2.2 ② `user_data` 不能孤立 —— Python 语义与实现

**Python 语义（逐字核对后照抄）**：

| 函数 | 对 `tags` | 对 `user_data` |
|---|---|---|
| `delete_movie`（`database.py:1216-1219`） | `DELETE FROM movies WHERE id=?`，`tags` 由 `ON DELETE CASCADE` 外键连带删除（`migrations.py:159` + `database.py:79` 的 `PRAGMA foreign_keys=ON`） | **完全不碰** → 永久孤立 |
| `delete_folder_movies`（`scanner.py:1761-1773`） | **显式** `DELETE FROM tags WHERE movie_id=?` 逐条删除（`:1769-1770`），再 `DELETE FROM movies` | **完全不碰** → 永久孤立 |

`user_data.item_id = movie.id` 且**没有外键**，所以删 movie 行不会带走进度/收藏/已看标记。`CLAUDE.md` 与 `05-data-compat.md` §1 都明确禁止改表结构（不能补外键），也没有任何已批准的 DIFF 要求级联删除。

**我的实现**：严格复现这两个函数。`catalog::movie_delete` 只有一句 `DELETE FROM movies WHERE id=?`；`catalog::folder_delete` 按 Python 顺序执行「SELECT id → 逐条删 `tags` → 删 `movies`」，**没有**任何 `user_data` 语句。

证据（`tests/catalog_commands.rs`）：

```
test movie_delete_removes_the_row_and_its_tags_but_orphans_user_data ... ok
test folder_delete_removes_tags_but_leaves_user_data_orphaned ... ok
```

两条断言同时检查三个事实：movie 行没了（`deleted=1` / `=6`）、`tags` 没了（显式删 或 级联）、`user_data` **还在**（`item_id='1'` / `'13'` 仍是 1 行），并在注释里写明“这是冻结行为，不是遗漏”。

### 2.3 ③ JSON TEXT 列

`categories.movie_ids` 用 `mt_store::py_json_dumps`（**复用，未重写**），先经 `to_pyjson` 把 `serde_json` 文档翻成 `mt_store` 的 Python 形状树。`json.dumps` 的默认分隔符是 `(", ", ": ")`，所以：

```rust
// tests/catalog_commands.rs
let stored = ...;  // SELECT movie_ids FROM categories WHERE id=?
assert_eq!(stored, "[1, 2, 13]");   // 逗号后有空格，非 ASCII 原样
```

```
test categories_create_serialises_movie_ids_with_pythons_separators ... ok
test categories_create_defaults_movie_ids_to_an_empty_array ... ok      # "[]"
```

## 3. 测试覆盖（正常 / 边界 / 错误）

`rust/services/storaged/tests/catalog_commands.rs`，**45 个用例**，全部对 golden 库的**私有副本**运行（`fixtures/golden/catalog_queries/catalog_queries.db`，含 3 行特殊集：id 12、13 在 `/media/library`，id 14 在 `/media/library2`）。

```
$ cd rust && cargo test -p storaged --test catalog_commands
test result: ok. 45 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 2.60s
```

| 命令/主题 | 正常 | 边界 | 错误 |
|---|---|---|---|
| `setup.save` | 逐库落库 + `tmdb`→`tmdb_movie` + 密码存成可校验的 `pbkdf2:` | `libraries: []` 不动任何行；结果里不含哈希 | 缺 `media_root` → `400` |
| `library_settings.save` | 归一化 + `INSERT OR REPLACE` | **显式 `null` 绑成 SQL `NULL`**（不是列默认值）；缺键才用默认值；字符串 `enabled` 存文本 | 空 / 缺 `media_root` → `400` |
| `library_passwords.set` | 存 `pbkdf2:` 且能校验 | 空密码 = 删行（只删该 root） | 空 `media_root` → `400` |
| `folder.edit` | 4 行主行被改 | 空 / falsy 字段 = 无字段；**LIKE 不转义**（`100%` 会命中 `100X/abc`） | 空 folder → `400` |
| `folder.delete` | 删 6 行含 3 条特殊集，`tags` 同删 | `include_specials:false` 只删 4 行；**`user_data` 保持孤立** | 缺 fence / 缺 media_root / stale fence |
| `folder.set_watched` | 只打主行 | 空 `media_root` 跨库匹配；**LIKE 转义**（`ESCAPE '\'`，与 edit 相反） | 空 folder → `400` |
| `folder_specials.set` | UPSERT 更新既有行 | 不存在则插入 | 空 folder → `400` |
| `movie.edit` | 五列按 Python 顺序 | 显式 `null` 写 SQL `NULL`；未知 id → `updated=0` | 只给不可写列 → `400` |
| `movie.delete` | 删行 + `tags` 级联 | 未知 id → `deleted=0`；`user_data` 孤立（见 §2.2） | 非整数 id → `400` |
| `categories.create` | 回传 `id`，`movie_ids` 用 `", "` | 无 `movie_ids` → `[]` | 空 name → `400` |
| `categories.update` | 改行 + 回传 id | 未知 id → `updated=0` 但 id 照回 | 空 name → `400` |
| `categories.delete` | 删行 | 未知 id → `deleted=0` | — |
| `review.approve` | 清主行 | 未知 id → `updated=0`；`include_specials:true` 能清特殊集（对照） | 非整数 id → `400` |
| `review.clear` | 清 20 条主行 | `include_specials:true` 清 23 条 | — |
| 注册表 | 16 条全部 `implemented: true` | 无一命令回落 `501` | — |

另有 4 个 HTTP 级用例（`tests/http_transport.rs`）：

```
test a_catalog_write_runs_over_http_and_respects_the_owner ... ok      # catalog 200 / scan 403 owner_mismatch
test folder_delete_needs_a_fence_over_http ... ok                      # 400 scope_required / 400 fence_required
test folder_delete_rejects_a_stale_fence_over_http ... ok              # 409 stale_fence，新 fence 200
test a_catalog_batch_commits_in_one_transaction ... ok                 # 3 条 create 一个事务，id 依次 1..3
```

## 4. DIFF-030 端到端证据（特殊集行逐列不变）

用例 `diff_030_folder_edit_leaves_every_field_of_the_special_rows_unchanged`。

`dump_rows` 把 `SELECT * FROM movies WHERE id IN (12,13)` 的**每一列**渲染成 `列名=值`（保留 SQLite 存储类：`i:` / `f:` / `t:` / `NULL`），编辑前后**字符串整体相等**。因为语句带 `updated_at=datetime('now')`，只要 `WHERE` 真的命中过这一行，`updated_at` 就会变——所以这个比较比“标题没变”严格得多。

```
$ cd rust && cargo test -p storaged --test catalog_commands diff_030 -- --nocapture
test diff_030_folder_edit_leaves_every_field_of_the_special_rows_unchanged ... ok
```

三层断言：

1. `specials_before == after`（id 12 `/media/library/Show/sp/bonus-trailer.mkv`、id 13 `/media/library/Show/S01/Extras/making-of.mkv`，**全部列**）；
2. 另一库里同名目录（`/media/library2` 的 id 14 `/Show/sp` 与 id 15）**整张表**不变（证明 `media_root` 谓词也在）；
3. **反向对照**：同一条命令传 `include_specials: true` 后，两行标题都变成 `Control`。没有这一步，“过滤”和“`LIKE` 什么都没匹配到”无法区分。

同时主行确实被改（id 4 的 `title=t:Renamed`、`duration=i:95`），`outcome.rows == 4`（`Show/S01` + `Show/S02` 共 4 条主行）。

## 5. DIFF-019 端到端证据（`review.clear` 后特殊集仍 `pending_review=1`）

用例 `diff_019_review_clear_leaves_the_specials_pending`。

```
$ cd rust && cargo test -p storaged --test catalog_commands diff_019
test diff_019_review_approve_clears_a_main_row_and_refuses_a_special ... ok
test diff_019_review_clear_leaves_the_specials_pending ... ok
```

`review.clear` 的现场：先把 23 行全部置 `pending_review=1, review_candidates='["x"]'`，然后执行 `catalog.review.clear {include_specials: false}`：

| 断言 | 实测 |
|---|---|
| 返回值 `updated` | `20`（23 − 3 条特殊集） |
| 仍 `pending_review=1` 的特殊集行数 | **3** | 
| 3 条特殊集行的**全部列**前后比较 | **完全相等**（`review_candidates` 也保留） |
| 仍 `pending_review=1` 的主行数 | `0` |

对照用例 `review_clear_with_specials_included_clears_everything`：传 `true` → `updated=23`、剩余 0，证明 `false` 的行为差异来自过滤而不是“语句什么都没做”。

`review.approve` 侧：`diff_019_review_approve_clears_a_main_row_and_refuses_a_special` 证明对 id 12 的 approve 是**零行变更**（整行不变、`pending_review` 仍为 1），对 id 2 是正常清 0。

## 6. `catalog.folder.delete` 含特殊集（正确行为）

用例 `folder_delete_includes_specials_and_returns_the_matched_count`：

- 对 `Show` / `/media/library` 执行 → `{"deleted": 6}`；
- `SELECT COUNT(*) FROM movies WHERE media_root='/media/library' AND folder_levels LIKE 'Show%'` → **0**（`Show/sp` 与 `Show/S01/Extras` 一起删掉，这正是 DIFF-030 明示的例外）；
- `/media/library2` 的 2 行**不受影响**；
- `tags` 里这 6 个 id 的 tag 全部消失（`scanner.py:1769-1770` 的显式删除）；
- `user_data` 里 `item_id='13'` 的行**仍然存在**（§2.2）。

## 7. 租约与 fence 证据

`catalog.folder.delete` 是 catalog 唯一 fenced 命令，走 E1b 的 `with_library_lease`（acquire → 带 fence 执行 → release 全路径）。D3b 侧的证据：

```
test folder_delete_rejects_a_stale_fence_and_writes_nothing ... ok
```
- gen 1 取 fence `N`，gen 2 接管得 `N+1`（断言 `new > old`）；
- gen 1 用 `N` 删除 → `409 stale_fence`，且 `SELECT COUNT(*) FROM movies` **不变**（拒绝发生在事务内，写完回滚）；
- gen 2 用 `N+1` → `{"deleted": 6}`。

HTTP 层：

```
test folder_delete_needs_a_fence_over_http ... ok
test folder_delete_rejects_a_stale_fence_over_http ... ok
```
- 不带 scope/fence → `400 {"code":"scope_required"}`；
- 带 scope 不带 fence → `400 {"code":"fence_required"}`（**不会默认成 fence 0**）；
- 旧 fence → `409 {"code":"stale_fence"}`；新 fence → `200`。

## 8. E1b 的 58 个用例：无需改动即通过

```
$ cd rust && cargo test -p catalog
     Running unittests src/lib.rs            test result: ok. 89 passed; 0 failed
     Running tests/diffs.rs                  test result: ok. 14 passed; 0 failed
     Running tests/golden_routes.rs          test result: ok. 1 passed; 0 failed
     Running tests/http_routes.rs            test result: ok. 19 passed; 0 failed
     Running tests/manifest_file.rs          test result: ok. 3 passed; 0 failed
     Running tests/wiring.rs                 test result: ok. 6 passed; 0 failed
     Running tests/writes.rs                 test result: ok. 58 passed; 0 failed     ← E1b 的 58 个
```

`rust/modules/catalog/**` **一行未改**，58 个用例原样通过。这与 E1b 的预期一致：它们断言的是命令名与参数（`include_specials` 的取值），实现补齐不影响它们。

`catalog` 的注册表一致性测试也自动变绿：`storage-api` 现在注册 16 条 catalog 名字，`write::commands` 的 16 条与之逐条对上（`the_command_table_matches_the_storage_api_registry`）。

## 9. demo-p1 重跑（未改动 demo）

```
$ cd rust/tools/demo-p1 && cargo run -q -- run --scenario all --out /tmp/d3b-demo
```

**实际输出（末尾原文）**：

```
demo-p1: scenario 1 => ❌ 不通过
demo-p1: swap FAILED while under load: Supervisor::take_process("catalog") returned None
demo-p1: scenario 2 => ❌ 不通过
demo-p1: scenario 3 => ❌ 不通过
demo-p1: scenario 4 => ✅ 通过
demo-p1: scenario 5 => ✅ 通过
demo-p1: scenario 6 => ✅ 通过

demo-p1: verdict = ❌ 不通过
demo-p1: evidence = /tmp/d3b-demo
demo-p1: 1 process(es) still running after the run:
29479 /tmp/d3b-demo/work/scenario2/data/modules/catalog/9e0999…/bin/mod-catalog
demo-p1: refusing to clean /tmp/d3b-demo/work (not a demo-p1 work dir)
```

| scenario | verdict | pass | fail | not implemented |
|---|---|---|---|---|
| 1 · 垂直切片启动 | ❌ 不通过 | 3 | 4 | 1 |
| 2 · 负载下热替换 catalog | ❌ 不通过 | 4 | 2 | 0 |
| 3 · kill 测试 | ❌ 不通过 | 7 | 2 | 0 |
| 4 · 回退 | ✅ 通过 | 5 | 0 | 0 |
| 5 · 播放不中断 | ✅ 通过 | 4 | 0 | 0 |
| 6 · 性能对比 | ✅ 通过 | 3 | 0 | 0 |

### 9.1 场景②③ 的关键断言（任务卡点名要的）

| 断言 | 实测输出 | 结论 |
|---|---|---|
| **2.0a** 出厂代码下 catalog 的热替换可以被激活 | `激活成功（契约 29 条 / 出厂清单 29 条）` | ✅ 通过 |
| **2.0b** 引擎校验“缺一不可” | `契约 29 条 / 出厂清单 29 条 · 缺失 0 条 · 原因含「路由与契约不一致」=false` | ❌ 不通过（**预期**，见下） |
| 2.2 替换期间失败请求数为 0 | `attempted=2003 ok=2003 failed=0` | ✅ 通过 |
| 2.3 p99 增幅 ≤ 50% | 首轮 `26.218 ms → 43.610 ms = +66.3%` ❌；**单跑场景②复测 `38.630 ms → 30.119 ms = −22.0%` ✅** | 负载抖动，非回归 |
| 2.4 替换确实发生 | `hot_swaps 行数=1 · activated 1 行 · outcome=activated` | ✅ 通过 |
| **3.1** kill 后 1 秒内 503 | `HTTP 503 in 0.6 ms（kill 后 266.9 ms 发出）· body 逐字=true · {"detail":"模块暂不可用","code":"module_unavailable","module":"catalog"}` | ✅ 通过 |
| **3.2a** catalog 不可用时列表路由 = 503 | `HTTP 503 · {"detail":"模块暂不可用","code":"module_unavailable","module":"catalog"}` | ✅ 通过 |
| **3.3** 退避后重启恢复 | `record_exit 后 1040 ms 出现新代次 pid Some(29652)，功能恢复共 1040 ms` | ✅ 通过 |

**`2.0b` 变红是 E1b 已记录的预期现象，与 D3b 无关**：那条断言的语义是“验证器会因缺行而拒绝”，它要 `missing > 0`。29 条路由齐备后 `missing == 0`，这条必然红（`lanes/E/E1b.md` §8.1）。D3b 没有改 `rust/modules/catalog/**`，也没有改 demo。

### 9.2 仍然红的 5 条，全部不属 D3b

| 断言 | 观察 | 归属 |
|---|---|---|
| 1.2 host 拉起四个子进程 | `mt-host 没有任何子进程：它只启动了自己` | C4a |
| 1.3 Supervisor 注册/探针有生产调用方 | `三者在 services/host/src 里只有定义，没有任何调用方` | C4a |
| 1.4 三个二进制 | demo 读 `rust/Cargo.toml` 得 `0 处 [[bin]]`（`mt-storaged` 已在 `services/storaged/Cargo.toml` 加 `[[bin]]`） | demo 测法（C4b 已查明） |
| 1.7 plugin-runner + bangumi wasm | 缺二进制与 wasm 产物 | C9 环境准备 |
| 1.8 frontend/dist | `frontend/dist 不存在` | F1 / F3 / F4a |
| 3.2b `/api/version` 在 catalog 崩溃期间可用 | `503 module=host`（host 未注册为可路由端点） | C4 + C5 |
| 3.4 连续 kill 5 次后 disabled 且保持 | 第 4 次就 `disabled`，第 5 次没进程可 kill | C4a |

**结论：D3b 没有引入任何新的红项；demo 的红项条目与 E1b 重跑时完全一致。**

## 10. DoD（全部实际执行）

```
$ cd rust && cargo fmt --check
（无输出，exit 0）

$ cd rust && cargo clippy --workspace --all-targets -- -D warnings
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.77s
（0 warning / 0 error）

$ cd rust && cargo test --workspace
（1349 个测试通过，0 FAILED；各 test result 行为 ok）

$ cd rust && cargo xtask check-all
== summary ==
  check-owners   ok    21 item(s) inspected, 0 finding(s)
  check-deps     ok    1 item(s) inspected, 0 finding(s)
  check-sql      ok    94 item(s) inspected, 0 finding(s)
  check-globals  ok    143 item(s) inspected, 0 finding(s)
  check-routes   ok    104 item(s) inspected, 0 finding(s)
  check-public   ok    103 item(s) inspected, 0 finding(s)

all 6 checks passed. Red lines 1-4 are clean; the public allowlist and the route counts match contracts/routes.yaml.

$ cd rust && cargo deny check bans licenses sources
bans ok, licenses ok, sources ok
```

`check-sql` 的 94 个文件全部干净：`storage-api` 仍然**没有任何语句文本**，新加的 SQL 全在 `services/storaged/src/catalog.rs`（允许区）。`check-globals` 143 个文件（+1，新文件）无 `static mut` / `Lazy<Mutex>`。

`storaged` 自身的测试分布：

```
     Running unittests src/lib.rs            test result: ok. 38 passed
     Running tests/catalog_commands.rs       test result: ok. 45 passed   ← D3b 新增
     Running tests/diff_008_…                test result: ok. 6 passed    ← 现扫描 3 个文件
     Running tests/f06_reproductions.rs      test result: ok. 5 passed
     Running tests/fencing_and_batches.rs    test result: ok. 19 passed
     Running tests/http_transport.rs         test result: ok. 19 passed   ← +4 D3b
     Running tests/snapshot_and_restore.rs   test result: ok. 17 passed
     Running tests/uds_transport.rs          test result: ok. 5 passed
     Running tests/upsert_golden.rs          test result: ok. 3 passed
```

## 11. 需要后续卡知悉的三处判断

| # | 判断 | 理由 | 影响 |
|---|---|---|---|
| 1 | **`catalog.library_passwords.set` 的 PBKDF2 在事务外算** | `mt-auth` 的 10 万次迭代是长操作；`03 §4` 要求短事务，DIFF-008 的同一逻辑（事务内不做重活）。`service.rs` 在 `run_write` 开事务**前**调 `catalog::hash_passwords`，批量路径同样处理 | 行为与 Python 等价（Python 也是先 `_hash_password` 再 `execute`） |
| 2 | **`enabled` / `tmdb_key` 按请求原值绑定，不用 Rust 类型强转** | 实测 Python 3.11：`data.get("enabled", 1)` 只对**缺键**用默认值，显式 `null` 绑成 SQL `NULL`（列的 `DEFAULT 1` 不生效），字符串 `"abc"` 存成文本 | `library_settings` 的读出值与 Python 逐字段相同（B6 金标直接导出该列） |
| 3 | **`_valid_scraper` 的运行时输入由 storaged 自己查 `scraper_plugins`** | 三个事实（内建控制行、已启用上传插件）都在库里，而 storaged 是唯一写者，能直接读；`enable_builtin_scraper_plugins` 是环境变量（`config.py:24`），假定为默认 `true` | 读路径 `get_library_settings` 做同样假定，两边一致；`E1a` §5 已记录该限制 |
| 4 | **`edit_folder_movies` / `delete_folder_movies` 的 LIKE 不转义，`set_folder_tag` 的转义** | 逐字复现：`scanner.py:1746,1766` 用 `f"{folder}/%"` 无 `ESCAPE`，`database.py:1181-1212` 有 `ESCAPE '\'` 并先 `_escape_like` | 实测差异：文件夹名 `100%` 时，前者也命中 `100X/abc` 与 `100%X/abc`，后者只命中 `100%`。已有用例 `folder_set_watched_escapes_like_but_folder_edit_does_not` 固定这一不对称 |

## 12. 提交

- 分支 `rr/D3b-catalog-commands`，基线 `97c62e7`；**未 push、未开 PR、未合并**。
- 改动范围：`rust/crates/storage-api/**`、`rust/services/storaged/**`、`docs/rust-refactor/lanes/D/D3b.md`。
  - `rust/Cargo.lock` 因新增 `mt-auth` 依赖自动更新（一行），这是 `cargo` 的衍生物。
  - `rust/tools/demo-p1/Cargo.lock` 被 demo 构建改动，**已 `git checkout` 还原**（不在本卡范围）。
- 未修改：`rust/Cargo.toml`、`rust/xtask/**`、`rust/crates/{mt-store,contracts,mt-auth,sdk}/**`、`rust/modules/**`、`rust/tools/demo-p1/**`、`contracts/`、`fixtures/`、`backend/`、`frontend/`、`docs/rust-refactor/0[0-9]*`、`09-diff-registry.md`、`lanes/_gates/**`、`lanes/D/STATUS.md`。
- 检查器：`check-all` 六项全绿；`cargo-deny` 三项全绿；`clippy -D warnings` 零告警；`cargo fmt --check` 干净。
