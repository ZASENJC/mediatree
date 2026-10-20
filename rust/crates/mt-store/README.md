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
