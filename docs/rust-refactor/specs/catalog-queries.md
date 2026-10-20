# Spec B6 · 目录查询与用户状态

- 规格探索者：B6（spec-explorer，独立 agent）
- 基线 commit：`7975fff6be395f3505728a189ac67b1c86ff1b74`
- 对应实现卡：E1（catalog）、E2（user-state）、D2（只读库查询函数）
- 金标：`tools/golden/catalog_queries.py` → `fixtures/golden/catalog_queries/`
- 状态：草稿（待 E1 / E2 实现者与契约负责人评审）

---

## 0. 三个悬案的结论（先给答案）

> 这三条是 03-contracts.md §4.2 末尾留下的悬案，直接决定 E1 / E2 的写入命令归属。结论全部有代码与金标双证据。

### Q1 · 收藏和已看状态存放在哪

**结论：两条独立的存储路径并存，职责不同，都是"真"数据；`user_data.is_favorite` 是彻底的死列。**

| 状态 | 权威存储 | 证据 | 写入方 | 读取方 |
|---|---|---|---|---|
| **收藏 favorite** | `tags` 行 (`tag='favorite'`) | 前端只用 tag：`frontend/src/pages/detail/Detail.tsx:209`（`movie.tags?.includes('favorite')`）、`:309`（`toggleTag('favorite')` 按钮）；列表接口按 tag 过滤：`backend/app/main.py:312`（`get_movies(tag="favorite", ...)`） | `POST /api/movies/{id}/tags` → `database.add_tag`（`database.py:1161-1167`） | `get_movies(tag=...)`（`database.py:289-291`）、`get_movie_detail`（`database.py:1065-1066`） |
| **已看 watched（用户点按）** | `tags` 行 (`tag='watched'`) | 前端 `Detail.tsx:281`（播放器 `onWatched` → `toggleTag('watched')`）、`main.py:600-610`（文件夹级批量打 tag） | `add_tag` / `set_folder_tag`（`database.py:1161,1176-1213`） | 文件夹树 `watched_count`（`database.py:788-790`）、继续观看（`database.py:555-556`） |
| **已看 played（播放进度触发）** | `user_data.played` 位 | `database.py:1345,1354`（`save_progress` 在 `pos/total >= 0.9` 时置 1） | 只有 `save_progress` | `_attach_progress`（`database.py:377-394`）、继续观看（`database.py:548,570`）、文件夹树 `watched_count`（`database.py:789`） |
| **收藏 is_favorite** | **不存在实际写入** | 全仓仅两处出现：`db/migrations.py:224`（建表默认 0）、`database.py:1349`（INSERT 里硬编码常量 `0`，见 `:1359` 的第 5 个参数） | 无 | 无 |

**关键推论（E1 / E2 的归属）：**

1. `save_progress` 写入 `user_data` 时把 `is_favorite` 硬编码为 `0`（`database.py:1358-1360`：参数序列为 `WEB_USER_ID, str(movie_id), ticks, play_count, 0, played, recent, recent`，第 5 位 `0` 就是 `is_favorite`）。所以**即使历史库里 `is_favorite=1`，只要用户播放一次就会被覆盖回 0**。金标证据：`fixtures/golden/catalog_queries/save_progress_matrix.json` 中每个用例的 `state.user_data.is_favorite` 恒为 `0`；同时 `fixtures/golden/catalog_queries/detail_*` 中 Gamma（夹具里 `is_favorite=1`）在列表里没有任何 favorite tag。
2. 因此 **`user_data.is_favorite` 必须由 Rust 保留（列不可删，5-data-compat 硬约束），但永远写 0，绝不读**。E2 的 `user_state.save_progress` 必须显式写 `is_favorite=0`，否则与 Python 不一致。
3. **收藏完全属于 catalog**：命令归 `catalog.tags.add` / `catalog.tags.remove`，没有任何 user-state 参与。
4. **已看横跨两处，必须双写/双读**：
   - `tags('watched')` 由用户的显式动作产生（详情页按钮、文件夹批量勾选）。
   - `user_data.played` 由播放进度自动产生（`>= 0.9`）。
   - `save_progress` **同时**写两处：`user_data.played=1` 且 `INSERT OR IGNORE INTO tags('watched')`（`database.py:1362-1366`）。
   - 两个方向都不可撤销：
     - `remove_tag('watched')` 只删 tag，不清 `user_data.played` → 接口返回的 `tags` 里 `watched` 会**立刻重新出现**（`database.py:394-395` 在读取时用 `played` 兜底补 tag）。实测：删 tag 后 `user_data.played` 仍为 1，`GET /api/detail` 的 `tags` 仍是 `["favorite","watched"]`（见 §8 证据 E-1）。
     - `save_progress` 到达 0.9 后，即使之后播放位置回退到 30 秒，`played` 也不会回 0（`database.py:1354` 的 `CASE WHEN excluded.played=1 THEN 1 ELSE user_data.played END`）。
   - 文件夹级"取消已看"（`POST /api/folder/watched {watched:false}`）只删 tag，`user_data.played=1` 的行仍被继续观看和文件夹 `watched_count` 视为已看（实测见 §8 证据 E-2）。

**两处数据不一致时以谁为准：**

- **"是否已看"**：是 OR 关系，**任一为真即已看**，没有单方权威。
  - 继续观看：`completed = played OR has_watched_tag OR (position/duration >= 0.9)`（`database.py:494-499`，`_continue_progress_state`）。
  - 文件夹树计数：`SUM(CASE WHEN EXISTS(tags watched) OR EXISTS(user_data.played=1) ...)`（`database.py:788-790`）。
  - 列表接口的 `tags` 数组：以 `tags` 表为准，但 `played=1` 时会补一个 `"watched"`（`database.py:394-395`）。
- **"是否收藏"**：**只有 `tags('favorite')` 权威**，`is_favorite` 永远忽略。
- 因此 E1 / E2 之间**没有**"谁覆盖谁"的关系，不能把收藏/已看合并成单一列组；只能各自实现、读取时取 OR。

### Q2 · 进度相关阈值的真实值与边界

**常量真实值（`backend/app/database.py:9-12`，逐字）：**

```python
WEB_USER_ID = "web"                        # :9
WATCHED_THRESHOLD = 0.9                    # :10
CONTINUE_WATCHING_MIN_SECONDS = 60         # :11
CONTINUE_WATCHING_MAX_AGE_DAYS = 14        # :12
```

05-data-compat.md §1 的表述"已看阈值为 0.9；续播最少 60 秒、最多保留 14 天"**数值正确**，但**比较方向必须写清**：

| 判定 | 表达式 | 出处 | 运算符 |
|---|---|---|---|
| 播放即视为已看 | `pos / total >= 0.9` | `database.py:1345` | **`>=`**（恰好 0.9 即已看） |
| 继续观看候选的"已完成" | `position / duration >= WATCHED_THRESHOLD`（且 `duration > 0`、`position > 0`） | `database.py:497` | **`>=`** |
| 进度足够"最近" | `pos > CONTINUE_WATCHING_MIN_SECONDS` | `database.py:1346` | **`>`（严格大于，60.0 秒不算）** |
| 继续观看候选入选 | `playback_position_ticks > min_continue_ticks`，其中 `min_continue_ticks = 60 * 10_000_000` | `database.py:565,614` | **`>`（严格大于）** |
| 最近活动窗口 | `MAX(last_played_date, watched_tag.created_at) >= datetime('now','-14 days')` | `database.py:567-571` | **`>=`** |

**注意 60 秒的两个运算符不同**：`save_progress` 用 `>` 决定"要不要刷新 `last_played_date`"，`get_recent_watched` 用 `>` 决定"是不是续播候选"。恰好 60.0 秒两边都不算（金标实测：`recent_watched_matrix` 的 `RW-MIN`（恰好 60 秒）落选，见 §8 证据 E-3）。

**duration=0 与"分钟/小时"单位兼容分支**（`database.py:1343-1344` 与 `:387-388`、`:489-490` 三处同款）：

```python
total = float(duration or movie.get("duration") or 0)
if total and pos > total and total < 1000:
    total *= 60
```

语义：请求里传来的 `duration` 优先；为空/0 时退回 `movies.duration`；**若位置超过时长且时长 < 1000，判定时长是"分钟"，乘以 60 变成秒**。副作用：`duration=0` 的请求会退回库里的 `movies.duration`（金标中 Gamma 的 duration 是 88，于是 `total=88` → `pos=100 > 88` 且 `88 < 1000` → `total=5280`）。这是隐藏在"单位兼容"判断里的兜底，Rust 必须逐字复现，不能改成显式的单位字段。

**`save_progress` 的完整写入语义（`database.py:1316-1371`）：**

```
输入：movie_id, position, duration(可空), stopped(布尔)
 1. get_movie_detail(movie_id) → 不存在则返回 {"ok": false, "error": "Movie not found"}，不写库   :1318-1320
 2. 若 content_role == 'special'：                                                            :1321-1340
      UPDATE user_data SET playback_position_ticks=0, play_count=0, played=0,
             last_played_date=NULL, updated_at=datetime('now') WHERE user_id='web' AND item_id=?
      （行不存在时不创建）
      返回 {"ok":true, "ignored":true, "played":false, "position":0,
            "duration": float(duration or movie.duration or 0), "progress_percent":0}
      —— 不写 tags，不清 tags
 3. total = float(duration or movie.duration or 0)                                           :1341
 4. pos = max(0.0, float(position or 0))                                                      :1342  （负数被夹到 0）
 5. if total and pos > total and total < 1000: total *= 60                                    :1343-1344
 6. played = bool(total > 0 and (pos/total) >= 0.9)                                           :1345
 7. recent = bool(pos > 60 or played)                                                         :1346
 8. ticks = int(pos * 10_000_000)                                                             :1347
 9. UPSERT user_data：                                                                        :1348-1361
      INSERT (user_id='web', item_id=str(movie_id)) VALUES
        playback_position_ticks = 0 if played else ticks        ← 已看时进度清零
        play_count              = 1 if played else 0            ← 仅 INSERT 分支
        is_favorite             = 0                             ← 恒 0
        played                  = 1 if played else 0
        last_played_date        = datetime('now') if recent else NULL
        updated_at              = datetime('now')
      ON CONFLICT(user_id,item_id) DO UPDATE SET
        playback_position_ticks = excluded.playback_position_ticks
        play_count = CASE WHEN excluded.played=1 AND user_data.played=0
                          THEN user_data.play_count+1 ELSE user_data.play_count END
        played     = CASE WHEN excluded.played=1 THEN 1 ELSE user_data.played END   ← 永不清零
        last_played_date = CASE WHEN ?recent THEN datetime('now')
                                ELSE user_data.last_played_date END
        updated_at = datetime('now')
10. if played: INSERT OR IGNORE INTO tags (movie_id, tag, created_at) VALUES (?, 'watched', datetime('now'))  :1362-1366
11. commit；若 recent 记日志；返回                                                                          :1367-1371
      {"ok":true, "played":played, "position":pos, "duration":total,
       "progress_percent": 100 if played else (pos/total*100 if total else 0)}
```

**逐条边界（全部有金标，见 `fixtures/golden/catalog_queries/save_progress_matrix.json`）：**

| 输入 | played | recent | 落库 ticks | 备注 |
|---|---|---|---|---|
| `1079.9 / 1200` | false | true | 10799000000 | 0.89991 < 0.9 |
| `1080 / 1200` | **true** | true | **0** | 恰好 0.9 → 已看，**ticks 清零** |
| `1080.1 / 1200` | true | true | 0 | |
| `100 / 0`（duration=0） | false | true | 1000000000 | 退回库里的 duration 并放大 60 倍 |
| `-50 / 1200` | false | **false** | 0 | pos 夹到 0，`last_played_date` 保持旧值 |
| `100 / None` | false | true | 1000000000 | 同 duration=0 |
| `60 / 1200` | false | **false** | 600000000 | 恰好 60 秒 → 不刷新 last_played_date |
| `60.5 / 1200` | false | true | 605000000 | |
| `5000 / 95` | false | true | 50000000000 | 95<1000 且 5000>95 → total=5700，87.7% |
| `30 / 1200` + `stopped=true` | false | false | 300000000 | **`stopped` 参数完全不参与任何判断**（`main.py:328-351` 只把它透传进来，函数体内无引用） |
| 特殊集 | false | — | 0（被 UPDATE 清零） | 返回 `ignored:true`，不建行、不写 tag |
| movie 不存在 | — | — | — | `{"ok": false, "error": "Movie not found"}` |

**`stopped` 是纯死参数**：`database.py:1316-1371` 全函数没有引用 `stopped`。它只在路由层被读取后原样传入（`main.py:328-334`）。

**`play_count` 递增语义**：只在 `INSERT` 分支写 `1 if played else 0`；`UPDATE` 分支仅在 `excluded.played=1 AND user_data.played=0` 时 `+1`。所以一部电影从"未看"变成"已看"时 `play_count` 恰好 `+1`，之后再保存（`played` 已经是 1）不再增加，**重复观看不会被计数**（金标 `play_count_progression`：100→200→1080（`play_count` 0→1）→1100→1150，之后恒为 1）。

