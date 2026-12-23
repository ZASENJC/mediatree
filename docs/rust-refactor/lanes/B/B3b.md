# B3b · 元数据字段合并

> 车道 B　角色 规格探索　规模 L
>
> 子会话 `rr-b3b-merge-8e7696`　分支（`git branch --show-current`）`claude/rr-b3b-merge-8e7696`
>
> worktree（`pwd`）`/Volumes/STU/Code/mediatree/.claude/worktrees/rr-b3b-merge-8e7696`
>
> 起点 `rust-refactor@bedb64a`　交付复验基线 `rust-refactor@d366a64`　规格/金标提交 `87872a2`　状态 待评审
>
> 输入 `specs/metadata-orchestration.md`（B3a `16d2bf8`）、`03-contracts.md` §4、`rust/crates/storage-api/src/command.rs`。冻结 Python `7975fff`。下游 D3c、E10a、E10b。

## 0. 计划

### 0.1 规则 → 金标 dataset 映射

以下证据路径相对 `backend/app/`。数据集均在 `fixtures/golden/metadata_merge/`。

| 规则组 | Python 证据 | dataset |
|---|---|---|
| M1 输入投影、文本/数值/JSON TEXT、来源优先级、两种合并模式、额外列、时间 | `scanner.py:302-421` | `fields` |
| M2 根、子树、LIKE、特殊集、空根、rowcount | `scanner.py:422-437` | `scope`、`movie_review` |
| M3 季目录传播；替换时清旧键；下载成功、缓存命中、失败 | `scanner.py:439-501`、`covers.py:84-116` | `artwork` |
| M4 普通逐集的集合、文件名、跳过、更新、演员表 | `tmdb.py:540-636`、`covers.py:119-153` | `episodes`、`episode_edges` |
| M5 季合并偏移、无集、无匹配、保留演员表 | `tmdb.py:549-563,660-809` | `episode_offset` |
| M6 单片定位 / 拒绝 / 递归替换、兄弟传播 | `scanner.py:1023-1045,1111-1156,1234-1249,1305-1366` | `movie_review`、`siblings` |
| M7 放宽接受、精确目录、候选 JSON 字节、普通成功后旧标志、审批与清空 | `scanner.py:712-735,1126-1149`、`database.py:1503-1517` | `movie_review` |
| M1/M3/M6 已有影片的 TMDB 详情和海报 | `scanner.py:1688-1706` | `movie_replay` |
| M4/M7 库级代表集 credits 预取、增量、逐集再打标 | `scanner.py:671-735` | `library_review` |
| M8 设为 none 清列、保留列、缓存、错误 | `scanner.py:982-1012` | `clear` |
| 五条写命令的顺序、作用域、事务；已批准差异 | `scanner.py:422-501,690-735,990-1008,1111-1149`、`tmdb.py:607-635`、`database.py:1430-1440` | 以上分支导出的最终状态；Rust fencing 与中间可见性由 D3c 验证 |

### 0.2 规格抽查

| 规则 | 规格解释 | 冻结 Python 证据 | 核对 |
|---|---|---|---|
| M1 | `duration=0` 是写值 | `scanner.py:312,346,383` | 一致 |
| M1 | 两份空演员表在替换时写 NULL | `scanner.py:330-331,355-356` | 一致 |
| M1 | 替换硬清逐集简介与本地剧照 | `scanner.py:365-367` | 一致 |
| M2 | 返回值只取第一次 UPDATE 的 rowcount | `scanner.py:436,500-501` | 一致 |
| M3 | 季海报更新父目录下各子目录的远程图 | `scanner.py:439-460` | 一致 |
| M3 | 片封面写键，剧照写路径 | `scanner.py:480-489`、`covers.py:123-124`、`tmdb.py:613-619` | 一致 |
| M4 | 演员或职员任一非空，两列同时写 | `tmdb.py:623-630` | 一致 |
| M5 | 偏移取已匹配行数 | `tmdb.py:705-717,771-775` | 一致 |
| M6 | 入口按 ID 读取，写时改目录树 | `scanner.py:1024-1035,1111-1113,422-428` | 一致 |
| M7 | 打标只等值匹配目录与库，单独提交 | `scanner.py:730-735` | 一致 |
| M8 | none 写字面 TEXT `[]`，不动六个扩展字段 | `scanner.py:992-1004` | 一致 |

### 0.3 契约缺口

