# Spec B4 · TMDB 数据源

- 规格探索者：B4 agent（规格探索者）
- 基线 commit：`7975fff6be395f3505728a189ac67b1c86ff1b74`
- 对应实现卡：E7（`plugin-tmdb`）+ E6（WIT 宿主缓存/net 语义）+ E10d（TMDB 透传路由）
- 金标：`tools/golden/tmdb.py` → `fixtures/golden/tmdb/`
- 状态：草稿（待 E7 实现者与契约负责人评审）

---

## 1. 范围

### 1.1 Python 来源（函数级）

| 文件 | 行数 | 本规格覆盖的函数 / 常量 |
|---|---|---|
| `backend/app/tmdb.py` | 1167 | 全部。`TMDB_BASE:9`、`IMAGE_BASE:10`、`_tmdb_client:11`、`_tmdb_semaphore:12`、`_tmdb_id_tasks:13`、`_warned_missing_auth:14`；`_get_tmdb_headers:17`、`_has_tmdb_auth:24`、`_tmdb_get:28`；`search_tmdb:44`、`search_tmdb_movie_by_title:102`、`search_tmdb_tv_by_title:106`、`search_tmdb_collections:110`；`fetch_tmdb_collection_detail:152`、`fetch_tmdb_detail:211`、`fetch_tmdb_by_id:321`、`fetch_tmdb_movie_by_id:353`、`fetch_tmdb_tv_by_id:357`、`fetch_tmdb_by_imdb_id:361`；`_fetch_tmdb_by_id_task:417`、`fetch_tmdb_candidates_by_id:430`；`fetch_tv_season:443`、`fetch_tv_episode:487`；**`match_episodes_in_folder:540`**、**`_try_season_merge_auto:639`**；`fetch_tmdb_images:815`、`fetch_tmdb_videos:857`、`fetch_person_detail:890`、`fetch_person_credits:930`、`fetch_person_images:969`、`fetch_tmdb_reviews:998`、`fetch_tmdb_keywords:1039`、`fetch_release_dates:1071`、`fetch_season_images:1110`、`fetch_episode_images:1140` |
| `backend/app/scrapers/tmdb_scraper.py` | 395 | `TMDBScraper`（`search:26`、`get_detail:43`、`full_scrape:61`、`normalize_result:165`、`_candidate_from_dict:195`）、`_scraper_available:212`、`tmdb_title_search:218` |
| `backend/app/scrapers/tmdb_collection_scraper.py` | 77 | `TMDBCollectionScraper`（`search:13`、`get_detail:28`、`normalize_result:44`、`_candidate_from_dict:63`） |
| `backend/app/scrapers/auto_scraper.py` | 205 | `AutoScraper.full_scrape:19`、`_scraper_available:107`、`_tmdb_scrapers_available:113`、`_try_auto_tmdb_id:117`、`_tmdb_scrape_data:180` |
| `backend/app/scrapers/base.py` | 213 | `ScrapeCandidate:11`、`ScrapeStaff:26`、`ScrapeResult:37`、`_task_cache:81`、`BaseScraper.cached_task:156`、`parse_year:192`、`staff_from_dict:199`、`compact_staff:211` |
| `backend/app/scrapers/utils.py` | 113 | `_staff_to_dict:14`、`_candidate_to_dict:26`、`_thumbnail_json:41`、**`scrape_result_to_legacy:53`**（TMDB → `apply-fields` 的唯一桥梁） |
| `backend/app/scrapers/registry.py` | 185 | `_registry:19`、`get_scraper:47`、`ensure_builtin_scrapers:66`、`load_builtin_scraper:118`、`_normalize_name:178`（`tmdb` → `tmdb_movie`） |
| `backend/app/builtin_plugins/scrapers/tmdb_{movie,tv,collection}/plugin.{json,py}` | — | 4 行壳子，只设置 `media_type` / 类名；`plugin.json` 的 `supported_media_types`、`requires_api_key=true`、`builtin=true` |
| `backend/app/scraper_cache_policy.py` | 22 | `_bypass_scraper_cache:8`、`should_bypass_scraper_cache:11`、`bypass_scraper_cache:16` |
| `backend/app/database.py` | 1517 | `get_scraper_cache:1405`、`set_scraper_cache:1430`、`_is_empty_scraper_cache_payload:1401`（其余写入面归 B3/B6） |
| `backend/app/scanner.py` | 1774 | 只取与 TMDB 相交的部分：`normalize_scraper_name:187`、`build_fallback_chain:198`、`_fetch_detail_legacy:272`、**`_apply_scraped_data:302`**、`scrape_for_library:503`（`process_folder:569` 中的 TMDB 分支 `:647-739`）、`run_scan_for_root:908`、`rescrape_folder_manual:1541`、**`apply_folder_scrape_result:1648`** |
| `backend/app/main.py` | 1153 | 11 个透传路由：`api_folder_backdrops:941`、`api_tmdb_images:990`、`api_tmdb_videos:1000`、`api_person_detail:1010`、`api_person_credits:1022`、`api_person_images:1032`、`api_tmdb_reviews:1042`、`api_tmdb_keywords:1052`、`api_release_dates:1062`、`api_season_images:1072`、`api_episode_images:1082` |
| `backend/app/title_match.py` | 622 | 只取 TMDB 依赖：`TmdbIdToken:85`、`_first_tmdb_token:160`、`extract_imdb_id_from_name:152`、`clean_search_title:435`、`build_search_queries:412`、`candidate_title_matches:340`、`_is_specific_search_query:347`、`title_matches:287`、`is_season_folder:442`、`infer_season_number:446`、`infer_tmdb_media_type:550` |
| `backend/app/covers.py` | — | `download_and_compress_cover:84`、`download_and_cache_still:119`（TMDB 封面/剧照的唯一落盘点） |
| `backend/app/config.py` | — | `_SAFE_IMAGE_HOSTS:195`、`MAX_REMOTE_IMAGE_BYTES:205`、`is_safe_image_url:208`、`fetch_safe_image:230` |

> `title_match.py` / `naming` 的完整语义归 **B1**（`specs/naming.md`），`_apply_scraped_data` 的完整写入面归 **B3b**。本规格只写它们与 TMDB 相交的部分，并注明归属，避免与那两张卡重复定义。

### 1.2 前端调用方

| 前端方法（`frontend/sdk/api/endpoints.ts`） | 路由 |
|---|---|
| `folderBackdrops` | `GET /api/folder-backdrops` |
| `tmdbImages` | `GET /api/tmdb-images/{tmdb_id}` |
| `tmdbVideos` | `GET /api/tmdb-videos/{tmdb_id}` |
| `personDetail` / `personCredits` / `personImages` | `GET /api/person/{id}`、`/credits`、`/api/person-images/{id}` |
| `tmdbReviews` / `tmdbKeywords` / `releaseDates` | `GET /api/tmdb-reviews/{id}`、`/api/tmdb-keywords/{id}`、`/api/release-dates/{id}` |
| `seasonImages` / `episodeImages` | `GET /api/season-images/{sid}/{n}`、`/api/episode-images/{sid}/{n}/{e}` |
| `FolderTitle` 组件 | **Logo 优先级的实现位置**：`frontend/src/pages/folder/folderTitle.tsx:18-34`（基线）/ `frontend/features/folder/folderTitle.tsx:18-34`（F1 重组后，内容逐字相同） |

### 1.3 不在本规格范围内

- 跨来源回退链的**编排**（`auto` 全链、`bangumi` → `tmdb_*_search`）→ **B3a**。本规格只定义 TMDB 这一侧的 `full_scrape` 步骤与接受条件。
- `_apply_scraped_data` 的完整字段表与 `pending_review` 语义 → **B3b**。本规格给出的是 TMDB 侧的**字段来源**侧（谁填哪个值）。
- Bangumi / Javdatabase → **B5**。
- 封面/剧照下载与缓存键 → **B2 / B3**（本规格只标注 TMDB 的调用点与事务位置）。
- 11 条透传路由的 HTTP 契约（鉴权级别、超时、错误信封）→ `contracts/routes.yaml`（A1 已产出，本规格引用不重定义）。

---

## 2. 对外接口

所有路由 `owner: metadata`、`auth: app`、`timeout_ms: 120000`、`stream: false`（`contracts/routes.yaml:1262-1530`）。

### 2.1 未配置凭据的统一守卫

`if not settings.tmdb_access_token and not settings.tmdb_api_key: raise HTTPException(503, detail="TMDB not configured")` —— 除 `/api/folder-backdrops` 外，10 条路由都有这一段（`main.py:994,1004,1014,1026,1036,1046,1056,1066,1076,1086`）；`/api/folder-backdrops` 同样有（`:947-948`）。**空结果与"未配置"是两件事**：未配置 → 503；配置了但上游 404/超时 → 200 + 空数组。

### 2.2 逐条路由

| # | 路由 | query | 成功响应 | 错误分支 | 上游 URL | 缓存 |
|---|---|---|---|---|---|---|
| 1 | `GET /api/folder-backdrops` | `path=""`、`media_root=""` | `{backdrops:[ImageRef], logos:[ImageRef]}` | 503 `TMDB not configured`；`path` 空 → 200 `{backdrops:[],logos:[]}` | `/{movie\|tv}/{id}/images?include_image_language=zh,en,null` | 有，键 `images:v2:{mt}:{id}:{lang}` |
| 2 | `GET /api/tmdb-images/{tmdb_id}` | `media_type="movie"` | `{posters, backdrops, logos}` | 503；`media_type` 非 movie/tv → 200 全空 | 同上 | 同上 |
| 3 | `GET /api/tmdb-videos/{tmdb_id}` | `media_type="movie"` | `{results:[VideoRef]}` | 503；非法类型 → 200 `{results:[]}` | `/{mt}/{id}/videos?language=zh-CN` | `videos:{mt}:{id}` |
| 4 | `GET /api/person/{person_id}` | — | `PersonDetail` | 503；上游 404/异常 → **404 `Person not found`** | `/person/{id}?language=zh-CN&append_to_response=external_ids` | `person:{id}` |
| 5 | `GET /api/person/{person_id}/credits` | — | `{cast, crew}` | 503 | `/person/{id}/combined_credits?language=zh-CN` | `person_credits:{id}` |
| 6 | `GET /api/person-images/{person_id}` | — | `{profiles}` | 503 | `/person/{id}/images` | `person_images:{id}` |
| 7 | `GET /api/tmdb-reviews/{tmdb_id}` | `media_type="movie"`、`page=1` | `{page,total_pages,total_results,results}` | 503 | `/{mt}/{id}/reviews?language=en-US&page={p}` | `reviews:{mt}:{id}:{page}` |
| 8 | `GET /api/tmdb-keywords/{tmdb_id}` | `media_type="movie"` | `{keywords:[{id,name}]}` | 503 | `/{mt}/{id}/keywords` | `keywords:{mt}:{id}` |
| 9 | `GET /api/release-dates/{tmdb_id}` | —（**无 media_type，只支持 movie**） | `{results:[{iso_3166_1, release_dates:[...]}]}` | 503 | `/movie/{id}/release_dates` | `release_dates:{id}` |
| 10 | `GET /api/season-images/{series_id}/{season_num}` | — | `{posters}` | 503 | `/tv/{sid}/season/{n}/images?include_image_language=zh,null` | `season_images:{sid}:{n}` |
| 11 | `GET /api/episode-images/{series_id}/{season_num}/{ep_num}` | — | `{stills}` | 503 | `/tv/{sid}/season/{n}/episode/{e}/images?include_image_language=zh,null` | `episode_images:{sid}:{n}:{e}` |

