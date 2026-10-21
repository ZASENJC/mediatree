# Spec B3a · 元数据编排（数据源选择、回退顺序、放行判定、缓存与并发）

- 规格探索者：B3a（spec-explorer，独立 agent）
- 基线 commit：`7975fff6be395f3505728a189ac67b1c86ff1b74`
- 对应实现卡：**E10a**（metadata 编排，《07-workstreams.md》把 E10 拆为 E10a 编排 / E10b 手动与应用 / E10c 插件管理 / E10d TMDB 透传）；依赖 E6（plugin-runner + WIT 宿主）、B3b（字段合并）、B4 / B5（数据源）
- 金标：`tools/golden/metadata_orchestration.py` → `fixtures/golden/metadata_orchestration/`（14 个 dataset）
- 状态：草稿（待 E10a 实现者与契约负责人评审）

> **本规格只覆盖"编排"**：决定调用哪个数据源、按什么顺序、什么条件下放弃、缓存是否命中、特殊集是否参与、并发上限如何叠加。
> **字段合并**（`_apply_scraped_data` 的 COALESCE / NULLIF 语义、封面缓存键、`match_episodes_in_folder` 的逐集 UPDATE）属于 **B3b**；**手动刮削与应用结果**（`rescrape_movie_manual` / `rescrape_folder_manual` / `apply_folder_scrape_result` 的入参与错误）属于 **B3c**。本规格只在需要说明"编排在何处交接"时引用它们的函数名与行号。

---

## 0. 六个关键问题的结论（先给答案）

### Q1 · 回退链的精确结构

**结论：库级链条是"一到两个名字"的极短列表，真正的跨源顺序藏在被调用者的 `full_scrape` 里。`auto` 是一个不透明步骤。**

`build_fallback_chain(preferred)`（`scanner.py:198-221`）的完整分支表（输入已先过 `normalize_scraper_name`，`scanner.py:187-195`）：

| `preferred`（规范化后） | 返回链条 | 出处 |
|---|---|---|
| `none` | `[]` | `scanner.py:200-201` |
| `javdatabase` | `["javdatabase"]` | `:202-203` |
| `auto` | `["auto"]` | `:204-205` |
| `tmdb_movie` | `["tmdb_movie"]` | `:206-207` |
| `tmdb_tv` | `["tmdb_tv"]` | `:208-209` |
| `tmdb_collection` | `[]` | `:210-211` |
| `bangumi` | `["bangumi"]` +（`tmdb_tv` 可用则 `"tmdb_tv_search"`）+（`tmdb_movie` 可用则 `"tmdb_movie_search"`） | `:212-218` |
| 已启用的第三方插件名 | `[preferred]` | `:219-220` |
| 其他（未知名字） | `["auto"]` | `:221` |

三个非常容易写错的点：

1. **`tmdb_movie` / `tmdb_tv` 自身也带内部回退**。`TMDBScraper.full_scrape`（`scrapers/tmdb_scraper.py:61-163`）的顺序是
   `IMDB ID 精确`（`:82-100`）→ `TMDB ID 精确`（含"库里已存的 tmdb_id"兜底，`:107-133`）→ `TMDB 标题搜索`（`:143-146`）→ **`Bangumi` 兜底**（`:149-160`）。
   所以库级链条只有一项，但一次 `tmdb_movie` 失败可能已经触发了 4 个不同的上游。
2. **`auto` 的链条**（`scrapers/auto_scraper.py:19-101`）：
   `IMDB ID`（`:38-50`，找到即 `break` 且不再看别的名字）→ `TMDB ID`（`:52-66`，含 `infer_tmdb_media_type` 的 movie/tv 推断，`:117-177`）→ **`TMDB 标题搜索`**（`:79-83`）→ **`Bangumi`**（`:87-98`）。
   与 `tmdb_movie` 的关键差别：**`auto` 先 TMDB 标题搜索、后 Bangumi；`tmdb_movie` 相反**。
3. **`bangumi` 的链条**（`scrapers/bangumi_scraper.py:46-...`）：`Bangumi 动画/all 搜索`（`:71-110`）→ **`Bangumi type=6`（三次元剧集）**（`:116-160`）→ **别名回退**（`:162-199`）→ 详情；库级链条再追加 `tmdb_tv_search` / `tmdb_movie_search`（`scanner.py:212-218`），后者走 `tmdb_title_search`（`scrapers/tmdb_scraper.py:218-395`，内部还有 `best` 未命中的别名回退 `:319-372`）。

**"第几步成功"的可观察位置**：`scanner.py:692-696` 的 `applied source=... source_id=...` 日志；数据库中落 `scraper_source` / `source_id` / `tmdb_id`（B3b 负责列语义）。金标 `fixture_ladder.json` 逐档记录 `observed.scraper_source`。

**中止条件（逐层）**：

| 层 | 继续下一步的条件 | 出处 |
|---|---|---|
| 库级 `for sb in chain` | `data` 为空 **或** `data["title"]` 为空 → `continue`；否则进入放行判定，放行则 `break` | `scanner.py:661-663`、`:738-739` |
| 库级 `for sb in chain` | 放行判定为假 → 记日志 `title mismatch ... trying fallback` 后继续 | `scanner.py:740` |
| 库级 `for sb in chain` | 任一异常 → `except Exception` 记 `logger.exception` 后**继续下一个**（不中断整批） | `scanner.py:741-745` |
| `_apply_scraped_data` 成功 | 立即 `break`，不再试后续源（即使后面的源更好） | `scanner.py:738-739` |
| `auto` | IMDB 命中即 `return`；TMDB ID 命中即 `return`；TMDB 标题命中即 `return`；Bangumi 命中即 `return`；全失败返回 `None` | `auto_scraper.py:49,62,83,98,101` |
| `tmdb_movie` / `tmdb_tv` | 同上，逐级 `return` | `tmdb_scraper.py:94,130,146,158,163` |
| `tmdb_title_search` 内部 | 每个 query × 每种 media_type（`tmdb_tv` + `tmdb_movie` 并发）只要拿到 `best` 就跳出所有循环 | `tmdb_scraper.py:290-317` |
| `javdatabase` | 无跨源回退；`code` 为空 / 解析不出即 `None` | `javdatabase_scraper.py:60-77`、`javdb.py:235-243` |

**`normalize_scraper_name` 的降级链**（`scanner.py:187-195`）：`"tmdb"` → `"tmdb_movie"`；`is_builtin_scraper_available_sync(value)` 真 → 原值；`is_enabled_plugin_name_sync(value)` 真 → 原值；否则 → `default_scraper_name_sync()`。
`default_scraper_name_sync()` 的顺序是 `auto` → `tmdb_movie` → `tmdb_tv` → `tmdb_collection` → `bangumi` → `javdatabase` → `none` → 已启用插件 → `"none"`（`scraper_plugins.py:126-141`）。金标 `chain_under_plugin_states.json` 的 7 个状态逐条记录了这个降级。

### Q2 · "刮削结果放行"的判定条件

**结论：五项的短路 OR，`javdatabase` 独占第一项；`_exact_match` 与 `_search_match_passed` 是插件返回布尔结果的唯一通道。**

精确布尔表达式（`scanner.py:664-670`，库级；`scanner.py:1104-1110` 是单电影重刮的同一表达式）：

```
passed = (
    sb == "javdatabase"
    or bool(data.get("_exact_match"))
    or bool(data.get("_search_match_passed"))
    or title_matches(data.get("title", ""), search_name, code)
    or title_matches(data.get("original_title", ""), search_name, code)
)
```

语义：

| 字段 | 谁置 `True` | 语义 | 出处 |
|---|---|---|---|
| `sb == "javdatabase"` | 链条步骤名本身 | javdatabase **不做**标题匹配：番号命中即放行 | `scanner.py:665`；`scrape_result_to_legacy(result, exact=True)`（`javdatabase_scraper.py:77`） |
| `_exact_match` | `scrape_result_to_legacy(..., exact=True)` 透传 | 来源侧已经**按 ID 精确命中**：IMDB / TMDB ID / 合集 ID / javdatabase 番号 | `scrapers/utils.py:100`；置 true 的调用点：`tmdb_scraper.py:94,130`、`auto_scraper.py:131,146,153,165,170,173,175,204`、`javdatabase_scraper.py:77` |
| `_search_match_passed` | `tmdb_title_search` 末尾、`BangumiScraper.full_scrape` 末尾 | 结果是**按标题搜索**并已通过候选匹配（或"放宽接受"），但**不一定**与本地名再匹配一次 | `tmdb_scraper.py:393-395`、`bangumi_scraper.py:207-209` |
| `title_matches(title, search_name, code)` | 运行时计算 | 把结果标题与**本地搜索名**做多策略匹配（clean / 子串 / CJK / romaji / alpha token / 番号） | `title_match.py:287-337` |
| `title_matches(original_title, ...)` | 运行时计算 | 同上，用原始标题再试一次 | 同上 |

**必须先过的两道门**（在谓词之前，`scanner.py:661-663`）：

1. `data` 为假值 → 视为"no result"。
2. `not data.get("title")` → 视为"no result"（即使 `original_title` 有值）。

**"放宽接受"会额外打标**（`scanner.py:712-736`）：当结果**只**靠 `_search_match_passed` 通过、`_exact_match` 为假、两个 `title_matches` 都为假时，写入
`pending_review=1` + `review_candidates=<JSON>`（字段固定 7 个：`search_name` / `code` / `matched_title` / `matched_original_title` / `scraper` / `source_id` / `source`），且这个 UPDATE **按 `folder_levels=? AND media_root=?` 全量打标**，没有 `content_role` 过滤（DIFF-019 已就此登记，属于 catalog 查询侧的修复；本卡按 Python 行为记录）。

