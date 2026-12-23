# B3b 评审

> **需修改**（CRITICAL 0 · HIGH 4 · MEDIUM 2 · LOW 1）。M1 两种合并模式及 M8 的 Python 清列清单与源码一致。单靠本文实现，旧库空根、逐集失败、演职员编码和异步封面回写都可能产生不同的最终行。
>
> 评审分支 `claude/rv-b3b-a8f960`。被评审分支 `claude/rr-b3b-merge-8e7696`，起点 `a886ee3`，最终 `48449bd`。与 `rust-refactor` 的共同基线 `d366a64`，冻结 Python `7975fff`。第 1 轮，2026-11-28。独立规格评审，专项评审未调用。

开工记录原文：

```text
$ git branch --show-current
claude/rv-b3b-a8f960
$ pwd
/Volumes/STU/Code/mediatree/.claude/worktrees/rv-b3b-a8f960
$ git log --oneline rust-refactor..HEAD
a886ee3 test(B/B3b): 记录离线双跑与逐列规格复核证据
87872a2 docs(B/B3b): 记录元数据合并的五条命令与离线金标
```

## 1. 十步检查

| 步骤 | 结果 | 证据 |
|---|---|---|
| 1 路径边界 | 通过 | 初始 16 文件，最终 17 文件。已有文件只在 `09-diff-registry.md` 表尾、`contracts/diff-rules.yaml` 规则列表末尾追加。其余均是 B3b 自己的文件。 |
| 2 篡改与提交信息 | 通过 | 冻结源码零差异，受保护的规划、其他规格、原有夹具、旧规则、现有测试均无改动，三条作者提交正文见 §2。 |
| 3 金标复现 | 通过 | 两次独立副本，调用环境中无令牌，回放 16 次命中、5 次预期缺录。12 个文件含清单，与仓库逐字节一致。 |
| 4 随机证据抽查 | 有缺口 | 固定种子抽取 24 条，逐条见 §3。 |
| 5 分支覆盖 | 需修改 | 两个独立可空列、异常前已提交的成功集、普通与逐集 credits 的结构差异，见 §2.3、§4。 |
| 6 五条写命令 | 需修改 | 四条 Scoped、一条 NoLease 注册无误；按命令的判定见 §3.1。 |
| 7 八条待批 DIFF | 基线属实 | 每项复现和建议见 §3.2；R-079 对可达入口的说明遗漏单片路由。 |
| 8 跨卡边界 | 需对齐 | B3a 的待审清理要求滞后；B3c 的异步图片 SQL 会把已清空的本地键写回来。见 §3.3。 |
| 9 补规则与验证 | 已补齐 | rebase 至 `48449bd`，默认和 `--coverage` 均退出 0。8 项待批准均 `refuse-pass`。 |
| 10 结论 | **需修改** | §4 含 4 项 HIGH；交 D3c 实现前须复评。 |

## 2. 独立验收

### 2.1 分支与补规则

`git diff --stat rust-refactor...HEAD` 初始末行 `16 files changed, 3163 insertions(+)`。最终输出如下。

```text
$ git rebase claude/rr-b3b-merge-8e7696
Successfully rebased and updated refs/heads/claude/rv-b3b-a8f960.
$ git rev-parse --short HEAD
48449bd
$ git diff --numstat a886ee3..HEAD
100	0	contracts/diff-rules.yaml
210	0	docs/rust-refactor/lanes/B/B3b.md
$ git diff --stat rust-refactor...HEAD
 contracts/diff-rules.yaml                          | 100 ++++
 docs/rust-refactor/09-diff-registry.md             |   9 +
 docs/rust-refactor/lanes/B/B3b.md                  | 384 ++++++++++++++
 docs/rust-refactor/specs/metadata-merge.md         | 176 +++++++
 fixtures/golden/metadata_merge/MANIFEST.json       |  44 ++
 fixtures/golden/metadata_merge/artwork.json        | 348 +++++++++++++
 fixtures/golden/metadata_merge/clear.json          | 269 ++++++++++
 fixtures/golden/metadata_merge/episode_edges.json  | 187 +++++++
 fixtures/golden/metadata_merge/episode_offset.json | 112 +++++
 fixtures/golden/metadata_merge/episodes.json       | 192 +++++++
 fixtures/golden/metadata_merge/fields.json         | 285 +++++++++++
 fixtures/golden/metadata_merge/library_review.json |  90 ++++
 fixtures/golden/metadata_merge/movie_replay.json   |  40 ++
 fixtures/golden/metadata_merge/movie_review.json   | 355 +++++++++++++
 fixtures/golden/metadata_merge/scope.json          | 206 ++++++++
 fixtures/golden/metadata_merge/siblings.json       | 117 +++++
 tools/golden/metadata_merge.py                     | 559 +++++++++++++++++++++
 17 files changed, 3473 insertions(+)
$ git log --format=%B rust-refactor..HEAD
test(B/B3b): register pending diff rules for DIFF-072…079

test(B/B3b): 记录离线双跑与逐列规格复核证据

docs(B/B3b): 记录元数据合并的五条命令与离线金标
```