**降级时的空信封不是同一个形状**（`main.py:997,1007,1029,1039,1049,1059,1069,1079,1089`）：

```
/api/tmdb-images      -> {"posters": [], "backdrops": [], "logos": []}
/api/tmdb-videos      -> {"results": []}
/api/person/{id}      -> 404 {"detail": "Person not found"}   ← 唯一不是空信封的
/api/person/{id}/credits -> {"cast": [], "crew": []}
/api/person-images    -> {"profiles": []}
/api/tmdb-reviews     -> {"results": [], "page": 1, "total_pages": 0, "total_results": 0}
/api/tmdb-keywords    -> {"keywords": []}
/api/release-dates    -> {"results": []}
/api/season-images    -> {"posters": []}
/api/episode-images   -> {"stills": []}
/api/folder-backdrops -> {"backdrops": [], "logos": []}
```

### 2.3 `/api/folder-backdrops` 的三段查找（`main.py:951-987`）

```
1) SELECT tmdb_id, tmdb_type, folder_levels FROM movies
   WHERE folder_levels=? [AND media_root=?] AND tmdb_id IS NOT NULL LIMIT 1
2) 未命中 → 同查询但 folder_levels LIKE '<path>/%'
3) 仍未命中或 tmdb_id 为空 → SELECT folder_levels WHERE (folder_levels=? OR folder_levels LIKE '<path>/%')
     从 folder_levels 文本里 re.search(r'\[tmdbid=(\d+)\]', re.I)
     同时用 re.search(r'\[tmdbtype=tv\]') 决定 media_type，否则按 movie
   仍未命中 → {"backdrops": [], "logos": []}
```

- `tmdb_type` 为空时按 `"movie"` 处理（`main.py:983`）。
- **特殊集不参与**：三段查询都没有 `content_role` 过滤（DIFF-020，已批准）。
- 返回体只保留 `backdrops` 与 `logos`，**posters 被丢弃**（`main.py:979-981,985-986`）。

---

## 3. 内部逻辑

### 3.1 传输层（`tmdb.py:17-41`）

| 条件 | 结果 | 证据 |
|---|---|---|
| `settings.tmdb_access_token` 非空 | header `Authorization: Bearer <token>` | `tmdb.py:19-20` |
| 无 token 但有 `settings.tmdb_api_key` | query 参数 `api_key=<key>` | `tmdb.py:37-38` |
| 两者都空 | `_has_tmdb_auth()` 为 False，**所有 fetch 在发请求前返回 None/[]** | `tmdb.py:24-25,49,111,153,212,323,368,444,488,817,859,892,932,971,1000,1041,1073,1112,1142` |
| 客户端 | 进程级单例 `httpx.AsyncClient(timeout=settings.scraper_http_timeout, follow_redirects=True)`，关闭后重建 | `tmdb.py:28-31` |
| 并发 | `asyncio.Semaphore(max(1, settings.scraper_api_concurrency))`，默认 8 | `tmdb.py:12` / `config.py:66` |
| 非 2xx | `resp.raise_for_status()` 抛 `HTTPStatusError`，由各 fetch 的 `except` 吞掉 | `tmdb.py:40` |

**默认值与常量（内部策略，不暴露给用户配置）**

| 值 | 出处 | 说明 |
|---|---|---|
| `TMDB_BASE = https://api.themoviedb.org/3` | `tmdb.py:9` | |
| `IMAGE_BASE = https://image.tmdb.org/t/p` | `tmdb.py:10` | |
| `tmdb_cache_hours = 168` | `config.py:60` + `_INTERNAL_SCRAPER_POLICY_DEFAULTS:20` | 在 `_INTERNAL_SCRAPER_POLICY_KEYS` 里，`load_persisted_config:166` 会**跳过**它，`/api/config` 也写不进去 |
| `scraper_api_concurrency = 8` | `config.py:66` | 可通过 `config.json` 覆盖 |
| `scraper_http_timeout = 10.0` s | `config.py:67` | 同上 |
| 搜索每页取前 5 条 | `tmdb.py:70,127` | |
| 搜索评估前 3 条 | `tmdb_scraper.py:262,353` | |
| `IMAGE_BASE` 尺寸 | w500 海报/季海报/logo、w1280 背景、w300 剧照/人物作品海报、w185 人物头像、w300 人物资料图 | `tmdb.py:73,76,128,129,168,169,177,179,232,233,239,244,250,457,469,500,512,517,831,836,841,912,942,982,1123,1153` |

### 3.2 搜索（`tmdb.py:44-149`）

分支表：

| 条件 | 结果 |
|---|---|
| 未配置凭据 | 返回 `[]`，**不写缓存**（`tmdb.py:49-50`；`set_scraper_cache` 对 `[]` 会删除行） |
| `media_type` 非 movie/tv | 记 warning，返回 `[]`（`:52-54`） |
| `query.strip()` 为空 | 返回 `[]`（`:55-57`） |
| 命中缓存 | 直接返回缓存，日志 `TMDB cache hit: <key>`（`:60-62`） |
| `media_type=None` | 依次请求 `/search/movie` 与 `/search/tv`（**串行**，`:66`） |
| 单条结果 | `source="tmdb"`、`source_id=str(id)`、`media_type`、`title=title or name or query`、`original_title=original_title or original_name or ""`、`overview`、`poster_url`(w500)、`backdrop_url`(w1280)、`release_date=release_date or first_air_date`、`score=vote_average`、`votes=vote_count`、`genre_ids`（`:77-90`） |
| 上游非 2xx | 记 warning，返回已累积的部分结果（`:91-93`） |
| 其它异常 | 同上（`:94-96`） |

`search_tmdb_collections`（`:110-149`）与上面同构，差异：`media_type="collection"`、`source="tmdb_collection"`、`title = name or title or query`、`original_title = original_name or ""`、`release_date` 恒为 `""`、`score` 恒 `None`、额外带 `raw`（整条上游 item）。

### 3.3 详情（`tmdb.py:211-318`）

单次请求：`/{media_type}/{id}?language=zh-CN&append_to_response=credits,external_ids,keywords,release_dates,content_ratings`（`:222-225`）。

字段映射（这是 `apply-fields` 的上游侧）：

| 输出键 | 来源 | 备注 |
|---|---|---|
| `title` | `title or name` | `:287` |
| `original_title` | `original_title or original_name` | `:288` |
| `overview` | `overview` | `:289` |
| `poster_url` / `backdrop_url` | `poster_path`→w500 / `backdrop_path`→w1280 | `:232-233` |
| `release_date` | `release_date or first_air_date` | `:292` |
| `score` / `votes` | `vote_average` / `vote_count` | `:293-294` |
| `runtime` | `runtime or (episode_run_time[0] if list and non-empty else 0)` | `:259-263`，**TV 且 `episode_run_time=[]` 时为 0**（不是 None） |
| `genre` | `", ".join(genres[].name)`，无则 `None` | `:228,296` |
| `keywords` | `keywords.keywords[]` 或 `keywords.results[]` 的 `name` 用 `", "` 连接，无则 `None` | `:229-231`，**返回字符串** |
| `tagline` / `status` | 同名上游字段 | `:298-299` |
| `content_rating` | movie: `release_dates.results[US].release_dates` 里**第一条非空** `certification`；tv: `content_ratings.results[US].rating` | `:265-281`，找不到时为 `""` |
| `cast[]` | `credits.cast[]` → `{name, character, id, person_id:str(id), profile_path:w185}` | `:235-239` |
| `crew[]` | `credits.crew[]` → `{name, job, id, person_id, profile_path:w185}` | `:240-244` |
| `studios[]` | `production_companies[].name`（非空才收） | `:247` |
| `seasons[]` | `{season_number, name, episode_count, poster_path:w500, overview}` | `:248-257` |
| `imdb_id` | `external_ids.imdb_id` | `:246,304` |
| `number_of_seasons` / `number_of_episodes` | 同名，缺省 `0` | `:306-307` |
| `raw` | 整条上游 JSON | `:308` |

**注意 `cast`/`crew` 的 `role` 语义**：上游键是 `character`，而 `staff_from_dict`（`base.py:199-208`）读 `role = data.get("role") or data.get("character")`，所以 `ScrapeResult.cast[].role` = 上游 `character`，最终 `utils._staff_to_dict` 输出 `role` 键。上游的 `character` 键**不会**出现在 `apply-fields` 里。

### 3.4 详情 → `apply-fields`（`scrape_result_to_legacy`，`utils.py:53-113`）

`_apply_scraped_data` 只读这些键（`scanner.py:306-338`）。逐字段见 §7 的完整映射表与金标 `tmdb.apply_fields.json`。

**三个"看起来会填、其实恒为空"的字段**（必须逐字复现，改动要登记 DIFF）：

1. `keywords` 恒为 `""`：`fetch_tmdb_detail` 给的是字符串（`tmdb.py:231`），`TMDBScraper.normalize_result` 只在 `isinstance(raw.get("keywords"), list)` 时才转进 `tags`（`tmdb_scraper.py:190`），因此 `ScrapeResult.tags` 恒空，`utils.py:104` 的 `", ".join(result.tags)` 得 `""`。
2. `actress` 恒为 `""`：`utils.py:64-66` 只在 `source == "javdatabase"` 时用 cast 兜底。
3. `tmdb_season` / `tmdb_episode` 不在详情路径上产生：`utils.py:109-112` 只在 `ScrapeResult.season/episode` 非 None 时才有键，而 `TMDBScraper.normalize_result`（`tmdb_scraper.py:174-193`）从不设置它们。这两个字段由 `match_episodes_in_folder` 单独写（§3.7）。

### 3.5 ⭐ 10 个 TMDB 透传能力

§2.2 的 11 条路由对应 10 个"能力"（`03-contracts.md §8` 的 `extras(kind, args-json)`）。`folder-backdrops` 不是独立能力，它复用 `images`。

