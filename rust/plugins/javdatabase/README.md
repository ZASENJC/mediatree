# plugin-javdatabase

Javdatabase 刮削插件，`mediatree:scraper@1` Wasm 组件。规格见
`docs/rust-refactor/specs/bangumi-javdb.md`，接口见 `docs/rust-refactor/03-contracts.md` §8。

## 行为

- 只按番号查找，没有跨来源回退。`movie-json` 的 `local_metadata.jav_code_explicit` 为
  `false` 时不发请求；`local_metadata` 不是 JSON 对象时照常查找（DIFF-115）。`episodes` 总是空，
  `extras` 返回 `invalid-input`。
- 顺序：搜索页 → `/movies/<番号>/` → 番号变体（去连字符、只留字母前缀）各试一次缓存、
  直连和搜索。只留字母的变体不直连，那是系列页。直连页须超过 5000 字符。
- 404 是没找到。出错时继续试后面的步骤，都没有结果才返回错误（DIFF-108，Python 返回空）：
  429 是 `rate-limited`，其余是 `upstream`。401、403 和验证页是网站拦截，说明里写明，
  不用 `unauthorized`，因为这个来源没有令牌；被拦截或限流后不再发请求。出错不动缓存。
- 卡片链接接受相对地址和绝对地址（DIFF-071），只取其中的 `/movies/…` 路径，
  始终请求 `javdb_base_url` 指向的站点。
- 只接受番号相同的影片（DIFF-100）：忽略大小写、分隔符和数字段的前导零，`abp00123`
  等于 `ABP-123`。影片页看 `dvd_id`，没有才看标题。这个来源的结果不进待审队列，会直接
  写库，所以缓存也要核对：旧缓存里番号不符的条目读到就删。
- 评分与票数沿用旧选择器，真实页面上总是空（DIFF-070 暂缓）。

## 宿主负责的部分

- 请求间隔 3 秒（从发起到发起），由 `plugin.json` 的 `min_interval_ms` 声明。
- 网络白名单是 `www.javdatabase.com` 加上 `javdb_base_url` 指向的主机
  （`permissions.net_from_config`），配置改变后由宿主更新。
- `max_concurrency` 为 1：调用时限包含等待请求间隔的时间，并行的调用会互相耗掉时限。
  一次查找最多 8 个请求，按默认的 `scraper_http_timeout` 每个最长等 10 秒，在 120 秒的时限内；
  120 秒也是宿主允许的上限，增加请求前先算一遍。间隔的计时方式（金标 `rate_limit.json`）由 `mt-net` 的测试覆盖。
- 缓存有两层，都是 24 小时：`javdb_search:code:<番号>` 对应 `scraper_cache`，
  `javdb_cache:<番号>` 对应数据库表 `javdb_cache`（影片详情接口也读它）。

## 构建与测试

```bash
cargo test --locked      # 金标、降级链，以及在 plugin-runner 里跑编译出的组件
cargo build --locked --release --target wasm32-wasip2
```

JSON、接口类型、组件导出和 HTML 反转义来自 `../support`。上游来自 `fixtures/upstream`
的录制，不访问网络。
