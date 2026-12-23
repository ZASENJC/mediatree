# B3c · 手动刮削、应用候选与封面写入

> 车道 B · 规格探索 · L · `b3c-spec`
>
> 分支（`git branch --show-current`）`claude/rr-b3c-manual-bb5f7b`
>
> worktree（`pwd`）`/Volumes/STU/Code/mediatree/.claude/worktrees/rr-b3c-manual-bb5f7b`
>
> 起点 `rust-refactor@bedb64a`；Python 行为基线 `7975fff6be395f3505728a189ac67b1c86ff1b74`。
>
> 输入 `specs/metadata-orchestration.md`（B3a）、`specs/scan.md`（B2）、`contracts/routes.yaml`、`rust/crates/storage-api/src/command.rs`、`05-data-compat.md` §4。第二轮仅 R1-01 待原评审复核，修订与验收见 §2.6、§2.8 和 §4。

## 0. 计划

### 0.1 规则 → 金标 dataset 映射

规则编号见 `specs/metadata-manual.md`。H 指通用 HTTP 规则，M/A 指单条路由，S 指刮削内部行为，W 指三条 artwork 命令。表中区分实际请求、直接调用与源码抽查。文件名均相对于 `fixtures/golden/metadata_manual/`，`setup.json` 给出每组独立的建库前置条件。

| 规则 | dataset | 用来区分行为的证据 |
|---|---|---|
| H1、H2、H3 | `backdrops.json`、`folder_rescrape.json`、各组 HTTP | 认证会话走 ASGI；缺 body 422，缺/禁用库分别记录；鉴权拒绝细节引用 `security.py:34-51` |
| H4、S5 | `movie_rescrape.json`、`movie_manual.json`、`folder_rescrape.json`、`folder_manual.json`、`search_apply.json` | 预置不同标题且未过期的详情缓存，五种手动写仍命中 tape；第二次相同搜索命中缓存 |
| M1、S1、S2 | `movie_rescrape.json`；B3a `accept_predicate.json` | 缺片、特殊集、精确命中、受影响路径；宽松接受的队列标记引用 B3a |
| M2 | `movie_manual.json` | 缺输入、特殊集、详情缺失及成功。显式 `tmdb_movie` 强制电影类型，可覆盖用户传入的 `tv` |
| M3、S3 | `folder_rescrape.json`、`folder_recursive.json` | 目录有本层影片时可能 `rescraped > total`；只有后代时先刮代表项，再传播到兄弟目录 |
| M4、S4 | `folder_manual.json` | 缺关键词、纯特殊集目录以及成功写入；逐集错误处理依据 `scanner.py:1633-1644` |
| M5、M6 | `search_apply.json` | 真实候选列表、缓存读写、Javdatabase 库限制、缺参数、详情错误、用搜索返回的 `source/source_id/media_type` 应用 |
| M7、A3、W3 | `backdrops.json` | 搜索时去重并保留无详情项；换背景返回后比较每一行 `fanart_local` 及文件集合 |
| M8 | `alternatives.json` | 缺片 404；完整有序 `covers[]`，含当前封面、海报与背景图各自的字段集 |
| A1、W1 | `movie_cover.json`、`direct_movie_cover.json`、`search_apply.json` | HTTP JSON 失败与 multipart 成功；直接 handler 的 URL 成功/失败；刮削替换上传图后的路径、键与列值 |
| A2、W2 | `folder_cover.json` | 下载成功、录制 404 及缺参数；逐行可见当前目录、后代、特殊集与邻库，文件存在与否独立观察 |
| M2、H3 | `movie_manual.json`、`folder_rescrape.json` | `movie_manual_keyword` 成功，非空未知库 404 |
| DIFF-082、083、084 | `search_apply.json`、`season_zero.json`、`empty_folder.json` | 缺键和显式 null 的 detail 不同；第 0 季逐集查询只在单片入口发生；三种空目录写入均返回成功。季 0 样本为无集号的普通节目，仅验证是否发起季查询 |
| DIFF-080、081、085、086、087 | `folder_cover.json`、`direct_movie_cover.json`、`folder_rescrape.json`、`movie_manual.json` | 分别核对失败写键、URL 成功写路径、直接目录的行数和单片写入范围。本轮新增 085 的显式换图和 086 的传播失败样本见 §4；空根跨库、兄弟季海报分别引用 B3b 的 079、074 |

### 0.2 规格抽查

| 规则 | 与基线逐行核对的行为 | Python 证据 | 结论 |
|---|---|---|---|
| H3 | 检查 folder/query 先于根目录；未知根只在已知列表非空时拒绝 | `main.py:153-173,492-495` | 一致 |
| H4 | 手动写的 bypass 不阻止图片文件缓存命中 | `scanner.py:1655-1666`、`covers.py:84-92` | 一致 |
| M1 | 缺片为 400；成功带 affected | `main.py:428-433`、`scanner.py:1023-1027,1156` | 一致 |
| M2 | 选定 TMDB 刮削器时以刮削器强制详情类型 | `scanner.py:1220-1226` | 一致 |
| M3 | 递归重刮返回预先统计的影片数 | `scanner.py:1393-1402,1428-1435` | 一致 |
| M4 | 代表行排序优先直接目录；TV 逐集匹配用季号真值 | `scanner.py:1590-1598,1633-1642` | 一致 |
| M5 | 取结果时年转字符串，海报与评分可为 null | `scrapers/utils.py:26-38`、`scanner.py:266-269` | 一致 |
| M6 | source_id 先转字符串再校验；成功回显原 source | `main.py:511-518`、`scanner.py:1705-1706` | 一致 |
| M7 | 去重按三元身份，首个候选的输入海报得到保留 | `scanner.py:1503-1510,1522-1524` | 一致 |
| M8 | 当前图片在末尾；poster 有语言票数，backdrop 无这两键 | `main.py:653-681` | 一致 |
| W1 | 上传存裸键、移除远程 URL；URL 处理函数成功存路径，失败存空串且响应 null | `main.py:711-734` | 一致 |
| W2/W3 | 换封面忽略下载返回值，换背景直接存 URL；冻结 SQL 均包含特殊集 | `scanner.py:1530-1538,1719-1730` | 一致，Rust 特殊集范围见 DIFF-030 |