| kind | 上游 URL | 返回结构 | 缓存 | 空结果 | 金标 |
|---|---|---|---|---|---|
| `images` | `GET /{movie\|tv}/{id}/images?include_image_language=zh,en,null` | `{posters:[{url,w500,width,height,language,vote_count,vote_average}], backdrops:[同 w1280], logos:[{url,w500,width,height,language}]}`（`tmdb.py:829-845`） | `images:v2:{mt}:{id}:{lang}`，TTL 168h | `None` → 路由层给 `{posters:[],backdrops:[],logos:[]}` | `tmdb.extras.json` `kind=images` ×2（movie/tv） |
| `videos` | `GET /{movie\|tv}/{id}/videos?language=zh-CN` | `{results:[{key,name,site,type,size,official,published_at}]}`，只保留 `key` 非空的（`tmdb.py:871-878`） | `videos:{mt}:{id}` | `None` → `{results:[]}` | `kind=videos` ×2；录制里 zh-CN 是**空列表**、en-US 非空 |
| `person` | `GET /person/{id}?language=zh-CN&append_to_response=external_ids` | `{id,name,biography,birthday,deathday,place_of_birth,homepage,profile_path:w300,known_for_department,imdb_id,facebook_id,instagram_id,twitter_id}`（`tmdb.py:904-918`） | `person:{id}` | `None` → **404** | `kind=person` |
| `person-credits` | `GET /person/{id}/combined_credits?language=zh-CN` | `{cast:[Credit], crew:[Credit]}`，`Credit={id,title:title or name,media_type,character,job,release_date:release_date or first_air_date,poster_url:w300,vote_average,overview}`（`tmdb.py:941-957`） | `person_credits:{id}` | `None` → `{cast:[],crew:[]}` | `kind=person-credits` |
| `person-images` | `GET /person/{id}/images` | `{profiles:[{url:w300,width,height,vote_count}]}`，只保留 `file_path` 非空的（`tmdb.py:981-986`） | `person_images:{id}` | `None` → `{profiles:[]}` | `kind=person-images` |
| `reviews` | `GET /{movie\|tv}/{id}/reviews?language=en-US&page={p}` | `{page,total_pages,total_results,results:[{id,author,author_details,content,created_at,url}]}`（`tmdb.py:1012-1027`）。**默认 `lang="en-US"`，与其他能力不同** | `reviews:{mt}:{id}:{page}` | `None` → `{results:[],page:1,total_pages:0,total_results:0}` | `kind=reviews` ×2 |
| `keywords` | `GET /{movie\|tv}/{id}/keywords`（**无 language 参数**） | `{keywords:[{id,name}]}`，兼容上游 `keywords` 与 `results` 两种键（`tmdb.py:1053-1059`） | `keywords:{mt}:{id}` | `None` → `{keywords:[]}` | `kind=keywords` ×2 |
| `release-dates` | `GET /movie/{id}/release_dates`（**仅 movie**） | `{results:[{iso_3166_1,release_dates:[{certification,release_date,type,note}]}]}`（`tmdb.py:1082-1098`） | `release_dates:{id}` | `None` → `{results:[]}` | `kind=release-dates` |
| `season-images` | `GET /tv/{sid}/season/{n}/images?include_image_language=zh,null`（**注意不是 `zh,en,null`**） | `{posters:[{url:w500,width,height,language,vote_count,vote_average}]}`（`tmdb.py:1121-1128`） | `season_images:{sid}:{n}` | `None` → `{posters:[]}` | `kind=season-images` |
| `episode-images` | `GET /tv/{sid}/season/{n}/episode/{e}/images?include_image_language=zh,null` | `{stills:[{url:w300,width,height,vote_count,vote_average}]}`（`tmdb.py:1151-1158`） | `episode_images:{sid}:{n}:{e}` | `None` → `{stills:[]}` | `kind=episode-images` |

**四个能力对 `media_type` 做白名单校验**，非 movie/tv 直接返回 `None`（`images:820`、`videos:862`、`reviews:1003`、`keywords:1044`）；`person*`、`release_dates`、`season_images`、`episode_images` **不校验**（它们不带 media_type）。金标 `tmdb.extras.json.invalid_media_type_guards` 覆盖这四条。

**透传没有"search-backdrops"能力**：`03-contracts.md §8` 的注释里列了 `search-backdrops`，但 Python 侧它不在 `tmdb.py`，而是 `scanner.fetch_search_backdrops:1500-1524`（对搜索结果逐条 `_fetch_detail_legacy` 取 `backdrop_url`）。归属 E10d，不归 plugin-tmdb。

### 3.6 ⭐ Logo 优先级

CLAUDE.md 的"文件夹页面优先使用 TMDB 中文 title logo，其次英文 logo，最后文字标题"**完全在前端实现**，后端只负责把 `logos` 数组按 `images` 路由原样给出。

实现位置与精确逻辑（`frontend/src/pages/folder/folderTitle.tsx:10-38`）：

```js
logoLanguage(logo) = (logo.language || '').toLowerCase().split('-')[0]
logoArea(logo)     = (logo.width || 0) * (logo.height || 0)

buildFolderLogoQueue(logos):
  1) filter: logo.url 为真 AND logoLanguage ∈ {zh, en}      ← 其它语言（含 null、ja、ko…）一律丢弃
  2) sort:   (languagePriority[lang], -logoArea)            ← 中文(0) 先于英文(1)；同语言内面积大的先
  3) filter: 按 url 去重（保留排序后首次出现的）
findAvailableFolderLogo(queue, failedUrls) = queue.find(l => !failedUrls.has(l.url))
```

`FolderTitle` 组件（`:46-81`）：
- `failedUrls` 是 `useState<Set<string>>`；`<img onError>` 把当前 url 加进去，于是下一次渲染自动取队列里的下一个。
- `useEffect(..., [logoQueueKey])`：队列一变就清空 `failedUrls`。
- 队列为空（或全部失败）→ 渲染 `<h1>{title}</h1>` 纯文字。
- 有 logo 时渲染 `<img>`，`alt=""` + `aria-hidden`，外层 `<h1 aria-label={title}>` 保证无障碍名仍是标题。
- 两种尺寸：`hasBackdrop` 时 `h-24 w-[82vw] max-h-2xl`（`sm:h-36`），否则 `h-20 w-[78vw] max-w-xl`（`sm:h-28`）。

**数据侧**：`/api/folder-backdrops` → `fetch_tmdb_images(id, type)`，`include_image_language="zh,en,null"`（`tmdb.py:815` 默认参数），logo 固定 w500（`tmdb.py:841`）。因此前端拿到的是"中文+英文+无语言"三类 logo，再由前端丢弃无语言的那一类。

金标 `tmdb.logo.json` 固定了两部录制的真实分布：`movie/603` 25 个 logo（zh 8 / en 17）→ 队列 25 条，首条 `zh 1970×935`；`tv/1399` 26 个（zh 12 / en 14）→ 队列 26 条，首条 `zh 2305×1254`。

### 3.7 ⭐ 季集合并（season-merge）

`match_episodes_in_folder(series_id, season_number, folder_levels, media_root, lang)`（`tmdb.py:540-636`）。

#### 3.7.1 主路径（TMDB 有该季）

1. `fetch_tv_season(series_id, season_number)`（`:549`）。没有 `episodes` → 进入自动合并（§3.7.2）。
2. `SELECT id, path, code FROM movies WHERE (folder_levels=? OR folder_levels LIKE '<fl>/%') AND media_root=? AND COALESCE(content_role,'main') != 'special'`（`:566-571`）。
3. 对每条本地文件：`filename = Path(path).stem`；先 `extract_episode_number(filename)`，为 None 时用**内联正则**兜底（`:575-590`）。
4. 在该季 `episodes[]` 里找 `episode_number == ep_num` 的第一条；找到就：
   - 若 `still_path` 存在，`download_and_cache_still(url, md5(still_path)[:16])`（`:598-605`），异常被吞掉（`still_local = None`）。
   - `UPDATE movies SET tmdb_id=?, tmdb_type='tv', tmdb_season=?, tmdb_episode=?, episode_title=COALESCE(NULLIF(?,''),episode_title), episode_overview=COALESCE(NULLIF(?,''),episode_overview), episode_still=COALESCE(NULLIF(?,''),episode_still), episode_still_local=COALESCE(NULLIF(?,''),episode_still_local), updated_at=datetime('now') WHERE id=?`（`:607-620`）。
   - 再 `fetch_tv_episode(series_id, season_number, ep_num)`，若有 cast/crew，**整体覆盖** `"cast"` / `crew`（不是 COALESCE）（`:622-632`）。
   - `break` 出内层 episode 循环，`updated += 1`。
5. `await db.commit()` **无条件执行**（`:635`），返回 `updated`。

#### 3.7.2 自动合并路径（`_try_season_merge_auto`，`tmdb.py:639-809`）

触发条件：`season_number > 0` 且 `fetch_tv_season` 返回空（`:549-563`）。

```
步 1  parent_levels = str(Path(folder_levels).parent)
      parent_levels ∈ {".", "", folder_levels} → return 0            (:661-663)

步 2  SELECT DISTINCT folder_levels FROM movies
      WHERE folder_levels LIKE '<parent>/%' AND media_root=?
        AND COALESCE(content_role,'main') != 'special'
      ORDER BY folder_levels                                        (:668-674)
      只保留 depth == parent_levels.count('/') + 1 的**直接子目录**     (:677-682)
      len(sibling_folders) <= 1 → return 0  （没有别的季可比）          (:684-686)

步 3  按文件夹名里**第一个整数**排序；没有数字的排到最后（9999）        (:689-694)

步 4  遍历 sib（sib_num < season_number 的才参与）：
        cnt = COUNT(*) FROM movies
              WHERE (folder_levels=? OR folder_levels LIKE '<sib>/%') AND media_root=?
                AND tmdb_episode IS NOT NULL
                AND COALESCE(content_role,'main') != 'special'        (:706-714)
        cnt > 0 → cumulative_offset += cnt
                  target_season 仍是 None 时，取该 sib 里**任意一行**的
                  tmdb_season 作为 target_season（LIMIT 1，无 ORDER BY） (:719-730)

步 5  target_season is None or cumulative_offset == 0 → return 0      (:732-733)

步 6  fetch_tv_season(series_id, target_season)，空则 return 0          (:736-738)

步 7  取当前文件夹的本地行（同 §3.7.1 第 2 步）                         (:741-747)

步 8  local_ep 的提取方式与主路径**完全相同**（同样的内联正则，逐字重复） (:750-769)
      adjusted_ep = local_ep + cumulative_offset                       (:771)

步 9  在**目标季**的 episodes 里找 episode_number == adjusted_ep：
        UPDATE ... tmdb_season=target_season, tmdb_episode=adjusted_ep
        episode_* 同样是 COALESCE(NULLIF(...))                          (:785-798)
        注意：这里**不再** fetch_tv_episode，不写 cast/crew；
        也不下载剧照（still_local 恒为 None）                            (:773-801)

步 10 only if updated: commit + logger.info(
        f"  TMDB: season-merge matched {updated} episodes in '{folder_levels}' "
        f"→ S{target_season} (offset {cumulative_offset})")            (:802-807)
```

**日志样例还原**：`TMDB: season-merge matched 12 episodes in 'ShowName/S02' → S1 (offset 12)` 表示"`ShowName/S01` 里已经有 12 行 `tmdb_episode` 非空，所以 `S02` 的本地第 1 集对应 TMDB 的 S1E13"。

**金标实证**（`tmdb.season_merge.json`）：种子树 `Show/Season 1`（3 行已匹配）+ `Show/Season 2`（3 行未匹配）+ `Show/sp`（1 行）。