金标 `accept_predicate.json` 用 17 个用例把这条表达式及其副作用（是否进入 `_apply_scraped_data`、是否 `pending_review=1`）逐条固定下来。

### Q3 · `bypass_cache` 的传播路径

**结论：只有一个 ContextVar，六个"递归自调用"入口设置它；自动扫描（startup / watcher）**不**绕过缓存，手动扫描与全部手动刮削动作**都**绕过。**

实现：`scraper_cache_policy.py:8` 一个 `ContextVar[bool]`（默认 `False`），`bypass_scraper_cache()` 是 `@contextmanager`（`:15-21`），读取点只有三处：

| 读取点 | 位置 | 作用 |
|---|---|---|
| `get_scraper_cache` | `database.py:1405-1408` | 命中 bypass → 直接返回 `None`（**只跳过读**） |
| `javdb._get_cached` | `javdb.py:56-58` | 同上（`javdb_cache` 表） |
| `BaseScraper.cached_task` | `scrapers/base.py:161-162` | 命中 bypass → **不**走进程内 single-flight，直接 `await factory()` |

**写入不受 bypass 影响**：`set_scraper_cache`（`database.py:1430-1440`）与 `javdb._set_cache`（`javdb.py:79-89`）都没有 bypass 判断。金标 `none_and_cache_policy.json` 的 `cache_policy.sequence` 实测：`bypass` 内写入的 `written-under-bypass` 仍然可读。

**六个设置点**（全部是"设标志 + 用 `bypass_cache=False` 递归自己"）：

| 入口 | 默认值 | 出处 |
|---|---|---|
| `run_scan_for_root` | `trigger == "manual"` | `scanner.py:908-913` |
| `rescrape_movie` | `True` | `scanner.py:1015-1018` |
| `rescrape_movie_manual` | `True` | `scanner.py:1179-1197` |
| `rescrape_folder` | `True` | `scanner.py:1369-1372` |
| `rescrape_folder_manual` | `True` | `scanner.py:1541-1557` |
| `apply_folder_scrape_result` | `True` | `scanner.py:1648-1666` |

**触发方式 → trigger → 是否用缓存**（金标 `entry_points.json` + `cache_reuse.json`）：

| 入口 | trigger | 用缓存 | 依据 |
|---|---|---|---|
| 启动扫描 `run_startup_scan` | `startup` | **用** | `main.py:100`；`scanner.py:909-910` 只对 `manual` 开 bypass |
| 手动扫描 `GET /api/scan` | `manual` | **不用** | `main.py:184` |
| watcher → `AutoScrapeScheduler` | `watcher` | **用** | `watcher.py:98,127,135` |
| 扫描中再次排队 | `queued` | **用** | `scanner.py:969` |
| 单电影重刮 / 手动刮削 / 文件夹重刮 / 手动应用 | `manual` | **不用** | 六个设置点 |

**实测证据**（`cache_reuse.json`，两个已刮削文件夹连跑三次，中间只清空被刮削的列、保留 `scraper_cache`）：
`run1` 发 6 个请求（4 命中 / 2 落空，落空是没录制的封面与 image URL）；`run2`、`run3` 都只发 2 个请求、**上游元数据请求为 0**，且两次都写出 2 行完整数据。这就是"自动扫描用缓存"的可执行定义。

**注意 ContextVar 的边界**（`none_and_cache_policy.json` 的 `notes.contextvar_leaks_across_tasks`）：
`bypass_scraper_cache()` 只对**同一 asyncio task** 有效。六个入口靠"普通 `await` 递归调用自己"把 ContextVar 带进内层，这成立；但任何用 `asyncio.create_task` 派生出去的子任务**不会**继承写入后的值（默认 `False`）。Rust 必须把 `ScrapeContext.bypass_cache` 变成显式参数（`00-decisions.md` 优化项 7），不能复刻 ContextVar。

### Q4 · 特殊集是否参与刮削

**结论：完全不参与——在 SQL 层就被过滤掉了，而不是在循环里 `continue`。**

- `scrape_for_library` 的取数 SQL（`scanner.py:519-525`）带 `AND COALESCE(content_role, 'main') != 'special'`，所以 `content_role='special'` 的行**根本不会进入 `folder_rows`**，也就不会出现在 `progress.total` 里。
- 循环内确实**还有**一个过滤，但它是"空 `folder_levels`"（`scanner.py:585-590`），不是特殊集。`01-findings.md` §5 说"嵌套的 `sp` 不参与刮削"，机制就是上面这条 SQL。
- B2 已经把 `content_role` 的判定（根级 `sp` 整个子树跳过 / 嵌套 `sp` 标 `special`）写在 `specs/scan.md` §Q4；本规格只确认刮削侧的消费方式。

**单电影入口则会**显式拒绝特殊集（不是跳过，而是报错）：
`rescrape_movie` → `{"ok": False, "error": "Special content does not support scraping"}`（`scanner.py:1030-1031`）；
`rescrape_movie_manual` → 同一文案（`scanner.py:1209-1210`）。
这两条经路由转成 **HTTP 400**（`main.py:429-433`、`:437-447`），文案就是 `detail` 的值。

**`javdatabase` 的额外规则**（01-findings 的"不应为特殊集运行"）：

1. 库级前置门：`ensure_javdatabase_allowed(media_root)`（`scanner.py:235-242`）= 库设置存在 **且** `normalize_scraper_name(scraper) == "javdatabase"` **且** `enabled` 为真。空 `media_root` → `False`。金标 `entry_points.json` 与 `constants.json` 记录了它的三个否定分支。
2. 行级前置门：`_explicit_jav_code_flag(movie)` 读 `local_metadata["jav_code_explicit"]`，**严格等于 `False` 时直接返回 `None`**（`javdatabase_scraper.py:71-72,151-165`）。这个字段由 `scan_media` 在 `use_javdatabase_policy` 时写入（`scanner.py:148-149`），值为 `bool(jav_code)`；`jav_code` 来自 `extract_jav_code`（要求"字母 2+ / 数字 2-6"且有边界，`title_match.py:218-227`）。
3. 特殊集被第 1 条的 SQL 排除，所以"javdatabase 不为特殊集运行"是**两条规则的合成结果**，不需要第三条判断。
4. `search_for_scrape` 里的 javdatabase 还有一次独立门禁（`scanner.py:1489-1493`），失败抛 `ValueError`，路由转 400（`main.py:473-476`）。

### Q5 · 并发模型

**结论：三层，互相独立；库内并发与全局并发**嵌套**获取，`scraper_api_concurrency` 是第三层（每个数据源模块一个信号量，导入时快照）。每库串行化靠一把 `asyncio.Lock`。**

| 层 | 配置项 | 默认 | 实现 | 生效范围 |
|---|---|---|---|---|
| L1 库内并发 | `scrape_concurrency_per_library` | `8`（`config.py:64`） | `per_library_sem = asyncio.Semaphore(_bounded_int(..., 4))`（`scanner.py:545-546`） | 一个 `scrape_for_library` 调用内 |
| L2 全局并发 | `scrape_global_concurrency` | `16`（`config.py:65`） | 进程级单例 `_get_global_scrape_semaphore()`（`scanner.py:58-64`），在 `scrape_for_library` 里 `global_sem = _get_global_scrape_semaphore()`（`scanner.py:547`） | **同一进程内所有媒体库共享** |
| L3 上游 API 并发 | `scraper_api_concurrency` | `8`（`config.py:66`） | 每模块一个 `asyncio.Semaphore(max(1, ...))`：`tmdb.py:12`、`bangumi.py:10`、`javdb.py:15` | 每个数据源各自计数 |

**嵌套获取**（`scanner.py:641-642`）：
```python
async with per_library_sem:
    async with global_sem:
```
两层都拿到才发请求，因此**实际并发 = `min(L1, L2)`**。实测（`concurrency.json`，10 个文件夹、假抓取器记录同时在飞的数量）：

| L1 | L2 | 实测最大在飞 | 进度里报告的 `per_library_concurrency` / `global_concurrency` |
|---|---|---|---|
| 8 | 16 | **8** | 8 / 16 |
| 2 | 3 | **2** | 2 / 3 |
| 4 | 2 | **2** | 4 / 2 |
| 1 | 100 | **1** | 1 / 100 |
| 100 | 1 | **1** | 100 / 1 |
| 0 | 0 | **1** | 1 / 1（`_bounded_int` 把 `<=0` 夹到 1） |
| `None` | 8 | **4** | 4 / 8（非整数落回默认 4） |
| `"abc"` | 8 | **4** | 4 / 8 |

**`_bounded_int(value, default, minimum=1)`**（`scanner.py:50-55`）：`int()` 失败 → `default`；再 `max(minimum, ...)`。L1 的 default 是 `4`（`scanner.py:545`），L2 的 default 是 `8`（`scanner.py:60`）——**与 config 的字段默认值（8 / 16）不是一回事**，只在运行时值非法时才体现。

**`_get_global_scrape_semaphore` 的重建语义**（`scanner.py:58-64`）：把当前 `settings.scrape_global_concurrency` 与缓存的 `_global_scrape_limit` 比较，不同就**新建**信号量。后果：改配置后，已经在用旧信号量的 `scrape_for_library` 会继续用旧的，直到它再次读取。Rust 里这就是一个带 generation 的 `Arc<Semaphore>` 的替换问题。

