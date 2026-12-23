# Spec B5 · Bangumi 与 Javdatabase 数据源

- 规格探索者：B5（spec-explorer，独立 agent）
- 基线 commit：`7975fff6be395f3505728a189ac67b1c86ff1b74`
- 对应实现卡：E8（plugin-bangumi）、E9（plugin-javdatabase）；宿主侧依赖 E6（plugin-runner + WIT 宿主）
- 金标：`tools/golden/bangumi_javdb.py` → `fixtures/golden/bangumi_javdb/`（16 个 dataset）
- 状态：草稿（待 E8 / E9 实现者与契约负责人评审）

**产出边界**：本规格的输出是 WIT `apply-fields`（[03-contracts.md](../03-contracts.md) §8，31 个字段）。跨源回退链、刮削结果"放行"判定、`pending_review`、字段合并落库都属于 metadata 编排（**B3a**），本规格只指出边界，不规定其实现。

---

## 0. 七个关键问题的结论（先给答案）

### Q1 · Javdatabase 的 3 秒请求间隔如何强制、并发下如何保证

**结论：它是一把 `asyncio.Lock` + 一个 `time.monotonic()` 时间戳，语义是"**起始到起始**"（start-to-start）而不是"上一次响应到下一次请求"。锁保证并发下也有序，因为时间戳的读与写都在锁内完成。**

实现位置与证据：

| 要素 | 位置 | 代码 |
|---|---|---|
| 时间戳 | `javdb.py:12` | `_last_request = 0.0`（模块级全局，初值 0 表示"从未请求"） |
| 锁 | `javdb.py:13` | `_req_lock = asyncio.Lock()` |
| 限速函数 | `javdb.py:24-31` | `async with _req_lock: now = time.monotonic(); wait = settings.javdb_request_interval - (now - _last_request); if wait > 0: await asyncio.sleep(wait); _last_request = time.monotonic()` |
| 唯一出口 | `javdb.py:34-37` | `_limited_get()` = `await _rate_limit()` **然后** `async with _javdb_semaphore: await client.get(...)` |
| 取值 | `config.py:19`（策略默认）+ `config.py:59`（字段默认） | `"javdb_request_interval": 3.0` |

要点（逐条都有金标 `rate_limit.json` 覆盖）：

1. **强制点唯一**：`javdb.py` 里所有出网请求都走 `_limited_get`（`search_javdb` 里的 **5** 处调用：`:248`（首次搜索）、`:271`（直连兜底）、`:289`（变体直连）、`:297`（变体搜索）、`:336`（补抓详情）；`batch_fetch_metadata` 只间接调用 `search_javdb`）。全文没有任何一处直接调用 `client.get`。
2. **不是令牌桶，也不是信号量**：`_javdb_semaphore`（`javdb.py:15`，容量 `scraper_api_concurrency` 默认 8）只限制**同时在飞**的请求数，与时序无关；间隔完全由 `_req_lock` + `_last_request` 决定。两者**串行嵌套**：先排队取时间片，再排队进并发窗口。
3. **并发保证**：`_last_request` 的读（`wait` 计算）与写（`_last_request = time.monotonic()`）都发生在 `async with _req_lock` 内部。后一个协程拿到锁时，看到的一定是前一个协程已经写入的时间戳。金标 `rate_limit.json.concurrent` 用假时钟让 3 个协程同时 `gather`，实测两个 `sleep(3.0)`，末态时间戳 = 起始 + 6.0，即**严格 3 s 一个**。
4. **代价是"包含请求耗时"被忽略**：时间戳在 `client.get()` **之前**写入（`javdb.py:31`），所以 3 s 是"上一次**发起**到这一次**发起**"。若一次请求耗时 2 s，下一次仍需等 1 s（而不是 3 s）。反过来说，若请求耗时 10 s，下一次**不会**再等 —— 实际间隔是 `max(3, 耗时)`。这是"start-to-start"的准确含义，Rust 必须照此实现（`rate_limit.json.sequential` 的 `predicted_wait` 全是 `3.0`）。
5. **进程内状态**：`_last_request` 是模块级全局，只在单进程内有效。`docker/entrypoint.sh:118` 只起一个 `uvicorn` worker，所以现状成立；多进程部署下列表会各自独立计数（见 §6 可疑行为 D-05）。
6. **不可配置**：`config.py:17-23` 的 `_INTERNAL_SCRAPER_POLICY_DEFAULTS` 在 `Settings.__init__`（`config.py:79-85`）里**强制覆盖**，`load_persisted_config`（`config.py:158-172`，跳过判断在 `:166-167`）显式跳过这些键，`save_config`（`config.py:174-190`）不写出它们，`/api/config` 的 GET/POST（`main.py:357-395`）也不含这些键。`backend/tests/test_config_policy.py:16-65` 用环境变量 + 磁盘 config.json 双向注入，仍然被压回 `3.0`。**这正是 CLAUDE.md 与 03 §8 说的"内部策略、不暴露给用户配置"**；Rust 侧对应 WIT 宿主的 `net.min_interval_ms = 3000`，属插件清单之外的宿主常量。

### Q2 · Javdatabase 的适用范围（精确条件）

**结论：四个门，全部为 AND。缺任何一条都**不会**发出任何请求；第 3 门不通过时甚至连一个 HTTP 请求都不发（金标 `javdatabase` 的 `gate.explicit_false` 场景 `request_count = 0`）。**

| # | 门 | 位置 | 归属 | 判定 |
|---|---|---|---|---|
| 1 | 媒体库的刮削器**恰好**是 `javdatabase`，且该库 `enabled != 0` | `scanner.ensure_javdatabase_allowed`（`scanner.py:235-242`） | **B3a** | `normalize_scraper_name(lib_setting['scraper']) == 'javdatabase' and bool(lib_setting.get('enabled', 1))`。缺 `library_settings` 行 → `False`；`enabled` 为 NULL → `False`（`bool(None)`） |
| 2 | 回退链只有自己，不追加任何源 | `scanner.build_fallback_chain`（`scanner.py:202-203`） | **B3a** | `if preferred == "javdatabase": return ["javdatabase"]` —— 唯一不追加 `tmdb_*_search` 的分支 |
| 3 | 电影必须带**显式本地番号**（`local_metadata.jav_code_explicit` 不全等于 `False`） | `javdatabase_scraper.full_scrape`（`javdatabase_scraper.py:71-72`）+ `_explicit_jav_code_flag`（`:151-165`） | **B5** | `if _explicit_jav_code_flag(movie) is False: return None`。即：`True` → 通过；缺键 / `None` / 非 bool（`1`、`0`、`"true"`）/ JSON 坏 / `movie=None` → 通过（`None is False` 为假） |
| 4 | 特殊集不得进入 | `scan_media` + `scrape_for_library` + 两处 UPDATE | **B3a**（`scan`/`metadata`） | `scan_media` 只在 `media_root in javdatabase_roots` 时抽取显式番号并写 `jav_code_explicit`（`scanner.py:97,113,118,148-149`）；`scrape_for_library` 的 SELECT 带 `COALESCE(content_role,'main') != 'special'`（`scanner.py:523`）；`_apply_scraped_data` 与 `batch_fetch_metadata` 的 UPDATE 也带同一过滤 |

`jav_code_explicit` 的写入源头（`scanner.py:112-119,148-149`）：

```python
detected_code = extract_code(folder.name, clean_jav_prefix=use_javdatabase_policy)
jav_code = extract_jav_code(folder.name) if use_javdatabase_policy else None     # :113
code = jav_code or detected_code                                                # :114
...
item_meta["jav_code_explicit"] = bool(jav_code)                                 # :149
```

`extract_jav_code`（`title_match.py:218-227`）比 `extract_code` 严格得多：要求 `(?<![A-Z0-9])([A-Z]{2,}\d*)[-_](\d{2,6})(?![A-Z0-9])`，且**命中后若前一字符是空白就直接放弃**（`title_match.py:188-190`，已登记 DIFF-033）。所以"`SSIS-001`"这种文件夹名才算显式；靠 `CODE_PATTERN` 猜出来的（`x264` → `X2-64`，DIFF-031）不算。

"不应为特殊集运行"与"应要求显式本地 code"这两条正是 [01-findings.md](../01-findings.md) 与 `CLAUDE.md` 的原文，上面 4 个门就是它们的实现。

### Q3 · Bangumi 的跨源回退在哪个文件

**结论：在编排层 `scanner.py`，不在 `bangumi_scraper.py`。所以它属于 B3a，B5 只到"单源插件调用"为止。**

```python
# scanner.py:212-218
if preferred == "bangumi":
    chain = ["bangumi"]
    if is_builtin_scraper_available_sync("tmdb_tv"):
        chain.append("tmdb_tv_search")
    if is_builtin_scraper_available_sync("tmdb_movie"):
        chain.append("tmdb_movie_search")
    return chain
```

`bangumi_scraper.full_scrape`（`:46-209`）内部的三段回退**全部是 Bangumi 自己**的搜索策略，不碰第二个源：

1. `build_search_queries` 的多查询循环（`:73-112`）
2. 全部失败后用 `bangumi_type="6"`（剧集）重搜（`:114-149`）
3. 用首轮候选的 `original_title` 做别名重搜，最多 3 个查询（`:151-197`）

跨源切换发生在 `scrape_for_library` 的 `for sb in chain` 循环（`scanner.py:647-740`）：`bangumi` 返回 `None` 或标题不匹配时，循环走到 `tmdb_tv_search` / `tmdb_movie_search`，由 `scanner.tmdb_title_search`（`scraper.py` 侧）处理。**`tmdb_*_search` 不是插件名，是编排层的伪步骤**（`scanner.py:649-654`），插件清单里并不存在。

因此 E8 的验收只看"单次 `full_scrape` 的行为与金标一致"，链的拼接由 E10（metadata）负责。**边界**：`bangumi_scraper` 只负责"在 Bangumi 内部找不到就返回 `None`"。

### Q4 · 两个源各自填 `apply-fields` 的哪些字段

`apply-fields` 共 **31** 个字段（`03-contracts.md` §8 的 `record apply-fields`，本项目使用 kebab-case）。金标 `apply_fields.coverage.json` 按 A7 录制的真实样本（Bangumi subject 8、Javdatabase SSIS-001）逐个判定：