| 调用 | 结果 |
|---|---|
| `match_episodes_in_folder(1399, 1, "Show/Season 1", …)` | `updated=3`；三行拿到 `episode_title` 凛冬将至/国王大道/雪诺大人、`episode_still` w300 URL、`tmdb_season=1`；**只有第 1 集**有 cast(40)/crew(5)（因为 `/season/1/episode/2`、`/episode/3` 没录制） |
| `match_episodes_in_folder(1399, 2, "Show/Season 2", …)` | `/season/2` 未录制 → 落进自动合并；`offset=3`、`target_season=1` → `updated=3`；三行 `tmdb_episode` 分别为 **4/5/6**，`tmdb_season=1`，`cast_count=0`（合并路径不取 credits） |
| `match_episodes_in_folder(1399, 0, "Show/sp", …)` | `updated=0`（`season_number > 0` 不成立，不合并；`/season/0` 也未录制） |

**两个必须逐字复现的怪癖**：

- 内联 `ep_pattern` 在 `tmdb.py` 里**出现两次且逐字相同**（`:575-583` 与 `:750-758`）。B1 提到的"lookaround 正则"在 `tmdb.py` 里就是这一处 `r'\[(\d{1,4})\](?=\[[^\]]+\])'`（共 2 行 / 2 次）。Rust 版应提成一个函数，但语义必须与两处一致：先用 `extract_episode_number`，为 None 才用这个正则。
- `target_season` 的取值是 `SELECT tmdb_season ... LIMIT 1`，**没有 ORDER BY**（`tmdb.py:722-727`）；同一季目录里各行 `tmdb_season` 不一致时会取物理顺序第一行。

### 3.8 季 / 集详情（`tmdb.py:443-537`）

`fetch_tv_season`：`GET /tv/{sid}/season/{n}?language=zh-CN` → `{season_number,name,overview,poster_path:w500,air_date,episode_count:len(episodes),episodes:[{episode_number,name,overview,still_path:w300,air_date,vote_average,vote_count,runtime}]}`（`:452-479`）。`episode_count` 用的是**返回条数**而不是上游的 `episode_count` 字段。

`fetch_tv_episode`：`GET /tv/{sid}/season/{n}/episode/{e}?language=zh-CN&append_to_response=credits` → `{episode_number,name,overview,still_path:w300,air_date,vote_average,vote_count,runtime,season_number,guest_stars,cast,crew}`（`:496-532`）。**`cast` 是 `credits.cast + credits.guest_stars` 按 `name` 去重后的并集，`guest_stars` 与 `cast` 指向同一个 list 对象**（`:505-530`）。

### 3.9 ID / IMDB 查找

- `fetch_tmdb_by_id(id, media_type)`（`:321-350`）：先查 `tmdb_id:v3:{type}:{id}` 缓存，再委托 `fetch_tmdb_detail`，成功后再写一次缓存（同一份数据两条缓存键：`tmdb_id:v3:movie:603` 与详情路径的 `tmdb_id:v3:movie:603` 其实是同一个键，所以这里只是重复写入）。`media_type` 不在 movie/tv 内 → warning + `None`。
- `fetch_tmdb_candidates_by_id`（`:430-440`）：`asyncio.gather` 同时请求 movie 与 tv；`_fetch_tmdb_by_id_task`（`:417-427`）用 `_tmdb_id_tasks: dict[(id, type), Task]` 做同请求去重（任务完成后从字典移除）。异常被转成 `None` 并记 warning。
- `fetch_tmdb_by_imdb_id`（`:361-414`）：`imdb_id.strip().lower()`，必须以 `tt` 开头且其余全是数字（`:374-376`），否则 `None`。`GET /find/{imdb_id}?external_source=imdb_id&language=zh-CN`，把 `movie_results` 全部排在 `tv_results` 之前，取第一个（`:388-399`）→ 再 `fetch_tmdb_detail`。**"没有结果"也会写缓存**（`:396,406` 显式 `set_scraper_cache(..., None)`，而 `None` 是空 payload → 实际效果是删除行，即不缓存）。

### 3.10 合集（`tmdb_collection`）

`fetch_tmdb_collection_detail`（`:152-208`）：`GET /collection/{id}?language=zh-CN`。

- `parts`：逐个复制上游 part dict，并补 `poster_url`(w500)、`backdrop_url`(w1280)（`:171-180`）。
- `release_date`：**所有 part 的 `release_date` 排序后取第一个**（最早的一部），没有则 `""`（`:182-186`）。
- `title = name or title or ""`、`original_title = original_name or ""`、`score` 不设（`None`）。

`TMDBCollectionScraper.normalize_result`（`tmdb_collection_scraper.py:44-61`）：`source = "tmdb_collection"`、`media_type = "collection"`。

**对 `apply-fields` 的影响**（金标 `tmdb.collection.json`）：

| 字段 | 值 | 原因 |
|---|---|---|
| `title` | `黑客帝国（系列）` | 上游 `name` |
| `source` / `scraper_source` | `tmdb_collection` | 不是 `tmdb` |
| `tmdb_id` | **`None`** | `utils.py:84` 只在 `source == "tmdb"` 时把 `result.tmdb_id` 转 int；`utils.py:85` 的 `tmdb_type` 同理恒为 `""` |
| `duration` | `None` | `/collection/{id}` 没有 runtime |
| `genre` / `studios` / `keywords` / `tagline` / `status` / `content_rating` | `""` | 上游没有这些字段 |
| `backdrop_url` / `cover_remote` | 合集自己的背景/海报 | |
| `javdb_thumbnails` | `["<backdrop>"]` | `_thumbnail_json` 取 `thumbnail_url = backdrop or poster` |
| parts | **不进库** | `_apply_scraped_data` 不读 `parts`；只有 `seasons` 会被带进 `apply-fields` 之外的键 |

**`apply_folder_scrape_result` 如何影响多行**（`scanner.py:1648-1706`）：

1. `bypass_cache=True`（默认）时先用 `with bypass_scraper_cache():` 递归一次（`:1657-1666`）。
2. 按 `source` 分派：`tmdb` → `_fetch_detail_legacy("tmdb", id, media_type)`；`tmdb_collection` → `_fetch_detail_legacy("tmdb_collection", id, "collection")`；其余源同构（`:1676-1686`）。
3. 拿到 `data` 后 `_apply_scraped_data(folder_levels, data, media_root, replace=True)` —— **`replace=True`**，即整组列覆盖写（`:1693`）。
4. 若是 `source=="tmdb" and media_type=="tv" and data["tmdb_id"]`：`infer_season_number(folder_name, data, folder_path=folder_levels)` 得到 `season_num`，为真则调 `match_episodes_in_folder`（`:1695-1703`）。
5. 返回 `{"ok": True, "source": source, "title": ..., "affected": <UPDATE rowcount>}`（`:1706`）。

`_apply_scraped_data` 的 WHERE（`scanner.py:422-435`）决定"多行"的边界：

```sql
WHERE (folder_levels=? OR folder_levels LIKE '<folder_levels>/%')
  AND media_root=?
  AND COALESCE(content_role, 'main') != 'special'
```

即：**该目录及其全部子孙目录的非特殊集行**。所以对 `Show` 应用一次合集/剧集结果，会命中 `Show` 整个子树。

`replace=True` 时额外两件事：
- `episode_overview` / `episode_still_local` 被**强制置 NULL**（`:365-367`）。
- 全部行 `cover_local = NULL`（`:462-476`），随后若 `data["cover_remote"]` 非空，下载封面并写回 `cover_local`（`:477-498`，**在同一个事务内**，DIFF-008）。

`replace=True` **不动** `pending_review`（`_apply_scraped_data` 的 SET 子句里没有它）。

### 3.11 回退链（TMDB 视角）

`build_fallback_chain`（`scanner.py:198-221`）：

| 库设置 | chain |
|---|---|
| `auto` | `["auto"]` |
| `tmdb` / `tmdb_movie` | `["tmdb_movie"]` |
| `tmdb_tv` | `["tmdb_tv"]` |
| **`tmdb_collection`** | **`[]`** —— 空链，一个都不刮 |
| `bangumi` | `["bangumi", "tmdb_tv_search", "tmdb_movie_search"]`（后者只在对应内置刮削器可用时加入） |
| `javdatabase` | `["javdatabase"]` |
| `none` | `[]` |

`TMDBScraper.full_scrape`（`tmdb_scraper.py:61-163`）：

```
step 0  candidate_names 里第一个能解析出 IMDB id 的名字
        → fetch_tmdb_by_imdb_id；类型不符（imdb 返回 tv 但刮削器是 movie）则跳过
        → **只试第一个** IMDB id（break，:100）

step 1  _first_tmdb_token(candidates) 得到 [tmdbid=] token；
        或 movie 行里已有 tmdb_id（且 tmdb_type 为空或等于本刮削器类型）时合成一个 token
        → settings 有凭据时 get_detail(str(id))；成功返回 exact=True
        → 失败记 "TMDB ID 精确匹配失败，fallback 到标题搜索"

step 2  clean_title 为空 → return None
        → tmdb_title_search(clean_title, search_name, code, media_type)

step 3  Bangumi 可用时 get_scraper("bangumi").full_scrape(clean_title, code=code)
```

`tmdb_title_search`（`:218-395`）细则：

- `queries = build_search_queries(clean_title, [folder_name, code])`；`primary_query = queries[0] or clean_title`。
- `media_type` 给定 → 只跑对应类型；未给定 → **movie 与 tv 并发**，`asyncio.gather`，按 `scraper_names` 顺序取第一个非 None（`:290-306`）。
- 每个 query 取 5 条候选，**只评估前 3 条**（`:262`）。
- `candidate_title_matches(candidate, clean_title, query, code)`：对 `title` 与 `original_title` 各跑一次 `title_matches`（`title_match.py:340-344`）。
- **放宽接受**：`not matched and query == primary_query and len(results) <= 2 and _is_specific_search_query(query)` → 视为匹配（`:266-276`）。
- 全部失败后 **alias 回退**：把之前候选的 `original_title` 收集起来，取前 5 个不在已有 query 里的，重建 query，只跑前 3 个新 query（`:319-372`）。
- 命中后用它自己的 `media_type` 选 detail 刮削器（`:384-385`），返回 `data` 并置 `_search_match_passed = True`（`:394`）。

`AutoScraper.full_scrape`（`auto_scraper.py:19-101`）与上面的差异：IMDB 优先、`[tmdbid=]` 走 `_try_auto_tmdb_id`（带 movie/tv 类型推断）、标题搜索用 `registry.tmdb_title_search`（不限类型），最后 Bangumi。类型推断细则见 `title_match.infer_tmdb_media_type:550-622`（B1 覆盖）。

**`_tmdb_scrape_data`（`auto_scraper.py:180-205`）与 `scrape_result_to_legacy` 的差异**（两条不同路径产生不同 `apply-fields`）：

| 字段 | `scrape_result_to_legacy`（tmdb_movie/tv 路径） | `_tmdb_scrape_data`（auto 的 ID 路径） |
|---|---|---|
| `genre` | 有（`", ".join(genres)`） | **无** |
| `keywords` | `""` | **无** |
| `studios` | `", ".join(studios)` | **无** |
| `tagline` / `status` / `content_rating` | 有 | **无** |
| `javdb_thumbnails` | 有 | **无** |
| `duration` | `raw.runtime`（可为 0） | `runtime or duration or 0` |
| `_exact_match` | 参数 | 参数 |