五个命令名见 `03-contracts.md:165-169`，`command.rs:353-362` 的 `args` 目前为 JSON。`apply_movie.movie_id` 定位代表行；`episodes[]` 可传一段已准备的核心写和 credits。首轮评审确认，命令名可沿用，但跨模块提交边界、逐行封面资格、WIT 演职员和清库入口原因尚待契约确认，详见 §4。

### 0.4 规格勘误

B3a §4 的 `clear_scraped` 保留待审是 Python 基线；Rust 须按已批准 DIFF-062 清待审。B3a 卡 Q6 的“24 个列”应以 `scanner.py:992-1000` 的逐列 SQL 为准。B4 §3.7 偏移路径的“也不下载剧照”与 `tmdb.py:775-797` 不符。

### 0.5 共享文件与可写路径

本卡仅在 `09-diff-registry.md` 表尾追加分配号段内的待批准项。其余交付均位于派发路径。

### 0.6 文件计划

| 文件 | 操作 | 预算 | 用途 |
|---|---|---:|---|
| `specs/metadata-merge.md` | 新建 | 260 行 | Python 基线和 D3c 写规范 |
| `tools/golden/metadata_merge.py` | 新建 | 450 行 | 离线生成器 |
| `fixtures/golden/metadata_merge/*.json` | 新建 | 每文件 <1 MiB | 稳定序列化的数据库差异和输入 |
| `09-diff-registry.md` | 追加 | 8 行 | 候选差异 |
| 本卡文件 | 新建 | 180 行 | 证据与交接 |

### 0.7 风险与估算

最易偏离基线的是空值在绑定前的转换、单片实际写集、逐集 cache commit 提前提交共享连接的写入。范围符合 L。

## 1. 进展

- 2026-11-27 `bedb64a` 核对冻结树、五条命令及 B3a 交接。
- 2026-11-27 `87872a2` 五条命令与 11 个数据集（31 步）已提交，并已基于 `d366a64` 独立重复生成。脚本经格式化为 559 行，超过原 450 行估算，仍在 800 行上限内。
- 交付前只读复核指出旁表为空和重复写同一时间会削弱对照。已加入非空关联行、每步独立固定 UTC 秒、逐集详情命中断言、已批准差异说明，以及冻结源码和输出目录的校验。

## 2. 验收证据

验收 3/3。① 两次全目录 sha256 且与仓库逐字节相等。② M1–M8 与五条命令均附源码行号；§0.2 的 11 条由源码核对，规格内 114 个行号区间/组合通过文件存在与范围检查。③ 同一生成器在系统禁止网络的沙箱中得到相同输出。

### 离线重复生成

```bash
set -e
export PATH=/Users/samw.stu/.local/share/uv/python/cpython-3.11.15-macos-aarch64-none/bin:$PATH TZ=UTC MT_NET_OFFLINE=1
runs=$(mktemp -d)
python3.11 -I tools/golden/metadata_merge.py --out "$runs/run1"
python3.11 -I tools/golden/metadata_merge.py --out "$runs/run2"
diff -qr "$runs/run1" "$runs/run2"
diff -qr "$runs/run2" fixtures/golden/metadata_merge
```

```text
11 datasets; replay hits=16 misses=5
directory_sha256=803e4e186520b5a0f5983d95f35faa831a2bbd61386eb6772e1301338dc811ac
11 datasets; replay hits=16 misses=5
directory_sha256=803e4e186520b5a0f5983d95f35faa831a2bbd61386eb6772e1301338dc811ac
```

两条 `diff -qr` 均退出 0、无输出。额外用 `hashlib.sha256` 从三个目录实际读取每个文件，再读清单的输入路径重算摘要，输出原文：

```text
identical files including MANIFEST: 12 verified input hashes: 22
```

### 系统禁网复验

继承上段 PATH、TZ 与 MT_NET_OFFLINE。

```bash
offline_out=$(mktemp -d)
sandbox-exec -p '(version 1)(allow default)(deny network*)' python3.11 -I tools/golden/metadata_merge.py --out "$offline_out"
diff -qr "$offline_out" fixtures/golden/metadata_merge
```

```text
11 datasets; replay hits=16 misses=5
directory_sha256=803e4e186520b5a0f5983d95f35faa831a2bbd61386eb6772e1301338dc811ac
```

5 次缺录均在脚本白名单中。3 次为指定的无录制图片，2 次为同一第九季；季偏移用例继续命中第一季和剧照。`library_review`、`episodes` 和 `movie_replay` 的真实上游请求全部命中。

### 引用与静态检查