| 字段 | Bangumi | Javdatabase | 说明 |
|---|:---:|:---:|---|
| `title` | ✅ | ✅ | 两个源都填 |
| `original-title` | ✅ | ✅ | Javdatabase 用 `title` 兜底（`javdatabase_scraper.py:102`） |
| `overview` | ✅ | ✅ | 见 D-09：Javdatabase 的 overview 带站点样板文字 |
| `actress` | ❌ | ✅ | 只有 Javdatabase；Bangumi 的 `声优` 归 `cast` 不归 `actress` |
| `release-date` | ✅ | ✅ | Bangumi `date`；Javdatabase 从 `Release Date` 标签里抽 `\d{4}-\d{2}-\d{2}` |
| `duration` | ❌ | ✅ | Bangumi 明细里没有片长字段；Javdatabase 从 `Runtime` 抽第一个整数（单位分钟） |
| `javdb-url` | ⚠️ | ✅ | **Bangumi 也写这个字段**，值为 `https://bgm.tv/subject/{id}`（`utils.py:80` 的 `raw.get("javdb_url") or raw.get("bgm_url")`）。见 D-01 |
| `javdb-score` | ✅（实为 Bangumi 评分） | ❌ | `utils.py:81` 读 `raw['score']`；Bangumi 明细有 `score`，Javdatabase 录制页无评分星标 → `None` |
| `javdb-likes` | ✅（实为收藏数） | ❌ | `utils.py:82` 读 `raw['votes'] or raw['collection_total']`；Bangumi 有 `18960` |
| `javdb-thumbnails` | ✅（1 张海报） | ✅（10 张预览图） | `utils._thumbnail_json`（`:41-50`）：有 `raw['javdb_thumbnails']` 原样用，否则把 `thumbnail_url`/`still_url`/`episode_still_url` 去重组 JSON |
| `cover-remote` | ✅ | ✅ | Bangumi `images.large`；Javdatabase `#poster-container` 里的 `<img src>`（`.webp`） |
| `backdrop-url` | ❌ | ❌ | 两个源都不产生背景图（Bangumi 没有横图接口；Javdatabase 页面没有） |
| `tmdb-id` | ❌ | ❌ | 非 TMDB 源 |
| `tmdb-type` | ❌ | ❌ | `utils.py:85` 只在 `source == "tmdb"` 时填 |
| `tmdb-season` / `tmdb-episode` | ❌ | ❌ | 只有 `ScrapeResult.season`/`episode` 非空才写（`utils.py:109-112`），两个源都不设 |
| `episode-title` | ❌ | ❌ | 两个源都不产生分集数据 |
| `episode-still` | ❌ | ❌ | 同上 |
| `scraper-source` | ✅ `"bangumi"` | ✅ `"javdatabase"` | = `ScrapeResult.source` |
| `source-id` | ✅ Bangumi subject id | ✅ `dvd_id`（如 `SSIS-001`） | `utils.py:59` |
| `bangumi-id` | ✅ | ❌ | `bangumi_scraper.py:232` |
| `javdb-id` | ❌ | ✅ = `dvd_id` | `javdatabase_scraper.py:114` |
| `scraper-raw` | ✅（通常 20+ KB） | ✅（通常 2 KB） | `utils.py:102` `json.dumps(raw, ensure_ascii=False)`，**含完整上游 JSON**，见 §5 体积风险 |
| `cast` | ⚠️（本样本空） | ✅ 2 人 | Bangumi 只认 `声优/主演/演员/Cast` 四个 infobox 键；subject 8 没有 → `[]`。`bangumi.infobox.json` 覆盖非空分支 |
| `crew` | ✅ 2 人 | ✅ 2 人 | Bangumi 映射 9 个中文键 → job；Javdatabase 只有 `Director` / `Studio` 两条 |
| `genre` | ✅ | ✅ | Bangumi 取前 10 个 tag 逗号连接；Javdatabase 取 `Genre` 链接集合**排序后**逗号连接 |
| `keywords` | ✅（= genre 的同一串） | ❌ | `utils.py:104` 用 `result.tags`；Bangumi 的 `tags = genres`（`bangumi_scraper.py:231`），所以两者字面相同 |
| `studios` | ❌ `[]` | ✅ `["S1 NO.1 STYLE"]` | Bangumi 把 `动画制作` 放进 **crew**（job=`Studio`）而不是 `studios`，见 D-02 |
| `tagline` | ❌ | ❌ | 两个源都不产生 |
| `status` | ❌ | ❌ | 同上 |
| `content-rating` | ❌ | ❌ | 同上 |

计数（金标 `apply_fields.coverage.json`）：

- **Bangumi 16/31**（其中 `javdb-url`/`javdb-score`/`javdb-likes`/`javdb-thumbnails` 4 个是"字段名借用"的产物，见 D-01）
- **Javdatabase 17/31**
- **并集 21/31**，**两源都为空的 10 个**：`backdrop-url`、`tmdb-id`、`tmdb-type`、`tmdb-season`、`tmdb-episode`、`episode-title`、`episode-still`、`tagline`、`status`、`content-rating`

### Q5 · `javdb_*` 字段的来源与格式 + `javdb_cache` 表

**字段来源（都在 `javdb._parse_movie_page`，`javdb.py:92-208`）**：

| 字段 | 来源选择器 | 格式 | 证据 |
|---|---|---|---|
| `javdb_url` | 不解析，直接写**实际命中的详情页 URL**（可能是 fuzzy 变体页） | `https://www.javdatabase.com/movies/<slug>/` | `javdb.py:93` |
| `javdb_score` | 全文数 `rating_on.png` 出现次数 + `rating_half.png` 次数 × 0.5 | `float`，无评分时 **不写该键**（不是 0） | `javdb.py:152-156` |
| `javdb_likes` | `<div id="post-ratings...">` 区块内 `(\d[\d,]*)\s*votes?` | `int`（千分位已去） | `javdb.py:157-164` |
| `javdb_thumbnails` | 所有带 `data-image-src` / `data-image-href` 的 `<a>` 的 URL | **JSON 字符串**，最多 16 个，`json.dumps(list, ensure_ascii=False)` | `javdb.py:180-192` |
| `javdb_comments` | 命中 `<h1-6>About … JAV Movie</h1>` 之后的正文；同时写入 `overview` | `list[str]`（长度 > 10 才写） | `javdb.py:194-206` |

**A7 录制页的实况（金标 `javdb.parse.json`，`response_detail_page_markers`）**：`rating_on.png = 0`、`rating_half.png = 0`、`id="post-ratings` 不存在 → `javdb_score` 与 `javdb_likes` **都是 `None`**。这两条选择器对应的是 javdatabase 的**旧版 wp-postratings 主题**；当前页面用的是 `.wp-postratings-vote / data-rating` 且显示 `(No Ratings Yet)`。**这不是金标缺失，而是冻结 Python 与当前上游的错配**，登记为 D-03。Rust 侧按"现有选择器"实现即可（金标会锁住 `None`），是否修选择器由总协调在 E9 决定。

**`javdb_cache` 表**（`db/migrations.py:138-145`）：

```sql
CREATE TABLE IF NOT EXISTS javdb_cache (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    code TEXT UNIQUE NOT NULL,
    data TEXT NOT NULL,
    fetched_at TEXT DEFAULT (datetime('now'))
);
CREATE INDEX IF NOT EXISTS idx_javdb_cache_code ON javdb_cache(code);
```

- **键**：`code`（**调用方传入的原始 code**，不是规范化后的，也不是命中的 slug）。
- **值**：`_parse_movie_page` 的整个 dict（`title/dvd_id/release_date/duration/studio/genre/actress/director/series/javdb_url/javdb_score/javdb_likes/javdb_thumbnails/cover_remote/overview/javdb_comments` 的子集），`json.dumps(..., ensure_ascii=False)`。
- **填充**：只在 `search_javdb` 成功解析后写（`javdb.py:340-341`）。`_set_cache`（`:79-89`）：`data == {}` → `DELETE`；否则 `INSERT OR REPLACE ... datetime('now')`。
- **读取**：`_get_cached`（`:57-76`）。`should_bypass_scraper_cache()` → 直接 `None`；TTL = `javdb_cache_hours`（24 h）；`json.loads` 失败 → `None` **但不删行**；`data == {}` → **删行**再返回 `None`。
- **模糊链的变体缓存**（`javdb.py:281-285`）：`_get_cached(variant)` 命中时，用 `_set_cache(code, variant_cached)` 把变体数据**复制到原 code 名下**再返回。金标 `javdb.fuzzy.json` 的 `variant-cache-hit-copies-row` 记录了这一行 `ABP123` + 一行 `ABP-123`。
- **B6 提到的"`detail` 命中 `javdb_cache` 会补出 `director`/`studio`/`javdb_comments`"** 已核实：在 `database.get_movie_detail`（`database.py:1087-1122`）。`code` 非空时查 `javdb_cache`，对 14 个键逐个做"库里为空才补"（`if cached.get(key) is not None and not movie.get(key)`），键集合是 `director, series, studio, genre, dvd_id, javdb_score, javdb_likes, javdb_comments, title, original_title, actress, release_date, duration, cover_remote`；另有三条**不受该条件约束**的补充：`overview`（从 `javdb_comments` 兜底）、`javdb_thumbnails`（JSON 反序列化）、`cast`（从 `actress` 拆）、`crew`（补 `Director` / `Studio` 两条）。**这就是 DIFF-027（响应字段集动态）的成因**；B5 只提供表与内容的定义，响应组装归 B6/E1。
- 已登记为 `javdb_cache` 的写入方只有 B5（`javdb.py`）；读取方有 B5（`_get_cached`）与 B6（`get_movie_detail`）。**storaged 命令需要两个列组所有者**，见 §4.3。

### Q6 · A7 报告的 `ZZZZ-999 → ZZZZ999 → ZZZZ` 模糊链路

**结论：链路确认无误，而且每一步都是"直连 URL + 搜索页"两次请求。金标 `javdb.search.json` 用真实回放录下了完整的 6 次请求序列，`javdb.fuzzy.json` 用桩把每一步的判定规则单独钉住。**

