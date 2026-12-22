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
| DIFF-033 | 番号前是空白时，继续尝试无分隔符的写法 |
| DIFF-035 | 保留属于片名的四位数字：后面还有发行年份、位于开头且像年份、或在 2031–2099 之间。`title_matches` 和 `build_search_queries` 同时保留旧的清洗结果，不会漏掉原来能匹配的 |
| DIFF-042 | `has_local_data` 要求封面文件真实存在，由调用方传入检查函数 |

`extract_code` 会把 `x264` 识别成 `X2-64`，与 Python 相同；需要可靠番号时用 `extract_jav_code`。

## 与 Python 对照

```bash
cargo build --release -p mt-naming --example probe
python3 crates/mt-naming/tools/compare.py --count 20000 --seed 1
python3 crates/mt-naming/tools/compare.py --every-character
```

出现上表以外的差别时退出码为 1。