### 0.3 契约缺口

| 所需能力 | 现有契约及处理 | CCR |
|---|---|---|
| 按电影 id 或目录范围分别设置 `cover_local`，按来源区分 NULL、空串、裸键和文件路径 | `03-contracts.md:171-172` 是命令草案，`command.rs:134-139,247-249` 已预留这三个名字；当前列组与 SQL 见 spec §4，D3d 据此细化载荷 | 本卡未变更命令或提交 CCR |
| 同一 HTTP 路由同时支持 JSON 与上传 | `contracts/routes.yaml:884-904` 已关联批准的 DIFF-049，Python HTTP 金标与函数层 URL 分别比较 | 无 |

### 0.4 规格勘误

| 输入规格位置 | Python 位置 | 核对结果 |
|---|---|---|
| `contracts/routes.yaml:597,636` 只列出部分成功字段 | `scanner.py:1156,1434-1435,1465` | M1 还返回 `affected`，M3 还返回 `source/title`；OpenAPI 已描述这些字段（`contracts/openapi.yaml:964-966,1028-1030,1059-1062`） |
| `specs/metadata-orchestration.md:98-110` 的缓存语境 | `scanner.py:1468,1500`、`tmdb.py:822-825` | 手动按钮中的搜索和图片查询仍可读缓存。五个写入口才设置 bypass |

### 0.5 共享文件与可写路径请求

仅在 `09-diff-registry.md` 表末使用分配的 DIFF-080…087。其余产物均在简报授权路径内。

### 0.6 文件计划

| 文件 | 动作与预算 | 用途 |
|---|---|---|
| `specs/metadata-manual.md` | 新建，≤ 300 行 | HTTP、内部规则、三条存储命令与文件语义 |
| `tools/golden/metadata_manual.py` | 新建，≤ 800 行 | 离线生成与证据归一化 |
| `fixtures/golden/metadata_manual/*.json` | 新建，按 dataset 拆分 | 请求、响应、数据库按 path 对齐及 MANIFEST |
| `09-diff-registry.md`、`lanes/B/B3c.md` | 追加 8 条、建立本卡记录 | 裁决和复核依据 |

### 0.7 风险与估算

规模 L。主要混淆点为单片操作实际按目录写、冻结 HTTP 与不可达的函数分支不同，以及 `cover_local` 随来源分别为键、路径、NULL 或空串。对应 spec §2.1–2.2、§2.9、§4。

## 1. 进展

- 2026-11-27 从 `bedb64a` 接续工作，分支无新增提交，卡级文件尚未创建；核对冻结源码、当前前端与 11 条路由。
- 2026-11-27 完成 `specs/metadata-manual.md` 的接口与 artwork 三条写命令，登记八项待批准行为。

## 2. 验收证据

### 2.1 基线和环境

```text
$ pwd
/Volumes/STU/Code/mediatree/.claude/worktrees/rr-b3c-manual-bb5f7b
$ git branch --show-current
claude/rr-b3c-manual-bb5f7b
$ git diff --name-only 7975fff..HEAD -- backend/app
```

最后一条输出为空。默认 `python3.11 -I` 的预检报 `ModuleNotFoundError: No module named 'httpx'`；本地缓存创建临时环境时，`uv --offline pip install` 报 `Because fastapi was not found in the cache ...`。改用已安装且包含后端依赖的 3.11.15。无联网安装。

```bash
export PATH="$HOME/.local/share/uv/python/cpython-3.11.15-macos-aarch64-none/bin:$PATH"
```

```text
$ python3.11 -I -c 'import sys, importlib.metadata as m; print(sys.version.split()[0]);print({n:m.version(n) for n in ("fastapi","starlette","pydantic","pydantic-settings","httpx","aiosqlite","Pillow","python-multipart")})'
3.11.15
{'fastapi': '0.136.1', 'starlette': '1.0.0', 'pydantic': '2.13.4', 'pydantic-settings': '2.14.1', 'httpx': '0.28.1', 'aiosqlite': '0.22.1', 'Pillow': '12.2.0', 'python-multipart': '0.0.29'}
```

### 2.2 验收一：独立双跑与工作树逐文件 SHA-256 一致

§2.2–2.5 保存初评时的命令与输出。本轮继续用同一摘要算法，最新输出见 §2.7。

```bash
export PATH="$HOME/.local/share/uv/python/cpython-3.11.15-macos-aarch64-none/bin:$PATH" TZ=UTC MT_NET_OFFLINE=1 PYTHONPATH=backend
b3c_out=$(mktemp -d -t b3c-final) || exit 1
for run in first second; do python3.11 -I tools/golden/metadata_manual.py --out "$b3c_out/$run" || exit 1; done
python3.11 -I - "$b3c_out" <<'PY'
import hashlib, json, sys
from pathlib import Path
base = Path(sys.argv[1]); actual = Path('fixtures/golden/metadata_manual')
sha = lambda b: hashlib.sha256(b).hexdigest()
def index(d): return {f.name: sha(f.read_bytes()) for f in sorted(d.iterdir())}
for d in (base/'first', base/'second', actual):
    hashes = index(d); assert hashes == index(actual)
    print(d.name, len(hashes), sha(''.join(f'{v}  {k}\n' for k,v in hashes.items()).encode()))
m = json.loads((actual/'MANIFEST.json').read_text())
assert all(sha(Path(k).read_bytes()) == v for k,v in m['input_sha256'].items())
assert m['output_sha256'] == {k:v for k,v in hashes.items() if k != 'MANIFEST.json'}
print('MANIFEST', hashes['MANIFEST.json'], 'inputs', len(m['input_sha256']), 'outputs', len(m['output_sha256']))
PY
```