`git diff -U0 rust-refactor...HEAD -- docs/rust-refactor/09-diff-registry.md` 只有 `@@ -94,0 +95,9 @@`。`git diff -U0 a886ee3..HEAD -- contracts/diff-rules.yaml` 只有 `@@ -1363,0 +1364,100 @@ diff_rules:`。`git diff --exit-code 7975fff -- backend/app` 和 `git diff --check rust-refactor...HEAD` 均无输出、退出 0。`ruff check --no-cache tools/golden/metadata_merge.py` 输出 `Ruff: No issues found`。

初版运行 `python3.11 -I tools/golden/validate_diff_rules.py` 退出 1。失败输出原文节选：

```text
ERROR: coverage: DIFF-072 (按单片 ID 重刮会替换同目录和子目录的其他影片) has no rule
ERROR: coverage: DIFF-073 (目录名中的 LIKE 通配符扩大元数据写入范围) has no rule
ERROR: coverage: DIFF-074 (单季封面传播到同一父目录下所有后代，远程图与本地键可能不一致) has no rule
ERROR: coverage: DIFF-075 (把首个子目录复制给其他子目录时二次编码演员表并清掉未复制字段) has no rule
ERROR: coverage: DIFF-076 (清除刮削数据仍保留六个扩展字段) has no rule
ERROR: coverage: DIFF-077 (增量合并换源时保留上一来源的专用 ID) has no rule
ERROR: coverage: DIFF-078 (待审匹配经精确重刮后仍保留旧候选) has no rule
ERROR: coverage: DIFF-079 (元数据目录写入在空 media_root 时横跨媒体库) has no rule

FAIL 8 error(s), 2 warning(s)
```

同步后两条命令输出节选（两条均退出 0）：

```text
$ python3.11 -I tools/golden/validate_diff_rules.py
note: rules: 79
note: registry entries: 79, covered: 79
note: reader verdicts: 79 rules checked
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

覆盖表的 R-072…078 为 `pending / refuse-pass`，R-079 为 `not_applicable / refuse-pass`。两条告警在初版即存在。

### 2.2 金标

两个运行只替换 MANIFEST 的 `--out`，输出目录由系统临时创建并在比对后清除。`env -i` 去除包括凭据在内的继承变量。脚本内部设置离线占位值 `offline-fixture` 才能进入 TMDB 分支，同时禁止 socket 连接并安装回放传输（`tools/golden/metadata_merge.py:468-469,553-555`）。

```bash
set -e
review_tmp=$(mktemp -d /tmp/b3b-review.XXXXXXXX)
trap 'rm -r -- "$review_tmp"' EXIT
review_path=/Users/samw.stu/.local/share/uv/python/cpython-3.11.15-macos-aarch64-none/bin:/usr/bin:/bin
for run in run1 run2; do
  env -i PATH="$review_path" TZ=UTC MT_NET_OFFLINE=1 python3.11 -I tools/golden/metadata_merge.py --out "$review_tmp/$run"
