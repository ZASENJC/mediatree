# Spec B3c · 手动刮削、应用候选与封面写入

- 规格探索者 B3c。Python 基线 `7975fff6be395f3505728a189ac67b1c86ff1b74`，工作树起点 `bedb64a`。
- 使用者为 E10b（选片与应用）、E11（图片与 HTTP 响应）、D3d（三条存储命令）。已按初评 `8bb256f` §4 修订，R1-01 依复评 `e8b643e:docs/rust-refactor/lanes/B/B3c.review.md` §6.4 补验，待原评审复核。下文“初评”均指 `8bb256f` 版评审。
- 金标由 `tools/golden/metadata_manual.py` 生成于 `fixtures/golden/metadata_manual/`。卡级文件 `lanes/B/B3c.md` 给出规则映射与复跑证据。

## 1. 范围

下文 Python 短路径以 `backend/app/` 为根。八条查询或刮削路由归 metadata，三条图片写路由归 artwork。各路由的 Python 函数、请求字段、响应和异常见 §2；§4 把 HTTP 返回、原始数据库列、磁盘路径分别列出。模块归属见 `docs/rust-refactor/02-architecture.md:51-53`、`contracts/routes.yaml:581-753`、`contracts/routes.yaml:864-904`。

| 交接点 | 依据 |
|---|---|
| B3a 定义库级回退链、放行与缓存，B3c §2.2 定义 M2/M4 何时采用该链、显式源或 `none` 库特例。M5 的搜索扇出见 B3a §3.1.4 | `specs/metadata-orchestration.md` Q1–Q3、§3.1.3–4，`scanner.py:198-232,1045,1253-1261,1580-1588` |
| B3b 负责 `_apply_scraped_data` 的字段合并、逐集匹配、季海报传播及自动封面回写资格（§4.1）。B3c 定义手动接管的优先级。下文 B3b 引用固定为 `ebd1598:docs/rust-refactor/specs/metadata-merge.md`（`claude/rr-b3b-merge-8e7696`），跨卡决议边界见 §6 | B3b M1–M6、§4、§6，`scanner.py:302,422-501,1111-1124,1234-1249,1691-1706` |
| B2 的本地图片发现见 `specs/scan.md:629-656`。手动上传和 URL 缓存另有独立路径 | `services/folders.py:41-63`、`covers.py:84-116`、`main.py:700-734` |

### 前端实际使用

| 用户动作 | 发出和读取的字段 | 当前工作树证据 |
|---|---|---|
| 单片重新刮削、手动选中候选 | 自动重刮 POST 无 body。选候选发送 `title` 作 `query`、`source_id`、`media_type`，优先 `result.scraper`；单片候选与文件夹应用对源名的要求不同（§2.2、§2.6） | `frontend/features/folder/MovieCard.tsx:140,156,177`，`frontend/sdk/api/endpoints.ts:337-338,403-408` |
| 文件夹重刮、搜索及应用 | `folder` 为相对层级，`media_root` 单传；先读 `results`，交给背景图查询，再用 `source_id,source,media_type` 应用。成功时检查 `ok` 并显示 `title`。SDK 也导出按关键词直接重刮文件夹的方法 | `frontend/features/home/Home.tsx:469,505-518,532-541`、`frontend/features/home/homeApi.ts:130-164`、`frontend/sdk/api/endpoints.ts:340-373` |
| 选图或上传 | 候选消费 `covers[].url/source`；字符串发 JSON `{url}`，文件以 multipart `file` 提交；文件夹则发 `{folder,media_root,url}`。客户端声明的候选字段只是服务端字段的子集 | `frontend/features/folder/MovieCard.tsx:196-228`、`frontend/features/detail/Detail.tsx:456`、`frontend/features/home/Home.tsx:576-598,1015,1074`、`frontend/sdk/api/endpoints.ts:375-387,410-429`、`frontend/sdk/api/types.ts:27-37` |

## 2. 对外接口

### 共用规则

| 编号 | 请求条件与处理 | 证据 |
|---|---|---|
| H1 | 全部要求 app 鉴权，Basic 或已签名会话；未授权为 `401 {"detail":"Unauthorized"}`。无业务 query 参数。`{id}` 即 `movie_id: int`，无法解析的路径参数由 FastAPI 返回 422 校验数组。下列业务错误除特别注明外均为 `{"detail":"原文"}` | `security.py:18-51,105-119`，`main.py:428-437,637-638,686-687`，`contracts/routes.yaml:581-599,864-904` |
| H2 | 标明 JSON 的路由签名为必填 `data: dict`。缺整个对象、顶层 null 或非对象按框架返回 422；未知属性不参与业务。表中字段类型描述正常客户端输入；Python 用 `dict.get` 和真值测试，缺键才使用默认值，显式 null 不自动套用默认值。非空白去除并非通用校验，不能把全部字段改成必填字符串。框架校验错误为 `detail` 数组，含 `loc/type/msg/input` 等字段 | `main.py:436-446,452-462,468-481,486-520,526-532,537-564`，`docs/rust-refactor/03-contracts.md:12-25` |
| H3 | M3/M4/M6/A2 先验所列必需业务字段，A3 按 `folder → media_root → url` 校验。验 `media_root` 时，缺或假值 → 400 `media_root required`，有已知库且找不到对应根 → 404 `media_root not found`，库已禁用 → 400 `media_root disabled`。先按配置根、解析路径与 samefile 规范化；已知列表为空时允许回退到输入。搜索仅在 `media_root` 为真时验根，单片路由按 id 查库 | `main.py:153-173,456-460,473-478,492-499,515-518,542-545,558-561`，`config.py:114-156` |
| H4 | 重刮单片/文件夹（自动、手动）和应用候选这五个入口默认 bypass。继承的上下文跳过刮削数据缓存读取与 single-flight，成功结果仍可写入缓存。搜索、搜索背景图、备选封面使用正常数据源策略。图片文件是否已存在独立判断，刮削 bypass 时仍可复用磁盘 JPEG | `scanner.py:1015-1018,1185-1197,1369-1372,1468,1500,1547-1557,1655-1666`、`scraper_cache_policy.py:8-21`、`database.py:1405-1409,1430-1440`、`scrapers/base.py:161-162`、`tmdb.py:815-827`、`covers.py:84-92` |

