# Spec B1 · 命名解析（anime_naming.py / title_match.py）

- 规格探索者：B1 agent（worktree `/Volumes/STU/Code/mediatree-wt/B1`，分支 `rr/B-B1-naming`）
- 基线 commit：`7975fff6be395f3505728a189ac67b1c86ff1b74`
- 对应实现卡：E3（mt-naming + mt-localmeta 共享库）；被 B2 / B3 / B4 / B5 与 E10 / E11 间接消费
- 金标：`tools/golden/naming.py` → `fixtures/golden/naming/`；lookaround 改写等价性证据：`tools/golden/naming_rewrites.py`
- 状态：草稿（待实现者 + 契约负责人评审）

---

## 0. 一句话结论

`anime_naming.py`（217 行）与 `title_match.py`（622 行）是**纯函数库**，无 I/O（唯一例外是 `_count_video_files_in_dir` 会读一次目录）、无数据库、无网络、无全局可变状态。Rust 侧要做的是把它们逐字移植成两个共享库（建议 `crates/mt-naming` 放 `anime_naming` 部分，`crates/mt-localmeta` 放 `title_match` 部分），并**用 `regex` crate 加 5 处 lookaround 的等价改写**，不得引入 `fancy-regex`（ADR-004）。

**实测与规划文档的差异（必须记录，不擅自改 07）**：`07-workstreams.md:60` 的 B1 行写「含 10 处 lookaround 正则的改写说明」。实测结果是 **5 行 / 8 次出现**（`title_match.py`），全 `backend/app` 范围共 **10 行 / 15 次**（其中 `subtitles.py` 3 行 5 次、`tmdb.py` 2 行 2 次，分别属 B7 / B4）。`anime_naming.py` 一处 lookaround 都没有。详见第 7 节与 `lanes/B/B1.md`。

---

## 1. 范围

### 1.1 Python 来源（函数级）

**`backend/app/anime_naming.py`（217 行，全部在范围内）**

| 函数 / 常量 | 行 | 角色 |
|---|---|---|
| `LANGUAGE_TAGS` | 8-11 | 语言标签集合（17 项） |
| `_LANGUAGE_SUFFIX_RE` | 13-15 | 尾部语言后缀 |
| `_LEADING_GROUP_RE` | 16 | 开头的发布组 |
| `_BRACKET_RE` | 17 | 通用方括号/全角括号对 |
| `_SXXEXX_RE` / `_ONE_X_RE` / `_EP_RE` / `_E_RE` / `_E_DOUBLE_RE` | 18 / 19 / 20 / 21 / 22 | 集号模式 |
| `_CN_EP_RE` / `_HASH_EP_RE` / `_VOL_RE` | 23 / 24 / 25 | 中文集号 / `#01` / `Vol.01` |
| `_compact_tag` | 28-29 | 技术标签归一化 |
| `_TECH_EXACT` | 32-41 | 技术标签精确表（37 项） |
| `is_language_tag` | 44-45 | |
| `is_year_token` | 48-53 | 1888..2099 |
| `is_technical_tag` | 56-75 | 7 条 `fullmatch` |
| `strip_known_extension` | 78-82 | `pathlib.Path(name).stem` |
| `strip_language_suffix` | 85-86 | |
| `strip_release_group` | 89-90 | `count=1` |
| `_parse_episode_token` | 93-110 | |
| `extract_episode_number` | 113-141 | |
| `episode_label` | 144-147 | |
| `clean_anime_title` | 150-181 | |
| `normalize_title_key` | 184-189 | |
| `AnimeNameInfo` | 192-209 | `frozen=True` dataclass；`is_episode` / `as_dict` |
| `parse_anime_filename` | 212-217 | 对外主入口 |

**`backend/app/title_match.py`（622 行）**：整体在范围内。分四组：

| 组 | 函数 | 行 |
|---|---|---|
| A · 模式常量 | 20 个 `re.compile` + 3 个集合 | 18-79 |
| B · TMDB / IMDB | `_normalize_tmdb_media_type`、`extract_tmdb_token_from_name`、`extract_tmdb_ref`、`extract_tmdb_id_from_name`、`extract_imdb_id_from_name`、`_first_tmdb_token` | 95-166 |
| C · 代码与名称清洗 | `_format_code_match`、`_extract_code_raw`、`_extract_explicit_jav_code_raw`、`clean_jav_title`、`extract_code`、`extract_jav_code`、`remove_tmdb_id_token`、`clean_folder_name`、`generate_folder_identifier`、`extract_cjk`、`extract_alpha`、`extract_romaji` | 171-282 |
| D · 匹配与查询 | `title_matches`、`candidate_title_matches`、`_is_specific_search_query`、`_strip_search_noise`、`_is_useful_search_query`、`generate_keyword_queries`、`_dedupe_queries`、`build_search_queries`、`clean_search_title`、`is_season_folder`、`infer_season_number` | 287-479 |
| E · 谓词与类型推断 | `_meaningful_local_metadata`、`has_local_data`、`has_complete_scraped_data`、`_count_video_files_in_dir`、`_local_metadata`、`infer_tmdb_media_type` | 482-622 |

### 1.2 调用方（只读核对，用于确认哪些行为真的会被触发）

| 调用方 | file:line | 用到的入口 |
|---|---|---|
| `scanner.py` | 10, 139, 140-160 | `parse_anime_filename` → 写 `clean_title` / `episode_number` / `display_title` / `local_metadata["anime_naming"]` |
| `scanner.py` | 23-39 | 从 `title_match` 导入 25 个符号（见 §1.3） |
| `scanner.py` | 112, 113, 118, 119, 124 | `extract_code` / `extract_jav_code` / `generate_folder_identifier` |
| `scanner.py` | 168, 440, 611, 1050, 1569 | `is_season_folder` |
| `scanner.py` | 592, 600 | `has_local_data` / `has_complete_scraped_data` |
| `scanner.py` | 631, 632, 650, 653, 1073, 1074, 1086, 1089, 1266, 1269, 1607, 1610 | `clean_search_title` / `_first_tmdb_token` |
| `scanner.py` | 668, 669, 716, 717, 1108, 1109, 1130, 1131 | `title_matches` |
| `scanner.py` | 699, 1115, 1239, 1355-1357, 1634, 1696 | `infer_season_number` |
| `subtitles.py` | 10-15, 517, 554, 560, 567, 578-579 | `extract_episode_number`（别名 `extract_anime_episode_number`）、`is_language_tag`、`normalize_title_key`、`strip_language_suffix` |
| `tmdb.py` | 545, 587, 656, 763 | `extract_episode_number` |
| `scrapers/base.py` | 141, 144 | `build_search_queries` / `candidate_title_matches` |
| `scrapers/tmdb_scraper.py` | 71-73, 83, 102, 103, 226, 235, 265, 270, 331, 354, 359 | `clean_search_title`、`build_search_queries`、`candidate_title_matches`、`_first_tmdb_token`、`_is_specific_search_query`、`extract_imdb_id_from_name` |
| `scrapers/bangumi_scraper.py` | 56-58, 62, 67, 89, 94, 129, 134, 163, 181, 186 | 同上（不含 `_first_tmdb_token` / `extract_imdb_id_from_name`） |
| `scrapers/auto_scraper.py` | 29-32, 39, 52, 67, 124, 134 | `clean_search_title`、`_first_tmdb_token`、`extract_imdb_id_from_name`、`infer_tmdb_media_type` |
| `backend/tests/test_anime_naming.py` | 全文 140 行 | |
| `backend/tests/test_title_match.py` | 全文 649 行 | |
| `backend/tests/test_p1_scraper.py` | 13, 177 | |
| `backend/tests/test_scanner_tmdbid.py` | 6 | |

**前端调用方：无。** `title_match` / `anime_naming` 只在后端使用，`endpoints.ts` 中没有对应方法。前端只消费 `movies.clean_title` / `display_title` / `episode_number` 这些**已落库的字段**，其语义由 `specs/catalog-queries.md`（B6）覆盖。

### 1.3 明确不在本规格范围内的内容

1. **落库语义**。`scanner.py:139-180` 如何把结果写进 `movies`（`clean_title`、`episode_number`、`display_title`、`tmdb_type='tv'`、`tmdb_episode`、`tmdb_season`、`local_metadata["anime_naming"]`）属 B2 / B3。本规格只保证函数返回值。
2. **`extract_episode_number` 之外的集号来源**。`tmdb.py:576`、`tmdb.py:751`、`subtitles.py:583` 各自内联了一份带 lookaround 的 `\[(\d{1,4})\](?=\[[^\]]+\])`；那两处属 B4 / B7。本规格只在 §7.4 做**一致性提醒**，不写它们的规格。
3. **`scraper_cache_policy`、`ScrapeCandidate`**。`title_match.py:14` 导入 `ScrapeCandidate`，只用于 `candidate_title_matches` 的类型标注和两个字段读取。
4. **`_count_video_files_in_dir` 的文件系统副作用**。它读父目录（`title_match.py:528-529`），`OSError` 时返回 `(0, False)`（`:530-531`）。Rust 侧需要考虑是否把目录读取留在该库内，或改由调用方注入（建议后者，见 §9 备注）。

---

## 2. 对外接口

这两个模块**没有 HTTP 路由**，对外接口就是函数签名。Rust 侧建议的公开 API（对应 E3）：