**L3 是导入时快照，改配置不生效**（`tmdb.py:12`、`bangumi.py:10`、`javdb.py:15` 都是模块级 `asyncio.Semaphore(max(1, settings.scraper_api_concurrency))`）。实测见 `none_and_cache_policy.json` 的说明与 §5 的 "stale snapshot" 用例。

**每库串行化**：
- `_scan_locks: dict[str, asyncio.Lock]`（`scanner.py:42`、`_scan_lock_for` `:799-804`），`run_scan_for_root` 在 `async with lock:` 内跑完整的 scan→upsert→cleanup→scrape（`scanner.py:927-970`）。
- 已在跑时：`_scan_pending.add(media_root)` 并**立即返回** `{"queued": True, ...}`（`scanner.py:918-921`），不是等待。
- 循环末尾若发现 `_scan_pending`，**只再跑一轮**（`trigger` 改成 `"queued"`，`scanner.py:966-969`）。
- **注意**：`scrape_for_library` 本身**不**获取这把锁，它是被 `run_scan_for_root` 在锁内调用的（`scanner.py:957`）。直接调用 `scrape_for_library`（测试、脚本）不会串行化。
- 写串行化是另一把更粗的锁：`_sqlite_write_semaphore = asyncio.Semaphore(1)`（`scanner.py:47`），在 `_apply_scraped_data`、`cleanup_deleted_files`、`upsert_movie` 循环外获取（`scanner.py:690-691`、`:948-951`、`:703-706`）。它与 L1/L2 **正交**：拿到 L1/L2 的协程仍可能在写锁上排队。

**watcher 侧的第四层**：`AutoScrapeScheduler.max_concurrent = MAX_CONCURRENT_AUTO_SCRAPES = 3`（`auto_scrape.py:15,98-99`），超过就**丢弃**该 root 并只打一条 warning（`auto_scrape.py:132-141`）。这与 L1/L2 完全无关，且是 DIFF-005 的修复目标。

**javdatabase 的请求间隔**：`javdb._rate_limit`（`javdb.py:24-32`）用 `time.monotonic()` 与 `_req_lock` 做**进程级串行**，间隔是内部策略 `javdb_request_interval = 3.0 s`（`config.py:59`，且被 `_apply_internal_scraper_policy_defaults` 强制覆盖，`config.py:83-85`）。它叠加在 L3 前面（`_limited_get`，`javdb.py:34-37`）。

### Q6 · `none` 刮削器的行为

**结论：分三件事，且三件事都不完整——(a) 路由层取消标志 + 清空；(b) `scrape_for_library` 早退；(c) 清空范围不含 `pending_review`，取消是协作式的且会被清空动作自己抹掉。**

**(a) 路由层**（`main.py:277-281`，`api_save_library_setting`）：
```python
scraper = (data.get("scraper") or "").strip().lower()
if scraper == "none":
    request_cancel_scan(data["media_root"])
    await clear_library_scraped_data(data["media_root"])
```
- 顺序：先 `save_library_settings(data)`（`main.py:275`），**后**判断并处理。
- `request_cancel_scan` 只是 `_cancel_scans.add(media_root)`（`scanner.py:807-809`）；**不打断在飞的 await**，只在 `process_folder` 的**开头**检查一次（`scanner.py:572-577`）。
- `clear_library_scraped_data`（`scanner.py:982-1012`）做的事：
  1. 单条 UPDATE 清空 24 个已刮削列（`scanner.py:991-1003`：`title/actress/release_date/duration/cover_local/cover_remote/fanart_local/javdb_*/tmdb_*/scraper_source/source_id/bangumi_id/javdb_id/original_title/overview/scraper_raw/episode_*/cast/crew`）；
  2. 条件 `WHERE media_root=? AND COALESCE(content_role,'main') != 'special'`——**特殊集不被清空**；
  3. `_cancel_scans.discard(media_root)`（`scanner.py:1007`）——**把刚设的取消标志删掉**；
  4. `_scan_progress.pop(media_root, None)`（`scanner.py:1008`）——进度条目消失。

**因此实际语义是**（金标 `none_entry.json` 实测）：
- `cancel_flag_after_request = True`、`cancel_flag_after_clear = False`（标志被自己的清理抹掉）；
- 已经在 `process_folder` 内部（已过检查点）的协程会**继续把结果写回**（实测：清空后 `written` 从 0 变 6，见 §5 E-3）；
- 因为标志被抹掉，`scrape_for_library` 结尾**不会**走 `status="cancelled"` 分支（`scanner.py:772-784`），而是走 `status="done"`（`:786-796`）；
- 清空**不覆盖** `pending_review` / `review_candidates` / `clean_title` / `display_title` / `episode_number` / `genre` / `keywords` / `studios` / `tagline` / `status` / `content_rating`。金标 `none_entry.observed.rows` 显示 `pending_review` 仍为 1、`review_candidates` 仍在。
- 特殊集行的所有列保持不变（`special` 行 `title="Special"`、`duration=90`、`cover_remote` 都在）。

**(b) `scrape_for_library` 早退**（`scanner.py:507-513`）：
```python
lib_setting = await get_library_settings(media_root)
scraper = lib_setting.get("scraper", "auto") if lib_setting else "auto"
if scraper == "none":
    _set_scan_progress(media_root, status="disabled", done=0, total=0, trigger=trigger)
    return
```
金标 `none_and_cache_policy.json` 的 `none_library.sequence.progress_after_call = {"status": "disabled", "done": 0, "total": 0, "trigger": null}`。

**(c) 一个容易漏的耦合**：`get_library_settings` 会把库值过一遍 `_valid_scraper`（`database.py:1278-1288` → `:99-104`）。如果 `scraper_plugins` 里 `none` 这一行被 `deleted=1`（Settings 的"删除内置刮削器"），`_valid_scraper("none")` 会返回 `default_scraper_name_sync()`，于是**一个显式设成 `none` 的库会悄悄变回 `auto`**。金标 `chain_under_plugin_states.json` 的 `none_deleted` 状态记录了这个事实（`none` 的 availability 变成 `False`、`default_scraper_name` 不再是 `none`）。

**(d) `none` 不参与链条构建**：`build_fallback_chain("none") == []`、`build_configured_rescrape_chain("none") == []`（`scanner.py:200-201,226-227`）。`NoneScraper`（`scrapers/none_scraper.py`）本身是 `enabled = False` 的空实现，只用于让 `get_scraper("none")` 不抛异常。

---

## 1. 范围

### 1.1 Python 来源（函数级 + file:line）