鉴权通过后，框架解析请求并校验路径、正文或表单参数，随后才进入路由检查业务字段、查影片或检查库。`422 application/json` 的正文是 `{"detail":[…]}`。下表列出初评 §2.3 冻结响应数组中的唯一元素，`loc` 的末项和 JSON 解码说明随具体输入而变。A1 的表单声明见 `main.py:686-694`，必填对象声明见 `main.py:436-437,468-469,526-527`。

| 请求条件 | `detail[0]` |
|---|---|
| 必填 JSON 正文缺失 | `{"type":"missing","loc":["body"],"msg":"Field required","input":null}` |
| 正文为 `[]`，路由要求对象 | `{"type":"dict_type","loc":["body"],"msg":"Input should be a valid dictionary","input":[]}` |
| 正文只有一个左花括号，JSON 解析失败 | `{"type":"json_invalid","loc":["body",1],"msg":"JSON decode error","input":{},"ctx":{"error":"Expecting property name enclosed in double quotes"}}` |
| `{movie_id}` 为 `bad` | `{"type":"int_parsing","loc":["path","movie_id"],"msg":"Input should be a valid integer, unable to parse string as an integer","input":"bad"}` |
| A1 的 multipart `data` 是字符串 `"{}"`，即使影片不存在 | `{"type":"dict_type","loc":["body","data"],"msg":"Input should be a valid dictionary","input":"{}"}` |

未捕获异常在冻结服务上返回 **500**，`Content-Type: text/plain; charset=utf-8`，完整正文为 `Internal Server Error`。初评 §2.3 观察到 M5 的真值非字符串 `scraper`、M7 的非对象结果项、A1 带文件名但无法解码的图片均是此响应。`03-contracts.md:22` 写为 JSON `{"detail":"Internal Server Error"}`。契约负责人需对齐此处冲突，改动对外响应须先登记并批准行为差异，公共契约改动另走 CCR。验收按实际媒体类型保存 `json` 或原文 `text`（§7）。证据 `scanner.py:187-195,1468-1469,1503-1507`、`main.py:477-481,526-532,700-723`。

### 2.1 M1 · POST `/api/movies/{id}/rescrape`

无 body。按 id 取行后依次检查：缺行 → 400 `Movie not found`，特殊集 → 400 `Special content does not support scraping`，目录无末级名称 → 400 `No folder name`，库刮削器为 `none` → 400 `Scraper not configured for this library`。库设置缺行时取 `auto`，以 `build_configured_rescrape_chain` 构造链；该入口没有 H3 的 disabled 检查。放行后用该片的目录及库调用 `_apply_scraped_data(..., replace=True)`；200 `{ok:true,source:str,title:str,affected:int}`。`source` 是命中步骤名，`affected` 是目录写入返回的行数，可能大于 1。详见 `main.py:428-433`、`scanner.py:1023-1055,1082-1115,1152-1156`。

整链失败 → 400 `All scrapers failed: {failure_text}`。各步骤按顺序记录 `{sb}: no result`、`{sb}: title mismatch '{title}'` 或 `{sb}: {exception}`，以 `; ` 连接，空链用 `no handlers tried`。路由取错误字段的缺省值为 `Scrape failed`。季号与复核标记见 §3。证据 `scanner.py:1097-1113,1156-1176`、`main.py:431-432`。

### 2.2 M2 · POST `/api/movies/{id}/manual-scrape`

JSON `{query?:str="",source_id?:str="",media_type?:str="movie",scraper?:str=null}`。先判断 `query`、`source_id` 是否至少一个为真，否则 400 `query or source_id required`；再查 id，缺片、特殊集的 400 与 M1 相同。对 `javdatabase` 要求该库已启用且配置为此源，否则 400 `Javdatabase is only available for libraries using the javdatabase scraper`。证据 `main.py:436-446`、`scanner.py:235-242,1202-1220`。

| 条件 | 结果 | 证据 |
|---|---|---|
| `source_id` 和原始 `scraper` 同为真 | 直接取详情。规范化后的 `tmdb_movie/tmdb_tv` 分别强制 `movie/tv`，合集强制 `collection`，Bangumi 强制 `tv`，Javdatabase 强制 `movie`，已启用的第三方插件透传 `media_type`。无详情分支或缺标题 → 400 `Failed to fetch detail from {preferred_scraper}`，插值是原始输入。给 `scraper="auto",source_id="603"` 即使同时给有效 `query` 也返回 `{"detail":"Failed to fetch detail from auto"}`。此分支取到详情后发生的字段写异常可向外抛出 | `scanner.py:1215-1251,272-297`、初评 §2.3 |
| 否则 | 走下表的关键词链。仅给 `source_id`、未给 `scraper` 也进入此分支，传入缺省 `query=""`。缺标题跳过，首个有标题且应用成功的步骤结束搜索，不做 M1 标题匹配。循环中的异常继续下一步，全失败 → 400 `All scrapers failed` | `scanner.py:1253-1297`、`main.py:438-444` |
| 成功 | 两个分支都以 `replace=True` 应用至该电影目录，返回 200 `{ok:true,source:str,title:str}`；详情返回规范化源，关键词返回命中步骤名。路由兜底 400 `Scrape failed` | `scanner.py:1234-1251,1277-1297`、`main.py:444-447` |

**M2/M4 共用的关键词链选择。** `preferred_scraper` 是原请求值，`preferred` 是 `normalize_scraper_name` 的结果。原值为假时以 `auto` 规范化；`tmdb` 映射为 `tmdb_movie`，其他名称先去首尾空白并转小写，不可用的名字可规范化成当前默认源（通常为 `auto`）。是否有显式输入仍按原值的 Python 真值判断，因此非空未知名可能选中默认单源。规范化结果为 `javdatabase` 时先验该库已启用且配置了此源。证据 `scanner.py:187-195,235-242,1215-1220,1575-1588`、`scraper_plugins.py:126-141,323-334,434-440`。

| 依次判断 | 关键词链 |
|---|---|
| 原值为真，且 `preferred` 属于 `tmdb_movie,tmdb_tv,tmdb_collection,bangumi,javdatabase,auto` 或是已启用的第三方插件 | 只走 `[preferred]`。例如显式 `bangumi` 不追加标题搜索，显式 `tmdb_collection` 可单独执行 |
| 其余情况读 `get_library_settings(media_root)`，配置值为 `none` | 固定 `[tmdb_movie,bangumi]`。此规则也覆盖原值为假、规范化成 `auto` 的情况 |
| 其余库设置（缺行或缺 `scraper` 取 `auto`） | 走 `build_fallback_chain(scraper)`。`auto` 只走 `[auto]`，`tmdb_collection` 为空链；`bangumi` 起步，TMDB TV/movie 可用时依次追加 `tmdb_tv_search`、`tmdb_movie_search`。其余链见 B3a Q1 |