done
diff -qr "$review_tmp/run1" "$review_tmp/run2"
diff -qr "$review_tmp/run1" fixtures/golden/metadata_merge
```

```text
11 datasets; replay hits=16 misses=5
directory_sha256=803e4e186520b5a0f5983d95f35faa831a2bbd61386eb6772e1301338dc811ac
11 datasets; replay hits=16 misses=5
directory_sha256=803e4e186520b5a0f5983d95f35faa831a2bbd61386eb6772e1301338dc811ac
```

两次 `diff` 均静默退出 0。哈希与卡级记录一致。rebase 新增的提交只涉及规则和卡片，以上输入与输出没有变化。Rust/TS 构建、fencing 故障注入和跨进程 artwork 延迟测试未执行，本卡没有相应实现。

### 2.3 冻结 Python 的增补探针

在临时库调用生产路由函数及写函数。两次单片调用都使用 `fixtures/upstream` 的 603 详情。季缓存用合法 JSON 对象模拟一条缺少 `episode_number` 的旧缓存记录，逐集详情仍从录带读取。第二连接只读已提交行。

```bash
env -i PATH=/Users/samw.stu/.local/share/uv/python/cpython-3.11.15-macos-aarch64-none/bin:/usr/bin:/bin TZ=UTC MT_NET_OFFLINE=1 python3.11 -I -B - <<'PY'
import asyncio, logging, os, sqlite3, sys, tempfile
from pathlib import Path
sys.path[:0] = [str(Path(p).resolve()) for p in ('backend','tools/golden')]
logging.disable(logging.CRITICAL)
from upstream_replay import Tape, guard_offline, install_on_httpx
async def run(tmp):
    os.environ.update(DATA_DIR=tmp, TMDB_ACCESS_TOKEN='offline-fixture')
    guard_offline(); tape = install_on_httpx(Tape(Path('fixtures/upstream')), allow_live=False)
    from app import database as d, tmdb, scanner
    from app.main import api_movie_manual_scrape, api_library_clear
    await d.init_db(); db = await d.get_db()
    rows = [('old',None,'shared'),('a','A','shared'),('b','B','shared'),('missing','A',None),('empty','A',''),('literal','A','None/Part'),('/E01.mkv','A','TV'),('/E02.mkv','A','TV')]
    await db.executemany("INSERT INTO movies(path,media_root,folder_levels,code,pending_review) VALUES(?,?,?,'',1)",rows); await db.commit()
    async def values(q): return [tuple(r) for r in await (await db.execute(q)).fetchall()]
    req = {'scraper':'tmdb_movie','source_id':'603'}
    try:
        for i in (1,4):
            result = await api_movie_manual_scrape(i,req); print('manual',i,result['ok'],await values('SELECT path,title FROM movies WHERE id BETWEEN %d AND %d ORDER BY id'%(i,i+2)))
        print('before clear',await values("SELECT cover_remote IS NOT NULL, cover_local FROM movies WHERE id=2"))
        await scanner.clear_library_scraped_data('A')
        print('after clear',await values('SELECT cover_remote, cover_local, pending_review FROM movies WHERE id=2'))
        await d.set_scraper_cache('tmdb','season:1399:1',{'episodes':[{'episode_number':1,'name':'first'},{}]})
        try: await tmdb.match_episodes_in_folder('1399',1,'TV','A')
        except KeyError as e: print('match',repr(e))
        with sqlite3.connect(Path(tmp)/'browser.db') as check:
            print('committed',check.execute("SELECT path,tmdb_episode,episode_title FROM movies WHERE folder_levels='TV' ORDER BY id").fetchall())
        print('tape',len(tape.hits),len(tape.misses))
    finally:
        await d.close_db_pool()
        if tmdb._tmdb_client: await tmdb._tmdb_client.aclose()
