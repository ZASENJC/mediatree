# E1a · `catalog` 读路径（13 条只读路由）

> 卡：E1a（E1 的前半）｜车道：E（业务模块）｜分支：`rr/E1a-catalog-read`｜worktree：`/Volumes/STU/Code/mediatree-wt/E1a`
> 基线 commit：`af8781f5034e04179e28bdca0c9041baf4e86e4a`（D2 的 `get_library_password_hash` 落地后）
> 输入：`03-contracts.md` §1 / §4.3、`02-architecture.md` §2.2、`specs/catalog-queries.md`（B6）、
> `fixtures/golden/catalog_queries/`（88 数据集）、`fixtures/http-corpus/`（A6）、`contracts/routes.yaml`、
> DIFF-019 / 020 / 021 / 030 / 061 / 064、`06-collaboration.md` 红线 2–6
> 状态：**完成**（DoD 全部实际执行；`check-deps` 的 4 条 finding 是检查器自身前缀缺陷，见 §6.2）
> 记录时间：2026-10-22

## 1. 做了什么

### 1.1 产出清单

| 路径 | 内容 |
|---|---|
| `rust/modules/catalog/Cargo.toml` | 依赖 `contracts` / `sdk` / `mt-store` / `mt-auth`（全部 `version = "0.0.0"` + `path`）、`axum`、`serde_json`、`tracing`；dev 依赖 `tokio` / `tower` / `tempfile`；`[lints.rust] unsafe_code = "forbid"` |
| `src/routes.rs` | `ReadRoute { id, method, path }` + 13 个常量 + `READ_ROUTES: [ReadRoute; 13]` + `CONTRACT_ROUTE_COUNT = 29`；模块注释解释**为什么 E1a 不出 `module.json`** |
| `src/params.rs` | pydantic 的 `int` / `bool` 解析：`parse_int`（`Integer::Exact` / `Huge` 饱和）、`parse_bool`、`int_error` / `bool_error`，以及 Python `str.strip()` 的**精确空白集合** |
| `src/query.rs` | `Params` 累加器：按**签名顺序**收集 422、重复参数取最后一个、`path_int` |
| `src/body.rs` | FastAPI 的 `data: dict` 四种结果：`missing` / `dict_type` / `json_invalid` / 对象 |
| `src/http.rs` | `QueryParams`（百分号与 `+` 解码、最后值生效）、`compact_json`、`compact_error`、`failure_response`（`json_invalid` 的 `ctx` 拼接） |
| `src/failure.rs` | `Failure::{Internal, Text, Validation, InvalidJson}`，13 条路由的**全部**状态码词汇 |
| `src/config.rs` | `discover_library_roots`（`settings.get_all_media_roots()`）、`canonical_media_root`（`config.py:124`）、`MediaRootError` |
| `src/db.rs` | `CatalogDb`：`mt_store::open_readonly` + `ReadGrant`（8 张表），`with()` 闭包把 `ReadOnlyStore` 交给查询层 |
| `src/state.rs` | `Catalog`：一次请求看到的配置快照（库根、`media_root`、scraper 可用性、`cwd`）+ 共享只读库 |
| `src/tree.rs` | **DIFF-021** 的实现：按库构树、`TreeShape::{Empty,Flat,Grouped}`、库包装节点 |
| `src/handlers.rs` | 13 个 `fn(&Catalog, ...) -> Result<Value, Failure>` |
| `src/manifest.rs` | 从 `READ_ROUTES` 生成的 `ModuleManifest`（内存版，`sdk::verify_routes` 会真的校验它） |
| `src/module.rs` | `CatalogModule`：`Module` 实现、13 条 axum 路由、`on_config_changed`、`business_router` |
| `tests/golden_routes.rs` | B6 88 数据集在**路由层**回放 |
| `tests/diffs.rs` | DIFF-019 / 021 / 061 的逐条断言 |
| `tests/http_routes.rs` | A6 语料回放 + 校验矩阵（422/400/404/405）+ 状态码逐字节比对 |
| `tests/wiring.rs` | 经 `Sdk::mount` 的挂载、401、`X-MT-Auth`、无库时 500 |
| `tests/fixtures/` | `diff_019.db` / `diff_021.db` + 生成脚本（金标库与 `cases.json` **不在**这里，见下） |
| `tests/common/mod.rs` | 每个测试一份临时库副本，避免在共享 `fixtures/` 里留下 `-shm`/`-wal` |