真实回放（`javdb.search.json` 的 `javdb.search.ZZZZ-999`，`request_count = 6`）：

| # | 请求 | 录制状态 | 结果 |
|---|---|---|---|
| 1 | `GET /?post_type=movies%2Cuncensored&s=ZZZZ-999` | 200 | 卡片循环找不到（见下） |
| 2 | `GET /movies/zzzz-999/` | **404** | 不满足 `status==200 and len>5000` |
| 3 | `GET /movies/zzzz999/`（变体 1 的直连） | **404** | 同上 |
| 4 | `GET /?post_type=…&s=ZZZZ999`（变体 1 的搜索页） | 200 | 无候选（页面写着 "no results"） |
| 5 | `GET /movies/zzzz/`（变体 2 的直连） | **404** | 同上 |
| 6 | `GET /?post_type=…&s=ZZZZ`（变体 2 的搜索页） | 200 | 有卡片但正则抓不到 → `None` |

分步逻辑（`javdb.py:235-348`）：

1. **缓存**（`:239-242`）→ 命中直接返回。
2. **首次搜索**（`:246-249`）→ `_limited_get(search_url)`，`raise_for_status()`。
3. **卡片选择**（`:252-266`）：对每个 `class="… card … borderlesscard …"` 块，用 `(?is)<a[^>]+href="(/movies/[^"]+)"[^>]*>(.*?)</a>` 取链接。**只认相对路径 `/movies/...`**；若链接文本里含请求 code（大小写不敏感）→ 立即采用该链接并 `break`；否则记住**第一个**链接作为兜底（`if not found_url`）。
4. **直连兜底**（`:268-274`）：`GET /movies/{code.lower()}/`，只有 `status == 200 and len(text) > 5000` 才算命中。**len > 5000 是必需的**——javdatabase 的 404 页本身就有 ~56 KB（金标 `javdb.direct_probes` 记录了 `zzzz-999` 的 `body_len = 56752`，所以真正起判定作用的是状态码）。
5. **模糊链**（`:276-331`）：`for variant in _jav_code_variants(code)`，变体生成规则（`:211-232`）：
   - 归一化：`code.upper().strip()`
   - 变体 1：若含 `-`，去掉所有 `-`（`ZZZZ-999` → `ZZZZ999`）
   - 变体 2：`^([A-Z]+)` 匹配到的字母前缀，长度 ≥ 2 且不等于归一化串（`ZZZZ-999` → `ZZZZ`）
   - **顺序固定为 `[变体1, 变体2]`**，长度 0–2 个。金标 `javdb.pure.json.variants` 有 21 条语料，包括 `A-1 → ["A1"]`（前缀只有 1 位被丢弃）、`IPX-001-C → ["IPX001C", "IPX"]`、`SSIS001 → ["SSIS"]`（没有 `-` 就没有变体 1）、`123 → []`、`ssis‐001 → ["SSIS"]`（U+2010 连字符不是 ASCII `-`，所以变体 1 没生成）。
   - 每个变体的处理顺序：**① 先查变体缓存**（命中就复制到原 code 名下并直接返回）→ **② 直连 `/movies/{variant.lower()}/`**（同样的 200 + >5000 门槛）→ **③ 搜索页 `?post_type=…&s={variant}`**（`raise_for_status()`，5xx 会直接被外层 `except httpx.HTTPStatusError` 捕获并返回 `None`，不再试后续变体）。
   - 搜索页的候选评分（`:301-323`）：先取**原始 code** 里第一个 2–6 位数字串作为 `orig_num`；对每张卡片取链接文本里第一个 2–6 位数字串 `code_num`，`diff = abs(code_num - orig_num)`，**`diff < best_diff` 是严格小于**，所以并列时保留**先出现**的那张。找到就 `break` 出变体循环。
6. **补抓详情**（`:332-338`）：补尾斜杠；若 `html` 不含 `/movies/` 或长度 < 5000 → `GET found_url` 并 `raise_for_status()`。
7. **解析 + 落缓存**（`:340-342`），异常统一 `except httpx.HTTPStatusError → None` / `except Exception → None`（`:343-348`）。

**为什么真实 `ZZZZ` 搜索页"有卡片却抓不到"**：金标 `javdb.parse.json` 的 `search_page.markers` 给出硬证据 —— 页面里 `card_blocks = 1`，但 `relative_movie_anchors_inside_cards = 0`，而 `absolute_movie_anchors_in_document = 7`。**javdatabase 现在的搜索页用绝对 URL（`https://www.javdatabase.com/movies/…`），而正则只匹配相对路径**，所以卡片选择与模糊评分两条路径都永远失效。这是 D-04，也是"模糊链在真实站点上恒不可用"的根因。金标 `javdb.fuzzy.json` 的 `absolute-anchors-never-match` 场景把这一行为固定下来（返回 `None`）。

### Q7 · `bgm.tv` vs `api.bgm.tv`

**结论：A7 的结论正确。冻结 Python **只请求 `api.bgm.tv`（JSON API）和 `lain.bgm.tv`（图片 CDN）**，从不请求 `bgm.tv`；`bgm.tv` 只出现在两个"拼字符串"的位置。**

| 位置 | 用法 | 是否出网 |
|---|---|---|
| `bangumi.py:8` | `BANGUMI_BASE = "https://api.bgm.tv"` | — |
| `bangumi.py:90` | `f"{BANGUMI_BASE}/search/subject/{query}"` | ✅ `api.bgm.tv` |
| `bangumi.py:137` | `f"{BANGUMI_BASE}/v0/subjects/{source_id}"` | ✅ `api.bgm.tv` |
| `bangumi.py:166` | `"bgm_url": f"https://bgm.tv/subject/{source_id}"` | ❌ 纯字符串 |
| `bangumi.py:116` | `"bgm_url": item.get("url")` —— 搜索接口返回的 `url` 字段（录制值形如 `http://bgm.tv/subject/132471`，**http 且带条目 id**） | ❌ 只透传字符串 |
| `config.py:200-203` | `_SAFE_IMAGE_HOSTS` 里的 `lain.bgm.tv` / `bangumi.tv` / `bgm.tv` / `img.bgm.tv` | ❌ 白名单常量 |

补充事实（比 A7 更细的两点）：

1. **`bgm_url` 在两条路径上格式不同**：详情路径是 `https://` + `/subject/{id}`（`bangumi.py:166`），搜索路径是上游原样返回的 `http://bgm.tv/subject/{id}`（`bangumi.py:116`，金标 `bangumi.api.json` 的 `search` 场景可以直接看到 `http://`）。这个差异会一路传到 `apply-fields.javdb-url`（`utils.py:80`），见 D-01。
2. `_SAFE_IMAGE_HOSTS` **确实包含** `bgm.tv` / `bangumi.tv`，所以 `fetch_safe_image`（`config.py:208-228`）会允许下载这些域名的图；但 `bangumi.py` 的封面 URL 全部来自 `images.large`，即 `lain.bgm.tv`（金标 `constants.json` 与 `bangumi.apply_fields.json` 的 `cover-remote` 可验证）。也就是说白名单比实际使用更宽——这一点**不属于 B5 范围**（属 B8/E11），仅记录。

`fixtures/upstream/MANIFEST.json` 的 `host_coverage["bgm.tv"]` 明确写着 `"status": "not_requested_by_python"`，与上面的结论一致。

---

## 1. 范围

### 1.1 Python 来源（函数级 + file:line）

| 文件 | 函数 / 常量 | 行 | 本规格中的角色 |
|---|---|---|---|
| `backend/app/bangumi.py` | `BANGUMI_BASE` | 8 | API 根 |
| | `_bangumi_semaphore` | 10 | 并发窗口（`scraper_api_concurrency`） |
| | `_TYPE_LABELS` | 12 | `type` → 中文标签（`1 书籍 / 2 动画 / 3 音乐 / 4 游戏 / 6 剧集`） |
| | `_get_bangumi_client` | 15-28 | 单例 `httpx.AsyncClient`，UA `MediaTree/1.5 (https://github.com/mediatree)`，`Accept: application/json`，`follow_redirects=True` |
| | `_clean_html` | 31-37 | **先 `unescape` 再 `re.sub(r"<[^>]+>")`**，再折叠空白 |
| | `_bangumi_staff_from_infobox` | 40-76 | infobox → `cast` / `crew` |
| | `search_bangumi` | 79-125 | 搜索 + 缓存 |
| | `fetch_bangumi_detail` | 128-178 | 详情 + 缓存 + 组装 legacy dict |
| `backend/app/javdb.py` | `_last_request` / `_req_lock` / `_javdb_semaphore` | 12,13,15 | 3 s 间隔的状态 |
| | `_clean_html_text` | 18-21 | **先剥标签再 `unescape`**（与 Bangumi 相反） |
| | `_rate_limit` | 24-31 | start-to-start 限速 |
| | `_limited_get` | 34-37 | 唯一出网出口 |
| | `_get_client` | 40-54 | 单例客户端，浏览器 UA + `Accept: text/html` |
| | `_get_cached` / `_set_cache` | 57-76 / 79-89 | `javdb_cache` 读写 |
| | `_parse_movie_page` | 92-208 | HTML → dict（15 个可能的键） |
| | `_jav_code_variants` | 211-232 | 模糊变体 |
| | `search_javdb` | 235-348 | 主搜索 + 模糊链 + 缓存 |
| | `batch_fetch_metadata` | 351-385 | 批量（**当前无调用方**，见 D-06） |
| `backend/app/scrapers/bangumi_scraper.py` | `BangumiScraper.search` | 14-28 | `limit` 默认 10，内部最多 5（上游 `[:5]`） |
| | `get_detail` | 30-44 | → `normalize_result` |
| | `full_scrape` | 46-209 | 三段**同源**回退 |
| | `normalize_result` | 211-234 | legacy dict → `ScrapeResult` |
| | `_candidate_from_dict` | 236-249 | → `ScrapeCandidate` |
| `backend/app/scrapers/javdatabase_scraper.py` | `search` | 18-44 | 至多 1 条候选 |
| | `get_detail` | 46-58 | → `normalize_result` |
| | `full_scrape` | 60-77 | 门 + `get_detail(code)` + `exact=True` |
| | `normalize_result` | 79-116 | legacy dict → `ScrapeResult` |
| | `_fetch_raw` | 118-134 | `scraper_cache`（与 `javdb_cache` 是**两层**缓存） |
| | `_load_thumbnails` | 137-148 | JSON 字符串 → list |
| | `_explicit_jav_code_flag` | 151-165 | 第 3 道门 |
| `backend/app/scrapers/utils.py` | `scrape_result_to_legacy` | 53-113 | `ScrapeResult` → `_apply_scraped_data` 的 dict（**apply-fields 的真正来源**） |
| | `_thumbnail_json` | 41-50 | `javdb-thumbnails` 的组装规则 |
| `backend/app/scrapers/base.py` | `ScrapeCandidate` / `ScrapeStaff` / `ScrapeResult` | 10-68 | 三个数据类 |
| | `cached_task` | 156-179 | 进程内 single-flight（`_task_cache`） |
| | `parse_year` / `compact_staff` | 192-213 | 工具 |
| `backend/app/builtin_plugins/scrapers/{bangumi,javdatabase}/` | `plugin.json` + `plugin.py` | — | 清单：`name/version/label/description/entrypoint/class_name/supported_media_types/requires_api_key/enabled/builtin`；`plugin.py` 只做 `class BuiltinX(X): pass` |
| `backend/app/config.py` | `_INTERNAL_SCRAPER_POLICY_DEFAULTS` | 17-23 | 3 s / 24 h 等策略常量 |
| | `Settings.__init__` / `_apply_internal_scraper_policy_defaults` | 79-85 | 强制覆盖 |
| | `load_persisted_config` / `save_config` | 161-190 | 跳过策略键 |
| `backend/app/db/migrations.py` | `javdb_cache` / `scraper_cache` 建表 | 138-145 / 191-200 | 两层缓存表结构 |
| `backend/app/database.py` | `get_scraper_cache` / `set_scraper_cache` | 1405-1440 | 通用缓存（Bangumi 用） |
| | `_is_empty_scraper_cache_payload` | 1401-1402 | 空结果判定（`None` / `{}` / `[]`） |
| | `get_movie_detail` 的 `javdb_cache` 回填 | 1087-1122 | **读取方在 B6**，这里只引用 |

