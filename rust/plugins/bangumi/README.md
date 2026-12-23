# plugin-bangumi

`mediatree:scraper@1` 的 Bangumi 刮削插件，任务卡 **E8**。

实现规格：`docs/rust-refactor/specs/bangumi-javdb.md`（B5）。跨源回退链
（`bangumi` → `tmdb_tv_search` → `tmdb_movie_search`）**不在本插件里**，那是
metadata 编排（B3a / E10）；本插件只做 Bangumi 内部的**三段同源回退**。

## 代码地图

| 文件 | Python 来源 | 作用 |
|---|---|---|
| `src/api.rs` | `backend/app/bangumi.py` | URL 构造、`search`/`detail` 投影、`infobox` → cast/crew、缓存键 |
| `mt-naming` | `backend/app/title_match.py` | `clean_search_title` / `build_search_queries` / `candidate_title_matches` |
| `src/pyjson.rs` | `json.dumps(..., ensure_ascii=False)` | `scraper-raw` 的字节格式（含 `repr(float)` 阈值） |
| `src/json.rs` | `json.loads` | 保序、保数字形态的读取器 |
| `src/convert.rs` | `scrapers/utils.py` | 31 个 `apply-fields` 字段的投影 |
| `src/plugin.rs` | `scrapers/bangumi_scraper.py` | `search` / `detail` / `resolve` / `episodes` / `extras` |
| `../support` 的 `html` | `bangumi._clean_html` | `html.unescape`（CPython 的三张表）+ 标签剥离 + 空白折叠 |
| `src/bindings.rs` + `src/component.rs` | — | `mediatree:scraper@1` 组件导出（仅 wasm32） |
| `tests/` | B5 金标 + A7 tape | 回放比对、字段映射、pyjson 对照、manifest、WIT 同步 |

## 为什么是独立 workspace root

`rust/Cargo.toml` 的 `members` 里 `"plugins/bangumi"` 仍是注释状态，而那份文件属
C1（`06-collaboration.md` 红线 1 把它列为共享文件）。本 crate 自带 `[workspace]`，
与 A10 的 `contract-harness`、E6 的 `hello-scraper` 同一形状：`cargo xtask check-owners`
把它识别为 "a separate workspace root, so it is not a member" 并只留一条 note。
接进 workspace 是 C1 的改法（本卡范围内不能改），`docs/rust-refactor/lanes/E/E8.md`
里记录了这件事。

## 构建与测试

```bash
# 原生测试（不需要 wasm 工具链）
cargo test

# Wasm 组件
rustup target add wasm32-wasip2
cargo build --release --target wasm32-wasip2
# → target/wasm32-wasip2/release/plugin_bangumi.wasm（component，约 1.7 MB）
```

`wit/mediatree-scraper.wit` 是契约负责人 `rust/plugins/wit/mediatree-scraper.wit`
的**逐字副本**（E8 不能改那个目录，而 `wit-bindgen` 的 `path` 必须落在 crate 内）。
刷新命令与漂移检测见 `tests/wit_is_current.rs`。

## 关键语义（不要去"修"它们）

1. **只请求 `api.bgm.tv`**。`bgm.tv` 只用于拼展示 URL：详情路径 `https://bgm.tv/subject/{id}`
   （`bangumi.py:166`），搜索路径透传上游的 `http://bgm.tv/subject/{id}`。两条都会流到
   `apply-fields.javdb-url`，所以**同一个字段有两种 scheme**。
2. **`javdb-score` 是 Bangumi 评分，`javdb-likes` 是收藏/评分人数**（`utils.py:81-82`，D-01）。
3. **`studios` 恒为 `[]`；"动画制作"进 `crew`，`job = "Studio"`**（D-02）。
4. **`javdb-thumbnails` 是 JSON 字符串**，不是数组。
5. **空结果不缓存**：`[]` 通过 `cache-put` 写成删除（03 §8）。出错不动缓存。
6. **`scraper-raw` 逐字节等于 `json.dumps(raw, ensure_ascii=False)`**，且 `raw` 是
   `fetch_bangumi_detail` 的那个 dict（不是里面嵌套的上游 payload）。
7. **名字里的年份用来区分同名的条目**（DIFF-139）：在搜索结果的前五条里先选同一年的，再选差一年的，
   都没有就按 Python 的规则选。Bangumi 每一季是单独的条目，所以季的年份也算。
   很短的片名（`K (2012)`）Python 不搜，写了年份时在动画和三次元里各查一次，只接受名称完全相同、
   年份相同或差一年的（DIFF-144）。这个接口不能按年份筛选，排在前五条以后的仍找不到。
8. **上游出错返回错误，不当成没有结果**（DIFF-108，Python 返回空）：404 仍是没有；429 是
   `rate-limited`；其余是 `upstream`。401 与 403 也是 `upstream`，因为 Bangumi 没有令牌。
   后面的搜索词找到结果就不算失败；被拒绝或限流后不再试。
   `resolve` 只搜标题，不看 `bangumi_id`（同 Python）；按编号查走 `detail`，出错不改用搜索。