### 1.2 为什么 E1a 不出 `module.json`（重要）

两个检查器对同一份文件的期望是**互斥**的：

* `cargo xtask check-routes` 拿 `module.json` 的 `routes[]` 与 `contracts/routes.yaml` 里 `owner: catalog` 的**全部 29 行**比对，少一行就是 finding；
* `sdk::verify_routes` 要求**注册到 `ModuleRoutes` 的 id 集合**与 `manifest.routes[]` 完全相等，多一行挂载失败。

E1a 只有 13 行。任何一份 13 行的 `module.json` 都会被前者判为"缺 16 条"，而补上 16 行又会被后者判为"注册了没实现的 handler"。因此本卡：

1. **不写** `module.json`（`check-routes` 在没有 manifest 时记 note 不报 finding，实测 `check-routes ok 103 item(s)`）；
2. `routes::READ_ROUTES` 作为唯一权威路由表，`manifest::catalog_manifest()` 从它生成内存 manifest，`Sdk::new` 依旧执行完整的 §1 校验 —— 也就是说 E1b 只需要把这份文档落盘并补 16 行，不需要重新发现它该写什么；
3. `tests/wiring.rs::module_mounts_against_its_manifest` 断言挂载成功且 `manifest.routes` 与 `READ_ROUTES` 逐项相等。

`check-routes` 的实测输出（§6.3）里有 `no module.json manifests yet` 这行 note，就是这条决策的证据。

### 1.3 13 条路由与 Python 的对应

| 路由 | Python | 参数默认值 | 特殊处理 |
|---|---|---|---|
| `GET /api/setup/status` | `main.py:233` | — | `needs_setup = not has_any_library_setting()`（**取反**） |
| `GET /api/library-settings` | `main.py:263` | — | 顶层**数组**；`scraper` 已归一化 |
| `GET /api/folders` | `main.py:288` | `media_root=""` | **DIFF-021** 分库 |
| `GET /api/search` | `main.py:293` | `q=""`、`limit=100` | 空 `q` 短路（**不走数据库**） |
| `GET /api/movies` | `main.py:300` | `limit=50`、`sort="created_desc"` | DIFF-061：`cast`/`crew` 保持 TEXT |
| `GET /api/favorites` | `main.py:309` | `limit=50` | `tag="favorite"`，无 `folder` 参数 |
| `GET /api/detail/{movie_id}` | `main.py:315` | — | DIFF-061：`cast`/`crew` 解析；404 `Movie not found` |
| `GET /api/folder/specials` | `main.py:615` | `include_movies=False` | 400 `folder required` → `_require_enabled_media_root` |
| `GET /api/media-roots` | `main.py:766` | — | 三源合并；无库时合成 `media` 项 |
| `GET /api/library-passwords` | `main.py:790` | — | 只出 `media_root`，哈希不出库 |
| `POST /api/library-verify` | `main.py:804` | — | 两级查找；都没有哈希 → `true` |
| `GET /api/categories` | `main.py:825` | — | `movie_ids` 已解码 |
| `GET /api/review-queue` | `main.py:872` | `limit=50`、`offset=0` | **DIFF-019** 过滤在 `mt-store` 内 |

`/api/folder-backdrops` 不在本卡（E10 / metadata 拥有该路由，DIFF-020 也归它）。写路由（E1b）与库设置/密码写入（E1c）同样不在本卡。

## 2. 四个坑的处理

### 2.1 坑 ①：DIFF-061 的 `cast`/`crew` 三种形态

同一字段在三个端点上三种类型，**故意不统一**：