```rust
// crates/mt-naming
pub struct AnimeNameInfo { pub clean_title: String, pub episode: Option<u32>,
                           pub episode_label: String, pub display_title: String }
pub fn parse_anime_filename(name: &str) -> AnimeNameInfo;
pub fn clean_anime_title(name: &str) -> String;
pub fn extract_episode_number(name: &str) -> Option<u32>;
pub fn episode_label(episode: Option<u32>) -> String;
pub fn normalize_title_key(name: &str) -> String;
pub fn strip_language_suffix(stem: &str) -> String;
pub fn strip_known_extension(name: &str) -> String;   // 语义见 §5 S-13
pub fn strip_release_group(stem: &str) -> String;
pub fn is_language_tag(v: &str) -> bool;
pub fn is_year_token(v: &str) -> bool;
pub fn is_technical_tag(v: &str) -> bool;

// crates/mt-localmeta
pub struct TmdbIdToken { pub id: i64, pub media_type: Option<MediaType>,
                         pub raw: String, pub source_name: String, pub confidence: Confidence }
pub fn extract_tmdb_token_from_name(name: &str, source_name: &str) -> Option<TmdbIdToken>;
pub fn extract_tmdb_ref(name: &str) -> Option<(String, Option<MediaType>)>;
pub fn extract_tmdb_id_from_name(name: &str) -> Option<i64>;
pub fn extract_imdb_id_from_name(name: &str) -> Option<String>;
pub fn extract_code(name: &str, clean_jav_prefix: bool) -> Option<String>;
pub fn extract_jav_code(name: &str) -> Option<String>;
pub fn remove_tmdb_id_token(name: &str) -> String;
pub fn clean_folder_name(name: &str) -> String;
pub fn generate_folder_identifier(name: &str) -> String;
pub fn extract_cjk(text: &str) -> String;
pub fn extract_alpha(text: &str) -> String;
pub fn extract_romaji(text: &str) -> String;
pub fn title_matches(scraped: &str, folder: &str, code: Option<&str>) -> bool;
pub fn candidate_title_matches(c: &ScrapeCandidate, folder: &str, query: &str, code: Option<&str>) -> bool;
pub fn is_specific_search_query(q: &str) -> bool;
pub fn is_useful_search_query(q: &str) -> bool;
pub fn generate_keyword_queries(name: &str) -> Vec<String>;
pub fn build_search_queries(raw: &str, fallbacks: &[String], aliases: &[String]) -> Vec<String>;
pub fn clean_search_title(raw: &str, fallbacks: &[String]) -> String;
pub fn is_season_folder(name: &str) -> bool;
pub fn infer_season_number(folder: &str, data: &serde_json::Value,
                           existing_season: Option<i32>, folder_path: &str) -> Option<i32>;
pub fn has_local_data(row: &serde_json::Value) -> bool;
pub fn has_complete_scraped_data(row: &serde_json::Value) -> bool;
pub fn infer_tmdb_media_type(row: &serde_json::Value, names: &[String])
    -> (Option<MediaType>, InferenceDebug);
```

**全部函数都是纯函数**（除 `_count_video_files_in_dir`）：相同输入 → 相同输出，无副作用，可安全并发调用。**没有任何错误分支**：两个模块 622+217 行里只有 5 个 `try/except`（`anime_naming.py:51`、`title_match.py:127,490,530,545`），且全部吞掉异常返回 `False` / `None` / `{}`。**没有 `raise`**。

`sort` / `dedupe` 的顺序语义见 §3.6、§3.7。

---

## 3. 内部逻辑

### 3.1 分支表 A · `anime_naming.parse_anime_filename`（主入口）

`parse_anime_filename(name)` = `clean_anime_title(name)` + `extract_episode_number(name)` + `episode_label(ep)` + `display_title`（`anime_naming.py:212-217`）。

| # | 条件 | 结果 | 证据 |
|---|---|---|---|
| A1 | `title and label` | `display = f"{title} - {label}"` | `anime_naming.py:216` |
| A2 | `title` 为空或 `label` 为空 | `display = title` | `anime_naming.py:216` |
| A3 | `episode is None` | `label = ""` | `anime_naming.py:145-146` |
| A4 | `0 <= episode < 100` | `label = f"EP{episode:02d}"`（`episode=0` → `"EP00"`） | `anime_naming.py:147` |
| A5 | `episode >= 100` | `label = f"EP{episode}"` | `anime_naming.py:147` |
| A6 | — | `AnimeNameInfo` 是 `frozen=True` dataclass，`as_dict()` 键顺序为 `clean_title, episode, episode_label, display_title` | `anime_naming.py:192-209` |

### 3.2 分支表 B · `extract_episode_number`（`anime_naming.py:113-141`）

预处理链固定为：`strip_known_extension` → `strip_language_suffix` → `strip_release_group`（`:114-115`）。

**B.1 顺序模式匹配**（`:116-121`），按元组顺序**逐条 `search`，第一条命中即返回**；命中后还要求 `0 < num < 10000`，否则**继续下一条模式**（注意：不是返回 `None`）：

| 序 | 模式 | 捕获组 | 证据 |
|---|---|---|---|
| 1 | `_SXXEXX_RE` = `(?i)\bS\d{1,3}\s*[-_. ]?\s*E(\d{1,4})(?:[-_. ]\d{2,4})?\b` | 第 1 组 | `:18` |
| 2 | `_ONE_X_RE` = `(?i)\b\d{1,3}x(\d{1,4})\b` | 第 1 组 | `:19` |
| 3 | `_EP_RE` = `(?i)\bEP(?:ISODE)?\s*[-_. ]?(\d{1,4})\b` | 第 1 组 | `:20` |
| 4 | `_E_DOUBLE_RE` = `(?i)(?:^\|[\s._-])E(\d{1,4})[-_.]?(\d{1,4})\b` | 第 1 组（双集取**前**一集） | `:22` |
| 5 | `_E_RE` = `(?i)(?:^\|[\s._-])E(\d{1,4})(?:$\|[\s._-])` | 第 1 组 | `:21` |
| 6 | `_CN_EP_RE` = `第\s*(\d{1,4})\s*[集話话]` | 第 1 组 | `:23` |
| 7 | `_HASH_EP_RE` = `[#＃]\s*(\d{1,4})\b` | 第 1 组 | `:24` |
| 8 | `_VOL_RE` = `(?i)\bV[Oo][Ll]\.?\s*(\d{1,3})\b` | 第 1 组 | `:25` |

实测验证：`Show S01E05 EP09` → 5（`SXXEXX` 先命中）；`Show EP09 05` → 9；`Show 第3话 Vol.07` → 3；`Show #04 05` → 4；`Show E05-06` → 5（`_E_DOUBLE_RE` 在 `_E_RE` 之前）；`Show 1x05` → 5。

**B.2 括号候选打分**（`:123-141`）——仅当 B.1 全部未命中时执行：

| 步骤 | 规则 | 证据 |
|---|---|---|
| B2-1 | 遍历 `_BRACKET_RE.finditer(text)`；括号体长度限 `{1,120}` | `:124`, `:17` |
| B2-2 | `token` 去空白后交给 `_parse_episode_token`；`None` 则跳过 | `:125-128` |
| B2-3 | `before = text[:match.start()].strip(" -_.")`；非空 `+20` | `:129`, `:134-135` |
| B2-4 | `next_bracket = _BRACKET_RE.search(after)`；`next_is_tech = bool(next_bracket and is_technical_tag(next_bracket.group(1)))`；真则 `+20` | `:130-132`, `:136-137` |
| B2-5 | 基础分 `50`；候选恒为 ≥50 | `:133` |
| B2-6 | 有候选 → `sorted(candidates, key=lambda item: -item[0])[0][1]`，**按分数降序，同分取最早出现**（Python `sorted` 稳定） | `:139-140` |
| B2-7 | 无候选 → `None` | `:141` |

实测确认打分：`Show [05] [07]` → 5；`[Group] Show [05] [1080p]` → 5；`Show [1080p] [05]` → 5（`[1080p]` 不是集号候选，所以只有一个候选）。

### 3.3 分支表 C · `_parse_episode_token`（`anime_naming.py:93-110`）

| # | 条件 | 结果 | 证据 |
|---|---|---|---|
| C1 | `value = (token or "").strip()`；空 | `None` | `:94-96` |
| C2 | `is_technical_tag(value)` 为真 | `None` | `:95` |
| C3 | `is_year_token(value)` 为真（1888..2099） | `None` | `:95`, `:48-53` |
| C4 | `re.fullmatch(r"\d{1,4}", value)` 且 `0 < n < 10000` | `n` | `:97-99` |
| C5 | 同上但越界 | `None` | `:99` |
| C6 | 依次 `re.match` 4 个模式：`^EP(?:ISODE)?\s*[-_. ]?(\d{1,4})$`、`^E\s*[-_. ]?(\d{1,4})$`、`^第\s*(\d{1,4})\s*[集話话]$`、`^V[Oo][Ll]\.?\s*(\d{1,3})$`；命中且 `0 < n < 10000` | `n` | `:100-109` |
| C7 | 全不命中 | `None` | `:110` |

**`\d` 是 Unicode 的**：`_parse_episode_token("０１")` → `1`（`int("０１") == 1`）。Rust `regex` 的 `\d` 也是 Unicode 的，但要换成 `Nd` 集合以完全对齐 Python 3.11 的 660 个码点 vs Rust 的 760 个（见 §7.7）。

### 3.4 分支表 D · `clean_anime_title`（`anime_naming.py:150-181`）

严格按顺序，每一步都是全串替换：