### 1.2 前端调用方

B5 的两个源没有专属前端页面。相关入口：

| 入口 | 前端方法 | 说明 |
|---|---|---|
| `POST /api/search-scrape` | `api.searchScrape(query, scraper, media_root)` | `scraper='bangumi'` 或 `'javdatabase'` 时走本规格；`'auto'` 时 javdatabase 只有库允许才参与（`scanner.py:1472-1476`） |
| `POST /api/rescrape-folder` / `/api/rescrape-folder-manual` | `api.rescrapeFolder*` | 单源（`build_configured_rescrape_chain`，`scanner.py:224-232`） |
| `POST /api/javdb/fetch` | **无前端调用方**（`contracts/routes.yaml` 的 `frontend_callers: []`） | 供脚本使用；`media_root` 经 `_require_enabled_media_root` 规范化 |
| 库设置里的刮削器下拉 | `api.getScrapers()` / `api.saveLibrarySettings()` | `supported_media_types` 决定可选性 |

### 1.3 不在本规格范围内

- 跨源回退链的拼接与遍历（`scanner.build_fallback_chain` / `scrape_for_library`）→ **B3a**
- 刮削结果的"放行"判定与 `pending_review`（`scanner.py:664-736`）→ **B3a**（本规格只指出 `sb == "javdatabase"` 的短路，见 §3.7）
- `_apply_scraped_data` 的 SQL 与依赖 NULLIF/COALESCE 的字段合并 → **B3b**
- 封面下载与压缩（`covers.download_and_compress_cover`）与缓存键 → **B2 / E11**
- `get_movie_detail` 的 `javdb_cache` 回填与 `/api/detail/{id}` 的响应结构 → **B6 / E1**
- TMDB 侧的一切（`tmdb.py`、`tmdb_*_search` 伪步骤、Logo 优先级）→ **B4**
- 标题匹配的清洗算法（`title_match.py` 的 `clean_search_title` / `build_search_queries` / `title_matches`）→ **B1**；本规格只引用其调用点
- 插件管理（启用/停用/迁移）→ **E10c / DIFF-014**

---

## 2. 对外接口

B5 的产品边界是 **WIT `apply-fields`**，不直接拥有 HTTP 路由。下表列出"间接暴露"的三条路由，只用于说明字段如何被消费；路由契约以 `contracts/routes.yaml` 为准。

### 2.1 `POST /api/javdb/fetch`（`metadata.javdb_fetch`，`main.py:814-819`）

- 鉴权：app。`timeout_ms = 120000`。
- query：`code`（必填，`Query(...)`）、`media_root`（默认 `""`）。
- 成功：命中返回 `_parse_movie_page` 的 dict；未命中返回 `{"error": "Not found"}`。**两者都是 200。**
- 错误：`media_root` 不可用 → `400`；`ensure_javdatabase_allowed` 为假 → `400` `{"detail": "Javdatabase is only available for libraries using the javdatabase scraper"}`。
- 副作用：命中时写 `javdb_cache`（经 `search_javdb`）。

### 2.2 `POST /api/search-scrape`（`metadata.search_scrape`，`main.py:468`）

- body：`{query, scraper, media_root}`，`scraper` 默认 `tmdb_movie`。
- `scraper='bangumi'` → `BangumiScraper.search(query, limit=10)`，**实际最多 5 条**（`bangumi.py:99` 的 `[:5]`）。
- `scraper='javdatabase'` → **最多 1 条**（`javdatabase_scraper.py:26-42` 只包一个候选），且库不允许时抛 `ValueError` → 400。
- `scraper='auto'` → 依次 `tmdb_movie → tmdb_tv → tmdb_collection → bangumi → javdatabase`（`_AUTO_MANUAL_SEARCH_CHAIN`，`scanner.py:257-263`），javdatabase 需要库允许。

### 2.3 `POST /api/rescrape-folder` / `-manual`

- `preferred == 'javdatabase'` 且库不允许 → `{"ok": false, "error": "Javdatabase is only available for libraries using the javdatabase scraper"}`（`scanner.py:1217-1218`、`:1577-1578`）。
- 单源链（`build_configured_rescrape_chain`），不走跨源回退。

---

## 3. 内部逻辑

### 3.1 Bangumi 搜索（`bangumi.search_bangumi`，`:79-125`）

| 条件 | 结果 | 行 |
|---|---|---|
| 缓存命中（`bangumi_search:type{label}:{query}`，TTL 168 h） | 直接返回缓存列表 | 81-85 |
| `bangumi_type` 为空 | `type_label = "all"`，**query 不带 `type`** | 80, 92-93 |
| `bangumi_type` 非空 | `params["type"] = bangumi_type`（字符串原样，不经校验） | 92-93 |
| HTTP 200 | `for item in data["list"][:5]` 组装 | 99 |
| 单条字段 | `source="bangumi"`、`source_id=str(item["id"])`、`media_type=str(item.get("type", 0))`、`type_label=_TYPE_LABELS.get(type,"")`、`title=name_cn or name or query`、`original_title=name or ""`、`overview=_clean_html(summary)`、`poster_url=images.large or common or medium`、`release_date=air_date`、`score=rating.score`、`votes=rating.total`、`eps=eps_count or eps`、`bgm_url=item.url`、`raw=item` | 103-117 |
| `raise_for_status` 抛错（4xx/5xx） | `logger.warning`，**不 return**，继续走"写缓存" | 97, 119-120 |
| 其他异常 | `logger.warning`，同上 | 121-122 |
| 是否写缓存 | **总是**调用 `set_scraper_cache`（空列表会被 `database.py:1432-1435` 转成 DELETE） | 124 |
| `data["list"]` 缺失 | `.get("list", [])` → 空列表，**不抛错** | 99 |

`lang` 参数**存在但未使用**（`:79` 声明，函数体零引用）。

### 3.2 Bangumi 详情（`bangumi.fetch_bangumi_detail`，`:128-178`）

| 条件 | 结果 | 行 |
|---|---|---|
| 缓存命中（`bangumi_detail:anime:{id}`，168 h） | 返回缓存 dict | 129-133 |
| 200 | 组装 19 个键 | 151-171 |
| `type` | `str(data["type"])`，**不是**中文 | 154 |
| `title` | `name_cn or name`（**可能为 `""`**） | 156 |
| `eps` | `total_episodes or data.get("eps", 0)` | 162 |
| `genre` | `", ".join(tags[:10])`，无 tag 时 `None` | 148, 165 |
| `bgm_url` | `https://bgm.tv/subject/{id}`（拼字符串，不出网） | 166 |
| `collection_total` | `collection.collect`，缺省 `0` | 167 |
| `cast` / `crew` | `_bangumi_staff_from_infobox(infobox)` | 149, 168-169 |
| 成功 | 写缓存并返回 | 172-173 |
| `raise_for_status` 抛错 | `logger.warning` 后**落到函数末尾** → 返回 `None`（**不写缓存**） | 174-175 |
| 其他异常 | `logger.warning` + `return None`（**不写缓存**） | 176-178 |

**注意 `except` 的不对称**：HTTP 错误分支没有 `return None`（靠函数末尾隐式返回），其他异常分支显式 `return None`。两者结果相同，但**缓存副作用不同都不写**——正确。这是 B5 唯一"靠隐式返回"的地方，Rust 里必须显式写 `None`。

### 3.3 Bangumi infobox → cast / crew（`:40-76`）

