# A9b · 补齐 `contracts/diff-rules.yaml` 的规则覆盖

> 卡：A9b｜车道：A（契约基线）｜分支：`rr/A9b-diff-rules-sync`｜worktree：`/Volumes/STU/Code/mediatree-wt/A9b`
> 基线 commit：`fb8875bb96f3c2c238650d02af8dc683b96627f3`（A9 之后的 `rust-refactor` 顶端）
> 状态：**完成**（两条验收命令均已实际执行，输出见第 2 节）
> 记录时间：2026-10-21

## 1. 做了什么

DIFF 登记表从 50 条增长到 **69 条**，本卡把 `diff-rules.yaml` 同步到 69 条，并修好校验器里两个会**静默削弱放行**的缺陷。

可修改文件（与任务卡范围一致）：

| 路径 | 改动 |
|---|---|
| `contracts/diff-rules.yaml` | 新增 **19 条**规则（`R-051`…`R-069`，编号连续、与 `DIFF-051`…`DIFF-069` 一一对应）；同步总协调已批准的 9 条状态；补齐 `known_gaps`（新增 `A9b-G1`…`A9b-G4`，并把已过期的 `A9-G2` 改写成历史记录）。 |
| `tools/golden/validate_diff_rules.py` | 修 `parse_registry` 的转义管道切分（`A9b-G1`）；把 `self_test` / `negative_test` 的“待批准样本”从硬编码改为从登记表解析（`A9b-G2`）；新增一条转义管道守卫。 |
| `docs/rust-refactor/lanes/A/A9b.md` | 本文件。 |

**没有动**：`docs/rust-refactor/09-diff-registry.md`、`contracts/routes.yaml`、`contracts/openapi.yaml`、`fixtures/`、`backend/`、`frontend/`、`docs/rust-refactor/0[0-9]*`、`lanes/A/STATUS.md`（`git status` 只有上面两个文件被改）。

### 1.1 顶层结构未被破坏（这是总协调失败两次的地方）

插入前后按**顺序**比对 20 个顶层键：

```
keys before: ['schema', 'contract_version', 'owner', 'baseline_commit', 'generated_from', 'diff_registry', 'routes_contract', 'spec', 'validated_by', 'consumed_by', 'pipeline', 'policy', 'normalization', 'comparison', 'primitives', 'harness_api', 'diff_rules', 'db_export', 'report', 'known_gaps']
keys after : 同左，顺序相同
  schema…primitives: unchanged        （逐段 == 比较，全部相等）
  diff_rules: 50 -> 69
  db_export / report: unchanged
  known_gaps: 7 -> 11
```

做法：先把 19 条新规则写进一个临时文件，再用**唯一锚点**（`# Database export comparison` 上方的注释分隔线，文件中恰好出现 1 次，已断言 `count == 1`）做一次插入，插完立刻删除临时文件。没有做整段重写。

### 1.2 19 条新规则的状态与归类

| 规则 | DIFF | registry | harness | enforcement | 为什么这样归类 |
|---|---|---|---|---|---|
| R-051 | 051 | approved | applicable | **waive** | route，只放行“缺 name → 400” |
| R-052 | 052 | approved | applicable | **waive** | route，只放行“position 非数字 → 400” |
| R-053 | 053 | approved | applicable | **waive** | route，只放行失败分档 409/502/503 |
| R-054 | 054 | approved | applicable | **waive** | route，只放行空名 DELETE → 404 |
| R-055 | 055 | approved | not_applicable | do-not-waive | 安全，必须修，行为测试 |
| R-056 | 056 | approved | not_applicable | do-not-waive | 八进制缺陷，必须修，entrypoint 金标 |
| R-057 | 057 | approved | applicable | **waive** | route，只放行新增 `hot-swap` 取值 |
| R-058 | 058 | **pending** | pending | **refuse-pass** | 待批准，`would_compare` 已写好 |
| R-059 | 059 | **pending** | not_applicable | **refuse-pass** | 待批准，缓存行为测试 |
| R-060 | 060 | **pending** | pending | **refuse-pass** | 待批准，金标对比 |
| R-061 | 061 | approved | applicable | do-not-waive | **Rust 必须与 Python 一致**，不需要放行 |
| R-062 | 062 | approved | partial | do-not-waive | 任务状态机，harness 看不出 |
| R-063 | 063 | approved | not_applicable | do-not-waive | 配置重载，行为测试 |
| R-064 | 064 | approved | applicable | **waive** | route，只放行新增 `scraper_fallback_from` |
| R-065 | 065 | approved | applicable | **waive** | route，只放行新增 `scrape_errors` |
| R-066 | 066 | approved | applicable | **waive** | route，只放行超限 → 400 |
| R-067 | 067 | approved | not_applicable | do-not-waive | 数据安全，反向断言 |
| R-068 | 068 | approved | not_applicable | do-not-waive | **不可利用**，但要修正判定顺序 |
| R-069 | 069 | approved | not_applicable | do-not-waive | 现状复现，要求零差异 |