```bash
ruff check --no-cache tools/golden/metadata_merge.py
git diff --check refs/heads/rust-refactor...HEAD
python3.11 -I - <<'PY'
import re
from pathlib import Path
text=Path('docs/rust-refactor/specs/metadata-merge.md').read_text()
refs=re.findall(r'`([\w./-]+\.(?:py|rs|md|ts)):(\d+(?:[-,]\d+)*)`',text)
for filename, ranges in refs:
    file=next(p for base in ('backend/app','docs/rust-refactor','.') if (p:=Path(base)/filename).is_file())
    assert all(1<=int(n)<=len(file.read_text().splitlines()) for n in re.split('[-,]',ranges)), (filename,ranges)
print('file:line references checked:',len(refs))
PY
```

```text
All checks passed!
file:line references checked: 114
```

### 环境与早期失败

默认 PATH 的 Python 3.11.18 在 `import aiosqlite` 时返回 `ModuleNotFoundError: No module named 'aiosqlite'`。验收使用本机已有的 Python 3.11.15、aiosqlite 0.22.1、httpx 0.28.1、Pillow 12.2.0、pydantic-settings 2.14.1、pydantic 2.13.4；未安装依赖。图片金标核对键、格式和尺寸，不依赖 JPEG 编码器生成的具体字节。

第一次逐集探针失败末行 `AssertionError: expected season and episode-credit recordings`。诊断输出为 `result=4`；`extract_episode_number('E99')` 实测为 9，原样本命中第九集。改用解析为 888 的 `EP0888` 作超出季范围样本后，普通季实际匹配 3 行，三个详情与剧照均命中。提交前 `git diff --cached --check` 曾报 `docs/rust-refactor/lanes/B/B3b.md:3: trailing whitespace.`（第 4、5、6 行相同）；已改卡头格式并重跑通过。

Rust / TS / 发布验收未执行，本卡只交付规格和冻结 Python 证据；fencing、事务故障回滚、任务取消以及 artwork 的异步最终一致性由实现卡验收。

### 待批准差异规则补验（2026-11-28）

补验 3/3。R-072 至 R-079 全部为 `pending` / `refuse-pass`。三次运行均退出 0。R-003、R-023 两条警告在追加规则前已存在。覆盖表中两行末尾的填充空格已去除。

```bash
python3.11 -I tools/golden/validate_diff_rules.py
```

```text
note: registry: 09-diff-registry.md (79 DIFFs)
note: routes: routes.yaml (103 routes)
note: schema: fixtures/db/golden.db (12 tables)
note: rules: 79
note: registry entries: 79, covered: 79
note: route scopes: 59 routes referenced
note: identifiers.paths[$.token]: route gateway.download_token is a new route (see A9-G4)
note: identifiers.paths[$.expires_at]: route gateway.download_token is a new route (see A9-G4)
note: reader verdicts: 79 rules checked
warn: R-003: new route gateway.download_token is documented here but not in contracts/routes.yaml yet (A9-G4)
warn: R-023.max_abs_delta: numeric slack 1 is only acceptable while the DIFF is pending (see A9-G7)
OK contracts/diff-rules.yaml: 79 DIFF rules, 2 warning(s), 0 error(s)
```

```bash
python3.11 -I tools/golden/validate_diff_rules.py --self-test
```