Rust 版必须同时支持这两种字段集，否则 `DELETE` 语义会漂移（`replace=True` 时缺失的键 → `_apply_scraped_data` 用 `or ""` 归一成空串，于是 auto 路径会把 `genre` 等列**清空**）。

### 3.12 结果接受判定（`scanner.py:664-670`）

```python
passed = (sb == "javdatabase"
          or bool(data.get("_exact_match"))
          or bool(data.get("_search_match_passed"))
          or title_matches(data.get("title", ""), search_name, code)
          or title_matches(data.get("original_title", ""), search_name, code))
```

接受后额外两步（都属 E10）：

- 若 `source=="tmdb" and tmdb_type=="tv"` 且行里已有 `tmdb_season`/`tmdb_episode`：先 `fetch_tv_episode` 覆盖 `data["cast"]`/`data["crew"]`（`:673-689`），再写库。
- 写库后若是 TMDB tv：`infer_season_number(...)` → `match_episodes_in_folder(...)`（`:698-710`）。
- 只有通过 `_search_match_passed` 被接受、且两个 `title_matches` 都不成立时，才写 `pending_review=1` + `review_candidates`（`:713-736`）。注意这条 UPDATE **没有** `content_role` 过滤（DIFF-019 已在别处记录同类问题，此处供 E10 参考）。

### 3.13 并发与可取消性

| 机制 | 位置 | 备注 |
|---|---|---|
| `_tmdb_semaphore`（`scraper_api_concurrency`，默认 8） | `tmdb.py:12,32` | 进程级，所有 TMDB 请求共享 |
| `_tmdb_id_tasks` 单飞去重 | `tmdb.py:13,417-427` | 键 `(tmdb_id, media_type)`，完成后移除；**无上限**（B/D 卡应评估） |
| `BaseScraper.cached_task` 单飞去重 | `base.py:81,156-179` | 键 `(scraper.name, *key_parts)`；上限 256，超限时只清 `done()` 的条目；`should_bypass_scraper_cache()` 为真时**直接调用 factory，不进入单飞** |
| `_sqlite_write_semaphore` | `scanner.py:690,703,1631,1638,1692,1700` | TMDB 的两次写库都在它内部 |
| 取消 | `_cancel_scans` 只在 `process_folder` 入口检查（`scanner.py:572`） | 一次刮削内部**不可中断**；`match_episodes_in_folder` 不检查取消标志 |

---

## 4. 数据读写

### 4.1 读取

```sql
-- scraper_cache（database.py:1410-1412）
SELECT data, fetched_at FROM scraper_cache WHERE source=? AND query=?
-- 过期判断：datetime.now() - datetime.fromisoformat(fetched_at) > timedelta(hours=max_hours)

-- folder-backdrops 三段（main.py:955-971）
SELECT tmdb_id, tmdb_type, folder_levels FROM movies WHERE folder_levels=?{mr} AND tmdb_id IS NOT NULL LIMIT 1
SELECT tmdb_id, tmdb_type, folder_levels FROM movies WHERE folder_levels LIKE ?{mr} AND tmdb_id IS NOT NULL LIMIT 1
SELECT folder_levels FROM movies WHERE (folder_levels=? OR folder_levels LIKE ?){mr} LIMIT 1

-- match_episodes_in_folder（tmdb.py:566-571）
SELECT id, path, code FROM movies
WHERE (folder_levels=? OR folder_levels LIKE ?) AND media_root=?
  AND COALESCE(content_role, 'main') != 'special'

-- _try_season_merge_auto（tmdb.py:668-674 / 706-714 / 721-727 / 741-746）
SELECT DISTINCT folder_levels FROM movies WHERE folder_levels LIKE ? AND media_root=?
  AND COALESCE(content_role,'main')!='special' ORDER BY folder_levels
SELECT COUNT(*) AS cnt FROM movies WHERE (folder_levels=? OR folder_levels LIKE ?) AND media_root=?
  AND tmdb_episode IS NOT NULL AND COALESCE(content_role,'main')!='special'
SELECT tmdb_season FROM movies WHERE (folder_levels=? OR folder_levels LIKE ?) AND media_root=?
  AND tmdb_season IS NOT NULL AND COALESCE(content_role,'main')!='special' LIMIT 1
SELECT id, path, code FROM movies WHERE (folder_levels=? OR folder_levels LIKE ?) AND media_root=?
  AND COALESCE(content_role,'main')!='special'
```

`{mr}` = ` AND media_root=?`，仅当请求带 `media_root` 时拼接（`main.py:952-953`）。

### 4.2 写入

| 位置 | SQL | 事务 |
|---|---|---|
| `scraper_cache` | `INSERT OR REPLACE INTO scraper_cache (source, query, data, fetched_at) VALUES (?,?,?,datetime('now'))`；空 payload 时改为 `DELETE`（`database.py:1430-1440`） | 每次 `commit()` |
| `match_episodes_in_folder` 主路径 | `UPDATE movies SET tmdb_id=?, tmdb_type='tv', tmdb_season=?, tmdb_episode=?, episode_title=COALESCE(NULLIF(?,''),episode_title), episode_overview=COALESCE(NULLIF(?,''),episode_overview), episode_still=COALESCE(NULLIF(?,''),episode_still), episode_still_local=COALESCE(NULLIF(?,''),episode_still_local), updated_at=datetime('now') WHERE id=?`（`tmdb.py:607-620`） | 函数末尾**无条件** `commit()`（`:635`） |
| 同上，credits | `UPDATE movies SET "cast"=?, crew=? WHERE id=?`（`tmdb.py:625-630`） | 同上 |
| `_try_season_merge_auto` | 同主路径形状，`tmdb_season=target_season`、`tmdb_episode=adjusted_ep`（`tmdb.py:785-798`） | **只有 `updated>0` 才 commit**（`:802-803`） |
| `_apply_scraped_data` | 见 §3.10 与 `scanner.py:340-410`（`replace` 两套 SET 子句） | 末尾一次 `commit()`（`:500`） |
| `pending_review` | `UPDATE movies SET pending_review=1, review_candidates=? WHERE folder_levels=? AND media_root=?`（`scanner.py:730-735`） | 立即 `commit()` |

### 4.3 storaged 命令草案（E10 / D3 使用，本卡只提需求）

| 命令 | 入参 | 所有者 | Python 来源 |
|---|---|---|---|
| `metadata.apply_fields` | `{folder_levels, media_root, fields: apply-fields, replace: bool}` → `{affected}` | metadata | `scanner._apply_scraped_data:302-501` |
| `metadata.match_episodes` | `{series_id, season_number, folder_levels, media_root, matches: [{movie_id, tmdb_season, tmdb_episode, episode_title, episode_overview, episode_still, episode_still_local, cast?, crew?}]}` → `{updated}` | metadata | `tmdb.match_episodes_in_folder:540-636` |
| `metadata.match_episodes_merged` | 同上 + `{target_season, offset}` | metadata | `tmdb._try_season_merge_auto:639-809` |
| `metadata.scraper_cache_get` / `_put` | `{source, query, max_hours}` / `{source, query, data}` | metadata（经 host 的 `cache-*` 能力） | `database.get/set_scraper_cache:1405-1440` |
| `metadata.pending_review` | `{folder_levels, media_root, review_json}` | metadata | `scanner.py:730-735`（DIFF-019 建议加特殊集过滤） |

> 插件（Wasm）**只能**通过 host 的 `cache-get` / `cache-put` 触达缓存，不能直接调 storaged（ADR-008 / 03 §8）。

### 4.4 ⭐ 缓存语义

**表**：`scraper_cache(id INTEGER PK, source TEXT, query TEXT, data TEXT, fetched_at TEXT DEFAULT datetime('now'), UNIQUE(source,query))` + `idx_scraper_cache_query(source,query)`（`db/migrations.py:191-200`）。

**TTL**：`settings.tmdb_cache_hours = 168`（`config.py:60`）。它在 `_INTERNAL_SCRAPER_POLICY_DEFAULTS`（`config.py:16-21`）与 `_INTERNAL_SCRAPER_POLICY_KEYS`（`:22`）里，因此：
- `load_persisted_config` 跳过它（`config.py:166`）→ `config.json` 改不动；
- `save_config` 不写它（`:177-191`）→ 不会回写；
- 属于"内部策略，不暴露给用户配置"（CLAUDE.md 明确要求）。

**过期判定**：`datetime.now() - datetime.fromisoformat(fetched_at) > timedelta(hours=max_hours)`（`database.py:1416-1418`）。用**本地时间**比较 `datetime('now')`（SQLite 的 UTC）—— 这是既有缺陷，见 §6 D-B4-03。

**空结果不缓存**：`_is_empty_scraper_cache_payload(data)` 判定 `data is None or data == {} or data == []`（`database.py:1401-1402`）。
- `set_scraper_cache` 遇到空 payload 执行 `DELETE`（`:1432-1435`）—— 不是"跳过写入"，而是**删除已有行**。
- `get_scraper_cache` 读到空 payload 时也 `DELETE` 并返回 `None`（`:1423-1426`）。
- ⚠️ **`""` / `0` / `False` 不算空**，会被真的写进 `scraper_cache`：判定式用的是 `==`，而 `"" == {}`、`"" == []`、`0 == {}`、`False == []` 全为 `False`。实测：

```
$ PYTHONPATH=backend python3.11 -I -c "
from app.database import _is_empty_scraper_cache_payload as f
for v in [None, {}, [], '', 0, False, 'x', [1]]: print(repr(v), '->', f(v))"
None -> True
{} -> True
[] -> True
'' -> False
0 -> False
False -> False
'x' -> False
[1] -> False
```

  金标 `tmdb.cache.json` 的 6 个 `set_*` 用例固定了这一行为：`None`/`{}`/`[]` → `rows_after_set=0`；`""`/`0`/`False` → `rows_after_set=1`。

**`bypass_cache` 如何影响 TMDB 的读取**：

| 层 | 行为 | 证据 |
|---|---|---|
| 读缓存 | `get_scraper_cache` 第一行 `if should_bypass_scraper_cache(): return None`，**不碰数据库** | `database.py:1407-1408` |
| 写缓存 | `set_scraper_cache` **没有** bypass 判断 → 仍然写入 | `database.py:1430-1440` |
| 单飞去重 | `BaseScraper.cached_task` 在 bypass 时直接 `await factory()`，不登记也不复用 task | `base.py:161-162` |
| 进程内 ID 去重 | `_fetch_tmdb_by_id_task` **不受** bypass 影响（它不检查 ContextVar） | `tmdb.py:417-427` |
| 实现方式 | `contextvars.ContextVar`，`@contextmanager` 里 set/reset | `scraper_cache_policy.py:8-22` |

**结论**：`bypass_cache=True` = **只跳过读取**（读穿透到上游），写入照常。这是 `03-contracts.md §8` 明确留给 B4 定夺的那一条 —— **答案是"只跳过读"**。

