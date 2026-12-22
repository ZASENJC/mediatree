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
- 上游失败与超时记日志并返回空结果，404 直接返回空结果；只有参数错误返回 `invalid-input`。

## 改代码时要守住的

- `scraper-raw` 与缓存内容逐字节等于 Python 的 `json.dumps(ensure_ascii=False)`，
  因此用自己的 `json.rs`（保序，不改整数与浮点写法），不要换成 `serde_json`。
- 缓存键沿用 Python。`lang` 不是默认值时键末尾加 `:{lang}`，否则会读到别的语言的缓存。
- 有访问令牌时用 `Authorization` 头，没有才把 `api_key` 放进查询串；日志里两者都要打码。
- 标题比较用的正则把 `\s` 扩成 Python 的范围（多 `\x1c`–`\x1f`）。
- `javdatabase` 插件通过 `#[path]` 复用这里的 `json.rs`、`types.rs`、`bindings.rs`、
  `component.rs`，改动后两个插件的测试都要跑。

## 构建与测试

```bash
cargo test --locked      # 金标、合成场景，以及在 plugin-runner 里跑编译出的组件
cargo build --locked --release --target wasm32-wasip2
```

上游来自 `fixtures/upstream` 的录制，不访问网络。未录制的请求会让测试失败。
