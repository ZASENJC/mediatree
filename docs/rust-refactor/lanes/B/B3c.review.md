# B3c 评审

> 结论 **需修改**（CRITICAL 0 · HIGH 4 · MEDIUM 3 · LOW 1）。
> 评审分支 `claude/rv-b3c-ec9126`。被评审分支 `claude/rr-b3c-manual-bb5f7b`，初始 `96b681b`，交付前同步至 `f86047b`，共同基点 `rust-refactor` 的 `bedb64a`。
> 第 1 轮 · 2026-11-28 · 独立评审。专项评审 `security-reviewer`（只读取图、上传及离线边界）。

```text
$ git branch --show-current
claude/rv-b3c-ec9126
$ pwd
/Volumes/STU/Code/mediatree/.claude/worktrees/rv-b3c-ec9126
$ git log --oneline rust-refactor..HEAD
96b681b docs(B/B3c): 固定手动刮削与封面写入规格及离线金标
```

48 例离线金标可原样复现，11 条路由的常规请求与前端字段基本对得上。D3d 照抄异步 UPDATE 会覆盖用户稍后上传的封面。E10b/E11 还需明确手动回退链、封面候选的实际来源和远程图片接收条件。四项合并前修改及验收办法见 §4。

## 1. 十步检查

| 步骤 | 结果 | 证据 |
|---|---|---|
| 1 越界 | 通过 | `git diff --stat rust-refactor...HEAD` 初次 `20 files changed, 8923 insertions(+)`，同步后 `21 files changed, 9220 insertions(+)`。仅 B3c 的 spec、卡、脚本、16 个新增金标、09 及授权的规则文件。 |
| 2 篡改与提交说明 | 通过 | `git diff --name-status rust-refactor...HEAD` 中旧文件只涉及 09 和补录的规则。09 在原第 93 行后追加 8 行，规则在原第 1363 行后追加 96 行。两次 `git log --format=%B rust-refactor..HEAD` 仅有 §2 的两个标题。`git diff --name-only 7975fff HEAD -- backend/app` 无输出。 |
| 3 无令牌双跑 | 通过 | §2.1。空环境启动，脚本内部只给回放用的占位值。两次与已提交目录逐字节相同，临时目录已清理。 |
| 4 Python 抽查 | 有缺口 | §3.1 的 24 条由固定种子抽出，核实实际代码后，再对整张卡作定向补查。 |
| 5 路由和前端消费 | 需修改 | §3.2，含验证先后顺序、实际响应信封、源名、缺省值与数据源缓存。 |
| 6 三条 artwork 命令 | W1 需修改 | §3.3。W2/W3 写列和普通行筛选明确。W1 缺少延迟消费时保护新封面的条件。 |
| 7 待批准差异 | 8 条冻结描述有依据 | §3.4 区分实测、函数探针与 SQL 证据。当前全部 `refuse-pass`。 |
| 8 与 B3a/B3b 的交接 | 有重叠 | §3.5。B3a 未给出两种手动入口的完整链选择。B3b 的 072 与 087 指向同一操作。 |
| 9 同步规则并复验 | 通过 | §2.2。初始缺 8 条，`f86047b` 已补齐。默认检查和 `--coverage` 均退出 0，仅有原有的 2 条警告。 |
| 10 放行结论 | 需修改 | §4。未执行 Rust 编译、kill 或热替换演练，本卡交付物为 Python 行为规格与证据，D3d/E10b/E11 尚待实现。 |

## 2. 独立执行记录

### 2.1 离线生成与文件比对

`MANIFEST.json:14` 的命令只替换 `--out`。以下是实际执行的生成及比对主体，目录摘要覆盖文件名及各文件字节，包含清单本身。

```bash
set -eu
b3c_out=$(mktemp -d -t rv-b3c)
trap 'rm -rf "$b3c_out"' EXIT
export PATH="$HOME/.local/share/uv/python/cpython-3.11.15-macos-aarch64-none/bin:$PATH"
for run in first second; do
  env -i PATH="$PATH" TZ=UTC MT_NET_OFFLINE=1 python3.11 -I tools/golden/metadata_manual.py --out "$b3c_out/$run"
done
diff -rq "$b3c_out/first" "$b3c_out/second"
diff -rq "$b3c_out/second" fixtures/golden/metadata_manual
python3.11 -I - "$b3c_out" <<'PY'
from pathlib import Path
from hashlib import sha256
import sys
for folder in [Path(sys.argv[1])/'first', Path(sys.argv[1])/'second', Path('fixtures/golden/metadata_manual')]:
    files = sorted(folder.iterdir())
    index = ''.join(f'{sha256(p.read_bytes()).hexdigest()}  {p.name}\n' for p in files)
    print(folder.name, len(files), sha256(index.encode()).hexdigest())
PY
```

输出原文节选。两个 `diff -rq` 均无输出且退出 0。两轮各有一次预期的未知库和禁用库 WARNING。

```text
48 cases, {'hit_count': 33, 'miss_count': 0}, /private/var/folders/xb/v85z8m9n7lj_3w5qsrf1hk1r0000gn/T/rv-b3c.ybsoQd9uWo/first
48 cases, {'hit_count': 33, 'miss_count': 0}, /private/var/folders/xb/v85z8m9n7lj_3w5qsrf1hk1r0000gn/T/rv-b3c.ybsoQd9uWo/second
first 16 854467c6ae9252c2b213ec3e3ca4a70199efe358347c9b32dbfd130c038acbc1
second 16 854467c6ae9252c2b213ec3e3ca4a70199efe358347c9b32dbfd130c038acbc1
metadata_manual 16 854467c6ae9252c2b213ec3e3ca4a70199efe358347c9b32dbfd130c038acbc1
```

与 `lanes/B/B3c.md:138-145` 的用例数、回放命中数和目录摘要一致。生成器在 `tools/golden/metadata_manual.py:636-648,720-746` 屏蔽 dotenv、禁止实时回退及 DNS/套接字出站，运行数据使用私有临时库。`Observer.case` 在 `:307-311` 要求所有 ASGI 响应都能解析为 JSON，因此当前金标本身无法收录下节实测的纯文本 500。

### 2.2 同步与差异验证

```text
$ python3.11 -I tools/golden/validate_diff_rules.py
```

`96b681b` 的失败输出原文节选，退出 1。

```text
ERROR: coverage: DIFF-080 (文件夹换封面下载失败仍覆盖旧键) has no rule
ERROR: coverage: DIFF-081 (单片 URL 换封面保存缓存文件路径) has no rule
ERROR: coverage: DIFF-082 (应用候选时 null 的 ID 被当成字符串) has no rule
ERROR: coverage: DIFF-083 (文件夹手动刮削与应用跳过第 0 季匹配) has no rule
ERROR: coverage: DIFF-084 (目录没有目标影片仍提示应用或换图成功) has no rule
ERROR: coverage: DIFF-085 (手动目录操作按 LIKE 模式匹配用户的目录名) has no rule
ERROR: coverage: DIFF-086 (重刮目录的完成数与实际写入范围可能不同) has no rule
ERROR: coverage: DIFF-087 (单片重刮与手动选片会替换同目录的其他影片) has no rule

FAIL 8 error(s), 2 warning(s)
```

```text
$ git rebase claude/rr-b3c-manual-bb5f7b
Successfully rebased and updated refs/heads/claude/rv-b3c-ec9126.
$ git log --oneline rust-refactor..HEAD
f86047b test(B/B3c): register pending diff rules for DIFF-080…087
96b681b docs(B/B3c): 固定手动刮削与封面写入规格及离线金标
$ git diff --name-only 96b681b..HEAD
contracts/diff-rules.yaml
docs/rust-refactor/lanes/B/B3c.md
```

`f86047b` 的两次复验输出原文节选。