```text
2026-11-27 10:31:53,986 [WARNING] mediatree: media_root validation failed: unknown media_root='fixtures/unknown' known_roots=['fixtures/disabled', 'fixtures/media', 'fixtures/neighbor']
2026-11-27 10:31:53,988 [WARNING] mediatree: media_root validation failed: disabled media_root='fixtures/disabled'
48 cases, {'hit_count': 33, 'miss_count': 0}, /private/var/folders/xb/v85z8m9n7lj_3w5qsrf1hk1r0000gn/T/b3c-final.zQCUAn8sNP/first
2026-11-27 10:31:54,927 [WARNING] mediatree: media_root validation failed: unknown media_root='fixtures/unknown' known_roots=['fixtures/disabled', 'fixtures/media', 'fixtures/neighbor']
2026-11-27 10:31:54,936 [WARNING] mediatree: media_root validation failed: disabled media_root='fixtures/disabled'
48 cases, {'hit_count': 33, 'miss_count': 0}, /private/var/folders/xb/v85z8m9n7lj_3w5qsrf1hk1r0000gn/T/b3c-final.zQCUAn8sNP/second
first 16 854467c6ae9252c2b213ec3e3ca4a70199efe358347c9b32dbfd130c038acbc1
second 16 854467c6ae9252c2b213ec3e3ca4a70199efe358347c9b32dbfd130c038acbc1
metadata_manual 16 854467c6ae9252c2b213ec3e3ca4a70199efe358347c9b32dbfd130c038acbc1
MANIFEST 00e5931af372f6529015e943ad333222a608ffe76be2715669d7042cbbe8566e inputs 447 outputs 15
```

### 2.3 验收二：规则有出处

§0.2 对照源码逐条抽查；另做机械检查，核对 `file:line` 实际存在，路由与存储命令数量齐全。

```bash
python3.11 -I - <<'PY'
from pathlib import Path
import re
spec=Path('docs/rust-refactor/specs/metadata-manual.md').read_text()
refs=re.findall(r'`([\w./-]+\.(?:py|rs|tsx?|md|yaml)):([\d,-]+)`',spec)
for name,ranges in refs:
    p=next(d/name for d in (Path('.'),Path('backend/app'),Path('docs/rust-refactor')) if (d/name).is_file())
    assert all(1<=int(n)<=len(p.read_text().splitlines()) for n in re.findall(r'\d+',ranges)),(name,ranges)
routes=re.findall(r'^### 2\.\d+ ',spec,re.M); commands=re.findall(r'^### 4\.\d+ W\d',spec,re.M)
assert len(routes)==11 and len(commands)==3
print(len(refs),'valid anchors;',len(routes),'routes;',len(commands),'artwork commands')
PY
```

```text
136 valid anchors; 11 routes; 3 artwork commands
```

### 2.4 验收三：全程离线

ASGI 在进程内访问冻结 app，外部 HTTP 走 `allow_live=False` 的录制 transport，进程审计钩子先于应用导入注册。33 次上游请求均命中。以下探针只触发审计事件，不发起网络调用。

```bash
python3.11 -I - <<'PY'
import runpy, sys
sys.addaudithook(runpy.run_path('tools/golden/metadata_manual.py')['offline_audit'])
for event in ('socket.getaddrinfo','socket.connect','socket.sendto'):
    try: sys.audit(event)
    except SystemExit as exc: print(exc)
    else: raise RuntimeError(event)
PY
```

```text
Offline guard blocked socket.getaddrinfo
Offline guard blocked socket.connect
Offline guard blocked socket.sendto
```

```text
$ ruff check --no-cache tools/golden/metadata_manual.py
All checks passed!
```

**复跑边界。** 原始运行时见 §2.1，Pillow、python-multipart、pydantic-settings 的本机小版本与 `backend/constraints.txt` 不完全一致；精确锁定版本未执行。48 例观察的是 HTTP、SQL 列、文件键、格式与尺寸。JPEG 像素对比及重复写入时 `updated_at` 的秒级变化未执行（归一为 `<now>`）。实现卡上线前的正式对比与本卡独立评审仍由后续车道执行。

### 2.5 补验：待批准差异规则

2026-11-28 在 `diff_rules` 末尾追加 R-080…R-087。八项均为 `pending`、`refuse-pass`。R-083 用 `season_zero.json` 核对上游请求轨迹，其余七项可比较 HTTP 响应或按 path 对齐的数据库导出。三种模式的输出如下。按 R1-08 去掉覆盖表中两行的末尾填充空格。

```text
$ python3.11 -I tools/golden/validate_diff_rules.py
note: registry: 09-diff-registry.md (79 DIFFs)
note: routes: routes.yaml (103 routes)
note: schema: fixtures/db/golden.db (12 tables)
note: rules: 79
note: registry entries: 79, covered: 79
note: route scopes: 60 routes referenced
note: identifiers.paths[$.token]: route gateway.download_token is a new route (see A9-G4)
note: identifiers.paths[$.expires_at]: route gateway.download_token is a new route (see A9-G4)
note: reader verdicts: 79 rules checked
warn: R-003: new route gateway.download_token is documented here but not in contracts/routes.yaml yet (A9-G4)
warn: R-023.max_abs_delta: numeric slack 1 is only acceptable while the DIFF is pending (see A9-G7)
OK contracts/diff-rules.yaml: 79 DIFF rules, 2 warning(s), 0 error(s)
```

```text
$ python3.11 -I tools/golden/validate_diff_rules.py --self-test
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
note: route scopes: 60 routes referenced
note: identifiers.paths[$.token]: route gateway.download_token is a new route (see A9-G4)
note: identifiers.paths[$.expires_at]: route gateway.download_token is a new route (see A9-G4)
note: reader verdicts: 79 rules checked
warn: R-003: new route gateway.download_token is documented here but not in contracts/routes.yaml yet (A9-G4)
warn: R-023.max_abs_delta: numeric slack 1 is only acceptable while the DIFF is pending (see A9-G7)
OK contracts/diff-rules.yaml: 79 DIFF rules, 2 warning(s), 0 error(s)
```