### Q3 · 文件夹树聚合与 `_display_media_count_expr` 的完整语义

#### Q3.1 `_display_media_count_expr` 原文（`database.py:43-64`）

```python
def _display_media_count_expr(prefix: str = "") -> str:
    col = lambda name: f"{prefix}.{name}" if prefix else name
    is_tv = (f"({col('tmdb_type')} = 'tv' "
             f"OR {col('tmdb_episode')} IS NOT NULL "
             f"OR {col('episode_number')} IS NOT NULL)")
    identity = ("CASE "
        f"WHEN {col('tmdb_id')} IS NOT NULL THEN 'tmdb:' || CAST({col('tmdb_id')} AS TEXT) "
        f"WHEN COALESCE({col('source_id')}, '') != '' THEN 'source:' || COALESCE({col('scraper_source')}, '') || ':' || {col('source_id')} "
        f"WHEN COALESCE({col('bangumi_id')}, '') != '' THEN 'bangumi:' || {col('bangumi_id')} "
        f"ELSE 'folder:' || COALESCE({col('folder_levels')}, '') "
        "END")
    season = f"COALESCE(CAST({col('tmdb_season')} AS TEXT), 'folder')"
    return ("COUNT(DISTINCT CASE "
        f"WHEN {is_tv} THEN 'tv|' || COALESCE({col('media_root')}, '') || '|' || {identity} || '|season:' || {season} "
        f"ELSE 'movie|' || CAST({col('id')} AS TEXT) "
        "END)")
```

生成的完整 SQL（金标 `expr_display_media_count.json` 原样保存）：

```
COUNT(DISTINCT CASE WHEN (tmdb_type = 'tv' OR tmdb_episode IS NOT NULL OR episode_number IS NOT NULL) THEN 'tv|' || COALESCE(media_root, '') || '|' || CASE WHEN tmdb_id IS NOT NULL THEN 'tmdb:' || CAST(tmdb_id AS TEXT) WHEN COALESCE(source_id, '') != '' THEN 'source:' || COALESCE(scraper_source, '') || ':' || source_id WHEN COALESCE(bangumi_id, '') != '' THEN 'bangumi:' || bangumi_id ELSE 'folder:' || COALESCE(folder_levels, '') END || '|season:' || COALESCE(CAST(tmdb_season AS TEXT), 'folder') ELSE 'movie|' || CAST(id AS TEXT) END)
```

**语义拆解（逐条）**：

1. **"是不是剧集"的判定是三选一 OR**：`tmdb_type='tv'` **或** `tmdb_episode IS NOT NULL` **或** `episode_number IS NOT NULL`。
   - 只要命中任一条，就按"剧集"归并；否则按"单集电影"处理，每行计 1。
   - 这意味着 `tmdb_type='movie'` 但 `episode_number IS NOT NULL` 的行会被当成剧集（顺序上 `is_tv` 先判），这是一个隐含的优先级。
2. **单集电影**：`'movie|' || CAST(id AS TEXT)` —— **每行 id 独立**，永不合并。所以 10 部电影就是 10。
3. **剧集的身份串** = `tv|<media_root>|<identity>|season:<season>`，四段：
   - `media_root`：跨库不合并（同一部剧在两个媒体库里算 2）。
   - `identity` 优先级：**`tmdb_id` > `source_id` > `bangumi_id` > `folder_levels`**。
     - `source_id` 分支还拼入 `COALESCE(scraper_source,'')`，因此 `source_id` 相同但来的源不同会算 2 部。
     - 都没有时退化为 `folder:<folder_levels>`，即"同目录算同一部剧"。
   - `season` = `COALESCE(CAST(tmdb_season AS TEXT), 'folder')`：**没有季号时用字面量 `folder`**，不会与季节号 `0..n` 混淆。所以同一 `tmdb_id` 的"季 1"与"无季号"是 2 部。
4. **`COUNT(DISTINCT ...)`**：对所有键去重后计数，不做任何过滤、不感知 `content_role` —— **过滤由外层 `WHERE` 提供**（`get_folder_tree_from_db` 的 `where` 已带 `MAIN_CONTENT_WHERE`，`database.py:776`；`get_media_roots` 同样在 `:1227`）。
5. **`prefix` 参数的实际使用情况**：`get_folder_tree_from_db:781` 和 `get_media_roots:1224` 都**不传** prefix（传 `""`）；只有 `MOVIE_RESPONSE_COLUMNS_M`（`database.py:26-32`）给别名的场景才需要，但**当前没有任何调用点使用 `_display_media_count_expr("m")`**。金标 `expr_display_media_count.json` 里两个变体都记录了，保证 Rust 生成文本一致。

**金标实证（`fixtures/golden/catalog_queries/media_roots.json` 与 `folder_tree_*.json`）：**

- `/media/library`：18 条主内容行 → `movie_count = 17`。差 1 的那条正是"同一 `tmdb_id=200` 的两行 `tmdb_season=NULL`（→`season:folder`）与 `tmdb_season=2`（→`season:2`）"……不，实际差值是 `tmdb:200|season:1` 的两集合并成 1 部。逐键展开（金标 + 手工核对）：
  ```
  movie|1..3,16..22 → 10 部单集电影
  tv|/media/library|tmdb:200|season:1   → 2 行合并为 1
  tv|/media/library|tmdb:200|season:2   → 1
  tv|/media/library|tmdb:200|season:folder → 1
  tv|/media/library|folder:LocalEp|season:folder → 1
  tv|/media/library|folder:FolderOnly|season:folder → 1
  tv|/media/library|source:bangumi:sid-9|season:folder → 1
  tv|/media/library|bangumi:bgm-77|season:folder → 1
  ── 合计 17
  ```

#### Q3.2 文件夹树 `get_folder_tree_from_db`（`database.py:773-985`）

**主查询原文（`:782-793`）：**

```sql
SELECT folder_levels, MAX(cover_local) as cover_local, MAX(cover_remote) as cover_remote,
       MAX(created_at) as created_max, MAX(release_date) as release_date_max, media_root, MAX(fanart_local) as fanart_local,
       MAX(tmdb_id) as tmdb_id, MAX(tmdb_type) as tmdb_type,
       <display_count_expr> as movie_count,
       COUNT(*) as item_count,
       SUM(CASE WHEN EXISTS (SELECT 1 FROM tags t WHERE t.movie_id=movies.id AND t.tag='watched')
             OR EXISTS (SELECT 1 FROM user_data ud WHERE ud.item_id=CAST(movies.id AS TEXT) AND ud.played=1)
           THEN 1 ELSE 0 END) as watched_count
FROM movies WHERE COALESCE(content_role, 'main') != 'special' GROUP BY folder_levels ORDER BY folder_levels
```

**层级组织（`:798-850`）**：按 `folder_levels` 的 `/` 切段逐层建树；`folder_levels` 为 `NULL` **或空串**的行**直接跳过**（`:800-802`）——根目录散文件不出现在树里。金标证据：`ROOT-LEVEL` 行的 `folder_levels=''`，在 `folder_tree_all.json` 中无对应节点。

**聚合与覆盖规则（`:826-849`）**：

| 字段 | 规则 | 出处 |
|---|---|---|
| `_total_count`（→`movie_count`） | 每一层的分组 `movie_count` **累加**（不是 max） | `:826` |
| `_item_count`（→`video_count`） | 每个分组的 `COUNT(*)` **累加**，是"文件数" | `:827` |
| `_watched_count` | 每个分组的 `watched_count` **累加** | `:828` |
| `_created_max` / `_release_date_max` | 只对**叶子层**（`i == len(parts)-1`）取值，并在兄弟节点间取 `max` 后向父节点冒泡 | `:829-832`、`:928-932` |
| `_cover` | 仅叶子层；`cover_local` 优先，空则 `cover_remote`；`_normalize_cover_path` 转换；**同层多行时取第一条非空**（顺序由 `ORDER BY folder_levels` 决定，**不确定**） | `:833-840` |
| `_backdrop` | 仅叶子层；只接受 `http(s)` URL 或纯 cache key（补 `/api/cached-cover/`），否则丢弃 | `:841-846` |
| `_tmdb_id` / `_tmdb_type` | 仅叶子层，第一条非空 | `:847-849` |
| `random_cover` | 有子节点且自身 `cover` 为空时，从子节点 cover 里 **`random.choice`** 挑一个 | `:924-927` |
| `is_leaf` | `len(children)==0` | `:912` |
| `folder_watched` | `video_count > 0 and watched_count >= video_count` | `:917` |
| `progress_percent` | `round(watched_count / video_count * 100)`，`video_count==0` 时 0；**Python `round` 是 banker's rounding**（2.5→2） | `:918` |
| `special_count` | 见 Q3.3 | `:862-883` |
| `show_specials` | 见 Q3.3 | `:890-897` |
| `display_title` | 见 Q3.4 | `:940-983` |

**空文件夹的处理**：树里**不会出现**没有主内容（`content_role!='special'`）的目录。因为建树只遍历主查询返回的 `folder_levels` 分组，而该查询带 `MAIN_CONTENT_WHERE`。一个"只有特殊集"的目录（例如 `Show/sp`）在主查询里没有分组，所以不会成为节点；它的特殊集数量通过 `special_parent_levels` 挂到 `Show` 节点上（见 Q3.3）。金标证据：`folder_tree_root.json` 中 `Show` 有子节点 `S01`、`S02`，**没有** `sp`、`Extras` 节点。

**跨媒体库的已知混淆**：`get_folder_tree_from_db(media_root="")`（不限定库）时，`GROUP BY folder_levels` 会把不同 `media_root` 下同名 `folder_levels` 的行**合并成一个分组**；`media_root` 列取的是 `MAX(media_root)` 而不是分组键，所以父子节点可能标着不一致的库名。金标证据（`folder_tree_all.json`）：`Show/S01` 组的 `MAX(media_root)` 是 `/media/library2`，而父节点 `Show` 的 `media_root` 是 `/media/library`；`Show` 的 `movie_count=4` 包含了另一个库的 1 部剧集，而 `folder_tree_root.json`（限定了库）里 `Show.movie_count=3`。这是 DIFF-021（见 §6）。

#### Q3.3 特殊集如何从计数中排除，以及 `special_count` / `show_specials`

- **排除**：主查询的 `WHERE {MAIN_CONTENT_WHERE}` 即 `COALESCE(content_role,'main') != 'special'`（`:776,787`），所以 `movie_count` / `video_count` / `watched_count` / `cover` / `tmdb_id` 全部只看主内容。
- **单独统计（`:862-883`）**：
  ```sql
  SELECT media_root, special_parent_levels, COUNT(*) AS special_count
  FROM movies
  WHERE COALESCE(content_role, 'main') = 'special'
    AND special_parent_levels IS NOT NULL AND special_parent_levels != ''
  [AND media_root = ?]
  GROUP BY media_root, special_parent_levels
  ```
  对每个 `special_parent_levels`（如 `Show/S01`），从**第一层到最深一层**把该计数**累加**到每一个祖先节点的 `_special_count`（`:879-883`）。所以 `Show` 会同时吃到 `Show` 与 `Show/S01` 两个 parent 的计数。
  - 金标：`Show.special_count = 3`（`Show/sp` 下 1 条 + `Show/S01/Extras` 下 1 条 + 另一库 `Show/sp` 下 1 条），`Show/S01.special_count = 1`。
  - **注意**：该查询**不受 `media_root` 过滤时**也会把别的库的特殊集算进来（`special_parent_levels` 只按路径匹配），这是 DIFF-021 的一部分。
- **可见性开关（`:885-897`）**：
  ```sql
  SELECT media_root, folder_levels, show_specials FROM folder_special_settings [WHERE media_root = ?]
  ```
  把 `bool(show_specials)` 写到对应节点的 `_show_specials`。**只在节点存在时才写**；没有主内容的目录（如 `Show/sp`）不会成为节点，它的设置行等于被忽略。
- **特殊集内容接口** `get_folder_specials`（`:1023-1053`）：
  ```sql
  WHERE media_root=? AND COALESCE(content_role, 'main') = 'special'
    AND (special_parent_levels=? OR special_parent_levels LIKE ? ESCAPE '\')
  ```
  参数为 `(media_root, folder_levels, _folder_descendant_like(folder_levels))`，同时 `COUNT(*)` 得 `special_count`。`show_specials` 为假且 `include_movies` 为假时 `movies` 返回空数组，但 `special_count` 仍然返回（`:1036-1039`）。排序：`ORDER BY folder_levels ASC, COALESCE(clean_title, title, code) ASC, path ASC`（`:1042`）。

#### Q3.4 `display_title` 的解析顺序（`:940-983`）

1. `title_map`：从 `movies` 取 `folder_levels → title`，条件为
   ```sql
   WHERE [media_root=? AND] title IS NOT NULL AND title != '' AND title != code
     AND COALESCE(content_role, 'main') != 'special'
     AND (tmdb_episode IS NULL OR episode_title IS NULL OR title != episode_title)
   ORDER BY folder_levels
   ```
   `fl and fl not in title_map` 时取**第一条**（`:959-962`）。