```text
== self-test ==
ok   approved DIFF that grants a waiver            diff=DIFF-001  expected=waived  got=waived  rule=R-001
ok   approved DIFF with do-not-waive               diff=DIFF-015  expected=fail    got=fail    rule=R-015
ok   pending DIFF (DIFF-017)                       diff=DIFF-017  expected=fail    got=fail    rule=None
ok   pending DIFF on its own route (DIFF-017)      diff=DIFF-017  expected=fail    got=fail    rule=None
ok   approved DIFF on a route outside its scope    diff=DIFF-001  expected=fail    got=fail    rule=R-001
ok   no DIFF at all                                diff=None      expected=fail    got=fail    rule=None
ok   DIFF that does not exist                      diff=DIFF-999  expected=fail    got=fail    rule=None
ok   identical responses                           expected=pass    got=pass

self-test: 8/8 passed

== negative tests ==
ok   pending DIFF promoted to a waiver (DIFF-017)                   -> 3 error(s)
     R-017: DIFF-017 is 待批准 but enforcement is 'waive'; a not-yet-approved DIFF must use refuse-pass
ok   pending DIFF promoted to a waiver, harness also changed (DIFF-017) -> 3 error(s)
     R-017: DIFF-017 is 待批准 but enforcement is 'waive'; a not-yet-approved DIFF must use refuse-pass
ok   declared status drifts from the registry (DIFF-019 says pending) -> 2 error(s)
     R-019: registry_status='pending' but 09-diff-registry.md says '已批准' (approved)
ok   waiver without a compare block (DIFF-020)                      -> 1 error(s)
     R-020: a waiver rule must declare compare
ok   right-authoritative with no requirement (DIFF-048)             -> 1 error(s)
     R-048: right-authoritative needs require or cases, otherwise it waives everything
ok   unknown compare mode (DIFF-014)                                -> 1 error(s)
     R-014: unknown compare mode 'close-enough'
ok   percentage tolerance reintroduced                              -> 1 error(s)
     root.normalization.percent_tolerance: percentage-based tolerances are forbidden (value 2)
ok   DIFF dropped from coverage                                     -> 1 error(s)
     coverage: DIFF-045 (`parse_nfo` 恒抛 TypeError，NFO 元数据永远为空) has no rule
ok   rule references a DIFF that is not registered                  -> 4 error(s)
     R-020: DIFF-999 does not exist in 09-diff-registry.md
ok   route scope points at a route that does not exist              -> 1 error(s)
     R-019: route catalog.nope does not exist in contracts/routes.yaml
ok   db alignment key changed away from path                        -> 1 error(s)
     db_export.movies: align must be ['path'] per 08-verification.md section 2, got ['id']
ok   subset-by-key without a key                                    -> 1 error(s)
     R-019: subset-by-key needs collections (the paths and their alignment key), otherwise it waives whole documents
ok   waiving rule switched to a non-waiving mode                    -> 1 error(s)
     R-002: enforcement=waive but compare.mode='identical' grants 'nothing'; use do-not-waive instead
ok   do-not-waive rule switched to a waiving mode                   -> 1 error(s)
     R-015: enforcement=do-not-waive but compare.mode='right-authoritative' grants a waiver; pick a non-waiving mode or set enforcement=waive
ok   numeric slack added to an approved waiver                      -> 1 error(s)
     R-014.max_delta: numeric slack is forbidden on a waiving rule (08-verification.md section 2 forbids tolerance); got 2
ok   response header whitelist shortened                            -> 1 error(s)
     response header whitelist must be exactly the 9 headers of 08-verification.md section 2; got ['Content-Type', 'Content-Range', 'Content-Length', 'Accept-Ranges', 'Cache-Control', 'Content-Disposition', 'X-Content-Duration', 'X-Transcode-*']
ok   ORDER BY RANDOM() endpoint compared as an ordered array        -> 1 error(s)
     unordered.routes[catalog.movies]: mode must be set-equal

negative tests: 17/17 caught
ok   escaped pipe in a registry row is not a cell break             -> escaped pipe

negative tests: 18/18 caught

note: registry: 09-diff-registry.md (79 DIFFs)
note: routes: routes.yaml (103 routes)
note: schema: fixtures/db/golden.db (12 tables)
note: rules: 79
note: registry entries: 79, covered: 79
note: route scopes: 59 routes referenced
note: identifiers.paths[$.token]: route gateway.download_token is a new route (see A9-G4)
note: identifiers.paths[$.expires_at]: route gateway.download_token is a new route (see A9-G4)
note: reader verdicts: 79 rules checked
warn: R-003: new route gateway.download_token is documented here but not in contracts/routes.yaml yet (A9-G4)
warn: R-023.max_abs_delta: numeric slack 1 is only acceptable while the DIFF is pending (see A9-G7)
OK contracts/diff-rules.yaml: 79 DIFF rules, 2 warning(s), 0 error(s)
```

```bash
python3.11 -I tools/golden/validate_diff_rules.py --coverage
```

