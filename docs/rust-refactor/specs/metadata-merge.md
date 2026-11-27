# Spec B3b · 元数据字段合并

- 规格探索者 B3b。冻结基线 `7975fff6be395f3505728a189ac67b1c86ff1b74`，状态待评审。
- D3c 实现五条存储命令，E10a/E10b 生成入参，E11 处理封面。金标 `tools/golden/metadata_merge.py` → `fixtures/golden/metadata_merge/`。
- 以下 `scanner.py`、`tmdb.py` 等 Python 路径相对 `backend/app/`。§3 是 Python 实际执行的规则；§4 标明已批准的 Rust 差异和存储职责。

## 1. 范围

| 产生写入的入口 | 与本规格的交接 | Python 证据 |
|---|---|---|
| `scrape_for_library` | B3a 放行后，若 `source == 'tmdb'`、`tmdb_type == 'tv'`、`tmdb_id` 为真且代表行季号、集号均非 None，先取该集演职员。任一列表非空即把两份列表写回 `data`，因此其他普通影片也可能拿到代表集演职员。随后目录增量合并 → 条件逐集 → 条件打标，各有独立写入点 | `scanner.py:661-691,698-739` |
| `rescrape_movie` | 按 ID 找目录，放行后目录替换 → 可选逐集 → 可选待审。成功返回 `{ok:true,source:sb,title,affected}`，`affected` 取目录 UPDATE 计数 | `scanner.py:1023-1045,1104-1156` |
| `rescrape_movie_manual` | 详情命中或搜索命中都做目录替换，符合 TV 条件时逐集；这两条分支均直接返回 `{ok:true,source,title}` | `scanner.py:1202-1218,1234-1251,1277-1297` |
| `rescrape_folder` | 优先精确目录，按最小 ID 找代表行做 `rescrape_movie`；只有子目录时按目录、ID 取首行；成功后再传播到其他子目录 | `scanner.py:1380-1413,1420-1435,1437-1465` |
| `rescrape_folder_manual` / `apply_folder_scrape_result` | 目录替换后再逐集；手动目录检查 `if season_num`，跳过 0，库级和单片检查 `is not None`。应用选中结果的 TV 条件使用入参 `source/media_type`，另一路使用结果 `source/tmdb_type` | `scanner.py:698-706,1114-1122,1237-1246,1281-1290,1629-1645,1688-1706` |
| 手动清库 / 刮削器设 `none` | 前者校验启用库后直接清，后者先保存设置、请求取消再清，两者调用同一函数；`scrape_for_library` 收到 `none` 本身只设 disabled 后返回 | `main.py:222-228,268-283`、`scanner.py:507-513,982-1012` |

来源选择、回退、并发与放行规则见 B3a §1.3、§3；手动查询参数与路由完整校验归 B3c。这里的输入从已经取得的 legacy `dict` 起算。`scrape_result_to_legacy` 是一条生产路径；合并层不能假定每种插件都给齐字段。证据 `scanner.py:289-297,302-337,656-663`、`scrapers/utils.py:53-112`。

## 2. 对外接口与可观察结果

用户从影片重刮、手动刮削、文件夹重刮或应用已选结果进入同一字段逻辑。客户端方法见 `frontend/sdk/api/endpoints.ts:337-365,403-410`。这些 POST 受应用鉴权保护，未授权返回 401 `Unauthorized`（`security.py:34-51`）。采用 `_require_enabled_media_root` 的目录操作先拒绝空根（400 `media_root required`）。只有已知根列表非空且无法规范化时才返回 404 `media_root not found`。列表为空时继续用 `canonical or media_root` 查询设置，禁用库返回 400 `media_root disabled`，其余继续（`main.py:153-173,225-227,458-460,494-499,517-519`、`config.py:124-138`；与 B3c 的目录入口共用此规则）。

| 场景 | 入口、结果与错误文案 | 证据 |
|---|---|---|
| 自动 / 手动单片 | `POST /api/movies/{movie_id}/rescrape` 与 `.../manual-scrape`。id 不存在 → `Movie not found`；特殊集 → `Special content does not support scraping`。自动入口另有 `No folder name`、`Scraper not configured for this library`、`All scrapers failed: {failure_text}`；没有步骤时尾文 `no handlers tried`。`ok:false` 均映射 HTTP 400 | `main.py:428-447`、`scanner.py:1023-1045,1156-1176,1203-1218` |
| 手动单片 / 文件夹应用 | 片详情取不到 → `Failed to fetch detail from {preferred_scraper}`；手动搜索耗尽 → `All scrapers failed`。手动片没有 query 和 source_id → `query or source_id required`。文件夹应用详情失败 → `Failed to fetch detail from {source}`；直接应用即使目标零行也可返回 `{ok:true,source,title,affected:0}` | `main.py:436-447,507-520`、`scanner.py:1249-1251,1293-1297,1688-1706` |
| 文件夹重刮 | `POST /api/rescrape-folder` 与 `...-manual`。缺参数有 `folder required` 或 `folder and query required`；库名为空的 helper 为 `media_root required`；无普通影片 `No movies found in folder`。手动 Javdatabase 资格失败为 `Javdatabase is only available for libraries using the javdatabase scraper`。路由将 helper 的失败转 400 | `main.py:452-463,486-502`、`scanner.py:1377-1402,1562-1578,1590-1601` |
| 清理与待审 | `POST /api/library-settings` 成功 `{ok:true}`；`POST /api/library/clear` 成功 `{"ok":true,"message":"Cleared scraped data for <media_root>"}`。`POST /api/review-queue/{movie_id}/approve` 和 `/api/review-queue/clear` 成功 `{ok:true}`，不存在的 ID 也成功；读取队列时 `pending_review` 为整数，`review_candidates` 尝试解码，解码失败保留原文本 | `main.py:222-228,268-283,872-889`、`database.py:1470-1517` |

## 3. 内部逻辑与逐列规则