| 端点 | `cast` 类型 | 原因 |
|---|---|---|
| `/api/movies`、`/api/favorites`、`/api/search` | TEXT **字符串** `'[{"name": ...}]'` | `get_movies` 的 SELECT 里 `cast` 就是列值，Python 不解码 |
| `/api/detail/{id}` | **数组** | `get_movie_detail` 调用 `_decode_json_list` |
| `/api/folder/specials` | **`[]`** | `_decorate_special_movie_fields` 覆盖成空数组 |

`tests/diffs.rs` 的四个 `diff_061_*` 测试分别钉住这四种观察（列表三个端点的字符串形态、detail 的数组形态、specials 的 `[]`）。DIFF-061 的处置是"SDK 层按端点区分类型"，所以 `mt-store` **不**统一解码 —— 本卡也没有这么做。

### 2.2 坑 ②：DIFF-019 / 020 / 030 的特殊集过滤

| DIFF | 归属 | E1a 的处理 |
|---|---|---|
| DIFF-019 待审队列 | E1（读） | `mt-store::get_review_queue` 已加 `COALESCE(content_role,'main') != 'special'`；E1a 只调用，不重复过滤。`tests/diffs.rs::diff_019_review_queue_skips_specials` 用 `diff_019.db`（三行 `pending_review=1`：id 2 主片 + id 12/14 特殊集）断言 `total=1` 且只剩 id 2 |
| DIFF-020 文件夹背景 | **E10** | 路由本身不属本卡；本卡不实现，也不改 `mt-store` 的 `find_folder_backdrop` |
| DIFF-030 文件夹级更新 | **E1b / E10**（写侧） | 本卡只读，无写路径，故无实现；记录在此以免被误认为遗漏 |

`diff_019.db` 由 `tests/fixtures/build_diff_fixtures.py` 生成（脚本随夹具入库，改了什么可逐行审阅）。

### 2.3 坑 ③：DIFF-021 的树聚合

**根因**：`database.py:783-791` 的 `GROUP BY folder_levels` 只看目录层级，`media_root` 取 `MAX(media_root)`。两个库都有 `Show` 时，它们被合成一个节点，计数是两库之和，子节点还会标上另一库的 `media_root`。金标 `folder_tree_all.json` 忠实记录了这个缺陷：`Show` 报 `movie_count=4, video_count=5, special_count=3`（`/media/library` 单独只有 3/4/2），子节点 `Show/S01.media_root=/media/library2`。

**本卡的实现**（`src/tree.rs`）：

| 情形 | 形态 | 说明 |
|---|---|---|
| 指定 `media_root` | `TreeShape::Flat` | Python 原样，一句不改 —— 这是绝大多数安装的唯一形态 |
| 有内容的库 = 0 | `TreeShape::Empty` | `{"tree": []}` |
| 有内容的库 = 1 | `TreeShape::Flat` | **扁平**，与 Python 逐字节相同 |
| 有内容的库 ≥ 2 | `TreeShape::Grouped` | 每个库一个包装节点，`children` 是该库自己的子树 |

三个设计决定，都写进了 `tree.rs` 的模块注释：

1. **判断依据是"有内容的库"而不是"配置的库"**。一个配置里残留的旧挂载不能让单库用户突然看到嵌套树 —— `diff_021_empty_library_does_not_nest_a_single_library` 钉住这一点。
2. **包装节点的 `path`/`name` 用库目录名，子节点保留不带前缀的 `path`**（`Show` 而不是 `library/Show`），因为 `/api/movies?folder=` 匹配的是 `folder_levels`，加前缀会让每个文件夹链接失效。
3. **`media_root=''` 的遗留行不再成为顶层节点**。金标 `folder_tree_all.json` 里有一个 `Orphan` 节点来自这种行；DIFF-009 会在下次启动扫描时清掉它们，所以它们不属于任何库。

`tests/diffs.rs` 的 `diff_021_*` 五个测试覆盖：同名目录不串味（两库）、三库都分组、显式 `media_root` 不变、空库不改变形态、`TreeShape` 上报正确。

### 2.4 坑 ④：`progress_percent` 是 int，`playback_position` 是 float

`progress_percent` 走 `mt_store::sql::python_round_to_i64`（银行家取整），`playback_position` 保持 `Value::Float`。这两处都在 `mt-store`（D2）里，E1a 只透传；`folder_tree_*` 金标能通过就证明透传没错。