```text
DIFF coverage: 79 entries
  harness=applicable     : 28
  harness=partial        : 7
  harness=not_applicable : 25
  harness=pending        : 19
  rules granting a waiver: 26

harness         waive          do-not-waive   refuse-pass    subtotal
applicable      22             6              0              28
partial         4              3              0              7
not_applicable  0              13             12             25
pending         0              0              19             19
subtotal        26             22             31             79

DIFF      status     rule   harness         enforcement   handling
------------------------------------------------------------------
DIFF-001  已批准        R-001  applicable      waive         right-authoritative
DIFF-002  已批准        R-002  applicable      waive         archive-content
DIFF-003  已批准        R-003  partial         waive         right-only
DIFF-004  已批准        R-004  applicable      waive         right-authoritative
DIFF-005  已批准        R-005  not_applicable  do-not-waive  not_applicable: 行为测试：连续制造 >3 个媒体库的变化事件，断言排队被合并补扫、无事件丢失（E5）
DIFF-006  已批准        R-006  partial         waive         right-authoritative
DIFF-007  已批准        R-007  partial         do-not-waive  identical（不授予放行）
DIFF-008  已批准        R-008  partial         do-not-waive  identical（不授予放行）
DIFF-009  已批准        R-009  applicable      do-not-waive  identical（不授予放行）
DIFF-010  已批准        R-010  applicable      do-not-waive  identical（不授予放行）
DIFF-011  已批准（临时）    R-011  applicable      do-not-waive  identical（不授予放行）
DIFF-012  已批准        R-012  applicable      do-not-waive  identical（不授予放行）
DIFF-013  已批准        R-013  applicable      waive         conditional
DIFF-014  已批准        R-014  applicable      waive         right-authoritative
DIFF-015  已批准        R-015  applicable      do-not-waive  identical（不授予放行）
DIFF-016  已批准        R-016  applicable      waive         right-authoritative
DIFF-017  待批准        R-017  pending         refuse-pass   pending: 不放行，按 Python 行为比较
DIFF-018  待批准        R-018  pending         refuse-pass   pending: 不放行，按 Python 行为比较
DIFF-019  已批准        R-019  applicable      waive         subset-by-key
DIFF-020  已批准        R-020  applicable      waive         right-authoritative
DIFF-021  已批准        R-021  applicable      waive         conditional
DIFF-022  待批准        R-022  pending         refuse-pass   pending: 不放行，按 Python 行为比较
DIFF-023  待批准        R-023  pending         refuse-pass   pending: 不放行，按 Python 行为比较
DIFF-024  待批准        R-024  pending         refuse-pass   pending: 不放行，按 Python 行为比较
DIFF-025  待批准        R-025  pending         refuse-pass   pending: 不放行，按 Python 行为比较
DIFF-026  待批准        R-026  pending         refuse-pass   pending: 不放行，按 Python 行为比较
DIFF-027  待批准        R-027  pending         refuse-pass   pending: 不放行，按 Python 行为比较
DIFF-028  待批准        R-028  pending         refuse-pass   pending: 不放行，按 Python 行为比较
DIFF-029  待批准        R-029  pending         refuse-pass   pending: 不放行，按 Python 行为比较
DIFF-030  已批准        R-030  applicable      waive         state-invariant
DIFF-031  已批准        R-031  not_applicable  do-not-waive  not_applicable: 金标 fixtures/golden/naming + tools/golden/naming.py，按 specs/n
DIFF-032  已批准        R-032  not_applicable  do-not-waive  not_applicable: 金标 anime_naming.parse.json 的 clean_title 逐条比较
DIFF-033  待批准        R-033  not_applicable  refuse-pass   not_applicable: 金标 title_match.code.json 的 extract_jav_code 逐条比较
DIFF-034  已批准        R-034  not_applicable  do-not-waive  not_applicable: 金标 title_match.cleaning.json 与 title_match.search.json
DIFF-035  待批准        R-035  not_applicable  refuse-pass   not_applicable: 金标 title_match.matching.json 的 clean_* 与 title_matches 逐条比较
DIFF-036  已批准        R-036  not_applicable  do-not-waive  not_applicable: 金标 title_match.matching.json / title_match.search.json / tit
DIFF-037  已批准        R-037  not_applicable  do-not-waive  not_applicable: 金标 title_match.tmdb.json
DIFF-038  已批准        R-038  not_applicable  do-not-waive  not_applicable: 金标 anime_naming.parse.json 的 stages.strip_known_extension
DIFF-039  待批准        R-039  not_applicable  refuse-pass   not_applicable: 金标 anime_naming.parse.json 与 title_match.cleaning.json
DIFF-040  待批准        R-040  not_applicable  refuse-pass   not_applicable: 金标 + 单测（09 的对比规则栏写的是“无”）
DIFF-041  待批准        R-041  not_applicable  refuse-pass   not_applicable: 金标 title_match.matching.json
DIFF-042  待批准        R-042  not_applicable  refuse-pass   not_applicable: 金标 title_match.predicates.json
DIFF-043  待批准        R-043  not_applicable  refuse-pass   not_applicable: 金标 title_match.search.json
DIFF-044  待批准        R-044  not_applicable  refuse-pass   not_applicable: 金标 anime_naming.parse.json 与 anime_naming.tokens.json
DIFF-045  已批准        R-045  partial         waive         conditional-db
DIFF-046  已批准        R-046  applicable      waive         right-authoritative
DIFF-047  已批准        R-047  partial         waive         conditional-db
DIFF-048  已批准        R-048  applicable      waive         right-authoritative
DIFF-049  已批准        R-049  applicable      waive         right-authoritative
DIFF-050  已批准        R-050  applicable      waive         conditional-db
DIFF-051  已批准        R-051  applicable      waive         conditional
DIFF-052  已批准        R-052  applicable      waive         conditional
DIFF-053  已批准        R-053  applicable      waive         conditional
DIFF-054  已批准        R-054  applicable      waive         conditional
DIFF-055  已批准        R-055  not_applicable  do-not-waive  not_applicable: 行为测试（E16）：归档含 link -> 外部目录 与 link/escaped.txt，断言解包被拒绝、目标外落地
DIFF-056  已批准        R-056  not_applicable  do-not-waive  not_applicable: 金标 fixtures/golden/updater_delivery/entrypoint.selection.jso
DIFF-057  已批准        R-057  applicable      waive         conditional
DIFF-058  待批准        R-058  pending         refuse-pass   pending: 不放行，按 Python 行为比较
DIFF-059  待批准        R-059  not_applicable  refuse-pass   not_applicable: 缓存行为测试（E7/E8/E9）：在 TZ=UTC+8 下写入一个 fetched_at，断言 160h 时 Pytho
DIFF-060  待批准        R-060  pending         refuse-pass   pending: 不放行，按 Python 行为比较
DIFF-061  已批准        R-061  applicable      do-not-waive  identical（不授予放行）
DIFF-062  已批准        R-062  partial         do-not-waive  identical（不授予放行）
DIFF-063  已批准        R-063  not_applicable  do-not-waive  not_applicable: 行为测试（C4/E10）：进程启动后把 scraper_api_concurrency 从 8 改成 2，断言在飞请求的
DIFF-064  已批准        R-064  applicable      waive         conditional
DIFF-065  已批准        R-065  applicable      waive         conditional
DIFF-066  已批准        R-066  applicable      waive         conditional
DIFF-067  已批准        R-067  not_applicable  do-not-waive  not_applicable: 行为测试（E15，反向断言）：上传 2100 字节垃圾 .db 与 0 字节 .db，断言返回错误且 data/brow
DIFF-068  已批准        R-068  not_applicable  do-not-waive  not_applicable: 行为测试（C5）：GET /assetsfoo/api/folders 断言 401（Python 是 404）；GET
DIFF-069  已批准        R-069  not_applicable  do-not-waive  not_applicable: 行为测试（C5/F8）：GET /nonexistent-page 带 Origin 头，断言 200 且响应头中没有
DIFF-070  待批准        R-070  not_applicable  refuse-pass   not_applicable: javdb_score/javdb_likes 选择器与真实页面不符（20 份录制页 0 次命中），修则改变用户可见评分
DIFF-071  待批准        R-071  not_applicable  refuse-pass   not_applicable: 模糊链卡片正则只认相对 /movies/，93 个真实卡片块中 0 相对 / 64 绝对 → 恒不可用
DIFF-072  待批准        R-072  pending         refuse-pass   pending: 不放行，按 Python 行为比较
DIFF-073  待批准        R-073  pending         refuse-pass   pending: 不放行，按 Python 行为比较
DIFF-074  待批准        R-074  pending         refuse-pass   pending: 不放行，按 Python 行为比较
DIFF-075  待批准        R-075  pending         refuse-pass   pending: 不放行，按 Python 行为比较
DIFF-076  待批准        R-076  pending         refuse-pass   pending: 不放行，按 Python 行为比较
DIFF-077  待批准        R-077  pending         refuse-pass   pending: 不放行，按 Python 行为比较
DIFF-078  待批准        R-078  pending         refuse-pass   pending: 不放行，按 Python 行为比较
DIFF-079  待批准        R-079  not_applicable  refuse-pass   not_applicable: D3c 内部写入测试使用 fixtures/golden/metadata_merge/scope.json 的空根步骤

note: registry: 09-diff-registry.md (79 DIFFs)
note: routes: routes.yaml (103 routes)
note: schema: fixtures/db/golden.db (12 tables)
note: rules: 79
note: registry entries: 79, covered: 79
note: route scopes: 59 routes referenced
note: identifiers.paths[$.token]: route gateway.download_token is a new route (see A9-G4)
note: identifiers.paths[$.expires_at]: route gateway.download_token is a new route (see A9-G4)
note: reader verdicts: 79 rules checked
warn: R-003: new route gateway.download_token is documented here but not in contracts/routes.yaml yet (A9-G4)
warn: R-023.max_abs_delta: numeric slack 1 is only acceptable while the DIFF is pending (see A9-G7)
OK contracts/diff-rules.yaml: 79 DIFF rules, 2 warning(s), 0 error(s)
```