证据 `scanner.py:198-221,1253-1261,1580-1588`。用 `none` 库、有效普通影片及关键词 `The Matrix` 作对照：M1 返回 400 `Scraper not configured for this library`；M2 与 M4 省略 `scraper` 时，录制的 TMDB 电影命中，两者均为 200 `{"ok":true,"source":"tmdb_movie","title":"黑客帝国"}`。M2 显式 `auto` 加 ID 的 400 则在进入本表前返回。初评 §2.3，复评对应 `manual_chain`。

M2 的 `candidate_names` 为 `[query,movie.title or "",code]`。两个 `*_search` 步骤先以这些别名调用 `clean_search_title`，再把清理标题、原 query、code、固定 `tv/movie` 类型传给 `tmdb_title_search`。其他步骤调用 `get_scraper(sb).full_scrape(query,code=code,candidate_names=…,movie=movie)`，传完整的原影片行。M4 的参数见 §2.4。证据 `scanner.py:1263-1277`。

### 2.3 M3 · POST `/api/rescrape-folder`

JSON `{folder:str,media_root:str}`，先验 `folder` 真值，失败 400 `folder required`，然后 H3。成功 200 `{ok:true,rescraped:int,total:int,source:str,title:str}`。按 §3 的代表项规则重刮；找不到非特殊集影片 → 400 `No movies found in folder`，代表项失败透传 M1 的错误，路由兜底 `Scrape failed`。证据 `main.py:452-463`、`scanner.py:1377-1413,1420-1435,1437-1465`。

### 2.4 M4 · POST `/api/rescrape-folder-manual`

JSON `{folder:str,media_root:str,query:str,scraper?:str=""}`。`folder` 或 `query` 为假 → 400 `folder and query required`，再验 H3、Javdatabase 门禁，按 §2.2 选择关键词链。取第一条非特殊集的 `code or ""`，优先本层，再按目录名、id；缺代表项 → 400 `No movies found in folder`。季文件夹有父名时以父名为 `search_name`，否则沿用 `folder_name`。证据 `main.py:486-502`、`scanner.py:1562-1602`。

| M4 步骤 | 传入值 |
|---|---|
| `tmdb_tv_search` / `tmdb_movie_search` | 以 `[folder_name,search_name,query,code or ""]` 清理标题，调用 `tmdb_title_search(clean_title,query,code or query,"tv"/"movie")` |
| `javdatabase` | 按同一代表项查询再取 `local_metadata`，调用 `full_scrape(query,code=code or query,movie=movie_meta)`；取到行时 `movie_meta` 只含 `local_metadata`，否则为 `{}` |
| 其余步骤 | 调 `full_scrape(query,code=code or query,candidate_names=[folder_name,search_name,query,code or ""],movie={})`。别名末项保留原 code 的空串 |

有 title 就用请求目录应用，返回 200 `{ok:true,source:str,title:str}`，`source` 为实际步骤名（含 `*_search`）。错误继续下一步，全失败 400 `All scrapers failed`，路由兜底 `Scrape failed`。无 `affected`，季 0 行为见 §3。证据 `scanner.py:1604-1645`、`main.py:499-502`。

### 2.5 M5 · POST `/api/search-scrape`

JSON `{query:str,scraper?:str="tmdb_movie",media_root?:str=""}`。`query` 为假 → 400 `query required`，可选库见 H3。`scraper` 缺键取 `tmdb_movie`，显式 null 按 `normalize_scraper_name` 处理 `auto`。显式 Javdatabase 无库许可时返回 M2 同一英文原文，auto 扇出则跳过此源；其他冒出的 `ValueError` 转成 400 `str(exc)`。调用数据源的方法本身捕获异常、记日志并返回空列表。正常（包括无结果）为 200 `{results:[...]}`；单源传 `limit=10`，auto 按 B3a 顺序拼接，保留各源次序，无全局截断、分页或去重。证据 `main.py:468-481`、`scanner.py:235-263,1468-1497`。

每项固定提供 `source,source_id,media_type,title,original_title,year,poster_url,backdrop_url,overview,score,scraper`。`media_type/original_title/overview` 的假值转 `""`，`year` 为 `str(year or "")`，`source/source_id/title` 是字符串；两个图片 URL 为字符串或 null，`score` 为数值或 null，`scraper` 是实际查询的刮削器名。`source` 是数据源标签，两者都要保留。证据 `scrapers/base.py:10-22`、`scrapers/utils.py:26-38`、`scanner.py:266-269`。

### 2.6 M6 · POST `/api/apply-folder-scrape`

JSON `{folder:str,media_root:str,source_id:str,source?:str="tmdb",media_type?:str="movie"}`。路由先作 `source_id=str(data.get("source_id",""))`，所以数字 `0` 得 `"0"`，显式 null 得 `"None"`；缺键为 `""`。随后 folder 或转换结果为假 → 400 `folder and source_id required`，再验 H3。按源精确取详情：`tmdb` 透传类型、`tmdb_collection/bangumi/javdatabase` 各自强制 `collection/tv/movie`；已启用插件透传类型。Javdatabase 拒绝时同 M2；未知源、没有详情或 title → 400 `Failed to fetch detail from {source}`。路由缺省错误 `Apply failed`。证据 `main.py:507-521`、`scanner.py:1671-1689`。

成功调用 `_apply_scraped_data(..., replace=True)` 后返回 200 `{ok:true,source:str,title:str,affected:int}`，回显请求 `source`。没有预先检查目录存在；详情有效但没有匹配行时可以 `affected:0`。这个数取自主 UPDATE；若是带远程海报的季目录，B3b 还有单独的父目录后代海报更新，即使 `affected:0` 也可能改变兄弟季的 `cover_remote/updated_at`。证据 `scanner.py:1691-1706,422-451`。

### 2.7 M7 · POST `/api/search-backdrops`