### 1.3 与任务卡建议归类的三处偏离（都有理由）

1. **DIFF-058 不是 `mt-naming`**。`scrape_result_to_legacy` 在 `backend/app/scrapers/utils.py`，是 `ScrapeResult → apply-fields` 的映射，属于 `mod-metadata`；`mt-naming` 只管 `anime_naming.py` / `title_match.py`。R-058 的 scope 因此写 `{kind: pure-function, component: mod-metadata}`。已登记为 `A9b-G3`。
2. **DIFF-061 用 `do-not-waive`**（任务卡也提示了这条）。它的实质是“Rust 必须与 Python 完全一致”，`compare: identical` + `do-not-waive`。若误写成 `waive`，等于放行“列表接口的 cast 被解析成数组”这种真实漂移，A6 语料会立刻抓到。
3. **DIFF-068 用 `do-not-waive` + `not_applicable`**。总协调自己的结论是“**不可利用**（静态层已挡成 404）”，唯一可观察差异是 `/assetsfoo` 的 404→401。这不是“允许的差异”，而是必须修对的判定顺序；而且 A6 语料里**没有任何非 `/api` 路径**（已脚本核对：`non-api paths: []`），harness 观察不到，所以 `not_applicable`。

## 2. 验证证据（实际命令 + 输出原文）

### 证据 1：验收第 1 项 —— 0 error

```
$ python3.11 tools/golden/validate_diff_rules.py
note: registry: 09-diff-registry.md (69 DIFFs)
note: routes: routes.yaml (103 routes)
note: schema: fixtures/db/golden.db (12 tables)
note: rules: 69
note: registry entries: 69, covered: 69
note: route scopes: 55 routes referenced
note: identifiers.paths[$.token]: route gateway.download_token is a new route (see A9-G4)
note: identifiers.paths[$.expires_at]: route gateway.download_token is a new route (see A9-G4)
note: reader verdicts: 69 rules checked
warn: R-003: new route gateway.download_token is documented here but not in contracts/routes.yaml yet (A9-G4)
warn: A9-G3: 15 approved DIFF/route pair(s) missing from contracts/routes.yaml diffs (backup.restore=DIFF-066, backup.restore_upload=DIFF-066, catalog.categories.create=DIFF-051, catalog.categories.update=DIFF-051, catalog.detail=DIFF-061, catalog.favorites=DIFF-061, catalog.library_settings.list=DIFF-064, catalog.library_settings.save=DIFF-062, catalog.movies=DIFF-061, catalog.search=DIFF-061, scan.status=DIFF-065, subtitles.fonts.delete=DIFF-054, updater.perform=DIFF-053, updater.status=DIFF-057, user_state.progress.save=DIFF-052); this file stays authoritative for the harness
warn: R-023.max_abs_delta: numeric slack 1 is only acceptable while the DIFF is pending (see A9-G7)
OK contracts/diff-rules.yaml: 69 DIFF rules, 3 warning(s), 0 error(s)
```

### 证据 2：验收第 2 项 —— `--self-test` 全通过