2. 逐节点：精确 `path` 命中 → 父目录命中 → **任意以 `path + "/"` 开头的键**（`:972-976`，遍历顺序依赖 dict 插入顺序，即上面的 `ORDER BY folder_levels`）。
3. 都失败则用节点的 `name`（`:978-979`）。

金标证据（`folder_tree_root.json`）：

| 节点 | `display_title` | 命中路径 |
|---|---|---|
| `Alpha` | `Alpha Title` | 精确命中 `title_map['Alpha']` |
| `Show` | `Show` | 精确未命中（`Show` 目录本身没有主内容行），父目录是 `.` → `None`，于是走"子目录前缀"：`title_map` 里第一个以 `Show/` 开头的键是 `Show/S01`，值为 `Show` |
| `Show/S01` | `Show` | 精确命中 `title_map['Show/S01'] = 'Show'`（该组 3 行里第一条通过 `title != code` 且 `title != episode_title` 的行） |
| `Likeness` | `Likeness` | 精确命中 |
| `Pct` | `100% Real` | 精确命中；但该组有 2 条候选（`100% Real`、`100XReal`），取"第一条"，而 `ORDER BY folder_levels` 对同值行**没有排序保证** → 这条**不稳定** |
| `Gamma` | `Gamma` | 无 title → 回落到 `name`（`:978-979`） |

> `Show/S01` 的 3 条候选是 `Show`（SHOW-S01E01）、`Show`（SHOW-S01E02）、`Other Show`（OTHER-S01E01，来自另一个媒体库）；因为 `get_folder_tree_from_db` 未按库分组，跨库的行也会进入同一个 `title_map` 键 → 与 DIFF-021 同源。

#### Q3.5 排序稳定性

- **目录树**：`ORDER BY folder_levels`（`:791`），同组内的 `MAX()`/首条取值在 SQLite 里没有保证的行序 → `cover`、`tmdb_id` 的选取**不稳定**，取决于表的物理顺序。金标能复现只是因为夹具固定且两次跑同一个库。
- **`random_cover`**：`random.choice`（`:927`），**每次请求都可能不同**。金标用固定 `random.seed(20261020)` 钉死（见 `tools/golden/catalog_queries.py:_install_deterministic_random`）。
- **`get_movies(sort="random")`**：`ORDER BY RANDOM()`（`:336`），同样不可复现；金标脚本用同一个种子，且该查询的期望值应只比较元素集合（08-verification §2 已规定）。
- **其余排序**：见 §3.3，全部**没有**二级排序键（除 `name` 有一个 `episode_order`），所以 `created_at`/`release_date` 相同的行之间顺序**不稳定**。

#### Q3.6 排序与分页语义（汇总）

| 接口 | 默认 | 可用值 | SQL（原文） | 稳定性 |
|---|---|---|---|---|
| `GET /api/movies` | `created_desc` | `created_desc`/`created_asc`/`release_date_desc`/`release_date_asc`/`name`/`random`；其他值回落到 `created_desc` | `:330-338`，见下 | 除 `name` 外无二级键 |
| `GET /api/favorites` | `created_desc` | 同上（经同一个 `get_movies`） | 同上 | 同上 |
| `GET /api/search` | 固定 | 无 | `ORDER BY updated_at DESC`（`:703`） | 无二级键 |
| `GET /api/recent-watched` | 固定 | 无 | 见 §3.4 | 有三级键（见下） |
| `GET /api/folder/specials` | 固定 | 无 | `ORDER BY folder_levels ASC, COALESCE(clean_title, title, code) ASC, path ASC`（`:1042`） | `path` 唯一 → 稳定 |
| `GET /api/categories` | 固定 | 无 | `ORDER BY created_at DESC`（`:1128`） | 无二级键 |
| `GET /api/review-queue` | 固定 | 无 | `ORDER BY updated_at DESC`（`:1487`） | 无二级键 |
| `GET /api/folders` | 固定 | 无 | `ORDER BY folder_levels`（`:791`） | 见 Q3.5 |

`get_movies` 的排序原文（`database.py:326-340`）：

```sql
-- episode_order（:326-329）
CASE WHEN COALESCE(tmdb_episode, episode_number) IS NULL THEN 1 ELSE 0 END,
COALESCE(tmdb_episode, episode_number) ASC

-- sort_map（:330-337）
created_desc        → ORDER BY created_at DESC
created_asc         → ORDER BY created_at ASC
release_date_desc   → ORDER BY release_date DESC
release_date_asc    → ORDER BY release_date ASC
name                → ORDER BY COALESCE(clean_title, title, code) ASC, <episode_order>, folder_levels ASC
random              → ORDER BY RANDOM()
（未识别的 sort）     → ORDER BY created_at DESC          ← :338 的默认

-- 特殊覆盖（:339-340）
if folder and sort == "created_desc":
    ORDER BY <episode_order>, created_at DESC
```

**空值排序（SQLite 默认：NULL 最小）**：

- `created_at` / `release_date` 在库里几乎不会是 NULL（`created_at` 有 DEFAULT，`release_date` 可为 NULL）。
- `release_date_desc`：非 NULL 在前（降序），NULL 全部排在最后；**NULL 之间无序**。金标 `movies_release_date_desc.json`：前两条是 `2021-07-15`、`2020-05-01`，其余 18 条 NULL 按表序输出。
- `release_date_asc`：**NULL 全部排在最前**，再是 `2020-05-01`、`2021-07-15`。这是最容易在 Rust 里搞反的一条。
- `name`：`COALESCE(clean_title, title, code)` 保证非空（`code` 是 `NOT NULL`）。但 `COALESCE` 只看"是不是 NULL"，**空串不会被跳过**——`clean_title=''` 时排序键是空串，排在最前。`movies_name.json` 里 `PCT-100`（`clean_title='100% Real'`）排第一，`UNDER_SCORE` 等按字典序，验证的是 **SQLite 的 `BINARY` 排序**（不是 `localeCompare`）。前端 `Browse.tsx:50` 用的是 `localeCompare(a,b,'zh-CN')`，但那是**前端对目录树再排序**，与后端 `name` 排序语义不同，不能混用。
- `folder` + `created_desc` 的覆盖：先按集号（**NULL 集号排最后**，因为 `CASE ... THEN 1 ELSE 0 END` 升序，0 在前），再按 `created_at DESC`。

**分页**：`LIMIT ? OFFSET ?`，`total` 用**同一组 WHERE 的 `COUNT(*)`** 单独查（`:321-324`）。
- `limit=0` → 0 行（`movies_limit_zero.json`）。
- `limit` 负数 → SQLite 视为"无限制"，返回全部（`movies_negative_limit.json`，20 行）。
- `offset` 负数 → SQLite 视为 0（`movies_negative_offset.json` 与 `limit=5` 的首 5 行相同）。
- `offset` 越过总数 → 空数组，`total` 仍正确（`movies_offset_past_end.json`）。
- **Rust 必须复现这三个"SQLite 宽松语义"**，或在 DIFF 里登记收紧。

---

## 1. 范围

### 1.1 Python 来源（函数级 + file:line）

**`backend/app/database.py`（1517 行）中本规格覆盖的查询/读函数（22 个）：**

| 函数 | 行号 | 对外路由 |
|---|---|---|
| `_escape_like` | `:35-36` | 内部 |
| `_folder_descendant_like` | `:39-40` | 内部 |
| `_display_media_count_expr` | `:43-64` | 内部 |
| `_file_title_from_path` | `:67-69` | 内部 |
| `_normalize_special_movie_data` | `:127-178` | 内部（被 `upsert_movie` 调用） |
| `get_movies` | `:282-367` | `GET /api/movies`、`GET /api/favorites` |
| `_attach_progress` | `:370-395` | 内部 |
| `_episode_label` | `:398-405` | 内部 |
| `_decode_json_list` | `:408-417` | 内部 |
| `_decorate_special_movie_fields` | `:420-465` | 内部 |
| `_decorate_local_episode_fields` | `:468-484` | 内部 |
| `_duration_seconds_for_progress` | `:487-491` | 内部 |
| `_continue_progress_state` | `:494-499` | 内部 |
| `_continue_activity_date` | `:502-503` | 内部 |
| `_episode_order_value` / `_episode_sort_key` | `:506-518` | 内部 |
| `_season_group_key` | `:521-533` | 内部 |
| `_add_continue_candidate` | `:536-542` | 内部 |
| `_fetch_continue_rows` | `:545-560` | 内部 |
| `get_recent_watched` | `:563-683` | `GET /api/recent-watched` |
| `search_movies` | `:686-725` | `GET /api/search` |
| `get_folder_tree_from_db` | `:773-985` | `GET /api/folders` |
| `_attach_tags_and_progress` | `:988-1006` | 内部 |
| `get_folder_specials` | `:1023-1053` | `GET/POST /api/folder/specials` |
| `get_movie_detail` | `:1056-1123` | `GET /api/detail/{id}` |
| `get_categories` | `:1126-1138` | `GET /api/categories` |
| `get_media_roots` | `:1222-1238` | `GET /api/media-roots`（部分） |
| `get_library_passwords` | `:1241-1245` | `GET /api/library-passwords` |
| `get_library_settings` | `:1278-1288` | 内部 + `_require_enabled_media_root` |
| `get_all_library_settings` | `:1291-1300` | `GET /api/library-settings` |
| `save_progress` | `:1316-1371` | `POST /api/progress/{id}` |
| `get_progress` | `:1374-1391` | `GET /api/progress/{id}` |
| `has_any_library_setting` | `:1394-1398` | `GET /api/setup/status` |
| `get_review_queue` | `:1470-1500` | `GET /api/review-queue` |
| `_hash_password` / `_verify_password` | `:728-760` | B8 规格，本规格只引用 |
| `_valid_scraper` | `:99-106` | 本规格引用 |
| `_normalize_cover_path` | `:763-770` | 内部 |

**写入函数（本规格只描述其存储契约，详细写入语义由 E1b 实现，行号供追溯）：** `upsert_movie:181-279`、`set_folder_specials_visibility:1009-1020`、`save_category:1141-1152`、`delete_category:1155-1158`、`add_tag:1161-1167`、`remove_tag:1170-1173`、`set_folder_tag:1176-1213`、`delete_movie:1216-1219`、`set_library_password:1248-1259`、`verify_library_password:1262-1275`、`verify_library_password_v2:1443-1467`、`save_library_settings:1303-1313`、`approve_review_item:1503-1510`、`clear_review_queue:1513-1517`。

**`backend/app/db/migrations.py`：** 表结构与全部 `ALTER` 语句（`:21-75`、`:77-232`），金标 `schema.json` 逐列记录。

**路由处理函数（`backend/app/main.py`）：**
`api_setup_status:233`、`api_setup_save:238`、`api_library_settings:263`、`api_save_library_setting:268`、`api_folders:288`、`api_search:293`、`api_movies:300`、`api_favorites:309`、`api_detail:315`、`api_get_progress:323`、`api_save_progress:328`、`api_recent_watched:400`、`api_folder_watched:600`、`api_folder_specials:615`、`api_set_folder_specials:623`、`api_edit_movie:741`、`api_media_roots:766`、`api_library_passwords:790`、`api_set_library_password:795`、`api_verify_library:804`、`api_categories:825`、`api_create_category:830`、`api_update_category:835`、`api_delete_category:841`、`api_add_tag:849`、`api_remove_tag:858`、`api_delete_movie:864`、`api_review_queue:872`、`api_approve_review:878`、`api_clear_review_queue:885`，以及 `_require_enabled_media_root:153-176`。

### 1.2 前端调用方

| 方法 | 位置 | 说明 |
|---|---|---|
| `api.folders()` | `frontend/src/api/endpoints.ts:48-53` | 缓存键 `folders_${lib}` |
| `api.search(q, field)` | `:55-60` | |
| `api.movies(params)` | `:62-85` | `media_root` 自动填当前库 |
| `api.favorites(limit, offset, sort)` | `:87-96` | |
| `api.detail(id)` | `:98` | 缓存键 `detail_${id}` |
| `api.getProgress(id)` / `api.saveProgress(...)` | `:100-107` | `snapshot` 走 `keepalive` |
| `api.addTag` / `api.removeTag` | `:143-152` | |
| `api.setFolderWatched` | `:154-159` | |
| `api.folderSpecials` / `api.setFolderSpecials` | `:161-176` | |
| `api.getRecentWatched(limit, offset)` | `:327-335` | |
| 收藏按钮 | `frontend/src/pages/detail/Detail.tsx:209,309` | 只用 `favorite` tag |
| 已看按钮 / `onWatched` | `Detail.tsx:281`（`onWatched`）、`:329`（已看按钮） | 只用 `watched` tag |
| 目录树已看判断 | `frontend/src/pages/home/Home.tsx:85-87,115-129` | `video_count ?? movie_count` 与 `watched_count` 比较 |
| 目录树再排序 | `frontend/src/pages/browse/Browse.tsx:43-60` | 前端自己的 `localeCompare`，与后端 `name` 不同 |

### 1.3 不在本规格范围内