## 3. DIFF / CCR

- 已批准、影响对比的差异为 DIFF-008、012、019、062；M1 的上游字段形态另见 DIFF-058、060。本卡金标始终记录 Python。
- 追加 DIFF-072 至 DIFF-079，共 8 条，均待批准。逐项建议与数据集见规格 §6。D3c 需特别留意单片实际写整目录（072）和空根与库租约冲突（079）。
- CCR 需求见 §4。逐行封面写资格、逐集提交边界与未提交尾部、WIT 演职员投影、清库原因需要跨卡确认，均未批准或分配编号。

## 4. 评审回复

首评 `45d5db4` §4 共 4 HIGH、2 MEDIUM、1 LOW。本轮逐项处理如下，状态为待独立复评。规格中的 Rust 投递和命令样例属于下游验收约束。

| 编号 | 处理 | 证据与交接 |
|---|---|---|
| R1-01 HIGH | 规格 §4.1 定义自动字段的逐行资格、清键失效、重复和乱序投递、原子校验，以及只传播远程图的兄弟季。 | `artwork_delivery.json` 的 5 个 `delivery_checks` 用冻结 Python 的终态核对离线投递模型。显式清库后重复写 0 行；无图替换后相同 URL 再传播也不能恢复旧键；父目录事件的两行中只有仍有效的一行能写。另库和特殊集为保留对照。E10/E11/D3c 的持久操作标识需要 CCR。B3c 在 `f86047b` 的 §4.1 仍有按目录直接回写的旧描述，须由 B3c 引用本卡 §4.1，并定义用户操作优先级。 |
| R1-02 HIGH | 规格 §4.2 区分普通路径抛错与偏移路径捕获后返回 0，明确分开提交核心列与 credits 的边界、写连接尾部的去留、责任方及 CCR。 | `episode_prefix.json` 和 `episode_prefix_commit.json` 从两个临时库走同一失败路径。E02 出错时，独立读者已见 E01 核心字段，写连接还见 40 名演员和 5 名职员。回滚后这两列保留原值；后继无关缓存 commit 后这两列才出现在独立读者中。E02 始终保持初值。两个终态都要保留；统一丢弃尾部或整批回滚需另获产品 DIFF。 |
| R1-03 HIGH | 规格 §4.3 和本卡追加的 R-079 现覆盖历史代表行的两种缺根值、Scoped 与 NoLease、拒绝后的零写入/零事件/零后继命令。拒绝文案是待批建议。 | `scope.json` 是空串 helper 的已归档记录，SHA-256 固定为 `e378e3c7a94823ecdc619d961338e4a76eff0ab9d5bd4a0f7516aaeaf23f51e4`；NULL 根的手动单片证据来自首评 §2.3，其他旧行组合为源码核对。新生成器校验并复用这份归档。R-079 为 `pending/refuse-pass`，DIFF-079 决议前挂起缺根分支。两种单片入口均不能把缺根归一成 `library:/`。 |
| R1-04 HIGH | M1a 列出普通、代表集与逐集人员对象的键、顺序和 null 语义；§4.2 提供实际命令信封、正文和响应样例。WIT `staff` 不能还原逐集原始 ID 和全部字段，需要 CCR。 | `credit_shapes.json` 给电影与剧集同一份合成 TMDB 响应，走实际转换并逐字断言两份 cast 和两份 crew。缺失 `id` 的演员得 `person_id:""`，显式 null 的职员得 `person_id:"None"`；后者的普通 `job` 为 `""`，逐集 `job` 为 null。另有 `movie_replay,episodes,library_review` 三种真实录带对照。 |
| R1-05 MEDIUM | M2 分别写出 NULL、空串层级的等值与模式绑定，以及自动和手动入口的分歧。 | `nullable_folder.json` 仅在同一有效库中操作。自动两步均返回 `No folder name`，手动分别携原 NULL/空串进入真实合并函数，前者零行、后者命中空串行。首评 §2.3 已有字面目录的额外观察。若要统一拒绝手动无层级旧行，需产品另批。 |
| R1-06 MEDIUM | 清库命令表将 DIFF-062 限定为保存设置切到 `none`。显式清库保留两列待审数据，清旧封面资格适用于两入口。建议 `reason` 入参区分两者，需 CCR。 | `artwork_delivery` 第 2、10 步分别调用两个真实路由函数；冻结 Python 均保留待审。`clear.json` 修正了 Rust 预期的入口说明，原始 Python 行集未变。R-062 保持原文。 |
| R1-07 LOW | §2 补齐 `known_roots` 非空且规范化失败才 404；列表为空时继续查询启用状态。 | `main.py:153-173`、`config.py:124-138`，与 B3c 的目录校验一致。 |