```text
$ python3.11 -I tools/golden/validate_diff_rules.py
note: rules: 79
note: registry entries: 79, covered: 79
warn: R-003: new route gateway.download_token is documented here but not in contracts/routes.yaml yet (A9-G4)
warn: R-023.max_abs_delta: numeric slack 1 is only acceptable while the DIFF is pending (see A9-G7)
OK contracts/diff-rules.yaml: 79 DIFF rules, 2 warning(s), 0 error(s)
$ python3.11 -I tools/golden/validate_diff_rules.py --coverage
DIFF coverage: 79 entries
  harness=applicable     : 28
  harness=partial        : 7
  harness=not_applicable : 25
  harness=pending        : 19
  rules granting a waiver: 26
```

`--coverage` 中 R-083 为 `not_applicable / refuse-pass`，其余七条为 `pending / refuse-pass`。`contracts/diff-rules.yaml:1364-1459` 仅新增这八条规则。B3b 尚在另一分支，79 是当前评审树的总数。

```text
$ git diff --check rust-refactor...HEAD
```

退出 2，诊断原文节选（低优先级 R1-08）。

```text
docs/rust-refactor/lanes/B/B3c.md:360: trailing whitespace.
docs/rust-refactor/lanes/B/B3c.md:374: trailing whitespace.
```

### 2.3 金标之外的定向取证

在 `env -i PATH="$PATH" TZ=UTC MT_NET_OFFLINE=1 python3.11 -BI -` 中调用生成器现有的 `offline_audit`、`generate`、`run_dataset`。每组重新建临时目录、回放 `fixtures/upstream`，在内存中换入只读响应探针和私有测试库的准备步骤。500 探针用 `httpx.ASGITransport(app=app, raise_app_exceptions=False)` 读取实际 HTTP 响应。输入与操作见 §3.2、§3.4。输出原文节选：

```text
form-data-before-id 422 {"detail":[{"type":"dict_type","loc":["body","data"],"msg":"Input should be a valid dictionary","input":"{}"}]}
missing-source 400 {"detail":"No cover source provided"}
invalid-path 422 {"detail":[{"type":"int_parsing","loc":["path","movie_id"],"msg":"Input should be a valid integer, unable to parse string as an integer","input":"bad"}]}
explicit-auto-id 400 {"detail":"Failed to fetch detail from auto"}
none-auto 400 {"detail":"Scraper not configured for this library"}
none-manual 200 {"ok":true,"source":"tmdb_movie","title":"黑客帝国"}
none-folder-manual 200 {"ok":true,"source":"tmdb_movie","title":"黑客帝国"}
cache-only-current 200 {"covers":[{"url":"https://image.tmdb.org/t/p/w500/eMurN09rDC2qeEv3npkUbcJfIXN.jpg","source":"current"}]}
missing 422 application/json {"detail":[{"type":"missing","loc":["body"],"msg":"Field required","input":null}]}
wrong-dict 422 application/json {"detail":[{"type":"dict_type","loc":["body"],"msg":"Input should be a valid dictionary","input":[]}]}
malformed-json 422 application/json {"detail":[{"type":"json_invalid","loc":["body",1],"msg":"JSON decode error","input":{},"ctx":{"error":"Expecting property name enclosed in double quotes"}}]}
scraper-type 500 text/plain; charset=utf-8 Internal Server Error
bad-cover 500 text/plain; charset=utf-8 Internal Server Error
backdrop-item 500 text/plain; charset=utf-8 Internal Server Error
failed-sibling 200 {"ok":true,"rescraped":2,"total":2,"source":"tmdb_movie","title":"黑客帝国"} ('Initial main',)
empty-season 200 {"ok":true,"source":"tmdb","title":"黑客帝国","affected":0} ('Bonus', 'https://image.tmdb.org/t/p/w500/eMurN09rDC2qeEv3npkUbcJfIXN.jpg', None)
special-stored-tmdb 200 {"covers":[{"url":"https://image.tmdb.org/t/p/w1280/tlm8UkiQsitc8rSuIAscQDCnP8d.jpg","source":"current"}]} hits 0
same-folder 200 {"ok":true,"source":"tmdb_movie","title":"黑客帝国","affected":4} ('黑客帝国',)
```

内存 SQLite 单独执行规格 SQL。`Season_1` 与 `SeasonA1` 比较等值，子目录与绑定的 `Season_1/%` 比较 LIKE。第二例先写一次单片上传，再对同一普通影片执行 §4.1 未加时效条件的异步回写。这是对规格 SQL 的验证，尚无运行中的 Rust artwork 模块。

```text
literal folder vs LIKE subtree (0, 1)
late W1 after upload (None, 'key-A')
```

## 3. 覆盖与交接

### 3.1 随机抽查 24 条

`random.Random(0xB3C).sample(pool,24)`，从 §2–4 非空规则行抽取后按行号排序。第一列行号均属 `specs/metadata-manual.md`，Python 路径相对 `backend/app/`。用例简称对应 `fixtures/golden/metadata_manual/`；“探针”见 §2.3，标为源码的分支仅做静态核对。

| 行 | 规则 | 用例或核对方式 | Python 证据 | 结论 |
|---:|---|---|---|---|
| 31 | 11 路由 app 鉴权，非法整数路径 422 | 路由元数据、`invalid-path` | `security.py:18-51`、`main.py:637-638` | 一致 |
| 33 | 校验根后读取启用状态 | `folder_rescrape_{missing_root,unknown_library,disabled_library}` | `main.py:153-173`、`config.py:114-156` | 一致；无已知根时现存目录可先解析为绝对路径 |
| 34 | 五写入口跳读缓存及进行中去重，仍写缓存 | `movie_manual_keyword`、`search_from_warm_cache`，源码 | `scanner.py:1015,1188,1370,1549,1657`、`database.py:1407,1430`、`scrapers/base.py:161` | 一致 |
| 38 | 单片先检查缺行、特殊集、目录名、库源 | `movie_rescrape_*`、`none-auto`，空名看源码 | `scanner.py:1023-1045,1156` | 一致 |
| 40 | 整链失败按顺序拼接错误原因 | 源码；金标只测了缺片和特殊集提前返回 | `scanner.py:1097-1099,1158,1164-1176` | 一致，整链文案缺离线用例 |
| 44 | 手动参数检查优先于查影片、Javdatabase 有库限制 | `movie_manual_missing_input`、`movie_manual_special`，门禁看源码 | `main.py:438-444`、`scanner.py:1202-1218` | 一致 |
| 49 | 缺明确来源的关键词链 | `none-manual`、`movie_manual_keyword` | `scanner.py:1253-1277` | spec 没写清，见 R1-03 |
| 50 | 单片详情与关键词成功都返回源、标题 | `movie_manual_explicit_id`、`movie_manual_keyword` | `scanner.py:1234-1251,1277-1297` | 一致 |
| 54 | 目录先验 folder，有本层用代表行，否则找后代 | `folder_rescrape_exact`、`folder_rescrape_empty` | `main.py:453-463`、`scanner.py:1382-1413,1437-1465` | 一致 |
| 60 | 手动目录首个非空标题应用，不回 affected | `folder_manual_query` | `scanner.py:1629-1645` | 一致 |
| 64 | 单源 limit 10，auto 顺序拼接，搜索异常映射 | `search_movie_candidates`、`search_unavailable_library_scraper`、B3a `search_fanout` | `main.py:473-481`、`scanner.py:247-254,1468-1497` | 一致，非字符串源见 §3.2 |
| 80 | 备选图按语言/票数排序、后接五张背景及 current | `alternative_covers_recorded`、两个 M8 探针 | `main.py:642-681`、`database.py:441-442,1087-1103` | spec 没写清，见 R1-04 |
| 92 | 目录背景缺 URL 在验库之后返回 400 | `folder_backdrop_missing_url`、`folder_backdrop_zero_rows` | `main.py:539-548`、`scanner.py:1530-1538` | 一致 |
| 98 | M1 八个候选名顺序，空库根的主更新范围 | 源码、B3b `scope` | `scanner.py:1047-1072,422-436` | 一致 |
| 100 | 递归传播失败后计数仍用原总数 | `folder_recursive`、`failed-sibling` | `scanner.py:1318-1326,1365-1366,1420-1435` | 一致 |
| 101 | M1/M2 允许季 0，M4/M6 测真值 | `season_zero_{movie,manual,apply}`，M1 看源码 | `scanner.py:1114-1124,1237-1248,1281-1292,1633-1641,1695-1703` | 一致 |
| 102 | 查询入口不写影片；`affected` 取主 UPDATE 行数 | `search_apply`、`empty-season` | `scanner.py:436,1468-1524`、`tmdb.py:822-847` | 一致 |
| 108 | M3 精确与递归代表项读取条件、顺序 | `folder_rescrape_exact`、`folder_recursive` | `scanner.py:1382-1409,1437-1443` | 一致 |
| 128 | 单片上传先写文件再写 id 行，清远程列 | `movie_cover_multipart` | `main.py:700-723` | 一致 |
| 129 | 单片 URL 成功存路径，失败库空串、响应 null | `handler_url_downloaded`、`handler_url_download_failed` | `main.py:725-734` | 一致，函数探针 |
| 130 | 下载成功才回写裸键，原目录和普通后代 | `apply_selected_search_result`，延迟 SQL 探针 | `scanner.py:477-501` | 冻结语义一致，Rust 回写先后 spec 没写清 |
| 132 | 散列与图片处理、下载失败 | `movie_cover_multipart`、`handler_url_downloaded` | `main.py:704-713`、`covers.py:84-116`、`config.py:195-268` | 缓存键一致，取图条件 spec 没写清 |
| 136 | 文件夹换封面即使 helper 返回 None 仍提交 | `folder_cover_download_failed` | `scanner.py:1716-1730`、`covers.py:90-93` | 一致 |
| 147 | 文件夹背景原样写 URL，零行成功 | `folder_backdrop_select`、`folder_backdrop_zero_rows` | `scanner.py:1527-1538` | 一致 |