with tempfile.TemporaryDirectory() as tmp: asyncio.run(run(tmp))
PY
```

```text
manual 1 True [('old', '黑客帝国'), ('a', '黑客帝国'), ('b', '黑客帝国')]
manual 4 True [('missing', None), ('empty', None), ('literal', '黑客帝国')]
before clear [(1, '4bcf61ea241051a2')]
after clear [(None, None, 1)]
match KeyError('episode_number')
committed [('/E01.mkv', 1, 'first'), ('/E02.mkv', None, None)]
tape 4 0
```

## 3. 规格覆盖抽查

`spec` 行号指 `specs/metadata-merge.md`。从第 11–139 行含标识符的规则表数据行，用 `random.Random(7975).sample(pool,24)` 抽取并排序。Python 短路径相对 `backend/app/`。样本名指 `fixtures/golden/metadata_merge`，仅涉及路由的行另对照同分支源码及 B3c 规格；“源码”表示此细分支未作为 B3b 动态断言。

| spec 行 | 规则 / 对照样本 | 冻结 Python 证据 | 判定 |
|---:|---|---|---|
| 11 | 代表集任一 credits 非空则同步写两组，`library_review` | `scanner.py:672-691` | 一致 |
| 16 | 设置 none 先存设置再取消、清库；直接清库先验根，`clear` + 源码 | `main.py:222-228,272-282`，`database.py:1303-1313`，`scanner.py:507-513` | 一致 |
| 27 | 片详情失败与无输入文案；有效目录应用可零行成功，B3c §2.2/2.6 + `artwork` 零行 | `main.py:436-447`，`scanner.py:1249-1251,1688-1706` | 一致 |
| 28 | 无普通行与手动 Javdatabase 门禁，B3c §2.3/2.4 | `scanner.py:1391-1402,1575-1578,1590-1601` | 一致 |
| 29 | 按 ID 审批无行仍成功，读队列按需解码，`movie_review`、`backend/tests/test_p1_scraper.py:335,385` | `database.py:1492-1517`，`main.py:881-889` | 一致 |
| 40 | 六扩展列中的五个普通文本按空串合并，`fields` | `scanner.py:332-337,368-373,403-408` | 一致 |
| 43 | 来源列优先 `scraper_source`，`fields`、`movie_review` | `scanner.py:325,357,394` | 一致 |
| 44 | 通用 ID 独立绑定，数值 0 与非零走不同分支，`fields` | `scanner.py:326-328,395-397`，`db/migrations.py:110-112` | 一致 |
| 46 | 数值 0 与空串都是可写值，`fields` | `scanner.py:312-322,346-354,383-391` | 一致 |
| 47 | `cast/crew` 接受字符串并再次编码，`fields`、`siblings` | `scanner.py:330-331,355-356,392-393` | 一致 |
| 49 | 主 UPDATE 即使空输入也更新 `updated_at`，`fields` | `scanner.py:374,409,422-436` | 一致 |
| 72 | UTF-8 URL 作 MD5 取 16 位，已存在的文件直接命中，`artwork` | `scanner.py:477-482`，`covers.py:84-92` | 一致 |
| 74 | 下载失败时增量保留旧键、replace 清键，`artwork` | `scanner.py:462-483,497-501`，`covers.py:114-116` | 一致（Python） |
| 80 | 空季且季号正才进偏移，`episode_edges`、`episode_offset` | `tmdb.py:549-563` | 一致。该处 `try` 只包偏移调用。 |
| 81 | 主查询恒按库筛，只看路径 stem；基本解析失败再用内联正则，`episodes`、`tmdb.season_merge` | `tmdb.py:566-593`，`anime_naming.py:113-141` | 一致 |
| 84 | 核心写入直接绑定季、集、类型，四个文本空值保旧，`episode_edges` | `tmdb.py:607-620` | 一致 |
| 124 | 清 26 个 NULL，`clear` | `scanner.py:992-998` | 一致 |
| 125 | 演职员清为字面 `'[]'`，`clear` | `scanner.py:999` | 一致 |
| 126 | 清库更新时间，`clear` | `scanner.py:1000-1004` | 一致 |
| 127 | Python 保留六列与待审状态、提交后丢弃取消/进度，`clear`、`metadata_orchestration/none_entry` | `scanner.py:991-1008` | 一致 |
| 135 | 先提交元数据，另写键，`artwork` 与 §2.3 | `scanner.py:477-501,992-1004` | **spec 没写清**。积压事件在清库后恢复时，最终值缺保证（R1-01）。 |
| 136 | 匹配项准备好后一批提交，`episodes` 与 §2.3 | `tmdb.py:595-635`，`database.py:1430-1440` | **不一致**。后续行报错时，Python 已持久化的前缀会丢（R1-02）。 |
| 138 | 清库命令同时清待审，`clear` 与规则 R-062 | `main.py:222-228,275-281`，`scanner.py:992-1004` | **spec 没写清**。显式清库是否也获准改变待审，和规则 scope 不一致（R1-06）。 |
| 139 | 无租约按代表行写整子树，`movie_review` 与 §2.3 | `scanner.py:1024-1043,1203-1213,1234-1236` | **spec 没写清**。两个可空列分别决定不同写集（R1-03、05）。 |

### 3.1 五条命令的实现边界

`rust/crates/storage-api/src/command.rs:240-246,349-362` 已核：owner 都是 `metadata`，注册均未实现。`args` 为动态 JSON；现有外层能装下这五条写操作。以下区分补充既有载荷定义与修改契约，未提交 CCR。

| 命令 | 已核列、顺序与事务 | 剩余实现条件 / CCR |
|---|---|---|
| `apply_scraped` | Scoped；按 M1 主写 → M3 命中时父级后代写 `cover_remote,updated_at` → replace 清目标 `cover_local`。一次短事务；主语句给出 `affected`。 | 非空库正常路径充分。空根须在 `Scope::library` 归一化前判断（`lease.rs:113-129,161-169`）。URL 非空时的延迟写须补 R1-01。若改事件/命令对外载荷形态，需要 CCR。 |
| `match_episodes` | Scoped；普通子树按具体影片 ID 写 M4 的 9 列；credits 更新只写另两列。偏移分支绑定目标季、偏移集，不写 credits。 | `episodes[]` 未定逐项 wire 键、类型、缺省值及错误输入的事务结果；E10/D3c 需约定一个请求/应答样例，区别“没有 credits”和“一侧为空”。保留外层可在既有 `args` 中细化。如需改 WIT，需要 CCR。见 R1-02、04。 |
| `mark_pending_review` | Scoped；字段合并及可选逐集之后单独提交，精确目录+库绑定。按 DIFF-019 跳过特殊集。写整数 1 与七键原序 JSON TEXT；无 `updated_at`。 | 现有签名足够。候选最后一键 `source` 与影片列的回退优先级相反，`movie_review` 有双来源值对照。 |
| `clear_scraped` | Scoped；非特殊集 M8 的 26 个 NULL、两个 `'[]'` 与 `updated_at` 一次提交。切 none 还须清两列待审、阻断迟到写。 | `args` 草案只有 `media_root`，无法区分设置切换和显式清库。先定 R1-06 适用范围；若须增加区分入口的签名，需要 CCR。 |
| `apply_movie` | NoLease，不传 `scope/fence`。事务内查代表行与角色，再按其库及目录做 M1–M3；可选逐集/打标另发 Scoped 命令。 | `NoLease` 不等于跨库授权。空库和 NULL 目录见 R1-03、05。若变更租约类型，需要 CCR；若只改命中范围则是产品 DIFF 的决定。 |

### 3.2 DIFF-072…079 的独立核对

步号从 1 起，样本由 §2.2 的命令生成。建议均未批准，不能据此改变基线。

| DIFF | 复现与实测读数 | Python 依据 | 分类建议与用户影响 |
|---|---|---|---|
| 072 | `movie_review` 第 3 步选一片重刮，`affected=3`；同层另一片和子目录普通片均被替换。 | `scanner.py:1024-1035,1111-1113,422-427` | **需要用户决定**。单片只改选中项能保护同目录的其他电影，但会改变整季共用资料的现有用法。 |
| 073 | `scope` 第 1 步目标 `节目_1%`，`affected=2`。`节目A12/子` 也改，`节目A12` 本层不改。 | `scanner.py:422-427,443-450`，`tmdb.py:566-570` | **应在 Rust 中修复**。按字面匹配并保留路径分隔符边界，名称相近的目录不会被误写。 |
| 074 | `artwork` 第 5 步目标 `剧场/Season 7` 无片，返回 0，仍有 4 行变化；与其他步骤联查，兄弟季远程图变、本地键保旧。 | `scanner.py:436-496` | **需要用户决定**。可以保留全剧统一封面，也可以让每季独立；两种行为在多季库里直接可见。 |
| 075 | `siblings` 第 1 步比较目标的 `cast/crew` 原始 TEXT：一次 JSON 解码得到字符串；目标原有类型/标语等被清。 | `scanner.py:1330-1351,330-331,355-356,368-373` | **应在 Rust 中修复**。演职员应能一次解码成列表；未随复制传入的字段应明确哪些保留，避免兄弟目录丢资料。 |
| 076 | `clear` 第 1 步从 `rich()` 的非空 6 列起算，前滚稀疏 delta 后六列仍为旧值。 | `scanner.py:332-337,992-1001` | **需要用户决定**。清理后要不要保留已有分类、制片厂和分级，会改变库里仍能看到的数据。 |
| 077 | `fields` 第 6、7 步先 replace 写 TMDB 603，再增量写 Bangumi `007`；对齐前一步仍有 `tmdb_id=603`。 | `scanner.py:319-329,390-398` | **需要用户决定**。跨源保留可以继续使用旧链接；只留当前源可以避免打开上次匹配的影片。 |
| 078 | `movie_review` 第 3 步写宽松候选，第 4 步精确命中仍留原两列，第 5 步显式审批才清目标。 | `scanner.py:1111-1149`，`database.py:1503-1510` | **应在 Rust 中修复**。同一条影片已获精确匹配时，待审队列不应继续展示失效候选。 |
| 079 | `scope` 第 2 步空根命中两库，共 4 行；§2.3 又由手动单片路由函数触发旧行 NULL 根，A、B 两库均变。 | `scanner.py:429-435,452-460,470-475,490-496,1203-1213` | **应在 Rust 中修复**。重刮旧影片不应覆盖其他库。拒绝空根时的用户提示和后续逐集/打标处理应一并定稿。 |

### 3.3 B3a / B3c 交接

- `metadata-orchestration.md:10,328-335` 将列语义交给 B3b，将手动路由交给 B3c。B3a 仍在 `:218,356,557,568,774` 写“24 列”和不清待审。Python 实数为 26 个 NULL 加两个 `'[]'`；Rust 切 none 以 DIFF-062 为准。B3a `:621` 的父/子都打标是多次目录编排的观察，单次 M7 严格等值。其 `:753` 对候选按 JSON 对象断言，不检验 B3b 所需的 TEXT 字节顺序。
- 执行 `git show claude/rr-b3c-manual-bb5f7b:docs/rust-refactor/specs/metadata-manual.md`，只读版本 `f86047b`。B3c `:14,38-50,68-72,98-104` 的代表行、`affected`、季 0 和打标条件与 Python 及 B3b 大致相符。其 `:33` 明确“有已知库”才会因未知根而 404；B3b 遗漏此前提。B3c `:130` 对延迟封面给出的 UPDATE 与 B3b R1-01 是同一处交接风险，双方须采用同一验收序列。

## 4. 问题表（按严重级别）

| 编号 | 严重级别 | file:line | 触发与原因 | 建议改法 / 验收 |
|---|---|---|---|---|
| R1-01 | HIGH | `specs/metadata-merge.md:135,138-141`；B3c `metadata-manual.md:130` | 先刮出海报 A，再清库或替换成无图结果。字段事务已清 `cover_local`，积压的 A 下载在其后完成，按 B3c 的子树 UPDATE 仍会写回旧键。即使同 key 事件按序投递，清库也不依赖图片消费者。§2.3 给出 Python 终态 `(NULL,NULL)`；按所写 SQL 推演 Rust 为 `(NULL,key_A)`。R-008 仅放过中间状态。 | 写出逐行防迟到的约束及事件失效条件。验收“暂停 artwork → 应用 A → 清库或 replace 无图 → 恢复 → 重放旧事件”；并验证兄弟季仅传播远程图的 DIFF-074 基线。不要只按当前 URL 判断有效性，那会混淆纯兄弟季远程图传播与新一轮本地键写入。若需改事件或 artwork 命令签名，标明需要 CCR。 |
| R1-02 | HIGH | `specs/metadata-merge.md:136,146` | 缓存季内先一条可匹配记录、后一个缺 `episode_number` 的对象。第一集详情写缓存时提交了该集 SQL；第二集抛错。§2.3 的第二连接证实第一集已经落盘。按“全部准备好再发一条命令 / 出错全回滚”会保留零集；这超出可见时序差异。`tmdb.py:447-449,595-596,623-635`，`database.py:1420-1427,1436-1440`。 | 写明错误分支对已成功前缀的处置，提供一份失败后的持久行集金标。若选择统一整批原子失败，登记待批准 DIFF，并区分普通路径向调用方抛出和偏移路径被 `tmdb.py:554-563` 捕获。 |
| R1-03 | HIGH | `contracts/diff-rules.yaml:1455-1462`；`specs/metadata-merge.md:139-141` | 目录 HTTP 接口验根，单片入口从行取根。`media_root` 允许 NULL，启动时删除 `media_root=''` 不会删 NULL（`db/migrations.py:126`，`main.py:83,436-447`）。§2.3 以有效 TMDB ID 调用实际路由函数即可改两个其他库。R-079 只安排内部 helper 的对照；spec 仅对 Scoped 提醒，未明确 NoLease 的旧行处置及后续 Scoped 调用。 | 给 R-079 增加可构造旧行的单片路由情形，分别记录 `''` / NULL 的基线和禁止跨库的目标；在 DIFF-079 决议前明确挂起该分支。规定拒绝条件、返回及后续命令，不把缺失根归一成 `library:/`。 |
| R1-04 | HIGH | `specs/metadata-merge.md:11,85,136` | 普通电影 `cast` 的原文含 `role/job/department/.../source`（`scrapers/utils.py:14-23`）；代表集预取和逐集 `cast` 却按 `name,character,id,person_id,profile_path` 顺序生成，crew 对应 `job`（`tmdb.py:505-517`）。`episodes.json:149-150` 和 `movie_replay.json:20-22` 有可直接对照的真实值。现有 WIT `staff` 是 `role` 和字符串 `person-id`，没有原始 `id`，`episode.cast/crew` 仍复用它（`mediatree-scraper.wit:29-37,111-119`）。照相同结构序列化会改变两列 TEXT，影响全目录和单集。 | 列出两种输入的键、顺序、缺键和显式 null；例如缺 `id` 应为 `id:null,person_id:""`，显式 null 则 `person_id:"None"`。在 E10→D3c 交接给一个精确请求示例，说明如何保真还原这两种对象；不能无损表达时明确 WIT **需要 CCR**。 |
| R1-05 | MEDIUM | `specs/metadata-merge.md:57-64,102` | `folder_levels=NULL` 与 `''` 的绑定不同。手动单片不拒绝无目录名；`movie.get('folder_levels','')` 取到 None，SQL 等值参数 NULL，模式参数却是字面 `'None/%'`（`scanner.py:425-427,1208-1213,1234-1236`）。§2.3 中目标没变，`None/Part` 被改。自动单片会在 `scanner.py:1037-1038` 提前拒绝。 | 增加可空层级的自动/手动对照和金标；若 Rust 希望拒绝手动旧行而避免改错目录，列为产品差异。 |
| R1-06 | MEDIUM | `specs/metadata-merge.md:138` | 直接 `POST /api/library/clear` 只调用 Python 清理，`pending_review` 得以保留（`main.py:222-228`，§2.3）。B3b 要求该入口也按 DIFF-062 清待审，但 R-062 的 route scope 只有 `catalog.library_settings.save`（`contracts/diff-rules.yaml:1232-1242`）。输入同为 `{media_root}` 时下游无法按入口独立决定。 | 明确 DIFF-062 是否也覆盖显式清库，并同步规则/验收；若两入口应有不同清理范围，要给命令提供可区分的输入并标明是否需要 CCR。 |
| R1-07 | LOW | `specs/metadata-merge.md:22` | 写为未知根一律 404。`main.py:153-173` 只有 `known_roots` 非空且未能规范化才拒绝，列表为空时继续以原输入查询库状态；B3c `:33` 已有此前提。 | 引用 B3c 共用根校验或补一句前提，以免空配置时新增 404。 |

## 5. 复评记录

第 1 轮评审结束，待作者修改后逐项复核。上述建议未修改 09、任何契约、实现或金标。

## 自查

| 轮次 | 量 | 质 | 关联 | 方式 | 下一轮怎么改 |
|---|---|---|---|---|---|
| 首轮交付（对话未满 20 轮） | 附相关输出节选 | 已区分实跑、源码与 Rust 推演 | 限五条命令及交接 | 先结论，问题逐条可复验 | 复评按问题编号核新提交，重复独立验收 |

## 6. 第二轮复评 · 2026-11-28

**通过**。实际被审提交 `ebd159840076c96258761ec264f41aef75579ba9`。B3b 首轮七项全部关闭，未结 CRITICAL 0、HIGH 0、MEDIUM 0、LOW 0。15 组活动数据在系统禁网环境中独立生成两遍。`scope.json` 单独与历史 Git 对象核对。本轮没有执行该归档场景。B3c 引用仍待更新，下游契约和产品决议见 §6.2。

### 6.1 逐项结论

| 问题 | 复评 | 独立依据 |
|---|---|---|
| R1-01 迟到的封面回写 | 关闭 | B3b `specs/metadata-merge.md:152-161` 确定字段提交时的影片集合、逐行写序、清键和手动接管边界。增量下载失败保留此前成功结果；兄弟季仅传播远程图。`artwork_delivery` 第 2、10 步清库后旧任务全部写 0 行，第 9 步两行中只有一行可写。第 5 步目标行远程 URL 的键为 `2d2bb6491d3ec997`，本地为 NULL；第 7 步远程键已为 `5eae345ee6d95366`，其自身仍有效的下载写入本地键 `2d2bb6491d3ec997`。仅比较当前 URL 会对这两个场景作出错误判断。同步 Python 供最终值，延迟和重复投递由离线模型验证（`tools/golden/metadata_merge.py:260-343`）。 |
| R1-02 逐集出错时已提交的字段 | 关闭 | B3b `:163-179` 分开核心列和两列 credits。两份独立临时库都在第二集遇同一错误。此时独立读者看到 E01 核心列，写连接还看到 40 名演员和 5 名职员。回滚后读者仍见两张空人员表；另一副本在无关缓存提交后可读到完整 credits。两例的 E02 均保留原值。M5 异常由外层捕获并返回 0，与普通路径向调用者抛错分开。依据 `tmdb.py:549-563,595-635,785-803`、`database.py:1430-1440`、生成器 `:403-472`。 |
| R1-03 缺少所属库的代表行 | 关闭 | 只读核对 `db/migrations.py:93,126`、`main.py:83,428-446`、`scanner.py:1024-1038,1203-1213` 及 `storage-api/src/lease.rs:126-129,229-235`。B3b `:185-189` 已区分 NULL 与空串、目录与单片，明确在归一化前判断，拒绝后影片、事件和后继命令均无变化。R-079 把两个单片入口列入范围，仍为 `pending/refuse-pass`。§4.3 的错误返回为待决建议。 |
| R1-04 演职员逐字节投影 | 关闭 | 对照 `tmdb.py:235-244,502-517`、`scrapers/base.py:199-213` 与 `scrapers/utils.py:14-23`。`credit_shapes` 对同一组合成人员的四段 TEXT 全串断言，普通与逐集的键序不同，缺失 ID 保留空字符串，显式 null 的 `person_id` 为 `"None"`。B3b `:55-62,171-183` 给出请求应答、`cast_text/crew_text` 原样绑定和 WIT 的保真界限。真实录带的对应投影也在本轮重生成。 |
| R1-05 层级为 NULL 或空串 | 关闭 | B3b `:73` 说明两个绑定参数及自动、手动的各自结果。`nullable_folder` 的四步只在一个有效库操作：自动两步都返回 `No folder name`；两次手动成功，分别影响零行和一条空串层级行。见 `scanner.py:425-427,1032-1038,1209-1213` 和生成器 `:512-541`。 |
| R1-06 显式清库与切换 none | 关闭 | `main.py:222-228,269-283` 和 `scanner.py:992-1004` 均调用同一清理函数。`artwork_delivery` 第 2、10 步实际调用这两个路由函数，冻结 Python 均保留待审两列。R-062 `contracts/diff-rules.yaml:1232-1242` 只涵盖保存设置切到 none。B3b `:147,150` 给出的 Rust 预期为显式清库保留、切 none 才清两列，并已标记区分调用原因需要 CCR。 |
| R1-07 未知库根的 404 前提 | 关闭 | B3b `:22` 与 `main.py:153-173` 一致。已知根列表非空且无法规范化才报 404；列表为空时继续验证库是否启用。此项为源码核对。 |

### 6.2 跨卡交接和实现准入

只读核对 B3c `98890f7:docs/rust-refactor/specs/metadata-manual.md:14,158-181,232-237`。B3c 已覆盖手动上传、重选同 URL、批次中部分行接管、只换背景和新增影片；自动操作的失效条件归 B3b。B3c 第 14、237 行固定引用的仍是 `48449bd`，第 170 行提及当前 `cover_remote`；该版未直接引用 `ebd1598` §4.1。整合时应更新 B3c 引用，并用 §6.1 的第 7 步说明兄弟季传播不能取消本行先前下载的资格。B3b 自身已给出该规则及反例。卡片 `lanes/B/B3b.md:379` 记录的是当时看到的 B3c `f86047b`，不能用来确认两个新版之间已同步。

下列边界已经写明，需要契约负责人裁决后才能据此实现。本次没有提交或批准 CCR。

- 自动封面事件和存储回写需要可恢复的持久操作标识，能指向字段事务的原目标和顺序。当前事件数据与 artwork 命令没有此约定。B3b §4.1。
- 逐集失败的已提交前缀、尚未提交的尾部、读己之写和后继提交/回滚需要跨模块生命周期约定。统一丢弃尾部或整批回滚会改变已测终态，另需产品 DIFF。B3b §4.2。
- 逐集原始 `id` 的类型以及完整有序 TEXT 不能从共享 WIT `staff.person-id: option<string>` 无损还原。WIT 变更须走 CCR，`match_episodes` 示例说明 D3c 如何接收保真值。`rust/plugins/wit/mediatree-scraper.wit:29-37,111-119`。
- 清库原因若作为必填命令字段，需要 CCR。缺根旧行的处理另外受 DIFF-079 约束；DIFF-072…079 均待批准。Rust 真实消费者的重启、fencing 和字段事务与事件发布的恢复，留给实现卡验收。

### 6.3 独立命令与读数

首轮报告在提交 `45d5db4`。开工时 `git status --short --branch` 只输出 `## claude/rv-b3b-a8f960`。执行 `git rebase --onto ebd1598 48449bd` 后首轮报告提交为 `5998c10`，前后 `git rev-parse HEAD:docs/rust-refactor/lanes/B/B3b.review.md` 均为 `b0c450ace735a1da71d03bfb5bad4f8a4f0e57a6`。`git diff --exit-code 7975fff -- backend/app` 和 `git diff --check 48449bd..ebd1598` 均静默退出 0。