- 扫描写库（`upsert_movie` 的完整字段合并语义）→ B2。
- `_apply_scraped_data` / 刮削字段合并 → B3。
- 密码哈希算法本身 → B8（本规格只用其格式）。
- `/api/media-roots` 组装中来自 `config.settings.get_all_media_roots()` 的部分（`:767`）与 `library_settings` 的合并逻辑（`:768-785`）→ B8（配置服务）与本规格的 `get_media_roots` 部分。
- 封面文件读写、`/api/cached-cover/*` → B9 / artwork 规格。

---

## 2. 对外接口

> 鉴权级别统一为"需要 app 认证"（`security.py` 的 `AuthMiddleware`）；本章只列 catalog / user-state 相关路由。

### 2.1 `GET /api/folders`

- 处理函数：`main.py:288-290` → `get_folder_tree_from_db(media_root)`
- Query：`media_root: str = ""`（默认空 → 全部库）
- 响应：`{"tree": [FolderNode]}`
- `FolderNode` 字段（`database.py:902-923`，与 `frontend/src/api/types.ts:FolderNode` 对齐）：

| 字段 | 类型 | 来源 | 说明 |
|---|---|---|---|
| `name` | string | 路径最后一段 | |
| `path` | string | 累积路径 | 不含 `media_root` 前缀 |
| `children` | FolderNode[] | | |
| `movie_count` | int | `_display_media_count_expr` 累加 | 剧集按季合并 |
| `video_count` | int | `COUNT(*)` 累加 | 文件数 |
| `cover` | string\|null | 叶子 cover_local→cover_remote→`_normalize_cover_path` | |
| `random_cover` | string\|null | 自身 cover；否则子节点随机 | |
| `backdrop` | string\|null | 叶子 `fanart_local` | |
| `is_leaf` | bool | 无子节点 | |
| `media_root` | string | 建节点时的 `r["media_root"]` 或 `""` | 见 Q3.2 的已知混淆 |
| `created_max` | string | `MAX(created_at)` 冒泡 | 空串表示无值 |
| `release_date_max` | string | `MAX(release_date)` 冒泡 | 空串表示无值 |
| `watched_count` | int | 累加 | |
| `folder_watched` | bool | `video_count>0 and watched_count>=video_count` | |
| `progress_percent` | int | `round(watched_count/video_count*100)` | |
| `tmdb_id` | int\|null | 叶子首条非空 | |
| `tmdb_type` | string\|null | 同上 | |
| `special_count` | int | 特殊集累加计数 | |
| `show_specials` | bool | `folder_special_settings` | |
| `display_title` | string | 见 Q3.4 | |

- 错误分支：无（空库返回 `{"tree": []}`）。
- 副作用：无。

### 2.2 `GET /api/search`

- 处理函数：`main.py:293-297`
- Query：`q`（默认 `""`）、`media_root`、`limit=100`、`offset=0`、`field=""`
- **`q` 为空时直接返回 `{"movies": [], "total": 0}`，不查库**（`main.py:295-296`）。注意：`search_movies("")` 本身**不会**返回空（金标 `search_empty_q.json` 返回 20 行）——差异只在路由层。
- `field=="staff"` → 只搜 `actress` / `"cast"` / `crew`；其他任何值（含空、未知）→ 搜 `code`/`title`/`clean_title`/`display_title`/`actress`（`database.py:690-695`）。
- 响应：`{"movies": [...], "total": int}`，`movies` 元素字段 = `MOVIE_RESPONSE_COLUMNS`(35 列) + `tags` + `playback_position` + `progress_percent` + `episode_label`（可能缺省）→ 金标实测 39 个键。
- 排序：`ORDER BY updated_at DESC`。
- 副作用：无。

### 2.3 `GET /api/movies`

- 处理函数：`main.py:300-307`
- Query：`folder=""`、`tag=""`、`code=""`、`actress=""`、`staff=""`、`category_id=0`、`media_root=""`、`sort="created_desc"`、`limit=50`、`offset=0`
- 过滤条件（`database.py:287-319`），全部 AND 到 `MAIN_CONTENT_WHERE` 之后：

| 参数 | SQL 片段（原文） | 参数值 |
|---|---|---|
| `tag` | `AND id IN (SELECT movie_id FROM tags WHERE tag = ?)` | 原值 |
| `folder` | `AND (folder_levels = ? OR folder_levels LIKE ? ESCAPE '\')` | `folder`, `_folder_descendant_like(folder)` |
| `code` | `AND code LIKE ? ESCAPE '\'` | `%{escape(code)}%` |
| `actress` | `AND actress LIKE ? ESCAPE '\'` | `%{escape(actress)}%` |
| `staff` | `AND (actress LIKE ? ESCAPE '\' OR "cast" LIKE ? ESCAPE '\' OR crew LIKE ? ESCAPE '\')` | 同一个 `%{escape(staff)}%` ×3 |
| `media_root` | `AND media_root = ?` | 原值 |
| `category_id` | 先查 `categories`；**仅当 `row` 存在且 `movie_ids` 非空**才加 `AND id IN (...)` | 见下 |

  `category_id` 的三个分支（`database.py:311-319`）：
  - `category_id=0` → 不查、不加条件。
  - 分类不存在 → `row` 为 None → **不加条件**（静默返回全量）。金标 `movies_category_missing.json` = 20 行。
  - 分类存在但 `movie_ids=[]` → `if ids:` 为假 → **不加条件**。金标 `movies_category_empty_ids.json` = 20 行。
  - 分类存在且非空 → `AND id IN (?,?,...)`。金标 `movies_category_with_ids.json` = 2 行（类别里的特殊集 id 被 `MAIN_CONTENT_WHERE` 过滤掉）。
- 响应：同 2.2，排序见 Q3.6。
- 副作用：无。

### 2.4 `GET /api/favorites`

- 处理函数：`main.py:309-312`
- 等价于 `get_movies(tag="favorite", media_root=..., sort=..., limit=50, offset=0)`
- **注意**：`favorites` 不接收 `folder`，所以 `folder and sort=="created_desc"` 的特殊排序覆盖不会生效。
- 副作用：无。

### 2.5 `GET /api/detail/{movie_id}`

- 处理函数：`main.py:315-320`
- 404：`{"detail": "Movie not found"}`（`main.py:318`）
- 响应 = `SELECT *`（**全部 50 列**，不同于列表的 35 列）+ 以下加工：
  1. 特殊集字段清洗（`_decorate_special_movie_fields`，`:1063`）——`code`/`title`/`clean_title`/`display_title` 全部替换为文件标题，`original_title`/`overview`/`actress`/`release_date`/`javdb_score`/`javdb_likes`/`tmdb_*`/`episode_*`/`genre`/`content_rating` 置 None，`cast`/`crew` 置 `[]`，`scraper_*`/`source_id`/`bangumi_id`/`javdb_id`/`scraper_raw`/`review_candidates`/`keywords`/`studios`/`tagline`/`status` 置 None，`pending_review` 置 0。
  2. `_decorate_local_episode_fields`（`:1064`）——`external_audio_tracks` 解析成 list；有集号时补 `episode_label`；`display_title` 缺失时用 `base - label` 拼；`title` 缺失时用 `clean_title`。
  3. `tags` 列表（`:1065-1066`），**顺序为 `SELECT tag FROM tags` 的自然顺序**（无 `ORDER BY`）。
  4. `cast` / `crew` JSON 解析；解析失败时 `cast` 会**按逗号 split** 成 `[{"name":..., "source":"legacy"}]`（`:1067-1075`）。`crew` 解析失败时同样 fallback（同一段循环）。
 5. `_attach_progress`：补 `playback_position` / `progress_percent`，并在 `played=1` 时补 `"watched"` tag。
  6. `javdb_thumbnails` / `scraper_raw` 解析（`:1077-1086`）。
  7. **`javdb_cache` 回填**（`:1087-1122`）：`code` 非空时查 `javdb_cache`，把缓存里**库中为空**的字段补上（`javdb_comments` → `overview`，`director`/`studio` → `crew`，`actress` → `cast`，等）。
- 金标：`detail_alpha.json`（含 `director`/`studio`/`javdb_comments` 三个**只由缓存回填产生**的键 → 详情响应字段集是**动态的**，最多 56 个键）、`detail_special.json`、`detail_missing.json`（`null`）。

### 2.6 `GET /api/progress/{movie_id}`

- 处理函数：`main.py:323-325` → `get_progress`
- 响应：`{"position": float, "played": bool, "progress_percent": float|int}`
  - 特殊集 → `{0, false, 0}`（`database.py:1377-1378`）
  - 无 `user_data` 行 → `{0, false, 0}`（`:1384-1385`）
  - `played=1` → `progress_percent` 恒为 `100`（`:1391`）
  - 否则 `position/total*100`，`total=0` → `0`（`:1390`）。**注意这里是 float，不是取整**（金标 `progress_beta.json`：`15.0`）。
- 错误分支：**没有 404**。movie 不存在时 `movie=None`，走到 `total=0`，返回 `{0,false,0}`（金标 `progress_missing.json`）。

### 2.7 `POST /api/progress/{movie_id}`

- 处理函数：`main.py:328-350`
- Body：`{"position": float, "duration": float|null, "stopped": bool, "snapshot": bool}`
  - `position`：`float(data.get("position") or 0)` —— `None`/`""`/`0` 都变 `0.0`
  - `duration`：**只有键存在**才 `float(...)`；`null` → `None`（`:331-332`）
  - `stopped`：`bool(data.get("stopped", False))`，**死参数**
  - `snapshot`：仅当 `result.ok and not result.played` 且 `position > 60` 时触发后台截图任务（`:336-343`）
- 响应：见 §0-Q2 的第 11 步（4 个键，`ignored` 只在特殊集出现）
- 错误分支：movie 不存在 → `{"ok": false, "error": "Movie not found"}` 但**HTTP 200**（`main.py:330-335` 不抛异常）。

### 2.8 `GET /api/recent-watched`

- 处理函数：`main.py:400-402`
- Query：`media_root=""`、`limit=200`、`offset=0`
- 响应：`{"movies": [...], "total": int}`，元素字段同 2.2（39 键），但**不含** `_` 前缀内部字段（`:660-664` 显式剔除）。
- `total` = 分页前的候选总数（`:654`）。
- `limit`/`offset` 被 `max(0, int(...))` 夹紧（`:655-656`）：负数变 0。
  - `limit=0` → 空数组但 `total` 正确（金标 `recent_zero_limit.json`）。
  - `limit=-5` → `max(0,-5)=0` → 空数组（**与 `/api/movies` 的负数 limit 语义不同！** 后者是 SQL 层宽松放行）。
- 排序：见 §3.4。
- 完整语义见 §3.4。

### 2.9 `GET /api/folder/specials` 与 `POST /api/folder/specials`

- 处理函数：`main.py:615-620`、`:623-630`
- 两者都先 `_require_enabled_media_root(media_root)`：
  - 空 `media_root` → 400 `{"detail": "media_root required"}`（`main.py:154-155`）
  - 未知库（且系统已有库）→ 404 `{"detail": "media_root not found"}`（`:163-169`）
  - 库被 `enabled=0` 禁用 → 400 `{"detail": "media_root disabled"}`（`:173-176`）
- `folder` 为空 → 400 `{"detail": "folder required"}`（`:616-617`）
- 响应：`{"show_specials": bool, "special_count": int, "movies": [Movie]}`
- POST 会先写 `folder_special_settings`（UPSERT，`database.py:1011-1018`），再返回同样的 GET 结果。
- 错误分支：除上面的 400/404 外无。

### 2.10 `POST /api/folder/watched`

- 处理函数：`main.py:600-610`
- Body：`{"folder": str, "media_root": str, "watched": bool}`
- `folder` 为空 → 400 `{"detail": "folder required"}`
- `media_root` 非空时走 `_require_enabled_media_root`
- 语义：`set_folder_tag(folder, "watched", watched, media_root)`（`database.py:1176-1213`）
  - 加：`INSERT OR IGNORE INTO tags SELECT id,?,datetime('now') FROM movies WHERE (folder_levels=? OR folder_levels LIKE ? ESCAPE '\') [AND media_root=?] AND COALESCE(content_role,'main')!='special'`
  - 删：`DELETE FROM tags WHERE tag=? AND movie_id IN (SELECT id FROM movies WHERE ...)`（同样带特殊集过滤）
  - **只动 `tags`，不动 `user_data`**（见 Q1）
- 响应：`{"ok": true}`

### 2.11 `GET/POST /api/library-settings`、`GET/POST /api/library-passwords`、`POST /api/library-verify`、`GET /api/setup/status`、`POST /api/setup/save`

见 §2.12 的字段表（`fetch`/`save` 语义）与 `fixtures/golden/catalog_queries/library_*.json`。
- `GET /api/library-settings` → 数组，每项 `{media_root, scraper, tmdb_key, password_hash, enabled}`，其中 `scraper` 经 `_valid_scraper()` 归一（`database.py:1298`；对 `"tmdb"` → `"tmdb_movie"`，未知/被禁 → 当前默认刮削器）。排序：**没有 `ORDER BY`**（`database.py:1293`），依赖表序。
- `GET /api/library-passwords` → `[{media_root}]`，**不含密码哈希**。
- `POST /api/library-verify` → `{"ok": bool}`；`verify_library_password_v2` 先查 `library_passwords`，空则回退 `library_settings.password_hash`，两处都没有 → `True`（`database.py:1443-1467`）。
- `GET /api/setup/status` → `{"needs_setup": not has_any_library_setting(), "roots": [str]}`（`main.py:233-235`）。
- `POST /api/setup/save` → 逐库 `save_library_settings`，然后 `asyncio.create_task(run_startup_scan())`，返回 `{"ok": true, "scan_started": true}`。