### M1 · 输入投影与两种写法

下表完整分组覆盖 `_apply_scraped_data` 的 `fields` 和 SQL。所有绑定按 `scanner.py:411-421` 的元组顺序执行。`T` 表示输入缺省或 Python 假值折为 `''`；`N` 表示原样取 `data.get(k)`；`J` 表示 `json.dumps(value or [], ensure_ascii=False)`。文本的空白不会 `strip`。条件与回退次序见 `scanner.py:306-338`。

| 输入 / 列 | 投影 | `replace=False`（库级默认） | `replace=True`（重刮） | 证据 |
|---|---|---|---|---|
| `title, original_title, overview, actress, release_date, javdb_url, javdb_thumbnails, cover_remote, tmdb_type, episode_title, episode_still` | 同名 T | `col=COALESCE(NULLIF(?, ''), col)` | `col=NULLIF(?, '')` | `scanner.py:307-324,341-354,364-366,378-391,401-402` |
| `genre, keywords, tagline, status, content_rating` | 同名 T | 同上 | 同上 | `scanner.py:332-337,368-373,403-408` |
| `fanart_local` | `backdrop_url or fanart_local or ''`，可直接存远程 URL | 同 T | 同 T | `scanner.py:318,352,389` |
| `studios` | list 用 `', '.join(list)`；非 list 用 T，字符串原样。list 中非字符串会在 SQL 前抛 TypeError | 同 T | 同 T | `scanner.py:334,370,405` |
| `scraper_source` | `scraper_source or source or ''` | 同 T | 同 T | `scanner.py:325,357,394` |
| `source_id, bangumi_id, javdb_id` | 各自同名 T。没有从 tmdb/bangumi/javdb ID 补 `source_id` 的分支；数值 0 消失，非零数字交给 SQLite 的 TEXT 亲和性 | 同 T，各列独立；换源时可能保留上个源的专用 ID | 同 T，各列独立 | `scanner.py:325-328,357-360,394-397`、`db/migrations.py:109-113` |
| `scraper_raw` | 优先真值 `scraper_raw`（一般是已序列化文本），否则真值 `_raw` 才用 `json.dumps(..., ensure_ascii=False)`，否则 `''`。字面 `'{}'` 有值，空字典 `{}` 无值 | 同 T | 同 T | `scanner.py:329,361,398` |
| `duration, javdb_score, javdb_likes, tmdb_id, tmdb_season, tmdb_episode` | N，缺省 / None 是 SQL NULL；`0` 有值，`''` 是可写入的 SQLite TEXT，不先转整数 | `col=COALESCE(?, col)` | `col=?` | `scanner.py:312-322,346-354,362-363,383-391,399-400` |
| `"cast", crew` | J。保持键插入顺序、Unicode、逗号后空格、冒号后空格。若输入为非空字符串，再编码成 JSON 字符串。`'[]'` 会成为带引号的 TEXT `"[]"` | `col=COALESCE(NULLIF(?, '[]'), col)` | `col=NULLIF(?, '[]')`。原生空列表、缺省和 None → NULL | `scanner.py:330-331,355-356,392-393` |
| `episode_overview, episode_still_local` | 忽略输入中的同名字段 | 保留旧列，SQL 无赋值 | 无条件设 NULL | `scanner.py:306-338,365-367,399-409` |
| `updated_at` | SQLite UTC 秒精度 `datetime('now')` | 每个匹配行都更新，包括输入 `{}` | 同左 | `scanner.py:374,409,422-436` |

`javdb_thumbnails` 虽通常包含 JSON TEXT，在这里和普通文本同等处理，传 `'[]'` 会保存字面 `'[]'`。适配层可以提供已序列化的图片 URL 数组（`scrapers/utils.py:41-50,83`）。JSON 数组和字典不能直接作为 SQLite 标量绑定，除了上述显式 `dumps`/`join` 分支不会自动序列化；此类错误上抛给入口（`scanner.py:306-338,411-435,1164-1176`）。

其余列 `id, path, code, folder_levels, media_root, content_role, special_parent_levels, local_metadata, clean_title, episode_number, display_title, external_audio_tracks, created_at` 保留。`pending_review, review_candidates` 只在 M7 单独更新。`cover_local` 在 M3 另外处理。整个合并只 `UPDATE movies`，不会重建影片，关联的 `tags/user_data` 继续按原 ID 对应（`scanner.py:339-410,422-501,730-735`、`db/migrations.py:77-133`）。

#### M1a · 演职员的原始 TEXT

| 取得资料的位置 | 每人的键及写入顺序 | 缺值、类型与顺序 |
|---|---|---|
| 普通影片详情，`ScrapeStaff` → legacy | cast 与 crew 均为 `name, role, job, department, person_id, profile_path, source` | TMDB 详情先从原始 `id` 生成字符串 `person_id`（缺键 `""`，显式 null `"None"`），`compact_staff` 跳过非对象和空名字，先去姓名两端空白；`role` 可来自 `character`，数字 ID 转字符串。投影时 `name` 原样，其余六键假值一律写 `""`；`source` 来自 staff（TMDB 适配通常已填 `tmdb`）。见 `tmdb.py:235-244`、`scrapers/base.py:199-213`、`scrapers/tmdb_scraper.py:186-187`、`scrapers/utils.py:14-23,62-63` 与 `movie_replay`。 |
| TMDB 代表集预取、普通逐集详情 | cast 为 `name, character, id, person_id, profile_path`；crew 为 `name, job, id, person_id, profile_path` | cast 先常驻再客串，只保留首次出现的非空姓名；crew 按上游顺序全部保留。姓名/角色/工种用 `get(k, '')`，显式 null 保留（cast 的空姓名已过滤）。`id` 保留原 JSON 类型；缺键和 null 都写 `id:null`，但 `person_id` 分别是 `""`、`"None"`，数字 0 是 `0,"0"`。头像为真时拼 w185 URL，否则写 JSON null。见 `tmdb.py:490-493,502-533`、`scanner.py:671-691` 与 `episodes,library_review,credit_shapes`。 |