### 本轮离线复验

实际两次调用使用本卡 §2 已核验的 Python 3.11.15。每次单独启动一个禁止网络的进程。每个活动场景从独立临时副本重建，归档的 `scope.json` 校验摘要后纳入全目录比较。

```bash
for run in review1 review2; do
  env -i PATH=/Users/samw.stu/.local/share/uv/python/cpython-3.11.15-macos-aarch64-none/bin:/usr/bin:/bin TZ=UTC MT_NET_OFFLINE=1 /usr/bin/sandbox-exec -p '(version 1)(allow default)(deny network*)' python3.11 -I tools/golden/metadata_merge.py --out "/tmp/b3b-r1.EUOxwvbc/$run"
done
diff -qr /tmp/b3b-r1.EUOxwvbc/review1 /tmp/b3b-r1.EUOxwvbc/review2
diff -qr /tmp/b3b-r1.EUOxwvbc/review1 fixtures/golden/metadata_merge
```

```text
16 datasets; replay hits=20 misses=5
directory_sha256=0ad9c10efbb6d86748c3ad3451c9904b3b75a66c918ff3f4caa2502aae5f9c4e
16 datasets; replay hits=20 misses=5
directory_sha256=0ad9c10efbb6d86748c3ad3451c9904b3b75a66c918ff3f4caa2502aae5f9c4e
```