```text
$ python3.11 -I tools/golden/validate_diff_rules.py --coverage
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
DIFF-080  待批准        R-080  pending         refuse-pass   pending: 不放行，按 Python 行为比较
DIFF-081  待批准        R-081  pending         refuse-pass   pending: 不放行，按 Python 行为比较
DIFF-082  待批准        R-082  pending         refuse-pass   pending: 不放行，按 Python 行为比较
DIFF-083  待批准        R-083  not_applicable  refuse-pass   not_applicable: 对照 B3c season_zero.json 的三条上游请求轨迹：单片入口请求第 0 季，两个文件夹入口均跳过。若夹具
DIFF-084  待批准        R-084  pending         refuse-pass   pending: 不放行，按 Python 行为比较
DIFF-085  待批准        R-085  pending         refuse-pass   pending: 不放行，按 Python 行为比较
DIFF-086  待批准        R-086  pending         refuse-pass   pending: 不放行，按 Python 行为比较
DIFF-087  待批准        R-087  pending         refuse-pass   pending: 不放行，按 Python 行为比较

note: registry: 09-diff-registry.md (79 DIFFs)
note: routes: routes.yaml (103 routes)
note: schema: fixtures/db/golden.db (12 tables)
note: rules: 79
note: registry entries: 79, covered: 79
note: route scopes: 60 routes referenced
note: identifiers.paths[$.token]: route gateway.download_token is a new route (see A9-G4)
note: identifiers.paths[$.expires_at]: route gateway.download_token is a new route (see A9-G4)
note: reader verdicts: 79 rules checked
warn: R-003: new route gateway.download_token is documented here but not in contracts/routes.yaml yet (A9-G4)
warn: R-023.max_abs_delta: numeric slack 1 is only acceptable while the DIFF is pending (see A9-G7)
OK contracts/diff-rules.yaml: 79 DIFF rules, 2 warning(s), 0 error(s)
```

### 2.6 R1-01、R1-02 离线复验

从仓库根目录运行。R1-01 用私有内存 SQLite 模拟 DIFF-008 拆开两个提交后的手动优先语义。R1-02 调用冻结 Python helper，以内存 HTTP 响应检验取图条件，并引用已有 tape 的路由、数据库与文件对照。两项均未执行 Rust 验收。

#### R1-01　同批封面任务完成与重投

八行模型和两季对照共用 `deliver`。`targets` 保存字段操作的原始行和库，`cover_op` 表示最近清键或手动接管的写序界限，`last_success` 表示已应用成功的写序。换背景与兄弟季的远程 URL 传播均不推进界限。私有 SQLite 列和触发器只作离线替身；持久操作标识及可恢复投递仍待跨模块 CCR。B3b 的完整资格规则见 `ebd1598:docs/rust-refactor/specs/metadata-merge.md:152-161`。