```bash
set -e
review_tmp=$(mktemp -d /tmp/b3b-r2.XXXXXXXX)
trap 'rm -r -- "$review_tmp"' EXIT
review_path=/Users/samw.stu/.local/share/uv/python/cpython-3.11.15-macos-aarch64-none/bin:/usr/bin:/bin
for run in first second; do
  env -i PATH="$review_path" TZ=UTC MT_NET_OFFLINE=1 /usr/bin/sandbox-exec -p '(version 1)(allow default)(deny network*)' python3.11 -I tools/golden/metadata_merge.py --out "$review_tmp/$run"
done
diff -qr "$review_tmp/first" "$review_tmp/second"
diff -qr "$review_tmp/second" fixtures/golden/metadata_merge
```

```text
16 datasets; replay hits=20 misses=5
directory_sha256=0ad9c10efbb6d86748c3ad3451c9904b3b75a66c918ff3f4caa2502aae5f9c4e
16 datasets; replay hits=20 misses=5
directory_sha256=0ad9c10efbb6d86748c3ad3451c9904b3b75a66c918ff3f4caa2502aae5f9c4e
```

两条 `diff` 均退出 0。重新计算 27 个输入和 16 个数据集的 SHA-256，并将归档字节与 `git show 87872a2:fixtures/golden/metadata_merge/scope.json` 的输出比较。`datasets()` 的 15 项分别运行，`generate()` 另外读入和校验该历史文件（生成器 `:646-723`）。独立统计原文：