目录预取拿到任一非空列表就把两列表交给 M1，再按增量或替换各自处理空列表。普通逐集同样只在任一列表非空时写，但此时直接绑定两列 TEXT，另一列表为空就落 `'[]'`。偏移匹配始终保留原演职员。已缓存详情直接返回，保留缓存对象的内容和顺序。逐字节证据见 `scanner.py:330-331,355-356,392-393,672-691`、`tmdb.py:490-493,623-630,785-799`。`credit_shapes` 对同一对人物分别走普通和逐集转换，断言四段完整 TEXT（含标点后的空格）。

### M2 · 目标行与返回值

下文的 **子树** 精确采用下面的 WHERE；空 `media_root` 分支删去 `AND media_root=?` 及其参数。`folder_levels` 默认无预处理，空目录仅能等值匹配空串或 LIKE `/%`。`content_role IS NULL` 视作 `'main'`。SQL 参数绑定避免把目录当 SQL 语法，但基线 LIKE 中 `%` / `_` 仍属模式字符；其中 ASCII 字母的匹配服从 SQLite 默认 LIKE 语义。等值条件不受通配影响（`scanner.py:422-436`、`database.py:72-81`）。

```sql
WHERE (folder_levels=? OR folder_levels LIKE ?) AND media_root=?
AND COALESCE(content_role, 'main') != 'special'
```

依次绑定 `[folder_levels, f"{folder_levels}/%", media_root]`。对库根有效的旧行，自动单片遇 `folder_levels=NULL` 或 `''` 均提前返回 `No folder name`。手动单片的字典取值保留两者区别；NULL 等值不匹配，格式化后的模式为字面 `None/%`；空串等值匹配 `''`，其模式为 `/%`。两者在详情命中后均可成功返回。`nullable_folder` 只用一个已知库内的两行，NULL 输入零行变化，空串只改空串行。若要对手动入口统一返回错误，须另行产品裁决，当前未批准（`scanner.py:425-427,1029-1038,1208-1213,1234-1249`）。第一次 UPDATE 的 `rowcount` 是 `affected`，即使新旧相同仍计入。打标、季传播、清键和图片下载成功都不增加这个数。零行也继续 M3，最后 commit 并返回 0（`scanner.py:422-440,477-501`）。

### M3 · 目录封面与本地缓存

| 顺序 / 条件 | 动作 | Python 证据 |
|---|---|---|
| ① M1 完成；末级名命中季名且**本次** `data.cover_remote` 为真、且父目录非 `.` | `UPDATE movies SET cover_remote=COALESCE(NULLIF(?, ''), cover_remote), updated_at=datetime('now') WHERE folder_levels LIKE ? AND media_root=? AND COALESCE(content_role,'main') != 'special'`。模式 `parent + '/%'`，包括父目录下所有普通后代，排除父目录本身。空根省略库条件。季名为不区分大小写的前缀匹配（含 S01、Season 1、第1季、Cour 2、Specials） | `scanner.py:439-460`、`title_match.py:45-47,442-443` |
| ② 替换模式，不论有无 URL | `UPDATE movies SET cover_local=NULL` 加 M2 子树条件，保留原缓存文件。兄弟季只参与① | `scanner.py:462-476` |
| ③ 本次提供真值远程 URL | 键为 URL 原字符串 UTF-8 → MD5 小写十六进制前 16 字符；尝试 `download_and_compress_cover`。`covers_dir/<key>.jpg` 已存在直接返回路径，不验证内容；缓存未命中才取图 | `scanner.py:477-482`、`covers.py:84-94`、`config.py:92-96` |
| ④ 下载 / 压缩 | `fetch_safe_image(timeout=30)`；每跳检查目标，最多 5 次 HTTP 请求，只接收 200 与图片类型，缺 content-type 默认 `image/jpeg`，最大 8 MiB。Pillow 将 RGBA/P 转 RGB，宽度超过 500 时按宽比取整缩高，LANCZOS 缩小；JPEG q=80，optimize。ImportError 时写原始字节 | `config.py:205-227,230-268`、`covers.py:89-113` |
| ⑤ 命中缓存或写文件成功返回真值 | `UPDATE movies SET cover_local=?` 加 M2 子树条件，存的是 **16 字符键**。失败/异常时跳过这个赋值；增量模式保留旧键，替换模式保持②的 NULL，远程 URL 已在 M1 写入 | `scanner.py:462-501`、`covers.py:109-116` |

### M4 / M5 · 逐集匹配和写入

