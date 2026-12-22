# plugin-support

刮削插件共用的代码。普通的 path 依赖，不是插件，所以没有 `plugin.json`；
`scripts/build-rust-app.sh` 只构建带 `plugin.json` 的目录。

| 内容 | 用途 |
|---|---|
| `json` | 保序的 JSON 读写，输出逐字节等于 Python 的 `json.dumps(ensure_ascii=False)` |
| `types` | 插件内部的数据类型、`Host`（联网、缓存、日志）与 `Scraper` trait |
| `error` | 上游失败的分类，以及一次操作里多个请求的失败怎样合并 |
| `html` | 与 CPython 一致的 `html.unescape`；实体表由 `scripts/gen_html_entities.py` 生成 |
| `export_scraper!` | 把一个 `Scraper` 实现导出成 `mediatree:scraper@1` 组件（仅 wasm32） |

`wit-bindgen` 生成的 `unsafe` 代码只在这里，插件本身可以 `#![forbid(unsafe_code)]`。
`bangumi` 目前只用 `html` 和 `error`。

改动后要跑这里和三个插件的测试：

```bash
for p in support bangumi tmdb javdatabase; do (cd rust/plugins/$p && cargo test --locked); done
```