| 输入形态 | `cast` 追加 | `crew` 追加 | 行 |
|---|---|---|---|
| `infobox` 不是 `list` | `[]` | `[]` | 43-44 |
| 元素不是 `dict` | 跳过 | 跳过 | 58-59 |
| `key ∈ {声优, 主演, 演员, Cast}` | `{"name": n, "role": "", "source": "bangumi"}` | — | 45,72-73 |
| `key ∈ crew_map` | — | `{"name": n, "job": crew_map[key], "department": key, "source": "bangumi"}` | 46-56,74-75 |
| `value` 是 `list` | 逐个取值 | 同 | 62 |
| `value` 不是 `list` | `[value]` 单元素 | 同 | 62 |
| 元素是 `dict` | 取 `v` 或 `name` | 同 | 65-66 |
| 取到的名字 `strip()` 后为空 | 丢弃 | 丢弃 | 69-71 |

`crew_map`（**顺序即字面量顺序**，`department` 存中文 key）：`导演→Director`、`监督→Supervisor`、`系列导演→Series Director`、`动画监督→Animation Director`、`脚本→Writer`、`编剧→Writer`、`原作→Original Creator`、`制作→Studio`、`动画制作→Studio`。12 条边界语料的金标是 `bangumi.infobox.json`。

### 3.4 Bangumi 插件层

`normalize_result`（`bangumi_scraper.py:211-234`）：

| 输出 | 规则 | 行 |
|---|---|---|
| `source` | 硬编码 `"bangumi"` | 218 |
| `source_id` | `str(raw.source_id or raw.bangumi_id or "")` | 216 |
| `title` | `raw.title or ""` | 220 |
| `original_title` | `raw.original_title or None` | 221 |
| `year` | `parse_year(raw.release_date)` = 前 4 位数字 | 222, `base.py:192-196` |
| `media_type` | 硬编码 `"tv"`（**即使 Bangumi 返回 type=1 书籍 / type=4 游戏**） | 223 |
| `overview` | `raw.overview or None` | 224 |
| `cover_url` / `poster_url` / `thumbnail_url` | 全部 = `poster_url`（三字段同值） | 225-227 |
| `cast` / `crew` | `compact_staff(..., source="bangumi")`，**丢弃 `name` 为空的条目** | 228-229, `base.py:211-213` |
| `genres` / `tags` | 同一个 list：`genre` 按 `,` 切分后 `strip` 去空 | 213-215, 230-231 |
| `bangumi_id` | = `source_id` | 232 |
| `backdrop_url` / `still_url` / `studios` / `tmdb_id` / `javdb_id` | **不设**（默认 `None` / `[]`） | — |

`full_scrape`（`:46-209`）的三段同源回退与"放宽接受"规则：

| 阶段 | 查询来源 | 放宽接受条件 | 行 |
|---|---|---|---|
| 1. 主搜索 | `build_search_queries(clean_title, [raw_title, code])`，逐条试 | `not matched and query == primary_query and len(results) <= 2 and _is_specific_search_query(query)` → 视为匹配 | 73-112 |
| 2. type=6 | 同样的 queries，`bangumi_type="6"` | 同上 | 114-149 |
| 3. 别名 | 首轮候选的 `original_title`（去重、最多 5 个、排除已在 queries 里的），再 `build_search_queries(..., extra_aliases=aliases)`，只用前 3 条新查询 | 放宽条件里的 `primary_query` 换成 `alias_queries[0]` | 151-197 |
| 收尾 | `get_detail(best.source_id)` → `scrape_result_to_legacy(exact=False)` + `_search_match_passed=True` | — | 203-209 |
| `clean_title` 为空 | 直接 `return None`（**一个请求都不发**） | 63-65 |

### 3.5 Javdatabase 插件层

`normalize_result`（`javdatabase_scraper.py:79-116`）：

| 输出 | 规则 | 行 |
|---|---|---|
| `source_id` | `dvd_id or source_id or ""`（`_fetch_raw` 会用请求 code 兜底，见 `:130-132`） | 80 |
| `title` | `raw.title or ""` | 101 |
| `original_title` | `raw.original_title or raw.title or None`（**与 title 同值**） | 102 |
| `year` | `parse_year(raw.release_date)` | 103 |
| `media_type` | 硬编码 `"movie"` | 104 |
| `overview` | `raw.overview or 第一个非空 javdb_comments` | 86, 105 |
| `cover_url` / `poster_url` | `raw.cover_remote` | 106-107 |
| `thumbnail_url` / `still_url` | `thumbs[0]`，无缩略图时 `cover_url`（`thumbnail_url`）/ `None`（`still_url`） | 108-109 |
| `cast` | `actress` 按 `[,，、/]` 切分（**全角逗号、顿号、斜杠都算分隔符**）→ `ScrapeStaff(name, role="", source="javdatabase")` | 87-91 |
| `crew` | 只有两条：`director → job=Director`、`studio → job=Studio`（`department` 留空） | 92-96 |
| `genres` | `genre` 按 `,` 切分 | 97, 112 |
| `studios` | `[studio]` 或 `[]` | 112 |
| `javdb_id` | = `source_id` | 114 |
| `backdrop_url` / `tmdb_id` / `bangumi_id` | 不设 | — |

`_fetch_raw`（`:118-134`）是**第二层缓存**：

```
cache_key = f"javdb_search:code:{code}"        # scraper_cache 表，source='javdatabase'，TTL 24 h
命中 → 返回（空 dict 视为 miss 并被 DELETE）
未命中 → javdb.search_javdb(code)
       → data 非 None 时 setdefault("source_id", code) / setdefault("dvd_id", code)
       → set_scraper_cache(name, key, data or {})   # 空 → DELETE
```

所以一次 Javdatabase 刮削命中率最高时**两层缓存都不发请求**；`javdb_cache` 是 code 级的原始解析结果，`scraper_cache` 是同一份数据在插件层的副本（**冗余**，见 D-06）。

### 3.6 两个源的 `search` / `get_detail` / `full_scrape` 对照

| 方法 | Bangumi | Javdatabase |
|---|---|---|
| `search(query, limit)` | `search_bangumi(query, bangumi_type=None)` → `rows[:limit]`（上游已截 5） | `_fetch_raw(query)` → 0 或 1 条候选 |
| `search` 的 `media_type` 参数 | 忽略 | 忽略 |
| `search` 的 `bangumi_type` 参数 | **只有 `BangumiScraper.search` 有**（`:20`），WIT 的 `search` 没有这个参数 | — |
| `get_detail(id)` | `fetch_bangumi_detail(str(id))` | `_fetch_raw(str(id))` |
| `get_detail` 的 `media_type` 参数 | 忽略（`normalize_result` 恒 `tv`） | 忽略（恒 `movie`） |
| `full_scrape` 返回 | legacy dict（`_exact_match=False`，`_search_match_passed=True`） | legacy dict（`_exact_match=True`，无 `_search_match_passed`） |
| `cached_task` 去重键 | `("search", type, query, limit)` / `("detail", id)` | `("search", query, limit)` / `("detail", id)` |

### 3.7 编排层的两条硬编码（**B3a**，B5 只指出）

```python
# scanner.py:664-670 —— javdatabase 无条件放行
passed = (
    sb == "javdatabase"
    or bool(data.get("_exact_match"))
    or bool(data.get("_search_match_passed"))
    or title_matches(data.get("title", ""), search_name, code)
    or title_matches(data.get("original_title", ""), search_name, code)
)
```

`sb == "javdatabase"` 让 Javdatabase 的结果**永远跳过标题匹配判定**。金标 `applicability.json.title_match_pass_rule` 记录了这条并对 `title_matches` 做了三组探测（含 `code=''` 时的 `False`）。注意：`pending_review` 的打标要求 `_exact_match` 与 `_search_match_passed` **都为假**（`scanner.py:713-718`），而 javdatabase 的 legacy dict 恒有 `_exact_match=True`，所以 **Javdatabase 永远不会被标为待审**。

`scanner.py:202-203`（javdatabase 链 = 自己）与 `scanner.py:212-218`（bangumi 链追加 tmdb）已在上文 Q2/Q3 说明。

### 3.8 默认值与常量

| 常量 | 值 | 出处 | 内部策略？ |
|---|---|---|---|
| `javdb_request_interval` | `3.0` s | `config.py:19,59` | ✅ 强制覆盖，不可配置 |
| `javdb_cache_hours` | `24` h | `config.py:18,58` | ✅ |
| `bangumi_cache_hours` | `168` h | `config.py:21,61` | ✅ |
| `tmdb_cache_hours` | `168` h | `config.py:20,60` | ✅（B4 用） |
| `scraper_http_timeout` | `10.0` s | `config.py:67` | ❌ 可通过 `/api/config` 配置 |
| `scraper_api_concurrency` | `8` | `config.py:66` | ❌ 可配置（两个源的信号量容量） |
| `javdb_base_url` | `https://www.javdatabase.com` | `config.py:57` | ❌ 可配置（用户在设置里可改镜像） |
| Bangumi 搜索上限 | 5 | `bangumi.py:99`（`data.get("list", [])[:5]`） | 硬编码 |
| 搜索候选上限 | 3（匹配循环） | `bangumi_scraper.py:86,128,180` | 硬编码 |
| 别名上限 | 5 收集 / 3 使用了 3 条 | `bangumi_scraper.py:157,165` | 硬编码 |
| 详情页大小门槛 | `> 5000` 字符 | `javdb.py:272,290,335` | 硬编码 |
| 缩略图上限 | 16 | `javdb.py:192` | 硬编码 |
| Bangumi tag 上限 | 10 | `bangumi.py:148` | 硬编码 |
| `_MAX_TASK_CACHE_SIZE` | 256 | `base.py:83` | 进程内 single-flight 上限 |

### 3.9 空值处理

| 概念 | Bangumi | Javdatabase | 下游影响 |
|---|---|---|---|
| `None` vs `""` | `fetch_bangumi_detail` 用 `""` 表示"上游没有"（如 `original_title`），`normalize_result` 再转 `None` | `_parse_movie_page` **不写键**表示缺失（不是写 `None`）；`normalize_result` 读 `.get()` 得 `None` | `utils._opt` 一律 `""` → `None`（见 §7） |
| 空缓存载荷 | `[]` / `{}` → `database.py:1401-1402` 判定 | `{}` → `javdb.py:72,81` 判定 | 两者都**删行**，不写缓存 |
| `data == {}` | — | `_get_cached` 删行 + 返回 `None`；`_set_cache` 只删不写 | 金标 `javdb.cache.empty_dict` |
| JSON 损坏 | `get_scraper_cache` 返回 `None`，**不删行** | `_get_cached` 同（`javdb.py:68-71`） | 金标 `javdb.cache.corrupt_json`（`rows_after` 仍有该行） |
| `genre` 空 | `None`（`bangumi.py:165`） | 不写键，`normalize_result` 得 `[]` | `apply-fields.genre` 分别是 `null` / `null` |
| `title` 空 | `get_detail` 成功但 `title=""` → `full_scrape` 返回 `None`（`bangumi_scraper.py:204-205`） | `get_detail` 里 `if not raw.get("title"): return None`（`:54-55`） | 都不落库 |