JSON `{results?:array=[]}`，缺省、空数组或其他假值直接 200 `{"backdrops":[]}`。逐条提取 `source_id/source`（各默认 `""`）与 `media_type`（默认 `movie`），跳过假 id，按字符串 `source:media_type:source_id` 首次出现的顺序去重。正常返回 200 `{backdrops:[{source_id,source,media_type,backdrop_url,poster_url}]}`。取详情规则见 `scanner.py:1512-1521`，仅 tmdb、合集、Bangumi 或已启用插件分支；未知源同样保留一项，无详情时 `backdrop_url:null`；有效详情缺少背景图时，详情转换会给出 `backdrop_url:""`。`poster_url` 取自输入项（可空）。详情转换见 `scrapers/utils.py:79`。非空 `results` 没有逐项 schema，非对象项可能产生未捕获异常及 500 `Internal Server Error`。证据 `main.py:526-532`、`scanner.py:1500-1524`。

### 2.8 M8 · GET `/api/movies/{id}/alternative-covers`

无 body。M8 读取 `get_movie_detail(movie_id)` 返回的 `tmdb_id,tmdb_type,cover_remote`。按 id 查不到行 → 404 `Not Found`。该详情投影先装饰特殊集，将 `code` 改为文件显示用标题，清空 `tmdb_id/tmdb_type`，保留行上的 `cover_remote`。随后装饰本地剧集、标签等字段，再以此时的非空 `code` 读取 `javdb_cache.data`。其中 `cover_remote` 仅在详情当前为假值且缓存值非 null 时补入，已有真值优先；此读操作不回写 `movies`。证据 `database.py:420-465,468-485,1056-1089,1091-1103,1121-1123`、`main.py:642-652,678-681`。

成功 200 `{covers:[...]}`，无候选为 `[]`。投影后的 `tmdb_id/tmdb_type` 同为真才调 `fetch_tmdb_images(int(tmdb_id),tmdb_type)`；helper 对无凭据或非 `movie/tv` 类型返回 None，可复用正常的图片列表缓存。poster 排在前，语言按 `zh,en,ja,ko,其他`，同优先级按 `vote_count or 0` 降序并保持原次序。每项 `{url,source:"tmdb_poster",width,height,language,vote_count}`；随后依输入次序附前五张 backdrop `{url,source:"tmdb_backdrop",width,height}`。最后附非空的详情封面 `{url,source:"current"}`，即使重复也保留。海报四个附加字段和背景图的两个尺寸均可空；排序用的 0 不替换响应中的 null。证据 `main.py:646-681`、`tmdb.py:815-854`。

`detail_projection` 比较完整 `covers` 和上游命中数。普通片无 TMDB 身份、行封面为 NULL、同 code 缓存有图时，唯一项是缓存 URL 的 `current`。特殊集即便原始行存有 TMDB 身份，也只返回其已有封面的 `current`（无可用封面则 `[]`）。这两种输入对 TMDB images 的请求数都应为零。初评 §2.3 的 `cache-only-current` 与 `special-stored-tmdb` 记录了对应响应。

### 2.9 A1 · POST `/api/movies/{id}/cover`

框架先绑定路径与表单字段（422 见 §2 共用规则）。绑定成功后查 id，缺行 → 404 `Not Found`。冻结签名 `data:dict=None,file:UploadFile=File(None)` 令 FastAPI 按表单绑定，真实 HTTP JSON `{url}` 在有效 id 上得到 400 `No cover source provided`。上传分支要求 `file` 且 `filename` 真；命名文件的内容无法解码时返回上述纯文本 500。成功 200 `{ok:true,cover_local:<16位键>}`。批准的 DIFF-049 要求 Rust 根据 Content-Type 接受 JSON；其成功响应按 Python 函数的 URL 分支，为 `{ok:true,cover_local:<缓存文件路径或null>,cover_remote:<输入URL>}`。两分支写值见 §4。证据 `main.py:686-736`、`contracts/routes.yaml:884-904`、`09-diff-registry.md:61`。

### 2.10 A2 · POST `/api/folder/cover`

JSON `{folder:str,media_root:str,url:str}`，先验 `folder` 和 `url`，否则 400 `folder and url required`，然后 H3。函数返回错误时 HTTP 400 `str(e)`，路由缺省 `Cover change failed`。成功 200 `{"ok":true}`，零行更新也成功；下载返回 None 也会继续更新（§4）。证据 `main.py:553-564`、`scanner.py:1709-1730`。

### 2.11 A3 · POST `/api/folder/backdrop`

JSON `{folder:str,media_root:str,url:str}`，先验 `folder`，否则 400 `folder required`，其次 H3，最后验 `url`，为假时 400 `No URL provided`。路由缺省 `Failed`。直接存入 URL，零行更新仍为 200 `{"ok":true}`，数据库执行异常向上抛。证据 `main.py:537-548`、`scanner.py:1527-1538`。

## 3. 内部逻辑与写入范围

| 编号 | 调用次序、范围和边界 | 证据 |
|---|---|---|
| S1 | M1/M2 通过 `SELECT * FROM movies WHERE id=?` 取片。M1 构造候选名时按 clean_title、目录末段、父目录末段、文件 stem、原 title、display_title、code、search_name 排列；季目录优先以父名搜索。成功提交的单位为 `folder_levels,media_root`，其非特殊集后代也可能更新。旧行的 `media_root` 若为空，调用沿用 B3b 无根分支，省略库条件，同名目录可能跨库更新（`db/migrations.py:22`、`scanner.py:429-436`）。M2 不做 M1 的空目录名检查 | `scanner.py:1023-1063,1063-1072,1111-1115,1202-1218,1234-1236,1277-1281,422-436` |
| S2 | 自动重刮触发 B3a 的宽松接受时，在应用后单独将 `pending_review=1,review_candidates=?` 写到同层同库，提交；不把子目录带入该条 UPDATE。字段和判断见 B3a Q2，已批准 DIFF-019 见登记表。手动选择不执行这一打标步骤 | `scanner.py:1126-1156,1249-1251,1293-1297,1642-1645,1705-1706`、`09-diff-registry.md:29` |
| S3 | M3 先统计本层非特殊集。非零时按 id 最小的片调用 M1，`total` 仅为本层计数，`rescraped=int(affected or total)` 可包含更深的行。仅在本层无片时数后代，按 `(folder_levels,id)` 取第一个代表项。成功后以代表目录最小 id 行为源，从同库其他后代 `SELECT DISTINCT folder_levels ... ORDER BY folder_levels`，逐目录传播。某个目录抛异常只记日志，最终 `rescraped=total=事先统计的后代片数` | `scanner.py:1305-1326,1330-1366,1381-1413,1420-1465` |
| S4 | M1/M2 在返回数据标记为 TMDB TV 且有 id 时推断季号（传入影片现有季号），`is not None` 包括 0。M4 用返回的来源、类型、id，M6 用请求的 `source=="tmdb",media_type=="tv"` 加返回 id，二者均以 `if season_num` 跳过 0。匹配异常不改变成功响应。写入用 `_sqlite_write_semaphore`，字段应用与逐集匹配分两次持锁。没有端点级取消检查或跨整批原子事务 | `scanner.py:1111-1124,1234-1249,1279-1295,1631-1644,1691-1706`、`title_match.py:446-464` |
| S5 | M5/M7/M8 可更新数据源自己的缓存，路由本身不改 `movies`。所有手动刮削走已有 `_apply_scraped_data`，数据库直接存储的 JSON TEXT、NULL 与空串遵从 B3b；`affected` 取主 UPDATE 的 `rowcount`。缓存过期策略见 B3a Q3，网关给搜索路由的超时预算为 120000 ms | `database.py:1405-1440`、`tmdb.py:822-847`、`scanner.py:422-437,1468-1524`、`contracts/routes.yaml:643-648` |