```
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
ok   pending DIFF promoted to a waiver, harness also changed (DIFF-017) -> 3 error(s)
ok   declared status drifts from the registry (DIFF-019 says pending) -> 2 error(s)
ok   waiver without a compare block (DIFF-020)                      -> 1 error(s)
ok   right-authoritative with no requirement (DIFF-048)             -> 1 error(s)
ok   unknown compare mode (DIFF-014)                                -> 1 error(s)
ok   percentage tolerance reintroduced                              -> 1 error(s)
ok   DIFF dropped from coverage                                     -> 1 error(s)
ok   rule references a DIFF that is not registered                  -> 4 error(s)
ok   route scope points at a route that does not exist              -> 1 error(s)
ok   db alignment key changed away from path                        -> 1 error(s)
ok   subset-by-key without a key                                    -> 1 error(s)
ok   waiving rule switched to a non-waiving mode                    -> 1 error(s)
ok   do-not-waive rule switched to a waiving mode                   -> 1 error(s)
ok   numeric slack added to an approved waiver                      -> 1 error(s)
ok   response header whitelist shortened                            -> 1 error(s)
ok   ORDER BY RANDOM() endpoint compared as an ordered array        -> 1 error(s)

negative tests: 17/17 caught
ok   escaped pipe in a registry row is not a cell break             -> escaped pipe

negative tests: 18/18 caught
```

`--self-test` 退出码 `0`。

### 证据 3：验收第 3 项 —— 69 条覆盖率与分布

```
$ python3.11 tools/golden/validate_diff_rules.py --coverage
DIFF coverage: 69 entries
  harness=applicable     : 28
  harness=partial        : 7
  harness=not_applicable : 22
  harness=pending        : 12
  rules granting a waiver: 26

harness         waive          do-not-waive   refuse-pass    subtotal
applicable      22             6              0              28
partial         4              3              0              7
not_applicable  0              13             9              22
pending         0              0              12             12
subtotal        26             22             21             69
```

加总核对：**26 waive + 22 do-not-waive + 21 refuse-pass = 69**。按登记状态切：**48 已批准**（26 waive + 22 do-not-waive）+ **21 待批准**（21 refuse-pass）。`refuse-pass` 的 21 条 = 12 条 `harness: pending`（017/018/022–029/058/060）+ 9 条 `not_applicable`（033/035/039–044/059），全部是 `待批准`，与登记表完全一致（脚本核对：`pending` 21 条无遗漏、`unknown` 0 条）。

### 证据 4：新规则的放行边界真的受限（额外自证）

用文件自己的参考读取器 `Ruleset.verdict_for` 逐条验证：每条 `waive` 规则在 scope 内 `waived`、在 scope 外一律 `fail`。

```
rule   diff      enf           route-scope check (waiver must fail off-scope)
R-051  DIFF-051  waive         on-scope=waived  off-scope=fail
R-052  DIFF-052  waive         on-scope=waived  off-scope=fail
R-053  DIFF-053  waive         on-scope=waived  off-scope=fail
R-054  DIFF-054  waive         on-scope=waived  off-scope=fail
R-055  DIFF-055  do-not-waive  on-scope=fail    off-scope=fail
R-056  DIFF-056  do-not-waive  on-scope=fail    off-scope=fail
R-057  DIFF-057  waive         on-scope=waived  off-scope=fail
R-058  DIFF-058  refuse-pass   on-scope=fail    off-scope=fail
R-059  DIFF-059  refuse-pass   on-scope=fail    off-scope=fail
R-060  DIFF-060  refuse-pass   on-scope=fail    off-scope=fail
R-061  DIFF-061  do-not-waive  on-scope=fail    off-scope=fail
R-062  DIFF-062  do-not-waive  on-scope=fail    off-scope=fail
R-063  DIFF-063  do-not-waive  on-scope=fail    off-scope=fail
R-064  DIFF-064  waive         on-scope=waived  off-scope=fail
R-065  DIFF-065  waive         on-scope=waived  off-scope=fail
R-066  DIFF-066  waive         on-scope=waived  off-scope=fail
R-067  DIFF-067  do-not-waive  on-scope=fail    off-scope=fail
R-068  DIFF-068  do-not-waive  on-scope=fail    off-scope=fail
R-069  DIFF-069  do-not-waive  on-scope=fail    off-scope=fail
```