### 2.12 分类与标签

| 路由 | 处理函数 | 语义 |
|---|---|---|
| `GET /api/categories` | `main.py:825-827` | `SELECT * FROM categories ORDER BY created_at DESC`；`movie_ids` JSON 解析，失败 → `[]` |
| `POST /api/categories` | `:830-832` | `save_category`；`id` 缺省走 INSERT，`data["id"] = lastrowid` 后**原样回传输入** |
| `PUT /api/categories/{id}` | `:835-839` | 强制覆盖 `data["id"]=cat_id` 后走 `save_category` |
| `DELETE /api/categories/{id}` | `:841-845` | 删除；返回 `{"ok": true}` |
| `POST /api/movies/{id}/tags` | `:849-856` | `tag` 为空 → 400；`INSERT OR IGNORE`；返回 `{"ok": true}` |
| `DELETE /api/movies/{id}/tags/{tag}` | `:858-862` | 删除；返回 `{"ok": true}`。**注意 `tag` 走路径参数，`encodeURIComponent` 由前端负责**（`endpoints.ts:149-152`） |
| `DELETE /api/movies/{id}` | `:864-868` | `DELETE FROM movies WHERE id=?`；返回 `{"ok": true}` |
| `GET /api/review-queue` | `:872-876` | 见 §2.13 |
| `POST /api/review-queue/{id}/approve` | `:878-883` | `pending_review=0, review_candidates=NULL` |
| `POST /api/review-queue/clear` | `:885-890` | 全表清空（**没有 WHERE**） |

### 2.13 `GET /api/review-queue`

- Query：`limit=50`、`offset=0`
- 响应：`{"movies": [...], "total": int}`；`movies` 列是**独立于 `MOVIE_RESPONSE_COLUMNS` 的 30 列集合**（`database.py:1477-1484`），额外含 `pending_review`、`review_candidates`（解析成 JSON 对象）。
- **没有 `content_role` 过滤**（`database.py:1474,1486`），见 DIFF-019。
- 排序：`ORDER BY updated_at DESC`。

---

## 3. 内部逻辑

### 3.1 分支表

#### 3.1.1 `get_movies`（`database.py:282-367`）

| # | 条件 | 结果 | 出处 |
|---|---|---|---|
| 1 | 总是 | `WHERE COALESCE(content_role,'main') != 'special'` | `:287` |
| 2 | `tag` 非空 | 追加 tag 子查询 | `:289-291` |
| 3 | `folder` 非空 | 精确 + 前缀 LIKE（转义） | `:292-295` |
| 4 | `code` 非空 | 转义后 `%...%` | `:296-299` |
| 5 | `actress` 非空 | 同上 | `:300-303` |
| 6 | `staff` 非空 | 三列 OR | `:304-307` |
| 7 | `media_root` 非空 | 精确匹配 | `:308-310` |
| 8 | `category_id` 真值 + 分类存在 + ids 非空 | `id IN (...)` | `:311-319` |
| 9 | `sort` 在 map 中 | 对应 ORDER BY | `:338` |
| 10 | `sort` 不在 map 中 | `ORDER BY created_at DESC` | `:338` |
| 11 | `folder` 非空 **且** `sort=="created_desc"` | 用 `episode_order, created_at DESC` 覆盖 | `:339-340` |
| 12 | 结果非空 | 批量补 `tags` 与进度 | `:350-365` |

#### 3.1.2 `_attach_progress`（`:370-395`）

| 条件 | 结果 | 出处 |
|---|---|---|
| `movies` 为空 | 直接 return，不查库 | `:371-372` |
| `duration` 为真 且 `pos > duration` 且 `duration < 1000` | `duration *= 60` | `:387-388` |
| `duration > 0 and pos > 0` | `percent = clamp(round(pos/duration*100), 0, 100)` | `:390-391` |
| `row.played` 为真 且 `tags` 里没有 `watched` | 追加 `"watched"` | `:394-395` |

> `:391` 用的是 Python `round()`（banker's rounding）：`round(0.5)=0`、`round(1.5)=2`、`round(2.5)=2`。Rust 的 `f64::round()` 是"远离零"，**必须改成 `round_ties_even`**，否则差 1%。

#### 3.1.3 `get_recent_watched`（`:563-683`）—— 完整算法

```
输入：media_root, limit=200, offset=0

A. activity 集合（:545-560, :567-576）
   SELECT <MOVIE_RESPONSE_COLUMNS_M>,
          COALESCE(ud.playback_position_ticks,0) AS _playback_position_ticks,
          COALESCE(ud.played,0)                  AS _played,
          ud.last_played_date                    AS _last_played_date,
          CASE WHEN watched_tags.movie_id IS NULL THEN 0 ELSE 1 END AS _watched_tag,
          watched_tags.created_at                AS _watched_tag_created_at
   FROM movies m
   LEFT JOIN user_data ud ON ud.user_id=? AND ud.item_id=CAST(m.id AS TEXT)
   LEFT JOIN tags watched_tags ON watched_tags.movie_id=m.id AND watched_tags.tag='watched'
   WHERE COALESCE(m.content_role,'main') != 'special'
     AND (ud.playback_position_ticks>? OR ud.played=1 OR watched_tags.movie_id IS NOT NULL)
     AND MAX(COALESCE(ud.last_played_date,''), COALESCE(watched_tags.created_at,''))
         >= datetime('now','-14 days')
   [AND m.media_root=?]
   ORDER BY COALESCE(ud.last_played_date, watched_tags.created_at, m.updated_at) DESC

   参数顺序：[WEB_USER_ID, 60*10_000_000, (media_root)]
   注意：`>?` 是严格大于；`played=1` 与 `watched tag` 存在不要求 position。

B. 为每个"已完成"的 activity 行，展开同季兄弟（:578-608）
   完成的定义：_played=1 或 has watched tag 或 pos/duration >= 0.9（:494-499）
   季分组键（:521-533）：
     - 不是 tv 且无集号 → 不分组（None）
     - tmdb_id 与 tmdb_season 都有 → ("tmdb", media_root, str(tmdb_id), str(tmdb_season))
     - 否则 folder_levels 非空 → ("folder", media_root, folder_levels)
     - 否则 path 的父目录 → ("path", media_root, str(Path(path).parent))
   兄弟查询（:589-604）分别是：
     tmdb:   WHERE <MAIN> AND m.media_root=? AND m.tmdb_id=? AND m.tmdb_season=?
     folder: WHERE <MAIN> AND m.media_root=? AND m.folder_levels=?
     path:   WHERE <MAIN> AND m.media_root=? AND m.path LIKE ? ESCAPE '\'   （pattern = parent + '/%'）
   ★ 所有兄弟查询都不带 14 天窗口与 position 过滤，只带特殊集过滤。
   ★ 兄弟结果**不受 media_root 入参限制**，只受季分组键里的 media_root 限制（即始终是该剧自己的库）。

C. 候选池（:610-618）
   for each movie in movie_map:
     if _last_played_date 非空 and ticks > 60s and 未完成:
        candidates[id] = movie，排序日期 = _last_played_date
     if 季分组键存在: seasons[key].append(movie)

D. 季内"看下一集"（:620-643）
   ordered = 按 (_episode_order_value 为 None, 集号, path, id) 升序（:516-518）
   completed_indexes = 已完成的索引
   若没有已完成，或全部已完成 → 跳过该季
   latest = max(completed_indexes)
   next = 第一个 index > latest 且未完成的；若没有 → 第一个未完成的
   若还是没有 → 跳过
   latest_completed_date = 已完成行里 (_last_played_date or watched_tag.created_at or "") 的最大值
   把 next 加入候选池，排序日期 = max(next 的日期, latest_completed_date)

E. 排序与分页（:645-657）
   sorted(candidates, key=(_continue_sort_date, updated_at, id), reverse=True)
   total = len(candidates)
   paged = candidates[max(0,offset) : max(0,offset)+max(0,limit)]

F. 输出加工（:658-683）
   剔除所有 "_" 前缀键 → _decorate_local_episode_fields → 补 tags → _attach_progress
```

**recent-watched 的完整字段与排序（问题明确要求）：**

- 字段 = `MOVIE_RESPONSE_COLUMNS_M` 的 35 个列（去掉 `m.` 前缀，仍是同名 35 个）+ `episode_label`（有集号时）+ `tags` + `playback_position` + `progress_percent`，共 **39 个键**，与 `/api/movies` 完全一致（金标 `recent_first_3.json` 实测 39 键，且键集与 `movies_default.json` 相同）。
- **内部字段** `_playback_position_ticks` / `_played` / `_last_played_date` / `_watched_tag` / `_watched_tag_created_at` / `_continue_completed` / `_continue_sort_date` 全部剔除。
- 排序：`_continue_sort_date` 降序 → `updated_at` 降序 → `id` 降序。`_continue_sort_date` = `last_played_date` 或 `watched_tag.created_at` 或 `""`（`_continue_activity_date`，`:502-503`），"看下一集"场景被替换为 `max(next日期, 最近完成日期)`。
- SQL 层的 `ORDER BY`（`:558`）**不影响最终输出顺序**，因为 C 步用 dict 重新收集、E 步重新排序；但它决定了 `movie_map` 的迭代顺序，进而影响**季键集合**的枚举顺序（不影响结果，因为只用于 set）。

#### 3.1.4 `search_movies`（`:686-725`）

| 条件 | 结果 | 出处 |
|---|---|---|
| `field == "staff"` | 三列 OR | `:690-692` |
| 其他任何值 | 五列 OR | `:693-695` |
| `media_root` 非空 | 追加 | `:696-698` |
| 总是 | `ORDER BY updated_at DESC` | `:703` |

#### 3.1.5 `get_folder_specials`（`:1023-1053`）

见 Q3.3。

### 3.2 默认值与常量

| 常量 | 值 | 出处 | 是否内部策略 |
|---|---|---|---|
| `WEB_USER_ID` | `"web"` | `database.py:9` | 是（单用户） |
| `WATCHED_THRESHOLD` | `0.9` | `:10` | 是，**不可配置** |
| `CONTINUE_WATCHING_MIN_SECONDS` | `60` | `:11` | 是，**不可配置**（`main.py:23` 导入只用于 `snapshot` 判断） |
| `CONTINUE_WATCHING_MAX_AGE_DAYS` | `14` | `:12` | 是，**不可配置** |
| `CONTENT_ROLE_MAIN` / `_SPECIAL` | `"main"` / `"special"` | `:13-14` | 是 |
| ticks/秒 | `10_000_000` | `:385,565,1347` 等 | 是（.NET TimeSpan ticks） |
| `get_movies` 默认 `limit` | `50` | `main.py:301` | 否（API 参数） |
| `search` 默认 `limit` | `100` | `main.py:294` | 否 |
| `recent-watched` 默认 `limit` | `200` | `main.py:401` | 否 |
| `review-queue` 默认 `limit` | `50` | `main.py:872` | 否 |
| `extra` 分页上限 | **无** | — | 没有上限，`limit=10^9` 会被直接拼进 SQL |

### 3.3 排序与分页语义

见 Q3.5、Q3.6。

### 3.4 空值处理

| 值 | 语义 | 出处 |
|---|---|---|
| `title = NULL` | 列表里 `title` 可能为 NULL；`_decorate_local_episode_fields` 会用 `clean_title` 回填（`:483-484`） | 金标 `movies_*` 里 `GAMMA-003` 的 `title=null` |
| `title = ''` | **不会**被 COALESCE 跳过；在 `name` 排序里当空串处理 | `:335` |
| `display_title = NULL` | 拼成 `base - label` 或 `base` | `:480-482` |
| `clean_title = ''` | 经 `.strip()` 后为空 → 视为不可用 | `:476` |
| `folder_levels = ''` / `NULL` | 目录树中整行忽略；`else 'folder:'` 身份段为空串 | `:800-802`、`:55` |
| `folder_levels = NULL` | `_folder_descendant_like` 无影响 | |
| `external_audio_tracks` 非法 JSON | 返回 `[]` | `_decode_json_list:408-417` |
| `cast`/`crew` 非法 JSON | `cast`/`crew` 都按逗号 split 成 legacy 结构（详情）；列表接口**不解析**，原样返回字符串 | `:1067-1075` vs `:342-347` |
| `duration = 0` / `NULL` | `save_progress` 退回 `movie.duration`；`get_progress` 的 `total=0` → `percent=0` | `:1341`、`:1390` |
| `media_root = ''` | `get_media_roots` 排除（`:1227`）；`/api/media-roots` 的匹配因此拿不到 | |
| `limit = 0` | `get_movies` 返回 0 行；`get_recent_watched` 返回 0 行（两者都如此，但机制不同） | 金标 |
| `limit < 0` | `get_movies` 返回全部；`get_recent_watched` 返回 0 行 | 金标 `movies_negative_limit` / `recent_negative_limit` |
| `offset < 0` | `get_movies` 当作 0；`get_recent_watched` 夹紧到 0 | 金标 |
| `q = ''` | 路由层返回空；函数层不过滤 | `main.py:295` / 金标 `search_empty_q` |
| `tag = ''` | 不加条件 | `:289` |
| `category_id = 0` | 不加条件 | `:311` |

