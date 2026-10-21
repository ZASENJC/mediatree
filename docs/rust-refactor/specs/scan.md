# Spec B2 · 扫描与本地元数据

- 规格探索者：B2（spec-explorer，独立 agent）
- 基线 commit：`7975fff6be395f3505728a189ac67b1c86ff1b74`
- 对应实现卡：E4（scan）、E3（`mt-naming` / `mt-localmeta`）、E11（artwork 的本地剧照）、C6（任务与取消）、D3（写入命令）
- 金标：`tools/golden/scan.py` → `fixtures/golden/scan/`（19 个 dataset）
- 状态：草稿（待 E3 / E4 实现者与契约负责人评审）

---

## 0. 五个关键问题的结论（先给答案）

### Q1 · 目录遍历顺序是否影响结果

**结论：影响，而且是 `movies.id` 分配的唯一决定因素。Rust 必须复现同样的顺序，否则无法与 Python 的 `id` 对齐。**

三级顺序，缺一不可：

| 级别 | 顺序来源 | 证据 | 是否排序 |
|---|---|---|---|
| 目录级 | `os.walk(base)` 的产出顺序 = 文件系统 `readdir` 顺序 | `scanner.py:100` | **否** |
| 目录内文件级 | `sorted({folder / f for f in filenames ...})` —— `Path` 比较，即按路径分量逐段做**字节序**比较 | `scanner.py:110` | **是**（唯一一处 `sorted`） |
| 插入级 | `for item in results: await upsert_movie(item)` 按上面的产出顺序逐条 INSERT | `scanner.py:946-949` | 继承 |

**关键推论**：

1. `os.walk` 不排序，`dirnames` 也不排序。实测 `fixtures/media/Edge Cases` 的 `readdir` 顺序是
   `['.hidden', '单视频目录', '跳过目录', '同目录双集', '__MACOSX', '损坏NFO']`，
   而 `sorted()` 会给出 `['.hidden', '__MACOSX', '单视频目录', '同目录双集', '损坏NFO', '跳过目录']` —— **两者不同**。
   金标 `raw_readdir_order.json` 逐目录记录了原始顺序，`walk_order.json` 记录了产出顺序。
2. **`sorted` 只在目录内生效**：同一目录下的两个视频按 `Path` 排序；不同目录之间没有任何比较。
   所以 `.hidden` 目录的视频排在 `__MACOSX` 目录之前纯属 `readdir` 巧合，不是规则。
3. `movies.id` 是 `INTEGER PRIMARY KEY AUTOINCREMENT`（`db/migrations.py`），第一次扫描按插入顺序发号；
   后续 `upsert_movie` 按 `path` 命中已存在行（`database.py:184`），id 不再变。
   **顺序不同 → id 不同 → `user_data.item_id` 指向别的电影**。这是数据兼容问题，不是排版问题。
4. `readdir` 顺序**本身不可跨文件系统移植**。实测：`fixtures/media` 复制到临时目录、以及用
   `git archive` 重新解包（这是 A4 `MANIFEST.actual_mtime` 之外的独立复现），三次 `os.walk` 顺序**完全一致**；
   但这只证明 APFS 在同一批名字上的 `readdir` 稳定，不证明 Linux `overlayfs`/`ext4` 会给出同样顺序。
5. 因此 Rust 的**唯一可靠策略**是：**保持自身实现与 Python 相同的不排序语义，把差异交给"落库顺序"这一层
   显式对齐**。E4 有两种可选做法，见 §3.1 的 `R-ORD-1` / `R-ORD-2`（推荐 `R-ORD-2`：由 scan 模块按
   `walk_order.json` 的顺序产出，并在影子对比时按 `path` 对齐比较，不比较 id）。

### Q2 · `created_at` 的推导要不要复现时区行为

**结论：必须复现"本地时间"语义；容器内是 UTC 只是当下部署的巧合，不是可依赖的不变量。**

证据链：

```python
# scanner.py:126-129
try:
    folder_mtime = os.path.getmtime(str(folder))
except OSError:
    folder_mtime = None
...
# scanner.py:180-181
if folder_mtime:
    item["created_at"] = datetime.fromtimestamp(folder_mtime).strftime("%Y-%m-%d %H:%M:%S")
```

- `datetime.fromtimestamp(ts)` 返回**无 tzinfo 的本地时间**，因此字符串内容取决于进程的 `TZ`。
- 实测（同一份 mtime `1577836800` = `2020-01-01T00:00:00Z`）：

  | TZ | `created_at` |
  |---|---|
  | `UTC` | `2020-01-01 00:00:00` |
  | `Asia/Shanghai` | `2020-01-01 08:00:00` |
  | `America/New_York` | `2019-12-31 19:00:00` |

  金标 `created_at_timezone.json` 用 POSIX `TZ` 字符串（`XXX-8`、`XXX+5`、`XXX-5:30`…）复现了 7 个时区，
  不依赖本机 tzdata。
- **"容器内是 UTC" 的依据**：`Dockerfile` 与 `docker/entrypoint.sh` 都没有设置 `TZ`（`docker-compose.example.yml`
  与环境变量表里也没有），所以容器进程继承镜像的默认 `TZ`（未设置 = UTC）。
- **"本机不是 UTC" 的后果**：开发者在本机跑 Python（`uvicorn --port 80`）或在宿主 shell 里跑
  `python3.11 tools/golden/scan.py`，`created_at` 会偏 8 小时（中国时区）。这不是假设：本次金标运行
  **必须显式 `TZ=UTC`**，脚本在 `_assert_environment()` 里断言，否则直接退出。
- `05-data-compat.md` §1 已经把这条写进硬约束（"扫描时 `created_at` 取文件夹 mtime 的**本地时间**格式化结果
  （`scanner.py:181`），Rust 必须复现这一时区行为"）。本规格确认该表述**准确**，并补齐三个边界：
  - `if folder_mtime:` 是**真值判断**，mtime 恰为 `0` 时字段整个缺失（不是 `None`）；
  - `os.getmtime` 抛 `OSError` 时字段整个缺失；
  - `upsert_movie` 只在 `data["created_at"]` 为真时补一条 `UPDATE ... SET created_at=?`（`database.py:246-248`），
    且**主内容与特殊集两个分支都会执行**。
- **Rust 实现要求**：用 `chrono` 的 `Local` 时区（`chrono::Local.timestamp_opt(mtime, 0)`）格式化，
  不要用 `Utc`。`Local` 在容器里解析为 UTC，在本机解析为宿主时区，与 Python 行为一致。
  若用 `time` crate，等价物是 `time::OffsetDateTime::from_unix_timestamp(ts)?.to_offset(UtcOffset::current_local_offset()?)`。
  **禁止**把 `created_at` 固化写成 `Utc`，否则非 UTC 部署下与 Python 分叉。

### Q3 · 清理保护五道关卡的精确条件

**结论：五道关卡按顺序短路；第 4 关的比例判断是"严格大于 50%"且只在行数 ≥ 20 时生效。**

完整条件（`scanner.py:846-905`）：

| 关卡 | 条件 | 返回值 | 出处 |
|---|---|---|---|
| 1 | `SELECT id, path FROM movies WHERE media_root=?` 得到 0 行 | `CleanupResult(0)`，`skipped_reason=None` | `:865-868` |
| 2 | `_probe_media_root()` 返回非 None（根缺失 / 不是目录 / `stat` 抛 OSError） | `CleanupResult(0, reason)` | `:870-876` |
| 3 | `not scanned_count`（`0` 或 `None`）**且**上面有行 | `CleanupResult(0, reason)` | `:878-884` |
| 4 | `len(rows) >= 20` **且** `len(missing)/len(rows) > 0.5` | `CleanupResult(0, reason)` | `:890-899` |
| 5 | 其他 | 逐行 `DELETE FROM movies WHERE id=?` 后 `commit`，返回 `CleanupResult(n)` | `:901-905` |

`_probe_media_root` 的判定（`scanner.py:821-831`）：

```python
base = Path(media_root)
if not base.exists():      return "media root is missing (mount unavailable?)"
if not base.is_dir():      return "media root is not a directory"
except OSError as exc:     return f"media root is unreadable ({exc})"
return None
```

- 注意 `except OSError` **包住了整个 try 块**，所以 `Path(...)` 构造、`stat` 失败都归到 third 分支。
- 实测：权限不足的**父目录**（`chmod 000` 的上级）→ `media root is unreadable ([Errno 13] Permission denied: ...)`；
  `chmod 000` 的目录**自身**在 macOS 上 `exists()`/`is_dir()` 仍为 True（不读内容也能 stat 元数据），
  所以 probe 返回 `None` —— 这类"能 stat 但不能 readdir"的根会落到关卡 3（`scan_media` 产出 0 条）而不是关卡 2。

**边界用例（全部实测，见金标 `cleanup_matrix.json`，共 21 个场景）**：

| 场景 | rows | missing | scanned_count | removed | 命中关卡 |
|---|---|---|---|---|---|
| `below_min_rows_19` | 19 | 19（100%） | 1 | **19**（全删） | 5 —— **19 行不进比例保护** |
| `below_min_rows_19_half` | 19 | 10（52.6%） | 9 | 10 | 5 |
| `at_min_rows_20_half` | 20 | 10（**恰好 50%**） | 10 | **10** | 5 —— `>` 而非 `>=` |
| `at_min_rows_20_over_half` | 20 | 11（55%） | 9 | **0** | 4 |
| `at_min_rows_20_all` | 20 | 20（100%） | 1 | 0 | 4 |
| `ratio_49_of_100` | 100 | 49（49%） | 51 | 49 | 5 |
| `ratio_exactly_50_of_100` | 100 | 50（**50%**） | 50 | **50** | 5 |
| `ratio_51_of_100` | 100 | 51（51%） | 49 | **0** | 4 |
| `ratio_19_of_20` | 20 | 19（95%） | 1 | 0 | 4 |
| `scanned_zero_with_rows` | 20 | 0 | 0 | 0 | **3**（不是因为比例） |
| `scanned_none_with_rows` | 20 | 0 | `None` | 0 | 3 |
| `root_missing_all_rows` | 5 | 5 | 0 | 0 | **2** |
| `root_is_a_file` | 5 | 5 | 0 | 0 | 2 |
| `root_empty_dir` | 5 | 5 | 0 | 0 | **3** |
| `root_empty_dir_scanned_positive` | 5 | 5 | **3** | 5 | 5 |
| `no_rows` | 0 | — | 0 | 0 | **1** |
| `nothing_missing` | 5 | 0 | 5 | 0 | 5（`missing_ids` 为空，提前 return） |
| `single_deletion` | 5 | 1 | 4 | 1 | 5 |