并做了 7 组**定向负向探测**（把新规则改坏，确认校验器会报错）：

| 改坏方式 | 结果 |
|---|---|
| R-068 从 `do-not-waive` 翻转成 `waive`（`compare` 仍是 `identical`） | 报 `grants 'nothing'; use do-not-waive instead` |
| R-061 的 `identical` 换成 `right-authoritative` | 报 `enforcement=do-not-waive but compare.mode grants a waiver` |
| R-058（待批准）提成 `waive` | 报 `must use refuse-pass` |
| R-066 的 `conditional` 去掉 `then`/`else` | 报 `needs both then and else branches` |
| R-054 scope 指向不存在的路由 | 报 `route ... does not exist` |
| R-051 声明 `pending` 而 09 是 `已批准` | 报 `registry_status` 漂移 |
| R-053 删掉 `compare`（等于整条路由都放行） | 报 `must declare compare` |

## 3. 校验器修了什么、为什么必须修（`A9b-G1` / `A9b-G2`）

### 3.1 `A9b-G1`：转义管道被当成列分隔符

`parse_registry` 原来是 `stripped.strip("|").split("|")`。09 的 DIFF-061 行里有一个**合法的 GFM 转义管道**（总协调修这个 bug 时自己写下的）：

```
SDK 层**按端点区分类型**：`MovieListItem.cast: string \| StaffMember[]`
```

裸 `split("|")` 把它切出 **10 列**，于是 `cells[8]`（状态列）读到的是第 8 格 `F2、F5、C2`，`status_kind` 返回 `unknown` → 校验器报：

```
ERROR: R-061: registry_status='approved' but 09-diff-registry.md says 'F2、F5、C2' (unknown)
ERROR: R-061: DIFF-061 is F2、F5、C2 but enforcement is 'do-not-waive'; a not-yet-approved DIFF must use refuse-pass
```

这是**校验器**的缺陷，不是 09 的缺陷：GFM 里 `\|` 本来就在单元格内部。而且这个缺陷是“静默削弱放行”型的——它让一条**已批准**的 DIFF 读成 unknown，即 `verdict_for` 永远 fail。修法：新增 `_split_row()` 做转义感知切分，并只在恰好 9 列时登记（模板行与嵌套表落到 `continue`）。同时加了一条独立守卫（`_check_escaped_pipe_row`），防止以后退回裸 `split`。

> 说明：09-diff-registry.md 的 DIFF-061 行**本身已经是对的**（`\|` 是 GFM 正确写法），按范围约束本卡不改它。

### 3.2 `A9b-G2`：自测把三条已批准的 DIFF 当成待批准样本

`self_test` 与 `negative_test` 硬编码了 DIFF-013 / 016 / 050 作为“pending”样本。总协调批准这三条之后，硬编码会让自测断言一个不再成立的判定：

```
FAIL pending DIFF                     diff=DIFF-013  expected=fail  got=waived
FAIL pending DIFF on its own route    diff=DIFF-016  expected=fail  got=waived
```

修法：加 `_first_pending` / `_first_pending_routed` / `_first_pending_route`，从登记表解析出**当前仍待批准**的那条作为样本（现在是 DIFF-017）。这样批准状态再变，自测自动跟着走，不需要每次手改。

### 3.3 为什么 DIFF-013 / 016 / 050 的处理方式各不相同

总协调把这三条都改成了 `waive`，但按现有内容只有一条能直接生效：`waive` 规则**必须**有 `compare`，而它们原来只有 `would_compare`。

