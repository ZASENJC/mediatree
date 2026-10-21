# `mt-store`（车道 D · 存储）

> 任务卡：D1（迁移移植）｜分支 `rr/D1-migrate`｜基线 commit `7975fff6be395f3505728a189ac67b1c86ff1b74`
> 规格来源：`docs/rust-refactor/05-data-compat.md` §1、`docs/rust-refactor/03-contracts.md` §4（`admin.migrate`）、`docs/rust-refactor/09-diff-registry.md` DIFF-009

## 这个 crate 是什么

`mt-store` 是**唯一允许包含 SQL 的库**（06-collaboration 红线 3）。本卡（D1）交付：

| 文件 | 内容 |
|---|---|
| `src/migrate.rs` | `backend/app/db/migrations.py:init_schema()` 的逐条移植：36 条 `ALTER TABLE movies`、`tags.created_at` 迁移、21 条 `CREATE TABLE/INDEX IF NOT EXISTS`，以及 `_is_expected_migration_error()` 的等价实现 |
| `src/migrate/media_root_cleanup.rs` | DIFF-009：`DELETE FROM movies WHERE media_root = ''` 改为一次性迁移 + `runtime.db` 标记 |
| `src/schema.rs` | schema 导出器（Python / Rust 共用的对比格式） |
| `tools/*.py` | SQL 漂移检查、Python 基线生成、历史版本库生成 |
| `tests/` | 金标对比测试与旧版本库回归测试 |

D2 会在这里加 `open_readonly`、authorizer 和类型化查询函数。

## 快速验证

本 crate 已并入 C1 的 `rust/Cargo.toml` workspace：

```bash
cd rust
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test -p mt-store
```

单独验证本 crate（不碰 C1 的 workspace 根）：

```bash
cd rust/crates/mt-store
cargo test --manifest-path Cargo.toml
```

## Python 对照（需要 `python3.11`）