| # | 操作 | 证据 |
|---|---|---|
| D1 | `stem = strip_language_suffix(strip_known_extension(name))` | `:151` |
| D2 | `text = strip_release_group(stem)`，只剥 `count=1` 且必须**紧跟开头**的 `[..]`/`【..】`/`(..)`/`（..）`，宽度 1-80 | `:152`, `:16`, `:89-90` |
| D3 | `_BRACKET_RE.sub(replace_bracket, text)`：括号体若是集号 token / 技术标签 / 语言标签 / 年份 → 替换为 `" "`；**否则替换为 `f" {token} "`**（保留内容、去掉括号） | `:154-160` |
| D4..D11 | 依次用 `_SXXEXX_RE`（`:161`）、`_ONE_X_RE`（`:162`）、`_EP_RE`（`:163`）、`_E_DOUBLE_RE`（`:164`）、`_E_RE`（`:165`）、`_CN_EP_RE`（`:166`）、`_HASH_EP_RE`（`:167`）、`_VOL_RE`（`:168`）替换为 `" "` | `:161-168` |
| D12 | 内联技术词替换（`720p\|1080p\|…\|ma10p`，带 `\b`）替换为 `" "` | `:169-175` |
| D13 | `[\u3000\t]+` → `" "` | `:176` |
| D14 | `[._]+` → `" "` | `:177` |
| D15 | `\s*[-–—]+\s*$` → `" "` | `:178` |
| D16 | `^\s*[-–—]+\s*` → `" "` | `:179` |
| D17 | `\s+` → `" "`，然后 `.strip(" -_[](){}【】（）")` | `:180` |

实测：`[Group] Show [01][1080p][x265_flac].mkv` → `"Show"`；`[A] Show (2019) [B]` → `"Show B"`；`Show.1080p.BluRay.x264-GROUP.mkv` → `"Show -GROUP"`（`BluRay` 不在 D12 的替换表里，只在 `clean_folder_name` 里被处理）。

### 3.5 分支表 E · `is_technical_tag`（`anime_naming.py:56-75`）

| # | 条件 | 结果 | 证据 |
|---|---|---|---|
| E1 | `raw = (value or "").strip()`；`compact = _compact_tag(raw)`（去掉 `[\s._+\-]+` 后 `lower()`） | — | `:57-58`, `:28-29` |
| E2 | `compact == ""` | `False` | `:59-60` |
| E3 | `compact in _TECH_EXACT`（37 项，含 `web-dl` → `webdl`、`x265-10bit` 不在表内） | `True` | `:61-62`, `:32-41` |
| E4 | `^(?:ma\|hi)?\d{1,2}p\d{3,4}p$` | `True` | `:63-64` |
| E5 | `^\d{3,4}p$` | `True` | `:65-66` |
| E6 | `^(?:8\|10\|12)bit$` | `True` | `:67-68` |
| E7 | `^x26[45](?:aac\|flac\|opus\|ac3\|eac3\|dts)?$` | `True` | `:69-70` |
| E8 | `^(?:aac\|flac\|opus\|ddp\|eac3\|ac3\|dts\|truehd){1,3}$` | `True` | `:71-72` |
| E9 | `^(?:hevc\|avc\|av1\|h264\|h265)(?:aac\|flac\|opus\|ac3\|eac3)?$` | `True` | `:73-74` |
| E10 | 其余 | `False` | `:75` |

实测：`aac avc` → `True`（E8，`compact == "aacavc"`）；`x265-10bit` → `False`（`compact == "x26510bit"`，E7 不含 `10bit` 后缀）；`DDP5.1` → `False`（见 §6 D-02）。

### 3.6 分支表 F · `title_matches`（`title_match.py:287-337`）

**六个策略，短路返回**：

| # | 条件 | 结果 | 证据 |
|---|---|---|---|
| F1 | `not scraped_title` | `False` | `:289-290` |
| F2 | `s_clean` 或 `f_clean` 为空 | `False` | `:292-295` |
| F3 | `s_clean == f_clean` | `True` | `:298-299` |
| F4 | 两者长度都 ≥4，且互为子串 | `True` | `:301-303` |
| F5 | 两侧 CJK 都非空、长度都 ≥2，且相等 / 互为子串 | `True` | `:306-310` |
| F6 | 两侧 romaji 都非空、长度都 ≥3，且相等 / 互为子串 | `True` | `:313-317` |
| F7 | 两侧 alpha 都非空、长度都 ≥4：相等/互为子串 → `True`；否则用去停用词 `{"the","a","an","of","and","or","to","in"}` 后的 token 集合算 `overlap / min(len)`，**且 `min(len) >= 2` 且比值 ≥ 0.75** → `True` | `:320-332` |
| F8 | `code` 非空且 `code.upper() in scraped_title.upper()` | `True` | `:334-336` |
| F9 | 其余 | `False` | `:337` |

注意 F7 的 token 过滤条件：`len(w) > 1`（单字符 token 被丢弃），且 `w not in stopwords`（**比较用小写 `w`，但 token 集合来自已小写的 `extract_alpha`**）。`smaller = min(len(s_tokens), len(f_tokens))`，`smaller >= 2 and overlap/smaller >= 0.75`。

### 3.7 分支表 G · `build_search_queries`（`title_match.py:412-432`）

| # | 规则 | 证据 |
|---|---|---|
| G1 | `values = [raw_title, *fallback_names, *extra_aliases]`（顺序固定） | `:423` |
| G2 | 每个 value：`base = remove_tmdb_id_token(str(value or ""))`；`base.strip()` 为空则跳过 | `:426-428` |
| G3 | 依次 `extend(generate_keyword_queries(base))`、`append(_strip_search_noise(generate_folder_identifier(base)))`、`append(_strip_search_noise(clean_folder_name(base)))` | `:429-431` |
| G4 | `_dedupe_queries(variants)`：按 `query.lower()` 去重（**保留首次出现的大小写**），并先做 `\s+`→`" "` | `:397-409` |
| G5 | 过滤 `_is_useful_search_query` | `:432`, `:377-387` |
| G6 | `generate_keyword_queries(name)`：`clean == name` 时返回 `[]`（**未做任何清洗就不算查询**） | `:390-394` |
| G7 | `_is_useful_search_query`：`GENERIC_SEARCH_QUERY_PATTERN.match(clean)` → `False`；否则 CJK ≥2 → `True`；否则 alpha 去空格后 ≥3 → `True`；否则 `False` | `:377-387`, `:71` |

实测：`build_search_queries("The.Matrix.1999.1080p.BluRay.x264-GROUP", None, None)` → `["The Matrix 1999 GROUP", "the matrix p group"]`；`build_search_queries("1080p", None, None)` → `[]`；`build_search_queries("S01", None, None)` → `[]`。

### 3.8 分支表 H · `infer_tmdb_media_type`（`title_match.py:550-622`）

**打分制**，`tv_score >= movie_score + 2` → `"tv"`；`movie_score >= tv_score + 2` → `"movie"`；否则 `None`（`:609-614`）。

| 加分项 | 分 | 证据 |
|---|---|---|
| `EPISODE_HINT_PATTERN.search(haystack)` | `tv += 5` | `:560-562` |
| `SEASON_HINT_PATTERN.search(haystack)` | `tv += 4` | `:563-565` |
| `movie["tmdb_type"] == "tv"` | `tv += 5` | `:567-569` |
| `movie["tmdb_type"] == "movie"` | `movie += 5` | `:570-572` |
| `tmdb_season is not None` 或 `tmdb_episode is not None` | `tv += 5` | `:574-576` |
| NFO 类型 ∈ `{tvshow, episodedetails, episode}` | `tv += 5` | `:579-582` |
| NFO 类型 `movie` | `movie += 5` | `:583-585` |
| `path` 非空且目录里视频 >1 且有集号模式 | `tv += 4` | `:590-593` |
| `path` 非空且目录里视频 ==1 且 haystack 无 EP/SEASON 模式 | `movie += 2` | `:594-596` |
| `path` 非空且视频 >1 且 `DISC_HINT_PATTERN` 命中且无集号模式 | `movie += 3` | `:597-599` |
| `YEAR_HINT_PATTERN` 命中且 `EPISODE_HINT` 未命中 | `movie += 2` | `:601-603` |
| 既无 `EPISODE_HINT` 也无 `SEASON_HINT` | `movie += 2` | `:604-606` |

`haystack = " / ".join([path, folder_levels, *names])`，`names = [n for n in candidate_names if n]`（`:552-555`）。`debug` 字典键顺序固定为 `movie_score, tv_score, reasons, file_count, inferred`（`:615-622`）。`reasons` 的顺序就是上表的判定顺序。

`nfo_type` 取值：`str((local_meta.get("nfo") or {}).get("nfo_type") or local_meta.get("nfo_type") or "").lower()`（`:579`）。

### 3.9 分支表 I · `infer_season_number`（`title_match.py:446-479`）

| # | 条件 | 结果 | 证据 |
|---|---|---|---|
| I1 | `is_season_folder(folder_name)` 且 `re.search(r'\d+', folder_name)` 命中 | 第一个数字串的 `int` | `:448-451` |
| I2 | `is_season_folder` 且 `folder_name.strip().lower() ∈ {"specials","special"}` | `0` | `:453-454` |
| I3 | `folder_path` 非空：对 `Path(folder_path).parts[:-1]` **倒序**找季节目录，命中同上 | 数字或 `0` | `:456-464` |
| I4 | `data["tmdb_type"] == "tv"` 且 `seasons` 中恰好 1 个合法 `season_number`（`int` 且 `>= 0`） | 该季 | `:465-472` |
| I5 | 上述不成立且 `existing_season is not None` | `existing_season` | `:473-475` |
| I6 | 取 `numbered` 中第一个 `> 0` | 该季 | `:476-478` |
| I7 | 没有正季 | `1` | `:478` |
| I8 | `tmdb_type != "tv"` | `None` | `:479` |

`is_season_folder` 用 `SEASON_PATTERN.match`（**只匹配开头**），模式为 `(?i)^(?:S(?:Season)?[-\s]*\d{1,3}|第\s*\d{1,3}\s*[季期]|Cour\s*\d{1,2}|Specials?)`（`:45-47`, `:442-443`）。实测 `"S01E02"` → `True`（季节 1，因为第一个数字串是 `01`），`"Season 4 Specials"` → `True` 且推断为 `4`（先命中 I1），`"sp"` → `False`。

### 3.10 默认值与常量