M3 的兄弟目录传播会重新从数据库的代表行组装输入，字段只有 `title,original_title,overview,release_date,cover_remote,fanart_local,tmdb_id,tmdb_type,scraper_source,source_id,bangumi_id,cast,crew,source`。`cast/crew` 沿用存储值，空时传字符串 `"[]"`，`source` 优先用 `scraper_source`，随后每目录一次 `replace=True`。若传播数据 `tmdb_type=='tv'` 且有 `tmdb_id`，每个目录按自己的名称和路径推季，`season_num is not None` 时再持锁匹配该目录逐集（包括第 0 季）。任一目录应用或匹配抛异常，记警告后继续，已提交的写入保留。`recursive_failure` 对照代表项成功、一个兄弟目录在字段写入前受控失败的情形。HTTP 的 `rescraped/total` 均应取事前 `sub_total`，同时按 path 核对成功目录的变化与失败目录保留的旧字段。字段逐列转换见 B3b M1、M6；冻结依据 `scanner.py:1305-1316,1330-1366,1420-1435`。

### 3.1 代表项的读取依据

M1/M2 的影片查询与 H3 的库查询分别是 `SELECT * FROM movies WHERE id=?` 与 `SELECT * FROM library_settings WHERE media_root=?`；后者无行时返回 None，有行时先规范化刮削器名。M3 的精确分支先执行 `SELECT COUNT(*) AS total FROM movies WHERE folder_levels=? AND media_root=? AND COALESCE(content_role, 'main') != 'special'`，再用同一条件执行 `SELECT id ... ORDER BY id LIMIT 1`。递归分支两次查询条件都是 `folder_levels LIKE ? || '/%' AND media_root=? AND COALESCE(content_role, 'main') != 'special'`，代表项 `SELECT id, folder_levels ... ORDER BY folder_levels, id LIMIT 1`。来源 `scanner.py:1023-1027,1202-1206,1382-1409,1437-1443`、`database.py:1278-1288`。

M4 的查询如下，两次 `folder_levels=?` 均绑定原请求目录，LIKE 参数为目录后接 `/%`。只有 Javdatabase 分支用相同查询再取 `local_metadata` 列。来源 `scanner.py:1590-1602,1615-1626`。

```sql
SELECT code FROM movies
WHERE media_root=? AND (folder_levels=? OR folder_levels LIKE ?)
  AND COALESCE(content_role, 'main') != 'special'
ORDER BY CASE WHEN folder_levels=? THEN 0 ELSE 1 END, folder_levels, id
LIMIT 1
```

## 4. 给 D3d 的三条 artwork 写命令

三条命令均登记为 `artwork / NoLease / implemented=false`。`CmdRequest.args` 承载业务值，如影片、目录、库与封面目标。`03-contracts.md:171` 所称的业务 `scope` 与命令信封的租约字段含义不同：这三条命令的信封均省略 `scope` 和 `fence`，提供其中任一会得到 `UnexpectedFence`。HTTP 或事件消费者负责图片 I/O，storaged 在短 `BEGIN IMMEDIATE` 事务内核实目标并提交写入。证据 `rust/crates/storage-api/src/command.rs:134-139,247-249,341-374,418-426`、`03-contracts.md:148-157,169-172`。

**跨模块 CCR 待定。** 现有 `metadata.applied` v1 的 `data` 接受对象，`artwork.set_cover_local` 的登记也没有约定持久操作标识。E10、E11、D3c/D3d 需要共同契约将操作标识、逐行目标与字段提交绑定，并能在重启后恢复未投递任务和最近成功写序。载荷与存放位置由契约负责人定稿。三条 artwork 命令沿用 `NoLease`。依据 `ebd1598:docs/rust-refactor/specs/metadata-merge.md:161`、`03-contracts.md:165-172,194-207`、`contracts/events.schema.json:5-16,25-43,55-65`。

### 4.1 W1 · `artwork.set_cover_local`

| 用途与必要入参 | 文件完成后执行的 `UPDATE movies` | 提交、失败及返回 | 证据 |
|---|---|---|---|
| 单片上传：`movie_id`，原文件字节散列的 `key` | `SET cover_local=?, cover_remote=NULL, updated_at=datetime('now') WHERE id=?`，绑定 `(key,movie_id)` | 先写 JPEG，后更新并 commit，最后清理临时文件；回传键。只改本 id，包括显式选中的特殊集 | `main.py:692-723` |
| 单片 URL（DIFF-049）：`movie_id,url,cached_path`；下载失败 `cached_path=None` | `SET cover_remote=?, cover_local=?, updated_at=datetime('now') WHERE id=?`，绑定 `(url,cached_path or "",movie_id)` | 下载返回路径（含文件名），DB 写路径，响应回同一路径。下载失败 DB 写空串，响应 `cover_local:null`，仍回 `cover_remote:url` | `main.py:725-734`、`covers.py:84-93,105-116` |
| 刮削后的封面缓存：本次字段提交的目标行、封面操作与 URL 对应的裸键 | Python 在同一事务内按主 UPDATE 的原普通子树写 `SET cover_local=?`，有根限同库，旧空根分支省略库条件。Rust 异步回写的逐行条件见下文 | 输入 `cover_remote` 为真且缓存成功才写裸键；不更新 `updated_at/cover_remote`。替换时字段事务已将原子树 `cover_local` 清为 NULL，增量时保留旧值。下载失败跳过回写 | `scanner.py:422-437,439-501`、B3b M2–M3、`09-diff-registry.md:18` |