### 3.2 逐路由核对

共用规则。鉴权失败为 `401 {"detail":"Unauthorized"}`。所有示例 200/400/404 均在 app 鉴权成功后比较。8 条必填 `data:dict` 路由按 FastAPI 先验外层 body，字段只在路由内部按 `dict.get` 和真值处理。`media_root` 发生业务校验时，缺根/未知根/禁用根依次可能得到 400 `media_root required`、404 `media_root not found`、400 `media_root disabled`。冻结业务 `detail` 使用英文；缓存返回的中文标题和 UI 的中文 toast 均有独立来源。

| 路由（`/api` 省略） | 入参、错误、响应与缓存核对 | 漏项或交接证据 |
|---|---|---|
| M1 POST `movies/{id}/rescrape` | 无业务 body；四种提前返回和 `All scrapers failed: …` 为 400；200 `{ok,source,title,affected}`。绕过数据源缓存。 | `main.py:428-433`、`scanner.py:1023-1045,1097-1176`。库设置缺行用 `auto`；单片不复用 H3 的 disabled 拒绝。`routes.yaml:597` 漏 `affected`，OpenAPI 和金标已有。 |
| M2 POST `movies/{id}/manual-scrape` | `query/source_id` 至少一真；`scraper` 与 `source_id` 同真走详情，失败 400 `Failed to fetch detail from {原始输入}`；关键词失败 400 `All scrapers failed`；成功 `{ok,source,title}`。绕过。 | 显式 `auto` 带 ID 即使 query 可用也返回 400，`none` 库下关键词可成功。详情获取后 `_apply_scraped_data` 异常可出 500，关键词循环内异常才会换源。`scanner.py:1215-1261,1293-1297`。 |
| M3 POST `rescrape-folder` | 要求 `folder,media_root`；缺 folder、无目标、代表项失败均为 400；成功 `{ok,rescraped,total,source,title}`。绕过。 | `routes.yaml:636` 漏 `source/title`，OpenAPI 已记录。传播时还要按每个目录自己推季并补集，条件 `tmdb_type=='tv'` 且有 id，季号含 0。`scanner.py:1353-1366`。 |
| M4 POST `rescrape-folder-manual` | `folder,query` 先验，再 H3、Javdatabase 门禁与代表项；失败详见 M2/M4，成功 `{ok,source,title}`。绕过。 | 缺源的 `none` 库、`tmdb_tv_search/tmdb_movie_search` 别名按 R1-03；`candidate_names` 的末项取原 `code or ""`，仅调用的 `code` 参数才回退 query。`scanner.py:1575-1588,1602-1628`。 |
| M5 POST `search-scrape` | 缺 query 为 400 `query required`；缺 scraper 取 `tmdb_movie`，显式 null 经 normalize 取 `auto`；仅真根走 H3。200 `{results:[…]}`，使用源缓存。 | 显式 Javdatabase 无许可报 400，auto 扇出则跳过；真值非字符串 scraper（实测数字 1）在 `.strip()` 处返回纯文本 500。`scanner.py:187-195,1469-1477,1489-1493`、`main.py:477-481`。 |
| M6 POST `apply-folder-scrape` | `source_id` 先 `str`，再验 folder/id 和 H3；原样回显 source，200 `{ok,source,title,affected}`，查不到详情为 400。绕过。 | 详情后字段写异常向外抛；仅逐集匹配在 `try` 内吞异常。空季目录也能改变兄弟季远程图。`scanner.py:1688-1706,436-451`，已实测。 |
| M7 POST `search-backdrops` | 无/假 results → 200 `{backdrops:[]}`，真值按输入顺序去重并保留原 id 类型；详情 null 与空背景字符串有别。正常源缓存。 | 输入 `[1]` 的结果为纯文本 500。缺 `poster_url` 仍输出键及 null。`main.py:526-532`、`scanner.py:1503-1524`、`scrapers/utils.py:79`。 |
| M8 GET `movies/{id}/alternative-covers` | 无 body；不存在为 404 `Not Found`；200 `{covers:[…]}`；使用普通缓存。海报字段/排序、背景图数量上限、current 最后且可重复均正确。 | `main.py:642-652` 使用已装饰详情，详见 R1-04。存在旧行的非数字真值 `tmdb_id` 时，`int(tmdb_id)` 在 helper 外，可能为 500。`tmdb.py:815-825` 对无凭据或非 movie/tv 返回 None。 |
| A1 POST `movies/{id}/cover` | 正常绑定后才查 id；无行 404，无图源 400 `No cover source provided`；multipart 成功 `{ok,cover_local}`。冻结 JSON 有效 id 仍是 400；DIFF-049 允许 Rust JSON 200 多 `cover_remote`。无刮削 bypass，远程文件可命中磁盘。 | `main.py:686-736`。错误 multipart 的字段可能在查 id 前就 422；空文件名有别于带文件名但内容为空。带文件名的坏图实测纯文本 500。见 R1-05。 |
| A2 POST `folder/cover` | 先验 folder 与 url，随后 H3；200 `{ok:true}` 或 400 `folder and url required` / 异常文本。远程文件命中复用，无数据源缓存。 | `scanner.py:1716-1730` 的 `get_db()` 在 `try` 外，执行/提交在 `try` 内，只有后者在函数内转 400。下载返回 None 仍更新。 |
| A3 POST `folder/backdrop` | 验 folder → H3 → url，最后一个为 400 `No URL provided`。200 `{ok:true}`。无取图、无缓存。 | `main.py:537-548`、`scanner.py:1527-1538`；DB 异常上抛。入口无 URL 格式校验。 |