```bash
export PATH="$HOME/.local/share/uv/python/cpython-3.11.15-macos-aarch64-none/bin:$PATH"
git diff --quiet 7975fff -- backend/app || exit 1
env -i PATH="$PATH" TZ=UTC MT_NET_OFFLINE=1 python3.11 -BI - <<'PY'
import asyncio, contextlib, hashlib, json, logging, os, sqlite3, sys, tempfile
from pathlib import Path
from unittest.mock import AsyncMock, patch
root = Path.cwd()
sys.path[:0] = [str(root/'tools/golden'), str(root/'backend')]
import metadata_manual as m
sys.addaudithook(m.offline_audit)
logging.disable(logging.CRITICAL)

def deliver(db, seq, key):
    with db:
        db.execute('BEGIN IMMEDIATE')
        rows = db.execute('''UPDATE movies SET cover_local=:key, last_success=:seq
            WHERE (id,media_root) IN (SELECT id,media_root FROM targets WHERE op=:seq)
              AND COALESCE(content_role,'main') != 'special'
              AND cover_op<=:seq AND last_success<:seq RETURNING id''', {'key':key, 'seq':seq}).fetchall()
    return sorted(row[0] for row in rows)

A = 'https://image.tmdb.org/t/p/w500/eMurN09rDC2qeEv3npkUbcJfIXN.jpg'
B = 'https://image.tmdb.org/t/p/w1280/tlm8UkiQsitc8rSuIAscQDCnP8d.jpg'
C = 'https://lain.bgm.tv/pic/cover/l/c2/4c/253_jJJj9.jpg'  # 与封面不同的背景 URL
key_a, key_b = (hashlib.md5(u.encode()).hexdigest()[:16] for u in (A, B))
path_a, path_b = (f'/data/covers/{k}.jpg' for k in (key_a, key_b))
upload = '8ba478b369242874'  # movie_cover_multipart 的原字节键
folders = ['Show', 'Show', 'Show', 'Show/Art', 'Show/Art/Sub', 'Show', 'Show/BG']
db = sqlite3.connect(':memory:')
db.executescript('''
CREATE TABLE movies(id INTEGER PRIMARY KEY, folder TEXT, cover_op INTEGER DEFAULT 0,
                    cover_remote TEXT, cover_local TEXT, fanart_local TEXT DEFAULT 'initial',
                    media_root TEXT DEFAULT 'library', content_role TEXT DEFAULT 'main', last_success INTEGER DEFAULT 0);
CREATE TABLE targets(id INTEGER, media_root TEXT, op INTEGER, PRIMARY KEY(id,op));
''')
with db:
    db.executemany('INSERT INTO movies(id,folder) VALUES (?,?)', enumerate(folders, 1))
with db:
    db.execute('BEGIN IMMEDIATE')
    affected = db.execute('''UPDATE movies SET cover_op=cover_op+1, cover_remote=?, cover_local=NULL
                             RETURNING id,media_root,cover_op''', (A,)).fetchall()
    db.executemany('INSERT INTO targets VALUES (?,?,?)', affected)
assert not db.in_transaction
assert sorted(affected) == [(i, 'library', 1) for i in range(1, 8)]
assert db.execute('SELECT cover_remote,cover_local FROM movies').fetchall() == [(A, None)] * 7
print('committed: 7 original rows, each (A, NULL), cover_op=1')

with db:
    db.executemany('UPDATE movies SET cover_op=cover_op+1, cover_remote=?, cover_local=? WHERE id=?',
                   [(None, upload, 1), (B, path_b, 2), (A, path_a, 3)])
with db:  # 先换背景，再对该目录与后代换封面
    db.execute('UPDATE movies SET fanart_local=? WHERE folder=?', (C, 'Show/Art'))
with db:
    changed = db.execute('''UPDATE movies SET cover_op=cover_op+1, cover_remote=?, cover_local=?
                            WHERE folder=? OR folder LIKE ?''', (B, key_b, 'Show/Art', 'Show/Art/%'))
    assert changed.rowcount == 2
with db:  # 子目录再换背景；另一个目录只换背景，仍应完成自动封面
    db.executemany('UPDATE movies SET fanart_local=? WHERE folder=?', [(C, 'Show/Art/Sub'), (C, 'Show/BG')])
    db.execute('INSERT INTO movies(id,folder,cover_op,cover_remote) VALUES (8,?,?,?)', ('Show', 1, A))

expected = [(None, upload, 'initial'), (B, path_b, 'initial'), (A, path_a, 'initial'),
            (B, key_b, C), (B, key_b, C), (A, key_a, 'initial'), (A, key_a, C), (A, None, 'initial')]
for delivery, expected_ids in [('complete', [6, 7]), ('replay', [])]:
    ids = deliver(db, 1, key_a)
    assert ids == expected_ids
    rows = db.execute('SELECT cover_remote,cover_local,fanart_local FROM movies ORDER BY id').fetchall()
    assert rows == expected, (delivery, rows)
    print(delivery, 'wrote', ids, 'verified', len(rows), 'rows')
labels = {None: 'NULL', A: 'A', B: 'B', C: 'C', 'initial': 'initial'}
for i, (remote, local, background) in enumerate(rows, 1):
    print(i, labels[remote], local or 'NULL', labels[background])
db.close()

# 对同一组录制建立新的串行库和延迟库，两个库都调用冻结的字段写入与 HTTP 上传。
s1, s2 = 'Case/Season 1', 'Case/Season 2'
ends = {}
async def schedule(o, delayed):
    from app import covers, scanner
    db = o.db
    ids = {}
    with db:
        for name, folder in [('manual',s1), ('untouched',s1), ('sibling',s2)]:
            ids[name] = db.execute('INSERT INTO movies(path,code,folder_levels,media_root,content_role) VALUES(?,?,?,?,?)',
                                   (f'{m.LIB}/{folder}/{name}.mkv', name, folder, m.LIB, 'main')).lastrowid
    if delayed:
        db.executescript('''ALTER TABLE movies ADD COLUMN cover_op INTEGER DEFAULT 0;
            ALTER TABLE movies ADD COLUMN last_success INTEGER DEFAULT 0;
            CREATE TABLE targets(id INTEGER, media_root TEXT, op INTEGER, PRIMARY KEY(id,op));
            CREATE TABLE phase(seq INTEGER); INSERT INTO phase VALUES (0);
            CREATE TRIGGER capture AFTER UPDATE OF cover_local ON movies WHEN (SELECT seq FROM phase)>0 BEGIN
                UPDATE movies SET cover_op=(SELECT seq FROM phase) WHERE id=NEW.id;
                INSERT INTO targets SELECT NEW.id,NEW.media_root,seq FROM phase WHERE seq IN (1,2);
            END;''')
    def phase(seq):
        if delayed:
            with db:
                db.execute('UPDATE phase SET seq=?', (seq,))
    defer = patch.object(covers, 'download_and_compress_cover', AsyncMock(return_value=None))
    with defer if delayed else contextlib.nullcontext():
        for seq, folder, url, count in [(1,s1,A,2), (2,s2,B,1)]:
            phase(seq)
            assert await scanner._apply_scraped_data(folder, {'cover_remote': url}, m.LIB, replace=True) == count
    phase(3)
    res = await o.client.post(f"/api/movies/{ids['manual']}/cover", files={'file':('poster.jpg',o.upload.body,'image/jpeg')})
    assert res.status_code == 200 and res.json() == {'ok': True, 'cover_local': upload}
    phase(0)
    if delayed:
        captured = [tuple(r) for r in db.execute('SELECT id,op FROM targets ORDER BY id')]
        assert captured == [(ids['manual'],1), (ids['untouched'],1), (ids['sibling'],2)]
        for seq, url, key, expected_names in [(2,B,key_b,['sibling']), (1,A,key_a,['untouched']), (1,A,key_a,[])]:
            assert await covers.download_and_compress_cover(url,key)
            written = deliver(db,seq,key)
            names = [name for name,i in ids.items() if i in written]
            assert written == [ids[name] for name in expected_names]
            print('deliver', 'B' if seq == 2 else 'A', names)
    rows = {name: tuple(db.execute('SELECT cover_remote,cover_local FROM movies WHERE id=?',(i,)).fetchone())
            for name,i in ids.items()}
    assert rows == {'manual':(None,upload), 'untouched':(B,key_a), 'sibling':(B,key_b)}
    ends[delayed] = rows
    print('late' if delayed else 'serial', [(name, labels[remote], local) for name,(remote,local) in rows.items()])

async def serial(o): await schedule(o,False)
async def late(o): await schedule(o,True)
setup = json.loads(m.SETUP_FILE.read_bytes())
with tempfile.TemporaryDirectory() as tmp, contextlib.chdir(tmp):
    for lib in setup['directories']: Path(lib).mkdir(parents=True)
    env = {'DATA_DIR':str(Path(tmp)/'auth'), 'MEDIA_ROOT':setup['media_root'], 'TMDB_ACCESS_TOKEN':'fixture-only'}
    with patch.dict(os.environ,env), patch.object(m,'DATASETS',(serial,late)):
        _, audit = asyncio.run(m.generate(Path(tmp),setup))
assert ends[False] == ends[True] and audit['upstream'] == {'hit_count':4,'miss_count':0}
print('upstream', audit['upstream'])
PY
```