| 文件 | 函数 / 常量 | 行号 | 本规格覆盖的部分 |
|---|---|---|---|
| `scanner.py` | `_bounded_int` | `:50-55` | 并发取值的夹紧规则 |
| | `_get_global_scrape_semaphore` | `:58-64` | 全局信号量重建 |
| | `normalize_scraper_name` | `:187-195` | 名称规范化 + 降级 |
| | `build_fallback_chain` | `:198-221` | **完整链条表**（Q1） |
| | `build_configured_rescrape_chain` | `:224-232` | 重刮链条（单源） |
| | `ensure_javdatabase_allowed` | `:235-242` | javdatabase 库级门禁 |
| | `_AUTO_MANUAL_SEARCH_CHAIN` | `:257-263` | 手动搜索扇出顺序 |
| | `_search_scraper_candidates` | `:247-254` | 搜索失败的吞异常语义 |
| | `_fetch_detail_legacy` | `:272-297` | 手动应用/backdrops 的详情来源映射 |
| | `scrape_for_library` | `:503-796` | **主编排循环**（含 `process_folder` 闭包 `:569-764`） |
| | 放行判定 | `:664-670` | **Q2 的布尔表达式** |
| | `pending_review` 打标 | `:712-736` | 放宽接受的副作用 |
| | `request_cancel_scan` | `:807-809` | 取消标志 |
| | `clear_library_scraped_data` | `:982-1012` | Q6 的清空范围 |
| | `run_scan_for_root` | `:908-979` | trigger → bypass、锁、排队 |
| | `rescrape_movie` | `:1015-1176` | 编排骨架（细节属 B3c） |
| | `rescrape_movie_manual` | `:1179-1297` | 链条选择（细节属 B3c） |
| | `rescrape_folder` | `:1369-1465` | 代表行选择 + 委托 |
| | `rescrape_folder_manual` | `:1541-1645` | 链条选择（细节属 B3c） |
| | `search_for_scrape` | `:1468-1497` | 扇出与门禁 |
| | `apply_folder_scrape_result` | `:1648-1706` | bypass 包装 + 来源映射 |
| `scraper_plugins.py` | `BUILTIN_SCRAPER_PLUGIN_NAMES` | `:23-31` | 内置名集合 |
| | `RESERVED_SCRAPER_ALIASES` | `:32-36` | 保留别名 |
| | `is_builtin_scraper_available_sync` | `:114-123` | 可用性（**每次新开 sync 连接**） |
| | `default_scraper_name_sync` | `:126-141` | 降级目标 |
| | `is_enabled_plugin_name_sync` | `:434-440` | 第三方插件可用性 |
| | `builtin_plugin_control_rows_sync` | `:337-348` | 控制行读取（sync 连接） |
| | `list_enabled_plugin_rows_sync` | `:323-334` | 已启用插件行（sync 连接） |
| | `refresh_plugin_cache` / `refresh_scraper_runtime_state` | `:572-581` | 注册表刷新 |
| `scrapers/registry.py` | `get_scraper` | `:47-56` | 名字解析（含插件） |
| | `list_scrapers` | `:59-63` | 列表 |
| | `ensure_builtin_scrapers` | `:66-78` | 惰性/一次性初始化 |
| | `refresh_scraper_plugins` | `:81-86` | 清空 + 重建 |
| | `_normalize_name` | `:178-182` | 唯一别名 `tmdb → tmdb_movie` |
| `scrapers/base.py` | `_task_cache` / `cached_task` | `:81-83,156-179` | 进程内 single-flight（**不是结果缓存**） |
| `scrapers/utils.py` | `scrape_result_to_legacy` | `:53-100` | `_exact_match` 的来源 |
| `scrapers/tmdb_scraper.py` | `full_scrape` | `:61-163` | tmdb_* 内部四级链 |
| | `tmdb_title_search` | `:218-395` | 查询串 × media_type、候选匹配、别名回退、`_search_match_passed` |
| `scrapers/auto_scraper.py` | `full_scrape` | `:19-101` | auto 四级链 |
| | `_try_auto_tmdb_id` | `:117-177` | movie/tv 推断 |
| `scrapers/javdatabase_scraper.py` | `full_scrape` | `:60-77` | 番号直取 + `jav_code_explicit` 门禁 |
| | `_explicit_jav_code_flag` | `:151-165` | 门禁实现 |
| `scrapers/bangumi_scraper.py` | `full_scrape` | `:46-...` | bangumi 三段搜索 + `_search_match_passed` |
| `scraper_cache_policy.py` | 全文 | `:1-21` | Q3 的 ContextVar |
| `database.py` | `get_scraper_cache` | `:1405-1427` | 缓存读 + 空值删除 + TTL |
| | `set_scraper_cache` | `:1430-1441` | 缓存写 + 空值删除 |
| | `_is_empty_scraper_cache_payload` | `:1401-1402` | 空值定义 |
| | `get_library_settings` | `:1278-1288` | `_valid_scraper` 归一 |
| | `_valid_scraper` | `:99-104` | 非法库值的降级 |
| `javdb.py` | `_rate_limit` / `_limited_get` | `:24-37` | 3 秒间隔 + L3 |
| | `search_javdb` | `:235-348` | 搜索→直连→fuzzy 变体 |
| `tmdb.py` | `_tmdb_semaphore` / `_tmdb_get` | `:12,28-40` | L3 |
| | `search_tmdb` | `:44-148` | 搜索 + 缓存键 |
| | `fetch_tmdb_detail` / `fetch_tmdb_by_id` / `fetch_tmdb_by_imdb_id` | `:211-406` | 详情/ID/IMDB |
| `bangumi.py` | `search_bangumi` / `fetch_bangumi_detail` | `:80-172` | 搜索/详情 |
| | `_bangumi_semaphore` | `:10` | L3 |
| `config.py` | 内部策略常量 | `:17-24,83-85` | 不可配置项 |
| | 并发与超时字段 | `:53-73` | 三个并发值 |
| `auto_scrape.py` | `MAX_CONCURRENT_AUTO_SCRAPES` / `schedule_roots` | `:15,122-145` | watcher 第四层 |
| `main.py` | 路由触发点 | `:75-101,178-186,222-228,268-283,428-447,452-465,468-481,486-502,507-521,815-820` | trigger / bypass / 错误码 |

### 1.2 前端调用方

| 前端方法（`frontend/src/api/endpoints.ts`） | 路由 | 本规格相关点 |
|---|---|---|
| `api.scan(mediaRoot)` | `GET /api/scan` | `trigger="manual"` → **绕过缓存**；同步等到扫描+刮削结束（F-10 / OPEN-3） |
| `api.scanStatus()` | `GET /api/scan/status` | 读 `_scan_progress`（含 `per_library_concurrency` / `global_concurrency`） |
| `api.rescrape(id)` | `POST /api/movies/{id}/rescrape` | `bypass_cache=True`；特殊集 → 400 |
| `api.manualScrape(...)` | `POST /api/movies/{id}/manual-scrape` | 同上 |
| `api.rescrapeFolder(folder, root)` | `POST /api/rescrape-folder` | 同上 |
| `api.rescrapeFolderManual(...)` | `POST /api/rescrape-folder-manual` | 同上 |
| `api.searchScrape(query, scraper, root)` | `POST /api/search-scrape` | 扇出 + javdatabase 400 |
| `api.applyFolderScrape(...)` | `POST /api/apply-folder-scrape` | 同上 |
| `api.saveLibrarySetting(...)` | `POST /api/library-settings` | **`scraper="none"` 的取消 + 清空** |
| `api.libraryClear(root)` | `POST /api/library/clear` | 只清空，不设取消（`main.py:222-228`） |

### 1.3 不在本规格范围内

- `_apply_scraped_data` 的列语义、COALESCE/NULLIF、封面下载、`match_episodes_in_folder`（→ **B3b**）。
- `rescrape_*` / `search_for_scrape` / `apply_folder_scrape_result` 的入参校验、返回值形状、错误文案全集（→ **B3c**）；本规格只用到它们选择链条的那几行。
- `scraper_plugins.py` 的安装/启用/删除写入路径（→ E10c、B3b 之外的卡）。
- 各数据源自身的 URL、分页、解析（→ B4 / B5）。
- `/api/scrapers`、`/api/scraper-plugins*` 的响应结构（→ E10c）。
- 字段合并后的封面下载时序（→ DIFF-008、E11）。

---

## 2. 对外接口（编排可观察的部分）

本卡不新增/修改路由。下面只列"编排结果从哪个响应里能看见"。

### 2.1 `GET /api/scan`

- 鉴权：app。`media_root` 为空 → 对 `settings.get_all_media_roots()` 逐个并发 `run_scan_for_root(r, trigger="manual")`（`main.py:178-186`）。
- 成功响应：`{"total": <int>, "roots": [<run_scan_for_root 的返回>], "all_codes_count": <int>}`。
- `roots[i]` 的字段：`media_root` / `queued` / `trigger` / `runs` / `total` / `removed` / `cleanup_skipped`（`scanner.py:971-979`）。
- 副作用：`trigger="manual"` → 整个调用在 `bypass_scraper_cache()` 内（`scanner.py:911-913`）；写 `movies`、`scraper_cache`、`javdb_cache`；更新 `_scan_progress`。
- 错误：`media_root` 为空字符串 → 400 `media_root required`；未知 root → 404 `media_root not found`；库被禁用 → 400 `media_root disabled`（`main.py:152-176`）。

### 2.2 `POST /api/library-settings`

- 请求体：`{"media_root": "...", "scraper": "...", ...}`。
- `media_root` 缺失 → 400 `media_root required`（`main.py:270-271`）。
- `scraper`（去空白 + lower）等于 `"none"` → 先取消、再清空（`main.py:277-281`），响应仍是 `{"ok": true}`。
- 副作用：`library_settings` 一行；`movies` 的 24 个已刮削列被置空（非特殊集）；`_cancel_scans` 与 `_scan_progress` 被清理。

### 2.3 `GET /api/scan/status`

- 有 `media_root` 且在 `_scan_progress` 里 → `{"media_root", **progress}`，其中与编排有关的键：`status`（`scanning` / `scanned` / `scraping` / `disabled` / `cancelled` / `done`）、`done` / `total` / `success` / `failed` / `skipped` / `active_concurrency` / `trigger` / `per_library_concurrency` / `global_concurrency`。
- **`global_concurrency` 来自 `_global_scrape_limit`**（`scanner.py:566`），而 `_global_scrape_limit` 只在 `_get_global_scrape_semaphore()` 里被写。所以第一次刮削之前它是 `0`。
- 无 `media_root` → `{"roots": {...}}`；有但不认识 → `{"media_root", "status": "not_found", "done": 0, "total": 0}`（`main.py:189-196`）。

### 2.4 `POST /api/search-scrape`

- 请求体：`{"query", "scraper"（默认 `"tmdb_movie"`）, "media_root"}`。`query` 空 → 400 `query required`。
- 成功：`{"results": [<候选>]}`；候选形如 `_candidate_to_dict` + `scraper`（`scanner.py:266-269`）。
- `scraper="javdatabase"` 且库不在 javdatabase → 400 `Javdatabase is only available for libraries using the javdatabase scraper`（`scanner.py:1490-1491` → `main.py:473-476`）。
- 副作用：只写 `scraper_cache`（搜索端点自身缓存），**不写 `movies`**。

### 2.5 `GET /api/javdb/fetch`

- Query：`code`（必填）、`media_root`。
- 库不在 javdatabase → 400 同一句文案（`main.py:817-818`）。
- 成功：`search_javdb(code)` 的原始 dict；空 → `{"error": "Not found"}`（`main.py:819-820`）。

---

## 3. 内部逻辑

### 3.1 分支表

#### 3.1.1 `scrape_for_library`（`scanner.py:503-796`）