四条最容易写错的点：

1. **比例是严格大于**。`missing/rows == 0.5` 时**照删**（`ratio_exactly_50_of_100` → removed=50）。
2. **行数门槛是 `>=` 20**，不是 `> 20`。19 行时无论比例多高都不触发保护。
3. **关卡 3 用的是 `scanned_count` 的真值**，不是 `missing` 的多少。一个"根可达但没有视频"的扫描
   （`scanned_count=0`）会跳过所有删除，哪怕只缺 1 行（`scanned_zero_with_rows` 里 missing=0，
   但只要有行就会 skip —— 因为关卡 3 在算 `missing_ids` **之前**）。
4. **关卡 3 没有 min-rows 门槛**。数据库只有 1 行、扫描 0 个文件，也会 skip（保护优先于及时清理）。
   这是有意的：宁可留脏数据也不能删掉观看记录。

另外：

- 关卡 2/3/4 的 `reason` 文案**逐字保留**（`scanner.py:874, 879, 891-894`），Rust 必须原样输出，
  且 `run_scan_for_root` 把它放进 `cleanup_skipped`（`scanner.py:953-954, 978`）。
- 每条 skip 都会打一条 WARNING：`Scan cleanup skipped for <root>: <reason>. <N> existing records were preserved — verify the mount, then rescan.`
- `_missing_movie_ids`（`scanner.py:834-843`）逐行 `Path(row["path"]).exists()`；`OSError` 表示
  **"读不到"而不是"不存在"**，该行保留。
- `DELETE FROM movies WHERE id=?`（`:902`）。`tags` 有 `ON DELETE CASCADE`（`db/migrations.py`），
  **`user_data` 没有外键**，删行即永久孤儿 —— 这正是五道关卡存在的理由。

### Q4 · 特殊集：根目录 `sp` 跳过 vs 嵌套 `sp` 标记

**结论：`detect_special_parent_levels` 用"第一个匹配段的祖先前缀"作为返回值，三种返回语义严格区分。**

`services/folders.py:147-152`：

```python
def detect_special_parent_levels(folder_levels: str) -> str | None:
    parts = [part.strip() for part in folder_levels.replace("\\", "/").split("/")
             if part.strip() and part.strip() != "."]
    for index, part in enumerate(parts):
        if part.lower() in SPECIAL_DIR_NAMES:
            return "/".join(parts[:index])
    return None
```

返回值语义（**这是本规格最关键的一条**）：

| 返回值 | 含义 | `scan_media` 的处理 | 出处 |
|---|---|---|---|
| `None` | 路径里没有特殊段 | 正常主内容 | `scanner.py:136` |
| **`""`（空字符串）** | 特殊段在**深度 0**，即文件夹本身就叫 `sp` | **整个子树跳过**，`dirnames[:] = []` | `scanner.py:105-109` |
| 非空字符串 | 特殊段在深度 ≥ 1；返回值 = **第一个**特殊段之前的祖先前缀 | `content_role='special'`，`special_parent_levels=<该前缀>` | `scanner.py:136, 160` |

判定链条：

```
folder_levels (rel_path)
  → detect_special_parent_levels()
      None  → content_role = "main"
      ""    → dirnames[:] = []; continue      （根级 sp，整棵子树不扫）
      其他  → content_role = "special"; special_parent_levels = 该值
```

实测矩阵（金标 `detect_special_parent_levels.json` 48 例）：

| 输入 | 返回 | 说明 |
|---|---|---|
| `sp` | `""` | 根级 → 跳过 |
| `SP` / `Sp` | `""` | 段比较是 `part.lower()` |
| `sp/sp` | `""` | 第一个就命中 |
| `sp/A` | `""` | 同上，后面不再看 |
| `A/sp` | `A` | 嵌套 → special，parent=`A` |
| `A/sp/deep` | `A` | 只看第一个特殊段的**前缀** |
| `A/Specials` | `A` | `specials` 在词表里 |
| `A//sp` | `A` | 空段被过滤 |
| `" A / sp "` | `A` | 每段 `strip()` |
| `A\sp` | `A` | 先 `replace("\\", "/")` |
| `A/Special/Deep` | `A` | 首个命中即返回 |
| `A/behind` | `None` | `behind the scenes` 是整段匹配，不做子串 |
| `A/Extras2` | `None` | 精确成员判断，无前缀匹配 |
| `.` / `""` | `None` | 根目录自身 |
| `   ` / `/` / `//` | `None` | 全部段被过滤后为空 |

`SPECIAL_DIR_NAMES` 共 22 项（`folders.py:11-34`），全部小写、含中文：
`sp, sps, special, specials, extra, extras, bonus, bonuses, featurette, featurettes, behind the scenes, cm, cms, menu, menus, ncop, nced, pv, pvs, 映像特典, 特典, 花絮`。
它是 `set`，只做成员判断，顺序无所谓。

**连带效果（E4 必须一起实现）**：

- 特殊集的 `code` / `title` / `clean_title` / `display_title` **全部等于文件 stem**，
  `episode_number=None`，且不会写 `tmdb_type/tmdb_season/tmdb_episode`（`scanner.py:136-176`）。
- 特殊集**不参与刮削**（`scraper.py:523` 的查询带 `COALESCE(content_role,'main') != 'special'`）。
- 特殊集落库时走 `_normalize_special_movie_data`（`database.py:127-178`），把 30 多个刮削字段
  强制清空（见 §4.3）。
- 根级 `sp` 只在**直接位于媒体根**时跳过。实测 `fixtures/media/sp/` 的 2 个文件从未出现在扫描结果里。

### Q5 · `upsert_movie` 的 COALESCE 语义

**结论：主内容分支 21 个字段受 `COALESCE` 保护（已存在时不会被 `None` 覆盖），6 个字段无条件覆盖；
特殊集分支是"反过来的"——只有 3 个字段受保护，其余刮削字段**主动置空**。**

分三岔，按 `path` 命中（`database.py:184`）：

**A. 已存在 + `content_role='special'`**（`database.py:188-211`）

- **无条件写**：`code`、`title`、`folder_levels`、`local_metadata`、`media_root`、`clean_title`、`display_title`、`content_role`、`special_parent_levels`、`updated_at`
- **主动置 NULL**：`original_title`、`overview`、`actress`、`release_date`、`cover_remote`、`fanart_local`、`javdb_url`、`javdb_score`、`javdb_likes`、`javdb_thumbnails`、`tmdb_id`、`tmdb_type`、`tmdb_season`、`tmdb_episode`、`episode_title`、`episode_overview`、`episode_still`、`episode_still_local`、`episode_number`、`scraper_source`、`source_id`、`bangumi_id`、`javdb_id`、`scraper_raw`、`review_candidates`、`genre`、`keywords`、`studios`、`tagline`、`status`、`content_rating`
- **置常量**：`"cast"='[]'`、`crew='[]'`、`pending_review=0`
- **受 COALESCE 保护**：只有 3 个 —— `duration`、`cover_local`、`external_audio_tracks`

**B. 已存在 + 主内容**（`database.py:213-245`）

| 类型 | 字段 |
|---|---|
| **无条件覆盖**（6 个） | `code`、`folder_levels`、`local_metadata`、`media_root`、`content_role`、`special_parent_levels`（可为 NULL）、`updated_at` |
| **COALESCE 保护**（21 个） | `title`（带 `NULLIF(title,'')`）、`actress`、`release_date`、`duration`、`cover_local`、`cover_remote`、`fanart_local`、`javdb_url`、`javdb_score`、`javdb_likes`、`javdb_thumbnails`、`tmdb_type`、`tmdb_season`、`tmdb_episode`、`episode_title`、`episode_still`、`episode_still_local`、`clean_title`、`episode_number`、`display_title`、`external_audio_tracks` |

**这一个 `NULLIF` 是唯一例外**：`title=COALESCE(NULLIF(title, ''), ?)` —— 已存在的 `title` 是空串时会被
新值替换，是 `NULL` 时不会。实测 `main_rescan_empty_title_keeps_scraped`：existing `title='Scraped'`、
incoming `title=''` → 结果仍是 `'Scraped'`（空串进不去 `NULLIF` 之外的路径，因为 `COALESCE` 先看
`NULLIF(title,'')` 非空 → 取旧值）。

**C. 不存在**（`database.py:251-277`）

INSERT 29 列；`external_audio_tracks` 缺省 `'[]'`、`content_role` 缺省 `'main'`、`created_at` 取传入值
（可能为 NULL）。`movie_id = cur.lastrowid`。

**D. 两个分支共用的 `created_at` 回写**（`database.py:246-248`）

```python
if data.get("created_at"):
    await db.execute("UPDATE movies SET created_at=? WHERE path=?", (data["created_at"], data["path"]))
```

`created_at` **不在** A/B 的 UPDATE 里，而是单独一条，且只在真值时执行。所以：
- 每次扫描 `created_at` 都会跟着文件夹 mtime 走（不是只写一次）；
- incoming 没有 `created_at` 时保留旧值。

**"扫描不覆盖刮削数据"的直接含义**：主内容的 21 个字段在 incoming 为 `None` 时保持不变。
`scan_media` 产出的 dict 里 `title` 来自 NFO（基线恒 None，见 DIFF-045）、`clean_title`/`display_title`
来自 `parse_anime_filename`（**始终有值**）、`code` 无条件覆盖。所以真实效果是：
**已刮削的 `title`/`actress`/`release_date`/`duration`/`cover_remote`/`tmdb_*`/`episode_*` 不会被扫描冲掉，
但 `clean_title`/`display_title`/`code` 每次扫描都会被本地命名结果覆盖**。