| 条件 | 动作 | Python 证据 |
|---|---|---|
| 获取季 | `fetch_tv_season(str(series_id),season_number,lang='zh-CN')`。得到空季或无 `episodes`，季号 >0 才尝试偏移 M5；异常记 `TMDB auto season-merge failed for '{folder_levels}': {e}` 后返回 0。季号 0 仍可匹配非空季 | `tmdb.py:443-484,540-565` |
| 普通季取行 | `SELECT id, path, code FROM movies` 加 M2 完整 WHERE（**始终有库等值**），无排序/分页。用 `Path(path).stem` 提取集号，忽略 `code` 与库内 `episode_number`。先 `extract_episode_number`，失败再试基线七支正则的首个匹配组（括号紧邻标签、E/EP、分隔数字、第N集/話/话、开头数字、#/＃、No./No） | `tmdb.py:565-593`、`anime_naming.py:113-141` |
| 集号缺失 / 找不到 | 跳过此行；依季数组原顺序，`ep['episode_number'] == ep_num` 首个相等就用，字符串 `'2'` 不等于数字 2。普通季循环完即使零行也 commit，返回计数 | `tmdb.py:585-597,633-636` |
| 命中一集 | 先尝试取剧照，`md5(still_path.encode()).hexdigest()[:16]`。`fetch_tv_season` 已把图片转为完整 w300 URL；本地路径 `data/stills/<key>.jpg`，最大宽 300，q=75，缓存命中直接返回路径。失败的返回值为 None 或被吞掉的异常，两者都保留旧本地路径 | `tmdb.py:454-469,597-619`、`covers.py:119-153` |
| 普通逐集核心写入 | 见下列 SQL。图、标题、简介空值保留；本地剧照成功时写 **路径字符串**。`tmdb_id=int(series_id)`、`tmdb_type='tv'`、季和集直接覆盖（包含 0） | `tmdb.py:607-620` |
| 普通路径演职员 | 核心 UPDATE 后 `fetch_tv_episode(series_id,season_number,ep_num)` 使用默认语言。详情只要 cast/crew 任一真，两列一起 `json.dumps(x or [], ensure_ascii=False)`；缺的那一列写字面 `'[]'`。两列均空、详情为空或异常均保持两列原状；无论演职员成功与否，已匹配的行算一次。演员顺序来自 cast 再 guest_stars，按非空姓名首次去重，crew 沿源顺序 | `tmdb.py:487-537,621-636` |
| M5 偏移分支 | 必须有父目录；取同库父目录下非特殊集的 DISTINCT folder_levels，按字典排序后筛直接子目录，至少两个。按首串数字稳定排序，无数字视为 9999。只考虑数字小于请求季号的目录，把其中（包括后代）`tmdb_episode IS NOT NULL` 的普通**行数**累加；从首个有计数且可取季号的子树 `tmdb_season IS NOT NULL LIMIT 1` 选目标季，无 ORDER BY。未按 series_id 过滤 | `tmdb.py:660-732` |
| M5 写入 | 目标季或偏移缺失、获取目标季失败均返回 0。按当前目标子树逐行解析集号，`adjusted_ep=ep_num+cumulative_offset`，与目标季首个相同集号匹配，仍尝试剧照。核心 UPDATE 改用目标季与偏移后集号；**不取逐集演职员**；仅 `updated>0` 时提交 | `tmdb.py:732-809` |

普通与偏移共用的核心 SQL（`tmdb.py:608-619,786-797`）：

```sql
UPDATE movies SET tmdb_id=?, tmdb_type='tv', tmdb_season=?, tmdb_episode=?,
 episode_title=COALESCE(NULLIF(?, ''), episode_title),
 episode_overview=COALESCE(NULLIF(?, ''), episode_overview),
 episode_still=COALESCE(NULLIF(?, ''), episode_still),
 episode_still_local=COALESCE(NULLIF(?, ''), episode_still_local),
 updated_at=datetime('now') WHERE id=?
```

### M6 · 单片与目录传播

`metadata.apply_movie` 的 `movie_id` 是**代表行**。自动重刮与手动选 ID / 搜索后应用都读取 `SELECT * FROM movies WHERE id=?`，检查特殊集，取该行 `folder_levels,media_root` 并用 M1–M3 的 `replace=True` 写整个子树。单片操作会覆盖同目录另一片和嵌套目录。`affected` 可能大于 1；兄弟季仅有 M3 的额外远程图写入（`scanner.py:1023-1043,1111-1114,1152-1156,1202-1213,1234-1249,1277-1293`）。

自动递归目录重刮成功后，`_propagate_to_sibling_subfolders` 从首子目录按 `ORDER BY id LIMIT 1` 取非特殊集整行。随后取父目录下所有 DISTINCT 普通目录，排除首子目录**自身**，按 `folder_levels` 排序，可能包括更深目录。复制 `title,original_title,overview,release_date,cover_remote,fanart_local,tmdb_id,tmdb_type,scraper_source,source_id,bangumi_id,cast,crew,source`，缺的字段按 M1 的替换策略处理。`cast/crew` 是库中的 TEXT 或字符串 `'[]'`，再次 dumps 会加一层引号。每个目录各自提交，再按 `tmdb_type=='tv'`、真 `tmdb_id` 且推得季号时匹配集；单个目录失败记日志，继续其他目录（`scanner.py:1300-1366,1420-1435`）。

### M7 · 待审标志的写入和清除

放宽接受的附加条件为 `not _exact_match and _search_match_passed and not title_matches(title,search_name,code) and not title_matches(original_title,search_name,code)`。`scrape_for_library` 与自动 `rescrape_movie` 都在合并及可选逐集之后打标；精确成功没有反向清理分支。两种手动片入口不执行这段判断（`scanner.py:712-739,1126-1156,1234-1251,1277-1297`）。

按以下顺序构造一个对象，`json.dumps(...,ensure_ascii=False)` 写为 TEXT。`search_name,code` 是编排计算值；`matched_title,matched_original_title` 分别取 `data.get('title','')`、`data.get('original_title','')`，显式 None 得 JSON `null`；`scraper=sb`（当前步骤名）；`source_id=str(data.source_id or data.tmdb_id or '')`；`source=data.source or data.scraper_source or sb`。候选把 `source` 放在首位，M1 的影片列把 `scraper_source` 放在首位（`scanner.py:325-326,719-735,1133-1149`）。

```sql
UPDATE movies SET pending_review=1, review_candidates=? WHERE folder_levels=? AND media_root=?
```

Python 的 WHERE 只匹配精确目录，不递归、不筛角色，不更新 `updated_at`。存整数 1。显式审批按 id 将两列写 `0,NULL`；清队列做同样的 UPDATE，基线没有 WHERE，没有行数断言，两者各自 commit。扫描将影片标为特殊集的上游规范化也会清这两列，但属于扫描写入（`scanner.py:730-735,1144-1149`、`database.py:189-203,1503-1517`）。

### M8 · `none` 清理的列全集