**异步回写的目标和先后。** DIFF-008 允许字段先可见，要求最终两列与顺序执行相同。metadata 提交字段后发布 `metadata.applied`。事件应能关联该次操作、原 URL 和字段事务命中的普通片 id。仅因季海报传播改了 `cover_remote` 的兄弟行，以及稍后新入库的行，都不属于这个目标集合。旧空根的选择边界见 §6 的 DIFF-079。事件至少投递一次，同键按发布顺序送达；用户的 HTTP 换图独立提交。证据 `scanner.py:422-496`、`02-architecture.md:113,136`、`03-contracts.md:205-206`、`09-diff-registry.md:18`。

**完成条件沿用 B3b §4.1。** artwork 在事务外取得缓存文件后，storaged 在同一写事务中逐行核对原目标身份、所属库和普通角色。只有该操作的写序达到本行最近一次清键或手动接管的界限，并严格晚于已成功应用的写序，才写入该操作的裸键并推进成功写序。一次有图替换可完成自己的下载；较新增量下载失败不推进成功写序，两次增量都成功时以字段操作顺序中较新者为准。重复或已失效的投递写零行。持久化与跨重启恢复要求见 `ebd1598:docs/rust-refactor/specs/metadata-merge.md:152-161`。

上传、单片改选 URL（包括重选同一 URL）和文件夹换封面在各自的写事务中接管命中行。仅换背景保留封面资格。兄弟季传播仅改 `cover_remote,updated_at`，这行先前自己的下载仍可写入原键；完成判断不要求当前远程 URL 等于下载 URL。`updated_at`、裸键相等和事件到达顺序均不能代替上述逐行写序。冻结依据 `scanner.py:439-501`、`main.py:711-734`、`scanner.py:1534-1538,1719-1727`。

`manual_priority` 探针按原目标行 id 核对最终 `(cover_remote,cover_local)`。先让普通片参与 URL A 的字段提交，再完成表内动作，最后交付并重投 A 的旧任务。Python 顺序执行的最终值是比较依据，DIFF-049 的单片 URL 对照取可达的函数分支。

| 此行在间隔内的动作 | 旧任务完成及重投后的两列 |
|---|---|
| 原目标行未换图，A 缓存成功 | `(A,key(A))`，首次回写只改本地列，重投无额外写入 |
| 单片上传成功 | `(NULL,上传原字节的键)` |
| 单片改选 URL B 并成功缓存 | `(B,B 的缓存文件路径)` |
| 单片再次选择同一 URL A 并成功缓存 | `(A,A 的缓存文件路径)`，保留用户操作写的路径；DIFF-081 待批准 |
| 文件夹改选 URL B | W2 命中的行保留 `(B,key(B))`；A 的其他原目标仍可完成 |
| 仅通过 W3 更换背景 | 封面仍为 `(A,key(A))`，`fanart_local` 保留新背景 |
| 同目录稍后新入库的行 | 保留新行自身的两列，旧任务只处理最初记录的目标 |

两季组合先对 S1 应用 A，再对 S2 应用 B，最后只给 S1 的 `manual` 上传新图。字段按冻结顺序提交，随后以 B、A、A 重投的顺序处理本地键。B 只写 `sibling`，第一次 A 只写 `untouched`，第二次 A 写零行。三个终态均与冻结 Python 串行执行相同，见卡 §2.6。

| 影片 | 最终 `cover_remote` | 最终 `cover_local` |
|---|---|---|
| S1 `manual` | NULL | 上传原字节的键 |
| S1 `untouched` | B | `key(A)` |
| S2 `sibling` | B | `key(B)` |

**图片落盘与接收条件。** `key=md5(url.encode('utf-8')).hexdigest()[:16]` 或 `md5(上传原字节).hexdigest()[:16]`，均为小写十六进制。multipart 的文件名仅作存在判断。上传由 Pillow 从临时文件识别原始内容，转 RGB 后按原尺寸保存 `covers_dir/<key>.jpg`，JPEG q=80，最后尝试删除临时文件。下述远程 8 MiB 限额只用于远程流，不由该上传分支检查。证据 `main.py:700-723`、`05-data-compat.md:39-49`。