| 规则 | 处理 | 理由 |
|---|---|---|
| R-013 | 重写为 `compare: conditional`（`when: Accept-Encoding: gzip` → `then: identical + decompress` / `else: identical`） | DIFF-013 是 gzip，属于**响应头 + 传输编码**差异。原 `would_compare` 用的 `mode: decompressed-json` **不是 `primitives.modes` 里的合法值**（正是任务卡警告的“自创 mode”），直接改名成 `compare` 会报 unknown mode。 |
| R-016 | 重写为 `right-authoritative` + `cases`（合法字体→200 保原名 / 非字体→400） | DIFF-013 同理：原 `would_compare` 缺 `require`/`cases`，`right-authoritative` 必须带其一。 |
| R-050 | **原 `would_compare` 块原样改名为 `compare`**，语义一字不改 | 任务卡明确要求“R-050 本来就有完整的 `would_compare` 块，不要给它加 `compare`，会重复”。它的 `conditional-db` 是合法 mode 且自带 `when`/`then`/`else`，所以只需改键名，不新增块。 |

## 4. 哪些 DIFF 不该进 harness（及理由）

| DIFF | 不进 harness 的理由 |
|---|---|
| 055 | 安全。解包路径根本不经过 HTTP；`_safe_extract_tar` 的符号链接穿越必须在 Rust 侧被拒绝，用行为测试（金标 `app_package.fs_flow.json` 已记录 Python 的 `wrote_outside_target=true`）。 |
| 056 | `docker/entrypoint.sh` 的 `version_weight` 是 shell 逻辑，无法在 Python 里执行；金标 `entrypoint.selection.json` 已用逐行翻译的 Python 复刻固定 14 个输入。 |
| 059 | 缓存 TTL 是内部行为，`scraper_cache` 表不进 HTTP 响应；需要 `TZ=UTC+8` 的时区行为测试。 |
| 061 | 不是放行，而是**必须一致**。放在 `do-not-waive + identical` 才是正确的表达。 |
| 062 | 取消竞态只在“请求返回之后”的写入时序上体现，响应体看不出来；用任务状态机测试（B3a 实测 Python 清空后仍有 6 次写入）。 |
| 063 | 运行时配置重载，harness 每次运行只读一次并发数。 |
| 067 | 数据安全 + **反向断言**：失败后原库 sha256 必须不变。harness 比的是响应，看不出库已被覆盖。 |
| 068 | A6 语料**没有任何非 `/api` 路径**（脚本核对 `non-api paths: []`），harness 根本不发这类请求。 |
| 069 | A6 语料**没有任何带 `Origin` 的请求**，CORS 头不在可观察面；而且语料全是 `/api`，不触发 SPA 改写。 |

补充：`053` 的正常路径**离线不可得**，所以只放行失败分档（`A9b-G4` 记录了 `unsupported-mode` 的 500 不在放行集合内）。

## 5. 剩余 warning 与归属（3 条，均非本卡可改）

| warning | 归属 | 说明 |
|---|---|---|
| `R-003: new route gateway.download_token ... not in contracts/routes.yaml yet (A9-G4)` | A1 的 owner | DIFF-003 新增的路由，A9 时就已登记为 `A9-G4`，本卡范围不含 `routes.yaml`。 |
| `A9-G3: 15 approved DIFF/route pair(s) missing from routes.yaml diffs` | A1 的 owner | **全部 15 组都是本卡新增的**（051×2、052、053、054、057、061×4、062、064、065、066×2）。A9 时代登记的 19 组已由 A1 补齐，本项不是 A9 遗留。`diff-rules.yaml` 对 harness 是权威映射，`routes.yaml` 的 `diffs` 字段属 A1，本卡不改。已把 `A9-G3` 的清单更新为当前事实。 |
| `R-023.max_abs_delta: numeric slack 1 is only acceptable while the DIFF is pending (see A9-G7)` | 总协调 | DIFF-023 仍待批准；这条 warning 是**故意保留**的（A9-G7 已说明：批准前一律不放行，批准后也只允许这一个字段、1 的整数差）。 |

> 说明：A9 记录里还有一条 `A9-G2: routes.yaml attaches not-yet-approved DIFFs (DIFF-016 ...)`，DIFF-016 现已批准，这条 warning **已自动消失**。

## 6. 交付

- 分支：`rr/A9b-diff-rules-sync`
- 本地 commit（不 push、不开 PR、不合并）
- commit hash 见汇报