前端复核命令 `rg -n 'rescrapeMovie|manualScrapeMovie|rescrapeFolder|searchScrape|applyFolderScrape|fetchSearchBackdrops|getAlternativeCovers|changeFolderCover|changeCover|changeFolderBackdrop' frontend/{features,sdk} -g '!*.test.*'`。`frontend/features/folder/MovieCard.tsx:156-177,196-228` 取 `results`、`scraper`、`covers`，发送字符串或文件。`frontend/features/home/Home.tsx:505-541,957-994,1008-1017` 用三元组 `source_id/source/media_type` 配背景，读 `poster_url,title,year,original_title,backdrop_url` 和应用的 `ok/title`。`frontend/features/detail/Detail.tsx:456` 成功后更新本地 `cover_remote`。这些字段均可在 B3c 查到。`rescrapeFolderManual` 只找到 SDK 定义 `frontend/sdk/api/endpoints.ts:354-359`；实际选候选调用 M6。

### 3.3 D3d 写命令和文件结果

| 命令 | 冻结行为与已批准例外 | D3d 能否实现 |
|---|---|---|
| `artwork.set_cover_local` | 上传用原字节 MD5 前 16 位、RGB JPEG q80 原尺寸，先写 `data/covers/<key>.jpg`，再按 id 写 `cover_local=key,cover_remote=NULL,updated_at=UTC now`。URL 用 UTF-8 URL 算键，成功 DB 和响应都用路径，失败 DB 空串、响应 null，`cover_remote=url`。刮削只在有新 URL 且缓存成功后按原普通子树写裸键，不碰时间戳。`main.py:700-734`、`scanner.py:462-501`、`05-data-compat.md:39-49`。 | 两个单片分支可表达。异步分支按 R1-01 补写。上传与 URL 即使图片像素相同也用不同输入算键。DIFF-081 尚不能把 URL 分支改成裸键。 |
| `artwork.set_folder_cover` | 同一 URL 键、同一路径。先尝试下载，再在一个 UPDATE 中按本层/后代、同库写 `cover_local=key,cover_remote=url,updated_at`，即使无文件/无行也可 200。DIFF-030 在 Rust 额外跳过特殊集。`scanner.py:1714-1730`、`covers.py:84-116`。 | SQL 可实现。E11 的下载接受条件见 R1-02。DIFF-080/084 尚未授权改变失败行为。 |
| `artwork.set_folder_backdrop` | 按本层/后代、同库只写 `fanart_local=url,updated_at` 后 commit。没有磁盘操作。零行成功，DIFF-030 同样排除特殊集。`scanner.py:1527-1538`。 | 可实现。保留 URL 原串，避免为它生成图片键或下载文件。 |

`rust/crates/storage-api/src/command.rs:134-139,247-249,343-363,418-426` 的三个枚举没有固定字段 DTO，均为 `artwork / NoLease / false`。参数可在 `CmdRequest.args` 内区分上传、单片 URL、刮削回写；旧命令信封的 `scope/fence` 均须省略。`03-contracts.md:171` 的业务 scope 不等于租约字段。现有签名可承载三条命令；改变已有公共签名、owner、租约、已登记事件版本或强制字段需 CCR。保持登记名并首次细化已有 `args` 的情形应由 D3d 与契约负责人确认。评审未申请 CCR。

### 3.4 DIFF-080…087 逐条裁决建议

下表的“应在 Rust 中修复”是评审建议，所有行为变化仍须由产品负责人批准。当前 8 条均以 Python 原行为比较。用例名可在 §2.1 的双跑产物中复查。

| 差异 | 复现及实测/源码依据 | 分类建议与用户影响 |
|---|---|---|
| 080 | `folder_cover_download_failed` 回放已录制 404，成功响应、裸键与 URL 已写、对应文件不存在。`scanner.py:1719-1727`。 | 应在 Rust 中修复。下载失败应能继续显示旧封面，并让用户知道这次没有换成。 |
| 081 | 同一张宽图，`movie_cover_json_url` 为 HTTP 400；`handler_url_downloaded` 返回并保存路径，`movie_cover_multipart` 保存裸键。`main.py:711-734`、`database.py:763-770`。 | 应在 Rust 中修复。启用 DIFF-049 后，用链接换的图也应能用缓存地址显示。独立决定数据库及响应是否都改为键。 |
| 082 | `apply_missing_source_id` 对照 `apply_null_source_id`（后者用 `source=none` 避免未知上游）。先 `str(None)` 后选源，两个 400 的 detail 分别为 `folder and source_id required`、`Failed to fetch detail from none`。`main.py:511-520`。 | 应在 Rust 中修复。未选择影片时直接提示缺少 ID，保留数字 ID 兼容。 |
| 083 | `season_zero.json` 三条请求同指 TMDB TV 1399，只有单片请求命中 `/season/0`。`Bonus.mkv` 无集号，当前样本用调用轨迹判断，不能声称已证明逐集数据库差异。`scanner.py:1237-1247,1633-1640,1695-1703`。 | 应在 Rust 中修复。正常归类在第 0 季且有集号的影片，从文件夹操作也应获得逐集资料。 |
| 084 | `empty_folder.json` 三条均成功；额外用 `Season 7` 空目录 + 已有兄弟 `Season 0` + 已录制详情 603，得到 `affected:0` 且兄弟远程海报已变（§2.3）。`scanner.py:436-451,1535-1538,1691-1706,1719-1727`。 | 需要用户决定。建议空目录给出提示，并明确是否保留跨季传播；应在写任何海报前决定。 |
| 085 | 内存 SQLite 用绑定参数比较带下划线的目录名，等值为假、后代 LIKE 为真（§2.3）。核对 M3/M4 选择与 W1/W2/W3 的相同谓词，`scanner.py:1320-1324,1393-1397,1590-1597,485-495,1535,1722`。B3b 有 `scope.json`，B3c 的显式换图未录此例。 | 应在 Rust 中修复。含 `%`、`_` 的普通目录名应只影响所选目录；同 DIFF-073 一并裁决。 |
| 086 | `folder_rescrape_exact` 为 `3/1`。对递归夹具仅在 B 子目录注入写入失败，响应仍 `2/2`、B 仍为 `Initial main`（§2.3）。`scanner.py:1365-1366,1428-1435,1460-1465`。 | 需要用户决定。建议界面区分成功与目标数；部分失败时可据此判断是否重试。 |
| 087 | 在 603 的同目录新增普通影片 `Other`，仅对原片调用 M1。`affected:4`，新增同层影片也改为 `黑客帝国`（§2.3）。M2 两条路径也调用同一目录 UPDATE。`scanner.py:1111-1114,1234-1236,1277-1280,422-436`。 | 需要用户决定。在合放多片的目录里，是只改点选的一片，还是维持整目录重刮，用户应能预期；与 DIFF-072 共用一次决策。 |

### 3.5 B3a、B3b 的边界

B3a `specs/metadata-orchestration.md:9-10,328-335` 负责源选择、缓存和放行，B3c 负责手动入参与返回。B3a Q1 的库级链与 `build_configured_rescrape_chain` 均有明确用途，M2/M4 多了一层优先源判断和 `none` 例外（R1-03）。M5 具体扇出可直引 B3a §3.1.4。B3b 通过 `git show claude/rr-b3b-merge-8e7696:docs/rust-refactor/specs/metadata-merge.md` 只读核对，分支 `48449bd`。该规格 `:66-75,100-104,135-141` 与 B3c 的主 UPDATE 行数、字段提交、后代裸键、复制 cast/crew TEXT 吻合。B3b 负责字段投影及季传播，B3c 应引用同一套转换，包括跨目录传播每次调用匹配的条件。重叠的待决事项见 R1-06。

## 4. 问题表

短路径 `manual` 指 `docs/rust-refactor/specs/metadata-manual.md`。问题按对下游实现的影响排列。

