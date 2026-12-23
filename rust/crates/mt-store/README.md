# mt-store

`browser.db` 的 schema、迁移和全部只读查询。模块不写 SQL，读走这里，写走 storaged 命令。

| 文件 | 内容 |
|---|---|
| `migrate.rs` | `backend/app/db/migrations.py` 的逐条移植，标记之间的 SQL 由 `tools/extract_sql_from_python.py` 生成 |
| `readonly.rs` | `open_readonly(path, ReadGrant)`：只读连接加列级授权，越权读取在 `prepare` 时报错 |
| `queries/` | 每个使用方一个文件；`QueryError` 是统一的错误 |
| `removed.rs` | 清理掉的影片的存档（DIFF-121）：文件格式、`taken_back`（数据库取回过哪些）、`list`（其余的，扫描用）、`artwork_references`（清理图片用）。只读，写在 storaged |
| `sql.rs` | 目录匹配、特殊集过滤等共用片段 |
| `pyjson.rs`、`pyjson_parse.rs` | 与 CPython `json` 逐字节一致的读写 |
| `schema.rs` | 与 Python 对照用的 schema 导出 |

## 约束

- **数据库里的 JSON 文本是契约。** 列值按 `json.dumps(..., ensure_ascii=False)` 写，只有分类的 `movie_ids`
  用默认转义（`py_json_dumps_ascii`）。整数与浮点不能互换。
- **授权按列。** `playback`、`subtitles`、`artwork` 的查询经过 `get_movie_detail`，清单需要
  `movies`、`tags`、`user_data`、`javdb_cache`。`busy_timeout` 和 `query_only` 必须在装授权回调之前设置。
- **目录按字面匹配，区分大小写**，用 `sql::IN_FOLDER` 和 `sql::below` 的范围比较，不用 `LIKE`（DIFF-101）。默认排除特殊集。
- **`LIMIT` 要配确定的次序。** Python 靠全表扫描得到的 `id` 次序，在这里走索引后就不成立，要写明 `ORDER BY … id`。

## 照原样保留的 Python 行为

- `media_root` 为 NULL 的行不属于一次性清理。
- 缺 `created_at` 且已有数据的更老的库无法迁移，两边都中止启动。
- 目录列表的排序、`round()` 的银行家舍入、负数 `limit` 等见 `docs/rust-refactor/09-diff-registry.md`。

## 测试数据

`tests/fixtures/` 由 `tools/` 下的脚本从 Python 版源码（取法见 `CONTRIBUTING.md`）和 `fixtures/golden/` 生成，不要手改：
`make_legacy_db.py`（历史版本库）、`make_python_baseline.py`（schema）、`build_golden_cases.py`（查询金标）、
`make_pyjson_vectors.py`（JSON 向量）。