```bash
# 1) 空库：Python 基线
PYTHONPATH=backend DATA_DIR=/tmp/mt python3.11 rust/crates/mt-store/tools/make_python_baseline.py \
    --db /tmp/mt/py_empty.db
python3.11 rust/crates/mt-store/tools/dump_schema.py /tmp/mt/py_empty.db > /tmp/mt/py.dump

# 2) 空库：Rust
cd rust
cargo run --example dump_schema -- /tmp/mt/rs_empty.db --runs 3 > /tmp/mt/rs.dump

# 3) 逐字节比对（除 `# source:` 这一行外必须完全一致）
cmp /tmp/mt/py.dump /tmp/mt/rs.dump
```

历史版本库：

```bash
python3.11 rust/crates/mt-store/tools/make_legacy_db.py --out-dir /tmp/mt/legacy
# 或直接用测试夹具：rust/crates/mt-store/tests/fixtures/legacy/*.db
```

## SQL 漂移检查

`src/migrate.rs` 里两个 marker 之间是**生成块**，来源是冻结的 Python 源码。改 Python 前先跑：

```bash
python3.11 rust/crates/mt-store/tools/extract_sql_from_python.py --check   # 非 0 = 漂移
python3.11 rust/crates/mt-store/tools/extract_sql_from_python.py --write   # 重新生成
```

脚本只用 `ast` 静态解析，不 import 后端、不执行数据库代码，可用 `python3.11 -I` 运行。

## 有意保留的 Python 行为（不是 bug）

- **`tags.created_at` 的回填会被跳过。** Python 把 `ALTER` 和 `UPDATE … WHERE created_at IS NULL` 放在同一个 `try` 里，`ALTER` 命中 "duplicate column name" 就整块跳出，`UPDATE` 永不执行。因此任何**已有该列**的库，历史 `tags` 行永远保持 NULL。Rust 逐字复现（`TAGS_COLUMNS_MIGRATION` 循环里的 `break`），因为修掉它会与冻结基线产生未登记的差异。
- **`media_root` 为 NULL 的行不会被清理。** SQL 里 `media_root = ''` 不匹配 NULL，Python 也一样。
- **最老的库（缺 `created_at` 且有数据）会让迁移失败。** `ALTER TABLE … ADD COLUMN … DEFAULT (datetime('now'))` 是"非恒定默认值"，SQLite 在有数据的表上直接拒绝；该错误不在 `_is_expected_migration_error` 的四条匹配里，所以 Python 与 Rust 都会中止启动。仓库里没有比 v2.4.0 更早的版本，见 `tests/migrate_golden.rs::pre_2_4_0_database_fails_exactly_like_python`。

---

## D2：只读库、authorizer 与类型化查询

> 任务卡 D2｜规格来源：`docs/rust-refactor/specs/catalog-queries.md`（B6，212 条规则 / 88 个金标）、`docs/rust-refactor/03-contracts.md` §1.2 与 §4.3、`docs/rust-refactor/05-data-compat.md` §1。

### 模块

| 文件 | 内容 |
|---|---|
| `src/readonly.rs` | `open_readonly(path, ReadGrant)`：`SQLITE_OPEN_READ_ONLY` + `busy_timeout=5000` + `query_only=1` + authorizer。`ReadGrant` 是清单 `storage.read` 的模型（表 → 列，`["*"]` = 全列）。被拒绝的读取记录在 `ReadOnlyStore::denials()` 里（`SQLITE_AUTH` 本身不带原因）。 |
| `src/pyjson.rs` | `py_json_dumps` / `py_json_dumps_indent2`：逐字节复现 `json.dumps(..., ensure_ascii=False)`，含 `float.__repr__` 的记数阈值（`1e-4 <= |x| < 1e16` 用定点、否则指数，整数值保留 `.0`）。 |
| `src/pyjson_parse.rs` | 保序 JSON 读取器（不引入 `serde_json`，因为 `rust/Cargo.lock` 归 C 车道）。`1` → int、`1.0` → float，与 `json.loads` 一致；接受 Python 的 `NaN`/`Infinity`/`-Infinity`。 |
| `src/row.rs` | `Row`（有序 `(key, Value)`）与 `Column`/`ColumnType`。分辨率是"SQLite INTEGER → JSON int、REAL → float"，因为金标比较的是类型（`progress_beta` 的 `15.0` vs `progress_alpha` 的 `100`）。 |
| `src/sql.rs` | SQL 文本与纯函数：`MAIN_CONTENT_WHERE`、`MOVIE_RESPONSE_COLUMNS(_M)`、`REVIEW_QUEUE_COLUMNS`、`display_media_count_expr`、`escape_like`、`folder_descendant_like`、`episode_label`、`file_title_from_path`、`decode_json_list`、`python_round`。 |
| `src/rows.rs` | `UserDataRow` / `TagRow` / `FolderSpecialSettingRow` / `CategoryRow` / `LibrarySettingRow` / `MovieRow`（spec §9 的清单）。 |
| `src/queries/` | 类型化查询：`movies`（`get_movies`/`search_movies`/装饰器）、`recent`（`get_recent_watched`）、`tree`（`get_folder_tree_from_db`）、`detail`（`get_movie_detail`/`get_folder_specials`/`get_progress`）、`misc`（分类/库/审核队列）、`backdrops`（`/api/folder-backdrops` 的三段查询，含 DIFF-020）。 |

### 验证

```bash
cd rust
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test -p mt-store            # 92 个测试
cargo xtask check-all
```

测试分四组：

| 测试 | 比对对象 |
|---|---|
| `tests/catalog_golden.rs` | B6 金标 85 个数据集（`tests/fixtures/catalog/`，由 `tools/build_golden_cases.py` 从 `fixtures/golden/catalog_queries/` 生成）。 |
| `tests/pyjson_python_parity.rs` | CPython 实际输出：54 个结构向量 + 426 个浮点 repr（`tests/fixtures/pyjson/`）。 |
| `tests/readonly_authorizer.rs` | 越权读取必须报错（表、列、写、PRAGMA、事务）。 |
| `tests/migrate_golden.rs` | D1 的 schema 金标（未改动）。 |

重新生成夹具：

```bash
python3.11 rust/crates/mt-store/tools/build_golden_cases.py   # 金标 → tests/fixtures/catalog/
python3.11 rust/crates/mt-store/tools/make_pyjson_vectors.py  # CPython 输出 → tests/fixtures/pyjson/
```

### authorizer 的三个要点

1. **拒绝是错误，不是空集。** SQLite 的 authorizer 在 `prepare` 阶段就返回 `SQLITE_AUTHORIZATION_FOR_STATEMENT_DENIED`（"access to movies.title is prohibited"），不存在"降级成没有行"的可能。
2. **授权是列级的。** 清单里 `movies: ["id","code"]` 不会放行 `movies.title`。
3. **顺序不可交换。** `busy_timeout` 与 `query_only` 必须在装 authorizer **之前**设置——装完之后 `PRAGMA …` 本身就是被拒绝的 `Pragma` 动作。`open_readonly` 因此在装之前把两个值读回来并缓存到 `ReadOnlyStore` 上（`busy_timeout_ms()`）。

另外，`SELECT count(*) FROM movies` 在 SQLite 里被报告为"列名为空"的 `Read`，所以"表在授权清单里"即可放行整表读；`SELECT *` 仍然逐列报告，因此只有 `["*"]` 才能读全部列。

### 有意保留的 Python 行为（DIFF）

| 行为 | 处理 | 依据 |
|---|---|---|
| `limit < 0` / `offset < 0` | `get_movies` 交给 SQLite（负数 limit = 不限、负数 offset = 0）；`get_recent_watched` 夹紧到 0 | DIFF-024（待批准）→ 按 Python 原样复现 |
| `round()` | 用 `round_ties_even`（Python 是 half-to-even） | DIFF-023（待批准）→ 这才是等价复现 |
| `category_id` 指向不存在/空分类 | 不加条件，返回全量 | DIFF-025（待批准）→ 复现 |
| `search_movies("")` | 函数层返回全部；路由层的"空 q → 空结果"留给 catalog 模块 | DIFF-026（待批准）→ 复现 |
| `tags` / `library_settings` 读取无 `ORDER BY` | 不排序 | DIFF-029（待批准）→ 复现 |
| `/api/review-queue` 缺特殊集过滤 | **加** `COALESCE(content_role,'main') != 'special'` | DIFF-019（已批准）→ 修 |
| `/api/folder-backdrops` 缺特殊集过滤 | **加**过滤 | DIFF-020（已批准）→ 修 |
| `random_cover` 用 `random.choice` | 默认取第一个候选（`RandomCoverMode::First`），可比种子用 `Seeded` | DIFF-012（已批准）→ 归一化后比较 |
| `get_progress` 早退分支返回 `0` 而非 `0.0` | `ProgressSnapshot::position` 是 `Value`，保留 int/float 区别 | 金标 `progress_special` / `progress_missing` |

### 未覆盖（如实记录）

- **`save_progress`**（`database.py:1316-1371`）是写路径，归 E2 的 `user_state.save_progress`；本卡只实现读侧。它的金标 `save_progress_matrix.json` 会改库，需要可写副本，也不在 D2 范围。
- **`recent_watched_matrix`** 需要往库里插相对时间的行（`datetime('now', '-N days')`），属于"会改库"的矩阵；固定库上的 5 个 `recent_*` 金标已全部覆盖（都是空数组，因为夹具的 `last_played_date` 都在 14 天窗口外——这一点本身也被比对验证了）。
- **`_normalize_special_movie_data`**（`:127-178`）是 `upsert_movie` 的写入前清洗，归 E1b 写路径。
- **`schema`** 数据集由 D1 的 `tests/migrate_golden.rs` 覆盖（schema 导出器）。