### 3.5 时间与时区

| 项 | 实现 | 出处 |
|---|---|---|
| **写入时间戳** | 全部用 SQLite `datetime('now')`（**UTC**，格式 `YYYY-MM-DD HH:MM:SS`） | `database.py:1164,1283` 等；`migrations.py:24,127` 的 DEFAULT |
| **`created_at` 的来源** | 扫描时取**文件夹 mtime**，经 Python `datetime.fromtimestamp()` 转成**进程本地时区**，再 `strftime("%Y-%m-%d %H:%M:%S")` | `scanner.py:178-181` |
| 容器内时区 | 镜像未设置 `TZ`，`/etc/localtime` 通常是 UTC，所以 `fromtimestamp` 结果与 `datetime('now')` 同为零偏移 | 实测：`TZ=UTC` 下 `fromtimestamp(1700000000)` → `2023-11-14 22:13:20`；`TZ=Asia/Shanghai` → `2023-11-15 06:13:20`（见 §8 证据 E-4） |
| **`created_at` 与 `datetime('now')` 的时区一致性** | **只在 UTC 环境下一致**。若宿主机时区非 UTC，`created_at` 会比 `updated_at` 偏移，`ORDER BY created_at` 的"最近添加"语义就偏了 | 同上 |
| **`MAX()` 比较** | 字符串比较，依赖**固定宽度格式**（`YYYY-MM-DD HH:MM:SS`）。任何变长格式会破坏 `_created_max` 的冒泡 | `database.py:829-832` |
| **`datetime('now','-14 days')`** | SQLite 内部按 UTC 计算，与 `last_played_date` 同为零偏移 | `:571`（字符串直接拼进 SQL，不是参数） |

**Rust 必须复现的时区行为**：`created_at` 用**进程本地时区**格式化（不是强制 UTC）。`05-data-compat.md` §1 的表述"本地时间格式化结果（容器内通常是 UTC）"准确。Rust 用 `chrono::Local` 才能在非 UTC 宿主机上逐字节一致；用 `Utc` 会在跨时区部署时产生不同的 `created_at`。

### 3.6 并发

- `get_db_pool`（`:72-81`）：**全进程一个 aiosqlite 连接**，`row_factory=Row`，`PRAGMA journal_mode=WAL`、`foreign_keys=ON`、`busy_timeout=5000`。所有查询共享它（F-01 的根因）。
- 读函数**不加锁、不开显式事务**。写函数直接 `commit()`，会把同连接上其他协程未提交的语句一起提交（F-01）。
- `save_progress` 是"读 + 写"两步：先 `get_movie_detail`（`:1318`），再 UPSERT（`:1348`）。**没有事务包裹**，两个请求并发时后写者覆盖先写者（last-write-wins），但 `played` 用 `CASE` 保护不会被回退。

---

## 4. 数据读写

### 4.1 读取的表与列

| 查询 | 表 | 列 |
|---|---|---|
| `get_movies` / `search_movies` / `get_recent_watched` / `get_folder_specials` | `movies` | `MOVIE_RESPONSE_COLUMNS` 的 35 列（`database.py:18-24`），**不含** `fanart_local`/`javdb_url`/`javdb_thumbnails`/`local_metadata`/`scraper_source`/`source_id`/`bangumi_id`/`javdb_id`/`scraper_raw`/`pending_review`/`review_candidates`/`keywords`/`studios`/`tagline`/`status` |
| 同上 | `tags` | `movie_id`, `tag`（列表补 tag）、`created_at`（继续观看） |
| 同上 | `user_data` | `item_id`, `playback_position_ticks`, `played`, `last_played_date`（**不读** `is_favorite`、`play_count`、`updated_at`） |
| `get_movie_detail` | `movies` | **全部 50 列**（`SELECT *`） |
| `get_movie_detail` | `tags` | `tag` |
| `get_movie_detail` | `user_data` | 同 `_attach_progress` |
| `get_movie_detail` | `javdb_cache` | `data`（按 `code`） |
| `get_folder_tree_from_db` | `movies` | `folder_levels`, `cover_local`, `cover_remote`, `created_at`, `release_date`, `media_root`, `fanart_local`, `tmdb_id`, `tmdb_type`, `id`, `content_role`, 以及 expr 用的 `tmdb_episode`/`episode_number`/`source_id`/`scraper_source`/`bangumi_id`/`tmdb_season` |
| `get_folder_tree_from_db` | `tags` / `user_data` | `movie_id`/`tag`、`item_id`/`played`（`watched_count` 子查询） |
| `get_folder_tree_from_db` | `folder_special_settings` | `media_root`, `folder_levels`, `show_specials` |
| `get_media_roots` | `movies` | `media_root`, expr 列 |
| `get_library_settings` / `get_all_library_settings` | `library_settings` | `*` |
| `get_library_passwords` | `library_passwords` | `media_root` |
| `get_categories` | `categories` | `*` |
| `get_review_queue` | `movies` | 30 列（`:1477-1484`） |

**SQL 原文（关键查询，全部原样）：**

```sql
-- get_movies: count（database.py:322）
SELECT COUNT(*) FROM movies WHERE COALESCE(content_role, 'main') != 'special' [AND ...]

-- get_movies: page（:343）
SELECT <35 列> FROM movies WHERE COALESCE(content_role, 'main') != 'special' [AND ...] <ORDER BY> LIMIT ? OFFSET ?

-- get_movies: tags（:353-356）
SELECT movie_id, tag FROM tags WHERE movie_id IN (?,?,...)

-- _attach_progress（:376-381）
SELECT item_id, playback_position_ticks, played
FROM user_data
WHERE user_id=? AND item_id IN (?,?,...)

-- search_movies（:699, :702-705）
SELECT COUNT(*) FROM movies WHERE COALESCE(content_role, 'main') != 'special' AND (...)
SELECT <35 列> FROM movies WHERE ... ORDER BY updated_at DESC LIMIT ? OFFSET ?

-- get_recent_watched（:546-558）见 3.1.3 A

-- get_folder_tree_from_db（:782-793）见 Q3.2

-- get_folder_tree_from_db: specials（:870-875）见 Q3.3

-- get_folder_tree_from_db: settings（:890-893）
SELECT media_root, folder_levels, show_specials FROM folder_special_settings [WHERE media_root = ?]

-- get_folder_tree_from_db: titles（:942-957）
SELECT folder_levels, title FROM movies
WHERE [media_root=? AND] title IS NOT NULL AND title != '' AND title != code
  AND COALESCE(content_role, 'main') != 'special'
  AND (tmdb_episode IS NULL OR episode_title IS NULL OR title != episode_title)
ORDER BY folder_levels

-- get_folder_specials（:1025-1028, :1031-1042）
SELECT show_specials FROM folder_special_settings WHERE media_root=? AND folder_levels=?
SELECT COUNT(*) FROM movies WHERE media_root=? AND COALESCE(content_role, 'main') = 'special'
  AND (special_parent_levels=? OR special_parent_levels LIKE ? ESCAPE '\')
SELECT <35 列> FROM movies WHERE ... ORDER BY folder_levels ASC, COALESCE(clean_title, title, code) ASC, path ASC

-- get_media_roots（:1226-1229）
SELECT media_root, <expr> as cnt FROM movies
WHERE media_root != '' AND COALESCE(content_role, 'main') != 'special'
GROUP BY media_root

-- get_review_queue（:1474, :1485-1489）
SELECT COUNT(*) FROM movies WHERE pending_review=1
SELECT <30 列> FROM movies WHERE pending_review=1 ORDER BY updated_at DESC LIMIT ? OFFSET ?
```

### 4.2 写入（与收藏/已看相关的部分）

| 写操作 | SQL 原文 | 出处 |
|---|---|---|
| 加 tag | `INSERT OR IGNORE INTO tags (movie_id, tag, created_at) VALUES (?,?,datetime('now'))` | `:1163-1166` |
| 删 tag | `DELETE FROM tags WHERE movie_id=? AND tag=?` | `:1172` |
| 文件夹加 tag | `INSERT OR IGNORE INTO tags (movie_id, tag, created_at) SELECT id, ?, datetime('now') FROM movies WHERE (folder_levels = ? OR folder_levels LIKE ? ESCAPE '\') [AND media_root = ?] AND COALESCE(content_role, 'main') != 'special'` | `:1181-1187`、`:1198-1204` |
| 文件夹删 tag | `DELETE FROM tags WHERE tag = ? AND movie_id IN (SELECT id FROM movies WHERE (folder_levels = ? OR folder_levels LIKE ? ESCAPE '\') [AND media_root = ?] AND COALESCE(content_role, 'main') != 'special')` | `:1189-1195`、`:1206-1212` |
| 进度 UPSERT | 见 §0-Q2 第 9 步 | `:1348-1361` |
| 特殊集清进度 | `UPDATE user_data SET playback_position_ticks=0, play_count=0, played=0, last_played_date=NULL, updated_at=datetime('now') WHERE user_id=? AND item_id=?` | `:1322-1331` |
| 播放即已看补 tag | `INSERT OR IGNORE INTO tags (movie_id, tag, created_at) VALUES (?, 'watched', datetime('now'))` | `:1364-1366` |
| 目录可见性 UPSERT | `INSERT INTO folder_special_settings (media_root, folder_levels, show_specials, updated_at) VALUES (?,?,?,datetime('now')) ON CONFLICT(media_root, folder_levels) DO UPDATE SET show_specials=excluded.show_specials, updated_at=datetime('now')` | `:1012-1017` |

### 4.3 storaged 命令草案（归属修正）

> 本节修正 03-contracts §4.2 的悬案。**Q1 的结论使"收藏/已看归 user-state"的假设不成立**：收藏 100% 属于 catalog；已看横跨 catalog（tags）与 user-state（user_data）。

| 命令 | 所有者 | Python 来源 | 租约 | 说明 |
|---|---|---|---|---|
| `catalog.tags.add {movie_id, tag}` | **catalog** | `add_tag`（`database.py:1161-1167`） | 否 | `INSERT OR IGNORE`，重复调用幂等 |
| `catalog.tags.remove {movie_id, tag}` | **catalog** | `remove_tag`（`:1170-1173`） | 否 | **不联动** `user_data.played` |
| `catalog.folder.set_watched {folder_levels, media_root, add}` | **catalog** | `set_folder_tag`（`:1176-1213`） | 是（跨行写） | 只动 `tags`；带特殊集过滤 |
| `user_state.save_progress {movie_id, position, duration?, stopped?}` | **user-state** | `save_progress`（`:1316-1371`） | 否 | **必须同时写 `user_data` 与 `tags('watched')`**：跨两个列组，不能简单归给单方 |
| `catalog.folder_specials.set {media_root, folder_levels, show_specials}` | catalog | `set_folder_specials_visibility`（`:1009-1020`） | 否 | |

**跨列组问题（需要 CCR）**：`user_state.save_progress` 要写 `tags` 表，而 `tags.add/remove` 的所有者是 catalog。三种可行解，交由契约负责人定：
1. 允许 `user_state` 拥有 `tags.tag='watched'` 这一"值域切片"的写权限（命令 `user_state.mark_watched`）。
2. `save_progress` 拆成两条命令，由 user-state 在 `played=1` 时额外调 `catalog.tags.add`（跨模块调用，需要 catalog 在线）。
3. storaged 内部把 `save_progress` 实现为"复合命令"，在**同一个事务**里写两张表，所有者标为 `user-state + catalog` 共享。

**本卡推荐第 3 种**：它保持 Python 的原子性（`:1348-1367` 是一次 `commit()`），并且不要求 catalog 在线。已登记为 CCR 提案（见 §6 的 C-1）。

---

## 5. 边界与异常