### 3.10 时间与时区

- `javdb_cache.fetched_at` 由 SQLite `datetime('now')` 写入（**UTC**，格式 `YYYY-MM-DD HH:MM:SS`，无时区后缀）。
- 比较用的是 `datetime.now()`（**本地时间**，naive）+ `datetime.fromisoformat(stored)`（`javdb.py:65-66`）。**只有 `TZ=UTC` 时两者可比**；非 UTC 部署下 TTL 会整体偏移（D-05）。
- `scraper_cache.fetched_at` 同构（`database.py:1416-1417`）。
- 金标做法：`fetched_at` 只记录**形状**（`fetched_at_shape`）与**过期判定结果**，不记录时间值。所有运行都在 `TZ=UTC` 下进行，脚本强制校验。

### 3.11 并发

| 机制 | 作用域 | 位置 | 语义 |
|---|---|---|---|
| `_req_lock` | 进程内 | `javdb.py:13` | 3 s start-to-start 间隔（Q1） |
| `_javdb_semaphore` | 进程内 | `javdb.py:15` | 同时在飞 ≤ `scraper_api_concurrency` |
| `_bangumi_semaphore` | 进程内 | `bangumi.py:10` | 同上（Bangumi 无间隔限制） |
| `_task_cache` | 进程内 | `base.py:81-83` | 相同 `(scraper, *key)` 的进行中请求合并（single-flight），完成即移除 |
| `should_bypass_scraper_cache()` | ContextVar | `scraper_cache_policy.py` | 手动扫描/rescrape/手动应用绕过（`scanner.py:908-913` 等） |

**可取消点**：Python 侧没有取消机制；Rust 侧必须在插件宿主层提供超时（`scraper_http_timeout` = 10 s / 请求）与任务级取消。金标不覆盖取消。

---

## 4. 数据读写

### 4.1 读取

```sql
-- Bangumi 缓存（database.get_scraper_cache:1410-1412）
SELECT data, fetched_at FROM scraper_cache WHERE source=? AND query=?

-- Javdatabase 两层缓存
SELECT data, fetched_at FROM javdb_cache WHERE code=?                    -- javdb._get_cached:61
SELECT data, fetched_at FROM scraper_cache WHERE source=? AND query=?     -- _fetch_raw:123

-- 库设置（B3a 的门 1）
SELECT * FROM library_settings WHERE media_root=?                         -- database.get_library_settings:1281
```

`javdb_cache` 的**第二个读取方在 B6**：`database.get_movie_detail:1089` `SELECT data FROM javdb_cache WHERE code=?`（无 TTL 判定，见 Q5）。

### 4.2 写入

```sql
-- Bangumi（经 database.set_scraper_cache:1436-1439）
INSERT OR REPLACE INTO scraper_cache (source, query, data, fetched_at) VALUES (?,?,?,datetime('now'));

-- Javdatabase 第 1 层（javdb._set_cache:86-88）
INSERT OR REPLACE INTO javdb_cache (code, data, fetched_at) VALUES (?, ?, datetime('now'));

-- Javdatabase 第 2 层（javdatabase_scraper._fetch_raw → set_scraper_cache）
INSERT OR REPLACE INTO scraper_cache (source, query, data, fetched_at) VALUES (?,?,?,datetime('now'));

-- 空载荷一律转成删除
DELETE FROM javdb_cache  WHERE code=?                  -- javdb.py:73,82
DELETE FROM scraper_cache WHERE source=? AND query=?   -- database.py:1424,1433
```

**事务边界**：每次写入后立即 `await db.commit()`（`javdb.py:83,89`；`database.py:1425,1440`）。Python 侧只有**一个**共享连接（F-01），所以"立即 commit"实际上会连带提交别处未完成的语句；Rust 侧必须由 storaged 的独立事务保证"一行缓存写入是一个事务"。

**B5 不写 `movies`**：`javdb.batch_fetch_metadata`（`:351-385`）确实直接 `UPDATE movies`，但它**没有任何调用方**（全仓 grep 只命中 `main.py` 的 `search_javdb` 导入），属于死代码（D-06）。字段落库全部由 `_apply_scraped_data` 负责。

### 4.3 对应的 storaged 命令草案

| 命令 | 入参 | 所有者列组 | 来源 |
|---|---|---|---|
| `cache.scraper.get` | `source, query, max_hours, bypass` | `scraper_cache`（读） | `database.get_scraper_cache` |
| `cache.scraper.put` | `source, query, data_json` | `scraper_cache`（写，B5） | `database.set_scraper_cache` |
| `cache.scraper.delete` | `source, query` | `scraper_cache`（写，B5） | 同上 |
| `cache.javdb.get` | `code, max_hours, bypass` | `javdb_cache`（读） | `javdb._get_cached` |
| `cache.javdb.put` | `code, data_json` | `javdb_cache`（写，**B5**） | `javdb._set_cache` |
| `cache.javdb.delete` | `code` | `javdb_cache`（写，**B5**） | 同上 |
| `catalog.library_settings.get` | `media_root` | `library_settings`（读，E1） | `database.get_library_settings` |

**列组冲突提示**：`javdb_cache` 的读取方有两个所有者（B5 的 `_get_cached` 与 B6 的 `get_movie_detail`），写入方只有 B5。建议 `javdb_cache` 的写权限授予 metadata（B5/E10），读权限同时授予 metadata 与 catalog（E1）；这条需要契约负责人在 D3 阶段确认，本卡只提出**CCR 提案 C-2**（写入 §4.3，不落 `ccr/` 文件，因为 `ccr/` 不属于 B 车道）。

---

## 5. 边界与异常

| 场景 | Bangumi 行为 | Javdatabase 行为 |
|---|---|---|
| 上游 404 | `raise_for_status` → `warning` → 返回 `None`，不写缓存（金标 `bangumi.detail.999999999`） | 详情页 404 会让 `raise_for_status` 抛错 → 整个 `search_javdb` 返回 `None`（`:336-338,343-345`） |
| 上游 5xx | 同 404 | 模糊搜索页 5xx 会**中止整个变体循环**（金标 `fuzzy-search-5xx-aborts`） |
| 上游返回非 JSON | `resp.json()` 抛 `ValueError` → `except Exception` → `warning` → 搜索返回 `[]` / 详情 `None` | 解析 HTML 不涉及 JSON，失败在 `_parse_movie_page` 的正则上（不抛错，只是缺键） |
| 空结果 | `list` 缺失或空 → `[]`，**不写缓存**（金标 `bangumi.search.zzzz…` 的 `scraper_cache_rows = []`） | 搜索页无卡片 + 直连 404 + 无变体 → `None`，**不写缓存** |
| 超时 | `httpx.TimeoutException` ⊂ `Exception` → `warning` → `[]`/`None` | 同 |
| 图片下载失败 | `covers.download_and_compress_cover` 吞异常返回 `None`（**B2/E11 范围**） | 同（`.webp` 由 Pillow 解码，`is_safe_image_url` 允许 `www.javdatabase.com`） |
| `title` 为空 | `full_scrape` 返回 `None` | `get_detail` 返回 `None` |
| 编码 | 两个源都固定 `resp.text`（UTF-8 声明） | 同 |
| `scraper-raw` 体积 | 单条 Bangumi 详情可到 30+ KB（`detail.8` 的 `raw_bytes` 约 26 KB） | 约 2 KB |

**体积风险**：`apply-fields.scraper-raw` 携带**整份上游 JSON**（`utils.py:102`）。Bangumi 详情的 `raw` 含完整 `infobox`（subject 8 有 60+ 条），落库后 `movies.scraper_raw` 单行可达数十 KB。Rust 侧必须原样保留（`05-data-compat` 的表结构不变），但**金标里只存 sha256 与字节数**（`_legacy_shape` 的 `_raw_sha256`），避免单个 fixture 超过 1 MB 红线。

---

## 6. 可疑行为（登记为"待批准"DIFF）