`upsert_movie` **从不 DELETE**，所以 `movies.id` 跨扫描稳定，`user_data.item_id` 不会因为重扫而孤儿化
（`05-data-compat.md` §1 的硬约束）。

金标 `upsert_semantics.json` 的 8 个场景覆盖了：主内容重扫保 title、空 title 保旧值、主内容补缺失字段、
特殊集清空刮削数据、main→special、special→main、新增主内容、新增特殊集。

---

## 1. 范围

### 1.1 Python 来源（函数级 + file:line）

**`backend/app/scanner.py`（1774 行）**

| 函数 / 常量 | 行号 | 本规格覆盖 |
|---|---|---|
| `_scan_progress` / `_scan_locks` / `_scan_pending` / `_cancel_scans` | `:41-44` | 全局状态，语义在此，落点见 `01-findings.md` §4 |
| `_sqlite_write_semaphore` | `:47` | 写入串行化 |
| `_bounded_int` | `:50-55` | 供 scrape 并发用，本卡只记录 |
| `_set_scan_progress` | `:67-78` | 进度字段集合与默认值 |
| **`scan_media`** | **`:83-185`** | 核心：遍历、命名、本地元数据、created_at、角色 |
| `normalize_scraper_name` | `:187-195` | 不在本卡（B3/E10） |
| `build_fallback_chain` | `:198-221` | 不在本卡（B3） |
| `build_configured_rescrape_chain` | `:224-232` | 不在本卡 |
| `ensure_javdatabase_allowed` | `:235-242` | 不在本卡 |
| `_scan_lock_for` | `:799-804` | 每库锁 |
| `request_cancel_scan` | `:807-809` | 取消标志 |
| **`CLEANUP_RATIO_GUARD_MIN_ROWS`** | **`:812`** | 20 |
| **`CLEANUP_MAX_REMOVAL_RATIO`** | **`:813`** | 0.5 |
| **`CleanupResult`** | **`:816-818`** | `NamedTuple(removed, skipped_reason=None)` |
| **`_probe_media_root`** | **`:821-831`** | 三态判定 |
| **`_missing_movie_ids`** | **`:834-843`** | 逐行 exists + OSError 语义 |
| **`cleanup_deleted_files`** | **`:846-905`** | 五道关卡 |
| **`run_scan_for_root`** | **`:908-979`** | 锁、补扫、取消、结果 dict |
| `clear_library_scraped_data` | `:982-1012` | 不在本卡（B6/E1） |

**`backend/app/services/folders.py`（152 行）—— 整模块都在范围内**

| 函数 / 常量 | 行号 |
|---|---|
| `COVER_NAMES`（16 项，`set`） | `:5-7` |
| `NFO_NAMES`（2 项，`set`） | `:8` |
| `SKIP_DIRS`（4 项，`set`） | `:9` |
| `SPECIAL_DIR_NAMES`（22 项，`set`） | `:11-34` |
| **`should_skip_dir`** | **`:37-38`** |
| **`find_cover`** | **`:41-50`** |
| **`find_cover_recursive`** | **`:53-63`** |
| **`find_nfo_file`** | **`:66-73`** |
| **`parse_nfo`** | **`:76-123`** |
| **`extract_year_from_name`** | **`:126-133`** |
| **`build_local_metadata`** | **`:136-144`** |
| **`detect_special_parent_levels`** | **`:147-152`** |

**`backend/app/covers.py`**

| 函数 / 常量 | 行号 |
|---|---|
| `IMAGE_EXTS`（4 项，`set`） | `:7` |
| `EPISODE_IMAGE_MARKERS`（`("cover","still","thumb")`） | `:8` |
| **`find_local_episode_still`** | **`:156-173`** |

**`backend/app/subtitles.py`**

| 函数 / 常量 | 行号 |
|---|---|
| `AUDIO_EXTS`（7 项） | `:19` |
| `SUBTITLE_DIR_NAMES`（7 项，`tuple`） | `:24` |
| `VIDEO_EXTS`（16 项，模块内**独立**定义） | `:20-23` |
| `EXTERNAL_SUB_CACHE_TTL` / `_external_audio_cache` | `:65` / `:70` |
| **`find_external_audio_tracks`** | **`:339-386`** |
| `_collect_external_audio_files` | `:427-455` |
| `_path_identity` / `_unique_paths` | `:458-475` |
| `_count_video_files` | `:478-482` |
| `_related_file_match_score` | `:513-547` |
| `_strip_lang_suffix` / `_normalize_name` | `:550-563` |
| `_series_key` | `:566-575` |
| `_extract_episode_number` | `:578-599` |
| `_guess_lang` | `:602-618` |

**`backend/app/database.py`**（只读引用，写入语义属 D3）

| 函数 | 行号 |
|---|---|
| `CONTENT_ROLE_MAIN` / `CONTENT_ROLE_SPECIAL` / `MAIN_CONTENT_WHERE` | `:13-15` |
| `_file_title_from_path` | `:67-69` |
| `_normalize_special_movie_data` | `:127-178` |
| **`upsert_movie`** | **`:181-279`** |

**`backend/app/main.py`**：`api_scan:178`、`api_scan_status:189`、`api_scan_log:199`、`_require_enabled_media_root:153`。

**`backend/app/title_match.py`**：`VIDEO_EXTS:79`（11 项，`scan_media` 用的是这一份）。

**`backend/app/anime_naming.py`**：`parse_anime_filename`（由 B1 `specs/naming.md` 定稿，本卡只引用其结果）。

### 1.2 前端调用方

| 方法 | 位置 | 说明 |
|---|---|---|
| `api.scan(mediaRoot)` | `frontend/src/api/endpoints.ts`（`scan`） | `GET /api/scan?media_root=`，阻塞到扫描+刮削结束 |
| `api.scanStatus` / `scanStatusAll` | 同上 | `GET /api/scan/status` |
| `api.scanLog` | 同上 | `GET /api/scan/log` |
| `ScanToast`（`App.tsx` 内联） | `frontend/src/App.tsx` | 消费 `{total, roots}` |
| 目录树 / 首页 | `pages/home/Home.tsx`、`pages/folder/FolderPage.tsx` | 间接消费 `folder_levels`、`content_role`、`created_at` |

前端**不直接读取**扫描的中间结构；它只看落库后的 `movies` 行与 `ScanRootResult`。因此本规格的
对外可见面是：`ScanRootResult` 的 7 个键 + `movies` 行的字段内容。

### 1.3 不在本规格范围内

- 文件名/番号/季集解析本身 → **B1 `specs/naming.md`**（本卡只消费 `parse_anime_filename` 的结果）。
- 刮削、回退链、`_apply_scraped_data`、`pending_review` → **B3**。
- 封面/剧照的**下载与压缩**、缓存键 → **B9/E11**（本卡只定 `cover_local` / `episode_still_local` 的
  **路径推导**，不生成文件）。
- 字幕编码探测 `_detect_encoding` → **B7/E14**（DIFF-046 属 B7；`find_external_audio_tracks` 不解码内容，
  但会调 `_guess_lang`，那一步在 B2 范围内）。
- `javdb_cache` 回填、`get_movie_detail` → **B6 `specs/catalog-queries.md`**。
- 库设置的读取（`get_library_settings`）→ **B8**；本卡只用它的 `scraper` / `enabled` 两个字段。
- watcher 的触发策略（15 秒防抖、合并）→ **E5**（DIFF-005）。

---

## 2. 对外接口

本卡不新增路由。相关路由的契约已在 `contracts/routes.yaml` 中登记，这里只补**扫描语义**。

### 2.1 `GET /api/scan`

- 处理函数：`main.py:178-186`
- Query：`media_root: str = ""`
  - 空 → `settings.get_all_media_roots()`，逐个 `run_scan_for_root(r, trigger="manual")`，`asyncio.gather`
  - 非空 → `_require_enabled_media_root(media_root)` 后只扫一个
- `_require_enabled_media_root`（`main.py:153-176`）的错误分支：空 → 400 `{"detail": "media_root required"}`；
  未知且系统已有库 → 404 `{"detail": "media_root not found"}`；`enabled=0` → 400 `{"detail": "media_root disabled"}`
- 响应 200：`{"total": int, "roots": [ScanRootResult], "all_codes_count": int}`
  - `total = sum(int(r.get("total") or 0) for r in results)`
  - `all_codes_count = total`（同一个值，历史遗留字段，**不得省略**）
- `ScanRootResult` 的 7 个键（`scanner.py:971-979`）：

| 键 | 类型 | 说明 |
|---|---|---|
| `media_root` | str | 原样 |
| `queued` | bool | 锁被占时立即返回的那次是 `True` |
| `trigger` | str | 补扫后会被改写为 `"queued"` |
| `runs` | int | 实际执行的扫描轮数（1 或 2+） |
| `total` | int | 所有轮次的条目数之和 |
| `removed` | int | 清理删除的行数之和 |
| `cleanup_skipped` | str\|null | **最后一次**命中的 skip 原因（不是列表） |

- 超时：`routes.yaml` 记 `timeout_ms: 0`（不限）。F-10 已登记；OPEN-3 的默认处理是保持阻塞语义。
- 副作用：写 `movies`；**不**动 `tags` / `user_data`；扫描后触发 `scrape_for_library`（本卡不规定其行为）。

### 2.2 `GET /api/scan/status`

- 处理函数：`main.py:189-197`
- 三个分支：
  - `media_root` 非空且在 `_scan_progress` 中 → `{"media_root": ..., **进度}`
  - `media_root` 为空 → `{"roots": {k: v for k, v in _scan_progress.items()}}`
  - `media_root` 非空但不在表中 → `{"media_root": ..., "status": "not_found", "done": 0, "total": 0}`
- 进度 dict 的键集合（`_set_scan_progress` 默认值 + scrape 阶段补充）：
  `media_root, status, done, total, success, failed, skipped, active_concurrency, trigger`（必有）；
  `per_library_concurrency, global_concurrency`（只在进入 scrape 后出现）。
