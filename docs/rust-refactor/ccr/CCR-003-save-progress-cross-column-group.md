# CCR-003 · `save_progress` 跨 catalog / user-state 两个列组

- 提出者 / 车道 / 任务卡：B6（`specs/catalog-queries.md` §4.3，登记为 C-1）
- 日期：2026-10-21
- 影响的契约：`rust/crates/storage-api`（命令清单）；派生影响 `03-contracts.md` §4.2、`02-architecture.md` §3.1
- 版本变化：`storage-api v1` 新增一条命令，`1.0.0` → `1.1.0`（新增，向后兼容）
- 状态：已批准

## 动机

`database.save_progress`（`backend/app/database.py:1316-1370`）在**同一个 `db.commit()`** 里写两张表：

| 表 | 列 / 行 | 语义 |
|---|---|---|
| `user_data` | `playback_position_ticks`、`play_count`、`played`、`last_played_date`、`updated_at`、`is_favorite`（硬编码 0） | 播放进度与"已看"的进度侧记录 |
| `tags` | 当 `played` 置 1 时 `INSERT OR IGNORE tags(movie_id,'watched')` | "已看"的标签侧记录 |

按 ADR-006 与 `03-contracts.md` §4.2，`user_data` 的写入归 `user-state` 列组（`user_state.save_progress`），而 `tags` 归 `catalog` 列组（`catalog.tags.add`）。也就是说这条业务操作**天然跨越两个所有者**。

B6 已确认（`specs/catalog-queries.md` §0-Q1）：已看状态是 `played OR watched_tag OR pos/duration>=0.9` 的**OR 关系**，两处都必须写，缺一侧会让"已看"在部分读路径上不一致。而且 Python 是在一次 commit 内完成的——**拆成两条独立命令会丢失原子性**：若 `user_data` 写成功而 `tags` 写失败，就会出现"进度已过 90% 但没有 watched 标签"的中间态，且在续播/收藏计数上表现为半生效。

若让 user-state 直接调 catalog 的 `catalog.tags.add`，则 user-state 在 catalog 不在线时无法保存进度——这违反 `02-architecture.md` §4 的降级表（user-state 不可用时降级，但反之不应把 catalog 的可用性变成保存进度的前置条件）。

## 变更内容

在 `storage-api` 新增一条**复合命令**，独占两个列组的写入顺序，由 storaged 在单事务内执行：

```diff
+ | `user_state.save_progress_with_watched {movie_id, position, duration, stopped}` | user-state | `database.save_progress`（`:1316-1370`，含 `:1348-1367` 的双写） | 否 |
```

命令语义（storaged 内，单 `BEGIN IMMEDIATE` 事务）：

1. 校验 `movie` 存在且 `content_role != 'special'`；special 走原有的清零分支（`database.py:1322-1338`）。
2. 计算 `total` / `pos` / `played` / `recent` / `ticks`，**逐条复现** `specs/catalog-queries.md` §0-Q2 的 9 步语义，包括：
   - `if total and pos > total and total < 1000: total *= 60`
   - `played = total > 0 and pos/total >= 0.9`
   - `recent = pos > 60 or played`（**严格 >**）
   - `play_count` 仅在 `played` 由 0→1 时 +1；`played` 永不清零
   - `is_favorite` 恒写 `0`（DIFF-017）
   - `stopped` 参数**不使用**（DIFF-022）
3. `UPSERT user_data`。
4. 若 `played`：`INSERT OR IGNORE INTO tags(movie_id,'watched',datetime('now'))`。
5. 同事务提交。

**授权模型**：命令在 `user-state` 的清单 `storage.commands` 中声明；storaged 侧为其标注「允许写 `user_data` 全列 + `tags` 的 `(movie_id, tag, created_at)` 插入，且 `tag` 值域限定为 `'watched'`」。这是**值域切片授权**，不是整表授权——user-state 不能借这条命令写 `favorite` 或任何其他 tag。

## 影响面

- 受影响模块：`user-state`（E2 实现本命令）、`storaged`（D3 实现事务与值域校验）、`catalog`（不受影响，仍拥有 `catalog.tags.*` 全量操作）。
- 测试：D3 需覆盖「tags 插入失败时 user_data 不落盘」的回滚用例；E2 需覆盖 11 个边界用例（B6 金标已备）。
- harness 规则：数据库导出比较中，`user_data` 与 `tags` 两边必须一致，无需新增放行规则。
- 是否需要新增 DIFF：**否**，行为与 Python 保持一致。

## 兼容与迁移

- 新旧代次共存：新增命令，旧代次不使用即可。
- 不影响 `state_version`（storaged 无持久业务状态）。
- 对回退无影响：写入形状与 Python 完全一致。

## 审批

- 契约负责人：批准（2026-10-21，总协调兼任）。理由：①保持 Python 的单事务原子性；②不引入 user-state → catalog 的模块依赖（红线 2）；③用值域切片而非整表授权，符合 ADR-006 最小授权原则。
- 总协调：同一人。不属破坏性变更。