调用点（6 处，全部在 `scanner.py`）：`run_scan_for_root:908-913`（`trigger == "manual"` 时）、`rescrape_movie:1015-1017`、`rescrape_movie_manual:1189`、`rescrape_folder:1371`、`rescrape_folder_manual:1550`、`apply_folder_scrape_result:1658`。这些函数都用"递归一次 + `bypass_cache=False`"的写法，靠 `finally` 复原 ContextVar。

### 4.5 ⭐ `match_episodes_in_folder` 的完整写入语义（F-11）

01-findings F-11 说它"在 `tmdb.py` 里直接执行 UPDATE"。**实测证实的耦合点**：

1. 它自己 `from .database import get_db`（`tmdb.py:544`）拿**全局共享连接**。
2. 它在 UPDATE 里**内联** `updated_at=datetime('now')`（`:614`、`:792`），绕过了所有"时间戳由 app 层写"的约定。
3. 它在同一函数里**下载图片**（`:600-605`、`:778-783`），即网络 I/O 落在写路径上（与 DIFF-008 同源问题）。
4. 它写 `"cast"` / `crew` 两列（`:625-630`），这是 `_apply_scraped_data` 之外**第二处**写这两列的地方。
5. 主路径**无条件 commit**（`:635`），即使 `updated == 0` —— 与合并路径的"仅 `updated>0` 才 commit"不一致。
6. 它**不检查** `content_role` 之外的任何权限/租约；`_cancel_scans` 也管不到它。

写入的列清单（主路径与合并路径的并集）：`tmdb_id`、`tmdb_type`（恒 `'tv'`）、`tmdb_season`、`tmdb_episode`、`episode_title`、`episode_overview`、`episode_still`、`episode_still_local`、`"cast"`、`crew`、`updated_at`。

`episode_*` 四列全部走 `COALESCE(NULLIF(?, ''), <col>)`：**空串不覆盖，NULL 也不覆盖**（因为 `NULLIF(NULL,'')` 是 NULL，`COALESCE(NULL, col)` 还是 `col`）。`cast`/`crew` 是**直接覆盖**，空数组会覆盖成 `[]`。

→ **E10 的 storaged 命令必须做到**：字段与 WHERE 一致、`COALESCE/NULLIF` 语义一致、`episode_*` 与 `cast/crew` 的覆盖性差异一致、主路径与合并路径的 commit 条件差异一致（或作为 DIFF 登记）。

---

## 5. 边界与异常

| 场景 | Python 行为 | 证据 |
|---|---|---|
| 未配置凭据 | 所有 fetch 返回 `None`/`[]`，不发请求；11 条路由返回 503 | `tmdb.py:24-25` 等；`main.py` 各处 |
| 未配置凭据 + auto 刮削 | `fetch_tmdb_by_id` 只 warning **一次**（`_warned_missing_auth`），返回 `None`；`full_scrape` 在 step 2 前检查 `settings.tmdb_api_key or settings.tmdb_access_token` | `tmdb.py:322-327`、`tmdb_scraper.py:126` |
| 上游 404 | `fetch_tmdb_detail` 静默返回 `None`（不记 warning）；`fetch_tmdb_collection_detail` 同样；`person` 路由转成 **404** | `tmdb.py:312-315,202-205`；`main.py:1017-1018` |
| 上游 5xx / 超时 | 记 warning（含 status code），返回 `None`/部分结果 | 各 fetch 的 `except HTTPStatusError` 分支 |
| 缓存 JSON 损坏 | `json.loads` 抛错 → 返回 `None`，**不删行** | `database.py:1419-1422` |
| 缓存时间戳格式非法 | `datetime.fromisoformat` 抛 `ValueError`，**未被捕获** → 冒泡到调用者 | `database.py:1416`（见 §6 D-B4-04） |
| 图片下载被安全策略拦截 | `is_safe_image_url` 只允许 8 个域（`image.tmdb.org`、`www.themoviedb.org`、`javdatabase.com`、`www.javdatabase.com`、`lain.bgm.tv`、`bangumi.tv`、`bgm.tv`、`img.bgm.tv`），且要求 `content-type: image/*`、响应体 ≤ 8 MiB、最多 5 跳重定向（每跳重新校验） | `config.py:195-246` |
| 剧照下载失败 | `download_and_cache_still` 返回 `None` → `still_local=None` → UPDATE 里传 `""` → `episode_still_local` 保持原值 | `tmdb.py:600-605,618` |
| 本地文件名没有集号 | 跳过该行，不计入 `updated` | `tmdb.py:592-593,768-769` |
| 季目录是根目录（无父级） | 合并路径直接 `return 0` | `tmdb.py:661-663` |
| 只有一个兄弟季目录 | `return 0` | `tmdb.py:684-686` |
| 兄弟季里没有任何已匹配行 | `cumulative_offset == 0` → `return 0` | `tmdb.py:732-733` |
| `season_number == 0` | 不触发合并 | `tmdb.py:553` |
| 特殊集（`content_role='special'`） | 所有 TMDB 查询/写入都排除 | `tmdb.py:569,671,710,725,744`；`scanner.py:426,433` |
| 路由 `media_type` 非法 | `images`/`videos`/`reviews`/`keywords` 返回 `None` → 路由给空信封 | `tmdb.py:820,862,1003,1044` |
| `folder-backdrops` 的 `path` 为空 | 200 + 全空 | `main.py:949-950` |

**注意 `_tmdb_get` 没有重试**（`tmdb.py:28-41`）：一次失败即抛，由调用方吞掉。与 A7 README 里"非预期状态码会重试至多 3 次"的**录制端**行为不同，运行时没有重试。

---

## 6. 可疑行为（登记待批准）

> 编号沿用车道 B 已占用的 DIFF-031…DIFF-054，本卡新增从 **D-B4-01** 起编号（`09-diff-registry.md` 的 DIFF 表由总协调统一编号，本文件只提供证据与建议）。

| # | 现象 | 证据 | 建议 | DIFF 编号 |
|---|---|---|---|---|
| D-B4-01 | **`keywords` 永远是空串**：`fetch_tmdb_detail` 把 keywords 拼成字符串，`normalize_result` 只接受 list，于是 `ScrapeResult.tags` 恒空，`utils.py:104` 得 `""`；`apply-fields.keywords` 因此对所有 TMDB 条目恒为 `NULL` | `tmdb.py:231`；`tmdb_scraper.py:190`；`utils.py:104`；金标 `tmdb.apply_fields.json` / `tmdb.detail.json`（movie/603 上游有 18 个 keyword，落库为 NULL） | 保留现状（Rust 照抄 `""`），或改为把字符串按 `", "` 拆成 list 让 keywords 真正生效。**改动需 DIFF** | 待批 |
| D-B4-02 | **`match_episodes_in_folder` 主路径无条件 commit**，`updated == 0` 时也会提交；合并路径只在 `updated > 0` 时提交。同一功能两条路径的事务语义不一致 | `tmdb.py:635` vs `tmdb.py:802-803` | 统一为"有变化才提交" | 待批 |
| D-B4-03 | **缓存 TTL 用本地时区比较 SQLite 的 UTC 时间戳**：`datetime.fromisoformat(fetched_at)` 得 naive datetime（UTC 语义），`datetime.now()` 是本地时间（naive）。在 UTC+8 机器上条目会"提前 8 小时"过期；UTC-8 则"延后" | `database.py:1416-1418` | Rust 统一用 UTC 比较（属于修复） | 待批 |
| D-B4-04 | **`fetched_at` 格式非法时 `fromisoformat` 抛 `ValueError` 且未捕获**，异常冒泡到刮削流程（被 `scanner` 的 `except Exception` 吞掉，但会让该文件夹本次刮削失败） | `database.py:1416`；调用方 `scanner.py:741-745` | Rust 捕获并当作"缓存未命中"，同时删除坏行 | 待批 |
| D-B4-05 | **`_tmdb_id_tasks` 无上限**：键是 `(tmdb_id, media_type)`，只在任务 `done()` 时移除；被取消或异常终止且未 await 的任务会长期驻留 | `tmdb.py:13,417-427` | Rust 用有界 single-flight（或干脆不复刻，宿主已有 single-flight） | 待批 |
| D-B4-06 | **`target_season` 的 `SELECT ... LIMIT 1` 没有 `ORDER BY`**，同一季目录内 `tmdb_season` 不一致时取物理顺序第一行 | `tmdb.py:721-727` | 保持现状（结果依赖表内物理顺序，与 DIFF-029 同类），金标按当前输出对齐 | 待批 |
| D-B4-07 | **两处内联 `ep_pattern` 逐字重复**（lookaround `(?=\[[^\]]+\])`），且与 `extract_episode_number` 的优先级是"先 standard 后 inline" | `tmdb.py:575-583`、`:750-758` | Rust 提成一个函数，但保持优先级与分组顺序 | 待批（实现约束，建议不改行为） |
| D-B4-08 | **`fetch_tv_episode` 的 `cast` 与 `guest_stars` 指向同一个 list 对象**，且是 `credits.cast + credits.guest_stars` 按 name 去重的并集；`apply-fields` 的 `cast` 语义因此包含客串 | `tmdb.py:505-530` | 契约里 `cast` 是 `list<staff>`，Rust 必须同样把 guest_stars 并进去 | 待批（实现约束） |
| D-B4-09 | **`_tmdb_scrape_data`（auto 的 ID 路径）产生的 `apply-fields` 比 `scrape_result_to_legacy` 少 13 个键**（`actress`/`bangumi_id`/`content_rating`/`episode_still`/`episode_title`/`genre`/`javdb_id`/`javdb_thumbnails`/`javdb_url`/`keywords`/`status`/`studios`/`tagline`），其中 **6 个有非空值**（`content_rating`/`genre`/`javdb_thumbnails`/`status`/`studios`/`tagline`），`replace=True` 时会被清成空 | `auto_scraper.py:180-205` vs `utils.py:53-113`；金标 `tmdb.auto_path.json`（`missing_key_count=13`、`cleared_field_count=6`，movie 与 tv 一致） | 保留现状（两条路径字段集不同是既有行为），Rust 必须分别实现；或统一后登记 DIFF | 待批 |
| D-B4-10 | **`images` 能力的 `logos` 不含 `vote_count`/`vote_average`**，而 `posters`/`backdrops` 有；`persons-images` 的 `profiles` 也没有 `language` | `tmdb.py:840-844` vs `:830-839`；`:981-986` | 按契约 `record ImageRef` 统一字段集时，缺的字段给 `null` | 待批 |
| D-B4-11 | **`tmdb_collection` 作为库设置时回退链为空**（`build_fallback_chain` 返回 `[]`），即选它等于"不刮削"，但 `/api/folder-backdrops` 仍会用 `tmdb_type` 去取图 | `scanner.py:210-211` | 保留现状（用户显式选择合集刮削器时本就只能手动指定） | 待批 |
| D-B4-12 | **`fetch_tmdb_by_imdb_id` 的"无结果"分支显式调用 `set_scraper_cache(..., None)`**，而 `None` 是空 payload → 实际执行 `DELETE`。语义上等价于"不缓存"，但代码意图看起来是"缓存空结果" | `tmdb.py:394-397,406-407`；`database.py:1430-1435` | Rust 保持"空结果不缓存" | 待批 |
| D-B4-13 | **`fetch_tmdb_images` 的 `lang` 默认是 `"zh,en,null"`，但 `season_images`/`episode_images` 是 `"zh,null"`**；`reviews` 用 `en-US`，其余用 `zh-CN`，`videos` 由路由层显式传 `zh-CN`（`main.py:1006` 未传 → 用默认 `zh-CN`，但录制集里 `en-US` 非空、`zh-CN` 为空） | `tmdb.py:815,857,998,1110,1140` | 逐字保留，`extras` 的 `args-json` 必须能覆写 `lang`，否则 `videos` 永远拿到空列表 | 待批 |
| D-B4-14 | **`content_rating` 只在 US 区有值时才非空**，其它国家一律忽略；movie 走 `release_dates`、tv 走 `content_ratings`，两条上游路径完全不同 | `tmdb.py:265-281` | 保留现状 | 待批 |
| D-B4-15 | **`duration = 0` 在 `apply-fields` 里不是 `0`，而是 `None`**：`runtime` 表达式对 tv/1399 求值得 `0`（`episode_run_time` 为空列表），但 `scrape_result_to_legacy` 用的是 `raw.get("runtime") or raw.get("duration")`，`0` 是假值 → 得到 `None`。于是 `COALESCE(?, duration)` 保住旧值而不是写 0 | `tmdb.py:259-263`；`utils.py:61`；金标 `tmdb.detail.json` `tv_1399_exact.apply_fields.duration = null`、`tmdb.apply_write.json` `tv.row.duration = null` | 保留现状（`0` 与"未知"在上游语义上确实是两件事，但表达式用的是 falsy 判断），Rust 必须照抄 `or` 语义而不是 `is None` 判断 | 待批 |