| # | 条件 | 结果 | 出处 |
|---|---|---|---|
| 1 | 库设 `scraper == "none"`（**原始字符串比较，不 normalize**） | 打日志、`status="disabled"`、`done=0,total=0`、直接 return | `:507-513` |
| 2 | 否则 | `chain = build_fallback_chain(scraper)`；日志 `Scraping <root>: scraper=<normalized> chain=a → b` | `:515-516` |
| 3 | SELECT 结果 0 行 | `status="done"`，`done=0,total=0`，return | `:519-529` |
| 4 | 有行但去重后 0 个文件夹 | 同上 | `:540-543` |
| 5 | 否则 | `per_library_limit = _bounded_int(per_library, 4)`；建 `per_library_sem`；取 `global_sem`；置进度（含两个并发值） | `:545-567` |
| 6 | 每个文件夹：`media_root in _cancel_scans` | `skipped += 1`、`done += 1`，return（**在拿信号量之前**） | `:572-577` |
| 7 | `folder_name` 为空 | `skipped += 1`、`done += 1`，return | `:579-590` |
| 8 | `has_local_data(r)` | 日志 + `skipped += 1`、`done += 1`，return | `:592-598` |
| 9 | `has_complete_scraped_data(r)` | 日志 + `skipped += 1`、`done += 1`，return | `:600-606` |
| 10 | `is_season_folder(folder_name)` 且父目录名非空 | `search_name = 父名`、`search_levels = str(parent)`；**但写库仍用原 `folder_levels`** | `:608-619` |
| 11 | 构造 `candidate_names`（固定 8 项，见 §3.3） | — | `:621-630` |
| 12 | 拿到 L1 + L2 信号量 | `active_concurrency += 1`；进入 `try/finally` 保证归还 | `:641-649,746-749` |
| 13 | 步骤是 `"tmdb_tv_search"` / `"tmdb_movie_search"` | 直接调 `tmdb_title_search(clean_search_title(...), search_name, code, "tv"/"movie")` | `:649-654` |
| 14 | 其他步骤 | `get_scraper(sb).full_scrape(search_name, code=code, candidate_names=candidate_names, movie=r)` | `:655-660` |
| 15 | `data` 假值或 `title` 空 | 日志 `no result`，继续下个步骤 | `:661-663` |
| 16 | 放行判定为假 | 日志 `title mismatch ... trying fallback`，继续下个步骤 | `:664-670,740` |
| 17 | 放行 + TMDB tv 且行有 `tmdb_season` / `tmdb_episode` | 拉 `fetch_tv_episode` 补 `cast`/`crew`（失败只 warn） | `:672-689` |
| 18 | 放行 | 在 `_sqlite_write_semaphore` 内 `_apply_scraped_data(folder_levels, data, media_root)`（`replace=False`） | `:690-691` |
| 19 | 放行 + TMDB tv | `infer_season_number(...)` → 非 `None` 时 `match_episodes_in_folder`（异常只 warn） | `:698-710` |
| 20 | 放宽接受（见 Q2） | `pending_review=1` + `review_candidates` | `:712-736` |
| 21 | 放行 | `scraped = True`；`break` | `:738-739` |
| 22 | 任一步骤抛异常 | `logger.exception`，继续下个步骤 | `:741-745` |
| 23 | 循环结束 | `scraped ? success+1 : failed+1`，`done+1` | `:751-764` |
| 24 | 所有文件夹跑完（`asyncio.gather`） | 若某任务返回异常 → `failed += 1` + warning | `:766-770` |
| 25 | 收尾时 `media_root in _cancel_scans` | `status="cancelled"` | `:772-784` |
| 26 | 否则 | `status="done"`，`done=total_folders` | `:786-796` |

#### 3.1.2 `run_scan_for_root`（`scanner.py:908-979`）

| # | 条件 | 结果 | 出处 |
|---|---|---|---|
| 1 | `bypass_cache is None` | `bypass_cache = (trigger == "manual")` | `:909-910` |
| 2 | `bypass_cache` 为真 | `with bypass_scraper_cache(): return await run_scan_for_root(root, trigger, bypass_cache=False)` | `:911-913` |
| 3 | 锁已被占用 | `_scan_pending.add(root)`；返回 `{"queued": True, "trigger": trigger}` | `:917-921` |
| 4 | 否则 | 置进度、`logger.info("Scan started ...")`、读库设置、`javdatabase_roots = {root} if scraper == "javdatabase"` | `:927-945` |
| 5 | — | `scan_media(root, javdatabase_roots)` 在 `asyncio.to_thread` 里跑 | `:946` |
| 6 | — | 逐条 `upsert_movie`（写在 `_sqlite_write_semaphore` 内） | `:947-949` |
| 7 | — | `cleanup_deleted_files(root, scanned_count=len(results))` | `:950-951` |
| 8 | — | `status="scraping"`；`await scrape_for_library(root)` | `:956-957` |
| 9 | `root in _cancel_scans` | 丢弃 cancel 与 pending；`break` | `:959-963` |
| 10 | `root in _scan_pending` | `trigger = "queued"`，**再跑一轮** | `:966-969` |
| 11 | 否则 | `break` | `:966-967` |

#### 3.1.3 `normalize_scraper_name` / `build_fallback_chain` / `build_configured_rescrape_chain`

见 §Q1 的表。补三点：
- `normalize_scraper_name` 里 `is_builtin_scraper_available_sync("tmdb_movie")` 会**再**把 `"tmdb"` 映射一次（`scraper_plugins.py:115-117`），所以别名在两处都有。
- `build_configured_rescrape_chain`（`:224-232`）与 `build_fallback_chain` **刻意不同**：`tmdb_collection` 在重刮链条里保留（`["tmdb_collection"]`），在库级链条里被丢弃（`[]`）；`bangumi` 在重刮链条里**不**追加 `tmdb_*_search`。
- 未知名字在两条函数里都落到 `["auto"]`（`:221`、`:232`），但 `normalize_scraper_name` 已经把它变成 `default_scraper_name_sync()`——除非那个默认值本身也没注册。

#### 3.1.4 `search_for_scrape` 扇出（`scanner.py:1468-1497`）

| `scraper`（已 normalize） | 行为 |
|---|---|
| `auto` | 依次查 `_AUTO_MANUAL_SEARCH_CHAIN` = `(tmdb_movie,movie) → (tmdb_tv,tv) → (tmdb_collection,collection) → (bangumi,None) → (javdatabase,movie)`，**拼接**结果；`javdatabase` 需 `ensure_javdatabase_allowed` |
| `tmdb_movie` / `tmdb_tv` | 单个搜索，`media_type` 固定 |
| `tmdb_collection` | `media_type="collection"` |
| `bangumi` | 单个搜索，`media_type=None` |
| `javdatabase` | 门禁失败抛 `ValueError`；成功则 `media_type="movie"` |
| 已启用插件 | 单个搜索，`media_type=None` |
| `none` 与其他 | `[]`（`none` 因为 normalize 后是 `none` 且不进任何分支） |

`_search_scraper_candidates`（`:247-254`）**吞掉一切异常**并返回 `[]`，所以离线未录制与"上游真的没结果"在数据层长得一样（金标 `replay_coverage.json` 的注释强调这点）。

### 3.2 默认值与常量

| 常量 | 值 | 出处 | 是否内部策略 |
|---|---|---|---|
| `scrape_concurrency_per_library` | `8`（config 默认） / `4`（`_bounded_int` 的 fallback） | `config.py:64`；`scanner.py:545` | 对用户可见（Settings 有该项，`main.py:382-387`） |
| `scrape_global_concurrency` | `16`（config 默认） / `8`（fallback） | `config.py:65`；`scanner.py:60` | 同上 |
| `scraper_api_concurrency` | `8` | `config.py:66`；三处 `max(1, ...)` | 同上 |
| `scraper_http_timeout` | `10.0` | `config.py:67` | 同上 |
| `javdb_cache_hours` | `24` | `config.py:18` | **是**（`_INTERNAL_SCRAPER_POLICY_DEFAULTS`，每次 `__init__` 强制覆盖，`config.py:83-85`） |
| `javdb_request_interval` | `3.0` | `config.py:19` | **是** |
| `tmdb_cache_hours` | `168` | `config.py:20` | **是** |
| `bangumi_cache_hours` | `168` | `config.py:21` | **是** |
| `MAX_CONCURRENT_AUTO_SCRAPES` | `3` | `auto_scrape.py:15` | **是** |
| `CLEANUP_RATIO_GUARD_MIN_ROWS` / `CLEANUP_MAX_REMOVAL_RATIO` | `20` / `0.5` | `scanner.py:812-813` | 是（B2 已覆盖） |
| `_MAX_TASK_CACHE_SIZE` | `256` | `scrapers/base.py:83` | 是 |
| `BUILTIN_SCRAPER_PLUGIN_NAMES` | 7 个 | `scraper_plugins.py:23-31` | 是全量（schema 层面固定的名字） |
| `RESERVED_SCRAPER_ALIASES` | `tmdb` / `tmdb_tv_search` / `tmdb_movie_search` | `scraper_plugins.py:32-36` | 是 |

**`_INTERNAL_SCRAPER_POLICY_KEYS` 的机制值得单列**：`Settings.__init__` 调 `_apply_internal_scraper_policy_defaults()`（`config.py:83-85`），`setattr` 四个键为硬编码默认值。`load_persisted_config()` 也会跳过这四个键（`config.py:24` 的 `_ENV_ONLY_KEYS` 是另一组）。所以 `javdb_request_interval` 无法通过 `.env` 或 `config.json` 修改——`CLAUDE.md` 里"不把 TTL 和间隔暴露成配置"的产品约束在代码层的落点就是这里。金标 `constants.json` 记录 `internal_policy_keys` 与 `env_only_keys`。

### 3.3 `candidate_names` 的固定 8 项（`scanner.py:621-630`）