- `status` 取值：`"scanning"`、`"scanned"`、`"scraping"`、`"done"`、`"disabled"`、`"not_found"`。
- 这是**进程内全局状态**，`01-findings.md` §4 要求 Rust 改为 runtime.db 任务表聚合（DIFF 已覆盖）。

### 2.3 `GET /api/scan/log`

- 处理函数：`main.py:199-219`；Query：`media_root=""`、`lines=100`
- 读 `data/logs/mediatree.log` 全文（F-14 要求 Rust 从尾部反向读，响应不变）
- `media_root` 非空时按 `Path(media_root).name` 做**行内子串过滤**（不是前缀匹配）
- 响应：`{"lines": [str], "total": int}`；读失败时 `{"lines": [], "total": 0, "error": "Failed to read scan log"}`

---

## 3. 内部逻辑

### 3.1 `scan_media`（`scanner.py:83-185`）

#### 3.1.1 分支表

| # | 条件 | 结果 | 出处 |
|---|---|---|---|
| 1 | `root is None` | `roots = settings.get_all_media_roots()` | `:89-92` |
| 2 | `root` 给定 | `roots = [root]` | `:92` |
| 3 | `not base.exists()` | **静默跳过整个 media_root**（不报错、不产出条目） | `:96` |
| 4 | 进入某个 root | `_set_scan_progress(status="scanning")` | `:99` |
| 5 | 每个 `os.walk` 目录 | `folder_levels = str(folder.relative_to(base)).replace("\\","/")` | `:102-103` |
| 6 | `detect_special_parent_levels(folder_levels) == ""` | `dirnames[:] = []`；若本目录有视频则记一条 skip 日志；`continue` | `:105-109` |
| 7 | `media_files` 为空 | `continue`（**在修剪 `dirnames` 之前**，DIFF-047） | `:111` |
| 8 | 文件夹名能解析出 code | `extract_jav_code`（javdatabase 库）或 `extract_code` | `:112-114` |
| 9 | 文件夹名解析不出 code 且 `filenames` 非空 | 按 `filenames` **原始顺序**逐个文件 stem 尝试；**第一个**成功的即 `detected_code` | `:115-122` |
| 10 | 仍无 code | `generate_folder_identifier(folder.name)` | `:123-124` |
| 11 | 总是 | `cover_local = find_cover_recursive(folder, media_root)` | `:125` |
| 12 | `os.getmtime` 抛 OSError | `folder_mtime = None` | `:126-129` |
| 13 | 总是 | `local_meta = build_local_metadata(folder, folder.name, code)` | `:130` |
| 14 | 每个 `media_files` 条目 | 构造 item dict（见 3.1.2） | `:135-182` |
| 15 | `is_special` | `code=title=clean_title=display_title=stem`，`episode_number=None` | `:136-141, 152-157` |
| 16 | `not is_special and anime_info.episode is not None` | 写 `tmdb_type='tv'` / `tmdb_episode` / `tmdb_season` | `:162-174` |
| 17 | `is_season_folder(folder.name)` 且名字含数字 | `tmdb_season = int(首个数字串)` | `:166-171` |
| 18 | `folder.name.lower() in {"specials","special"}` 且无数字 | `tmdb_season = 0` | `:172-173` |
| 19 | 以上都不满足 | `tmdb_season = 1` | `:166` |
| 20 | `local_still` 存在 | 写 `episode_still` **和** `episode_still_local`（同值） | `:175-177` |
| 21 | `release_date` 真值 | 写 `release_date` | `:178` |
| 22 | `duration` 真值 | 写 `duration` | `:179` |
| 23 | `folder_mtime` 真值 | 写 `created_at` | `:180-181` |
| 24 | 目录处理完 | `dirnames[:] = [d for d in dirnames if not should_skip_dir(d)]` | `:183` |
| 25 | 一个 root 扫完 | `_set_scan_progress(status="scanned")` | `:184` |

**注意 #9 的顺序依赖**：`for f in filenames` 用的是 `readdir` 顺序，不是 `sorted`。
实测：同一目录放 `ABP-123.mkv`、`SNIS-001.mkv`、`zzz.mkv`，得到的 `code` 是 `ABP-123`，
另外两个文件的 `code` 也是 `ABP-123`（同一目录共用文件夹 code）。`filenames` 换序会换 code。

**注意 #20**：`episode_still` 与 `episode_still_local` 是**同一个值**，两个键一起写。
`upsert_movie` 把它们放进两个独立的列，且都受 `COALESCE` 保护。

#### 3.1.2 item dict 的完整形状

固定键（24 项里 16 个恒有）：`path`、`code`、`title`、`folder_levels`、`cover_local`、`media_root`、
`local_metadata`（JSON 字符串）、`clean_title`、`episode_number`、`display_title`、
`external_audio_tracks`（JSON 字符串）、`content_role`、`special_parent_levels`。

条件键（金标 `scan_items.json` 的 `key_presence` 记录实际命中数）：

| 键 | 出现条件 | 夹具中命中 | 出处 |
|---|---|---|---|
| `tmdb_type` | `not is_special and anime_info.episode is not None` | 4 | `:163` |
| `tmdb_episode` | 同上 | 4 | `:164` |
| `tmdb_season` | 同上 | 4 | `:174` |
| `episode_still` | `find_local_episode_still` 有结果 | 3 | `:176` |
| `episode_still_local` | 同上 | 3 | `:177` |
| `release_date` | NFO 的 `premiered`（基线恒无，见 DIFF-045） | 0 | `:178` |
| `duration` | NFO 的 `runtime`（基线恒无） | 0 | `:179` |
| `created_at` | `folder_mtime` 真值 | 24 | `:181` |

**构造顺序**也是行为的一部分：`json.dumps(..., ensure_ascii=False)` 的键顺序来自 dict 插入顺序
（`local_metadata` 与 `external_audio_tracks` 落库为 TEXT，`05-data-compat.md` §1 要求逐字节一致）。

`local_metadata` 的内容 = `build_local_metadata(...)` 的 dict 再插入一个 `anime_naming` 键：

```json
{
  "detected_year": 1999,
  "nfo": {...},                     // 基线恒缺失（DIFF-045）
  "anime_naming": {
    "clean_title": "...",
    "episode": 1,
    "episode_label": "EP01",
    "display_title": "... - EP01"
  }
}
```

键顺序：`build_local_metadata` 先放 `nfo`（若有）再放 `detected_year`（`folders.py:138-143`），
然后 `scanner.py:147` 追加 `anime_naming`。Rust 必须用插入顺序保序的 map（`indexmap` 或等价）。

#### 3.1.3 遍历顺序（Q1 的规范表述）

```
roots = [root]                                  # 或 settings 的全部
for media_root in roots:
    if not Path(media_root).exists(): continue  # 静默跳过
    for dirpath, dirnames, filenames in os.walk(Path(media_root)):
        # dirnames 未排序；scanner 就地修改它来控制递归
        ...
        media_files = sorted({folder / f for f in filenames if suffix in VIDEO_EXTS})
        for mf in media_files:                  # 目录内按 Path 字节序
            results.append(item)
        dirnames[:] = [d for d in dirnames if not should_skip_dir(d)]   # DIFF-047
```

- `sorted({Path})` 的顺序与 `sorted(str)` **一致**（实测），但 `Path` 比较是**分量级**，跨平台差异
  只在分隔符处理上（`Path` 会规范化 `//`）。Rust 用 `PathBuf` 比较或先转 `String` 再比都可接受，
  但必须**按分量比较**而非整串比较（`"a/b"` vs `"a-b"` 在两种策略下顺序不同）。
- `os.walk` 的 `topdown=True` 是默认值，所以 `dirnames[:] = ...` 生效。

**Rust 的两条可选路径**：

| 方案 | 做法 | 优点 | 缺点 |
|---|---|---|---|
| `R-ORD-1` | 复现 `readdir` 顺序（`std::fs::read_dir`，不排序），并复现 `dirnames` 就地剪枝 | 与 Python 在同一文件系统上 id 完全一致 | `readdir` 顺序不可跨文件系统移植；Rust 的 `read_dir` 与 CPython 的 `readdir` 底层同为 `readdir(3)`，但 `dirnames`/`filenames` 的**拆分方式**和 **`.`/`..` 过滤**需要精确对齐 |
| **`R-ORD-2`（推荐）** | 同样不排序遍历，但**不承诺 id 一致**：影子对比按 `path` 对齐 `movies` 行（`08-verification.md` §2 已经这么规定），id 差异不进比较；需要 id 一致时用 `walk_order.json` 作为**输入**驱动顺序 | 跨文件系统稳定；符合已有对比规则 | 单次切换（Python→Rust）时不会重新分配 id，因为切换是**用同一个数据库**做滚动替换，扫描只做 upsert 不插新行；只有"新增文件"时才会新发 id，这部分由 `MAX(id)+1` 决定，与顺序无关 |

**结论**：推荐 `R-ORD-2`。理由：切换是**大爆炸 + 同一数据库**（ADR-001），既有行的 id 由 upsert 保留；
只有新增行才发新 id，而新增行之间的相对顺序只影响"谁先拿到下一个号"，不影响任何已有数据。
把这件事写进 E4 的验收：**对同一数据库副本跑 Python 与 Rust 的扫描，`movies` 按 `path` 对齐后逐列相同，
id 允许不同但必须满足"既有行 id 不变、新行 id 单调递增"**。

### 3.2 `cleanup_deleted_files`（`scanner.py:846-905`）

见 Q3 的完整条件表与 21 个场景。补充实现细节：

- 第 5 关的删除**没有事务包裹**（逐条 `execute` + 一次 `commit`，`:901-903`）。中途失败会留下部分删除。
- `_missing_movie_ids` 在 `asyncio.to_thread` 里执行（`:886`），`_probe_media_root` 同样（`:870`）。
- 整函数在 `run_scan_for_root` 里被 `_sqlite_write_semaphore` 包住（`:950-951`）。

