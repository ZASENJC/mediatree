# mt-naming

文件名解析、番号提取、标题匹配、搜索词构造、季号与媒体类型推断。全部是纯函数，扫描和刮削共用。
行为以 `anime_naming.py`、`title_match.py` 为准，规格见 [naming.md](../../../docs/rust-refactor/specs/naming.md)。

## 写正则时要遵守的约束

`regex` 与 Python `re` 有几处不同，由 `py::PyRegex` 统一处理，新增模式请用 `py_regex!` 声明：

- `$` 写成 `(?m:$)`；后顾写成开头的命名组 `behind`，前瞻写成结尾的命名组 `ahead`。
- 忽略大小写时 Python 把 `i` 与 `İ`、`ı` 视为相同，`PyRegex` 会自动补上。
- 两边 `\w`、`\s` 的范围不同（组合符号、`①`、U+001C–1F）。匹配前先换成等长的替身字符，结果仍取自原文。
- 不要用 `(?x)`：Rust 会忽略字符类里的空格，Python 不会。

## 与 Python 的差别（均已批准）

| 编号 | 现在的行为 |
|---|---|
| DIFF-031 | `extract_code` 跳过编码器和分辨率名：`x264`、`H-264`、`HEVC-10bit`、`Ma10p`、`BluRay-1080p`。只看带数字的标签和真实存在的分辨率，`CR-123`、`H-123`、`SSNI-456p` 照旧算番号 |
| DIFF-032 | 音频标签可以带声道和 Atmos：`DDP5.1`、`DTS-HD.MA.5.1`、`AAC2.0`。声道前没有音频编码名就不算（`Area 5.1`） |
| DIFF-033 | 番号前是空白时，继续尝试无分隔符的写法 |
| DIFF-034 | `remove_tmdb_id_token` 保留成对的括号，只去掉落单的。开头的括号仍会剥掉，因为里面可能就是片名；`(2019)` 除外 |
| DIFF-035 | 保留属于片名的四位数字：后面还有发行年份、位于开头且像年份、或在 2031–2099 之间。`title_matches` 和 `build_search_queries` 同时保留旧的清洗结果，不会漏掉原来能匹配的 |
| DIFF-036 | 相邻的数字方括号一起去掉：`[01][02]`。`[01][片名]` 只去掉 `[01]` |
| DIFF-037 | `tmdb` 后面紧跟 `: = . _ -` 之一，或写成 `tmdbid`，才当作缺了编号的标记清理；单独的 `tmdb` 是片名的一部分 |
| DIFF-038 | 去掉“扩展名”会丢集号时，它就不是扩展名：`Show.S01E05` |
| DIFF-042 | `has_local_data` 要求封面文件真实存在，由调用方传入检查函数 |

每条在 `src/tests/diffs.rs` 有具名测试；因此与金标不同的值全部列在 `src/tests/approved.txt`。
`extract_code` 仍会把 `S01E05` 识别成 `S-01`，与 Python 相同；需要可靠番号时用 `extract_jav_code`。

## 与 Python 对照

```bash
cargo build --release -p mt-naming --example probe
python3 crates/mt-naming/tools/compare.py --count 20000 --seed 1
python3 crates/mt-naming/tools/compare.py --every-character
```

`tools/approved.py` 用 Python 另写了一遍上表的改动（DIFF-035 除外，只判断是否可能适用）。对照按编号统计差别，有解释不了的就以 1 退出。
金标目录里的 `inputs.json` 是生成金标用的输入，这里拿它作对照的种子；测试不读它，因为每份金标都带着自己的输入。