| 常量 | 值 | 出处 | 内部策略？ |
|---|---|---|---|
| `LANGUAGE_TAGS` | 17 项 | `anime_naming.py:8-11` | 是（不可配置） |
| `_TECH_EXACT` | 37 项 | `anime_naming.py:32-41` | 是 |
| `is_year_token` 区间 | `1888..2099` | `anime_naming.py:53` | 是 |
| 集号上下界 | `0 < n < 10000` | `anime_naming.py:99,109,120` | 是 |
| 括号候选基础分 / 加分 | `50 / +20 / +20` | `anime_naming.py:133-137` | 是 |
| `RELEASE_GROUP_TOKENS` | 10 项 | `title_match.py:50-52` | 是 |
| `SKIP_DIRS` | 4 项 | `title_match.py:78` | 是 |
| `VIDEO_EXTS` | 11 项 | `title_match.py:79` | 是 |
| `title_matches` 子串阈值 | 4 | `title_match.py:301` | 是 |
| CJK 子串阈值 | 2 | `title_match.py:308` | 是 |
| romaji 阈值 | 3 | `title_match.py:315` | 是 |
| alpha 阈值 | 4 / 0.75 / min 2 | `title_match.py:322,331` | 是 |
| `_is_useful_search_query` 阈值 | CJK ≥2 / alpha ≥3 | `title_match.py:384,386` | 是 |
| `has_local_data` 封面长度阈值 | 64 | `title_match.py:507` | 是 |
| `infer_tmdb_media_type` 判定差 | 2 分 | `title_match.py:609,611` | 是 |
| `_first_tmdb_token` 标签序列 | `folder, parent, filename, title, code, search`，超出用 `default_label`（默认 `"candidate"`） | `title_match.py:160-166` | 是 |

### 3.11 空值处理

| 输入形态 | 行为 | 证据 |
|---|---|---|
| `parse_anime_filename("")` | `clean_title=""`、`episode=None`、`display_title=""` | `anime_naming.py:212-217` |
| `encode`：`(value or "")` 用于所有单值入参 | `None` 与 `""` 等价 | `anime_naming.py:29,45,50,57,86,90,94`；`title_match.py:96` |
| `title_matches(..., folder_name="")` | `clean_folder_name("")` 为 `""` → F2 返回 `False` | `:294-295` |
| `extra_aliases=None` / `fallback_names=None` | 视为 `[]` | `title_match.py:414-415,423` |
| `movie_row.get("local_metadata")` 为 `None`/`""`/`"{}"` | `_meaningful_local_metadata` → `False` | `:484-485` |
| `local_metadata` 是非 dict 的 JSON（如 `"\"str\""`、`"[]"`、`"null"`） | `False` | `:492-493` |
| `code=None` vs `code=""` | F8 都跳过（`if code:`） | `:334` |
| `_dedupe_queries` 中空串 / 纯空白 | 跳过 | `:401-403` |
| `seen == name`（`generate_keyword_queries`） | 返回 `[]` | `:392-393` |

### 3.12 时间与时区

**完全不依赖时间**。没有 `datetime`、`time`、`mtime` 引用。金标脚本仍然固定 `TZ=UTC`（08 §3 要求），只是为了避免 `Path`/`str` 行为受环境影响。

### 3.13 并发

**无锁、无信号量、无共享状态**。两个模块都是纯函数；`title_match.py:114` 在 `extract_tmdb_token_from_name` 内部 `from .config import logger` 并 `logger.warning`（`:113-115`），这是唯一的全局副作用（日志）。**Rust 侧要保留这条 warning 的触发条件**：`len(matches) > 1`，文案为 `Multiple TMDB ID tokens found in '<text>', using the first`。

### 3.14 排序与分页

无分页。排序只有两处：
1. `anime_naming.py:140` `sorted(candidates, key=lambda item: -item[0])[0][1]` — 分数降序、同分保持插入顺序（`sorted` 稳定）。
2. `title_match.py:118` `sorted(matches, key=lambda item: (item[0], item[1]))[0]` — 先按 `start`，再按类型序号（`explicit=0` 在 `unknown=1` 前）。

---

## 4. 数据读写

**无数据库、无文件写入、无网络。** 唯一的读取是 `_count_video_files_in_dir`（`title_match.py:526-534`）：

```python
folder = Path(path).parent
files = [p for p in folder.iterdir() if p.is_file() and p.suffix.lower() in VIDEO_EXTS]
names = " ".join(p.stem for p in files)
has_episode_pattern = bool(EPISODE_HINT_PATTERN.search(names))
return len(files), has_episode_pattern
```

- `folder.iterdir()` 的**顺序即文件系统返回顺序**，但结果只依赖 `len(files)` 和 `" ".join(...)` 的**内容**；`EPISODE_HINT_PATTERN.search` 是存在性判断，因此**顺序不影响结果**（`names` 的拼接顺序不影响 `search` 的真假，只会影响匹配位置）。
- `OSError`（含 `FileNotFoundError`、`PermissionError`）→ `(0, False)`（`:530-531`）。
- Rust 对应：`std::fs::read_dir`；错误一律映射为 `(0, false)`。
- **E3 建议**：把这个函数从 `mt-localmeta` 的纯函数集合中拿出来，改由调用方注入 `(count, has_episode)`，这样 `mt-localmeta` 保持 100% 纯函数、便于单测（`infer_tmdb_media_type` 的 12 个加分项里只有它依赖 I/O）。

---

## 5. 边界与异常

**没有任何异常路径**。5 个 `try/except` 全部兜底：

| 位置 | 捕获 | 返回 |
|---|---|---|
| `anime_naming.py:49-52` | `ValueError`（`int()` 失败） | `False` |
| `title_match.py:125-128` | `(TypeError, ValueError)`（`int()` 失败） | `None` |
| `title_match.py:488-491` | `(json.JSONDecodeError, TypeError)` | `False` |
| `title_match.py:527-531` | `OSError`（`iterdir`） | `(0, False)` |
| `title_match.py:543-546` | `(json.JSONDecodeError, TypeError)` | `{}` |

其它边界：

| 场景 | 行为 | 证据 |
|---|---|---|
| 超长文件名（250 字符） | 无长度限制，正则照常匹配 | 金标 `Show.xxxx…` 用例 |
| 非法 UTF-8 | Python `str` 入参，调用方解码；本模块不做解码 | — |
| 空目录 / 不存在的目录（`_count_video_files_in_dir`） | `(0, False)` | `title_match.py:530-531` |
| `folder_levels` / `path` 为 `None` | `str(movie.get(...) or "")` | `title_match.py:553-554` |
| `seasons` 里 `season_number` 是字符串 | 不算 `numbered`（`isinstance(..., int)`） | `title_match.py:468-470` |
| `candidate_names` 含 `None` | 被过滤 | `title_match.py:552` |
| `_LEADING_GROUP_RE` 超宽（>80 字符的组名） | 不剥，原样保留 | `anime_naming.py:16` |
| `_BRACKET_RE` 超宽（>120 字符） | 不匹配，原样保留 | `anime_naming.py:17` |

---

## 6. 可疑行为（是否改动由总协调决定，先登记为 DIFF「待批准」）

**重要前提**：按 ADR-002 和 06 §2，**批准前一律按 Python 原有行为实现**。下表每一行都在金标里被**原样固定**（金标记录了 Python 的当前输出），Rust 若要改，必须先把状态从「待批准」改为「已批准」并更新对应金标。