## 3. 13 条路由之外，本卡额外做的判断

### 3.1 `library_verify` 在没有哈希时返回 `true`

家长反馈明确要求：**两级表都没有哈希时必须 `{"ok": true}`**，不能"保守地"返回 `false`。理由（`database.py:1458-1459`）：没有设置密码的库，任何输入都该放行，否则前端会在库首页弹出永远无法通过的密码框。

`tests/http_routes.rs::library_verify_without_any_hash_is_true` 钉住它（`/media/library2` 在夹具里没有哈希 → `{"ok":true}`）。

### 3.2 哈希升级不写回

`_verify_password` 在验证通过一个**遗留 SHA-256** 哈希时会返回新的 PBKDF2 哈希，Python 随后 `UPDATE` 回原表（`database.py:1461-1463`）。写入必须走 storaged（ADR-006 集中写入），对应命令在 E1c。因此本卡：

* 验证结果照常返回；
* `check.upgraded.is_some()` 时打一条 `tracing::info!` 说明"升级哈希待 E1c 的 storaged 命令持久化"；
* **绝不伪造写入**，也不在响应里声称已升级。

### 3.3 `enable_builtin_scraper_plugins=false` 的正确性说明

`_valid_scraper`（`database.py:99-106`）有三个输入：`enable_builtin_scraper_plugins`、`scraper_plugins` 控制行（隐藏/停用）、默认名。本模块的 `storage.read` 授权**不含 `scraper_plugins` 表**，所以：

* `ScraperAvailability::default()`（`builtin_enabled = true`、7 个内置名、默认 `auto`）在**默认配置**下给出的答案与 Python 完全一致；
* 当宿主下发 `enable_builtin_scraper_plugins=false` 时，`on_config_changed` 会把 `builtin_enabled` 置为 `false`，此时内置名不再被认作可用 → 库设置里的内置 scraper 会归一到默认值，与 Python 一致；
* **已知缺口**：被"仅隐藏/停用"的单个内置名（`scraper_plugins` 行）本卡读不到，因此那种情况下 `/api/library-settings` 仍会把该名报为合法。这条缺口是 **E1c** 的范围（需要把 `scraper_plugins` 加进 `storage.read` 授权），已在此记录，不假装已覆盖。

### 3.4 参数校验：与 pydantic 逐字节对齐

用 `python3.11` + `fastapi 0.136.1` + `pydantic 2.13.4` 实测后固化的规则（`src/params.rs` 的 8 个单测 + `tests/http_routes.rs` 的校验矩阵）：

* `int`：先按 Python 的 `str.strip()` 空白集合裁剪（**不含** `\x1c..\x1f`）；可带一个 `+`/`-`；数字之间允许单个 `_`；允许 `.` 后只跟 `0`（`5.0` 合法、`5.5`/`5.10`/`1.`/`5.0e0` 非法）；拒绝所有科学计数法、Unicode 数字；`-0` 归一成 `0`；超出 `i64` 的值饱和（pydantic 接受任意精度，SQLite 取不到那么多行，饱和与"全部返回"等价，已在 `params.rs` 注明）。
* `bool`：大小写不敏感的 `true/t/yes/y/on/1` 与 `false/f/no/n/off/0`。
* **多个非法参数**：一次 422 带**全部**错误，顺序是**函数签名顺序**，不是 URL 里的顺序（`Params` 按调用顺序累加就是这个原因）。
* **重复参数**：取**最后**一个值。
* `?limit` / `?limit=`（空串）→ 422，只有**完全缺失**才用默认值。
* 路径参数 `{movie_id}`：`loc: ["path", "movie_id"]`，`1.5` 拒绝、`1.0` / `+3` 接受。

`json_invalid`（请求体不是 JSON）是唯一**近似**的一条。`fixtures/http-corpus` 里没有这个用例，而逐字节复现 CPython 的解码器消息族需要重新实现 `json.decoder` 的扫描器（它的 `Expecting ',' delimiter` 一族取决于**失败发生在语法的哪一处**，`mt-store` 的 `ParseErrorKind` 不记录这个）。