W1/W2 调用 `download_and_compress_cover`，若 `<key>.jpg` 已存在，直接返回路径。缓存缺失时，冻结接收策略如下。依据 [`config.py` 的域名与接收函数](https://github.com/ZASENJC/mediatree/blob/7975fff/backend/app/config.py#L195) 和 [`covers.py` 的缓存与图片处理](https://github.com/ZASENJC/mediatree/blob/7975fff/backend/app/covers.py#L84)。

1. 允许的绝对 URL 使用 HTTP 或 HTTPS，主机等于 `image.tmdb.org`、`www.themoviedb.org`、`javdatabase.com`、`www.javdatabase.com`、`lain.bgm.tv`、`bangumi.tv`、`bgm.tv`、`img.bgm.tv` 之一，也接受以 `.` 加其中一个完整域名为后缀的子域。空输入拒绝。无 scheme 的非空输入可通过 `is_safe_image_url` 初筛，首次请求原样交给无 `base_url` 的客户端，无法解析为可请求地址时返回 None。证据 `config.py:195-238`。
2. 关闭自动重定向，手动处理每个 3xx。必须有 `Location`，相对值按当前响应 URL 解析；每次跳转都重新校验目标。包含首请求最多请求五次。封面调用传入 30 秒超时。证据 `config.py:238-251,264-268`、`covers.py:84-93`。
3. 最终状态须为 200。缺 `Content-Type` 时按 `image/jpeg`，否则类型小写后须以 `image/` 开头。按实际读取的字节累计，最多 **8 MiB（含边界）**，超出返回 None。证据 `config.py:205,251-268`。
4. 取得字节后，用 Pillow 将 `RGBA/P` 转 RGB。仅宽度超过 500 时用 LANCZOS 保持比例缩至 500，高度取整，JPEG q=80、`optimize=True`。缺 Pillow 时直接存原字节。下载、处理或写入失败返回 None。证据 `covers.py:93-116`。

`remote_policy` 在离线环境对照上述接收条件，已有录制的正常图片与 404 可核实冷缓存结果。接收并成功落盘后，单片 URL 分支的 DB 和响应均取路径，刮削回写和 W2 存裸键。取图被拒绝或无结果时无新图片：单片 URL 分支仍成功并存 `(url,"")`、响应 `cover_local:null`；刮削跳过 W1，保留字段事务结果；W2 仍回 200 并存 `(url,key)`。比较按 §7 区分函数分支、真实 HTTP 和策略层。证据 `main.py:725-734`、`scanner.py:477-501,1716-1730`。

### 4.2 W2 · `artwork.set_folder_cover`

必要入参为 `media_root,folder_levels,url,key`，`key` 由 URL 而来。调用方先 `download_and_compress_cover(url,key)`，冻结代码忽略返回值；随后执行一次参数化 UPDATE，再 commit。即使下载返回 None 也写远程 URL 与键，下载抛出且未由 helper 捕获或更新抛异常时转 400（`str(e)`）。Python 的 SQL 如下，Rust 依 DIFF-030 在 `WHERE` 末尾追加 `AND COALESCE(content_role,'main') != 'special'`。证据 `scanner.py:1709-1730`、`covers.py:84-116`、`09-diff-registry.md:40`。

```sql
UPDATE movies SET cover_remote=?, cover_local=?, updated_at=datetime('now')
WHERE (folder_levels=? OR folder_levels LIKE ?) AND media_root=?
```

参数依次为 `url,key,folder_levels,folder_levels+'/%',media_root`。此处不根据受影响行数更改 HTTP 返回。文件落在应用数据卷的 covers 目录；DB 存裸键，后续读路径可映射成 `/api/cached-cover/<key>`。证据 `scanner.py:1719-1727`、`database.py:763-770`、`covers.py:84-87`。

### 4.3 W3 · `artwork.set_folder_backdrop`

必要入参为 `media_root,folder_levels,url`。无下载、无散列、无本地图片文件，`fanart_local` 存输入 URL 原串。执行下面的 UPDATE 并 commit，绑定 `url,folder_levels,folder_levels+'/%',media_root`。Rust 同 W2 按 DIFF-030 跳过特殊集。本层与子层共用一个 UTC `updated_at` 语句；匹配零行仍返回 `ok:true`。证据 `scanner.py:1527-1538`、`docs/rust-refactor/05-data-compat.md:7-14`、`09-diff-registry.md:40`。

```sql
UPDATE movies SET fanart_local=?, updated_at=datetime('now')
WHERE (folder_levels=? OR folder_levels LIKE ?) AND media_root=?
```

## 5. 边界与异常

| 场景 | 基线观察点与比较方法 | 证据 |
|---|---|---|
| 上游未录制、无匹配、无图 | 查候选可得到空数组；取详情失败由调用入口区分单片详情错误、文件夹详情错误、搜索背景空值。备选封面保留本片已有的远程图。下载失败见 W1/W2 的三种不同列值 | `scanner.py:247-254,289-297,1250-1251,1521-1524,1688-1689,1719-1727`、`main.py:678-681,725-734` |
| 文件与根目录 | 零匹配行的 M6/A2/A3 仍能成功。B2 的挂载与缺失文件清理流程不会被这些处理函数触发。读取磁盘失败影响的是图片写分支；上传先保存再写 DB，SQL 异常时文件可能已在缓存 | `main.py:692-734`、`scanner.py:1534-1538,1691-1706,1719-1730` |
| 错误文案与翻译 | 本卡业务 `detail` 在冻结代码中都是表中英文原文或异常插值；前端另有中文 toast，例如 `没有找到匹配结果`、`正在刮削媒体信息...`、`刮削完成`。匹配时保留动态标题和原文标点，不比较本地化后的译文 | `main.py:431-446,456-480,492-520,542-563,736`、`frontend/features/home/Home.tsx:507-518,529-544` |

## 6. 可疑行为与已批准例外

| DIFF | 冻结行为 | 拟议差异或已批准的验收界限 | 证据 |
|---|---|---|---|
| 008、030、049（已批准） | 刮削事务内等待图片；文件夹换图包括特殊集；真实 JSON 单片换封面返回 400 | Rust 分离写事务；W2/W3 排除特殊集；JSON 按 URL 分支应用。三个例外分别比较，不对整组响应或全部列放行 | `scanner.py:477-501,1535-1536,1719-1725`、`main.py:686-697,725-736`、`09-diff-registry.md:18,40,61` |
| 080（待批准） | W2 下载失败仍写入不存在的键并报成功 | 建议保留旧封面并给出可重试错误 | `covers.py:90-92,114-116`、`scanner.py:1719-1727` |
| 081（待批准） | 单片 URL 成功把文件路径写到 `cover_local` 并返回；与上传及文件夹使用的裸键不同 | 建议在 DIFF-049 让入口可达后统一为裸键。批准前按 W1 的函数层结果比较 | `main.py:711-734`、`database.py:763-770` |
| 082（待批准） | M6 把显式 null 的 `source_id` 转为字符串 `None`，绕过缺字段提示 | 建议与缺键共用 400 `folder and source_id required`，保留正常整数 id 的字符串转换 | `main.py:511-518` |
| 083（待批准） | M4/M6 推断为第 0 季时跳过逐集匹配，单片入口可匹配第 0 季 | 建议统一按 `is not None` 判定 | `scanner.py:1237-1247,1633-1640,1695-1703`、`title_match.py:452-454` |
| 084（待批准） | M6 主 UPDATE 零行仍回 `affected:0`；A2、A3 零行仍成功，A2 可能留下无引用文件 | **084 主决议仅管零行 HTTP 反馈及无引用文件**。M6 对空季目录的兄弟季海报副作用按 **DIFF-074**（B3b）裁决 | `scanner.py:436-460,1534-1538,1691-1706,1719-1727`；B3b §6 DIFF-074 |
| 085（待批准） | M3 的后代计数、代表项与兄弟目录选择，M4 的代表项，以及 A2/W2、A3/W3 的显式换图都按绑定的 LIKE 模式匹配。普通目录名内的 `_` 或 `%` 可能扩大匹配范围 | **085 主决议仅管 M3/M4 的目录计数与代表项或传播目标选择，以及 W2/W3 显式换图**。B3b 字段合并、逐集匹配和同一刮削子树的 W1 裸键回写共用 **DIFF-073**，B3c 不另放行。`literal_folder` 以普通目录名逐 path 比对显式换图范围 | `scanner.py:422-435,483-496,1320-1324,1393-1409,1535,1590-1597,1615-1623,1721-1724`、`05-data-compat.md:16`；B3b §6 DIFF-073 |
| 086（待批准） | M3 直接命中时 `total` 与主 UPDATE 的范围不同；递归传播中单个兄弟目录失败仍计入响应的 `rescraped` | 086 主决议为目标数与成功数的口径。`recursive_failure` 同时对照返回计数及成功、失败目录的实际写入（§3） | `scanner.py:1348-1366,1428-1435,1460-1465` |
| 087（仅交叉引用，待批准） | M1、M2（详情与关键词）从所点选的影片取得目录，改同层及普通后代 | **主决议为 DIFF-072**（B3b）。087 仅定位 B3c 的入口与响应，单片或整目录的产品选择由 072 单独裁决。旧行空 `media_root` 的跨库范围另归 **DIFF-079**；季海报的兄弟传播归 **DIFF-074** | `main.py:428-447`、`scanner.py:1111-1114,1234-1236,1277-1280,422-460`；B3b §6 DIFF-072、074、079 |

B3b 的主决议见 `ebd1598:docs/rust-refactor/specs/metadata-merge.md:202-209`。在本分支，`09-diff-registry.md:94-101` 的 DIFF-080 至 DIFF-087 均待批准，`contracts/diff-rules.yaml:1364-1459` 的 R-080 至 R-087 均保持 **refuse-pass**。保留冻结的 HTTP、行范围、列值和文件结果作对照。交叉引用只确定由哪一项裁决，不改变批准状态；总协调在整合 B3b/B3c 时负责统一登记表与规则，防止同一行为通过另一编号获准。

## 7. 金标说明

输入是冻结 Python、`fixtures/db/golden.db` 的私有副本及 `fixtures/upstream/` 录制。每组从新副本开始，先执行输入配方 `setup.json` 的 `sql_in_order`，再执行对应的 `dataset_sql`，最后按用例顺序发出请求。独立输出目录包含这份配方的逐字节副本。`MANIFEST.json` 含基线、生成命令、运行时版本与输入/输出 SHA-256。录制夹具使用真实 ID、候选、图片字节与 404，文件与数据库只写到本次临时目录。生成约定见 `docs/rust-refactor/08-verification.md:37-42`。

ASGI 用例记录请求、状态、响应，以及 `upstream_hits/misses`、`movie_delta_by_path`、`scraper_cache_delta`、`files_before/after` 和 `artwork_after_by_path`。HTTP 错误对照 `Content-Type` 分别取 `json` 或 `text`，纯文本 500 按原文比较。`direct_movie_cover.json` 中 DIFF-049 的 URL 函数探针使用 `handler/args` 与 `response.return`，不赋 HTTP 状态。比较时在 `setup.json` 的起始状态上应用每步的前后列差异，大段 SQLite TEXT 用 `text_values.json` 的 SHA-256 字典还原，仅规范化动态 SQL 时间和临时目录。缓存文件比对键、格式和尺寸。

| 本轮验收入口 | 核对内容 |
|---|---|
| `manual_chain.json` | M1 对 `none` 库的拒绝、M2/M4 的 `none` 手动关键词链、M2 显式 `auto` 加 ID 的详情错误。对照 `source/title` 或 `detail` 以及上游轨迹（§2.2–2.4） |
| `keyword_aliases.json` | 关键词操作在 Bangumi 无结果后实际调用的 `tmdb_title_search` 参数、先 TV 后电影的次序及最终 `source`。数据源返回值用离线替身，路由、链选择和数据库写入使用冻结实现 |
| `detail_projection.json` | M8 对普通片的同 code 缓存补图和特殊集清除 TMDB 身份后的完整候选，同时核对图片列表请求数（§2.8） |
| `http_errors.json` | 按媒体类型比较 422 数组、纯文本 500、A1 的框架校验先于影片查询（§2） |
| `recursive_failure.json` | M3 对代表项和兄弟目录的响应计数、成功路径的字段和受控失败路径保留的字段，以及排在失败之后的正常兄弟目录（§3、DIFF-086） |
| `literal_folder.json` | A2/W2、A3/W3 操作普通目录 `Season_1`，同时断言 HTTP、目标本层及子层、其他同库行与邻库行的实际列值。另将两条实际 UPDATE 的谓词用于只读 SQLite 虚拟行，记录相近目录名的同库后代是否入选。投影行只读，实际落库的行以 `movie_delta_by_path` 为准。刮削子树另见 B3b `ebd1598:fixtures/golden/metadata_merge/scope.json` 和 `scanner.py:422-435,1535,1721-1724` |
| 卡 §2.6 独立探针 `manual_priority` | 在内存 SQLite 模拟字段提交、手动换图、旧任务首次完成与重投，逐行对照 §4.1 的最终两列。运行中 Rust 模块的同序验收留给 D3d/E11 |
| 卡 §2.6 独立探针 `remote_policy` | 离线核对 §4.1 的既有取图接收条件，结合金标中的正常图片与录制失败响应核对 HTTP、数据库和文件 |

本轮文件清单、用例数、上游命中和各文件摘要以 [MANIFEST.json](../../../fixtures/golden/metadata_manual/MANIFEST.json) 为准；双跑的目录摘要、运行环境及两项独立探针的实测范围见 [B3c 卡 §2](../lanes/B/B3c.md)。

**历史基线（`f86047b`）**。初版两轮各 16 个文件（含 MANIFEST），目录 SHA-256 均为 `854467c6ae9252c2b213ec3e3ca4a70199efe358347c9b32dbfd130c038acbc1`；48 例中 46 例走 ASGI，2 例直接调函数，上游命中 33 次、未命中 0 次。该版 `folder_rescrape_exact` 的 `rescraped:3,total:1` 可用来区分直接目录计数与子树写入数；`movie_cover_multipart` 的 1280×720 原尺寸和同图 URL 函数探针的 500×281 展示两条落盘路径。来源为 `f86047b:docs/rust-refactor/lanes/B/B3c.md` §2 及当版 `folder_rescrape.json`、`movie_cover.json`、`direct_movie_cover.json`。

```bash
PYTHONPATH=backend TZ=UTC MT_NET_OFFLINE=1 python3.11 -I tools/golden/metadata_manual.py --out fixtures/golden/metadata_manual/
```