| 场景 | 行为 | 出处 |
|---|---|---|
| 数据库文件不存在 | `init_db()` 会先建表，查询返回空集合 | `migrations.py:18-233` |
| `data_dir` 不存在 | `get_db_pool` 先 `mkdir(parents=True)` | `database.py:75` |
| 表不存在 | `init_db` 建好；`_is_expected_migration_error` 容忍 `no such table: movies/tags/scraper_plugins` | `migrations.py:6-15` |
| `javdb_cache` 数据非法 JSON | 静默跳过缓存回填 | `database.py:1121-1122` |
| `categories.movie_ids` 非法 JSON | `get_categories` → `[]`；`get_movies` 会**抛异常**（未捕获 `json.loads`） | `:1133-1136` vs `:315` |
| `tags` 表里有孤儿 `movie_id` | 不会出现（`ON DELETE CASCADE`），但**没有 `PRAGMA foreign_keys` 时**不会级联；连接里有 `PRAGMA foreign_keys=ON`（`:79`），所以会级联 | `migrations.py:159` + `database.py:79` |
| `PRAGMA foreign_keys` 与 `delete_movie` | `delete_movie` 只 `DELETE FROM movies`，`tags` 由级联删除；**`user_data` 没有外键，会留孤儿** | `:1216-1219`、CLAUDE.md 已记载 |
| `media_root` 未知/禁用 | 400 / 404，见 §2.9 | `main.py:153-176` |
| `folder` 为空 | 400 | `main.py:616,601,570` 等 |
| movie 不存在 | `/api/detail` 404；`/api/progress` GET/POST 返回 200 + 零值 | `main.py:318`；`database.py:1377-1385` |
| `limit`/`offset` 为负数 | 见 §3.4 | |
| `category_id` 指向不存在/空分类 | 静默全量返回 | `:312-319` |
| 特殊集被播放 | 清空进度、不建行、不写 tag | `:1321-1340` |
| 特殊集被加 favorite | 可以加（`add_tag` 不做特殊集检查），但**永远不出现在收藏列表**（`MAIN_CONTENT_WHERE`） | `:1161-1167` vs `:287`；金标 `movies_tag_favorite` = 2（不含特殊集） |
| 跨时区部署 | `created_at` 偏移，`ORDER BY created_at` 语义漂移 | §3.5 |

---

## 6. 可疑行为（是否改动由总协调决定，先登记为 DIFF"待批准"）

| # | 现象 | 证据 | 建议 | DIFF 编号 |
|---|---|---|---|---|
| 1 | `user_data.is_favorite` 是死列：建表有、`save_progress` 恒写 0、无人读 | `migrations.py:224`；`database.py:1349,1359` | 保持写 0、永不读；不删列（05 硬约束） | DIFF-017 |
| 2 | 收藏与已看的"用户可见语义"分裂在 `tags` 与 `user_data.played` 两处，后者不可撤销，导致"取消已看"无效 | `database.py:394-395`、`:1354`、`:1362-1366`；实测 E-1/E-2 | 保持 Python 行为（Rust 只做 OR 读取）；是否提供真正的"取消已看"由 OPEN 决定 | DIFF-018 |
| 3 | `/api/review-queue` 的 `WHERE pending_review=1` 没有 `content_role` 过滤，特殊集可能出现在待审队列 | `database.py:1474,1486`；`scanner.py:731,1145` 的 UPDATE 也没有过滤，实测 E-5 | Rust 加 `COALESCE(content_role,'main') != 'special'` 并在 approve 时同样跳过特殊集 | DIFF-019 |
| 4 | `main.py:956/962/969` 的 `/api/folder-backdrops` 查询没有特殊集过滤，一个只有特殊集的目录（如 `Show/sp`）会命中特殊集的 `tmdb_id` | `main.py:956-971`；实测 E-6 命中 `tmdb_id=999`（特殊集） | Rust 加过滤 | DIFF-020 |
| 5 | `get_folder_tree_from_db(media_root="")` 会把不同媒体库的同名 `folder_levels` 合并，`media_root` 取 `MAX()`，父子节点可能标不同库 | `database.py:783-791`；金标 `folder_tree_all.json`（`Show/S01.media_root=/media/library2`，父节点是 `/media/library`） | Rust 按 `(media_root, folder_levels)` 分组，或把 `media_root` 加进键 | DIFF-021 |
| 6 | `random_cover` 用 `random.choice`，同一数据两次请求结果不同 | `database.py:927` | **不是缺陷**，但金标必须固定种子 | DIFF-012（已批准，非确定字段归一化） |
| 7 | `save_progress` 的 `stopped` 参数完全未使用 | `database.py:1316` 起全函数无引用；`main.py:334` 只透传 | Rust 保留参数但不使用，或登记为可移除 | DIFF-022 |
| 8 | `_attach_progress` 用 Python `round()`（banker's rounding），Rust 默认 `round()` 是 away-from-zero | `database.py:391`（另一处 `:918`） | Rust 用 `f64::round_ties_even()` | DIFF-023 |
| 9 | `get_movies` 对 `limit < 0` 返回全部、对 `offset < 0` 当 0；`get_recent_watched` 则把负数夹到 0 | `database.py:343,655-656`；金标 `movies_negative_limit` / `recent_negative_limit` | Rust 复现（SQLite 宽松语义） | DIFF-024 |
| 10 | `category_id` 指向不存在或空分类时静默返回**全部**电影，等于过滤器失效 | `database.py:311-319`；金标 `movies_category_missing`/`movies_category_empty_ids` = 20 行 | Rust 复现（不加条件）；是否改为返回空由 OPEN 决定 | DIFF-025 |
| 11 | `search_movies("")` 返回全部，但路由层 `/api/search?q=` 提前返回空数组 —— 函数层与路由层语义不一致 | `main.py:295-296` vs `database.py:686-725` | Rust 在 catalog 模块层保留"空 q → 空结果"的路由行为，函数层照抄 | DIFF-026 |
| 12 | `get_movie_detail` 的响应字段集是**动态的**：命中 `javdb_cache` 时会多出 `director`/`studio`/`javdb_comments` 等键 | `database.py:1094-1120`；金标 `detail_alpha.json` 56 键 vs `detail_special.json` 53 键 | Rust 用 `#[serde(skip_serializing_if = "Option::is_none")]` 复现，不能固定 DTO | DIFF-027 |
| 13 | `get_recent_watched` 的季兄弟查询不带 14 天窗口，可能把 15 天前看过的季度重新拉活"下一集" | `database.py:589-608` 与 `:571` 的对比；单测 `test_completed_episode_older_than_fourteen_days_does_not_return_next_episode` 保护了主行、但没有保护兄弟行 | Rust 复现；是否收紧由 OPEN 决定 | DIFF-028 |
| 14 | `tags` 表无 `ORDER BY` 读取，`tags` 数组顺序依赖表内物理顺序 | `database.py:353-356,997-1005,1065-1066` | 金标比较 `tags` 时应按集合；或 Rust 排序后返回（需 DIFF） | DIFF-029 |
| 15 | `get_all_library_settings` 无 `ORDER BY`，返回顺序依赖表序 | `database.py:1293` | 金标按 `media_root` 对齐比较 | DIFF-029（同上） |
| 16 | 文件夹级封面/背景/编辑误伤特殊集：三处 UPDATE 都按 `folder_levels` 全量更新，没有 `content_role` 过滤 | `scanner.py:1535`（backdrop）、`:1722`（cover）、`:1751`（edit）；见 §6.5.3 | Rust 三处都加 `COALESCE(content_role,'main') != 'special'`；`delete_folder_movies:1766` 保持不过滤 | DIFF-030 |

---

## 6.5 特殊集过滤逐条核对（05-data-compat §1 要求：所有列表查询都带 `COALESCE(content_role,'main') != 'special'`）

逐个列出了 `database.py` 里全部 21 处 `FROM movies` 语句（含 `SELECT ... FROM movies` 与 `INSERT/DELETE ... SELECT ... FROM movies`），以及 `main.py` / `scanner.py` / `tmdb.py` 中与 catalog 读取相关的查询。"✅"= 带过滤；"➖"= 按主键/`path` 取单行，不构成列表，无需过滤；"❌"= 缺失（已登记 DIFF）。

### 6.5.1 `database.py`（本卡主范围）

| 行 | 函数 | 查询 | 过滤 | 说明 |
|---|---|---|---|---|
| `:184` | `upsert_movie` | `SELECT id FROM movies WHERE path=?` | ➖ | 主键级 upsert 探测 |
| `:322` | `get_movies` | `SELECT COUNT(*)` | ✅ | `where` 以 `MAIN_CONTENT_WHERE` 起手（`:287`） |
| `:343` | `get_movies` | `SELECT <35 列>` | ✅ | 同上 |
| `:552` | `_fetch_continue_rows` | `FROM movies m LEFT JOIN ...` | ✅ | `where` 由调用方传入，两个调用点都用 `MAIN_CONTENT_WHERE_M`（`:569,593,597,601`） |
| `:699` | `search_movies` | `SELECT COUNT(*)` | ✅ | `:691/:694` |
| `:703` | `search_movies` | `SELECT <35 列>` | ✅ | 同上 |
| `:791` | `get_folder_tree_from_db` | 主聚合 `FROM movies{where} GROUP BY` | ✅ | `:776` |
| `:872` | `get_folder_tree_from_db` | 特殊集计数 | ✅（语义相反） | `:863` 用 `= 'special'`，本就是专用查询 |
| `:943` | `get_folder_tree_from_db` | `media_root` 版 `display_title` | ✅ | `:945` |
| `:952` | `get_folder_tree_from_db` | 全库版 `display_title` | ✅ | `:954` |
| `:1036` | `get_folder_specials` | `COUNT(*)` | ✅（语义相反） | `:1032` 用 `= 'special'` |
| `:1041` | `get_folder_specials` | `SELECT <35 列>` | ✅（语义相反） | 同上 |
| `:1058` | `get_movie_detail` | `SELECT * WHERE id=?` | ➖ | 单行；特殊集走 `_decorate_special_movie_fields` 清洗（`:1063`），**详情页必须能打开特殊集** |
| `:1183` | `set_folder_tag`（带 media_root） | `SELECT id ... FROM movies` 插 tag | ✅ | `:1185` |
| `:1191` | `set_folder_tag`（带 media_root） | `SELECT id ...` 删 tag | ✅ | `:1192` |
| `:1200` | `set_folder_tag`（无 media_root） | `SELECT id ...` 插 tag | ✅ | `:1202` |
| `:1208` | `set_folder_tag`（无 media_root） | `SELECT id ...` 删 tag | ✅ | `:1209` |
| `:1218` | `delete_movie` | `DELETE FROM movies WHERE id=?` | ➖ | 单行删除（用户显式操作） |
| `:1226` | `get_media_roots` | `SELECT media_root, <expr>` | ✅ | `:1227` |
| `:1474` | `get_review_queue` | `SELECT COUNT(*) WHERE pending_review=1` | ❌ | **DIFF-019** |
| `:1486` | `get_review_queue` | `SELECT <30 列> WHERE pending_review=1` | ❌ | **DIFF-019** |

### 6.5.2 `main.py`（catalog 读路径）

| 行 | 路由 | 过滤 | 说明 |
|---|---|---|---|
| `:956` | `GET /api/folder-backdrops` | ❌ | 精确 `folder_levels` + `tmdb_id IS NOT NULL`，**DIFF-020** |
| `:962` | `GET /api/folder-backdrops` | ❌ | 前缀 `LIKE ?`，**DIFF-020** |
| `:969` | `GET /api/folder-backdrops` | ❌ | `[tmdbid=]` 兜底，**DIFF-020** |
| `:716` | `POST /api/movies/{id}/cover` | ➖ | `UPDATE ... WHERE id=?` |
| `:730` | 同上 | ➖ | `UPDATE ... WHERE id=?` |
| `:757` | `PUT /api/movies/{id}` | ➖ | `UPDATE ... WHERE id=?` |
| `:83` | `run_startup_scan` | ➖ | `DELETE FROM movies WHERE media_root=''`（DIFF-009 已登记） |

### 6.5.3 `scanner.py` / `tmdb.py`（meta 范围，仅供交叉核对）

| 行 | 函数 | 过滤 | 说明 |
|---|---|---|---|
| `scanner.py:424,431` | `_apply_scraped_data` | ✅ | `:426,433` |
| `scanner.py:445,454` | `_apply_scraped_data` 季封面 | ✅ | `:449,458` |
| `scanner.py:465,472` | `_apply_scraped_data` 清 cover | ✅ | `:467,474` |
| `scanner.py:485,492` | `_apply_scraped_data` 写 cover | ✅ | `:487,494` |
| `scanner.py:523` | 待刮削候选 | ✅ | |
| `scanner.py:731` | `scrape_for_library` 打 `pending_review` | ❌ | 按 `folder_levels` 全量 UPDATE，会打到特殊集 → 与 `:1474` 组合造成 DIFF-019 |
| `scanner.py:865` | `cleanup_deleted_files` 取 `id, path` | ➖ | 清理必须能看到特殊集行（否则永远删不掉） |
| `scanner.py:902` | `cleanup_deleted_files` 删除 | ➖ | 按 id |
| `scanner.py:992` | `clear_library_scraped_data` | ✅ | `:999` |
| `scanner.py:1024,1203` | 单行读取 | ➖ | `WHERE id=?` |
| `scanner.py:1145` | `rescrape_movie` 打 `pending_review` | ❌ | 同 `:731` |
| `scanner.py:1307,1320` | 兄弟子目录传播 | ✅ | `:1309,1322` |
| `scanner.py:1383,1394,1405,1438` | 文件夹重新刮削 | ✅ | `:1386,1397,1409,1441` |
| `scanner.py:1535` | `change_folder_backdrop` | ❌ | 按 `folder_levels` 全量 UPDATE，会改到特殊集封面 → 应登记（**DIFF-B6-13**） |
| `scanner.py:1591,1616` | `search_for_scrape` | ✅ | |
| `scanner.py:1722` | `change_folder_cover` | ❌ | 同 `:1535` → **DIFF-B6-13** |
| `scanner.py:1751` | `edit_folder_movies` | ❌ | 同 `:1535` → **DIFF-B6-13** |
| `scanner.py:1766,1771` | `delete_folder_movies` | ❌ | 全量删，含特殊集；**这是用户显式删目录**，删除特殊集是正确的，不算缺陷（备注） |
| `tmdb.py:567,669,707,722,742,786` | 季集匹配 | ✅ | 全部带 |