**已经与 CPython 逐字节一致的 8 种输入**（实测 `python3.11` + `fastapi 0.136.1` + `pydantic 2.13.4`）：

| 请求体 | 结果 |
|---|---|
| 空 / `null` | 422 `missing`，`loc: ["body"]`，`input: null` |
| `[1]` / `"hi"` | 422 `dict_type`，`input` 回显原值 |
| `{`、`{oops` | 422 `json_invalid`，`loc: ["body",1]`，`ctx.error = "Expecting property name enclosed in double quotes"` |
| `  ` | 422 `json_invalid`，`loc: ["body",2]`，`ctx.error = "Expecting value"` |
| `{"a": 1,}` | 422 `json_invalid`，`loc: ["body",8]`，同上 `property name` |
| `{"a": 1} x` | 422 `json_invalid`，`loc: ["body",9]`，`ctx.error = "Extra data"` |

**已知偏差 5 种**（都在 `ctx.error` 文本和/或偏移上，**状态码与成员集合始终一致**）：

| 请求体 | CPython | 本模块 |
|---|---|---|
| `{"a" 1}` | pos 5，`Expecting ':' delimiter` | pos 6，`Expecting property name …` |
| `{"a": 01}` | pos 7，`Expecting ',' delimiter` | pos 8，`Expecting property name …` |
| `[1,2` | pos 4，`Expecting ',' delimiter` | pos 4，`Expecting value` |
| `{"a": "x` | pos 6（引号处），`Unterminated string starting at` | pos 8，同样的文本 |
| `{"a": tru}` | pos 6，`Expecting value` | pos 10，`Expecting value` |

要彻底关闭这 5 条，需要 `mt-store` 的解析器报告**所在的语法槽位** —— 那是 D2 的文件，不在本卡可编辑范围。`src/body.rs` 的模块文档里有一模一样的表格，`body::tests::documented_json_invalid_gaps` 把 4 条（1 条一致 + 3 条偏差）钉成测试，所以改动是**有意的决定**而不是意外漂移。

### 3.5 `media_roots` 的标签用路径字符串，不碰文件系统

`main.py:773` 的 `Path(r).name` 只做字符串解析，不 `stat()`。因此本模块的 `manifest.permissions.fs` 是**空**的：红线上"模块不能随便读文件系统"与"标签要正确"在这里不冲突。

### 3.6 只读库打开失败 → 500，不是 panic

`Readiness::Starting`（**不是** `Degraded`）：`sdk` 的 `/internal/ready` 会把 `Degraded` **提升**成 `Ready`，只有 `Starting` 保持 503，网关才不会把流量路由过来。若请求仍然到达，13 条路由一律返回 `500 {"detail":"Internal Server Error"}`（Python 在库打不开时也是 500），`tests/wiring.rs::a_module_without_a_database_still_serves_500` 钉住它。

## 4. 验收证据

### 4.1 B6 金标：88 数据集，路由层

**夹具策略**：

* 金标库 `fixtures/golden/catalog_queries/catalog_queries.db` 与语料库 `fixtures/db/user-state.db` **不在本 crate 留副本**。每个测试通过 `tests/common/mod.rs` 把需要的库复制进 `tempfile::TempDir` 再打开：既不重复 150 KB 二进制（副本一旦过期，测试会在金标已更新时继续通过），也不在 B 车道的 `fixtures/` 里留下 WAL 的 `-shm`/`-wal` 边车。
* `cases.json` 直接用 D2 的那一份（`rust/crates/mt-store/tests/fixtures/catalog/cases.json`），它是 D2 生成器的产物，复制过来只会让副本落后于新增数据集。
* 两个 DIFF 夹具 `diff_019.db` / `diff_021.db` 入库（评审必须能 diff 它们），由 `tests/fixtures/build_diff_fixtures.py` 从金标库派生，脚本末尾把库切回 rollback-journal 模式，所以它们自身也不产生边车。`tests/diffs.rs::fixtures_are_present` 比对影片行数，确认 delta 仍对应当前金标库。