| 编号 | 级别 | 位置 | 结果、原因 | 建议改法与验收 |
|---|---|---|---|---|
| R1-01 | HIGH | `manual:122,130`、`09-diff-registry.md:18` | 先刮削得到 URL A，用户随后上传新封面，积压的 `metadata.applied` 再写裸键 A。W1 只按目录匹配，会把新键覆盖成 A，而 `cover_remote` 仍是 NULL。§2.3 在内存 SQL 得到该组合。事件允许重投，同一事件键的顺序也不约束 HTTP 上传。DIFF-008 只允许中间状态不同。 | 明确事件目标和回写前提，在同一写事务验证该行仍对应这次封面操作。验证“字段提交→上传或另选 URL→旧任务完成/重投”的最终每行两列，兼顾同 URL 再选时路径与裸键的区别。保持 NoLease 信封，若需变更公共事件或命令契约则标明需要 CCR。 |
| R1-02 | HIGH | `manual:132`、`backend/app/config.py:195-205,230-268` | “安全图片获取（30 秒）”不足以决定哪些图片会被接受。来源、每跳重定向、最终状态、媒体类型、8 MiB 边界决定是否落盘，继而决定 W1 是否更新、W2 是否留下无文件的键。DIFF-049 将把这些条件带到正常的单片外部入口。 | 链接明确的取图策略并列出冻结允许域及点分子域、HTTP(S)、相对输入处理、每跳重新验证、含首请求最多 5 次、最终 200、`image/*`（缺类型按 JPEG）、最多 8 MiB。用离线策略单测/已有录制对照接收和拒绝时的 DB、HTTP、文件。上传文件名仅作存在判断并用原字节散列命名；远程的字节限额不直接套给 multipart。 |
| R1-03 | HIGH | `manual:49,58`、`backend/app/scanner.py:1253-1276,1580-1588,1604-1628` | “B3a 的手动链”无唯一对应表。仅照 Q1 会在 `none` 库构造空链，与两个入口实际 200 相反。M4 对两个 `*_search` 步骤走标题搜索，不走声称的普通 `full_scrape(...,movie={})`。 | 补 M2/M4 共用选择表。原始优先名为真且规范化后在显式支持集或为启用插件时用单源，否则读库设置，库为 `none` 特例用 `[tmdb_movie,bangumi]`，其余用 `build_fallback_chain`。拆出关键词别名与显式 ID 路径，固定 §2.3 的 `none/auto` 输入和返回。 |
| R1-04 | HIGH | `manual:80`、`backend/app/database.py:420-442,1056-1065,1087-1103` | M8 的上游输入来自装饰后的 detail。普通行的 `cover_remote=NULL` 可由 `javdb_cache` 同 code 补成 `source:current`；特殊集原始 TMDB ID/类型会被清空。用 `movies` 原始字段实现会漏一张图或误发请求。两个独立 ASGI 探针均证实。 | 指定复用等价的 detail 查询或列出投影顺序；将 §2.3 的 cache-only 与 special 场景加入金标，断言候选及上游命中数。 |
| R1-05 | MEDIUM | `manual:31-32,76,84`、`tools/golden/metadata_manual.py:307-311` | A1 的“先查 id”只在框架解析通过后成立。给不存在的 id 提交字符串型 multipart `data` 得到 422；正文缺失、类型错误、坏 JSON 各有不同的 422。坏图、M7 元素类型错误均为纯文本 500，与 `03-contracts.md:22` 的 JSON 约定不一致。 | 写清校验顺序、冻结的响应体与 Content-Type，给 422/500 增加可复跑的原文样本。生成器按媒体类型保存 `text` 或 `json`。由契约负责人对齐 500 信封；采用不同外部行为须先登记批准。 |
| R1-06 | MEDIUM | `manual:171-174`、`metadata-merge.md:154-161`（B3b 分支） | 087 与 072 完全重合，085 与 073 的子树写入重合，084 的空季副作用与 074 重合，087 的空根又引用 079 的行为。两张表可分别放行同一行为，validator 在未合并的两棵树上无法发现。 | 在 B3c 明确一事一主决策、引用号及适用入口。保留 085 对代表项选择和显式换图、084 对零行响应/无引用文件的独立范围，统一 072/087。由总协调处理登记表与规则的跨卡一致性。 |
| R1-07 | MEDIUM | `manual:100,104,172-173`、`tools/golden/metadata_manual.py:417-424,538-548` | B3c 的递归用例只覆盖传播成功，W2/W3 的目录名也不含 LIKE 模式字符。DIFF-086 的“部分失败仍报全部完成”、DIFF-085 的显式换图目标范围，均可在现有 48 例全绿时实现错误。 | 增补受控目录失败与字面特殊字符两个离线样本；同时断言响应与按 path 的写入。可引用 B3b 的字段合并金标，仅为 B3c 入口补缺口。 |
| R1-08 | LOW | `docs/rust-refactor/lanes/B/B3c.md:360,374` | 复制的 validator 输出含两个行末空格，`git diff --check` 退出 2。 | 删去两处行末空格或仅保留相关输出行，再运行同一检查。 |

## 5. 复评记录

本轮为初评。复评以 §4 的问题编号核对，重跑双份金标、默认 validator、`--coverage` 和 `git diff --check`。

## 自查

| 轮次 | 量 | 质 | 关联 | 方式 | 下一轮怎么改 |
|---|---|---|---|---|---|
| 初评交付（未满 20 轮对话） | 验证日志仅摘本卡相关行 | 已区分 ASGI、函数、静态与单条 SQL 实测 | 仅评 B3c 和直接依赖的契约 | 先结论，问题均有行号和验收办法 | 复评只追踪 §4 及新增改动 |

## 6. 第 2 轮复评 · `98890f7` · 2026-11-28

**结论：需修改（CRITICAL 0 · HIGH 1 · MEDIUM 0 · LOW 0）。** R1-02 至 R1-08 关闭。R1-01 的七种手动操作均符合预期，剩余一个会改变最终封面的条件：同季两片只有一片手动换图，另一片仍有权完成自己的缓存，即使其远程 URL 已由兄弟季传播改写。当前 B3c 探针会使后一片丢失本地键。B3b `ebd1598` §4.1 和冻结 Python 均要求保留它。

### 6.1 被审版本与范围

```text
$ git status --porcelain=v1 --branch
## claude/rv-b3c-ec9126
$ git rev-parse --short=7 HEAD
8bb256f
$ git rev-parse refs/heads/claude/rr-b3c-manual-bb5f7b
98890f7a85579e504d1c49938ba69940ef368df0
$ git rev-parse --verify 'ebd1598^{commit}'
ebd159840076c96258761ec264f41aef75579ba9
$ git rebase 98890f7a85579e504d1c49938ba69940ef368df0
Successfully rebased and updated refs/heads/claude/rv-b3c-ec9126.
$ git log -2 --oneline
bcc593a docs(B/B3c): 记录手动刮削与封面写入的独立评审
98890f7 test(B/B3c): 补齐手动换图优先级与离线边界证据
```

`git rev-parse HEAD:docs/rust-refactor/lanes/B/B3c.review.md` 在接续前后均为 `8e99bb9463b98161c105fc4fb2db99f71c65c820`。`git diff --stat f86047b..98890f7` 仅有 B3c 卡、规格、生成器及本卡金标。`git diff --name-only f86047b..98890f7 -- backend contracts` 无输出。`git log --format=%B rust-refactor..98890f7` 三个标题均无禁用署名。

### 6.2 八项复核

`manual` 指 `docs/rust-refactor/specs/metadata-manual.md`，`卡` 指 `docs/rust-refactor/lanes/B/B3c.md`，行号固定于 `98890f7`。