Python 一条 UPDATE 后提交；以下即置值表。无根时先抛 `ValueError('media_root required')`。匹配 `media_root=? AND COALESCE(content_role,'main') != 'special'`。根不存在（非空但无匹配行）同样完成。不会删除影片、缓存文件、`scraper_cache`、`javdb_cache`、标签、观看记录，也不改变其他库（`scanner.py:982-1012`）。

| 写值 | 列 | 证据 |
|---|---|---|
| SQL NULL | `title, actress, release_date, duration, cover_local, cover_remote, fanart_local, javdb_url, javdb_score, javdb_likes, javdb_thumbnails, tmdb_id, tmdb_type, tmdb_season, tmdb_episode, scraper_source, source_id, bangumi_id, javdb_id, original_title, overview, scraper_raw, episode_title, episode_overview, episode_still, episode_still_local`（26 列） | `scanner.py:992-998` |
| TEXT `'[]'` | `"cast", crew` | `scanner.py:999` |
| UTC 当前时间 | `updated_at` | `scanner.py:1000-1004` |
| 保留 | M1 的六个扩展字段 `genre,keywords,studios,tagline,status,content_rating`；`pending_review,review_candidates` 及本地扫描列原样保留。提交后才移除内存中的取消标志与进度；helper 返回 None | `scanner.py:992-1012` |

## 4. D3c · 五条 storaged 写命令

所有者均为 `metadata`。目前五条命令均为 `implemented=false`。请求体 `{args,scope?,fence?}`，前四条 `Scoped`，`scope=library:<media_root>`，旧 fence 在任一写入前拒绝（409 `stale_fence`）。单片 `NoLease`，请求省略 `scope/fence`。以下是 D3c 可实现的 SQL 操作序列，SQLite `BEGIN IMMEDIATE` 短事务，失败回滚本命令；上游 HTTP、图片转换、文件检查均在事务外。依据 `03-contracts.md:148-171`、`rust/crates/storage-api/src/command.rs:240-248,343-362`；Python 参照分别见下表。

| 命令 / 输入 | 写列、条件与顺序 | 事务与结果 |
|---|---|---|
| `metadata.apply_scraped {folder_levels,media_root,fields,replace}` | 按 §3 M1 对 `fields` 的每列绑定和 SQL 赋值；M2 子树主 UPDATE → 对 M3 命中的季目录做父目录后代 `cover_remote,updated_at` UPDATE → `replace` 时同时清目标子树 `cover_local`。保留 `affected` 为第一句计数。证据 `scanner.py:302-436,439-477,500-501` | 一条 scoped 命令一个字段事务。DIFF-008 要求提交后由 metadata 发布 `metadata.applied`；artwork 消费后根据本次 URL/目标下载，成功另发 `artwork.set_cover_local`，失败按 §4.1 保留应有本地键；成功回写也须逐行验证有效期。兄弟季不收本次本地键。零行时 M3 仍可能有写入，不能用 `affected==0` 短路传播。证据 `scanner.py:436-501`、`09-diff-registry.md:18` |
| `metadata.match_episodes {media_root,folder_levels,episodes[]}` | M4/M5 核心九列与可选演职员均按具体影片 ID 写入；D3c 在事务内核验同库、普通角色和目标子树，E10 在事务外取详情、剧照并按 §4.2 的提交边界组织有序项。偏移分支只写核心列。依据 `tmdb.py:565-636,740-809` | 一条命令原子提交调用方交来的一个已确定前缀。成功读取全部匹配时可合并提交；准备中断时按 §4.2 交付已持久部分，再按原调用者处理错误。结果 `updated` 计核心匹配数。 |
| `metadata.mark_pending_review {folder_levels,media_root,review_json}` | 调用方按 M7 判断并保留候选 JSON TEXT 的字节序；只写 `pending_review=1,review_candidates=review_json`。条件为**同库精确目录**，Rust 按已批准 DIFF-019 另加 `COALESCE(content_role,'main') != 'special'`。证据 `scanner.py:719-735,1133-1149`、`09-diff-registry.md:29` | 独立 scoped 事务，排在字段合并及可选逐集之后；精确命中时不发本命令。显式审批和清队列走已有 `catalog.review.approve/clear`，同样跳过特殊集。证据 `scanner.py:690-739,1111-1156`、`database.py:1503-1517` |
| `metadata.clear_scraped {media_root}`（当前草案） | 两个入口都对同库非特殊集写 M8 的 26 个 NULL、两个 `'[]'` 和 `updated_at`，并使旧本地封面回写失效。显式清库保留 `pending_review,review_candidates`；保存设置切到 `none` 时额外写 `0,NULL`。两者保留六个扩展列。证据 `main.py:222-228,269-283`、`scanner.py:982-1012`、`contracts/diff-rules.yaml:1232-1242` | 切 `none` 时 E10 先等在飞任务退出，再发 scoped 清理，一次事务完成。显式清库即使当前设置已是 `none` 仍取显式入口语义。建议增加必填 `reason: explicit_clear \| scraper_disabled` 由入口选择，缺失或未知拒绝；现有草案只有根，区分输入需要 CCR（E10、D3c、契约负责人）。`artwork_delivery` 第 2、10 步分别记录两个真实路由函数的结果。 |
| `metadata.apply_movie {movie_id,fields,replace}` | 在同一事务中定位代表行并核对角色，按行自身的 `media_root,folder_levels` 复用 M1–M3 的**整套**写入；`replace` 参数控制模式，两条实际单片入口传 true。未命中/特殊集不得更新兄弟行。`affected` 仍为主 UPDATE 匹配数。证据 `scanner.py:1023-1043,1111-1113,1152-1156,1202-1213,1234-1249,1277-1293` | 一条无租约的字段事务；远程封面仍按 DIFF-008 在提交后处理。所属库缺失时按 §4.3 挂起该分支。E10 需要逐集/打标时随后以正确的库 scope 单独发送相应命令。不要在单片事务里拼进 HTTP、等待 artwork，或默认为 `UPDATE ... WHERE id=?`。证据 `scanner.py:477-501,1111-1149`、`03-contracts.md:165-171` |