`tests/golden_routes.rs` 把 `cases.json` 里每个数据集映射成一条**路由请求**（参数 → query string），断言路由器返回的 body 与金标等价（两侧都用 `py_json_dumps` + 键排序规范化，数组顺序保持显著）。

```
$ cd rust && cargo test -p catalog --test golden_routes -- --nocapture
running 1 test
route-layer golden: 64 datasets compared, 21 not served by E1a, 0 failure(s)
not served by E1a: ["folder_tree_all", "progress_alpha", "progress_beta", "progress_special",
"progress_missing", "library_settings_media_root", "library_settings_other",
"library_settings_missing", "library_settings_empty", "has_any_library_setting",
"recent_default", "recent_other_root", "recent_limit_1", "recent_offset_1",
"recent_limit_zero", "expr_display_media_count", "expr_main_content_where", "like_escape",
"file_title_from_path", "episode_label", "decode_json_list"]
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.07s
```

**64 条已比对**，`cases.json` 共 85 条，金标目录共 88 个数据集（差额见下）。未覆盖的 21 条逐条说明，没有一条是"跳过因为不好比"：

| 未覆盖 | 原因 |
|---|---|
| `progress_*`（4）、`recent_*`（5） | E2（user-state）与"最近观看"路由，不在 E1a 的 13 条里 |
| `library_settings_*`（4）、`has_any_library_setting` | 这些金标是**函数层**返回值（`get_library_settings` 返回单行/`None`）；对应路由 `/api/library-settings` 返回的是数组，已由 `library_settings_all` 覆盖。函数层由 D2 覆盖 |
| `expr_*`、`like_escape`、`file_title_from_path`、`episode_label`、`decode_json_list` | SQL 表达式与纯函数，没有对应路由；D2 已覆盖 |
| `folder_tree_all` | **DIFF-021 有意改变它的答案**（合并树 → 分库树），由 `tests/diffs.rs` 的 5 个 `diff_021_*` 逐节点断言；不计入"相同"是诚实的做法，见 §4.2 |

三个数据集的路由层答案是**有意**与金标不同的，已在 `tests/golden_routes.rs` 的 `ROUTE_LEVEL_OVERRIDES` / `ROUTE_BODY_OVERRIDES` 里连同理由逐条登记：

| 数据集 | 金标（函数层） | 路由层（本卡） | 理由 |
|---|---|---|---|
| `search_empty_q` | 18 KB 的全部影片 | `{"movies":[],"total":0}` | 空 `q` 路由短路（DIFF-026，`main.py:295`） |
| `media_roots` | `[{path,label,movie_count}]` | `{"items":[{path,label,movie_count,locked,scraper}]}` | 路由合并三源并加两个派生字段（`main.py:766`） |
| `detail_missing` / `specials_other_root` | `null` / 特殊集数据 | `404 Movie not found` / `400 media_root disabled` | 金标直接调 `database.*`，路由会在之前 `raise` |

### 4.2 A6 语料回放

`tests/http_routes.rs::corpus_read_cases_match_the_recorded_bodies` 把 `fixtures/http-corpus/{normal,boundary,error}.jsonl` 里属于本卡 13 条路由的全部用例逐条重放，比较**状态码 + body 原文**（`volatile` 里登记 `random_cover` 的用例先归一化；`unordered: true` 的 `catalog.movies.sort-random` 按集合比）。

```
$ cd rust && cargo test -p catalog --test http_routes -- --nocapture
corpus replay: 25 catalog read cases compared, 2 state-dependent skipped, 0 failure(s)
state-dependent (recorded after a write this card does not serve):
  ["catalog.library_verify.correct", "catalog.library_verify.wrong"]
```

**2 条跳过的原因**（不是"比不过"）：A6 语料是对同一个可变库跑完整 250 条用例录制的。`catalog.library_passwords.save.normal`（seq 179）写入了密码，随后 `catalog.library_verify.correct`（seq 181）与 `.wrong`（seq 182）才分别得到 `true` / `false`。E1a 只有读路径，**从不写那一行**，所以两条都落进"两级表都没有哈希 → `true`"的分支。这两条读语义由 `library_verify_without_any_hash_is_true` 与 `library_verify_with_a_correct_password_is_ok` 单独覆盖，写入本身属 E1b。

