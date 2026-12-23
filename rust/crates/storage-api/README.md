# storage-api

`storaged` 的命令表和类型化参数，供各模块和 `storaged` 共用。改命令时同时改 `src/command.rs`、`src/args.rs` 和下表。

## 调用方式

`POST /cmd/<命令>`，正文 `{"args":{…}}`；要租约的命令再带 `"scope":"library:<media_root>"` 和 `"fence":<数字>`。
`POST /batch` 的正文是数组 `[{"name","args","scope"?,"fence"?}]`，同一批只能属于一个模块；每 200 条提交一次，失败时 `committed` 是已经写入的前导条数，不要重发。
请求头 `X-MT-Module: <模块>@<代次>` 和 `X-MT-Internal-Token` 由 SDK 填写（CCR-009 第 1 节）。成功返回 `{"command","result","rows"?,"fence"?}`，失败返回 `{"code","message","detail","hint"?,"committed"?}`。

`lease_held`、`maintenance_in_progress`、`busy` 可以稍后重试；`stale_fence`、`lease_not_held`、`lease_expired` 要重新取租约。租约按批次短时间持有，不要拿着它等网络。恢复数据库后所有租约和手里的影片 ID 都作废。
`archive_failed` 只来自 `scan.remove_movies` 和 `scan.restore_movies`：存档读写不了，什么都没有改。`message` 是给用户看的中文原因。
`database_damaged`：SQLite 读不了 `browser.db`，写入和快照都做不了，`admin.restore` 仍然可用。
`disk_full`：磁盘满，没有改动；来自 `admin.restore` 时 `message` 是给用户看的中文原因。

## 命令

“租约”列为“是”的要带 scope 和 fence，且 `media_root` 必须与 scope 一致。目录名一律按字面匹配，包含下级目录；除注明外都跳过特殊集。

| 命令 | 参数 | `result` | 租约 |
| --- | --- | --- | --- |
| `lease.acquire` | `scope, ttl_ms=60000` | `scope, fence, expires_at_ms, took_over` | — |
| `lease.renew` / `lease.release` | `scope, fence, ttl_ms` / `scope, fence` | `expires_at_ms` / 空 | — |
| `scan.upsert_movies` | `items`（最多 1000 条；`cover_local` 换掉来源封面，`other_cover` 只在没有封面时用，用户选的都不动；记着的媒体库里的图两者都不是时清掉） | `movie_ids, effects` | 是 |
| `scan.remove_movies` | `media_root, movies[{id,path,file?{size,mtime_ns,inode},heir?}], guard_report`（最多 1000 部；先存档再删除，`id` 与 `path` 对不上的跳过；`heir` 是同一个文件或同一部影片的另一条记录的路径，它得到收藏、标签和分类，自己没有进度时也得到进度，存档里就不带进度） | `removed` | 是 |
| `scan.restore_movies` | `media_root, movies[{entry,path,replaces?,forget_scraped}]`（最多 1000 部；`entry` 来自 `mt_store::removed::list`；路径上空白的记录让位，别的要写在 `replaces` 里，格式同上一行的一项，先存档再删） | `restored`，恢复了的 `entry` | 是 |
| `scan.move_movies` | `media_root, moves[{id,from,to,forget_scraped}]`（最多 10000 条；同一次请求里可以互换或顺移） | `moved, skipped[{id,reason}]`；`reason` 是 `changed`（`id` 与 `from` 对不上）、`taken`（目标是别的库的影片）或 `in_use`（目标上的影片不止有扫描写的内容，或者两边都只有扫描写的内容） | 是 |
| `scan.register_libraries` | `media_roots` | `registered` | 否 |
| `metadata.apply_scraped` | `media_root, folder_levels, fields, replace, provided_only, javdb_cache?` | `updated, movie_ids` | 是 |
| `metadata.match_episodes` | `media_root, folder_levels, episodes` | `updated` | 是 |
| `metadata.mark_pending_review` | `media_root, folder_levels, review_json`（不含下级） | `updated` | 是 |
| `metadata.clear_scraped` | `media_root, reason` | `updated` | 是 |
| `metadata.apply_movie` | `movie_id, media_root, fields, replace, episode?, review?, javdb_cache?` | `updated, movie_ids` | 否 |
| `metadata.plugins.upsert` | `manifest, installed_path, enabled, error` | `name` | 否 |
| `metadata.plugins.sync_builtin` | `manifests` | `changed` | 否 |
| `metadata.plugins.set_enabled` / `record_error` | `name, enabled` / `name, error` | `updated` | 否 |
| `metadata.plugins.delete` | `name` | 内置：`builtin, fallback, libraries`；上传：`builtin, installed_path` | 否 |
| `artwork.set_cover_local` | `media_root, movie_ids, cover_remote, cover_local` | `updated` | 否 |
| `artwork.set_movie_cover` | `movie_id, cover_local, cover_remote?`（可选中特殊集） | `updated` | 否 |
| `artwork.set_folder_cover` | `media_root, folder_levels, cover_remote, cover_local` | `updated` | 否 |
| `artwork.set_folder_backdrop` | `media_root, folder_levels, fanart_local` | `updated` | 否 |
| `catalog.setup.save` | `libraries`（全部成功或全部不写） | `libraries` | 否 |
| `catalog.library_settings.save` | `media_root, scraper, tmdb_key, password_hash, enabled` | `media_root, scraper` | 否 |
| `catalog.library_passwords.set` | `media_root, password`（空串删除） | `stored, removed?` | 否 |
| `catalog.library_passwords.upgrade` | `media_root, previous_hash, password_hash` | `updated` | 否 |
| `catalog.folder.edit` | `folder_levels, media_root, fields` | `updated` | 否 |
| `catalog.folder.delete` | `folder_levels, media_root`（含特殊集） | `deleted` | 是 |
| `catalog.folder.set_watched` | `folder_levels, media_root="", tag="watched", add=true` | `updated` | 否 |
| `catalog.folder_specials.set` | `media_root, folder_levels, show_specials` | `show_specials` | 否 |
| `catalog.movie.edit` / `movie.delete` | `movie_id, fields` / `movie_id` | `updated` / `deleted` | 否 |
| `catalog.tags.add` / `tags.remove` | `movie_id, tag`（`add` 要求影片存在） | `added` / `removed` | 否 |
| `catalog.categories.create` / `.update` | `id?, name, movie_ids` | `id, updated?` | 否 |
| `catalog.categories.delete` | `id` | `deleted` | 否 |
| `catalog.review.approve` / `.clear` | `movie_id` / 空 | `updated` | 否 |
| `user_state.save_progress_with_watched` | `movie_id, position, duration` | 与 Python 响应相同 | 否 |
| `admin.snapshot`（backup） | `dest`（`data/backups/` 内）, `overwrite=false` | `path, bytes, pages, page_size, integrity_check, counts` | 否 |
| `admin.restore`（backup） | `src`（数据目录内）, `keep_backup=true` | `path, verify, bytes, backup_path?, damaged_path?, orphan_count`；原来的库已损坏时只有 `damaged_path`，是原样留底的目录 | 否 |
| `admin.migrate`（host） | 空 | `applied, tolerated, schema_script, media_root_cleanup{ran,removed}` | 否 |