| # | 现象 | 证据 | 建议 | DIFF 编号 |
|---|---|---|---|---|
| D-01 | `extract_code` 会把 `x264` / `x265` / `h264` / `h265` 识别成番号：`CODE_PATTERN` 没有 `\b` 或 lookaround，`x264` → `"X2-64"`，`h264` → `"H2-64"`，`Movie.2020.1080p.x265-GROUP` → `"X2-65"`。同一文件的 `extract_jav_code` 不会这样（有 lookaround），两个入口结论不一致。 | `title_match.py:18,175-182`；实测 `extract_code("Show.x264.mkv") == "X2-64"`、`extract_code("h264") == "H2-64"` | Rust 保留现状，等 E3 与 catalog 车道一起评估是否要加词表黑名单（编码器名属于 `_TECH_EXACT`，但 `CODE_PATTERN` 路径不看它） | DIFF-031 |
| D-02 | 括号体里的组合技术标签不被 `is_technical_tag` 认识，因而被当成"标题文字"保留：`clean_anime_title("[G] Show [01][DDP5.1].mkv")` → `"Show DDP5 1"`；`Show.TrueHD7.1` → `"Show TrueHD7 1"`；`Show.DTS-HD.MA.5.1` → `"Show -HD MA 5 1"`。 | `anime_naming.py:71-72`（`{1,3}` 要求整个 compact 串只由音频 token 组成）、`:32-41`（`_TECH_EXACT` 无 `ddp51`/`truehd71`）、`:154-160` | Rust 保留现状；建议后续把 `ddp\d?(?:[\s_]*\d+)?` 这类组合加入技术词表（与 `MEDIA_NOISE_PATTERN` 已覆盖的范围一致） | DIFF-032 |
| D-03 | `extract_jav_code` 在番号**紧跟在空白之后**时直接放弃：`extract_jav_code("hello ABP-123")` → `None`，而 `"ABP-123 hello"` → `"ABP-123"`、`"hello ABP123"` → `"ABP-123"`。原因是 `title_match.py:188-189` 的 `isspace()` 守卫，它只在有 lookbehind 的第一模式上生效，紧凑模式（第二模式）不受影响。 | `title_match.py:185-194` | Rust 保留现状（金标已固定这三个用例）；这是 `is_javdatabase_policy` 下"文件夹名 ⇒ 番号"判定的一部分，改动会影响 Javdatabase 命中率 | DIFF-033 |
| D-04 | `remove_tmdb_id_token("Inception [tmdbid=27205][1080p]")` → `"Inception [1080p"`（**丢了右括号**）。`TMDB_BRACKET_PATTERN` 连同 `[tmdbid=27205]` 的方括号一起吃掉，留下 `[1080p]` 的右括号落单，随后的 `[\[\(\{]\s*[\]\)\}]` 只清空括号对。`clean_folder_name` 因此得到 `"inception [p"`。 | `title_match.py:30-32,234,238-242,246-250` | Rust 保留现状并在 DIFF 里注明；修的话要在 `remove_tmdb_id_token` 尾部补一次"孤立括号清理"，属行为变更 | DIFF-034 |
| D-05 | `clean_folder_name` 的 `re.sub(r'\(?\d{4}\)?', '', name)` 会**吃掉任意 4 位连续数字**，包括片名里的数字：`"2001.A.Space.Odyssey"` → `"a space odyssey"`、`"1917.2019.1080p"` → `"p"`、`"Blade.Runner.2049"` → `"blade runner"`。副作用是 `title_matches("1917", "1917 (2019)")` → `False`。 | `title_match.py:247`；实测三例 | Rust 保留现状（金标已固定）；这条对数字片名（1917、2001、2049）有实际误判风险，建议单独提 CCR 评估"只删 1888..2099 的年份" | DIFF-035 |
| D-06 | `EPISODE_HINT_PATTERN` 的 `\[\s*\d{1,4}\s*\](?=\[[^\]]+\])` 分支用 `sub(' ')` 替换时只替换方括号部分，**残留右侧方括号**：`"[01][02]"` → `" [02]"`；`"[1][2][3][4]"` → `"   [4]"`。`clean_folder_name("[01][02]")` → `"02"`。 | `title_match.py:37-41,251,363` | Rust 保留现状；这是最容易被"顺手修掉"的一处，**必须逐字复现**（见 §7.4：这条规则的正确改写要用手工游标，不能用捕获组回填） | DIFF-036 |
| D-07 | `TMDB_MALFORMED_PATTERN` 会误删正常词：`remove_tmdb_id_token("The tmdb Show")` → `"The Show"`、`"Show tmdbm"` → `"Show"`、`"tmdb=abc"` 保持原样（`=` 后不是边界字符，所以不匹配）。 | `title_match.py:33,237`；实测三例 | Rust 保留现状。该模式本意是清理"有 tmdb 前缀但没有 ID"的残渣，代价是把英文单词 `tmdb` 当噪声 | DIFF-037 |
| D-08 | `strip_known_extension` 只剥**最后一层**后缀：`"Show.S01E05"` → `"Show"`（集号被当后缀剥掉，`extract_episode_number` → `None`）；`"Show.EP05"`、`"Show.第5话"` 同理。因此**不带扩展名的文件名会丢集号**，而带 `.mkv` 的正常。 | `anime_naming.py:78-82,114`；实测 | Rust 保留现状；`scanner.py:139` 传的是 `mf.name`（带扩展名），所以生产路径不受影响，但 `subtitles.py:578` 的 `_extract_episode_number(name)` 可能收到不带扩展名的 stem | DIFF-038 |
| D-09 | `_LANGUAGE_SUFFIX_RE` 的 `$` 在**末尾单个 `\n` 之前**也成立（Python 语义），所以 `strip_language_suffix("Show.zh\n")` → `"Show\n"`（保留了换行），而 `"Show.zh\r\n"` → 原样返回（`\r\n` 不是单个 `\n`，`$` 不在 `\r` 前匹配）。Rust `regex` 的 `$` 默认**只在末尾匹配**，语义不同。 | `anime_naming.py:13-15,85-86`；实测 | Rust 侧必须显式选择：用 `(?m)`/`\z` 或手工裁剪尾部 `\n`。金标已固定该行为。**这是 lookaround 之外最容易被忽略的语义差异** | DIFF-039（或按"实现约束"处理） |
| D-10 | `_strip_search_noise` 只做一次 `MEDIA_NOISE_PATTERN.sub`，但同一模式在 `:366` 和 `:369` 各调用一次（中间夹了分隔符替换），能清理 `Show.1080p.x265-GROUP` 这类"分隔符夹噪声"。`MEDIA_NOISE_PATTERN` 带 `(?ix)`，`re.VERBOSE` 下**空白被忽略**，所以该模式里所有 `\s` 都必须显式写成 `[\s]` 或 `\_`，Rust `regex` 的 `(?x)` 语义一致，但要小心移植时误删。 | `title_match.py:53-68,366,369` | Rust 保留现状；实现时**必须**保持 `(?x)`（建议直接内联到 `(?ix…)` 并用 `regex::RegexBuilder::verbose(true)`） | DIFF-040（实现约束，非行为变更） |
| D-11 | `extract_romaji` 的字符类是 `[a-zA-Z'']{2,}`（`''` 是同一个 `'` 写了两遍），并且 `re.findall` **不要求词边界**：`"Aliens"` → `"aliens"`，`"Alien"` → `"alien"`，所以 F6 的子串策略会让 `title_matches("Aliens", "Alien")` → `True`（"续集撞名"）。 | `title_match.py:280-282,313-317`；实测 `title_matches("Aliens","Alien") == True` | Rust 保留现状 | DIFF-041 |
| D-12 | `has_local_data` 的封面判断是 `len(str(cover)) <= 64 or Path(str(cover)).exists()`：**长度 ≤64 的封面路径即使文件不存在也算有封面**。64 是 `data/covers/<32 hex>.jpg` 一类路径的长度阈值。 | `title_match.py:504-508`；实测 `"a"*64` → `True`，`"a"*65`（不存在）→ `False` | Rust 保留现状（这是"路径形态 vs 真实存在"的启发式） | DIFF-042 |
| D-13 | `generate_keyword_queries` 在 `clean == name` 时返回 `[]`，意味着**已经干净的名字不产生任何查询**；`build_search_queries` 依赖另外两个 `_strip_search_noise(...)` 分支兜底。 | `title_match.py:390-394,429-431` | Rust 保留现状 | DIFF-043 |
| D-14 | `#` 与 `＃` 的集号规则 `[#＃]\s*(\d{1,4})\b` 在 `\b` 处依赖 Unicode 词边界：`"Show #04 05"` → 4；但全角数字 `＃０１` 也命中（`\d` 是 Unicode 的）。 | `anime_naming.py:24,97`；实测 `extract_episode_number("Show ＃０１.mkv") == 1` | Rust 保留现状；`\b` 的 Unicode 语义要与 Python 对齐（§7.7） | DIFF-044 |

---

## 7. 正则改写（ADR-004 硬约束）

### 7.0 实测清点

| 文件 | `re.<fn>(` 出现次数 | 编译后 pattern 的 `.sub/.search/...` 调用 | 其中 lookaround 行数 | lookaround 出现次数 |
|---|---|---|---|---|
| `backend/app/anime_naming.py` | **29**（`compile` 11、`fullmatch` 7、`match` 1、`sub` 10） | **14**（`sub` 11、`search` 2、`finditer` 1；涉及 11 个编译常量 + 小写变量 `pattern` 1 次） | **0** | **0** |
| `backend/app/title_match.py` | **47**（`compile` 20、`sub` 22、`search` 2、`split` 1、`findall` 1、`escape` 1） | 33（`sub` 14、`search` 15、`finditer` 2、`match` 2；20 个编译常量中 17 个被用到） | **5** | **8** |

> **口径说明（任务卡写 45，实测 47）**：`title_match.py` 里 `re.<fn>(` 的**文本出现次数是 47**，其中 `re.escape` 1 次（`:367`，位于一个 `re.sub` 的字符串拼接里，同一行有 2 个 `re.` 前缀）→ 含 `escape` 的行数 46、不含 `escape` 的匹配语义调用 **46**。任务卡记的 45 与实测 47 差 2，可解释为"数的是不含 `re.escape` 的行数（46）再漏 1 行"或"数的是不含 `escape` 的调用数（46）"。**以本表的 47（文本口径）/ 46（匹配语义口径）为准**；差异本身不影响 lookaround 的 5 行 / 8 次结论。

**全 `backend/app` 范围**（`python3.11` 逐行扫描 `\(\?[=!<]`）：

| 文件 | lookaround 行 | 出现次数 | 归属 |
|---|---|---|---|
| `backend/app/title_match.py` | 5 | 8 | **B1（本卡）** |
| `backend/app/subtitles.py` | 3 | 5 | B7 |
| `backend/app/tmdb.py` | 2 | 2 | B4 |
| **合计** | **10** | **15** | |

具体行：
- `title_match.py:21`（2）、`:24`（2）、`:33`（1）、`:40`（1）、`:70`（2）
- `subtitles.py:583`（1）、`:606`（2）、`:608`（2）
- `tmdb.py:576`（1）、`:751`（1）

`07-workstreams.md:60` 写的是「10 处 lookaround」。实测：**本卡 5 行 / 8 次**，全库 **10 行 / 15 次**。数字 10 恰好等于**全库的行数**，推测规划时按全库行数记到了 B1 头上。**本卡不修改 07-workstreams.md**（规划文档，改动走确认流程），差异记录在本文 §0 与 `lanes/B/B1.md`。

**ADR-004 硬约束**：只用 `regex` crate，**禁止 `fancy-regex`**。下面每一处都给出（a）等价改写、（b）实现要点、（c）**朴素改写为什么错**（有反例）、（d）证据。

> 所有等价性断言都可用 `python3.11 -I tools/golden/naming_rewrites.py` 复跑（8 771 条串，含金标全量 + 确定性随机 fuzz，seed 20251021）。该脚本同时验证"正确改写"逐字节等于 Python，并断言"朴素改写"至少在一条串上分歧。

### 7.1 `title_match.py:21` JAV_EXPLICIT_CODE_PATTERN

```python
(?i)(?<![A-Z0-9])([A-Z]{2,}\d*)[-_](\d{2,6})(?![A-Z0-9])
```