两次 `diff -qr` 静默退出 0。清单与源码检查实际输出节选：

```text
hashes verified: 27 inputs, 16 datasets
steps: 49
after_step 2 writes [0, 0]
after_step 5 writes [1, 0, 0, 0]
after_step 7 writes [1, 1, 0, 0, 0, 0]
after_step 9 writes [1, 0, 0, 0, 0, 0, 0]
after_step 10 writes [0, 0, 0, 0, 0, 0, 0]
file:line references checked: 139
rules outside R-079: byte-identical
```

`python3.11 -I tools/golden/validate_diff_rules.py` 的默认、`--self-test`、`--coverage` 模式全部退出 0。自测 `8/8 passed`，负例 `18/18 caught`；最终覆盖行和汇总原文：

```text
DIFF-079  待批准        R-079  pending         refuse-pass   pending: 不放行，按 Python 行为比较
OK contracts/diff-rules.yaml: 79 DIFF rules, 2 warning(s), 0 error(s)
```

R-003、R-023 为首轮已记录的两条警告。`ruff format --check --no-cache --line-length 110 tools/golden/metadata_merge.py` 输出 `1 file already formatted`；`ruff check --no-cache tools/golden/metadata_merge.py` 输出 `All checks passed!`。按冻结范围 `backend/app` 对比 `7975fff`、按返修范围全部 `backend` 对比 `48449bd`，均无差异。

早期检查曾把 A5 夹具的演职员初值预期成 SQL NULL，失败输出为 `AssertionError: unexpected committed prefix`，只读行实际为 `'cast': '[]', 'crew': '[]'`。已按 A5 实值修正断言，并保存独立读连接的结果。用全 `backend` 与冻结提交比较还会列出此前已有的 `backend/tests/test_frontend_brand_assets.py` 适配；本轮按上述两个正确范围重新核对。Rust 真实消费者的暂停、重启、fence 和跨模块写回未执行，五条命令仍未实现。

## 5. 卡外发现

B4 §3.7 的偏移路径剧照描述请由规格所有者核对（见 §0.4）。

## 自查

| 对话轮次 | 量 | 质 | 关联 | 方式 | 下一轮调整 |
|---|---|---|---|---|---|