```text
generated 15 archived 1 manifest inputs 27 scope sha256 e378e3c7a94823ecdc619d961338e4a76eff0ab9d5bd4a0f7516aaeaf23f51e4
generated steps 46 archived steps 3
episode_prefix KeyError('episode_number') [(0, 0), (40, 5)] final [0, 0]
episode_prefix_commit KeyError('episode_number') [(0, 0), (40, 5)] final [40, 5]
step 2 writes [0, 0]
step 5 writes [1, 0, 0, 0]
step 7 writes [1, 1, 0, 0, 0, 0]
step 9 writes [1, 0, 0, 0, 0, 0, 0]
step 10 writes [0, 0, 0, 0, 0, 0, 0]
```

规则及静态检查输出节选；各命令退出 0。

```text
$ python3.11 -I tools/golden/validate_diff_rules.py
note: registry entries: 79, covered: 79
OK contracts/diff-rules.yaml: 79 DIFF rules, 2 warning(s), 0 error(s)
$ python3.11 -I tools/golden/validate_diff_rules.py --coverage
DIFF coverage: 79 entries
DIFF-079  待批准        R-079  pending         refuse-pass   pending: 不放行，按 Python 行为比较
$ python3.11 -I tools/golden/validate_diff_rules.py --self-test
self-test: 8/8 passed
negative tests: 18/18 caught
$ ruff check --no-cache tools/golden/metadata_merge.py
Ruff: No issues found
$ ruff format --check --no-cache --line-length 110 tools/golden/metadata_merge.py
1 file already formatted
```

两条告警仍是首轮的 R-003、R-023。作者卡片 §4 的哈希、五组回写计数及两类逐集终态与此次复验相符。