输出末三列依次为 `cover_remote`、`cover_local`、`fanart_local`。第 3 行重新选择 A 后保留完整路径，第 8 行虽与原始行同目录、同 URL、同世代，也不在事件目标内。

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
serial [('manual', 'NULL', '8ba478b369242874'), ('untouched', 'B', '4bcf61ea241051a2'), ('sibling', 'B', 'f751bee70c0110bf')]
deliver B ['sibling']
deliver A ['untouched']
deliver A []
late [('manual', 'NULL', '8ba478b369242874'), ('untouched', 'B', '4bcf61ea241051a2'), ('sibling', 'B', 'f751bee70c0110bf')]
upstream {'hit_count': 4, 'miss_count': 0}
```

#### R1-02　冻结图片获取策略与已有路由录制

在 §2.1 的 3.11.15 后端环境中运行。`backend/app/config.py:195-268` 给出八个允许域与点分子域、HTTP(S) 及无 scheme 输入的判定。单独的相对路径没有请求基址；响应的相对 `Location` 按本次响应 URL 解析，每次重新校验，含首请求最多五次。下面的 `MockTransport` 只返回内存数据；审计钩子阻止 DNS 与网络连接。`checked` 记录真实校验函数的入参，`seen` 记录实际送至替身的请求。字节样本只测获取策略，解码、写 JPEG 与 SQL 的结果见本节末表。

```bash
export PATH="$HOME/.local/share/uv/python/cpython-3.11.15-macos-aarch64-none/bin:$PATH"
TZ=UTC MT_NET_OFFLINE=1 python3.11 -I -B - <<'PY'
import asyncio
import logging
import os
import sys
import tempfile
from pathlib import Path
from unittest.mock import patch
from urllib.parse import urlsplit

def offline(event, args):
    if event in ('socket.getaddrinfo', 'socket.connect', 'socket.sendto'):
        raise SystemExit('unexpected network access: ' + event)

sys.addaudithook(offline)
logging.disable(logging.CRITICAL)  # 抑制预期拒绝的带时间戳日志
import httpx
sys.path.insert(0, str(Path('backend').resolve()))
from pydantic_settings import DotEnvSettingsSource
with tempfile.TemporaryDirectory() as tmp, patch.dict(os.environ, {"DATA_DIR": tmp}, clear=True), patch.object(
    DotEnvSettingsSource, "_read_env_files", return_value={}
):
    from app import config

poster = 'https://image.tmdb.org/t/p/w500/eMurN09rDC2qeEv3npkUbcJfIXN.jpg'
hosts = 'image.tmdb.org www.themoviedb.org javdatabase.com www.javdatabase.com lain.bgm.tv bangumi.tv bgm.tv img.bgm.tv'.split()
assert set(hosts) == config._SAFE_IMAGE_HOSTS
assert all(config.is_safe_image_url(f'{scheme}://{host}/') for host in hosts for scheme in ('https', 'http'))
assert config.is_safe_image_url('https://api.bgm.tv/v0/subjects/253/image?type=large')
assert config.is_safe_image_url(urlsplit(poster).path)
limit = 8 * 1024 * 1024
assert config.MAX_REMOTE_IMAGE_BYTES == limit
print('allowlist: 8 hosts x HTTP/HTTPS; dotted subdomain and relative predicate accepted')

class Body(httpx.AsyncByteStream):
    def __init__(self, size):
        self.size = size

    async def __aiter__(self):
        yield b'x' * (self.size - 1)
        yield b'x'

async def check(label, *, start=poster, redirects=0, status=200, mime='image/png', size=2, expected=None):
    urls = [start] + [f'{start}?variant={i}' for i in range(1, redirects + 1)]
    seen = []
    def reply(request):
        seen.append(str(request.url))
        if len(seen) <= redirects:
            return httpx.Response(302, headers={'location': f'?variant={len(seen)}'})
        headers = {} if mime is None else {'content-type': mime}
        return httpx.Response(status, headers=headers, stream=Body(size))

    client = httpx.AsyncClient
    def mock_client(**options):
        assert options == {'timeout': 30, 'follow_redirects': False}
        return client(transport=httpx.MockTransport(reply), trust_env=False, **options)

    with patch.object(httpx, 'AsyncClient', mock_client), patch.object(
        config, 'is_safe_image_url', wraps=config.is_safe_image_url
    ) as checked:
        result = await config.fetch_safe_image(start, timeout=30)
    assert [call.args[0] for call in checked.call_args_list] == urls
    assert seen == urls[:5], seen
    if expected is None:
        assert result is None, label
        outcome = 'None'
    else:
        assert result == (b'x' * size, expected), label
        outcome = f'{expected} {size} bytes'
    print(f'{label}: validated={len(urls)} mock_requests={len(seen)} -> {outcome}')

async def main():
    await check('relative input without base', start=urlsplit(poster).path)
    await check('relative redirect', redirects=1, expected='image/png')
    await check('fifth response is final', redirects=4, expected='image/png')
    await check('fifth response redirects', redirects=5)
    await check('not found', status=404)
    await check('other successful status', status=201)
    await check('non-image', mime='text/plain')
    await check('missing type', mime=None, expected='image/jpeg')
    await check('exact limit', size=limit, expected='image/png')
    await check('over limit', size=limit+1)