| 首轮问题 | 复评 | 证据与判断 |
|---|---|---|
| **R1-01 HIGH** | **部分修正，仍需修改** | `manual:168-182` 已固定字段提交时的目标行和手动写入优先级。卡 `:455-464` 用 `WHERE cover_remote=?` 作为必要条件，拒绝了仍有有效写资格的行。`manual:14,170` 的交接引用较早的 B3b，缺少 `ebd1598:specs/metadata-merge.md:154-161` 对兄弟季传播与持久顺序的规定。见 §6.4。 |
| R1-02 HIGH | 关闭 | `manual:184-193` 写明 URL、每跳校验、最多五次请求、状态、媒体类型和累计字节边界，上传和远程接收各自的落盘规则清楚。实际运行卡 `:496-578` 的内存传输探针，第五次得到最终图可接受，第五次仍重定向停止；缺类型按 JPEG，8 MiB 接受，多一个字节返回 None。 |
| R1-03 HIGH | 关闭 | `manual:60-74,82-90` 与 `scanner.py:1220-1261,1265-1276,1580-1588,1604-1628` 一致。`manual_chain` 复现 `none` 库 M1 400、M2/M4 200，显式 `auto` 加 ID 不回退。`keyword_aliases` 在受控返回下分别记录 `tmdb_tv_search ['tv']`、`tmdb_movie_search ['tv','movie']`。 |
| R1-04 HIGH | 关闭 | `manual:110-114` 明确采用装饰后的详情。`detail_projection` 独立双跑的两个用例均只有 `current` 一张，无上游请求，无影片写入。投影顺序与 `database.py:420-442,1056-1065,1087-1103` 一致。 |
| R1-05 MEDIUM | 关闭 | `manual:36-46,118` 和 `tools/golden/metadata_manual.py:240-246,575-589` 区分绑定失败及处理时异常。`http_errors` 四条 422 为 JSON，含不存在影片上的表单 `data` 先被拒绝；另三条实收 `500 text/plain; charset=utf-8`，原文 `Internal Server Error`。`03-contracts.md:22` 的 JSON 表述仍须契约负责人对齐，当前未放行不同信封。 |
| R1-06 MEDIUM | 关闭 | `manual:232-237` 明定单片范围由 DIFF-072 主决议，087 只索引 M1/M2，085 与 073 分开界定选择/显式写图和字段合并范围，074 与 079 分管季传播和空根。核对 B3b `ebd1598:specs/metadata-merge.md:202-209`、两分支 09 和 R-087：现有两条登记仍待批准，B3c `refuse-pass`。整合时统一登记口径，不重复授权。 |
| R1-07 MEDIUM | 关闭 | `tools/golden/metadata_manual.py:592-643` 的递归用例让 B 写入失败，实测 A/C 变、B 保旧，HTTP 仍报 `3/3`。W2/W3 的 `Season_1` 用例同时记录响应、本层及后代两行的真实写入，并以截获的 UPDATE 谓词对 `Season 1/Bonus` 作只读投影，两次都为 `True`。该虚拟行的选择语义与持久行的列结果分别验收。 |
| R1-08 LOW | 关闭 | `git diff --check rust-refactor...98890f7` 无输出，退出 0。 |

### 6.3 独立复跑

按 §2.1 再建独立临时目录。本轮使用 `b3c_out=$(mktemp -d -t rv-b3c-r2)`，其余生成命令保持相同。对 `first/second` 和 `first/fixtures/golden/metadata_manual` 分别运行 `diff -rq`，两次均无输出。另按 MANIFEST 的 `input_sha256` 核对每个输入，再按 `output_sha256` 核对每个产物，断言均通过。以下为输出原文节选，临时输出已清理。

```text
66 cases, {'hit_count': 40, 'miss_count': 0}, /private/var/folders/xb/v85z8m9n7lj_3w5qsrf1hk1r0000gn/T/rv-b3c-r2.xXZDbR3qgJ/first
66 cases, {'hit_count': 40, 'miss_count': 0}, /private/var/folders/xb/v85z8m9n7lj_3w5qsrf1hk1r0000gn/T/rv-b3c-r2.xXZDbR3qgJ/second
first 22 57c20bc445bbab38d7b6ef916c54e610a3f3a471e8c7a51ba3d48671fd491227 64 ASGI 2 handler
second 22 57c20bc445bbab38d7b6ef916c54e610a3f3a471e8c7a51ba3d48671fd491227 64 ASGI 2 handler
metadata_manual 22 57c20bc445bbab38d7b6ef916c54e610a3f3a471e8c7a51ba3d48671fd491227 64 ASGI 2 handler
```

与 `git show f86047b:<金标文件路径>` 的原 48 例逐例比对，新增媒体类型外，其余响应、请求、影片列变化、文件快照、缓存变化和上游轨迹均相同。新增 18 例的实际分布：

```text
unchanged cases 48 new {'detail_projection': 2, 'http_errors': 7, 'keyword_aliases': 2, 'literal_folder': 2, 'manual_chain': 4, 'recursive_failure': 1}
```

```text
$ python3.11 -I tools/golden/validate_diff_rules.py
note: registry entries: 79, covered: 79
warn: R-003: new route gateway.download_token is documented here but not in contracts/routes.yaml yet (A9-G4)
warn: R-023.max_abs_delta: numeric slack 1 is only acceptable while the DIFF is pending (see A9-G7)
OK contracts/diff-rules.yaml: 79 DIFF rules, 2 warning(s), 0 error(s)
$ python3.11 -I tools/golden/validate_diff_rules.py --coverage
DIFF coverage: 79 entries
subtotal        26             22             31             79
OK contracts/diff-rules.yaml: 79 DIFF rules, 2 warning(s), 0 error(s)
```

R-080…087 八行均为 `待批准 / refuse-pass`。`R-083` 的 `harness=not_applicable`。使用以下命令复跑已读过的手动优先与图片策略探针（仅内存 SQLite 与内存 HTTP）。

```bash
export PATH="$HOME/.local/share/uv/python/cpython-3.11.15-macos-aarch64-none/bin:$PATH"
env -i PATH="$PATH" TZ=UTC MT_NET_OFFLINE=1 python3.11 -BI - <<'PY'
from pathlib import Path
import subprocess,sys
s=Path('docs/rust-refactor/lanes/B/B3c.md').read_text().splitlines()
for start,end in [(412,469),(496,578)]:
    subprocess.run([sys.executable,'-BI','-'],input='\n'.join(s[start-1:end]),text=True,check=True)
PY
```

```text
committed: 7 original rows, each (A, NULL), cover_op=1
complete wrote [6, 7] verified 8 rows
replay wrote [] verified 8 rows
1 NULL 8ba478b369242874 initial
2 B /data/covers/f751bee70c0110bf.jpg initial
3 A /data/covers/4bcf61ea241051a2.jpg initial
4 B f751bee70c0110bf C
5 B f751bee70c0110bf C
6 A 4bcf61ea241051a2 initial
7 A 4bcf61ea241051a2 C
8 A NULL initial
```

以上八行分别覆盖上传、不同 URL、同 URL 重新选择、目录与子目录换封面、未操作、只换背景和之后新增的行。政策探针输出节选：

```text
fifth response is final: validated=5 mock_requests=5 -> image/png 2 bytes
fifth response redirects: validated=6 mock_requests=5 -> None
exact limit: validated=1 mock_requests=1 -> image/png 8388608 bytes
over limit: validated=1 mock_requests=1 -> None
```

### 6.4 R1-01 未关闭部分：兄弟季传播后仍有效的下载

**最小顺序。** 新建两个普通季。S1 有 `manual` 和 `untouched` 两片，S2 有 `sibling` 一片。对 S1 应用海报 A，对 S2 应用 B，最后只给 S1 的 `manual` 上传图片。按 `scanner.py:439-451`，S2 传播给 S1 的只有远程 URL 和时间戳；S1 此前自己的 A 下载对 `untouched` 仍然有效。B3b §4.1 的同库金标在第 7 步先投递 S2 再投递 S1，两次各接受本季一行。两卡均无允许最终本地键不同的 DIFF。