**用到的接口**：只有 `.search()`（`title_match.py:186`），并且只看**第一个**匹配。

**改写（Rust）**：拆成"骨架正则 + 手工边界检查 + 自己的搜索循环"。

```
骨架：  (?i)([A-Z]{2,}\d*)[-_](\d{2,6})
边界：  左边界 ok  当且仅当 start == 0 或 text[start-1] ∉ BLOCK
        右边界 ok  当且仅当 end == len  或 text[end]   ∉ BLOCK
        BLOCK = [A-Za-z0-9] ∪ {'İ','ı','ſ','K'(U+212A)}      // 见 7.7
循环：  从 pos=0 找骨架；若边界不成立，pos = match.start() + 1 继续找
```

**为什么必须自己写循环**：`regex` crate 的 `find_at` 从固定位置开始，而"这次不成立、下次从下一个字符再试"是 lookbehind 的语义。直接用 `find_iter` 只会返回**骨架**的首个匹配，边界检查失败后无法回退。

**朴素改写为什么错**：直接去掉 lookaround（`(?i)([A-Z]{2,}\d*)[-_](\d{2,6})`）在金标 8 771 条串中**有 12 条分歧**，例如 `1pondo_123456.mp4`（Python 因左侧是数字 `0` 而拒绝，朴素版接受）。这 12 条恰好是**真实片名**（`Hello_pack_123.mp4`、`ABP-123_1080p.mp4` 类型的下划线命名）。

**等价性证据**：`tools/golden/naming_rewrites.py` 的 `L1` 用例（span + 两个捕获组逐条比对），8 771 条串 0 失败。

### 7.2 `title_match.py:24` JAV_EXPLICIT_COMPACT_CODE_PATTERN

```python
(?i)(?<![A-Z0-9])([A-Z]{2,})(\d{3,6})(?![A-Z0-9])
```

改写方式与 7.1 完全相同（同一套 `BLOCK` 与循环）。**注意**：7.1 与 7.2 是两个独立的模式，`_extract_explicit_jav_code_raw`（`:185-194`）先试 7.1、再试 7.2，**并且 7.1 命中后还有 `isspace()` 守卫**（见 D-03）：

```python
match = JAV_EXPLICIT_CODE_PATTERN.search(name)
if match:
    if match.start() > 0 and (name[match.start() - 1] or "").isspace():
        return None          # ← 不再尝试 7.2
    return _format_code_match(match)
match = JAV_EXPLICIT_COMPACT_CODE_PATTERN.search(name)
...
```

Rust 侧必须**逐字保留**这个提前返回：`extract_jav_code("hello ABP-123")` 是 `None`，不是退到 7.2 去命中 `ABP123`（实测 `extract_jav_code("hello ABP123") == "ABP-123"`，但 `"hello ABP-123"` 是 `None`）。

**等价性证据**：`tools/golden/naming_rewrites.py` 的 `L2` 用例（span + 两个捕获组逐条比对），8 771 条串 0 失败；**朴素改写在该串集上错 14 条**（Python 因 `(?!...)` 拒绝的输入被朴素版接受）。

### 7.3 `title_match.py:33` TMDB_MALFORMED_PATTERN

```python
(?i)\btmdb(?:id)?[\s:=._-]*(?:movie|tv|m|t)?[\s:=._-]*(?=$|[\s\]\)\}\-_])
```

**用到的接口**：只有 `.sub(" ", clean)`（`title_match.py:237`）。

**难点（必须写清楚，这是最容易做错的一处）**：尾部是**两个** `[\s:=._-]*` 夹一个可选限定词，而且 `$` 原本在 lookahead 里。Python 的回溯顺序是：先把第二个 `*` 吃满，再逐个吐字符去满足 `(?=...)`；`(?=...)` **向前看**，所以它匹配的字符**不被消费**。这意味着：

- 匹配跨度**永远停在**某个 `[\s\]\)\}\-_]` 字符**之前**（或串尾），那个字符留给后续文本；
- 但 `.sub` 替换时，那个字符**不在**匹配内，所以**保留在输出里**。实测：`TMDB_MALFORMED_PATTERN.sub(" ", "tmdb-x")` → `" -x"`（`-` 保留，`tmdb` 变空格）；`"tmdb "` → `" "`（空格被 `*` 吃进匹配，因为 `*` 在 `(?=)` 之前）。

**改写（Rust）——"贪心吃满 + 逐步回退到最近的合法边界"**：

```
骨架：  (?i)\btmdb(?:id)?[\s:=._-]*(?:movie|tv|m|t)?[\s:=._-]*
结束：  body 匹配到 [s, e0] 后，从 e0 向前回退到第一个 e，
        使 e == len(text) 或 text[e] ∈ TAIL = { [\s] , ']' , ')' , '}' , '-' , '_' }
        若回退到 e == s 仍不满足，本次丢弃，pos = s + 1
替换：  把 [s, e) 换成 " "（TAIL 字符不在替换范围，自动保留）
```

`tools/golden/naming_rewrites.py:l3_spans` 实现了**完整的 Python 回溯顺序**（逐关键字给字符），在 23 823 条精心构造的串上与 Python `finditer` **0 分歧**；上面这个简化的"回退"版在同一批串上也 0 分歧（实测，见 `lanes/B/B1.md` 的命令记录）。**E3 实现时建议直接用完整版**，语义更容易论证。

**朴素改写为什么错**：`(?:([\s\]\)\}\-_])|$)` 把边界字符捕获进组再回填，虽然在 `sub` 上**恰好等价**（实测 0 分歧，因为回填字符与保留字符相同），但在 `finditer` 的**跨度**上错了 **847 条**（跨度不同 → `\b` 等后续处理的位置会漂移）。更危险的是把它改写成 `$`（不加 `(?m)`）：`$` 在 Rust 里只在串尾匹配，而 Python 的 `$` 还能在**末尾单个 `\n` 之前**匹配。实测 Python `TMDB_MALFORMED_PATTERN.sub(" ", "tmdb\n")` → `" "`（整个 `"tmdb\n"` 都被替换），而 Rust `$` 版本会留在 `"\n"`，于是输出不同。

**额外语义点**：Python 的 `$` 在 `"tmdb\n"` 上匹配 `0..4`，lookahead `(?=$)` 成立，所以 `"tmdb"` 被消费、`"\n"` 保留 → `sub` 结果 `" \n"`；但实测是 `" "`——因为 `[\s:=._-]*` 已经把 `"\n"` 吃进匹配了。**这两个 `*` 的顺序和贪婪性不能改**。

**等价性证据**：`naming_rewrites.py` 的 `L3-spans` 与 `L3-sub` 两组断言，0 失败。

### 7.4 `title_match.py:40` EPISODE_HINT_PATTERN 的 `[nn]` 分支

```python
\[\s*\d{1,4}\s*\](?=\[[^\]]+\])
```

**用到的接口**：`EPISODE_HINT_PATTERN` 既被 `.search()` 用（`:533,560,594,601,604`），也被 `.sub(' ', ...)` 用（`:251,363`）。所以改写必须同时满足"存在性"和"替换输出"两种语义。

**改写（Rust）——骨架 + 手工"下一个括号"检查 + 两个独立游标**：

```
骨架：  \[\s*\d{1,4}\s*\]
接受：  从 body 匹配的 end 处尝试匹配 \[[^\]]+\]；命中才接受
循环：  search_at 指向下一次 find_at 的起点；copied_upto 指向已输出的终点
        接受 → 输出 text[copied_upto..s] + " "，copied_upto = e，
                search_at = e（e > s 恒成立）
        拒绝 → search_at = s + 1（copied_upto 不动！）
```

**为什么必须两个游标**：`"[01] [02]"` 里第一个 `[01]` 被拒绝（后面是空格不是 `[`），若把 `search_at` 和"已复制位置"合成一个变量，拒绝时就会把 `[01]` 的 `[` 跳过、输出错位。实测朴素实现的失败样例：`"[01] [02]"` → Python `"[01] [02]"`（不替换），朴素版 `"02]"`（**吃掉了 `[01] `**）。

**朴素改写为什么错**：`\[\s*\d{1,4}\s*\](\[[^\]]+\])` 把 lookahead 变成捕获组再回填，在 `sub` 上错 **2 条**（`"[01][02][02]"` 类叠加用例，例如 `"＃[1080p]:A番[01][02][02]s\u3000"`：Python `"…番  [02]s\u3000"` vs 朴素 `"…番 [02][02]s\u3000"`），在 **span** 上错 **152 条**。原因：把 `[02]` 吃进匹配后，`find_iter` 的游标跳过它，于是相邻的 `[01][02]` 只能匹配到第一个；而 Python 的 lookahead 不消费 `[02]`，`[02]` 会**再作为候选**参与一次（但它后面没有 `[`，所以被拒绝——这就是残留 `" [02]"` 的来源）。**这条规则是整个 B1 里唯一一条"朴素改写连 `sub` 都不等价"的**，必须用上面的循环。

**真实命名可达的反例**（`sub` 层面）：`"[01][02][03]"` → Python `"  [03]"`、朴素 `" [02][03]"`；`"[01][02][03][04]"` → Python `"   [04]"`、朴素 `" [02] [04]"`；`"[01][01][x]"` → Python `"  [x]"`、朴素 `" [01][x]"`。三者都是"多个连续集号括号"的形态，在 `[01][02][1080p]` 这种"多集 + 多标签"的堆叠命名里真实存在。反过来，`"[01][Ma10p_1080p][x265]"` 这一形态两边**相同**——所以这条 bug 只在"连续两个以上纯数字括号"时暴露，更容易被漏测。

**等价性证据**：`naming_rewrites.py` 的 `L4-spans` 与 `L4-sub`，0 失败；另有 30 000 条 `[]0-9 ` 组合的对抗语料，0 分歧。