```
[row_clean_title, folder_name, parent_name(仅当不是 "."), Path(movie_path).stem,
 r["title"], r["display_title"], code, search_name]
```
这 8 项按顺序进入各 scraper 的 `full_scrape`，是 `IMDB ID` / `tmdb_id` token 的搜索面。金标 `accept_predicate.json` 的 `scraper_calls[].candidate_names` 记录了实际传入值（含空串，未过滤）。

### 3.4 排序与分页语义

编排不产生对外列表，唯一与顺序有关的是：
- 链条顺序 = `build_fallback_chain` 的返回顺序（数组顺序，非字典序）。
- 文件夹处理顺序 = SQL `SELECT DISTINCT ... FROM movies` 的返回顺序，**无 ORDER BY**（`scanner.py:519-525`），再按 `folder_levels` 首次出现去重（`:531-538`）。SQLite 对无 ORDER BY 的 `DISTINCT` 通常按索引/行序返回，**不可依赖**；因此"哪个文件夹先被刮"是不确定的（虽然 `asyncio.gather` 让执行本身并发）。
- `_AUTO_MANUAL_SEARCH_CHAIN` 的元组顺序即结果拼接顺序（`scanner.py:1473-1477`）。

### 3.5 空值处理

| 值 | 语义 | 出处 |
|---|---|---|
| `data` 为 `None` / `{}` | "no result"，继续下一步 | `scanner.py:661` |
| `data["title"] == ""` | "no result"（即使 `original_title` 非空） | `scanner.py:661` |
| `data["_exact_match"]` 缺省 | `bool(None)` → `False`（不影响） | `scanner.py:666` |
| `data["_search_match_passed"]` 缺省 | 同上 | `scanner.py:667` |
| `folder_levels == ""` | 跳过该文件夹（`skipped`） | `scanner.py:579-590` |
| `code == ""` | 仍会搜索；`title_matches` 的 `code` 分支不生效 | `title_match.py:334-336` |
| `media_root` 空 | `ensure_javdatabase_allowed` 返回 `False` | `scanner.py:236-237` |
| 库设置不存在 | `scraper` 取 `"auto"` 兜底 | `scanner.py:508`、`:944` |
| 缓存 payload 为 `None` / `{}` / `[]` | 视为空，**删除该行**且当作未命中 | `database.py:1401-1402,1423-1426,1430-1435` |
| `scrape_concurrency_*` 是 `None` / 非数字 | `_bounded_int` 落回 default | `scanner.py:50-55` |

### 3.6 时间与时区

编排**不**写本地时间：`updated_at` 由 SQLite `datetime('now')` 生成，`fetched_at` 同；缓存的 TTL 判定是 `datetime.now() - datetime.fromisoformat(row["fetched_at"]) > timedelta(hours=...)`（`database.py:1416-1418`），**依赖进程本地时区**——因为 `datetime('now')` 是 UTC 而 `datetime.now()` 是本地时间。容器 `TZ` 未设置时两者相同，非 UTC 部署下 TTL 会偏移时区差。这是 B3a 发现、需要 DIFF 或实现说明的一处**时区耦合**（见 §6 D-02）。

### 3.7 并发

见 §Q5。补充可取消位置：

| 位置 | 取消方式 | 是否打断在飞 await |
|---|---|---|
| `_cancel_scans` | `request_cancel_scan`（`scanner.py:807-809`） | **否**；只在 `process_folder` 开头读一次（`:572`）与循环收尾读一次（`:772`） |
| `_scan_pending` | 第二次 `run_scan_for_root` 撞锁（`:917-919`） | 否；只影响循环是否再来一轮 |
| asyncio 任务取消 | 上层 `task.cancel()` | **是**；但 `_sqlite_write_semaphore` 与 `active_count` 由 `try/finally` 保护（`:646-649`），`active_concurrency` 不会泄漏 |
| `_sqlite_write_semaphore` | 无显式取消 | — |

---

## 4. 数据读写

### 4.1 读取

```sql
-- scrape_for_library 的取数（scanner.py:519-525）
SELECT DISTINCT id, code, folder_levels, path, title, cover_local, cover_remote,
       javdb_url, local_metadata, tmdb_id, tmdb_type, tmdb_season, tmdb_episode,
       clean_title, episode_number, display_title, source_id, bangumi_id, javdb_id
FROM movies WHERE media_root=? AND COALESCE(content_role, 'main') != 'special'
```

```sql
-- 库设置（database.py:1281）
SELECT * FROM library_settings WHERE media_root=?
```

```sql
-- 缓存读（database.py:1410-1412）
SELECT data, fetched_at FROM scraper_cache WHERE source=? AND query=?
```

```sql
-- javdb 缓存读（javdb.py:61-63）
SELECT data, fetched_at FROM javdb_cache WHERE code=?
```

```sql
-- 插件控制行 / 已启用插件（scraper_plugins.py:331,345）—— 每次调用一个新 sync 连接
SELECT * FROM scraper_plugins WHERE enabled=1 AND builtin=0 AND COALESCE(deleted, 0)=0 ORDER BY name
SELECT * FROM scraper_plugins WHERE builtin=1
```

### 4.2 写入

| 表 / 列 | SQL | 触发 | 出处 |
|---|---|---|---|
| `movies`（全部已刮削列） | `UPDATE movies SET ... WHERE (folder_levels=? OR folder_levels LIKE ?) AND media_root=? AND COALESCE(content_role,'main') != 'special'` | 放行 | `scanner.py:422-435`（COALESCE 版）/ `:339-375`（replace 版） |
| `movies.pending_review`, `review_candidates` | `UPDATE movies SET pending_review=1, review_candidates=? WHERE folder_levels=? AND media_root=?`（**无 content_role 过滤**） | 放宽接受 | `scanner.py:730-735` |
| `movies`（24 列置空） | `UPDATE movies SET title=NULL, ... WHERE media_root=? AND COALESCE(content_role,'main') != 'special'` | `scraper="none"` / `/api/library/clear` | `scanner.py:991-1003` |
| `scraper_cache` | `INSERT OR REPLACE INTO scraper_cache (source, query, data, fetched_at) VALUES (?,?,?,datetime('now'))` | 每次上游成功 | `database.py:1431-1437` |
| `scraper_cache`（删除） | `DELETE FROM scraper_cache WHERE source=? AND query=?` | payload 为空 | `database.py:1423-1426,1432-1435` |
| `javdb_cache` | `INSERT OR REPLACE ... (code, data, fetched_at) VALUES (?, ?, datetime('now'))` | javdb 成功 | `javdb.py:79-89` |

### 4.3 storaged 命令草案（E10a / D3）

| 命令 | 入参 | 所有者 | 说明 |
|---|---|---|---|
| `metadata.apply_scraped` | `media_root`, `folder_levels`（+ 全部 `apply_fields`） | metadata | 对应 `_apply_scraped_data`；**B3b 定字段集**，本卡只确定"成功即 break" |
| `metadata.mark_pending_review` | `media_root`, `folder_levels`, `review_json` | metadata | 对应 `scanner.py:730-735`；**必须保留"无 content_role 过滤"**（或按 DIFF-019 改，需 CCR） |
| `metadata.clear_scraped` | `media_root` | metadata | 对应 `clear_library_scraped_data`；**必须保留"不清 `pending_review`"** |
| `scraper_cache.put` / `scraper_cache.delete` | `source`, `query`, `data`, `ttl_hours` | metadata | 对应 `set_scraper_cache`；空 payload 走 delete |
| `scraper_cache.get` | `source`, `query`, `ttl_hours`, `bypass` | metadata | **只读**，TZ 语义必须与 Python 一致（§3.6 D-02） |
| `library.settings.update_scraper` | `media_root`, `scraper` | catalog | 需要携带"是否触发取消+清空"的标志，或由 `library.settings_changed` 事件承载（`02-architecture.md` §3.2 已如此规划） |

### 4.4 事务边界

- `_apply_scraped_data` 内的多条 UPDATE **在同一个隐式事务里**，末尾一次 `commit()`（`scanner.py:500`）。封面下载也在这个事务内（DIFF-008 的修复点）。
- `pending_review` 的 UPDATE **单独 commit**（`scanner.py:735`），与 `_apply_scraped_data` 不在同一事务。
- `scraper_cache` 每次 `INSERT OR REPLACE` 后立即 `commit()`（`database.py:1440`）。
- `clear_library_scraped_data` 单条 UPDATE + `commit()`（`scanner.py:1004`）。

---

## 5. 边界与异常