**独立验证。** 在两份新的 B3c 临时测试库上调用冻结的 `scanner._apply_scraped_data(...,replace=True)` 和真实 ASGI multipart 入口。串行对照按冻结实现返回后再执行下一步。延迟组仅在两个字段事务时延后图片 helper，待上传完成后离线取相同录制图片，按 B3c 卡 `:458-460` 的 `cover_remote=?`、原目标 id、操作资格和本地键条件分别交付 B、A、A 重投。两组原始输入均为 `fixtures/upstream` 中的 `m.POSTER`、`m.WIDE_IMAGE` 及上传字节，无实时连接。首次自建行漏必填 `code`，SQLite 报 `sqlite3.IntegrityError: NOT NULL constraint failed: movies.code`；补上字段后得到以下原文。

```text
serial [(None, '8ba478b369242874'), ('B', '4bcf61ea241051a2'), ('B', 'f751bee70c0110bf')]
deliver B wrote ['sibling']
deliver A wrote []
deliver A wrote []
late [(None, '8ba478b369242874'), ('B', None), ('B', 'f751bee70c0110bf')]
mismatches [('untouched', ('B', '4bcf61ea241051a2'), ('B', None))]
upstream {'hit_count': 4, 'miss_count': 0}
```

**建议改法与复评标准。** 将 `manual:14,168-170` 直接对齐 B3b `ebd1598` §4.1，修改卡 `:458-460` 的完成条件。由原目标身份、清键/手动接管界限和最近已成功的写序决定逐行资格；兄弟季只传播 URL，不单独取消这行已有的下载。表中的第 3 行同 URL 重选仍必须保留完整路径。补此组合场景，预期 B 首次写 `sibling`，A 首次只写 `untouched`，A 重投写零行，三个终态都等于串行结果。单在内存里去掉示例的 URL 相等条件后，§6.3 的原八行仍全部通过；覆盖自动增量成功/失败的写序与重启恢复，仍按 B3b §4.1 的完整契约验收。

下列命令重建上述组合，并在同一份良性录制上比较两种延迟完成条件。每个调度从新的 `golden.db` 副本起步。`op_is_current` 仅表示本例已知的行资格，实现时须由写事务核实。

```bash
export PATH="$HOME/.local/share/uv/python/cpython-3.11.15-macos-aarch64-none/bin:$PATH"
env -i PATH="$PATH" TZ=UTC MT_NET_OFFLINE=1 python3.11 -BI - <<'PY'
import asyncio, contextlib, json, logging, os, sys, tempfile
from pathlib import Path
from unittest.mock import AsyncMock, patch
root = Path.cwd()
sys.path[:0] = [str(root/'tools/golden'), str(root/'backend')]
import metadata_manual as m
sys.addaudithook(m.offline_audit)
logging.disable(logging.CRITICAL)
A, B = m.POSTER, m.WIDE_IMAGE
s1, s2 = 'Case/Season 1', 'Case/Season 2'
observed = {}
async def schedule(o, mode):
    from app import covers, scanner
    ids = {}
    for name, folder in [('manual',s1),('untouched',s1),('sibling',s2)]:
        ids[name] = o.db.execute('INSERT INTO movies(path,code,folder_levels,media_root,content_role) VALUES(?,?,?,?,?)',
                                (f'{m.LIB}/{folder}/{name}.mkv',name,folder,m.LIB,'main')).lastrowid
    o.db.commit()
    cm = contextlib.nullcontext() if mode == 'serial' else patch.object(covers,'download_and_compress_cover',AsyncMock(return_value=None))
    with cm:
        for folder, url in [(s1,A),(s2,B)]:
            await scanner._apply_scraped_data(folder,{'cover_remote':url},m.LIB,replace=True)
    response = await o.client.post(f"/api/movies/{ids['manual']}/cover",files={'file':('capture.jpg',o.upload.body,'image/jpeg')})
    response.raise_for_status()
    if mode != 'serial':
        op_is_current = {'manual':False,'untouched':True,'sibling':True}
        for url, targets in [(B,['sibling']),(A,['manual','untouched']),(A,['manual','untouched'])]:
            key = m.image_key(url.encode())
            assert await covers.download_and_compress_cover(url,key)
            wrote = []
            for name in targets:
                if op_is_current[name]:
                    query = 'UPDATE movies SET cover_local=? WHERE id=? AND cover_local IS NOT ?'
                    args = [key,ids[name],key]
                    if mode == 'url_guard':
                        query += ' AND cover_remote=?'
                        args.append(url)
                    with o.db:
                        if o.db.execute(query,args).rowcount: wrote.append(name)
            print(mode, 'B' if url == B else 'A', wrote)
    rows = [tuple(o.db.execute('SELECT cover_remote,cover_local FROM movies WHERE id=?',(i,)).fetchone()) for i in ids.values()]
    observed[mode] = [('B' if remote == B else remote,local) for remote,local in rows]
    print(mode, observed[mode])
async def serial(o): await schedule(o,'serial')
async def url_guard(o): await schedule(o,'url_guard')
async def operation_guard(o): await schedule(o,'operation_guard')
setup = json.loads(m.SETUP_FILE.read_bytes())
with tempfile.TemporaryDirectory() as d, contextlib.chdir(d), patch.dict(os.environ,{'DATA_DIR':str(Path(d)/'auth'),'MEDIA_ROOT':setup['media_root'],'TMDB_ACCESS_TOKEN':'fixture-only','MT_NET_OFFLINE':'1','TZ':'UTC','SCAN_ON_STARTUP':'false','FILE_WATCHER_ENABLED':'false'},clear=True):
    for lib in setup['directories']: Path(lib).mkdir(parents=True)
    m.DATASETS = (serial,url_guard,operation_guard)
    _, audit = asyncio.run(m.generate(Path(d),setup))
assert observed['serial'] == observed['operation_guard']
assert observed['serial'][1] != observed['url_guard'][1]
print('upstream', audit['upstream'])
PY
```

再次运行报告内命令，去掉 URL 相等且保留本例逐行资格后，输出原文节选：

```text
operation_guard B ['sibling']
operation_guard A ['untouched']
operation_guard A []
operation_guard [(None, '8ba478b369242874'), ('B', '4bcf61ea241051a2'), ('B', 'f751bee70c0110bf')]
upstream {'hit_count': 6, 'miss_count': 0}
```

**未决项。** B3b `ebd1598:specs/metadata-merge.md:161` 已明确需要 CCR，涉及与字段提交绑定的持久操作标识和可恢复投递；B3c `manual:158` 应指向该共同契约缺口。此处只评规格，`NoLease` 保持原约定。Rust 消费者及重启验证未执行，本轮未新增或批准 DIFF/CCR。

### 本轮自查

| 轮次 | 量 | 质 | 关联 | 方式 | 下一轮 |
|---|---|---|---|---|---|
| 第 2 次评审（未满 20 轮对话） | 摘录与八项有关的输出 | 区分冻结执行、延迟模型和未实现的消费者 | 保留首轮原文，仅追踪问题与交接 | 给出不一致的具体影片、两列与期望写入数 | 复核 R1-01 的新谓词与三行终态 |

## 7. 第 3 轮复评 · `b059214` · 2026-11-28

**结论：通过（CRITICAL 0 · HIGH 0 · MEDIUM 0 · LOW 0）。R1-01 关闭。** 新的完成条件保留了用户最后一次手动选图，也允许同季未手动换图的影片完成自己的下载。原八行及新增三行的封面两列均与冻结 Python 的串行终态一致，两组重复投递均写零行。R1-02 至 R1-08 沿用第 2 轮的关闭结论。