D3c 比对时，以 Python 最终行作为基础，再应用 DIFF-008（字段先可见，图片最终相同）、DIFF-019（特殊集保持原待审两列）、DIFF-062（切 `none` 时清除普通行待审两列并阻止迟到写入）。待批准差异不能改变这一预期。空根 helper 的跨库行为要在 Python 金标中保留；**一个库的 scoped 命令不能写其他库**，空根调用不得映射为全库租约。若业务需要支持历史空根的请求，D3c/E10 须先就 DIFF-079 定稿。依据 `scanner.py:429-435,730-735,992-1008`、`03-contracts.md:154-157`、`09-diff-registry.md:18,29,80`。

### 4.1 自动封面回写的有效期（B3b 定义，B3c 引用）

DIFF-008 只容许字段与图片先后可见。所有投递完成后的 `cover_remote,cover_local` 仍须逐行等于 Python 串行执行 M3/M8 的结果；重放过期或重复事件应当零行写入。B3b 定义自动字段和事件何时失效；B3c 定义用户手动选封面、移除或替换与自动结果相遇时的优先级。两卡共用此处的失效条件。依据 `scanner.py:439-501,992-1004`、`03-contracts.md:169-172,194-207`、R-008。

- 字段事务确定**主 UPDATE 当时命中的每个影片 ID**、所属库、行身份和本次局部封面写入顺序。只有这些行取得下载结果的写资格。兄弟季远程传播只改 `cover_remote,updated_at`，既不取得本次本地键，也不使它先前自己的下载失效。消费时重新展开目录会纳入后来入库的影片。零主命中仍可传播远程图，此时本地回写集合为空。
- 每行在清库、无图替换、有图替换清键、手动操作按 B3c 规则接管、删除或身份变化时，应在相应写事务中使更早的结果失效。有图替换仍允许本次下载成功后写键。同一 URL 清掉再选回也是新操作。增量未给 URL 保留既有资格；较新的增量下载失败也应保留较早成功的键。两次增量都成功时取字段操作顺序中较新的成功结果。
- 下载和压图在事务外。D3c 在写 `cover_local` 的**同一事务**逐行检查身份、库、普通角色、最近清键/接管操作，以及最近已应用的成功写序；越过清键界限且比已应用成功更新的下载才能写，旧序号/重复投递均返回零行。顺序和资格须能跨重启恢复。比较 `cover_remote`、秒级 `updated_at` 或单靠库事件 FIFO 都无法区分上述操作。缓存文件可已存在，失效后的数据库键仍须保持原值。
- `artwork_delivery` 把同步 Python 设为终态对照。离线模型暂停本地键投递，分别在显式清库、无图替换后兄弟季又传播相同 URL、兄弟季换成另一张图、设置切到 `none` 后恢复并重复投递。前两种过期下载都不能恢复键；第三种 S1 最终远程图是 B、本地键仍是 S1 自己的 A。每次投递断言实际可写行数，另有一个父目录事件命中两行，重置其中一行后重放，只有另一行可写。排空后连同特殊集和另一已知库的同名目录一起比对。E10/E11/D3c 实现后须以真实消费者复跑同一调度，并检查幂等和重启。

当前 `metadata.applied` 只有库级 key，具体 data 尚无类型；`artwork.set_cover_local {scope,cover_local}` 也未表达是哪次自动操作。需要 CCR 让 E10、E11、D3c 传递并核验同一持久操作标识（可引用已记录的逐行目标）。标识须与字段提交绑定，可恢复未发布事件。具体存放位置和载荷由契约负责人确认。见 `03-contracts.md:165-172,194-207`、`rust/crates/contracts/src/events/mod.rs:155-161,511-516`。

### 4.2 逐集失败的持久化边界与 E10 → D3c 样例

`episode_prefix` 用良性旧季缓存、两集测试行和一份已录详情。普通季先处理 E01 核心列，详情缓存未命中，缓存 INSERT 提交了核心列；随后 E01 演职员尚在写连接。匹配下一行时季数组有一项缺集号，普通路径抛 `KeyError('episode_number')`。第二个只读连接只能看到 E01 的核心列，两列演职员仍是初值 `'[]'`，E02 全行保持原值。金标同时保存写连接在回滚前的两行和只读连接的两行。最后显式回滚只清理测试连接的未提交尾部。`episode_prefix_commit` 从另一个独立副本重复同一失败，调用方随后在共享连接写入一条无关缓存并提交。新的只读连接立即看到 E01 完整 cast/crew，E02 仍未变。影片 SELECT 无排序；“前缀”按实际遍历顺序，此样本观察到 E01 在前。见 `tmdb.py:443-449,487-496,529-536,565-573,595-635`、`database.py:72-92,1405-1440`。

E10 按实际处理顺序归集**核心写和演职员写两个阶段**，在冻结实现成功执行缓存 INSERT/DELETE 的位置推进已提交边界；缓存命中仅读，详情失败且未提交也不推进。正常结束交出全部操作。普通路径遇错先交付截至最后一次 commit 的有序前缀，再向调用者返回错误；若尚无 commit，独立读者应看到零变化。偏移路径只写核心列，未走逐集详情缓存，循环成功且有更新才 commit，内部异常由外层捕获、记日志并返回 0。不能用返回数 0 推断同连接无待提交操作。可选逐集失败不撤销此前目录事务。依据 `tmdb.py:549-563,607-636,773-808`、`scanner.py:698-710,1114-1124`。已提交前缀不可补偿回滚。