**统计（按上表实际行数，脚本核对）**：

| 分区 | 行数 | ✅ 过滤 | ➖ 单行/主键 | ❌ 缺失 |
|---|---|---|---|---|
| `database.py`（6.5.1） | 21 | 16（13 排除 + 3 反向） | 3 | **2**（`get_review_queue` 的 COUNT 与 SELECT） |
| `main.py`（6.5.2） | 7 | 0 | 4 | **3**（`/api/folder-backdrops` 三段） |
| `scanner.py` / `tmdb.py`（6.5.3） | 18 | 9 | 3 | **6**（含 `delete_folder_movies:1766` 这一处「按设计不过滤」） |

`scanner.py` 的 6 处缺失拆开看：

- `:731`、`:1145`（`pending_review` 打标）→ 与 `get_review_queue` 组合造成 **DIFF-019**；
- `:1535`、`:1722`、`:1751`（`change_folder_backdrop` / `change_folder_cover` / `edit_folder_movies`）→ **DIFF-030**；
- `:1766`（`delete_folder_movies`）→ **不算缺陷**：用户显式删除整个目录时，特殊集也应一起删除（这处计入 6，但归为「按设计」）。

因此 `scanner.py` 真正需要修的只有 5 处（`:731`、`:1145`、`:1535`、`:1722`、`:1751`）。

**结论：`database.py` 本卡的 2 处缺失 = `get_review_queue`（DIFF-019）；catalog 读路径另有 3 处 = `/api/folder-backdrops`（DIFF-020）；catalog 写路径另有 3 处 = 文件夹级封面/背景/编辑（DIFF-030）。**

---

## 7. 金标说明

### 7.1 输入集合

**金标数据库**：`fixtures/golden/catalog_queries/catalog_queries.db`（152 KB）

- `movies` 23 行（20 主内容 + 3 特殊集；`/media/library` 20、`/media/library2` 2、`media_root=''` 1），覆盖：单集电影、两季剧集（同 `tmdb_id`）、无季号剧集、`episode_number` 触发的剧集、`folder:`/`source:`/`bangumi:` 三种身份段、嵌套特殊集（两种 `special_parent_levels` 深度）、跨媒体库（`/media/library` + `/media/library2`）、`LIKE` 元字符（`%`/`_`/`\`）、前缀共享目录（`Likeness` vs `Likeness_Extra`）、`folder_levels=''`、`media_root=''`。
- `tags` 8 行：`favorite` ×3（含 1 条打在特殊集上，用于验证过滤）、`watched` ×4、`want_to_watch` ×1。
- `user_data` 4 行：`played=1 + ticks=0`（真实生产形态）、`ticks = duration*0.9 + played=0`（阈值边界）、特殊集非零进度（验证读取侧忽略）、`is_favorite=1 但无 favorite tag`（验证 `is_favorite` 死列）。
- `folder_special_settings` 2 行（`Show` 可见、`Likeness` 不可见）。
- `categories` 2 行（非空含特殊集 id、空数组）。
- `library_settings` 2 行（`scraper='auto'` 与 `'tmdb'`→归一为 `'tmdb_movie'`）、`library_passwords` 1 行、`javdb_cache` 1 行、`pending_review=1` 1 行。

**选取理由**：每条夹具都对应 §3 分支表里的一个分支，或 §6 里的一条可疑行为。没有"为凑数"的样本。

**两份会改库的矩阵**（在数据库副本上执行，不污染主金标库）：

- `recent_watched_matrix`：19 个相对时间用例（1/13/15 天、恰好 60 秒、played、watched tag、阈值边界、小时单位、4 种季分组、特殊集）。
- `save_progress_matrix`：12 个边界用例 + 5 步 `play_count` 递进 + `last_played_date` 规则。

### 7.2 输出格式

88 个 JSON，每个一个查询/矩阵：

| 分组 | 文件 |
|---|---|
| `get_movies`（37） | `movies_default`、`movies_first_page`、`movies_second_page`、`movies_offset_past_end`、`movies_limit_zero`、`movies_negative_limit`、`movies_negative_offset`、`movies_created_asc`、`movies_release_date_desc`、`movies_release_date_asc`、`movies_name`、`movies_unknown_sort`、`movies_sort_empty`、`movies_folder_exact`、`movies_folder_descendant`、`movies_folder_no_match`、`movies_folder_likeness`、`movies_folder_likeness_underscore`、`movies_folder_like_percent`、`movies_folder_root_empty`、`movies_tag_favorite`、`movies_tag_watched`、`movies_tag_missing`、`movies_code_like`、`movies_code_percent`、`movies_code_underscore`、`movies_code_backslash`、`movies_actress_like`、`movies_actress_underscore`、`movies_staff_like`、`movies_staff_backslash`、`movies_media_root_other`、`movies_category_with_ids`、`movies_category_empty_ids`、`movies_category_missing`、`movies_multi_filter`、`movies_default` 的 `total` |
| `search_movies`（10） | `search_default`、`search_staff`、`search_no_match`、`search_percent`、`search_underscore`、`search_backslash`、`search_media_root`、`search_paging`、`search_empty_q`、`search_field_ignored` |
| `get_recent_watched`（5） | `recent_default`、`recent_other_root`、`recent_limit_1`、`recent_offset_1`、`recent_limit_zero` |
| `folder tree`（4） | `folder_tree_all`、`folder_tree_root`、`folder_tree_other`、`folder_tree_missing_root` |
| 特殊集（7） | `specials_show_visible`、`specials_show_include`、`specials_likeness_hidden`、`specials_s01`、`specials_no_such_folder`、`specials_other_root`、`specials_prefix_escape` |
| 详情 / 进度（8） | `detail_alpha`、`detail_special`、`detail_missing`、`progress_alpha`、`progress_beta`、`progress_special`、`progress_missing` |
| 分类 / 库（9） | `categories`、`media_roots`、`library_passwords`、`library_settings_all`、`library_settings_media_root`、`library_settings_other`、`library_settings_missing`、`library_settings_empty`、`has_any_library_setting` |
| 审核（1） | `review_queue` |
| 纯函数 / 常量（6） | `expr_display_media_count`、`expr_main_content_where`、`like_escape`、`file_title_from_path`、`episode_label`、`decode_json_list` |
| 矩阵（2） | `recent_watched_matrix`、`save_progress_matrix` |
| schema（1） | `schema`（`sqlite_master` 全量 + 每张表的 `PRAGMA table_info`） |

**统一格式**：`{"movies": [...], "total": int}`（分页类）、数组（树/分类/库）、`{dataset_name: payload}`（矩阵）、标量/字符串映射（纯函数）。所有 JSON 用 `sort_keys=True, indent=2, ensure_ascii=False` 输出。

**时间戳归一化**：所有落在 `[now-60d, now+60d]` 内的绝对时间戳被替换为相对标记 `<now>` / `<now-15d>` / `<now+3h>` 等（`tools/golden/catalog_queries.py:_relative_token`）。这是因为 `save_progress` 与 `recent-watched` 夹具都依赖 `datetime('now')`。**这是金标必须做的归一化，不是省略**——`MANIFEST.json` 记录了种子与规则。

### 7.3 生成命令

```bash
PYTHONPATH=backend TZ=UTC python3.11 -I tools/golden/catalog_queries.py \
    --out fixtures/golden/catalog_queries/
```

### 7.4 两次生成的 sha256

见 `docs/rust-refactor/lanes/B/B6.md` 的"验证证据"一节（实际命令与输出原文）。

---

## 8. 实测证据（本卡执行，非推测）

**E-1 · 删除 `watched` tag 后立刻被 `played` 补回**

```
$ PYTHONPATH=backend TZ=UTC python3.11 - <<'EOF' ... (见 B6.md)
before: played= 600.0 tags= ['favorite', 'watched']
after remove_tag('watched'): tags= ['favorite', 'watched']
  user_data.played= 1
  list tags= ['favorite', 'watched']
```

**E-2 · 文件夹级"取消已看"无法撤销 `played`**

```
save: {'ok': True, 'played': True, ...}
tags after watched: ['watched']
after folder unwatch: user_data.played= 1 api tags= ['watched']
save again: {'ok': True, 'played': False, ...}
after save: user_data.played= 1 api tags= ['watched']
Show after unwatch: watched_count= 1 progress_percent= 25 folder_watched= False
remaining watched tags: 1
```

**E-3 · 恰好 60 秒不入选继续观看**

见 `fixtures/golden/catalog_queries/recent_watched_matrix.json`：`RW-MIN`（恰好 60 秒）不在 `recent_all.movies` 中；`RW-FRESH`（61 秒）在。

**E-4 · `created_at` 是进程本地时区**

```
TZ=UTC fromtimestamp(1700000000) -> 2023-11-14 22:13:20
TZ=Asia/Shanghai fromtimestamp(1700000000) -> 2023-11-15 06:13:20
```

**E-5 · `review-queue` 泄漏特殊集**（用 `scanner.py:731` 的原样 SQL 打标）

```
review_queue total: 1
   2 BETA-002 content_role= None
```
（该用例里 `pending_review` 的 UPDATE 按 `folder_levels='Show'` 打标，未命中特殊集；把 `folder_levels` 换成 `Show/sp` 时，特殊集会进入队列——见 `database.py:1474` 无过滤。）

**E-6 · `/api/folder-backdrops` 命中特殊集**

```
folder-backdrops lookup on special-only folder: [{'tmdb_id': 999, 'tmdb_type': 'tv', 'folder_levels': 'Show/sp'}]
```

**E-7 · `MAX(media_root)` 与分组键不一致**

```
Show media_root= /media/library count= 4 watched= 3
    Show/S01 /media/library 2 2
    Show/S02 /media/library 2 1
```
（`Show/S01` 组内有 `/media/library2` 的行，`MAX()` 取到 `library2`；但父节点按首条取到 `library`。金标 `folder_tree_all.json` 里 `Show/S01.media_root` 是 `/media/library2`。）

**E-8 · 跨库合并导致计数膨胀**

`folder_tree_all.json` 的 `Show.movie_count = 4`（含另一库的 1 部剧）；`folder_tree_root.json` 的 `Show.movie_count = 3`。

---

## 9. 实现清单（给 E1 / E2 / D2）

| 归属 | 内容 |
|---|---|
| **D2 只读库** | `MovieRow`（35 列 / 50 列两套）、`UserDataRow`、`TagRow`、`FolderSpecialSettingRow`、`CategoryRow`、`LibrarySettingRow`；`display_media_count_sql(prefix)`、`main_content_where(alias)`、`escape_like`、`folder_descendant_like` |
| **E1a catalog 读** | `folders`、`search`、`movies`、`favorites`、`detail`、`folder/specials`(GET)、`media-roots`、`categories`(GET)、`library-settings`(GET)、`library-passwords`(GET)、`review-queue`(GET)、`setup/status` |
| **E1b catalog 写** | `folder/edit`、`folder/delete`、`folder/watched`、`folder/specials`(POST)、`movies/{id}`(PUT/DELETE)、`movies/{id}/tags`(POST/DELETE)、`categories`(POST/PUT/DELETE)、`library-settings`(POST)、`library-passwords`(POST)、`library-verify`、`review-queue/{id}/approve`、`review-queue/clear`、`setup/save` |
| **E2 user-state** | `progress/{id}`(GET/POST)、`recent-watched`；`save_progress` 需同时写 `user_data` 与 `tags('watched')`（CCR C-1） |

### 待决 / 需要契约负责人处理

| 编号 | 事项 | 影响 |
|---|---|---|
| **C-1（CCR 提案）** | `save_progress` 跨 `user_data` 与 `tags` 两个列组，需要复合命令或值域切片授权 | 阻塞 E2 的写入命令定稿 |
| **OPEN-B6-1** | "取消已看"是否应该真正清 `user_data.played`（DIFF-018） | 影响前端"取消已看"按钮语义 |
| **OPEN-B6-2** | `/api/review-queue` 是否过滤特殊集（DIFF-019） | 低风险，建议修 |
| **OPEN-B6-3** | `/api/folder-backdrops` 是否过滤特殊集（DIFF-020） | 低风险，建议修 |
| **OPEN-B6-4** | 目录树跨库合并（DIFF-021） | 多库用户可见的计数错误，建议修 |
| **OPEN-B6-5** | `limit<0` / `category_id` 空分类的宽松语义（DIFF-024 / DIFF-025） | 是否收紧到 400/空集 |
| **OPEN-B6-6** | 文件夹级封面/背景/编辑是否加特殊集过滤（DIFF-030） | 明确的误伤，建议修 |