### 7.1 版本与写入资格

| 核对项 | 实际证据 |
|---|---|
| 受审对象 | 开工 `git status --porcelain=v1 --branch` 仅输出 `## claude/rv-b3c-ec9126`。作者分支与指定 SHA 同为 `b059214fc731fdb76f4aae859661b789bacd5ced`。`git rebase --onto b059214fc731fdb76f4aae859661b789bacd5ced 98890f7a85579e504d1c49938ba69940ef368df0` 仅重放两次评审提交；接续前后的报告 blob 都是 `bfb237cfb028a39afcba794067e6f933befd2df8`。 |
| 变更范围 | `git diff --stat 98890f7..b059214` 只有 `lanes/B/B3c.md`、`specs/metadata-manual.md`。`git diff --quiet 7975fff -- backend/app` 和 `git diff --check rust-refactor...b059214` 均无输出，退出 0。 |
| 与已合入 B3b 对齐 | `git merge-base --is-ancestor db7131d rust-refactor` 退出 0。`git rev-parse db7131d:docs/rust-refactor/specs/metadata-merge.md ebd1598:docs/rust-refactor/specs/metadata-merge.md` 两行均为 `408e93925635bee7b1f2b27da4b88db67a755695`。因此 B3c 固定引用的 B3b §4.1 与已合入文本逐字节相同。 |
| R1-01 | `specs/metadata-manual.md:166-172` 与 B3b `specs/metadata-merge.md:154-161` 按字段事务的原始目标、行身份、库和普通角色核对，按清键/接管界限与最近成功写序决定是否完成。上传、改选同一 URL 等手动封面操作接管对应行；背景或兄弟季传播保留该行原资格。卡 `lanes/B/B3c.md:423-430` 的模型在同一写事务检查目标、应用裸键并推进成功写序，已经移除上轮误拦的 URL 等值条件。 |

### 7.2 原八行与新增三行的独立对照

以下命令从**确切的提交**读取两个已审阅的探针。在空环境中执行，各探针自行建立临时数据库并启用离线回放。旧报告 §6.4 同时运行上一轮的错误谓词作为反例。

```bash
export PATH="$HOME/.local/share/uv/python/cpython-3.11.15-macos-aarch64-none/bin:$PATH"
env -i PATH="$PATH" TZ=UTC MT_NET_OFFLINE=1 python3.11 -BI - <<'PY'
import hashlib,subprocess,sys
for name,rev,path,lo,hi in [('new','b059214','lanes/B/B3c.md',414,541),('control','e8b643e','lanes/B/B3c.review.md',402,455)]:
    lines=subprocess.check_output(['git','show',f'{rev}:docs/rust-refactor/{path}'],text=True).splitlines()
    source='\n'.join(lines[lo-1:hi])+'\n'
    actual=subprocess.check_output([sys.executable,'-BI','-'],input=source,text=True)
    print(name,hashlib.sha256(actual.encode()).hexdigest());print(actual,end='')
PY
```

```text
new f5d453b3049c7bd7be779dfa94f3af5654723dfe851e4e805490466efeb857f6
complete wrote [6, 7] verified 8 rows
replay wrote [] verified 8 rows
serial [('manual', 'NULL', '8ba478b369242874'), ('untouched', 'B', '4bcf61ea241051a2'), ('sibling', 'B', 'f751bee70c0110bf')]
deliver B ['sibling']
deliver A ['untouched']
deliver A []
late [('manual', 'NULL', '8ba478b369242874'), ('untouched', 'B', '4bcf61ea241051a2'), ('sibling', 'B', 'f751bee70c0110bf')]
upstream {'hit_count': 4, 'miss_count': 0}
control 00e90bfb1de00156f00b7c1a4e16f602c872e77b4fa64bc026eae646b5f626fa
url_guard [(None, '8ba478b369242874'), ('B', None), ('B', 'f751bee70c0110bf')]
operation_guard [(None, '8ba478b369242874'), ('B', '4bcf61ea241051a2'), ('B', 'f751bee70c0110bf')]
upstream {'hit_count': 6, 'miss_count': 0}
```

原八行另用一份 `fixtures/db/golden.db` 临时副本独立产生串行参考值。七条普通影片依次分布在 `Show`、`Show`、`Show`、`Show/Art`、`Show/Art/Sub`、`Show`、`Show/BG`。调用冻结 `_apply_scraped_data('Show',{'cover_remote':A,'fanart_local':'initial'},root,replace=True)`，确认实际更新七行。第 1 行走真实 ASGI multipart 上传，第 2、3 行直接调用冻结 `api_movie_change_cover(id,{'url':B或A},None)`。单片 URL 的函数对照沿用已批准 DIFF-049。随后经真实文件夹路由对 `Show/Art` 换背景 C 和封面 B，对 `Show/Art/Sub`、`Show/BG` 换背景 C，最后插入第 8 行。逐 id 读取原始三列；路径仅去掉临时数据目录前缀。脚本实跑结果如下，八行均与延迟模型相符。

```text
1 NULL 8ba478b369242874 initial
2 B covers/f751bee70c0110bf.jpg initial
3 A covers/4bcf61ea241051a2.jpg initial
4 B f751bee70c0110bf C
5 B f751bee70c0110bf C
6 A 4bcf61ea241051a2 initial
7 A 4bcf61ea241051a2 C
8 A NULL initial
frozen_eight {'hit_count': 2, 'miss_count': 0}
```

### 7.3 金标、规则与下游未决项

按 §2.1 用 `mktemp -d -t rv-b3c-r3` 生成两个独立输出目录。两次 `env -i PATH="$PATH" TZ=UTC MT_NET_OFFLINE=1 python3.11 -I tools/golden/metadata_manual.py --out "$b3c_out/$run"` 都是 66 例、40 次录制命中、0 次未命中。两份输出互比、对比提交目录的 `diff -rq` 均无差异，输入与输出清单哈希也均通过。两个临时目录已清理。目录摘要与规则验收原文节选：

```text
first 22 57c20bc445bbab38d7b6ef916c54e610a3f3a471e8c7a51ba3d48671fd491227
second 22 57c20bc445bbab38d7b6ef916c54e610a3f3a471e8c7a51ba3d48671fd491227
metadata_manual 22 57c20bc445bbab38d7b6ef916c54e610a3f3a471e8c7a51ba3d48671fd491227
$ python3.11 -I tools/golden/validate_diff_rules.py
OK contracts/diff-rules.yaml: 79 DIFF rules, 2 warning(s), 0 error(s)
$ python3.11 -I tools/golden/validate_diff_rules.py --coverage
DIFF coverage: 79 entries
OK contracts/diff-rules.yaml: 79 DIFF rules, 2 warning(s), 0 error(s)
```

DIFF-080…087 仍为 `refuse-pass`。DIFF-087 继续仅索引 B3c 单片入口，决策归 DIFF-072。此结论仅放行 **B3c 规格卡**。`metadata.applied` 与 `artwork.set_cover_local` 如何共享持久操作标识、绑定原始目标及字段提交、恢复未投递任务与成功写序，是 E10/E11/D3c/D3d 的**跨卡 CCR，待定稿**。`specs/metadata-manual.md:158` 已明确该依赖；受审版本 `rust/crates/storage-api/src/command.rs:247` 仍为 `NoLease, false`。真实 Rust 消费者与重启恢复未执行，须在契约获批并实现后按相同调度复验。

### 本轮自查

| 轮次 | 量 | 质 | 关联 | 方式 | 下一轮 |
|---|---|---|---|---|---|
| 第 3 次评审（未满 20 轮对话） | 保留逐行终态与必要命令 | 串行对照取自冻结处理函数，延迟结果标为模型 | 只复核 R1-01 及所需的下游契约 | 按受审 SHA、写入行、最终两列定位 | 下游实现按同序复验，增加重启恢复 |