**Rust 落点（D3）**：一条 `scan.cleanup` 命令，入参 `{media_root, scanned_count, probed}`，
返回 `{removed, skipped_reason}`。`probe` 必须在 scan 模块里做（它依赖文件系统），
**不能**让 storaged 自己去 stat（storaged 不接触媒体挂载）。

### 3.3 `run_scan_for_root`（`scanner.py:908-979`）

| # | 条件 | 结果 | 出处 |
|---|---|---|---|
| 1 | `bypass_cache is None` | `bypass_cache = (trigger == "manual")` | `:909-910` |
| 2 | `bypass_cache` 为真 | 在 `bypass_scraper_cache()` 上下文里递归调用，`bypass_cache=False` | `:911-913` |
| 3 | 锁已被占用 | `_scan_pending.add(media_root)`；立即返回 `{"media_root", "queued": True, "trigger"}`（**只有 3 个键**） | `:917-921` |
| 4 | 拿到锁 | `while True`：`_scan_pending.discard` → `runs += 1` → 进度 `scanning` | `:927-941` |
| 5 | 读库设置 | `scraper_name` 归一化；等于 `javdatabase` 时把本库放进 `javdatabase_roots` | `:943-945` |
| 6 | 扫描 | `await asyncio.to_thread(scan_media, root=..., javdatabase_roots=...)` | `:946` |
| 7 | 每条结果 | `async with _sqlite_write_semaphore: await upsert_movie(item)` | `:947-949` |
| 8 | 清理 | `async with _sqlite_write_semaphore: cleanup_deleted_files(media_root, scanned_count=len(results))` | `:950-951` |
| 9 | 清理跳过 | `cleanup_skipped = cleanup.skipped_reason` —— **覆盖**而非追加 | `:953-954` |
| 10 | 进度 | `scraping` | `:956` |
| 11 | 刮削 | `await scrape_for_library(media_root)`（本卡不规定；scraper=`none` 时立即返回） | `:957` |
| 12 | 本库被请求取消 | 清 `_cancel_scans` 与 `_scan_pending`，`break` | `:959-963` |
| 13 | `media_root not in _scan_pending` | `break` | `:966-967` |
| 14 | 补扫 | `trigger = "queued"`，再循环一次 | `:968-969` |

**关键点**：`scanned_count` 是**本轮产出条目数**（`len(results)`），不是磁盘上的视频文件数。
所以"扫描到 0 个文件"既可能是因为根空了，也可能是因为所有目录都被 `sp`/扩展名过滤掉了 ——
两种都触发关卡 3。

实测补充（`queued` / `cancel`）：

- 第一次扫描 `trigger="manual"` → `runs=1, trigger="manual"`。
- 扫描过程中 `_scan_pending.add(root)` → 同一调用内跑到第二轮，最终 `runs=2, trigger="queued"`，
  `total` 是两轮之和（同一个文件被算两次）。
- `request_cancel_scan(root)` + `_scan_pending.add(root)` → 取消优先，`runs=1`，`trigger` 保持原值。

### 3.4 `services/folders.py`

#### 3.4.1 `should_skip_dir`（`folders.py:37-38`）

```python
return name in SKIP_DIRS or name.startswith(".")
```

- **大小写敏感**：`__macosx` → `False`，`__MACOSX` → `True`。
- **不做 `strip()`**：`' DS_Store'` → `False`。
- 空串 → `False`（不以 `.` 开头，不在表里）。
- `.` 和 `..` → `True`（以 `.` 开头）—— 但 `os.walk` 不会把它们放进 `dirnames`。
- `SKIP_DIRS = {'.DS_Store', '__MACOSX', 'Thumbs.db', '.Trashes'}`。注意 `.DS_Store`/`Thumbs.db`
  是**文件名**却放进了 `SKIP_DIRS`，所以对同名目录也会跳过。
- 金标 `should_skip_dir.json` 21 例。

**DIFF-047 的精确边界**：`should_skip_dir` 函数本身没错，错的是**调用位置**
（`scanner.py:183` 在 `:111` 的 `continue` 之后）。金标 `scan_edge_cases.json` 的
`skip_dir_bypassed` / `skip_dir_effective` 两组是对照：

| 布局 | Python 结果 | Rust 目标 |
|---|---|---|
| 父目录**无**视频（`bypassed`） | `.hidden/leak.mkv`、`__MACOSX/leak.mkv`、`正常子目录/ok.mkv` = **3 条** | `.hidden` 与 `__MACOSX` 被剪枝 → **1 条** |
| 父目录**有**视频（`effective`） | `父目录视频.mkv`、`正常子目录/ok.mkv` = **2 条** | 同左，**2 条** |
| 视频只在更深一层（`skip_dir_parent_has_video_only_in_subdir`） | `Top/.hidden/leak.mkv`、`Top/Sub/video.mkv` = **2 条** | **1 条** |

#### 3.4.2 `find_cover` / `find_cover_recursive`（`folders.py:41-63`）

```
find_cover(folder):
  1. for name in COVER_NAMES (set, 16 项):  folder/name 存在 → 返回
  2. for f in sorted(folder.glob("*.jpg")):  第一个 → 返回
  3. for f in sorted(folder.glob("*.png")):  第一个 → 返回
  4. None
```

- **第 1 步遍历 `set`** → 多个候选同时存在时结果取决于 `PYTHONHASHSEED`。
  实测：同目录放 `poster.jpg`+`fanart.jpg`+`cover.jpg`，seed=0/1/2/3/4 → `cover.jpg`，seed=5 → `fanart.jpg`。
  A4 因此规定"每个目录最多放一个 `COVER_NAMES` 候选"（A4 §1.2-3），金标 `cover_and_nfo_lookup.json`
  逐目录断言 `cover_name_candidate_count <= 1`。
- 第 2/3 步是 `sorted(glob)`，稳定。
- `find_cover_recursive` 从 `folder` 向上到 `media_root`（含），每层调 `find_cover`：
  ```python
  current = folder; root = Path(media_root)
  while current >= root:            # Path 分量比较
      cover = find_cover(current)
      if cover: return cover
      if current == root: break
      current = current.parent
  ```
  `current >= root` 的 `Path` 比较是**分量级**：`/a/b >= /a` 为 True，`/a-b >= /a/b` 为 False。
  所以向上查找**不会越过 media_root**。实测：`root/Show/S01` → `root/Show/poster.jpg`；
  `root` → `root/rootposter.jpg`；`root` 自身没有候选 → `None`。
- 金标 `cover_and_nfo_lookup.json` 覆盖 36 个目录的 `find_cover` 与 `find_cover_recursive`。

**Rust 目标**：`COVER_NAMES` 与 `NFO_NAMES` 必须**排序后遍历**（消除 hash 依赖）。这是 DIFF 候选 **S-01**（见 §6）。

#### 3.4.3 `find_nfo_file`（`folders.py:66-73`）

```
1. for name in NFO_NAMES (set, {'movie.nfo','tvshow.nfo'}): 存在 → 返回
2. for f in sorted(folder.glob("*.nfo")): 第一个 → 返回
3. None
```

两个候选同名场景极少，但同一机制。夹具里每个目录最多一个 `.nfo`。

#### 3.4.4 `parse_nfo`（`folders.py:76-123`）—— **DIFF-045**

基线：

```python
def parse_nfo(filepath):
    try:
        parser = ET.XMLParser(resolve_entities=False)   # :78 ← 标准库不接受这个参数
        tree = ET.parse(filepath, parser=parser)
        root = tree.getroot()
    except Exception:
        return {}                                        # :81-82 吞掉 TypeError
```

`resolve_entities` 是 **lxml** 的参数；标准库 `xml.etree.ElementTree.XMLParser` 抛
`TypeError: 'resolve_entities' is an invalid keyword argument for XMLParser()`。
异常被吞，**任何** NFO 都返回 `{}`。金标 `parse_nfo.json` 记录基线（3 个文件全 `{}`）
以及"修好之后应该得到什么"（`expected_after_diff_045`）。

字段提取逻辑（`folders.py:83-123`，Rust 目标必须逐条照做）：

| 字段 | 规则 | 出处 |
|---|---|---|
| `nfo_type` | `root.tag.lower()`，**总是存在**（即使其他字段都空） | `:83` |
| `title` | `root.find("title").text.strip()` | `:89-90` |
| `original_title` | `originaltitle` | `:91-92` |
| `plot` | `plot` | `:93-94` |
| `year` | `int(year)`；`ValueError` 静默丢弃 | `:95-98` |
| `premiered` | `premiered` **或** `release_date`，再用 `re.search(r"\d{4}-\d{2}-\d{2}")` 提取 | `:99-102` |
| `rating` | `float(rating)`；失败丢弃 | `:103-106` |
| `runtime` | `int(runtime)`；失败丢弃 | `:107-110` |
| `genre` | `root.findall("genre")` 的 text 用 `", "` 连接 | `:111-112` |
| `actors` | `root.findall("actor")` 下 `name` 的 text 列表（**只取 `<name>` 子元素**） | `:113-118` |
| `director` | `director` | `:119-120` |
| `studio` | `studio` | `:121-122` |

要点：
- **只用 `root.find`（直接子元素）**，不递归。嵌套在 `<movie><ratings><rating>` 里的读不到。
- 所有字段都是"有值才写键"，空文本不写。
- `nfo_type` 永远写（所以**修好后**的返回值恒非空，`build_local_metadata` 的 `if nfo_data:` 恒真）。
- 解析失败（文件缺失、XML 坏、编码错）仍返回 `{}`，**不抛异常**。
- 损坏夹具 `Edge Cases/损坏NFO/movie.nfo` 的 `expected_after_diff_045` 是 `{}` —— 用 `ET.parse`
  也解析不了，所以这条在 Rust 修好后**仍然是 `{}`**，可以当"失败路径"的回归用例。

#### 3.4.5 `extract_year_from_name`（`folders.py:126-133`）

```python
match = re.search(r'[\(\[](\d{4})[\)\]]', name)                 # 1) 括号内 4 位数字，无范围检查
if match: return int(match.group(1))
match = re.search(r'(?:^|[._\-\s])(\d{4})(?:[._\-\s]|$)',        # 2) 分隔符包围的 4 位数字
                  name.replace('1080p','').replace('2160p','').replace('720p',''))
if match:
    year = int(match.group(1))
    if 1888 <= year <= 2030: return year                         # 2) 才有 1888..2030 范围
return None
```