| 场景 | Python 行为 | 出处 |
|---|---|---|
| 上游未录制 / 网络被禁 | 各 scraper 的 `except Exception` 记 warning 并返回空；`_search_scraper_candidates` 返回 `[]` | `tmdb.py:91-96`、`bangumi.py:119-122`、`javdb.py:343-348` |
| TMDB 未配置凭据 | `search_tmdb` 直接 `[]`；`fetch_tmdb_*` 直接 `None`；`tmdb_title_search` 打 warning 返回 `None` | `tmdb.py:49-50`（search）、`:323-327`（by_id）、`tmdb_scraper.py:231-233`（title search） |
| 库设置不存在 | `scraper="auto"` | `scanner.py:508,944` |
| 库设置被禁用（`enabled=0`） | `scrape_for_library` **不检查**；只有路由的 `_require_enabled_media_root` 检查 | `main.py:170-176` vs `scanner.py:507` |
| 一条文件夹抛异常 | 整个 `process_folder` 的 `try` 只包住链条循环；`_apply_scraped_data` 内的异常会被外层 `except Exception` 吞掉并记 error | `scanner.py:741-745` |
| `_apply_scraped_data` 自己抛异常 | 被 `scanner.py:741-745` 捕获 → 该文件夹记 failed，但**已写入的部分不回滚**（无嵌套事务） | 同上 + `scanner.py:500` |
| `pending_review` 的 UPDATE 抛异常 | 同样被吞；`scraped` 已在 `:738` 置真？——**否**，`scraped=True` 在 `pending_review` 之后（`:738`），所以异常会让该文件夹算 failed | `:712-745` |
| `cancel` 在链条执行中设置 | 已进入的 `process_folder` 跑完当前步骤；后续文件夹在第 6 步被跳过 | `scanner.py:572` |
| 多个 `GET /api/scan` 并发 | 第二个 `run_scan_for_root` 看到 `lock.locked()` → 返回 `{"queued": True}`，**不排队等待** | `scanner.py:917-921` |
| 扫描期间又有 watcher 变化 | `_scan_pending` → 当前轮结束后**再跑一轮** | `scanner.py:966-969` |
| `none` 与 `_cancel_scans` 的竞态 | 标志被 `clear_library_scraped_data` 抹掉 → 在飞结果继续写 → 最终 `status="done"` | §Q6、§5 证据 E-3 |

### 5.1 实测证据（本卡实际执行，非推断）

**E-1 · 并发矩阵**（`concurrency.json`）：见 §Q5 的表；`max_scrapers_in_flight` 恒等于 `min(L1, L2)`（夹紧后）。

**E-2 · 缓存复用**（`cache_reuse.json`）：`run1=6 requests`、`run2=2 requests`、`run3=2 requests`，三次都写出 2 行。`scraper_cache` 最终 3 行（`tmdb_id:v3:movie:603`、`tmdb_id:v3:tv:1399`、`season:1399:1`）。

**E-3 · `none` 的取消竞态**（手工探针，脚本 `/tmp/probe_cancel2.py`；该脚本未入库，证据以本文件的摘录为准）：
6 个文件夹、假抓取器每次 `sleep(0.2)` 后返回可放行结果；`t=80ms` 时 `request_cancel_scan` + `clear_library_scraped_data`：
```
flag right after request: True
written before flag observed: 0
clear returned: None
flag after clear: False
progress present after clear: False
written AFTER clear+cancel: 6
```
即：清空发生在写入之前，但**清空之后**在飞的 6 个协程把结果全部写回。这与"立即取消并清空"的产品描述不一致，属于 §6 D-01。

**E-4 · `javdatabase` 的真实回放**（`fixture_ladder.json` 的 `javdatabase_explicit_code`）：命中 `?post_type=movies%2Cuncensored&s=SSIS-001` + `/movies/ssis-001/` 两个请求，写入 `title` / `scraper_source="javdatabase"` / `source_id="SSIS-001"` / `javdb_url`；落空只有封面 `covers/full/ss/ssis00001pl.webp`（A7 未录制）。
同一文件的 `javdatabase_no_such_code`（`ZZZZ-999`）精确重放了 6 个 fuzzy 变体请求（`s=ZZZZ-999` → `/movies/zzzz-999/` → `/movies/zzzz999/` → `s=ZZZZ999` → `/movies/zzzz/` → `s=ZZZZ`），全部 404/无命中，结果为空。

**E-5 · 特殊集不进编排**（`scan_skip_rules.json` 的 `special_content_role`）：`progress={"total": 0}`、抓取器调用 0 次、`skipped=None`（因为 `_set_scan_progress` 在 `total=0` 时直接 return，`scanner.py:527-529`）。

**E-6 · `pending_review` 的打标范围**（`accept_predicate.json` 的 `tmdb_movie` / `search flag` 用例 + 手工探针 `F` + `F/Sub` + `F/sp`）：父目录与 `F/Sub` 都被打 `pending_review=1`，`F/sp`（special）**没有**。这印证了 `scanner.py:730-735` 缺 `content_role` 过滤，而特殊集只是因为不在 `folder_rows` 里才幸免。

---

## 6. 可疑行为（是否改动由总协调决定，先登记为 DIFF"待批准"）

| # | 现象 | 证据 | 建议 | DIFF 编号 |
|---|---|---|---|---|
| D-01 | 设为 `none` 时的"立即取消"**实际上不取消**：`clear_library_scraped_data` 在清除数据的同时 `discard` 掉取消标志（`scanner.py:1007`），已在飞的协程继续把结果写回，最终状态是 `done` 而不是 `cancelled`。实测清空后又有 6 次写入（§5 E-3） | `main.py:277-281`；`scanner.py:807-809,1007`；`scanner.py:572-577` | Rust 用 `CancellationToken` + 任务级取消：先置 token、等在飞任务观测到、再清空；`library.settings_changed` 事件驱动（`02-architecture.md` §3.2 已如此规划） | 待登记（建议 DIFF-B3a-1） |
| D-02 | 缓存 TTL 判定混用 UTC 与本地时间：`fetched_at` 由 SQLite `datetime('now')`（UTC）写入，比较用 `datetime.now()`（本地）。非 UTC 部署下 TTL 偏移整个时区差 | `database.py:1416-1418`、`javdb.py:65-67`；写入 `database.py:1436-1439`、`javdb.py:85-89` | Rust 内部统一用 `Utc::now()` 与 UTC 时间戳；对外不改变 TTL 数值 | 待登记（建议 DIFF-B3a-2） |
| D-03 | `scraper_api_concurrency` 改了不生效：三个模块级 `asyncio.Semaphore` 在导入时求值 | `tmdb.py:12`、`bangumi.py:10`、`javdb.py:15`；`main.py:386-387` 允许运行时改 | Rust 用可重建的 `ArcSwap<Semaphore>`（按 generation 替换），或明确标注"重启生效" | 待登记（建议 DIFF-B3a-3） |
| D-04 | `pending_review` 打标不带 `content_role` 过滤 | `scanner.py:730-735`；DIFF-019 已就查询侧登记 | 与 DIFF-019 对齐：写侧也加 `COALESCE(content_role,'main') != 'special'` | 归入 DIFF-019（已批准），本卡不另开 |
| D-05 | `clear_library_scraped_data` 不清 `pending_review` / `review_candidates`，也不清 `clean_title` / `display_title` / `episode_number` 等本地字段 | `scanner.py:991-1003`；`none_entry.observed.rows` | 建议保留（这些不是"网络刮削"字段，清掉会丢本地信息），但要在实现里写明"非刮削字段不清" | 待登记或写入实现约束 |
| D-06 | `_search_scraper_candidates` 吞掉所有异常，离线未录制与真实无结果不可区分 | `scanner.py:247-254` | Rust 区分 `plugin_unavailable` / `rate_limited` / `not_found`（`03-contracts.md` §8 的错误枚举已支持），并记录到任务 result；但**不得改变**对用户的空结果语义 | 待登记（建议 DIFF-B3a-4） |
| D-07 | `scrape_for_library` 直接比对**原始** `scraper == "none"`（未 normalize），而 `get_library_settings` 已经 normalize 过，所以这条分支只在 `none` 行未被隐藏时可达；一旦 `none` 行被 `deleted=1`，库会静默变 `auto` | `scanner.py:508-513` vs `database.py:99-104`；`chain_under_plugin_states.json` 的 `none_deleted` | Rust 让 `library.settings_changed` 事件携带"规范后的值 + 原始值"，并对"用户显式设 none 但 none 不可用"报可见告警 | 待登记（建议 DIFF-B3a-5） |

---

## 7. 金标说明

### 7.1 输入集合

| 输入 | 用途 | 理由 |
|---|---|---|
| `fixtures/upstream/tape.jsonl`（48 条真实录制，A7） | `fixture_ladder`（10 档）、`cache_reuse`（3 轮）、`search_fanout`（36 例） | 离线回放的唯一数据源（红线 13） |
| 合成数据库（每个用例独立 `data_dir`） | `accept_predicate`（17 例）、`scan_skip_rules`（8 例）、`concurrency`（8 组）、`none_entry`、`none_and_cache_policy` | 编排的分支远比夹具能表达的丰富，必须构造精确行 |
| `scraper_plugins` 表状态 | `chain_under_plugin_states`（7 个状态） | 可用性探针是链条形状的直接输入（F-02） |
| `fixtures/media/MANIFEST.json` | 只记录 sha256 并在生成前复原 mtime | 本卡不扫描夹具，但需要在 MANIFEST 里固定夹具版本 |

**没有使用任何"伪造上游响应"**。所有需要上游的地方要么命中录制、要么按 `OfflineMissError` 落空。落空的完整清单在 `replay_coverage.json` 的 `distinct_misses`（24 条）。

**A5 教训的落实**：A7 录的是固定 URL 集合，而扫描派生的查询串来自 `title_match.build_search_queries`，两者只在少数名字上对得上。本卡的做法是：
1. 先用真实文件夹名试跑，量出每个 rung 的命中数（`replay_coverage.json`）；
2. 需要"必须成功"的 rung 一律选录像里存在的名字（`Movie [tmdbid=603]`、`TV [tmdbid=tv:1399]`、`The Matrix tt0133093`、`SSIS-001`、`ZZZZ-999`、`白箱`、`攻壳机动队`、`Dune`、`The Matrix`）；
3. 对不上的一律如实记为 miss，并在 `fixture_ladder.json` 用 `source_matched_expectation=false` 标出（当前 1 例：`tmdb_title_search_has_candidates`）。