其余 25 条（含 `setup_status.normal`、`folders.normal`、`folders.empty-root`、`movies.normal` / `.category` / `.tag-empty` / `.sort-random`、`favorites.*`、`search.*`、`detail.*`、`categories.list.normal`、`media_roots.normal`、`library_passwords.list.normal`、`library_settings.list.normal`、`review_queue.list.empty`、`folder_specials.get.error` / `.bad-bool`、`library_verify.missing-root`）全部**逐字节相同**。

### 4.3 DoD 五条

```
$ cd rust && cargo fmt --all -- --check
FMT OK

$ cd rust && cargo clippy --workspace --all-targets -- -D warnings
    Checking catalog v0.0.0 (/Volumes/STU/Code/mediatree-wt/E1a/rust/modules/catalog)
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.80s

$ cd rust && cargo test -p catalog
running 64 tests   ... test result: ok. 64 passed; 0 failed
running 14 tests   ... test result: ok. 14 passed   (tests/diffs.rs)
running 1 test     ... test result: ok. 1 passed    (tests/golden_routes.rs)
running 17 tests   ... test result: ok. 17 passed   (tests/http_routes.rs)
running 6 tests    ... test result: ok. 6 passed    (tests/wiring.rs)

$ cd rust && cargo deny check bans licenses sources
bans ok, licenses ok, sources ok
```

`cargo xtask check-all` 的实测输出（6 项里 5 项 ok，`check-deps` 的 4 条 finding 见 §6.2）：

```
== summary ==
  check-owners   ok    20 item(s) inspected, 0 finding(s)
  check-deps     FAIL  1 item(s) inspected, 4 finding(s)
  check-sql      ok    73 item(s) inspected, 0 finding(s)
  check-globals  ok    101 item(s) inspected, 0 finding(s)
  check-routes   ok    103 item(s) inspected, 0 finding(s)
  check-public   ok    103 item(s) inspected, 0 finding(s)

1 check(s) failed: check-deps
```

`check-sql` 扫过本模块的 13 个源文件并报 0 finding：`src/` 里没有 `SELECT `、`rusqlite::`、`Connection::open`、`PRAGMA ` 等任何被禁串（`db.rs` 用闭包把 `ReadOnlyStore` 交给查询层，类型不落地，所以连 `rusqlite` 的名字都不出现）。

### 4.4 DIFF 证据摘录

| 项 | 测试 | 断言 |
|---|---|---|
| DIFF-061 三形态 | `diffs.rs::diff_061_list_endpoints_keep_cast_as_text`、`diff_061_favorites_and_search_keep_cast_as_text`、`diff_061_detail_parses_cast`、`diff_061_specials_force_empty_cast` | 列表三个端点 `cast` 是 `Value::String` 且等于 `"[{\"name\":\"Cast A\",\"role\":\"Lead\"}]"`；detail 是 `Value::Array` 且首项 `name == "Cast A"`；specials 里 id 12（有真实抓取 cast 的特殊集）的 `cast`/`crew` 都是 `[]` |
| DIFF-019 | `diff_019_review_queue_skips_specials` | 三行 `pending_review=1` → `total == 1`、仅 id 2；并反查夹具确实有 20+ 行，证明不是空库假通过 |
| DIFF-021 | `diff_021_same_named_folders_stay_separate`、`diff_021_all_libraries_are_split`、`diff_021_explicit_root_is_unchanged`、`diff_021_empty_library_does_not_nest_a_single_library`、`diff_021_shape_is_reported` | `/media/library/Show` = 3/4/2、`/media/library2/Show` = 1/1/1、聚合时是两个包装节点且各自 `media_root` 正确；三库时 `["library","library2","library3"]`；显式 `media_root` 仍是 Python 扁平树且 `path == "Show"` |

**与家长反馈的两库同名要求对应**：`diff_021_same_named_folders_stay_separate` 就是"两个库共享同名 `Show` 目录"的用例（`/media/library` 与 `/media/library2`），断言两个节点都独立存在、计数不是 4/5/3、`media_root` 不互相污染。

