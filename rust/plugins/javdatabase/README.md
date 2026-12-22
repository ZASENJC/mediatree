# plugin-javdatabase

Javdatabase 刮削插件，`mediatree:scraper@1` Wasm 组件。规格见
`docs/rust-refactor/specs/bangumi-javdb.md`，接口见 `docs/rust-refactor/03-contracts.md` §8。

## 行为

- 只按番号查找，没有跨来源回退。`movie-json` 的 `local_metadata.jav_code_explicit` 为
  `false` 时不发请求。`episodes` 总是空，`extras` 返回 `invalid-input`。
- 顺序：搜索页 → `/movies/<番号>/` → 番号变体（去连字符、只留字母前缀）各试一次缓存、
  直连和搜索。直连页须为 200 且超过 5000 字符。搜索页返回错误状态时整条链中止。
- 卡片链接接受相对地址和绝对地址（DIFF-071），只取其中的 `/movies/…` 路径，
  始终请求 `javdb_base_url` 指向的站点。
- 卡片文字不含所查番号时，只考虑系列字母相同的卡片。站点搜不到时会列出无关影片
  （查 `ZZZZ` 得到 `CB-124`），而这个来源的结果不进待审队列，会直接写库。
- 评分与票数沿用旧选择器，真实页面上总是空（DIFF-070 暂缓）。

## 宿主负责的部分

- 请求间隔 3 秒（从发起到发起），由 `plugin.json` 的 `min_interval_ms` 声明。
- 网络白名单只有 `www.javdatabase.com`。用户把 `javdb_base_url` 改到别的主机时，
  宿主要同步更新白名单，否则请求会被拒绝。
- 缓存有两层，都是 24 小时：`javdb_search:code:<番号>` 对应 `scraper_cache`，
  `javdb_cache:<番号>` 对应数据库表 `javdb_cache`（影片详情接口也读它）。

## 构建与测试

```bash
cargo test --locked      # 金标、降级链，以及在 plugin-runner 里跑编译出的组件
cargo build --locked --release --target wasm32-wasip2
```

`json.rs`、`types.rs`、`bindings.rs`、`component.rs` 来自 `../tmdb/src`，HTML 反转义来自
`../bangumi/src`，用 `#[path]` 引用。上游来自 `fixtures/upstream` 的录制，不访问网络。