---

## 7. ⭐ `apply-fields` 的完整字段映射（03 §8 的 31 个字段）

契约原文（`03-contracts.md` §8）：

```wit
record apply-fields {
  title, original-title, overview, actress, release-date, duration, javdb-url, javdb-score,
  javdb-likes, javdb-thumbnails, cover-remote, backdrop-url, tmdb-id, tmdb-type, tmdb-season,
  tmdb-episode, episode-title, episode-still, scraper-source, source-id, bangumi-id, javdb-id,
  scraper-raw, cast, crew, genre, keywords, studios, tagline, status, content-rating
}
```

共 **31** 个字段（`title` 到 `content-rating`）。逐字段映射（金标 `tmdb.apply_fields.json` 的 `rows` 数组逐条对应）：

| # | `apply-fields` 字段 | 上游 TMDB 字段 | 派生位置 | NULL 语义 | TMDB 是否填 |
|---|---|---|---|---|---|
| 1 | `title` | `title` / `name` | `tmdb.py:287` → `ScrapeResult.title` → `utils.py:72` | `NULLIF(?, '')` | ✅ |
| 2 | `original-title` | `original_title` / `original_name` | `tmdb.py:288` → `utils.py:73` | `NULLIF(?, '')` | ✅ |
| 3 | `overview` | `overview` | `tmdb.py:289` → `utils.py:74` | `NULLIF(?, '')` | ✅ |
| 4 | `actress` | — | `utils.py:64-66` 只对 `javdatabase` 填 | `NULLIF(?, '')` | ❌ 恒 `""` |
| 5 | `release-date` | `release_date` / `first_air_date` | `tmdb.py:292` → `utils.py:60` | `NULLIF(?, '')` | ✅ |
| 6 | `duration` | `runtime`，否则 `episode_run_time[0]`，否则 **`0`** | `tmdb.py:259-263` → `utils.py:61` | `COALESCE(?, duration)`（0 存 0，不转 NULL） | ✅，但有坑：movie 136 / **tv `None`**（见 D-B4-15） |
| 7 | `javdb-url` | — | `utils.py:80` 兜底 `raw.bgm_url` | `NULLIF(?, '')` | ❌ 恒 `""` |
| 8 | `javdb-score` | `vote_average` | `tmdb.py:293` → `utils.py:81` | `COALESCE(?, javdb_score)` | ✅ |
| 9 | `javdb-likes` | `vote_count` | `tmdb.py:294` → `utils.py:82` | `COALESCE(?, javdb_likes)` | ✅ |
| 10 | `javdb-thumbnails` | `thumbnail_url`(=backdrop or poster) / `still_url` / `episode_still_url` 去重成 JSON 数组 | `utils.py:41-50` | `NULLIF(?, '')` | ✅ |
| 11 | `cover-remote` | `poster_path`@w500 | `tmdb.py:232` → `tmdb_scraper.py:182-183` → `utils.py:57` | `NULLIF(?, '')` | ✅ |
| 12 | `backdrop-url` | `backdrop_path`@w1280 | `tmdb.py:233` → `utils.py:79` | `NULLIF(?, '')` | ✅（落 `fanart_local`） |
| 13 | `tmdb-id` | `id`（字符串） | `utils.py:84`，仅 `source=='tmdb'` 时转 int | `COALESCE(?, tmdb_id)` | ✅（合集为 `None`） |
| 14 | `tmdb-type` | 传给 `fetch_tmdb_detail` 的 `media_type` | `utils.py:85`，仅 `source=='tmdb'` | `NULLIF(?, '')` | ✅（合集为 `""`） |
| 15 | `tmdb-season` | — | `utils.py:109-110`，仅 `ScrapeResult.season` 非 None | `COALESCE(?, tmdb_season)` | ❌（由 episode matcher 写） |
| 16 | `tmdb-episode` | — | `utils.py:111-112` | `COALESCE(?, tmdb_episode)` | ❌（同上） |
| 17 | `episode-title` | episode `name`（剧集路径） | `utils.py:92`；matcher 直接写 `tmdb.py:610` | `NULLIF(?, '')` | ❌（目录级详情无集标题） |
| 18 | `episode-still` | `still_path`@w300 | `utils.py:93`；matcher 直接写 `tmdb.py:612` | `NULLIF(?, '')` | ❌ |
| 19 | `scraper-source` | 常量 `tmdb` / `tmdb_collection` | `utils.py:69-70` | `NULLIF(?, '')` | ✅ |
| 20 | `source-id` | `id`（字符串） | `utils.py:59,71` | `NULLIF(?, '')` | ✅ |
| 21 | `bangumi-id` | — | `utils.py:86` | `NULLIF(?, '')` | ❌ |
| 22 | `javdb-id` | — | `utils.py:87` | `NULLIF(?, '')` | ❌ |
| 23 | `scraper-raw` | 整份归一化 detail，`json.dumps(ensure_ascii=False)` | `utils.py:102` | `NULLIF(?, '')` | ✅（movie/603 ≈ 110 KB） |
| 24 | `cast` | `credits.cast[]`；剧集路径为 `cast + guest_stars` 去重 | `tmdb.py:235-239`/`502-512` → `compact_staff` → `utils.py:62` | `NULLIF(?, '[]')` | ✅（37 条） |
| 25 | `crew` | `credits.crew[]` | `tmdb.py:240-244` → `utils.py:63` | `NULLIF(?, '[]')` | ✅（177 条） |
| 26 | `genre` | `genres[].name` 用 `", "` 连 | `tmdb.py:228,296` → `tmdb_scraper.py:169-171` → `utils.py:103` | `NULLIF(?, '')` | ✅ |
| 27 | `keywords` | `keywords.keywords[]`（上游是 list，但被拼成字符串后丢弃） | `tmdb.py:229-231` → `tmdb_scraper.py:190` → `utils.py:104` | `NULLIF(?, '')` | ❌ 恒 `""`（D-B4-01） |
| 28 | `studios` | `production_companies[].name` 用 `", "` 连 | `tmdb.py:247` → `tmdb_scraper.py:188-189` → `utils.py:105` | `NULLIF(?, '')` | ✅ |
| 29 | `tagline` | `tagline` | `tmdb.py:298` → `utils.py:95/106` | `NULLIF(?, '')` | ✅ |
| 30 | `status` | `status` | `tmdb.py:299` → `utils.py:96/107` | `NULLIF(?, '')` | ✅ |
| 31 | `content-rating` | movie: `release_dates.results[US].release_dates[0].certification`；tv: `content_ratings.results[US].rating` | `tmdb.py:265-281` → `utils.py:97` | `NULLIF(?, '')` | ✅ |

**覆盖统计：31 个字段中 22 个由 TMDB 填充，9 个恒空**（`actress`、`javdb-url`、`tmdb-season`、`tmdb-episode`、`episode-title`、`episode-still`、`bangumi-id`、`javdb-id`、`keywords`）。其中 `tmdb-season`/`tmdb-episode`/`episode-title`/`episode-still` **不是数据源填的，是 `match_episodes_in_folder` 填的**（§4.5）。

> 契约里的字段数：`03-contracts.md §8` 的 `record apply-fields` 逐个数是 **31** 个（任务卡里写"约 30 个"）。金标 `field_count_in_contract` 按 `len(rows)` 动态计算，不写死。

**契约外的 5 个键**（`utils.py` 额外产出，`apply-fields` 里没有，但下游会用）：

| 键 | 用处 | 证据 |
|---|---|---|
| `imdb_id` | 仅 `_raw` 里有；`apply-fields` 未声明 | `utils.py:91` |
| `seasons` | `infer_season_number` 用 | `utils.py:88`；`title_match.py:465-478` |
| `_exact_match` | 接受判定 | `utils.py:100`；`scanner.py:666` |
| `_search_match_passed` | 接受判定 + `pending_review` | `tmdb_scraper.py:394`；`scanner.py:667,715` |
| `_raw` | 与 `scraper_raw` 同内容 | `utils.py:101` |

**写库路径**（`_apply_scraped_data`，属 B3b，此处只列 TMDB 侧要点）：

```sql
-- replace=True（rescrape / 手动应用 / apply_folder_scrape_result）
UPDATE movies SET title=NULLIF(?,''), ..., episode_overview=NULL, episode_still_local=NULL,
                  updated_at=datetime('now')
WHERE (folder_levels=? OR folder_levels LIKE ?) AND media_root=?
  AND COALESCE(content_role,'main') != 'special'

-- replace=False（自动刮削 scrape_for_library）
UPDATE movies SET title=COALESCE(NULLIF(?,''), title), ..., updated_at=datetime('now')
WHERE 同上
```

`studios` 的入参是 `", ".join(list)` 或原字符串（`scanner.py:334`），所以契约里的 `list<string>` 在落库前一定变成逗号串。

---

## 8. 数据源到数据库的完整链路（供 E7 + E10 拼接）