### 7.5 `title_match.py:70` STANDALONE_EPISODE_NUMBER_PATTERN

```python
(?<![a-zA-Z0-9_\u4e00-\u9fff\u3040-\u30ff])\b\d{1,3}\b(?!\d)
```

**用到的接口**：只有 `.sub(' ', clean)`（`title_match.py:371`）。

**改写（Rust）——骨架 + 两侧手工检查 + 手动替换**：

```
骨架：  \b\d{1,3}\b
接受：  左：start == 0 或 text[start-1] ∉ NOT5
        NOT5 = [A-Za-z0-9_\u4e00-\u9fff\u3040-\u30ff]
        右：end == len 或 !text[end].is_ascii_digit()   // 注意：(?!\d) 的 \d 是 Unicode 的
替换：  接受 → 输出 " "，否则原样复制
```

**关键点 1**：lookbehind 的字符类与 `\b` **大部分重叠但不完全**。穷举实测（U+0000..U+10FFFF）：只有在 `"\u304001"`、`"・01"`（U+30FB）等 **9 个码点**上两者结论不同（U+3040、U+3097..U+309C、U+30A0、U+30FB —— 它们既**不是** `\w`（所以 `\b` 认为边界成立）**又不在** lookbehind 的字符类里）。这 9 个码点导致 `_strip_search_noise("Show・01")` 保留 `"Show・01"`。**必须逐字复现**：Rust 侧的 NOT5 集合要照抄这个字符类，不能简化成 `is_alphanumeric()`。

**关键点 2**：`(?!\d)` 里的 `\d` 是 **Unicode** 的（Python `re` 对 `str` 默认）。Rust `regex` 的 `\d` 也是 Unicode，但**码点集合不同**：Python 3.11 的 `\d` 接受 **660** 个码点，Rust `regex 1.13` 接受 **760** 个（多出 100 个：U+10D40..U+10D49、U+116D0.. 等新增的 Nd 字符）。差异只在极端输入上出现。**建议**：不用 `\d`，改用**显式的 `[0-9]`**（因为这里的 `\d` 在 `(?!\d)` 里只用于"右边界是否还有数字"，而骨架里的 `\d{1,3}` 才是真正的数字匹配）。若要保持 Python 语义，骨架用 `\d`（Unicode）而右边界用 `[0-9]` 即可——但**这条需要 E3 用金标验证**，因为金标里没有这类冷门码点，属于 §7.7 的"已知未覆盖差异"。

**朴素改写为什么错**：`(?:^|([^…]))\b(\d{1,3})\b` 把前导字符吃进匹配再回填。在 `sub` 上**恰好等价**（0 分歧），但在**跨度**上错 **2 783 条**（因为前导字符被纳入匹配，`$0` 的跨度变大）。跨度不同的直接后果：如果将来有人用 `captures_iter` 同时取 `group(0)` 和位置做拼接，就会出现"字符被复制两次"或"被吞掉"。

**等价性证据**：`naming_rewrites.py` 的 `L5-spans` 与 `L5-sub`，0 失败。

### 7.6 五处改写汇总

| # | 位置 | 模式要点 | 改写策略 | 朴素改写错在哪（实测，`naming_rewrites.py` 8 771 条串） |
|---|---|---|---|---|
| 1 | `title_match.py:21` | `(?<![A-Z0-9])…(?![A-Z0-9])` | 骨架 + 手工边界集合 + 自己的搜索循环 | **12** 条分歧（`1pondo_123456.mp4`、`ABP-123_1080p.mp4` 等真实命名） |
| 2 | `title_match.py:24` | 同上（紧凑番号） | 同 #1，共用集合与循环；保留 `isspace()` 提前返回 | **14** 条分歧 |
| 3 | `title_match.py:33` | 尾部 `[\s:=._-]*(?=$|…)` | 骨架 + 回溯顺序枚举（或"回退到最近合法边界"） | **847** 条 span 分歧；`sub` 恰好等价但跨度漂移；把 `$` 写成 Rust `$` 还会丢 `\n` 语义 |
| 4 | `title_match.py:40` | `\](?=\[[^\]]+\])` | 骨架 + 手工"下一个括号"检查 + **双游标** | **152** 条 span 分歧 + **2** 条 `sub` 分歧（`[01][02][03]` 类堆叠） |
| 5 | `title_match.py:70` | 两侧 lookaround | 骨架 + 手工字符类检查 + 手动拼接 | **2 783** 条 span 分歧；`sub` 恰好等价 |

**不引入 `fancy-regex`**：以上五处全部只用 `regex` crate 的 `Regex::find_at` / `captures_at` / 手工循环，没有回溯型引擎。

### 7.7 与 Python `re` 的引擎级差异（不只是 lookaround）

这些差异**不影响** lookaround 改写，但会影响逐字节对齐，必须在 E3 里显式处理：

| 差异 | Python 3.11 | Rust `regex` 1.13 | 影响 | 处理建议 |
|---|---|---|---|---|
| `\d` 码点集合 | 660 个 Nd | 760 个 Nd（新增 Unicode 版本） | `０１`（全角）两边都接受；U+10D40 等冷门数字只在 Rust 命中 | 数字匹配显式写 `[0-9]`，或接受金标未覆盖的冷门差异（登记为已知约束） |
| `\s` 码点集合 | 29 个，含 `U+001C..U+001F` | 25 个，**不含** `U+001C..U+001F` | `\x1c` 在 Python 里是空白、在 Rust 里不是 | 若要完全一致，把 `\s` 换成显式集合；对真实文件名影响极小 |
| `(?i)[A-Z]` 折叠集 | 56 个码点，比 ASCII 多 `İ U+0130`、`ı U+0131`、`ſ U+017F`、`K U+212A` | 54 个，多 `ſ U+017F`、`K U+212A`（**不含** `İ`/`ı`） | `(?i)[A-Z]{2,}` 在 `"İssis-123"` 上 Python 命中、Rust 不命中 | 与 #1/#2 的 `BLOCK` 集合**必须**用到这四个码点（已写入 7.1） |
| `$` 语义 | 末尾 **及**末尾单个 `\n` 之前 | 仅末尾（无 multiline 时） | D-09 的 `strip_language_suffix("Show.zh\n")` | 显式在模式末尾用 `(?:\n)?` 或手工裁剪 |
| `\b` | Unicode `\w` 边界 | Unicode `\w` 边界（alphabetics + Nd + `_` + 连接符） | `EPISODE_HINT` 对 `番剧E05` 两边都不命中（`番` 是字母 → 不构成边界），一致 | 一般一致；冷门字母（如组合标记）需金标覆盖 |
| `(?x)` VERBOSE | 忽略未转义空白与 `#` 后注释 | 同 | `MEDIA_NOISE_PATTERN` 依赖它 | 用 `RegexBuilder::verbose(true)` 或把模式摊平成单行 |
| 空匹配推进 | `finditer` 前进 1 个字符 | `find_iter` 前进 1 个字符 | 一致 | — |

**已在金标中固定的引擎差异证据**：`anime_naming.tokens.json`（`is_year_token`、`_parse_episode_token`、`is_technical_tag` 的全角数字用例）、`title_match.cleaning.json`（`Ｅ`/`＃`/`Ｋ` 等输入）、`naming.constants.json`（3 张词表逐项）。

### 7.8 提醒：不在本卡范围的另外 5 处 lookaround

| 文件 | 行 | 模式 | 归属 |
|---|---|---|---|
| `subtitles.py` | 583 | `r'\[(\d{1,3})\](?=\[[^\]]+\])'` | B7（与 §7.4 同构，可直接复用本卡结论） |
| `subtitles.py` | 606 | `r'(?<![a-z0-9])zh[-_ ]?(?:cn\|hans\|sg)(?![a-z0-9])'` | B7 |
| `subtitles.py` | 608 | `r'(?<![a-z0-9])zh[-_ ]?(?:tw\|hant\|hk)(?![a-z0-9])'` | B7 |
| `tmdb.py` | 576 | `r'\[(\d{1,4})\](?=\[[^\]]+\])'` | B4（同 §7.4） |
| `tmdb.py` | 751 | `r'\[(\d{1,4})\](?=\[[^\]]+\])'` | B4（同 §7.4） |

**给 B4 / B7 的建议**：这三条 `\[(\d{1,4})\](?=\[[^\]]+\])`（含 `subtitles.py:583`）与 §7.4 是同一类，但**语义不同**：那里的捕获组是集号 `(\d{1,3})` / `(\d{1,4})`（要把数字提取出来），本卡的 §7.4 是 `(?:...)` 非捕获（只判断存在）。**不要**把 §7.4 的"双游标 + 替换空格"直接搬过去；它们需要在"骨架 + 手工检查"之后用 `captures_at` 取组 1。请在自己的 spec 里重新论证，本卡不为它们背书。

---

## 8. 金标说明

### 8.1 输入集合

`fixtures/golden/naming/inputs.json`（66 003 字节，sha256 `d79c9bad65414445611e219e7e046dd157736582a0707b2837dc67013684b726`），**477 条文件名**，七个来源：