- 第 1 条**没有**范围检查：`(1234)` → 1234。
- 第 2 条先**字符串替换**删掉 `1080p`/`2160p`/`720p`（大小写敏感，所以 `1080P` 不会被删）。
  `name.replace` 是全局替换，`Show.1080p.2019` → `Show..2019` → 匹配到 `2019`。
- 分隔符集合 `[._\-\s]`，**不含** `/`、`(`、`)`、`[`、`]`。
- 实测：`'2019'` → 2019（`^`+`$` 都命中）；`'Show.2160p'` → None（`2160p` 被删掉，剩 `Show.`，没有 4 位数字）；
  `'Show.1080p.2019'` → 2019；`'1887.Trip'` → None（范围外）；`'2031.X'` → None。
- 金标 `extract_year_from_name.json` 31 例 + 36 个夹具目录名。

#### 3.4.6 `build_local_metadata`（`folders.py:136-144`）

```python
metadata = {}
nfo_path = find_nfo_file(folder)
if nfo_path:
    nfo_data = parse_nfo(nfo_path)
    if nfo_data: metadata["nfo"] = nfo_data      # 空 dict 不写键
year = extract_year_from_name(folder_name)
if year: metadata["detected_year"] = year
return metadata
```

- 键顺序：`nfo` 在前，`detected_year` 在后。
- 可能返回 `{}`（无 NFO、无年份）。
- `code` 参数**完全未被使用**（签名里有，函数体不引用）—— 死参数，Rust 保留签名形状但忽略。
- 基线效果：`parse_nfo` 恒空 → `nfo` 键永不出现 → `local_metadata` 退化为 `{'detected_year': N}` 或 `{}`。
  金标 `local_metadata.json` 36 个目录，每个都同时记录基线与 `expected_after_diff_045`。

#### 3.4.7 `detect_special_parent_levels`（`folders.py:147-152`）

见 Q4。补充：`folder_levels.replace("\\", "/")` 兼容 Windows 分隔符；每个 part 先 `strip()`
再过滤空串与 `"."`；`part.lower() in SPECIAL_DIR_NAMES`；命中即 `return "/".join(parts[:index])`。

### 3.5 `covers.find_local_episode_still`（`covers.py:156-173`）

```python
path = Path(video_path); folder = path.parent; stem = path.stem
if not folder.exists(): return None
candidates = []
for ext in IMAGE_EXTS:                    # set 遍历 ← 顺序不稳定
    candidates.append(folder / f"{stem}{ext}")
for marker in EPISODE_IMAGE_MARKERS:      # tuple，顺序稳定：cover → still → thumb
    for ext in IMAGE_EXTS:
        candidates.append(folder / f"{stem}.{marker}{ext}")
for candidate in candidates:
    if candidate.exists() and candidate.is_file(): return str(candidate)
return None
```

- **两步**：先 `{stem}.{ext}`，再 `{stem}.{marker}{ext}`。
- `IMAGE_EXTS = {".jpg", ".jpeg", ".png", ".webp"}`（4 项，`set`，`covers.py:7`）→ 同一 marker 有多扩展名时不稳定。
  实测：`v.jpg`+`v.png`+`v.webp`+`v.jpeg` 同时存在，8 个 seed 得到 `jpeg/jpeg/png/jpeg/jpg/jpeg/jpg/jpeg`。
- `EPISODE_IMAGE_MARKERS = ("cover","still","thumb")` 是 **tuple**（`covers.py:8`），顺序稳定。
  所以"有 cover 也有 still"时永远选 cover。
- 返回的是**绝对路径字符串**（`str(candidate)`）。
- 金标 `find_local_episode_still.json`：14 个合成场景（多候选的标 `ambiguous=true, result=null`）
  + 7 个夹具场景（稳定，是真正的金标值）。
- **Rust 目标**：`IMAGE_EXTS` 排序遍历（DIFF 候选 **S-02**）。

### 3.6 `subtitles.find_external_audio_tracks`（`subtitles.py:339-386`）

```
1. 查缓存（path 键，5 秒 TTL）→ 命中则深拷贝返回
2. folder 不存在 → []
3. video_episode = _extract_episode_number(stem)
   video_series  = _series_key(stem)
   single_video_folder = _count_video_files(folder) <= 1
   all_audio = _collect_external_audio_files(folder)      # 见下
4. 对每个 audio 文件打分（_related_file_match_score，:513-547）：
     120  stem 完全相同
     116  strip_language_suffix(stem) 相同
     100  归一化后相等
      96  归一化 + 去语言后缀相等
      90  归一化后以 video + " " 开头
      80  归一化后以 video 开头
      60+min(20, 4*交集数)  token 交集 >= max(1, min(3, |v_tokens|))
      88  集号相同且 series 互相包含
      72  集号相同
       0  其他
   **前置短路**（:522-527）：集号只要有一边有、另一边没有或不相等 → 直接 0
5. 单视频目录兜底：score<=0 且 single_video_folder 且同目录 且 audio 的 stem 无集号 → score=20
6. score>0 的按 (-score, name.lower()) 排序；同分保持收集顺序（Python sort 稳定）
7. 每项产出 {path, name, source:"external", language:_guess_lang(f),
              codec:后缀小写, format:同 codec, title:stem, is_external:True}
```

`_collect_external_audio_files`（`:427-455`）：

- 扫描目录 = `folder` 自身 + 对 `base in (folder, folder.parent)` 的每个
  `SUBTITLE_DIR_NAMES`（`Subs/subs/Subtitles/subtitles/Subtitle/subtitle/字幕`）子目录，
  再加上 `<那个子目录>/<folder.name>`（若存在）。
- 按 `(st_dev, st_ino)` 去重（`_path_identity`），失败时退化为 `str(path).casefold()`。
- **只收集 `AUDIO_EXTS = {.mka,.aac,.flac,.opus,.ac3,.eac3,.dts}`**，不递归子目录。
- 结果 `sorted(key=lambda p: (p.parent.name.lower(), p.name.lower()))`。

`_count_video_files`（`:478-482`）用的是 **`subtitles.VIDEO_EXTS`（16 项）**，比
`scanner` 用的 `title_match.VIDEO_EXTS`（11 项）多了 `.rm/.rmvb/.m2ts/.mts/.ogv`。
所以一个只放 `.rmvb` 的目录在这里算"有视频"，但扫描器根本不会扫它。

`_guess_lang`（`:602-618`）判定顺序：
`zh-cn`（`zh[-_ ]?cn|hans|sg` 或 token 命中 `chs/sc/hans/gb/简体`）→
`zh-tw`（`zh[-_ ]?tw|hant|hk` 或 `cht/tc/hant/big5/繁/繁体`）→
`zh`（`chi/zh/cn/中文/chinese`）→ `jpn` → `kor` → `eng` → `und`。

金标 `find_external_audio_tracks.json`：13 个合成打分场景 + 5 个字幕目录场景 + 28 个夹具视频。

**注意**：夹具里**没有任何外挂音轨文件**，所以 28 个夹具视频全部 `track_count=0`。
这不是遗漏：A4 的清单里没有外挂音轨，本卡的合成用例覆盖了全部打分分支。
E14/B7 若要真实夹具，需 A4 回填 `presets.json`。

---

## 4. 数据读写

### 4.1 读取

```sql
-- cleanup_deleted_files:865
SELECT id, path FROM movies WHERE media_root=?

-- run_scan_for_root → get_library_settings（database.py:1278-1288）
SELECT * FROM library_settings WHERE media_root = ?      -- 本卡只读 scraper / enabled

-- run_scan_for_root → scrape_for_library:519-525（不在本卡范围，列于此供 E4 参考）
SELECT DISTINCT id, code, folder_levels, path, ... FROM movies
WHERE media_root=? AND COALESCE(content_role, 'main') != 'special'

-- upsert_movie:184
SELECT id FROM movies WHERE path = ?
```

### 4.2 写入

**`upsert_movie`**（`database.py:181-279`）—— 完整 SQL 与 COALESCE 语义见 Q5。

**`cleanup_deleted_files`**（`scanner.py:901-903`）：

```sql
DELETE FROM movies WHERE id=?      -- 逐条，最后一次 commit
```

**`clear_library_scraped_data`**（`scanner.py:991-1003`）—— 越界，但要注意它带
`COALESCE(content_role,'main') != 'special'`。

### 4.3 `_normalize_special_movie_data`（`database.py:127-178`）

特殊集落库前的一层规范化，**在 `upsert_movie` 最开头执行**（`:182`）：

1. `content_role` 不是 `special` → 原样返回。
2. 否则算 `file_title`：`_file_title_from_path(path)` **或** `display_title` **或** `clean_title`
   **或** `title`，第一个真值。`_file_title_from_path` 取 basename 去后缀
   （`database.py:67-69`：`rsplit("/",1)[-1]` 再 `Path(...).stem`）。
3. 强制覆盖 35 个字段（`code/title/clean_title/display_title = file_title`；刮削字段全部 None；
   `cast/crew = "[]"`；`pending_review = 0`）。

**这条解释了金标里的一个反直觉结果**：`upsert_semantics.json` 的 `special_rescan_clears_scraped`
里 `title` 变成了 `"movie"` —— 因为归一化用 `_file_title_from_path` 优先，而夹具路径是
`/media/upsert/<name>/movie.mkv`，stem 就是 `movie`，把传入的 `title="NCED"` 覆盖掉了。
这是**基线行为**，Rust 必须复现（包括"路径优先于传入 title"这个优先级）。

### 4.4 storaged 命令草案（D3）

| 命令 | 入参 | 返回 | 所有者 |
|---|---|---|---|
| `scan.upsert_movie` | item dict（§3.1.2 的键集合）+ `replace: bool = false` | `{movie_id: int}` | scan → storaged |
| `scan.cleanup` | `{media_root, scanned_count: int\|null, probe_reason: str\|null}` | `{removed: int, skipped_reason: str\|null}` | scan → storaged |
| `scan.cleanup_report` | 同上，只算不删（供 `/api/scan/status` 预演） | 同上 | scan |