**跨卡 CCR 待定。** 保真方案由 E10 报告有序的核心写、credits 写及缓存提交边界；D3c 持有代表同一 Python 写连接生命周期的待提交尾部。后续任一等价的共享连接 commit（包括无关缓存写）须在其短事务中一次发布尾部，rollback 或连接关闭丢弃尾部。独立读者在此之前只见已提交前缀。同一逻辑连接须看到自己的尾部。延后阶段仍须核验原库与 fence，失效写不得重获权限。现有命令信封和插件接口未约定上述生命周期和跨所有者提交信号；该边界须等契约决定再实现。若产品选择一律丢弃尾部或对整批失败回滚，两份金标显示其最终可观察差异，需另获 DIFF。

以下为 `POST /cmd/metadata.match_episodes` 交接样例，使用现有 `CmdRequest` / `CmdResponse` 信封。逐项 `movie_id` 为整数；`core` 中 `tmdb_id,tmdb_season,tmdb_episode` 为整数，`tmdb_type` 由命令写 `'tv'`；四个文本/路径为字符串或 null，缺省按 null，用 M4 SQL 保旧。`core` 或 `credits` 至少一项存在，可在不同提交边界分别传同一 ID。缺少 `credits` 表示不写两列；一侧确实为空时传原始 TEXT `'[]'`。`cast_text,crew_text` 均必填并原样绑定，不做第二次编码。偏移和无详情均省略 `credits`。`updated` 对本段含核心写的行计数，后补 credits 不重复计数。按库核验各 ID 后在同一短事务写完该段。见 `03-contracts.md:150-157,166`、`rust/crates/storage-api/src/command.rs:353-362,581-592`。

```json
{"scope":"library:/media/b3b","fence":1,"args":{"media_root":"/media/b3b","folder_levels":"剧场/Season 1","episodes":[{"movie_id":17,"core":{"tmdb_id":1399,"tmdb_season":1,"tmdb_episode":1,"episode_title":"已提交","episode_overview":null,"episode_still":null,"episode_still_local":null},"credits":{"cast_text":"[{\"name\": \"甲\", \"character\": \"\", \"id\": null, \"person_id\": \"\", \"profile_path\": null}]","crew_text":"[]"}}]}}
```

```json
{"name":"metadata.match_episodes","result":{"updated":1},"rows":1,"fence":1}
```

普通电影走 `metadata.apply_scraped`，例如同一 `scope,fence` 下 `args={"folder_levels":"影片","media_root":"/media/b3b","replace":false,"fields":{"cast":[{"name":"甲","role":"","job":"","department":"","person_id":"","profile_path":"","source":"tmdb"}],"crew":[]}}`，D3c 用 M1 的 J 编码一次。代表集预取也走该命令，但 `fields.cast/crew` 携带 M1a 的逐集形态。冻结 TMDB 电影详情先保留了字符串化 ID，所以显式 null 的职员在两种投影中都可得到 `person_id:"None"`（`tmdb.py:235-244`、`scrapers/base.py:199-208`）。

**WIT 需要 CCR。** `staff` 仅有 `role` 和字符串 `person-id` 等，`episode` 与 `apply-fields` 都复用 `list<staff>`；不足以无损区分逐集原始 `id` 的 JSON 类型和缺键、显式 null、`character/job` 等细节。E10 不能从字符串猜回数值。建议插件返回逐集有序 credits 的原始 JSON TEXT，或提供能表达等价信息的类型；代表集预取与逐集应使用同一保真投影。批准前保留字节对照，见 `rust/plugins/wit/mediatree-scraper.wit:29-37,86-87,107-119`。

### 4.3 旧影片所属库与层级分别校验（R-079 待决）

`media_root` 可为 NULL 或空串。启动清理只删除空字符串记录，NULL 可继续存在；若启动清理后导入历史数据，空串也可能再次出现。单片入口从代表行取根，目录入口则校验请求根；两者的路径不同。`scope.json` 第 2 步只记录空串根 helper；首评 `45d5db4` 的 `B3b.review.md` §2.3 已记录手动单片读取 NULL 根旧行时作用域失守，以及有效根下 NULL 层级命中字面 `None/Part`。其他旧行入口依据源码推断。`folder_levels` 另按 M2 区分，不能由层级推断库归属。证据 `db/migrations.py:93,126`、`main.py:83,153-173,428-447`、`scanner.py:1024-1038,1203-1213`。

**DIFF-079 裁决前挂起缺少所属库的写分支。** 修正后的不变量是 Scoped 和 NoLease 都只可写确定归属的库。E10 和 D3c 在 `Scope::library` 归一化之前识别 NULL/空串，后者在 `apply_movie` 事务内复核代表行。拒绝时所有影片、图片键与待审状态保持原值，发布事件数、后继逐集/打标命令数均为零，不创建 `library:/` 租约。建议存储层 `400 invalid_arguments`、公共单片入口 `400` 并提示 `media_root required`，属于待批准产品返回；B3c 对齐后才能作为对外断言。依据 `rust/crates/storage-api/src/lease.rs:126-129,229-235`、`rust/crates/storage-api/src/error.rs:81,104-116`、`contracts/diff-rules.yaml` R-079。上述两种旧根仅以源码和现有记录核对，运行验证限于已知库的正常数据。

## 5. 边界、失败与提交可见性