**已知夹具缺口（必须让 E10a 知道）**：
- 录了 `search/movie?query=Dune` 与 `search/tv?query=Dune`，但**没录** `movie/438631` 的详情，所以"Dune 标题搜索命中候选后取详情"这一步必然落空；
- 录了 `v0/subjects/8`、`v0/subjects/253`，但**没录** `v0/subjects/132471`（白箱命中后的详情），所以 bangumi 标题搜索命中后取详情也必然落空；
- 只录了 2 张 TMDB 海报（`movie/603`、`tv/1399`），其余封面必然落空；
- 只录了 `movie/603` / `tv/1399` 的 `append_to_response` 版本，**没录** `?language=zh-CN` 的裸详情（`fetch_tmdb_by_id` 走的是同一个 `fetch_tmdb_detail`，所以实际上是真命中）；
- javdatabase 详情页的封面 `covers/full/ss/ssis00001pl.webp` 未录制。

### 7.2 输出格式

14 个 JSON，全部 `sort_keys=True`、`ensure_ascii=False`、`indent=1`、UTF-8、结尾 `\n`：

| 文件 | 内容 | 消费方 |
|---|---|---|
| `chain_structure.json` | 19 个输入 × (`normalized`, `chain`, `rescrape_chain`)，两个名字集合，`_AUTO_MANUAL_SEARCH_CHAIN` | E10a |
| `chain_under_plugin_states.json` | 7 个插件状态 × (availability、control rows、default name、9 个 probe 的 chain) | E10a、E10c |
| `registry.json` | `list_scrapers()` 快照、`_normalize_name` 映射、`get_scraper` 的成功/KeyError | E10a、E6 |
| `none_and_cache_policy.json` | ContextVar 序列（读/写/嵌套/空值）、`cached_task` 单飞、`none` 库早退 | E10a、E6 |
| `accept_predicate.json` | 17 例：表达式五个分项、谓词结果、是否进 `_apply_scraped_data`、`pending_review` 副作用、`candidate_names` | E10a |
| `scan_skip_rules.json` | 8 例：特殊集 / 空目录 / 本地数据 / 已完整 / 季目录 | E10a |
| `fixture_ladder.json` | 10 档真实回放的链条、观测列、命中/落空请求 | E10a、E6 |
| `replay_coverage.json` | 49 个用例的命中率 + 全局 totals + 24 条 distinct misses | 验证者、E10a |
| `concurrency.json` | 8 组 `(L1,L2)` → 实测最大在飞 + 进度里报告的值 | E10a、C6（任务并发） |
| `entry_points.json` | 9 个入口的 trigger / bypass / 依据 + watcher 限制 + `library_settings` 往返 | E10a、E5 |
| `none_entry.json` | `none` 路由的三步效果、清空列清单、特殊集与 `pending_review` 的保留 | E10a |
| `search_fanout.json` | 9 个 scraper × 4 个 query，含请求数、错误、结果 | E10a |
| `cache_reuse.json` | 三轮扫描的请求数与写入行数 + 最终缓存行 | E10a |
| `constants.json` | 并发/缓存/间隔默认值、内部策略键、缓存键格式、来源行号 | 全体 |
| `MANIFEST.json` | 14 个输出文件的 sha256、`aggregate_sha256`、基线 commit、17 个源文件 sha256、夹具状态、`replay_hit_rate` | 验证者 |

JSON 片段（`accept_predicate.json` 的单条）：

```json
{
 "case": "tmdb_movie",
 "note": "search flag",
 "folder_name": "Show",
 "payload": {
  "_exact_match": false,
  "_search_match_passed": true,
  "original_title": "",
  "source": "tmdb",
  "source_id": "999",
  "scraper_source": "tmdb_movie",
  "title": "Completely Different"
 },
 "expression": {
  "_exact_match": false,
  "_search_match_passed": true,
  "step_is_javdatabase": false,
  "title_matches_original_title": false,
  "title_matches_title": false
 },
 "predicate_result": true,
 "apply_reached": true,
 "db_title_after": null,
 "pending_review_after": 1,
 "review_candidates_after": "{\"search_name\": \"Show\", ...}",
 "relaxed_accept_marked": true
}
```

（`db_title_after` 为 `null` 是因为金标把 `_apply_scraped_data` 换成了 spy，只记录"被调用"——字段合并由 B3b 的金标负责。）

### 7.3 生成命令

```bash
# 1) 必须先修复夹具 mtime（git 不保存 mtime）
python3.11 rust/tools/fixture-gen/generate.py --out fixtures/media --restore-mtimes

# 2) 生成金标（隔离模式、UTC、离线）
PYTHONPATH=backend TZ=UTC MT_NET_OFFLINE=1 \
  python3.11 -I tools/golden/metadata_orchestration.py \
  --out fixtures/golden/metadata_orchestration/
```

脚本自身断言 `TZ=UTC`、`MT_NET_OFFLINE=1`、`fixtures/upstream/MANIFEST.json` 存在，并在生成前复原夹具 mtime（`_restore_media_mtimes`）。
脚本用 `try/finally` 保证 `await close_db_pool()`（B2 踩过 aiosqlite 不关池导致解释器挂死），且在 `finally` 里 `uninstall_from_httpx()` 恢复类。

### 7.4 两次生成的 sha256

```
run 1: aggregate_sha256 = 078fa528de6d6b9ca48642de19e6b2ba86176a097dd1092a0cb311209c64713b
run 2: aggregate_sha256 = 078fa528de6d6b9ca48642de19e6b2ba86176a097dd1092a0cb311209c64713b
diff -r（14 个 dataset + MANIFEST.json）：无差异
```

在此之前还跑过 4 次（`/tmp/g1`、`/tmp/g2` 两次 + 仓库目录两次），`aggregate_sha256` 在最后一轮修完之后全部一致。
逐文件 sha256 见 `fixtures/golden/metadata_orchestration/MANIFEST.json` 的 `output_sha256`。

### 7.5 金标如何被消费（E10a / E6）

| dataset | 消费方 | 比较方式 |
|---|---|---|
| `chain_structure` / `chain_under_plugin_states` | E10a | `chain` 与 `rescrape_chain` **按数组逐元素**比较（顺序有意义） |
| `registry` | E10a、E6 | 逐字段；`get_scraper` 的错误类型 `KeyError` 必须复现为"未知刮削器"而不是崩溃 |
| `none_and_cache_policy` | E10a、E6 | 逐字段；`cached_task` 的三条结论是 E6 的 `bypass-cache` 语义断言 |
| `accept_predicate` | E10a | 逐用例比较 `predicate_result` / `apply_reached` / `relaxed_accept_marked`；`review_candidates_after` 按 JSON 对象比较（键序无关） |
| `scan_skip_rules` | E10a | 逐用例比较四个布尔与 `progress` |
| `fixture_ladder` | E10a、E6 | `observed` 逐列；`replay.hits/misses` 是**输入**，不是断言；`source_matched_expectation=false` 的 rung 只断言"观测列与 Python 相同" |
| `replay_coverage` | 验证者 | 只做报告，不做断言；Rust 侧应能重现 `hit_rate` 的分母（请求数） |
| `concurrency` | E10a、C6 | `max_scrapers_in_flight` 与 `effective_*` 逐行；注意 `max_active_concurrency_reported` 是采样最大值，允许因调度抖动略小 |
| `entry_points` | E10a、E5 | 逐字段（纯常量表） |
| `none_entry` | E10a | `observed.rows` 逐列；`cancel_flag_*` 是 D-01 的修复依据 |
| `search_fanout` | E10a | 逐用例比较 `normalized` / `result_count` / `error.type`；`results` 的字段集由 B4/B5 定 |
| `cache_reuse` | E10a | `runs[].requests` 与 `scraped_rows`；`cache_rows_after` 按集合 |
| `constants` | 全体 | 逐字段 |

---

## 8. 给 E10a 的实现约束（从本规格直接导出）

1. **链条是一张静态表 + 三层内部回退**。`build_fallback_chain` 的 9 个分支必须逐字复现，包括 `tmdb_collection → []` 与 `bangumi` 的尾部追加条件。
2. **`auto` 不能被展开成库级链条**。它在 `auto_scraper.py` 内部有自己的一级顺序（IMDB → TMDB ID → TMDB 标题 → Bangumi），与 `tmdb_movie` 的顺序**不同**。
3. **放行谓词必须是五行 OR**，`javdatabase` 在第一项且短路。`_exact_match` / `_search_match_passed` 来自插件返回值，`WIT` 的 `resolved` 记录已含这两个字段（`03-contracts.md` §8），宿主必须原样透传。
4. **`bypass_cache` 是显式参数**，不是 ContextVar；六个入口的默认值（`run_scan_for_root = trigger=="manual"`，其余五个 `True`）不可改。
5. **三层并发独立**；L1×L2 嵌套取 `min`，L3 是每数据源一个。L3 的"改配置不生效"要么修复（D-03），要么写明需要重启。
6. **特殊集靠 SQL 排除**，不是在循环里 `continue`。单电影入口要返回 `400` + 原文案 `Special content does not support scraping`。
7. **`none` 的三件事要拆开实现**：任务取消（`CancellationToken`）→ 清空（24 列，不含 `pending_review`，不含特殊集）→ 状态如实标注。不要复现 D-01 的竞态。
8. **不要吞异常**：上游不可用、限流、未找到要分别落进任务的 `result`（`03-contracts.md` §8 的 `scrape-error`），但对用户的空结果语义不变。