- `probe_reason` 由 scan 模块在**调用前**用 `mt-fs` 探测并传入；storaged 只按它做关卡 2 的短路。
- `scan.upsert_movie` 必须返回 `movie_id`，因为 `scrape_for_library` 与 `_apply_scraped_data` 需要它。
- 这两条都归 scan 的**列组**（`movie_local_fields` + `movie_content_role`），
  不得包含任何刮削列组字段（`title` 例外：主内容分支的 `title` 受 COALESCE 保护，属于本地字段组）。

### 4.5 事务边界

- `upsert_movie`：单条 UPDATE/INSERT + 可选 `created_at` UPDATE，一次 `commit`（`:278`）。
  **注意**：两条 UPDATE 不在显式事务里，中间失败会留下"字段已更新但 created_at 未更新"的中间态。
- `cleanup_deleted_files`：N 条 DELETE + 一次 commit。
- `run_scan_for_root`：**每条 upsert 一个事务**，不是整批一个。所以扫描中途崩溃会留下部分落库。
  这是 E4 实现"检查点恢复不重复落库"（`07-workstreams.md` E4 验收）时必须理解的基线：
  幂等性来自 `path` 唯一 + upsert，不来自事务。

---

## 5. 边界与异常

| 情形 | 行为 | 出处 |
|---|---|---|
| media_root 不存在 | `scan_media` 静默 `continue`；`run_scan_for_root` 仍然执行 cleanup（关卡 2 兜底） | `scanner.py:96` |
| media_root 是普通文件 | `Path.exists()` True → `os.walk` 产出空 → 0 条 → cleanup 关卡 3 | 实测 |
| media_root 无读权限（父目录不可读） | `os.walk` 产出空 → 关卡 3 | 实测 |
| 目录内无视频文件 | 不产出条目，且**不剪枝 `dirnames`**（DIFF-047） | `scanner.py:111` |
| 文件名无扩展名 | `Path(f).suffix` 为 `''`，不在 `VIDEO_EXTS` → 不算媒体 | `scanner.py:110` |
| 扩展名大写入 | `.suffix.lower()` → 命中（实测 `upper.MKV` 被扫到） | `scanner.py:110` |
| 文件是符号链接 | `os.walk` 默认 followlinks=False，但 `Path.is_file()` 会跟随；`sorted({folder/f})` 里的元素仍是链接路径 | 未在本卡实测，**E4 需补** |
| 文件夹 mtime 读取失败 | `folder_mtime=None` → 不写 `created_at` | `scanner.py:126-129` |
| NFO 无法解析 | `parse_nfo` 返回 `{}`，扫描继续 | `folders.py:81-82` |
| 封面候选不存在 | `find_cover_recursive` 返回 `None` → `cover_local=None` | `folders.py:63` |
| 剧照缺失 | 不写 `episode_still` / `episode_still_local` | `covers.py:173` |
| 外挂音轨目录不可读 | `_collect_external_audio_files` 的 `except OSError: continue` | `subtitles.py:453-454` |
| 外挂音轨缓存 | 5 秒 TTL，最多 256 项，超限淘汰最旧的 | `subtitles.py:382-385` |
| cleanup 时某行 `Path.exists()` 抛 OSError | 保留该行（"读不到 ≠ 已删除"） | `scanner.py:840-842` |
| `scanned_count=0` 但库里有行 | 关卡 3 skip | `scanner.py:878-884` |
| 同一 root 并发扫描 | 第二次立即返回 `{"queued": True}`，3 个键 | `scanner.py:917-921` |
| 扫描中请求取消 | 刮削后 break，`trigger` 不回写 `"queued"` | `scanner.py:959-963` |

---

## 6. 可疑行为

**状态说明**：DIFF-045 / 046 / 047 已被总协调批准（`09-diff-registry.md`），
本节的 S-xx 是**本卡新发现、尚未登记**的候选，需总协调决定。

| # | 现象 | 证据 | 建议 | DIFF 编号 |
|---|---|---|---|---|
| **DIFF-045** | `parse_nfo` 恒抛 TypeError → 任何 NFO 都返回 `{}`，`title`/`year`/`premiered`/`runtime` 永不生效 | A4 §4-1；`folders.py:78`；金标 `parse_nfo.json` 3 例全空 | **已批准**：Rust 用标准库等价解析，移除 `resolve_entities`；失败仍返回 `{}` | **DIFF-045（已批准）** |
| **DIFF-046** | `_detect_encoding` 把偶数长度 GBK 与全部 Big5 误判为 utf-16 | A4 §4-2；`subtitles.py:43-56` | **已批准**：BOM 优先 → 排除无 BOM utf-16 → utf-8 → gb18030 → big5 | **DIFF-046（已批准）** |
| **DIFF-047** | `should_skip_dir` 剪枝在 `if not media_files: continue` 之后 | A4 §4-3；`scanner.py:111` vs `:183`；金标 `scan_edge_cases.json` 的 bypassed/effective 对照 | **已批准**：剪枝移到 `media_files` 判定之前 | **DIFF-047（已批准）** |
| S-01 | `find_cover` / `find_nfo_file` 遍历 `set`，多候选时结果依赖 `PYTHONHASHSEED` | `folders.py:5-8,42,67`；实测同目录 `poster/fanart/cover.jpg` 在 seed=5 时选 `fanart.jpg`，其余 seed 选 `cover.jpg` | `COVER_NAMES` / `NFO_NAMES` 改为**有序常量**（按 A4 约定：poster → cover → folder → movie-poster → season-poster → banner → fanart → backdrop），遍历不再依赖 hash | 待登记 |
| S-02 | `find_local_episode_still` 遍历 `IMAGE_EXTS` set，多扩展名时结果依赖 hash | `covers.py:7,164-168`；实测 8 个 seed 得到 4 种不同结果 | `IMAGE_EXTS` 排序遍历（`.jpg → .jpeg → .png → .webp`），保留 marker tuple 顺序 | 待登记 |
| S-03 | `scan_media` 的 `filenames` 顺序（`readdir`）决定"无 code 时从哪个文件推导 code"，且**整个目录共用**第一个命中的 code | `scanner.py:115-122`；实测同目录 `ABP-123.mkv`/`SNIS-001.mkv`/`zzz.mkv` → 三者 code 都是 `ABP-123` | 排序后再尝试（`sorted(filenames)`），使结果与文件系统无关 | 待登记 |
| S-04 | `run_scan_for_root` 的 `queued` 补扫会把同一批文件再 upsert 一遍，`total` 变成两倍 | `scanner.py:966-969`、实测 `runs=2, total=2`（1 个文件） | 保留（幂等 upsert 无害），但 `total` 语义应写清：**它是"处理条目数"不是"文件数"** | 待登记 |
| S-05 | `parse_nfo` 的 `ET.parse` 默认允许 DTD 但不解析外部实体；`<xi:include>` 不展开 | `folders.py:78-80`；标准库行为 | Rust 用 `quick-xml` / `roxmltree` 时**显式禁用 DTD 与实体**，并在 spec 里说明"不解析外部实体"是有意选择（与 Python 一致） | 待登记（安全约束，非行为差异） |
| S-06 | `build_local_metadata` 的 `code` 参数完全未使用（死参数） | `folders.py:136` 签名 vs `:137-144` 函数体 | Rust 保留签名形状或直接省略；不改变行为 | 待登记（无害） |
| S-07 | `_missing_movie_ids` 对**空 path 行**的行为：`Path("").exists()` 为 False → 会被删 | `scanner.py:838`；`main.py:81-84` 每次启动 `DELETE FROM movies WHERE media_root=''`（F-08） | 归 DIFF-009（已批准），但 E4 要注意：`media_root=''` 的行在 cleanup 里也可能被删 | 见 DIFF-009 |
| S-08 | `subtitles.VIDEO_EXTS`（16 项）与 `scanner` 用的 `title_match.VIDEO_EXTS`（11 项）不一致 | `subtitles.py:20-23` vs `title_match.py:79` | 保留两份（`single_video_folder` 的判定语义依赖它）；在 spec 里注明，不要"顺手统一" | 待登记 |
| S-09 | `find_external_audio_tracks` 的缓存返回**深拷贝**，但 `_collect_external_audio_files` 每次重新 `iterdir` | `subtitles.py:341-343, 382` | 缓存键只含 path，不含 mtime/size → 5 秒内的文件变化不可见。Rust 保留 5 秒 TTL 语义（B7 规格会定） | 待登记 |
| S-10 | `scan_media` 对 `base.exists()` 为假**静默跳过**，不写日志、不报错 | `scanner.py:96` | Rust 保持静默（否则每次卸载挂载点都会刷日志），但 `run_scan_for_root` 的结果里 `total=0` 且 `cleanup_skipped` 非空，用户仍能看出问题 | 待登记 |

### 6.1 DIFF-045 / 046 / 047 在**本规格**中的区分方式

这三条已批准，金标必须被 DIFF 放行。本规格与金标的约定是：

| DIFF | 金标记录什么（基线） | 本规格写的 Rust 目标 | 对比时如何放行 |
|---|---|---|---|
| **DIFF-045** | `parse_nfo.json` 的 `results[].baseline_parse_nfo` **恒为 `{}`**；`local_metadata.json` 的 `baseline_local_metadata` 无 `nfo` 键 | §3.4.4 + `parse_nfo.json` 的 `expected_after_diff_045`：Rust **能解析**，字段表见 §3.4.4 | harness 对 `local_metadata.nfo` 与 `parse_nfo` 的返回值按 `expected_after_diff_045` 判定，不按 `baseline_*` 判定。损坏 NFO 两侧都必须是 `{}` |
| **DIFF-046** | 本卡**不记录**（`find_external_audio_tracks` 不解码内容），归 B7 | 见 B7 `specs/subtitles.md` | 由 B7 的金标 + DIFF-046 规则放行 |
| **DIFF-047** | `scan_edge_cases.json` 的 `skip_dir_bypassed`（**3 条，含 `.hidden`/`__MACOSX`**）与 `skip_dir_effective`（**2 条**） | §3.4.1 的对照表：Rust 两个布局都应剪枝（bypassed → **1 条**） | 对 `skip_dir_bypassed` 与 `skip_dir_parent_has_video_only_in_subdir` 两个布局，按"Rust 少了 `.hidden`/`__MACOSX` 条目"放行；`skip_dir_effective` 两侧必须完全一致 |