```
[库设置 scraper]
   auto / tmdb_movie / tmdb_tv / bangumi / javdatabase / none
        │  build_fallback_chain (scanner.py:198)
        ▼
[BaseScraper.full_scrape]  ← tmdb_scraper.py:61 / auto_scraper.py:19
        │  内部：IMDB → TMDB ID → 标题搜索（→ Bangumi）
        │  返回 legacy dict（含 _exact_match / _search_match_passed）
        ▼
[tmdb.fetch_*]  ← httpx + Semaphore(8) + httpx 单例
        │  每次读/写 scraper_cache（TTL 168h，空结果不缓存，bypass 只跳读）
        ▼
[ScrapeResult]  normalize_result (tmdb_scraper.py:165 / collection:44)
        ▼
[scrape_result_to_legacy]  utils.py:53  → apply-fields
        ▼
[接受判定]  scanner.py:664-670
        ├─ 不过 → 下一个 fallback
        └─ 过 → _apply_scraped_data(folder_levels, data, media_root, replace=False)
                 ├─ UPDATE … WHERE (folder_levels=? OR LIKE ?) AND media_root=? AND NOT special
                 ├─ [可选] 季目录 → 把 cover_remote 提升到父目录 (scanner.py:439-460)
                 ├─ [replace=True] cover_local=NULL
                 ├─ 下载封面（同一事务内！DIFF-008）→ cover_local=md5(url)[:16]
                 └─ commit
              → 若是 TMDB tv：infer_season_number → match_episodes_in_folder
                 ├─ 主路径：逐集 UPDATE（含剧照下载、credits 覆盖）
                 └─ 无该季 → _try_season_merge_auto（offset 匹配，写目标季）
```

---

## 9. 金标说明

### 9.1 输入集合

| 输入 | 来源 | 选取理由 |
|---|---|---|
| `fixtures/upstream/tape.jsonl` | A7（48 条，其中 TMDB 30 条 + `tmdb_unauthorized` 2 条） | 唯一允许的上游数据源（红线 13） |
| 合成媒体树 `/media/golden/...` | 本脚本构造（3 + 3 + 1 行） | 覆盖 `match_episodes_in_folder` 主路径 + 自动合并 + 特殊集 |
| `fixtures/media/MANIFEST.json` | A4 | 用于**测命中率**（`tmdb.a4_query_hitrate.json`），不参与断言 |
| 24 条文件名 | 本脚本列举 | 固定两处内联 `ep_pattern` 与 `extract_episode_number` 的优先级 |

**不依赖**：mtime（临时 `DATA_DIR` + 合成路径）、时区（`TZ=UTC` 断言）、网络（`MT_NET_OFFLINE=1` + `guard_offline()` + `install_on_httpx`）。

### 9.2 输出文件

| 文件 | 内容 |
|---|---|
| `tmdb.transport.json` | BASE URL、图片尺寸、append_to_response、4 组凭据组合的 header、19 条缓存键、TTL、并发/超时 |
| `tmdb.cache.json` | 6 个空 payload 用例、过期、fresh、bypass 读、legacy 空行删除、坏 JSON |
| `tmdb.search.json` | 4 组真实搜索（movie/tv/cjk/collection）+ 4 个不联网的守卫 |
| `tmdb.detail.json` | movie/603 与 tv/1399 的 raw 摘要 + `apply-fields`；404；无凭据守卫 |
| `tmdb.collection.json` | 合集 detail、parts、搜索候选、`apply-fields`（含 5 条"为什么是空"的说明） |
| `tmdb.season.json` | S1 十集、E1 credits、S2 未录制、`infer_season_number` 13 条矩阵 |
| `tmdb.season_merge.json` | 主路径 3 行、自动合并 offset=3 的 3 行、特殊集 0 行、算法 9 步、23 条集号正则矩阵 |
| `tmdb.extras.json` | 10 个能力的 14 个用例 + 4 个非法 media_type 守卫 |
| `tmdb.logo.json` | 前端选择算法 + 两部录制的真实 logo 分布与排序后的队列 |
| `tmdb.chain.json` | 10 个刮削器名的归一化、2 套回退链、full_scrape 步骤、接受判定 |
| `tmdb.apply_fields.json` | 31 个字段的逐条映射表 + 5 个契约外键 + 写库路径 |
| `tmdb.auto_path.json` | `scrape_result_to_legacy` vs `_tmdb_scrape_data` 的键集差异（13 个键 / 6 个会被清空） |
| `tmdb.apply_write.json` | `_apply_scraped_data` 的真实落库结果（movie/tv/replace/merge 四个快照） |
| `tmdb.replay.json` | 命中/未命中清单 + 分类 + `api_hit_rate` |
| `tmdb.a4_query_hitrate.json` | A4 夹具派生查询的命中率（**0%**，见 §9.4） |
| `MANIFEST.json` | schema、基线 commit、12 个源文件 sha256、15 个输出 sha256、聚合 sha256、回放统计 |

### 9.3 生成命令

```bash
python3.11 rust/tools/fixture-gen/generate.py --out fixtures/media --restore-mtimes

MT_NET_OFFLINE=1 PYTHONPATH=backend TZ=UTC python3.11 -I tools/golden/tmdb.py \
    --out fixtures/golden/tmdb/
```

### 9.4 回放命中率（如实报告）

**A4 夹具派生的标题搜索：0 / 36 命中（0%）**。

`fixtures/media/MANIFEST.json` 的 22 个 `encode:h264+aac` 文件归纳出 18 个可搜索目录；按 `clean_search_title` + `build_search_queries` 精确推导出的 query 去查 tape，movie/tv 各一轮共 36 次，**全部未命中**。原因：A7 只录了 `Dune`、`千与千寻`、`The Matrix`（合集）三个 query，而夹具目录名是 `The.Matrix.1999.1080p.BluRay.x264`（清洗后 `The Matrix 1999`，多了年份）、`[ANi] Sousou no Frieren - 01 …`（清洗后 `Sousou no Frieren`）、`葬送的芙莉莲`、`ABP123` 等。

**TMDB 直接 API 调用：23 / 28 命中（82.1%）**（`tmdb.replay.json.api_hit_rate`）。

| 分类 | 数量 | 明细 |
|---|---|---|
| `api_hit` | 23 | movie/603 全能力、tv/1399 全能力、collection/2344、person/6384 全部、`/search/movie|tv Dune`、`/search/movie 千与千寻`、`/search/collection The Matrix`、`/find/tt0133093`、`/tv/1399/season/1`、`/tv/1399/season/1/episode/1` |
| `api_hard_season` | 2 | `/tv/1399/season/2`、`/tv/1399/season/0` |
| `api_hard_episode` | 2 | `/tv/1399/season/1/episode/2`、`/episode/3` |
| `api_hard_other` | 1 | `/movie/999999999?append_to_response=…`（录制的是不带 append 的裸 URL，因此 404 那条反而 miss） |
| `image_cdn_soft` | 6 | 6 张 `w300` 剧照（录制的 image_cdn 只有 w500/w1280/w185） |

**这些 miss 是数据缺口，不是代码问题**：`/season/2` 与 `/season/0` 的 miss **恰好就是**自动季集合并的触发条件，因此金标反而因此覆盖到了合并路径；`w300` miss 被 `fetch_safe_image` 吞掉，于是 `episode_still_local` 保持 NULL（金标如实记录为该值）。

**缺什么（明确列出，供 A7 补录）**：
1. `/tv/1399/season/2..8`（让合并路径有真实目标季）
2. `/tv/1399/season/1/episode/{2..10}`（让主路径的 credits 覆盖有完整样本）
3. `image.tmdb.org/t/p/w300/*`（目前只录了 w500/w1280/w185，导致剧照落盘不可测）
4. A4 夹具目录名清洗后的真实 query（至少 `The Matrix 1999`、`Sousou no Frieren`、`葬送的芙莉莲`）
5. `/movie/999999999?append_to_response=…`（带 append 的 404 形状）

### 9.5 两次生成的 sha256

见 `docs/rust-refactor/lanes/B/B4.md` §4（原样贴出两次 `sha256sum` 的输出）。

---

## 10. 给实现者（E7 / E6 / E10d）的注意事项

1. **`extras` 的 `args-json` 必须能覆写 `lang` / `page` / `media_type`**：`images` 默认 `zh,en,null`、`season_images`/`episode_images` 默认 `zh,null`、`reviews` 默认 `en-US`，硬编码任何一个都会让另一个能力拿不到数据（D-B4-13）。
2. **缓存键的字符串必须逐字一致**：`tmdb_id:v3:`、`images:v2:`、`tmdb_collection:v1:` 的版本前缀是既有的 key 契约的一部分（`tmdb.py:158,214,334,822`），改了会导致切换后缓存全部失效（不致命但会集中打上游）。
3. **`bypass-cache` 只跳过读**。写仍然发生。`03-contracts.md §8` 问的就是这一点。
4. **`cache-put` 收到空 payload 时要删除行**，不是忽略（`database.py:1432-1435`）。这是"空结果不缓存"的实现方式。
5. **`match_episodes_in_folder` 不属于插件**。它在 Python 里直接写库（F-11），Rust 版必须拆成"插件出 `episodes` 数据 + metadata 下发 storaged 命令"。插件侧只需要提供 `fetch_tv_season` 与 `fetch_tv_episode` 两个上游调用的结果。
6. **两处内联正则逐字相同**，且优先级是"`extract_episode_number` 优先，内联正则兜底"。Rust 不要合并成单一正则。
7. **`tmdb_collection` 不在回退链里**（`build_fallback_chain` 返回 `[]`），它只能通过手动刮削 / `apply_folder_scrape_result` 使用。
8. **`duration = 0` 不是 NULL**：`COALESCE(?, duration)` 会写入 0。金标把 tv/1399 的 0 与 movie/603 的 136 都记下来了。
9. **`keywords` 恒空**（D-B4-01）。如果 Rust 想修，必须登记 DIFF，否则 harness 会判为差异。
10. **`cast`/`crew` 在 episodes 路径是覆盖写、在 folder 路径是 `COALESCE(NULLIF(?, '[]'))`**。两种覆盖性不同，会影响重复刮削的结果。

---

## 11. 与其他任务卡的接口

| 卡 | 本规格提供 | 需要对方提供 |
|---|---|---|
| B3a（编排） | TMDB 的 `full_scrape` 步骤、接受判定的输入键（`_exact_match` / `_search_match_passed`） | 回退链的调度顺序、并发上限、`pending_review` 触发条件 |
| B3b（字段合并） | `apply-fields` 的 31 个字段来源（§7） | `_apply_scraped_data` 的完整 replace/merge 语义、封面下载位置（DIFF-008） |
| B5（Bangumi/Javdatabase） | TMDB 作为回退目标时的入参形状（`clean_title` / `code`） | Bangumi 的 `full_scrape` 返回形状，用于 `tmdb_scraper.py:153-158` 的 fallback |
| B1（命名） | 两处内联 `ep_pattern` 的 lookaround 论证 | `extract_episode_number` 的完整语义 |
| B2（扫描） | TMDB 剧照的落盘位置与缓存键（`md5(still_path)[:16]`） | 扫描阶段写入的本地行形状（`folder_levels` / `media_root` / `content_role`） |
| B6（查询） | `/api/folder-backdrops` 的三段 SQL（DIFF-020） | `movies` 表查询函数的实现 |
| E6（WIT 宿主） | 缓存/bypass/TTL/空结果语义（§4.4） | `cache-get`/`cache-put` 的宿主实现、`net.min_interval_ms` |
| E7（plugin-tmdb） | 本规格全部 | — |
| E10d（透传路由） | 11 条路由的响应形状与降级信封（§2.2） | 路由注册与 503 守卫 |