## 5. 未实现 / 待后续（如实登记）

| 项 | 归属 | 说明 |
|---|---|---|
| `scraper_plugins` 控制行（隐藏/停用的单个内置名） | **E1c** | 本模块 `storage.read` 不含该表，`/api/library-settings` 会把"仅隐藏"的内置名仍报为合法。`enable_builtin_scraper_plugins=false` 这条**全局**开关已正确实现（`on_config_changed`） |
| PBKDF2 升级哈希写回 | **E1c** | 需要 storaged 命令（ADR-006）；本卡只记录日志，不伪造写入 |
| DIFF-064 `scraper_fallback_from` | **E1c / E10** | 需要 `mt-store` 暴露**原始** `scraper` 值；`get_all_library_settings` 已在 `mt-store` 内部归一化，本卡无法在不改 `mt-store` 的前提下实现 |
| DIFF-030 写侧过滤 | **E1b / E10** | 只读卡无写路径 |
| DIFF-020 `/api/folder-backdrops` | **E10** | 该路由不归 catalog |
| `json_invalid` 消息逐字节 | 后续卡（若需要） | 见 §3.4，当前保证形状与三个实测偏移 |
| `module.json` | **E1b** | 见 §1.2 |

## 6. 提交与检查器状态

### 6.1 提交

见本卡最后一次 `git commit`（本地提交，未 push / 未合并）。

### 6.2 `check-deps` 的 4 条 finding 是检查器缺陷，不是本卡越线

```
- rust/modules/catalog/Cargo.toml: catalog depends on `contracts` (crates/contracts/). ...
- rust/modules/catalog/Cargo.toml: catalog depends on `mt-auth` (crates/mt-auth/). ...
- rust/modules/catalog/Cargo.toml: catalog depends on `mt-store` (crates/mt-store/). ...
- rust/modules/catalog/Cargo.toml: catalog depends on `sdk` (crates/sdk/). ...
```

这四条**恰好是 06 §3 红线 2 明确允许的四个依赖**。原因在 `rust/xtask/src/checks.rs`：

* `MODULE_DEPENDENCY_ALLOWLIST` 的字符串写成 `"rust/crates/contracts/"` 等（带 `rust/` 前缀）；
* 但判定处 `relative_to_rust(root, &canonical)` 先 `strip_prefix(rust)`，返回的是 `"crates/contracts/"`（**不带** `rust/`）；
* 于是 `relative.starts_with("rust/crates/contracts/")` 永远为假。

E1a 是**第一个**给 `modules/` 下加依赖的卡（此前 `modules/catalog` 只有占位 `lib.rs`、零依赖），所以这个缺陷此前无人触发。验证方式：把白名单 11 条前缀去掉 `rust/` 后 `cargo xtask check-deps` 立刻 `ok`（`15 workspace member(s) inspected`），`cargo test -p xtask` 也从 1 failed 变 27 passed；随后**已把 `checks.rs` 还原**（`git diff --stat rust/xtask/` 为空），原样保留缺陷以便 C 车道统一修。

`rust/xtask/**` 不在本卡可编辑范围（06 §4 的路径所有权），因此没有在本卡里修，也没有为了"让检查器变绿"而删掉这些**必需的**依赖。

### 6.3 `check-routes` 的 note 就是 §1.2 的决策证据

```
== check-routes [ok] ==
  . no module.json manifests yet (C2 defines the schema, E cards fill it in); nothing to cross-check
```

## 7. 与后续卡的衔接

* **E1b**：把 `manifest::catalog_manifest_json()` 落盘成 `module.json` 并补 16 行；`READ_ROUTES` 扩展为 29 行后 `verify_routes` 会自动覆盖新增项。写路由的 `Failure` 词汇（`409`、`422` 的 body 变体）应复用 `src/failure.rs`。
* **E1c**：库设置的写路径 + 密码写回 + `scraper_plugins` 授权 + DIFF-064 的 `scraper_fallback_from`。
* **E2**：`progress_*` / `recent_*` 的 9 条金标数据集在它的范围；`mt-store` 的函数已就绪（D2）。