**写法原则**（供后续卡遵循）：金标文件里**同时**保存两个键 —— `baseline_*`（Python 实际输出）
与 `expected_after_diff_0xx`（Rust 目标）。这样：
1. 金标仍然可以用冻结的 Python 生成，不需要手工编辑；
2. 对比工具读 `expected_after_diff_0xx`，读不到时回落到 `baseline_*`；
3. 任何人都能一眼看出"这是 bug 还是目标"，不会把两件事混起来。

---

## 7. 金标说明

### 7.1 输入集合

| 输入 | 用途 | 理由 |
|---|---|---|
| `fixtures/media/`（46 文件 / 36 目录，`MANIFEST.json` sha256 = `d78b5e54…44532`） | `scan_items` / `walk_order` / `special_roles` / `cover_and_nfo_lookup` / `local_metadata` / `parse_nfo` / `find_local_episode_still` / `find_external_audio_tracks` / `scan_run` | A4 的正式夹具，覆盖中文路径、发布组命名、JAV 番号、`[tmdbid=]`、长文件名、根级 `sp`、嵌套 `sp`、Season 目录、NFO、poster/fanart、剧照、4 种外挂字幕、跳过目录的 bypassed/effective 对照 |
| 合成布局（`scan_edge_cases.json`，12 个） | 根级 `sp` 三种变体、空目录、视频扩展名矩阵、根级散文件、22 个特殊目录名 | 夹具无法表达空目录（git 不跟踪）与需要成对对照的剪枝布局 |
| 合成目录（`find_local_episode_still.json` 14 个 / `find_external_audio_tracks.json` 18 个） | 剧照候选顺序、音轨打分矩阵 | 夹具只有一个剧照、没有外挂音轨 |
| 临时数据库（`upsert_semantics.json` 8 场景 / `cleanup_matrix.json` 21 场景 / `scan_run.json`） | 落库语义与清理保护 | 需要构造精确的行数/缺失比例/根状态 |

**mtime 必须先修复**：`scan_media` 用目录 mtime 推导 `created_at`（`scanner.py:181`），
git 不保存 mtime，所以脚本在扫描前调用等价于
`python3.11 rust/tools/fixture-gen/generate.py --out fixtures/media --restore-mtimes` 的复原流程，
并**断言**每个目录的 mtime 都等于 `1577836800`，否则直接退出。

**已知夹具缺口**：`Edge Cases/空目录` 是空目录，git 无法跟踪，`git clone` 后消失。
脚本把它记为 `fixtures.absent_directories` 并继续（它不产出任何条目，对金标无影响）；
"空目录不产条目"由合成布局 `empty_directories` 覆盖。**A4 需要知道这个缺口**。

### 7.2 输出格式

19 个 JSON，全部 `sort_keys=True`、`ensure_ascii=False`、`indent=1`、UTF-8、结尾 `\n`：

| 文件 | 内容 |
|---|---|
| `constants.json` | 4 个模块的全部常量（排序后） |
| `cleanup_constants.json` | 清理保护的两个常量 + `CleanupResult._fields` |
| `walk_order.json` | 24 个条目的产出顺序 + 19 个文件夹的访问顺序 |
| `raw_readdir_order.json` | `os.walk` 的原始产物（每目录的 `dirnames`/`filenames` 原序） |
| `scan_items.json` | 24 个 item 的 21 个字段 + `present_keys`/`absent_keys` + 全局 `key_presence` |
| `special_roles.json` | 2 条特殊集 + 22 条主内容 + 内嵌 `detect_special_parent_levels` |
| `created_at_timezone.json` | mtime、7 个时区的渲染结果、结论 |
| `should_skip_dir.json` | 21 例 |
| `detect_special_parent_levels.json` | 48 例 |
| `extract_year_from_name.json` | 31 例 + 36 个夹具目录名 |
| `cover_and_nfo_lookup.json` | 36 个目录的 `find_cover` / `find_nfo_file` / `find_cover_recursive` + 候选计数 |
| `parse_nfo.json` | 3 个 NFO 的基线与 `expected_after_diff_045` |
| `local_metadata.json` | 36 个目录的基线与 `expected_after_diff_045` |
| `find_local_episode_still.json` | 14 合成 + 7 夹具 |
| `find_external_audio_tracks.json` | 13 打分 + 5 字幕目录 + 28 夹具视频 |
| `upsert_semantics.json` | 8 场景 × 47 列 |
| `cleanup_matrix.json` | 21 场景 + 5 个关卡定义 |
| `scan_edge_cases.json` | 12 个合成布局 |
| `scan_run.json` | 完整 `run_scan_for_root` 的返回值 + 24 行落库结果（按 id 顺序） |
| `MANIFEST.json` | 19 个输出文件的 sha256、`aggregate_sha256`、基线 commit、7 个源文件 sha256、夹具状态 |

JSON 片段（`scan_items.json` 的单条）：

```json
{
  "index": 18,
  "path": "fixtures/media/Anime/葬送的芙莉莲/Season 1/葬送的芙莉莲 S01E01.mkv",
  "code": "S-01",
  "title": "葬送的芙莉莲",
  "folder_levels": "Anime/葬送的芙莉莲/Season 1",
  "cover_local": "fixtures/media/.../葬送的芙莉莲 S01E01.still.jpg",
  "media_root": "fixtures/media",
  "local_metadata": "{\"anime_naming\": {\"clean_title\": \"葬送的芙莉莲\", \"episode\": 1, \"episode_label\": \"EP01\", \"display_title\": \"葬送的芙莉莲 - EP01\"}}",
  "clean_title": "葬送的芙莉莲",
  "episode_number": 1,
  "display_title": "葬送的芙莉莲 - EP01",
  "external_audio_tracks": "[]",
  "content_role": "main",
  "special_parent_levels": null,
  "tmdb_type": "tv",
  "tmdb_episode": 1,
  "tmdb_season": 1,
  "episode_still": "fixtures/media/.../葬送的芙莉莲 S01E01.still.jpg",
  "episode_still_local": "fixtures/media/.../葬送的芙莉莲 S01E01.still.jpg",
  "release_date": null,
  "duration": null,
  "created_at": "2020-01-01 00:00:00",
  "present_keys": [ "..." ],
  "absent_keys": [ "release_date", "duration" ],
  "extra_keys": []
}
```

### 7.3 生成命令

```bash
# 1) 必须先修复夹具 mtime（git 不保存 mtime；不修则 created_at 随 checkout 漂移）
python3.11 rust/tools/fixture-gen/generate.py --out fixtures/media --restore-mtimes

# 2) 生成金标（隔离模式、UTC、离线）
PYTHONPATH=backend TZ=UTC MT_NET_OFFLINE=1 \
  python3.11 -I tools/golden/scan.py --out fixtures/golden/scan/
```

脚本会自己再做一次 mtime 复原并断言（所以只跑第 2 步也不会出错），
同时断言 `TZ=UTC`、`MT_NET_OFFLINE=1` 与 `MANIFEST.json` 的 sha256。

### 7.4 两次生成的 sha256

```
run 1: aggregate_sha256 = e2bb2d6051d6f57a5808ee1d44ac88f37f294fe9056ee840ed3303fad8b42d76
run 2: aggregate_sha256 = e2bb2d6051d6f57a5808ee1d44ac88f37f294fe9056ee840ed3303fad8b42d76
diff -r（19 个 dataset + MANIFEST.json）：无差异
```

逐文件 sha256 见 `fixtures/golden/scan/MANIFEST.json` 的 `output_sha256`。

在此之前还跑过三次（`/tmp/gr1`、`/tmp/gr2`、`/tmp/gr3`）验证确定性，三次 `aggregate_sha256`
均为 `b09050af8475f2b283c29d1ace25d138d05f150435c1763dd9ccb6a25b3b24c2`；之后新增
`scan_edge_cases` dataset，最终值变为 `e2bb2d60…b42d76`。

### 7.5 金标如何被消费（E3 / E4）

| dataset | 消费方 | 比较方式 |
|---|---|---|
| `constants` / `cleanup_constants` | E3 / E4 | 逐字段相等 |
| `walk_order` / `raw_readdir_order` | E4 | 见 §3.1.3；`raw_readdir_order` 是**输入**，不是断言 |
| `scan_items` / `special_roles` | E4 | 按 `path` 对齐，逐字段（`local_metadata` 按字符串比较） |
| `created_at_timezone` | E4 | 断言 `TZ=UTC` 时的值，并跑 §Q2 的 7 个时区探针 |
| `should_skip_dir` / `detect_special_parent_levels` / `extract_year_from_name` | E3 | 逐例相等 |
| `cover_and_nfo_lookup` | E3 / E11 | 逐目录；`cover_name_candidate_count > 1` 直接判夹具失败 |
| `parse_nfo` / `local_metadata` | E3 | 按 `expected_after_diff_045`（DIFF-045） |
| `find_local_episode_still` | E11 | 夹具场景逐条；`ambiguous=true` 的合成场景只断言"落在候选集合内" |
| `find_external_audio_tracks` | E14 | 打分合成场景逐条；夹具 28 条全部 0 轨 |
| `upsert_semantics` | D3 / E4 | 逐列；`updated_at` 归一到 `<now>` |
| `cleanup_matrix` | E4 | `removed` + `skipped_reason` 逐场景 |
| `scan_edge_cases` | E4 | 按 `relative_path` 集合比较；`skip_dir_bypassed` 按 DIFF-047 放行 |
| `scan_run` | E4 | `result` 逐键；`rows_in_insert_order` 按 `path` 对齐，`updated_at` 归一 |
