# plugin-tmdb

TMDB 刮削插件，`mediatree:scraper@1` Wasm 组件。规格见
`docs/rust-refactor/specs/tmdb.md`，接口见 `docs/rust-refactor/03-contracts.md` §8。
跨来源回退（TMDB → Bangumi → TMDB）属于 metadata 模块，这里只有 TMDB 自己的查找顺序。

## 调用方需要知道的

- 一个插件服务多个刮削器名，由 `scraper-name` 决定类型：`tmdb_movie`、`tmdb_tv`、
  `tmdb_collection` 固定；`auto` 等其他名字按 `media-type` / `media-type-hint` / 打分推断。
- 自动推断要看目录。插件读不了文件系统，由调用方写进 `movie-json`：
  `directory_video_count`（整数）、`directory_has_episodes`（布尔）。不给就当作 0 与否。
- `extras` 支持 `images`、`videos`、`reviews`、`keywords`、`release-dates`、`person`、
  `person-credits`、`person-images`、`season-images`、`episode-images`、`search-backdrops`，
  另有 `season` 与 `episode`：返回整季或单集的原始字典，供写库时保留 `id` 的数字类型。
- 季合并的集号偏移在 metadata 模块里算，插件只给出每一季的分集。
- `imdb_id` 与 `seasons` 不在 `apply-fields` 里，从 `scraper-raw` 取。
- 名字里的年份用来区分同名的作品（DIFF-139）：先选同一年的，再选前后差一年的，都没有就按
  Python 的规则选。电影看目录名，再看文件名；剧集只认首播年份，季、集后面的年份不算。
  年份写在括号里时，Python 的 `Dune 1984` 这次搜索（TMDB 上搜不到）改成 `query=Dune&year=1984`，
  剧集用 `first_air_date_year`，请求数不变，缓存键末尾加 `:year=1984`。没有括号的年份可能是片名的
  一部分（`Wonder Woman 1984`），只用来在搜索结果的前五条里挑选。
- 很短的片名（`It (2017)`、`她 (2013)`、`1917 (2019)`）Python 不搜。括号里写了年份时先查那一年的，
  没有再不带年份查一次，只接受片名完全相同、年份相同或差一年的（DIFF-144）。用别的名字搜到的，年份也要
  相符。`auto` 看得出是剧集还是电影时只查那一种。
- 404 与没有配置令牌返回空结果；其余失败返回错误（DIFF-108，Python 一律返回空）：401 与 403 是
  `unauthorized`，429 是 `rate-limited`，状态码异常、连不上、超时和数据无法识别是 `upstream`。
  一次调用有多个请求时，只要最后有结果就返回结果；被拒绝或限流后不再发请求。
  指定的编号（IMDb、TMDB、影片行里已存的 `tmdb_id`）没查成时直接报错，不换类型，也不改用
  标题搜索；404 才算没有。错误里分不出是哪一步，调用方见到指定了编号又报错，就不要换来源。
  整季列表已得到而逐集详情失败时，那几集没有演职员。出错不写缓存，也不删旧缓存。

## 改代码时要守住的

- `scraper-raw` 与缓存内容逐字节等于 Python 的 `json.dumps(ensure_ascii=False)`，
  因此用 `../support` 的 `json`（保序，不改整数与浮点写法），不要换成 `serde_json`。
- 缓存键沿用 Python。`lang` 不是默认值时键末尾加 `:{lang}`，否则会读到别的语言的缓存。
- 有访问令牌时用 `Authorization` 头，没有才把 `api_key` 放进查询串；日志里两者都要打码。
- 标题清洗、搜索词、标题比较和 TMDB 编号识别都用 `mt-naming`，缺什么加到那里，不要在插件里另写。

## 构建与测试

```bash
cargo test --locked      # 金标、合成场景，以及在 plugin-runner 里跑编译出的组件
cargo build --locked --release --target wasm32-wasip2
```

上游来自 `fixtures/upstream` 的录制，不访问网络。未录制的请求会让测试失败。
金标 `tmdb.a4_query_hitrate.json` 的 `verdict` 写着“0%”，是补录之前的说法，以 `hits` 为准。