asyncio.run(main())
PY
```

```text
allowlist: 8 hosts x HTTP/HTTPS; dotted subdomain and relative predicate accepted
relative input without base: validated=1 mock_requests=1 -> None
relative redirect: validated=2 mock_requests=2 -> image/png 2 bytes
fifth response is final: validated=5 mock_requests=5 -> image/png 2 bytes
fifth response redirects: validated=6 mock_requests=5 -> None
not found: validated=1 mock_requests=1 -> None
other successful status: validated=1 mock_requests=1 -> None
non-image: validated=1 mock_requests=1 -> None
missing type: validated=1 mock_requests=1 -> image/jpeg 2 bytes
exact limit: validated=1 mock_requests=1 -> image/png 8388608 bytes
over limit: validated=1 mock_requests=1 -> None
```

已有离线录制位于 `fixtures/golden/metadata_manual/`，复跑方式见 §2.2。表中“文件”检查本次 URL 或上传字节对应的键；失败前已缓存的另一张图仍可存在。

| dataset 与用例 | 入口与结果 | 原始 DB 两列及目标文件 |
|---|---|---|
| `folder_cover.json` · `folder_cover_downloaded` / `folder_cover_download_failed` | 两次 ASGI 均为 HTTP 200 `{"ok":true}`，后一次上游为录制 404 | 各 4 行写本次 URL 与裸键；成功键 `f751bee70c0110bf` 有 500×281 JPEG，失败键 `2ef62ba16f97d169` 无文件 |
| `direct_movie_cover.json` · `handler_url_downloaded` / `handler_url_download_failed` | 直接调用 handler，无 HTTP 状态；`return.cover_local` 为完整缓存路径 / `null` | 单行均保存本次 URL；成功 `cover_local=<data_dir>/covers/f751bee70c0110bf.jpg`，文件为 500×281 JPEG；上游 404 时 `cover_local=""`，该键无文件 |
| `search_apply.json` · `apply_selected_search_result` | ASGI HTTP 200，`affected=3`，命中详情与海报 tape | 3 行保存海报 URL 与裸键 `4bcf61ea241051a2`，文件为 500×750 JPEG |
| `movie_cover.json` · `movie_cover_json_url` / `movie_cover_multipart` | 冻结 ASGI 的 JSON 入口 HTTP 400，无写入；multipart HTTP 200 | 上传行 `cover_remote=NULL`，`cover_local=8ba478b369242874`，文件为原尺寸 1280×720 JPEG。上传用文件名判断是否有文件，键取原字节散列；8 MiB 是远程获取限制 |

### 2.7 复评前完整复跑

运行 §2.2 的完整命令，使用 §2.1 的 Python 环境。66 例包括 64 次 ASGI 请求与 2 次直接 handler 调用；另有 §2.6 的两个独立探针。`keyword_aliases` 的源返回值和 `recursive_failure` 的单次目录写失败使用替身。`setup.json` 为建库输入，导出目录包含其原始字节；各次预期输出均由本次请求重新采集。

```text
2026-11-27 17:50:56,785 [WARNING] mediatree:   propagate: failed for folder='Anime/Movie [tmdbid=603]/Parts/B': offline sibling write unavailable
2026-11-27 17:50:56,861 [WARNING] mediatree: media_root validation failed: unknown media_root='fixtures/unknown' known_roots=['fixtures/disabled', 'fixtures/media', 'fixtures/neighbor']
2026-11-27 17:50:56,863 [WARNING] mediatree: media_root validation failed: disabled media_root='fixtures/disabled'
66 cases, {'hit_count': 40, 'miss_count': 0}, /private/var/folders/xb/v85z8m9n7lj_3w5qsrf1hk1r0000gn/T/b3c-final.e2m25Cr1T2/first
2026-11-27 17:50:57,466 [WARNING] mediatree:   propagate: failed for folder='Anime/Movie [tmdbid=603]/Parts/B': offline sibling write unavailable
2026-11-27 17:50:57,540 [WARNING] mediatree: media_root validation failed: unknown media_root='fixtures/unknown' known_roots=['fixtures/disabled', 'fixtures/media', 'fixtures/neighbor']
2026-11-27 17:50:57,542 [WARNING] mediatree: media_root validation failed: disabled media_root='fixtures/disabled'
66 cases, {'hit_count': 40, 'miss_count': 0}, /private/var/folders/xb/v85z8m9n7lj_3w5qsrf1hk1r0000gn/T/b3c-final.e2m25Cr1T2/second
first 22 57c20bc445bbab38d7b6ef916c54e610a3f3a471e8c7a51ba3d48671fd491227
second 22 57c20bc445bbab38d7b6ef916c54e610a3f3a471e8c7a51ba3d48671fd491227
metadata_manual 22 57c20bc445bbab38d7b6ef916c54e610a3f3a471e8c7a51ba3d48671fd491227
MANIFEST fed11b6a958d9115ea419485d189c85e0e367e0197b24ad44cee0b8fb191b430 inputs 448 outputs 21
```


其余验收使用 §2.3 的引用检查、§2.4 的审计探针及下列命令。validator 的完整历史报告见 §2.5；此处摘录本轮每次输出的结论行。

```text
$ # §2.3
154 valid anchors; 11 routes; 3 artwork commands
$ # §2.4
Offline guard blocked socket.getaddrinfo
Offline guard blocked socket.connect
Offline guard blocked socket.sendto
$ python3.11 -I tools/golden/validate_diff_rules.py
warn: R-003: new route gateway.download_token is documented here but not in contracts/routes.yaml yet (A9-G4)
warn: R-023.max_abs_delta: numeric slack 1 is only acceptable while the DIFF is pending (see A9-G7)
OK contracts/diff-rules.yaml: 79 DIFF rules, 2 warning(s), 0 error(s)
$ python3.11 -I tools/golden/validate_diff_rules.py --self-test
self-test: 8/8 passed
warn: R-003: new route gateway.download_token is documented here but not in contracts/routes.yaml yet (A9-G4)
warn: R-023.max_abs_delta: numeric slack 1 is only acceptable while the DIFF is pending (see A9-G7)
OK contracts/diff-rules.yaml: 79 DIFF rules, 2 warning(s), 0 error(s)
$ python3.11 -I tools/golden/validate_diff_rules.py --coverage
DIFF coverage: 79 entries
warn: R-003: new route gateway.download_token is documented here but not in contracts/routes.yaml yet (A9-G4)
warn: R-023.max_abs_delta: numeric slack 1 is only acceptable while the DIFF is pending (see A9-G7)
OK contracts/diff-rules.yaml: 79 DIFF rules, 2 warning(s), 0 error(s)
$ ruff check --no-cache tools/golden/metadata_manual.py
All checks passed!
$ ruff format --line-length 120 --check tools/golden/metadata_manual.py
1 file already formatted
$ git diff --check
$ git diff --check bedb64a
$ git diff --exit-code 7975fff -- backend/app
```
后三条 Git 命令均以 0 退出，标准输出为空。§2.6 两段探针从文档再次执行，标准输出与各自记录逐字节一致。未执行 Rust 端到端验收，命令仍为 `implemented=false`。

### 2.8 第二轮 R1-01 离线验收

独立执行两次 §2.6 的 `manual_priority` 命令。每次重建串行和延迟两个库，使用同一份录制图片、冻结 `_apply_scraped_data` 和真实 multipart 上传。延迟组只在字段事务中暂缓图片获取，触发器在清键或上传的同一事务记录边界。两次完整 stdout 与 §2.6 原文逐字节相同。另按 §2.2、§2.3 重跑整套金标与引用检查。以下为实际输出节选。

```text
manual_priority 1 f5d453b3049c7bd7be779dfa94f3af5654723dfe851e4e805490466efeb857f6
manual_priority 2 f5d453b3049c7bd7be779dfa94f3af5654723dfe851e4e805490466efeb857f6
first 22 57c20bc445bbab38d7b6ef916c54e610a3f3a471e8c7a51ba3d48671fd491227
second 22 57c20bc445bbab38d7b6ef916c54e610a3f3a471e8c7a51ba3d48671fd491227
metadata_manual 22 57c20bc445bbab38d7b6ef916c54e610a3f3a471e8c7a51ba3d48671fd491227
MANIFEST fed11b6a958d9115ea419485d189c85e0e367e0197b24ad44cee0b8fb191b430 inputs 448 outputs 21
157 valid anchors; 11 routes; 3 artwork commands
```

原八行仍首次写两行、重投写零行。新增三行的 B、A、A 重投各写 1、1、0 行，每轮录制命中 4 次、未命中 0 次。66 例全套金标每轮命中 40 次、未命中 0 次。默认、`--self-test`、`--coverage` 三种 validator 均为 79 项、2 个既有警告、0 错误，自测 8/8。Rust 消费者、重启恢复和跨模块 CCR 实现均未执行。

## 3. DIFF / CCR

- 引用已批准 DIFF-008（图片事务边界）、019（复核队列）、030（文件夹写排除特殊集）、049（JSON 单片换封面）、065（搜索错误诊断）。
- DIFF-080…087 均待批准，八条规则继续 `refuse-pass`。087 引用 072；085 仅主责代表项/传播目标选择及显式换图，字段合并子树归 073；084 仅主责零行反馈和无引用文件，空季兄弟海报归 074。旧空根的跨库范围归 079。整合时由总协调据此对齐登记表和机器规则。
- 共同契约缺口见 B3b `ebd1598:docs/rust-refactor/specs/metadata-merge.md:161`。字段提交绑定的持久操作标识、逐行资格和可恢复投递需跨模块 CCR；本卡仅固定完成条件，CCR 待契约负责人处理。

## 4. 评审回复

第一轮评审 `8bb256f:docs/rust-refactor/lanes/B/B3c.review.md` §4。以下为提交复评的修改与证据。独立复评结论由评审者填写。

| 编号、级别 | 本轮修改 | 可复核的结果 |
|---|---|---|
| R1-01 · HIGH | spec §4.1 限定为字段提交时的目标行。手动上传、单片和目录换封面在同一写事务取代旧操作，背景独立；自动替换与预清归 B3b。涉及新增公共必填字段时先走 CCR。 | §2.6 SQLite 替身在旧任务完成时只写 2 行，重投写 0 行。8 行最终值包含同 URL 重新选中所存的完整路径。 |
| R1-02 · HIGH | spec §4.1 补全冻结允许来源、相对位置、每跳检查、请求数、最终状态、媒体类型与字节边界。 | §2.6 冻结 helper 接受第 5 次请求上的正常图片与恰好 8 MiB，拒绝超限或不合格响应。表末关联实际路由和 handler 的数据库列与缓存文件。 |
| R1-03 · HIGH | spec §2.2、§2.4 给出关键词链选择表、两种标题搜索步骤以及显式 ID 的终止条件。 | `manual_chain` 中 `none` 库的 M2/M4 均 200，M1 为 400；显式 `auto` 加 ID 为 400。`keyword_aliases` 记录 Bangumi 无结果后 TV、电影标题搜索调用的实参。 |
| R1-04 · HIGH | spec §2.8 指明查询使用装饰后的 detail，以及何时从同 code 缓存补封面。 | `detail_projection` 的普通片与特殊集各返回唯一 `current`，上游请求数和影片变更均为 0。 |
| R1-05 · MEDIUM | spec §2、§2.9 明确框架绑定先于业务检查。生成器以实际 Content-Type 读取正文。 | `http_errors` 保存缺正文、非对象、JSON 语法错误和表单 `data` 的四个 JSON 422，以及坏图、背景项和 scraper 类型对应的三个纯文本 500；每次均未写影片。 |
| R1-06 · MEDIUM | spec §6 指明 072/073/074/079 各自的主决议及 B3c 引用边界。 | 见本卡 §3 与 B3b `ebd1598:docs/rust-refactor/specs/metadata-merge.md:202-209`；八条待批准规则仍拒绝差异放行。 |
| R1-07 · MEDIUM | `recursive_failure` 在中间目录 B 注入写入失败；`literal_folder` 对带下划线的正常目录实际换封面、背景，并收集两条冻结 SQL 的选择条件。 | 递归 A 和 C 更新、B 保留旧值，HTTP 仍报 3/3。显式换图按 path 记录两条实际写入与对照行；相近名称的同库后代用只读虚拟行投影核对，不写该行。 |
| R1-08 · LOW | 移除 §2.5 中两处表格行尾空格，保留其余原始输出。 | `git diff --check` 与相对 `bedb64a` 的整卡检查见 §2.7。 |

第二轮评审 `e8b643e` §6.4 仅退回 R1-01。spec §4.1 与卡 §2.6 已改用 B3b `ebd1598` 的原目标身份、清键/接管界限和最近成功写序。S2 传播 B 后，S1 的 `untouched` 最终保留 `(B,key(A))`，`manual` 保留 `(NULL,上传键)`，S2 的 `sibling` 为 `(B,key(B))`。核对冻结串行及双跑结果见 §2.8，交原评审复核。

## 5. 卡外发现

- `03-contracts.md:169` 的 `metadata.apply_movie` 名称容易被理解为按 id 单行替换，D3c/E10b 应以 DIFF-072 为主决议；087 提供 HTTP 入口证据。
- `03-contracts.md:22` 的通用 500 JSON 信封与冻结服务的纯文本有冲突。契约负责人对齐后，如决定改变对外行为，需另登记批准。

## 自查

| 轮次 | 量 | 质 | 关联 | 方式 | 下一轮怎么改 |
|---|---|---|---|---|---|