| # | 现象 | 证据 | 建议 | DIFF |
|---|---|---|---|---|
| D-01 | **Bangumi 的数据写进 `javdb_*` 字段**：`javdb-url` = `https://bgm.tv/subject/8`（且搜索路径是 `http://`）、`javdb-score` = Bangumi 评分 8.3、`javdb-likes` = 收藏数 18960、`javdb-thumbnails` = 1 张海报 | `utils.py:80-83`；金标 `bangumi.apply_fields.json` | 保留现状（字段名是历史包袱，改字段名会破坏库兼容与前端读取）；在 Rust 中把它们实现为普通的 "extra link / score / likes / thumbs" 槽位，**不**按名字推断来源 | 待立项 |
| D-02 | Bangumi 的"动画制作"落在 **crew**（`job="Studio"`）而 `studios=[]`；Javdatabase 的 studio 两者都填（`studios=["S1 NO.1 STYLE"]` 且 crew 里也有一条） | `bangumi.py:54-55,75`；`javdatabase_scraper.py:95-96,112`；金标 `apply_fields.coverage.json` | 保留现状；Rust 不要在插件里"补齐" `studios` | 待立项 |
| D-03 | **`javdb_score` / `javdb_likes` 的选择器与当前上游不符**：`rating_on.png` / `id="post-ratings"` 在 A7 录制的详情页出现 0 次，页面改用 `.wp-postratings-vote` + `data-rating` 并显示 `(No Ratings Yet)`，因此两个字段恒为 `None` | `javdb.py:152-164`；金标 `javdb.parse.json` 的 `rating_on_png=0`、`post_ratings_block=false`、`no_ratings_yet=true` | 金标按现有选择器锁住 `None`；是否更新选择器由总协调在 E9 决定（更新会改变用户可见的评分） | 待立项 |
| D-04 | **卡片正则只认相对路径 `/movies/…`，而当前搜索页用绝对 URL**，导致 ① 首次搜索的"命中 code 就采用"永远不触发 ② 模糊评分的候选永远为空 ③ 真实站点上模糊链只能靠"直连 URL + >5000 字符"命中 | `javdb.py:258,313`（`href=\"(/movies/[^\"]+)\"`）；金标 `javdb.parse.json`：`relative_movie_anchors_inside_cards = 0` vs `absolute_movie_anchors_in_document = 7`；`javdb.fuzzy.json.absolute-anchors-never-match` → `None` | 按现状实现（金标锁 `None`）；修选择器属于行为变更，需总协调批准后重生成金标 | 待立项 |
| D-05 | **3 s 间隔是"发起-发起"且是进程内单例**：`_last_request` 在 `client.get()` 之前写入，所以慢请求不会补偿；`_last_request` 是模块全局，多 worker / 多进程部署时每个进程各自计数 | `javdb.py:12,28-31,34-37`；金标 `rate_limit.json` | Rust 用 `mt-net` 的宿主级 `min_interval_ms`（跨插件串行、跨进程共享同一 runner 即可），并在规格里写明"start-to-start"；不得改成"响应结束 → 下次发起" | 待立项 |
| D-06 | **`javdb_cache` 与 `scraper_cache` 冗余**：同一次 Javdatabase 刮削把同一份 dict 写进两张表（key 分别是 `code` 与 `javdb_search:code:{code}`），TTL 都是 24 h，但过期判定用两套代码 | `javdb._set_cache` vs `javdatabase_scraper._fetch_raw`；金标 `javdb.cache.json` 与 `javdb.search.json` | 保留两层（`javdb_cache` 还被 B6 的详情接口读到，不能删）；Rust 实现按现状双写，并在 storaged 里用两个列组 | 待立项 |
| D-07 | **`batch_fetch_metadata` 是死代码，且是 Javdatabase 唯一的"插件直接写 `movies`"扇区** | `javdb.py:351-385`；全仓 grep 无调用方 | Rust 不实现该函数（WIT 插件也禁止写库，ADR-008）。登记为"删除死代码"，不算行为差异 | 待立项 |
| D-08 | **`_explicit_jav_code_flag` 在 `local_metadata` 能解析成非对象 JSON 时抛 `AttributeError`**（`"[]"`、`"123"`、`"null"`、`"true"`、`'"str"'` 都触发），异常从 `full_scrape` 冒出，被 `scanner.process_folder` 的 `except Exception` 吞成"该文件夹失败" | `javdatabase_scraper.py:156-165`；金标 `applicability.json` 的 `gate.non_object_json`（`raised = "AttributeError: 'list' object has no attribute 'get'"`）与 `javdb.full_scrape.gate.non_object_json` | Rust 按"非对象 → `None`（通过门）"实现，不抛错 | 待立项 |
| D-09 | **Javdatabase 的 `overview` 混入站点样板与评分控件文字**：录制值结尾是 `JAV Database only provides official, legitimate & legal links to download, stream or purchase JAV videos. 5 Stars 4 Stars 3 Stars 2 Stars 1 Star (No Ratings Yet)` | `javdb.py:194-206`（About 段落的正则终止条件太宽）；金标 `javdb.apply_fields.json.overview` | 保留现状（清洗会改变用户可见文案）；是否截断由总协调决定 | 待立项 |
| D-10 | **`title_matches` 的 `code` 参数让 javdatabase 的放行短路形同虚设，且 `sb == "javdatabase"` 让它彻底不判定**，于是 Javdatabase 的结果永远不会进 `pending_review` | `scanner.py:664-670,713-718`；金标 `applicability.json.title_match_pass_rule` | 属 B3a；Rust 必须逐字复现（否则待审队列行为改变） | 待立项（归 B3a） |
| D-11 | **`search_bangumi` 的 `lang` 参数完全未使用** | `bangumi.py:79`，函数体零引用 | Rust 签名里不要保留该参数（WIT 也没有） | 待立项 |
| D-12 | **Bangumi 的 `media_type` 恒为 `"tv"`，即使上游 `type=1`（书籍）/`type=4`（游戏）**；`apply-fields.tmdb-type` 仍为 `null`（因为 `source != "tmdb"`） | `bangumi_scraper.py:223`、`utils.py:85` | 保留现状 | 待立项 |
| D-13 | **`fetch_bangumi_detail` 的 HTTP 错误分支靠隐式 `return None`**（`except` 里没有 `return`），与其他分支风格不一致 | `bangumi.py:174-175` | Rust 显式返回 `None`，语义不变 | 待立项 |
| D-14 | **搜索页的 404 页本身有 ~56 KB**，所以 `len(text) > 5000` 这个门槛对 javdatabase **不具区分力**（真正起作用的是 `status == 200`） | 金标 `javdb.search.json.direct_probes`：`zzzz-999` → `status=404, body_len=56752, passes_size_gate=false` | Rust 保留两个条件（`status==200 && len>5000`），不要"优化"成只看状态码 | 待立项 |

> 以上 14 条**全部未提交到 `09-diff-registry.md`**：按 ADR-012 与卡片的路径限制，B5 只能写 `specs/`、`tools/golden/`、`fixtures/golden/`、`lanes/B/B5.md`。请总协调把它们转登记为 DIFF-055 起的条目（建议顺序同本表）。

---

## 7. 金标说明

### 7.1 输入集合

| 输入 | 来源 | 说明 |
|---|---|---|
| `fixtures/upstream/tape.jsonl` | A7 | 48 条录制中的 **Bangumi 8 条 + Javdatabase 8 条**被直接使用；另含 1 条 `lain.bgm.tv` 图片 CDN（本规格不使用，图片下载属 E11） |
| `fixtures/upstream/responses/bangumi/*` | A7 | `detail 8` / `detail 253` / `detail 999999999`(404) / `search 攻壳机动队`(×2: 全部 + type=2) / `search 白箱` / `search zzzz-no-such-anime-zzzz` |
| `fixtures/upstream/responses/javdatabase/*` | A7 | `detail ssis-001`(200) / `detail zzzz-999`(404) / `detail zzzz999`(404) / `detail zzzz`(404) / `search SSIS-001` / `search ZZZZ` / `search ZZZZ-999` / `search ZZZZ999` |
| 合成输入（仅用于纯函数与决策表） | 本脚本 | `_jav_code_variants` 的 21 条语料、`_clean_html` 的 10 条语料、infobox 的 12 条语料、`_explicit_jav_code_flag` 的 18 条矩阵、`ensure_javdatabase_allowed` 的 7 条矩阵、模糊决策的 7 个场景 |

**没有伪造上游响应**：所有"真实链路"数据都来自 A7 的回放表；合成数据只出现在 ① 纯函数语料（变体生成、HTML 清洗、infobox 映射、门矩阵）与 ② 模糊决策表（`javdb.fuzzy.json`，它把 `_limited_get` 换成桩以便分别驱动每个分支，桩返回的 HTML 在字段里明确标注为 `synthetic`）。两者都在 `MANIFEST.json` 的 `synthetic_scenarios` 与各 dataset 的 `note` 中说明。

### 7.2 输出格式

16 个 dataset（全部 `sort_keys=True`、`indent=1`、UTF-8、`\n`）：

| 文件 | 内容 | 大小 |
|---|---|---|
| `bangumi.api.json` | 7 个 API 层场景：请求序列 + 返回 dict + 缓存账本 | 81 KB |
| `bangumi.apply_fields.json` | 2 个详情 → `apply-fields` 映射 + 候选列表 | 74 KB |
| `bangumi.full_scrape.json` | 3 个同源回退场景（含真实 miss） | 2 KB |
| `bangumi.infobox.json` | 12 条 infobox → cast/crew | 5 KB |
| `javdb.search.json` | 4 个搜索链 + 3 个直连探测 | 7 KB |
| `javdb.apply_fields.json` | 2 个详情（1 成功 1 缺失）→ `apply-fields` + 候选 | 20 KB |
| `javdb.full_scrape.json` | 9 个门/链路场景（含 `AttributeError` 与 0 请求） | 37 KB |
| `javdb.pure.json` | 21 条变体 + 10 条 HTML 清洗 | 3 KB |
| `javdb.parse.json` | 真实详情页与搜索页的解析结果 + 命中标记 | 4 KB |
| `javdb.cache.json` | 7 个缓存行为场景（冷/热/过期/空/坏 JSON/绕过） | 6 KB |
| `javdb.fuzzy.json` | 7 个模糊决策场景（桩驱动） | 9 KB |
| `rate_limit.json` | 3 s 间隔的算法金标（假时钟） | 2 KB |
| `constants.json` | 策略常量、暴露面、端点、缓存键 | 3 KB |
| `apply_fields.coverage.json` | 两源 31 字段逐项覆盖 | 3 KB |
| `applicability.json` | 4 道门矩阵 + 特殊集证据 + 放行规则 | 9 KB |
| `replay_hit_rate.json` | 逐场景回放命中账本 | 4 KB |
| `MANIFEST.json` | 源文件 sha256、输出 sha256、回放命中率、字段覆盖、DIFF 索引 | 5 KB |

合计 **312 KB**，最大单文件 82 KB（远低于 1 MB 红线）。

`apply-fields` 的 JSON 形状（完整示例见 `bangumi.apply_fields.json` / `javdb.apply_fields.json`）：

```json
{
  "title": "string?",
  "original-title": "string?",
  "overview": "string?",
  "actress": "string?",
  "release-date": "string?",
  "duration": 147,
  "javdb-url": "string?",
  "javdb-score": 8.3,
  "javdb-likes": 18960,
  "javdb-thumbnails": "JSON string?",
  "cover-remote": "string?",
  "backdrop-url": null,
  "tmdb-id": null, "tmdb-type": null, "tmdb-season": null, "tmdb-episode": null,
  "episode-title": null, "episode-still": null,
  "scraper-source": "bangumi | javdatabase",
  "source-id": "string?",
  "bangumi-id": "string?", "javdb-id": "string?",
  "scraper-raw": "JSON string",
  "cast": [{ "name": "...", "role": null, "job": null, "department": null,
             "person-id": null, "profile-path": null, "source": "bangumi" }],
  "crew": [ ... ],
  "genre": "string?",
  "keywords": "string?",
  "studios": ["..."],
  "tagline": null, "status": null, "content-rating": null
}
```