- **SQL 与文件不是一个原子操作。** Python 共享一个 aiosqlite 连接；写信号量保护调用处。目录合并首先执行 SQL，然后拿封面，最后提交；缓存图片失败不会撤销已有 SQL。SQL 在封面 try 之外失败则继续向外抛，helper 无专门 rollback；库批次记录异常再试下一源，自动单片积累错误并返回原文。不能据 `async with _sqlite_write_semaphore` 推断数据库隔离。证据 `database.py:72-92`、`scanner.py:47,422-436,477-501,690-691,738-745,1164-1176`。
- **逐集匹配的一次调用不保证 Python 全批原子可见。** 核心行写完才取详情；`fetch_tv_episode` 的缓存写可能调用同连接的 `set_scraper_cache` 并 commit，连带提交前面的影片行。缓存为空时的 DELETE 也会提交。E10 在事务外取详情和图片，按 §4.2 标出最后一次持久提交，D3c 的写事务只消费这一段值。证据 `tmdb.py:519-536,607-635`、`database.py:72-92,1423-1440`、`03-contracts.md:150-152`。
- 逐集用**数据库路径的 stem**，不检查视频是否可读或仍挂载。剧照失败保留旧本地路径，即使远程图已经换掉；封面与剧照缓存目录不同时，`cover_local` 是键、`episode_still_local` 是路径。证据 `tmdb.py:565-594,597-620`、`covers.py:84-92,119-130`、`scanner.py:480-496`。
- 访问应用接口时的授权、参数默认值和其余错误见 B3a §2、B3c；§2 列出写入前后的相关文案。无逐集可匹配时返回整数 0；可选逐集失败不影响已经提交的影片元数据，自动单片与手动入口会吞掉该异常。证据 `tmdb.py:549-563,633-636`、`scanner.py:709-710,1120-1124,1244-1249,1700-1706`。

## 6. 可疑行为（待批准）

| 编号 | Python 实际行为 | 建议决策 | 分支样本 / 证据 |
|---|---|---|---|
| DIFF-072 | 单片重刮会改同目录其他片与子目录 | 将显式选片和选目录的写范围分别定稿 | `movie_review`；`scanner.py:1024-1035,1111-1113,422-427` |
| DIFF-073 | 下划线或百分号扩大 LIKE 子树 | 目录前缀作字面匹配 | `scope`；`scanner.py:422-435`、`tmdb.py:566-571` |
| DIFF-074 | 季封面跨兄弟季传播远程图，兄弟本地键仍旧；请求目录为空也可波及兄弟 | 确认跨季海报覆盖范围 | `artwork`；`scanner.py:436-460,462-496` |
| DIFF-075 | 兄弟目录传播二次编码演员表且清掉未携带的扩展列 | 传规范化演员表，明确可复制列 | `siblings`；`scanner.py:1330-1351,330-331,355-356,368-373` |
| DIFF-076 | `none` 遗留六个扩展字段 | 将六列纳入清除集合 | `clear`；`scanner.py:332-337,992-1001` |
| DIFF-077 | 增量换源可留下上个来源的 ID | 确认多源身份的保留规则 | `fields`；`scanner.py:319-328,390-398` |
| DIFF-078 | 精确重刮后仍显示先前的候选 | 精确成功时清除相应待审项 | `movie_review`；`scanner.py:1111-1149` |
| DIFF-079 | `media_root` 为空时跨库更新同名目录 | 明确拒绝无库的批写 | `scope` 历史记录和 §4.3 旧行不变量；`scanner.py:1024-1038,1203-1213` |

## 7. 金标使用

命令需在已安装后端依赖的 Python 3.11 环境下从仓库根执行。

```bash
TZ=UTC MT_NET_OFFLINE=1 python3.11 -I tools/golden/metadata_merge.py --out fixtures/golden/metadata_merge/
```

- 生成器默认逐字节复用并核验首轮已评审的 `scope.json`。其余每个 dataset 从 `fixtures/db/golden.db` 独立副本开始；实际影片 `movie_replay` 直接消费副本已有的《黑客帝国》。其余场景按 `insert_into_movies` 顺序增加输入行；`clear.side_table_setup` 再放入非空的观看进度、标签、Javdatabase 缓存。已有 4 条 scraper cache 也参与摘要。
- 对每个 `steps[]` 按顺序调用 `call(input)`。`fields_json` 是插入顺序敏感的输入字典原文；其余普通 JSON 对象按 key 排序输出。`movies_delta_by_path` 是**按 path 对齐的稀疏数据库导出**：从完整初始行前滚，列缺省即沿用前一步，`null` 是实际 SQL NULL，JSON TEXT 保持原字节。行集合必须保持，验证时比较完整行集；不要只遍历变化的路径。`sqlite_now_utc` 是该步 SQLite `datetime('now')` 的固定返回值，每一步刻意不同，能验证空合并也更新时间。`$DATA/` 只替代临时剧照路径前缀。
- `fields` 覆盖新/旧/无字段、数值零、错形字符串、JSON 嵌套顺序；`scope` 覆盖跨库/LIKE；`artwork` 覆盖下载、缓存、失败和零行传播；`episodes` 用季、三集详情及图片真实回放；`episode_edges` 提供规范化季/详情输入，覆盖空字段、部分 credits、缺季、重复集号及类型不一致；`episode_offset` 因第九季缺录触发偏移、再用已录第一季。`siblings` 固定递归复制的读写边界。
- `movie_review` 与 `library_review` 只在数据源已经返回 legacy 结果的交接点注入输入，仍运行真实编排、SQL、待审和集匹配。`library_review` 还回放代表集详情、季详情、剧照和逐集详情。`movie_replay` 走真实详情和海报。`episode_edges` 的两步在 `normalized_inputs_by_step` 分别明示上游规范化值和 null。`clear` 记录四张旁表的前后摘要。涉及 DIFF-019/062 的数据集包含 `approved_rust_expectations`，原始 delta 始终来自 Python。
- `hits` / `misses` 逐步输出。5 次预期 miss 为人工选择的未录海报 URL 三次及 TMDB 第九季两次（偏移成功与孤立目录各一次）。它们表示录带中没有响应；不能据此判断真实服务的响应。原生连接被禁，所有 httpx 请求使用内存回放。运行前验证 `backend/app` 和冻结 commit 一致。
- `MANIFEST.json` 记录基线、生成命令、生成器/回放器、数据库、tape 和实际命中响应的 sha256，以及各 dataset 的 sha256。目录哈希包含 MANIFEST 自身，取实际落盘 `{文件名: sha256}` 以 UTF-8、排序键、两格缩进、结尾 LF 编码后的 SHA-256。复评命令、系统禁网双跑、目录哈希及逐项结果见 `lanes/B/B3b.md` §4；首轮输出见同卡 §2。