| 组 | 条数 | 选取理由 |
|---|---|---|
| `repo` | 40 | 直接从冻结仓库的测试与文档里抄出来的真实文件名（`backend/tests/**`、`docs/**` 的字符串字面量），保证与现有测试语料同源 |
| `release` | 121 | 番剧/剧集发布组命名：LoliHouse、喵萌奶茶屋、VCB-Studio、SweetSub、Sakurato、桜都、澄空&华盟、极影、幻樱、动漫国、DBD-Raws、Ohys-Raws、Erai-raws、SubsPlease、EMBER、Moozzi2、Snow-Raws、UHA-WINGS、Beatrice-Raws、Judas、ASW、Skymoon-Raws、Airota、Anime Time、Kuramori、Yameii、Golumpa、TTGA 等，以及 `S01E01` / `S01E01E02` / `S01.E01` / `1x05` / `第5话` / `#05` / `Vol.02` / `[01v2]` / `[NCOP]` / `[01-12+SP]` 等集号变体 |
| `movie` | 74 | 电影命名：年份、分辨率、编码、`tmdbid=` / `tmdb-` / `TMDB:` / `tmdb.movie.` / `[imdbid-tt…]` 标签、编号片名（`1917`、`2001`、`2049`）、CJK 片名 |
| `jav` | 46 | JAV 番号命名：`ABP-123`、`ABP123`、`SSIS-001`、`FC2-PPV-…`、`1pondo_…`、`S2M-001`、`hhd800.com@ABP-123`、`[ThZu.Cc]ABP-123` 等 |
| `sidecar` | 20 | 字幕/音轨 sidecar：`.zh-CN.ass`、`.CHS.ass`、`.chs&cht.ass`、`.en.srt`、`简体中文.ass` 等 |
| `folder` | 49 | 文件夹名（季节目录、发布组目录、CJK、`K-ON!`、`Fate/stay night`、`STEINS;GATE` 等） |
| `edge` | 127 | 病态输入：空/空白/`.`/`..`、纯技术词、纯数字、`[01][02]`、`[tmdb]`、`tmdbm`、全角数字与全角字母、emoji、希伯来/西里尔/韩/天城文、组合附加符、`İ`/`K`、200/250 字符超长名、20 层嵌套括号 |

另有 **49 对** `title_match_pairs`、**20 条** `search_query_cases`、**15 条** `season_cases`、**18 条** `media_type_cases`、**20 条** `local_data_cases`、**23 条** token 用例、**34 条**技术标签用例、**13 条**年份用例、**26 条**语言标签用例。

**真实性说明**：`repo` 组 40 条是**逐字从仓库抓的**；其余三组是按各发布组的真实命名惯例构造的（发布组名、标签顺序、分辨率/编码写法都取自真实命名），**不是**从真实媒体库导出（本卡没有媒体库访问权限）。这一点在 `MANIFEST.json` 里不声明为"真实用户文件名"，只声明为"真实命名惯例语料"。

### 8.2 输出格式

14 个 JSON 文件 + `MANIFEST.json`，全部 `ensure_ascii=False`、`indent=1`、`sort_keys=True`、`\n` 换行：

| 文件 | 内容 |
|---|---|
| `anime_naming.parse.json` | 477 条 × `{input, origin, note, clean_title, episode, episode_label, display_title, is_episode, as_dict, stages{6 中间态}}` |
| `anime_naming.tokens.json` | `_parse_episode_token` / `is_technical_tag` / `_compact_tag` / `is_year_token` / `is_language_tag` / `strip_language_suffix` / `episode_label` |
| `anime_naming.patterns.json` | 31 个 pattern 的原文、flags、是否含 lookaround |
| `title_match.matching.json` | 49 对 × `title_matches` + 4 个中间提取（`clean_folder_name` / `cjk` / `romaji` / `alpha`） |
| `title_match.tmdb.json` | 477 条 × `token{id,media_type,raw,source_name,confidence}` + `extract_tmdb_ref/id` + `extract_imdb_id` + `remove_tmdb_id_token` |
| `title_match.code.json` | 477 条 × 6 个变体（`extract_code` 两种模式、`extract_jav_code`、两个 raw、`clean_jav_title`） |
| `title_match.cleaning.json` | 477 条 × `clean_folder_name` / `generate_folder_identifier` / `remove_tmdb_id_token` / `extract_cjk` / `extract_alpha` / `extract_romaji` |
| `title_match.search.json` | 20 条 × 7 个中间/最终结果 |
| `title_match.season.json` | 15 条 × `is_season_folder` + `infer_season_number` |
| `title_match.predicates.json` | 20 条 × `has_local_data` / `has_complete_scraped_data` / `_meaningful_local_metadata` |
| `title_match.media_type.json` | 18 条 × `inferred` + 完整 `debug`（含 `reasons` 顺序） |
| `title_match.hint_patterns.json` | 159 条（`names[::3]`）× 20 个 pattern × (`span`, `sub_space`) |
| `naming.constants.json` | 5 张词表逐项（排序后） |
| `title_match.dir_probe.json` | `_count_video_files_in_dir` 的 8 个用例（临时目录、固定文件名） |

> `hint_patterns` 用 `names[::3]` 而不是全量：全量会让单文件超过 `06-collaboration.md` §3 红线 12 的 1 MB 上限（实测 1.10 MB）。缩减后 366 KB，且同样的模式已被 `title_match.cleaning.json`（477 条全量）端到端覆盖。

### 8.2.1 `inputs.json` 是**手写**的，不由生成器产出

`fixtures/golden/naming/inputs.json` 是语料本身（不是产物），sha256 `d79c9bad…`。生成器只读它、不写它。它的构造方式是：从 `backend/tests/**`、`docs/**` 里抓字符串字面量（`repo` 组），再按各发布组的真实命名惯例补齐其余六组。**重跑生成器不会覆盖它**；如果要改语料，改这个文件后必须重跑生成器并更新本节的 sha256 与 §8.4 的两次输出。

（这条单独写出来，是因为我在重跑时曾用 `rm -f fixtures/golden/naming/*.json` 把它一起删掉，见 §8.5 第 2 条。）

### 8.3 生成命令

```bash
PYTHONPATH=backend TZ=UTC python3.11 -I tools/golden/naming.py --out fixtures/golden/naming/
```

`-I`（isolated）会忽略 `PYTHONPATH`，所以脚本自己把 `<repo>/backend` 插进 `sys.path`（`tools/golden/naming.py` 的 `_load_modules`）。`PYTHONPATH=backend` 保留在命令里只是为了与 08 §3 的模板保持一致。

### 8.4 两次生成的 sha256

见 `lanes/B/B1.md` 的「验证证据」一节（贴两次完整输出原文）。两次运行的全部 14 个文件 + `MANIFEST.json` + `inputs.json` 的 sha256 **完全一致**，`aggregate-sha256` 两次均为：

```
97e9130f52518dfc0c56b9fc59fd4069a8a3ab54e257b4c8bb37110a1b64ec45
```

### 8.5 草稿阶段的失败与修正（如实记录）

1. 第一版把 `hint_patterns` 跑全量 477 条 → 单文件 1 104 337 字节，**超过 1 MB 红线**。改为 `names[::3]`（159 条）→ 366 606 字节。
2. 我在重跑时执行了 `rm -f fixtures/golden/naming/*.json`，把**手写的** `inputs.json` 也删掉了（它不是生成器的产物），导致一次 `FileNotFoundError`。已重建 `inputs.json`（sha256 与删除前一致：`d79c9bad…`）并重新跑两次。**这条记录在此，避免后续 agent 误以为 `inputs.json` 是生成出来的。**
3. `tools/golden/naming_rewrites.py` 第一版在"朴素改写"断言上失败（L3/L5 的朴素版在 `sub` 上恰好等价），已改为分别断言 span 与 sub，并对每种朴素版断言"至少在一条串上分歧"。

---

## 9. 给 E3（实现者）的落地提示

1. **先按 `fixtures/golden/naming/*.json` 写对比测试**，一个 section 一个测试文件；`title_match.hint_patterns.json` 覆盖 20 个 pattern 的 `span` 与 `sub`。
2. **五个 lookaround 改写按 §7.1–7.5 的"骨架 + 手工检查"实现**，不要用 `fancy-regex`（ADR-004），也不要用 `regex` 的 `RegexBuilder` 试图模拟 lookaround（做不到）。
3. **`BLOCK` 集合必须含 `İ`/`ı`/`ſ`/`K`**（§7.1），否则 `(?i)[A-Z]` 的折叠集少两个码点。
4. **两个游标**（§7.4）是最容易写错的地方；建议写成通用函数 `scan_and_replace(body, accept, replacement)` 并单测。
5. `\d` / `\s` / `$` 的引擎差异按 §7.7 处理；金标里已固定 `\d` 的全角行为，`\s` 的 `U+001C..U+001F` 与 `\d` 的 100 个新增 Nd 码点**尚未被金标覆盖**，建议 E3 补测试或登记为已知约束。
6. `_count_video_files_in_dir` 建议改成注入式（§4），让 `mt-localmeta` 保持纯函数。
7. **保留 `title_match.py:113-115` 的 `logger.warning`**（多 TMDB ID token），文案逐字保留。
8. `AnimeNameInfo.as_dict()` 的键顺序（`clean_title, episode, episode_label, display_title`）和 `infer_tmdb_media_type` 的 `debug` 键顺序必须一致（JSON 输出按它序列化到 `local_metadata`，属 05-data-compat 的 JSON 列兼容范围）。

---

## 10. 待决 / 需要总协调确认

| # | 事项 | 建议 | 影响 |
|---|---|---|---|
| Q-1 | `07-workstreams.md:60` 的「10 处 lookaround」与实测（本卡 5 行 / 8 次；全库 10 行 / 15 次）不一致 | 由总协调决定是否修订 07，本卡**未改** | 影响后续对 B1 规模的估计 |
| Q-2 | D-01 至 D-14 十四条可疑行为是否批准修复 | 建议全部先按 Python 实现（DIFF 保持「待批准」），D-05（数字片名被吃）优先评估 | 影响 E3 的实现与金标更新 |
| Q-3 | `\d` / `\s` 的引擎级码点差异是否要逐码点对齐 | 建议先只在金标覆盖范围内对齐，冷门码点登记为已知约束 | 影响 E3 的工作量 |
| Q-4 | `_count_video_files_in_dir` 是否移出纯函数库 | 建议移出（调用方注入） | 影响 `mt-localmeta` 的 API 形状，属契约约定 |