**转换规则（唯一允许的三处改动，脚本里用 `assert` 锁死）**：

1. snake_case → kebab-case（`person_id` → `person-id`、`profile_path` → `profile-path`）。
2. `studios`：legacy dict 存 `", ".join(result.studios)`（`utils.py:105`），WIT 是 `list<string>`；金标同时记录 list 与 legacy 字符串并断言 `", ".join(list) == legacy` 逐字节相等。
3. `""` / 缺省 → `null`（`option<...>`）；三个 list 字段（`cast` / `crew` / `studios`）保持 `[]` 身份。

### 7.3 生成命令

```bash
PYTHONPATH=backend MT_NET_OFFLINE=1 TZ=UTC python3.11 -I \
  tools/golden/bangumi_javdb.py --out fixtures/golden/bangumi_javdb/
```

脚本强制校验 `TZ=UTC` 与 `MT_NET_OFFLINE=1`，任一不满足立即 `SystemExit`。

### 7.4 两次生成的 sha256

见 `lanes/B/B5.md` 的"验证证据"一节（实际执行的命令与输出原文）。

### 7.5 回放命中率（如实报告）

**总命中率 52/56 = 92.86%（miss 4）。按来源拆开：Javdatabase 40/40 = 100%，Bangumi 12/16 = 75%。**

| 来源 | 请求 | 命中 | 未命中 | 命中率 |
|---|---|---|---|---|
| Bangumi | 16 | 12 | 4 | 75.0% |
| Javdatabase | 40 | 40 | 0 | **100%** |
| 合计 | 56 | 52 | 4 | 92.86% |

未命中全部在 `bangumi.full_scrape` 的 3 个场景（其余 13 个 Bangumi 场景全中）：

| 场景 | 请求 | 命中 | 未命中 | 未命中的 URL |
|---|---|---|---|---|
| `bangumi.full_scrape.攻壳机动队` | 2 | 1 | 1 | `GET https://api.bgm.tv/v0/subjects/25256` |
| `bangumi.full_scrape.白箱` | 2 | 1 | 1 | `GET https://api.bgm.tv/v0/subjects/132471` |
| `bangumi.full_scrape.zzzz-no-such-anime-zzzz` | 2 | 0 | 2 | `search/subject/zzzz no such anime zzzz`（全部 + type=6 各一次） |

**原因（不是脚本缺陷，是录制覆盖不足）**：

1. `bangumi.full_scrape` 需要在搜索后抓 `get_detail(第一个候选的 source_id)`，而 A7 只录了 **subject 8** 与 **subject 253** 两个详情页。`攻壳机动队` 的首个候选是 **25256**（一本书，type=1），`白箱` 的首个候选是 **132471**（一个游戏，type=4）——两个都没录。
2. `zzzz-no-such-anime-zzzz` 这个查询在搜索接口里能命中（录了），但 `build_search_queries` 会把它清洗成 `zzzz no such anime zzzz`（下划线→空格），这个词形没录。同一路径的 `type=6` 变体自然也没录。
3. 未命中的请求在离线模式下抛 `OfflineMissError`，被冻结 Python 的 `except Exception` 吞掉，于是**降级为 `None` / `[]`** —— 这正是"上游不可达"的真实行为，因此这些场景仍然是有意义的金标（它们锁住的是"失败时怎么降级"，命中部分锁住的是"成功时请求哪些 URL"）。

**Javdatabase 侧 40 次请求全部命中**：`search_javdb` 的 4 个搜索场景（14 次）+ 3 次直连探测 + apply-fields/full_scrape/候选列表的重跑（23 次）。**Bangumi 的 API 层与 apply-fields 层 12/12 全部命中**（`search_bangumi` ×4 + `fetch_bangumi_detail` ×3 + 详情映射 ×3 + 候选 ×1 + `apply_fields.8` 的重复详情 ×1）。未命中严格集中在 `full_scrape` 的"第二个候选详情"与"清洗后的无结果查询"上。

**如果要补到 100%**：需要 A7 补录 4 条（`/v0/subjects/25256`、`/v0/subjects/132471`、`search/subject/zzzz no such anime zzzz` 与 `&type=6`）。本卡无权改 `fixtures/upstream/**`（A7 所有），已在 lane 文件里作为**后续动作**记录。**在补录之前，本卡不把命中率写成 100%，也不删除这 3 个场景**——它们覆盖的正是"A 源有结果但详情缺录制 → `full_scrape` 返回 `None`"这条最容易在 Rust 里写错的路径。

---

## 8. E8 / E9 的实现提示（不属于规格，供实现者参考）

1. **Bangumi 是纯 HTTP 插件**：`net` 白名单只需 `api.bgm.tv`（`lain.bgm.tv` 的图片下载由 artwork 模块负责，不经插件）。`cache.max_ttl_secs = 604800`（168 h）。
2. **Javdatabase 是 HTML 抓取插件**：`net` 白名单 `www.javdatabase.com`（若用户改 `javdb_base_url`，宿主需在使用者变更时刷新白名单——这条需要契约负责人确认，见 §11 的未决项）。`net.min_interval_ms = 3000` 由宿主强制，插件不得自己 sleep。
3. **`search` 的 `bangumi_type`**：WIT 的 `search` 签名只有 `(ctx, query, media_type, limit)`。Bangumi 的 `bangumi_type` 现在既不来自 `media_type`（插件忽略该参数）也不来自任何配置，只在 `full_scrape` 内部被显式传 `"6"`。因此 E8 应在插件内部实现类型重试，**不要**给 WIT 加参数（会触发 CCR）。
4. **`scraper-raw` 必须逐字节等于 `json.dumps(raw, ensure_ascii=False)`**：`_raw_sha256` 就是按这个序列化算的，Rust 用 `serde_json` 默认序列化的分隔符与键序**不同**，必须自定义（`05-data-compat` 的 `py_json_dumps`）。
5. **`javdb-thumbnails` 是 JSON 字符串，不是数组**：`apply-fields` 里它是 `option<string>`，`database.get_movie_detail` 再用 `json.loads` 反序列化。Rust 侧若改成数组会同时破坏 `Movies` 表与详情接口（DIFF-027 的键集合）。
6. **失败要返回 `None` 而不是空 dict**：`scrape_for_library` 用 `if not data or not data.get("title")` 判定（`scanner.py:661`），空 dict 与 `None` 等价，但 WIT 的 `option<resolved>` 只表达 `None`；不要在 `resolved` 里塞空字段。
7. **`exact-match` / `search-match-passed`**：Bangumi 的 legacy dict 恒有 `_search_match_passed=True`、`_exact_match=False`；Javdatabase 恒有 `_exact_match=True`、无 `_search_match_passed`。WIT `resolved` 的两个 bool 必须按此填充（B3a 的放行判定依赖它们）。

## 9. 评审清单（给 E8/E9 实现者与契约负责人）

- [ ] `apply-fields` 的 31 个字段与 §0-Q4 的覆盖表逐项一致（含 `javdb-url` 在 Bangumi 上也被填）。
- [ ] 3 s 间隔的语义是 **start-to-start**，且在并发下严格。
- [ ] Javdatabase 的 4 道门全部实现，第 3 门不通过时**零请求**。
- [ ] 模糊链的请求序列与 `javdb.search.json` 的 `javdb.search.ZZZZ-999` **逐条相同**（含 404 直连）。
- [ ] 卡片正则只认相对 `/movies/` 路径（D-04 按现状实现）。
- [ ] 空结果不写缓存；`{}` 会**删行**；坏 JSON **不删行**。
- [ ] `scraper-raw` 是 `json.dumps(ensure_ascii=False)` 的逐字节等价物。
- [ ] 两个源的 `genre` / `keywords` / `studios` 语义不同（§0-Q4 的 ⚠️ 行）。

---

## 10. 未决项（需要契约负责人或总协调决定）

| 编号 | 问题 | 默认处理 | 影响 |
|---|---|---|---|
| OPEN-B5-1 | D-01…D-14 需转为 DIFF 编号并审批 | 全部"按 Python 现状实现" | E8/E9 的金标对比规则 |
| OPEN-B5-2 | 是否修复 `javdb_score` / `javdb_likes` 的选择器（D-03）与卡片绝对路径（D-04） | 不修，锁 `None` | 修则需重录 + 重生成金标 |
| OPEN-B5-3 | `javdb_cache` 的列组归属（B5 写、B5+B6 读） | 走 CCR 提案 C-2 | D3 的命令授权 |
| OPEN-B5-4 | WIT `search` 是否需要 `bangumi_type` 参数 | 不需要（插件内部重试） | 若需要则走 CCR |
| OPEN-B5-5 | `javdb_base_url` 可配置时，插件 `net` 白名单如何刷新 | 由宿主在 `config.changed` 后重建 | 影响 E6 宿主设计 |
| OPEN-B5-6 | `fixtures/upstream` 补录 4 条（§7.5）以把命中率提到 100% | 由 A7 的后继卡执行 | 金标可更严格 |

## 11. 与其它卡的接口

| 卡 | 关系 |
|---|---|
| B3a | 提供回退链、放行判定、`pending_review`；B5 只提供单源 `full_scrape` |
| B3b | 消费 `apply-fields` 落库；`_apply_scraped_data` 的 SQL 属 B3b |
| B4 | `tmdb_*_search` 是回退链的伪步骤，与 B5 的 `bangumi`/`javdatabase` 并列 |
| B6 | `javdb_cache` 的第二读取方（`get_movie_detail`）与 DIFF-027 |
| B1 | `clean_search_title` / `build_search_queries` / `title_matches` / `extract_jav_code` 的算法 |
| B8 | `javdb_base_url` 与 `scraper_api_concurrency` 的配置暴露面 |
| A7 | 回放表与其 4 条缺口 |
