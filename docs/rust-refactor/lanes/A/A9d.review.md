# A9d 首轮独立评审

> 评审分支 `refs/heads/rr/review-A9d-adr019`。受审 `refs/heads/rr/A-A9d-adr019` @ `1a97ec0773430b4190dab64c3eb8fb11bab0965a`，作者基线 `894b96f`。第 1 轮，2026-11-28。
>
> **卡级结论：需修改。CRITICAL 0 · HIGH 0 · MEDIUM 3 · LOW 0。** 072…087 的批准状态、072/087 的唯一主决议、076 的六列和 080/081 的入口分工符合决策单。073 的只读目录选择、077 的旧来源链接及 R-049 被标为可由 A10 核验的范围，仍会使下游把不充分的证据当作验收结果。三项处理均可在本卡契约和验证说明内完成，见 §4。
>
> 专项只读审查：`database-reviewer`（目标行、来源字段、回读）及 `rust-reviewer`（编译路由、候选规则和实际裁决）。主评独立运行两种视图的 CLI 和冻结代码。旧 A9c 签署分支仍在 `4d0a22d`。

## 1. 十步检查

| 步骤 | 结果 | 证据 |
|---|---|---|
| 1 越界 | 通过 | `git diff --stat 894b96f..1a97ec0` 共五个文件：09、两份 YAML、生成的 Rust 路由和 A9d 卡片。 |
| 2 金标、冻结区、共享文件与提交 | 通过 | `backend/`、`fixtures/`、规格和 `tools/golden/` 对基线无差异；`backend/app` 与 `7975fff` 相同。生成表独立重生成后字节相同。未改 BOARD、LOG、STATUS、他卡文件。作者提交说明无工具署名。 |
| 3 测试削弱 | 通过 | 未改校验器、Rust 裁决、测试或阈值。16 条从待批转已批，仍禁止按这些编号豁免；已有 R-049 另见 R1-03。 |
| 4 亲跑验收 | 通过卡级机械检查 | 独立与临时叠加两套视图都跑三种 validator 模式、路由校验、路由生成和 `routes_parity`。定向观察与引用证据分列于 §2。 |
| 5 规格覆盖 | 需修改 | 16 个编号对应 15 项决定。逐项见 §3；三条具体边界见 §4。 |
| 6 行为等价 | 有界 | 冻结代码、B3b/B3c 金标写的是 Python 历史行为。模型、对称响应和数据库比较只能验证部分观察值。 |
| 7 隔离与热替换 | 无运行时改动 | 持久操作顺序、幂等、目标快照及事件恢复留给下游 CCR。 |
| 8 资源与安全 | 通过本卡范围 | 数据与源树均为本机临时副本，真实回放仅访问回环；逐集合并和换源直接实验在 OS 禁网环境中执行。 |
| 9 质量 | 通过格式检查 | `git diff --check 894b96f..1a97ec0` 退出 0。两套 Rust `contracts` 格式检查通过。 |
| 10 结论 | 需修改 | 3 项 MEDIUM，无新增产品决定。本报告只在本地提交，未执行集成。 |

## 2. 主评亲测与引用证据

工作目录 `$V=/Volumes/STU/Code/mediatree-targets/rv-a9d.IllH8v`。从 `1a97ec0` 导出两棵独立源码树。临时叠加以 `a47109a`（两边的共同祖先）为准，对 `4d0a22d` 的 A9c 契约与 `1a97ec0` 的 A9d 契约按编号做三方逐对象核对，路由按 ID 合并 `diffs`，其他字段逐项断言一致；叠加视图采用 A9c 签署的校验器。两棵树各自生成 `generated.rs`、各自使用独立 Cargo 目标目录。整个过程未改变 `rust-refactor` 或任一作者分支。

### 2.1 契约与路由

```text
python3.11 -IB tools/golden/validate_diff_rules.py
python3.11 -IB tools/golden/validate_diff_rules.py --coverage
python3.11 -IB tools/golden/validate_diff_rules.py --self-test
python3.11 -IB tools/golden/validate_routes.py
python3.11 -IB rust/crates/contracts/tools/generate_routes.py
cargo test --offline --locked -p contracts --test routes_parity
cargo fmt -p contracts -- --check
```

| 独立运行的视图 | 默认、覆盖、自测 | 路由验证与生成 | 真正发生差异时的参考读取器 |
|---|---|---|---|
| A9d 单独 | 87 规则、23 待批、2 warning、0 error；8/8 自测、18/18 负测 | 103 decorators / 101 handlers；两次重生成与已提交表相同；`6 passed; 0 failed` | 16 个编号覆盖自身有名路由/对照路由、其他路由、无路由；67 对调用各得 `fail`，无差异则 `pass` |
| A9c + A9d 临时叠加 | 90 规则、0 待批、1 warning、0 error；8/8、18/18 | 103/101；两次重生成相同；`6 passed; 0 failed` | 同样 67 对调用、同样裁决；详情同时保留 018、023、027、029、060、061、077 |

两个视图均报告 R-003 的 `gateway.download_token` 尚未登记；单独版另有待批 R-023 `max_abs_delta` 旧警告。独立版与叠加版的规则 SHA-256 分别为 `13b2bf34d527a4327cc029832b401ee973da2448c1a6146893155439b84186fb`、`c6ad664fecfc6c635b4d5d69683b0df6825e02612a237cf32d4d31d31cd01d35`。叠加是按对象独立组装，文件字节与作者临时视图不同；每个规则/缺口对象与来源、其余顶层段与基线、每个路由的非 `diffs` 字段均已校验。生成表摘要为 `4d0f08a1…`、`445e451b…`。A9d 单独相对 `894b96f` 恰有 16 条登记行、16 条对应规则及既有 R-049 改变，另新增 A9d-G1；15 条路由增加 34 对引用，16 条规则的正反查均相等。

### 2.2 真实 Rust 裁决

两种视图均在 `MT_NET_OFFLINE=1 CARGO_NET_OFFLINE=true` 下编译实际 release CLI。标准 `rust/tools/contract-harness/scripts/selftest.sh --skip-build --report <临时目录>` 在每个视图各运行九轮；为并行隔离，仅调整临时启动脚本的回环端口。每轮 250 个请求，七种 HTTP 注入全部检出、豁免数均为 0；每个视图的 DB 注入轮输出 `requests=250 fail=2 db_differences=6`，直通轮输出 `requests=250 fail=0 waived=0 unregistered=0`，累计比较 7,513 个快照行、0 条 DB 差异。两次脚本均退出 0。

定向回放每例单独建左右数据库与回环响应端点，把预设 HTTP 观察、写请求及写后行送入生产入口。

```text
contract-harness run --corpus "$CASE/corpus" --report "$CASE/report" --rules "$VIEW/contracts/diff-rules.yaml" --registry "$VIEW/docs/rust-refactor/09-diff-registry.md" --left "$LEFT" --right "$RIGHT" --db-left "$CASE/left/browser.db" --db-right "$CASE/right/browser.db" --left-data-dir "$CASE/left" --right-data-dir "$CASE/right"
standalone 36 http fail 12 DB-only 19 total fail 31 waived 0
overlay 36 http fail 12 DB-only 19 total fail 31 waived 0
```

每套共 36 例。HTTP 有 12 `fail`、24 `pass`，其中 19 例因 DB 差异整体失败；5 例整体通过。两套逐例退出码、HTTP verdict、匹配规则、差异字段与表列全部相同。首版探针把设置路径误写成 `/api/library/settings`；已在新目录改为 `/api/library-settings` 并传 `scraper=none` 与 `media_root`，两套各 36 例重新执行。此处仅采用更正后的 `$V/{standalone,overlay}-verified-matrix.json`。例子如下。

- 076 的显式清理与切 `none`，每入口单独改变六列中的每一列，各从非空测试值变成 SQL NULL，12 例均为 HTTP `pass`、DB 失败。例如 `movies.genre: old-genre → <null>`。另外在 OS 禁网的两份新库直接调用冻结 `api_library_clear` / `api_save_library_setting(scraper=none)`，各命中 1 部目标普通片，`title` 均清空，六列均保留旧值，特殊片、其他库的对照标题和 `tags/user_data` 均保留。批准后六列的实际 Rust 清理尚须 E10/D3c 验证。
- 080 文件夹与单片 URL 失败分别构造旧成功、新失败反馈，均拒绝。两侧都报相同失败时，若仅右侧在库中换键则 DB 拒绝；若只破坏旧文件、左右 HTTP/DB 都不变，则 CLI 退出 0。081 两侧同返同一无效键和错误 `ok` 也能通过；显式请求等长但字节不同的缓存图被拒。
- 072 额外写同一目录其他片的 `title`、075 `cast` 双编码、078 队列总数改变、083 逐集字段改变均被拒。086 两边都报相同完成数时可通过，回放没有提交清单可以判断业务计数。探针只验证比较器，各个产品语义须由真实消费者验证。

预期失败原文节选：

```text
081-valid-049: status at response.status: left=400 right=200 (case 081-valid-049) — refused: R-001 is scoped to ["playback.stream"], not to artwork.movie_cover; R-048 is scoped to ["subtitles.fonts.serve.get", "subtitles.fonts.serve.head"], not to artwork.movie_cover
086-wrong-count: unregistered difference: json-value at $.rescraped: left=2(int) right=3(int) has no approved DIFF rule (policy.unregistered_difference: fail)
```

**专项引用**：Rust 专项读审确认 `compare.rs:88` 只给状态差选 001/048，普通 JSON 不给候选；`run.rs:259` 裁决早于语料标注进入报告。`waive.rs:274` 按请求头提前返回，`:523` 只核字段存在，`:538` 用服务基址与请求路径拼 URL。主评实测读取器传 `DIFF-049/artwork.movie_cover` 得 `waived`，真实 CLI 则为上述失败。参考读取器只判已批准编号、策略和路由资格。

**作者执行、主评读档核对**：共享证据包 SHA-256 为 `4fa18f35305cddf75ce58d3ae473b9dac6f20a0ef29d96f4bd417c3dbdc5548f`。64 份单独版 CLI 原报告的 HTTP 26 失败、DB 单独阻断 12 例、总豁免 0；两套 64 项矩阵去除各自规则 SHA 后逐项相同。卡片的 31 个录带样本、076 的 128 项错误变异、077 的 144 项错误变异是作者试验；本轮未把它们计为主评独立用例。076 作者预先清掉待审字段，062 的实际取消/零后继写另验。083 的部分逐集详情与剧照缺乏录带。没有签署消费模块、产品错误码或操作顺序的持久化实现。

## 3. 决策单逐项映射

| DIFF | 用户签定的范围与本轮裁定 | 冻结代码 / 验收依据 |
|---|---|---|
| 072 / 087 | 只更新所选影片，目录操作另走目录入口。087 有 `primary_diff: DIFF-072`，只反查两个单片入口；不另计决定、不同意额外豁免。 | `scanner.py:1111,1234,1277`；`movie_review`、`movie_manual` |
| 073 | 写入及逐集选择按本库字面目录与后代。名称相似的目录影响偏移读取时也会改变目标片，需补 R1-02。 | `tmdb.py:566,668,705,721`；§4 亲测三组 |
| 074 | 只改目标季，兄弟季、其他库和特殊集保旧；无目标反馈归 084；按 ID 时还须满足 072。 | `scanner.py:436–451,477–495`；`artwork` |
| 075 | 源投影 13 个库列；`source` 是 `scraper_source` 的回退。演职员只编码一次，未提供的既有字段保留。 | `scanner.py:325,330,1330–1351`；`siblings` |
| 076 | 仅显式清理、切 `none` 的目标普通片。六列为 `genre, keywords, studios, tagline, status, content_rating`；观看及手动标签保留。 | `scanner.py:992–1001`；`clear`、十二个独立 DB 观察 |
| 077 | 确认换源后仅针对该行的旧源身份。没有新来源、同源、第三源已有 ID 都不能仅因本次合并而清掉。旧源专用链接也必须失效；现有验收把一种存储选择定为唯一正确，见 R1-01。 | `scanner.py:384,394–397`；`database.py:1056`；`fields`、§4 亲测 |
| 078 | 原已待审的普通片精确重匹配后清 `pending_review`、`review_candidates`；其余片及宽松匹配保旧。 | `scanner.py:1111–1149`；`movie_review`、队列响应 |
| 079 | 无法确认所属库时停止批量写并提示；区分空库与有效库下空目录。事务前后和后继文件/事件差异未接入普通回放。 | `scanner.py:429–435`；B3b §4.3、`scope` |
| 080 | 文件夹和单片 URL 的下载失败均须保留旧图并提示。签定范围没有新增 multipart/背景下载失败政策。 | `scanner.py:1719–1727`、`main.py:725–734`、`covers.py:90` |
| 081 | 单片 URL 成功后返回与存储同一可经现有缓存 GET 读取的裸键；失败归 080，JSON 接入归 049。 | `database.py:763–770`、`main.py:725–734`；缓存 GET 字节探针 |
| 082 | 文件夹应用时缺 ID（含显式 null）给参数错误；缺键、空串沿用已有错误，数字 0 沿用原转换。 | `main.py:511–518`；`search_apply` |
| 083 | 目录手动刮削和应用的合法第 0 季普通有集号片可匹配；无集号和特殊集隔离，单片原行为作对照。 | `scanner.py:1237,1633,1695`；`season_zero` |
| 084 | 应用资料、换封面、换背景在无目标时先提示，保全库中图。不把示例状态码视作已批准。 | `scanner.py:1535,1691,1721`；`empty_folder` |
| 085 | 手动目录的计数、代表项、兄弟传播及显式换图按同库字面目录选择，与 073 的底层操作互补。 | `scanner.py:1320,1393,1535,1590,1721`；`literal_folder` |
| 086 | 分别报告实际目标数与成功写入数。去重、部分失败及成功写回同值不能由最终值倒推。 | `scanner.py:1365,1428,1460`；`recursive_failure`、`folder_rescrape` |

## 4. 问题表

| 编号 | 严重级别 | 文件与行 | 实际证据及建议 |
|---|---|---|---|
| R1-01 · 077 旧来源链接 | MEDIUM | `contracts/diff-rules.yaml:1420`、`lanes/A/A9d.md:66` | 规则同时要求“本次未提供的其他列保原值”和“旧源专用链接失效”。作者 `a9d-fields/verify.py:365–376` 给 Javdatabase→TMDB 的模型只清 `javdb_id`，还把清掉旧 `javdb_url` 归为“越界清其他字段”。主评用冻结增量合并写新 `scraper_source=tmdb, source_id=77, tmdb_id=77`，再模拟只清旧 `javdb_id`；`get_movie_detail()` 仍返回原 `javdb_url`，现有 `Detail.tsx:225` 的 Javdatabase 身份表达式仍为真。这没有验证旧链接失效。请明确验收旧来源 URL 非空时的详情、来源识别和旧目标可用性，区分“原始存储可保留”与“读取/使用必须失效”；不要把清列或屏蔽读取中的一种自行定为唯一实现，也不要据此清第三源或通用 ID。 |
| R1-02 · 073 字面目录的间接读取 | MEDIUM | `contracts/diff-rules.yaml:1380`、`lanes/A/A9d.md:12` | 当前核对写到哪些 path，遗漏对目标片集号有影响的兄弟季枚举、累计计数和取 TMDB 季号。主评用冻结 `match_episodes_in_folder` + 无网季数据：目标 `Show_A/S02/S02E01.mkv` 单独存在时写 0 行；仅加同库 `ShowXA/S01` 后也会把目标写成 S01E02；换成真正的 `Show_A/S01` 时同样写 S01E02。两个对照中的兄弟行均原值未动，因此只查越界写不能区别错误来源。给 R-073 补“只有相似目录 / 只有真实兄弟 / 两者并存”的读取与最终集号对照，并引用 `metadata-merge.md:95` 的合法兄弟季偏移。这个反例直接来自既定的字面目录规则。 |
| R1-03 · 049 仍标为可执行 | MEDIUM | `contracts/diff-rules.yaml:1023`、`:1031`、`lanes/A/A9d.md:109` | 新增了 `cover_download: succeeded`，却仍将 049 报为 `harness: applicable`；A10 目前连该候选都不生成。正确的 JSON 修复与下载失败后的伪成功均可被拒；双方相同的坏键也可通过。`cover_remote: request.url` 目前由 `waive.rs:538` 解释为调用 API 的 URL，和提交 JSON 里的图片 `url` 不同。请在既有 049 和 A9d-G1 如实标明不可执行的部分、以**请求体的图片 URL**为对照、由谁验证下载结果、原行、正确裸键和文件可读。保留 multipart 和已有批准范围；不要通过修改通用匹配器或放宽路由来使本卡变绿。 |

主评的冻结探针在第一轮建夹具时漏传必填 `movies.code`，报 `sqlite3.IntegrityError: NOT NULL constraint failed: movies.code`。该输出仅是实验输入错误；已停止该进程，在新的临时库补齐 `code`、清理连接后禁网重跑。成功执行的原文节选：

```text
073 no-sibling 0 (None, None, None) upstream seasons [2]
073 lookalike-only 1 (1, 2, 'fixture #2') upstream seasons [2, 1]
073 real-sibling 1 (1, 2, 'fixture #2') upstream seasons [2, 1]
077 1 {'scraper_source': 'tmdb', 'tmdb_id': 77, 'source_id': '77', 'javdb_id': None, 'javdb_url': 'https://example.invalid/old/J12'} ui_isJavdatabase True
```

## 5. 集成条件与复评

A9d 返修聚焦 R1-01…03 的契约与验收见证。之后在实际集成基线上重新生成路由、重跑卡级命令。A9c 的签署 `4d0a22d` 与非豁免 `wiring::the_exit_watcher_reports_a_killed_child_and_the_backoff_restarts_it` 阻断独立有效。A9d 的临时叠加、`routes_parity` 和零豁免结果均不替代 A9c 的真实修复与合并闸门。本轮未运行全工作区 host 测试；未合并、推送或修改两个作者分支。

## 自查

| 轮次 | 量 | 质 | 关联 | 方式 | 下一轮怎么改 |
|---|---|---|---|---|---|
| 首轮 | 列出每项决定与三条可复核差距 | 区分冻结实测、模拟后态、作者证据与未来消费端 | 仅审 A9d 及其叠加条件 | 两套输入分别记录 | 用同一反例验证修订后的验收边界 |

## 6. 第二轮独立签署 · 2026-11-28

> **受审** `refs/heads/rr/A-A9d-adr019` @ `2d00d9bf7a3e52b37dcad917bd63388199528ee0`。作者基线 `894b96f`；本轮只比较 `1a97ec0..2d00d9b` 的返修。首评报告（原提交 `4c6e38c`）逐字接续到新作者提交之上。
>
> **A9d 卡内容通过。** R1-01、R1-02、R1-03 全部关闭。CRITICAL 0 · HIGH 0 · MEDIUM 0 · LOW 1（卡片总表措辞，不阻断）。签署范围为比较契约及验收证据；消费者实现、A9c 合并条件分别见 §6.4。

### 6.1 三项返修与专项复核

| 项目 | 裁定 | 主评独立验证 |
|---|---|---|
| R1-01 / DIFF-077 旧来源 URL | **关闭** | 在独立 SQLite 副本执行冻结增量合并和 `get_movie_detail`。原 Javdatabase → TMDB 后，写入新 `tmdb_id=77`、`source_id='77'`。只清旧 `javdb_id` 时，仍读出旧 URL，原详情来源表达式仍为真。清除该 URL，或依据可信的本次换源仅屏蔽该片详情投影，均使旧 URL 不可用；两种模型得到相同对外详情，保留第三源 `bangumi_id='B-1'`。同源、缺新来源、缺旧来源分别保留 `J-1` 和旧 URL，通用 ID 按冻结输入合并。`R-077.verify` 现明确包含详情、UI 来源、可用链接和后续取图，允许两种存储策略。 |
| R1-02 / DIFF-073 偏移读取 | **关闭** | 冻结 `match_episodes_in_folder` 使用内存季输入。对照模型只给 `LIKE` 的字面前缀加转义，沿用冻结函数做计数、取季、匹配及最终写入。分别构造仅相似目录、仅真实早季（含一个已匹配的后代）、两者并存；真实与相似目录提供不同季号。三组都比较了所有非目标片的整行。见下表。 |
| R1-03 / DIFF-049 与 080/081 | **关闭** | 两种视图 R-049 均为 `approved / not_applicable / do-not-waive`、`compare.mode=identical`。参考读取器即使明确传入 `DIFF-049/artwork.movie_cover` 仍拒绝；真实 A10 没有 049 候选。成功依据是 POST 正文的图片 `url`、该 URL 派生的键、目标行及可读回的对应图片。080 要求失败保留原行和原文件，multipart 以原上传字节派生键，空输入保留 400。冷热缓存及实际 HTTP 对照见 §6.2。 |

目标片为同库 `Show_A/S02/E01.mkv`。相似早季 `ShowXA/S01` 有三条已匹配行，提供季 7；真实早季 `Show_A/S01` 本层和后代各有一条已匹配行，提供季 1。表中先列上游请求的季，再列实际查询出的目标片终态。

| 较早目录 | 冻结 Python | 字面目录模型 |
|---|---|---|
| 仅相似 | `[2,7]` → `S7E4` | `[2]` → 0 行，季、集、标题均为 NULL |
| 仅真实（含后代） | `[2,1]` → `S1E3` | `[2,1]` → `S1E3` |
| 两者并存 | `[2,7]` → `S7E6` | `[2,1]` → `S1E3` |

**证据归属。** 上述冻结函数、数据库、读取结果由主评在 OS 禁网环境执行，字面前缀过滤与换源投影为明确标记的验收模型。旧 URL 在 UI 中的识别由主评对照 `Detail.tsx:225` 的现有条件；实际挂载 React/jsdom、点击及内存客户端轨迹为作者执行。数据库专项另核作者两个视图的换源和偏移记录，换源 `result.json` 的两份 SHA-256 同为 `b3f12ced…`，偏移见证同为 `06fc3291…`。真实 Rust 消费端仍待 D3c/E10/D3d/E11 验证。

**非阻断 LOW**：卡片 `A9d.md:18` 的“成功断言只可用于成功下载”略去了合法热缓存命中。`A9d.md:145` 及专项记录已明确允许复用正确、可读的缓存并零上游请求。后续可将总表改为“冷缓存取图成功或命中已验证的对应图片”。这个措辞不影响 R-049 的实际拒绝裁决或本轮签署。

### 6.2 新增封面与原矩阵的独立抽验

主评在工作目录 `$V=/Volumes/STU/Code/mediatree-targets/rv-a9d-r2.qGHbUv` 生成自有固定颜色 PNG/JPEG 和临时 SQLite 库。冻结 FastAPI 路由通过 `TestClient` 真正接收 JSON、空输入和 multipart；`download_and_compress_cover` 与缓存 GET 使用冻结实现，网络取图替换为可记录调用次数的本机输入。正确分派、失败回馈与保行是模型；探针中的 `502` 只是构造的错误样例。

| 独立输入 | 冻结行为或独立模型验证 | A10 生产 CLI 观察（两个视图相同） |
|---|---|---|
| 同一张 PNG，以 `a.png` / `renamed.data` 上传 | 冻结 HTTP 均 200，恰回 `ok`、`cover_local=e55b3051c2ba0a73`，DB 对应键相同、`cover_remote` 均 SQL NULL，GET 可解码。此键取自文件字节，与 URL 键 `797d8587ed2fb120` 不同。 | 对照 POST 与随后的 GET 均 `pass`、0 豁免。 |
| 空输入；JSON 正文带有效图片地址 | 冻结 HTTP 均 400 `No cover source provided`，未取图、原行保留。正确 JSON 分派模型回 200、命中正文 URL、GET 返回红色图片。 | 旧 400 与正确新 200 对比退出 1；不能凭 049 放行。 |
| 受控取图失败、或 200 内容不可解码 | 冻结下载函数返回 `None`；正确失败模型保留历史 `updated_at`、两列及旧文件摘要，原键仍 GET 200。 | 两侧均保全并报相同错误时通过；与假成功对比退出 1。两侧都假成功且新键 GET 都为 404 时，A10 仍可通过。 |
| 热缓存实际为红图，或同键、同尺寸的蓝图 | 两者均零上游调用。预设红色样本读回像素 `(210,28,27)`，错误蓝图为 `(21,40,230)`；像素判据仅用于这组输入。 | 只右侧换错误蓝图时 POST 相同、GET 检出差异；双方同为错误蓝图则通过。 |
| `cover_remote` 错写为 POST API 路径 | 与独立见证里的正文图片地址不同；正确键和可读图片不能替代 URL 断言。 | 只右侧错时 HTTP 和 DB 均拒绝；双方都错时仍可通过。 |

每视图独立抽验新增封面矩阵中的 13 组关键情景，整体 9 通过、4 拒绝、0 豁免。另以首评的 36 个定向用例覆盖原 64 例中的关键正反例及六列清理：HTTP 12 失败，另有 19 例 HTTP 通过但 DB 失败；整体 5 通过、31 拒绝、0 豁免。两份视图各自重编真实 release CLI，按案核对 `entries[].verdict`、`matched_rules`、表列和退出码，两组矩阵均跨视图一致。这些独立观察中的 `pass` 包含“两侧同错”的控制例。

```text
# 两份视图各自的参考读取器
Verdict(verdict='fail', rule='R-049', diff='DIFF-049', reason='R-049 does not grant a waiver (do-not-waive)')
# 两份真实 CLI 对冻结 JSON 与正确修复均拒绝（原 36 例中的原文）
status at response.status: left=400 right=200 (case 081-valid-049) — refused: R-001 is scoped to ["playback.stream"], not to artwork.movie_cover; R-048 is scoped to ["subtitles.fonts.serve.get", "subtitles.fonts.serve.head"], not to artwork.movie_cover
```

作者证据包的 SHA-256 为 `f67f1bccef9ba2ac6fe56ed51b2ec0c7420a6d2d4708b2305ad43e8c02b8c9d5`。主评读档核对作者每套 64 例（整体 38 拒绝，0 豁免）和每套 26 例（整体 7 拒绝，0 匹配；12 个右侧违规结果仍整体通过）。去除视图指纹后，两套同组矩阵逐项相等；52 份新增封面 `report.json` 的 HTTP 裁决、规则 SHA、整体返回值和豁免数也与各自矩阵一致。这两组完整计数引用作者，独立执行的 36/13 不冒充作者的 64/26 全量再现。Rust 专项同时核实 Python/Rust 读取器拒绝 049 的分支，指出同一错误仍可能获得普通 `pass`。

### 6.3 原验收、工作区闸门与集成限制

临时视图从受审 `2d00d9b` 导出。A9c 采用仍独立保留的签署 `4d0a22d`，以共同祖先 `a47109a` 核验每条规则、登记行、已知缺口及路由索引；实际生成表与校验器分别从各视图运行。与 `1a97ec0` 相比，只改 R-049/073/077、对应登记行及 A9d-G1，其他规则对象、顶层策略和 DB 导出不变。仓库新增返修仅三份授权文件，`git diff --check 894b96f 2d00d9b` 退出 0。

| 亲测命令 / 范围 | A9d 独立版 | A9c + A9d 临时视图 |
|---|---|---|
| `python3.11 -IB tools/golden/validate_diff_rules.py`，另跑 `--self-test`、`--coverage` | 87 项、23 待批、2 warning、0 error；8/8、18/18 | 90 项、0 待批、1 warning、0 error；8/8、18/18 |
| `python3.11 -IB tools/golden/validate_routes.py`；路线生成器连续运行两次 | 103 decorators / 101 handlers；与本提交生成表逐字相同 | 103/101；两次生成逐字相同 |
| `cargo test --offline --locked -p contracts --test routes_parity`、`cargo fmt -p contracts -- --check` | 6/6；格式通过 | 6/6；格式通过 |
| 072…087 自身路由、其他路由与无 route_id（67 对有差异 / 无差异调用） | 全部 `fail / pass` | 全部 `fail / pass` |

真实规则 SHA-256 为 `69a9104d6f396986fec8dd511ac5a7f3910f0d81688562d173b99958438e8381`（独立）和 `9fe4e021563ba627c16f7742e038fe3539df1d0ea76912997d379f4365443fd6`（主评按对象构造的叠加）。额外 warning 为独立版既有 R-023；两份均有 R-003 的登记告警。冻结 B3c 的 8 个数据集另在 OS 禁网环境中用仓库录制器亲测，`31 cases, {'hit_count': 25, 'miss_count': 0}`，八份输出逐字节相同、12 段原文匹配。

标准 `rust/tools/contract-harness/scripts/selftest.sh --skip-build` 在两种视图各跑九轮，各轮 250 个请求。两次脚本均退出 0，七种预设 HTTP 注入均被检出，所有轮次均 `waived=0`。两版 DB 注入均为 `requests=250 fail=2 db_differences=6`，直通均为 `requests=250 fail=0 waived=0 unregistered=0`、DB 零差异、7,513 个累计比较行。

**额外原始观察**：独立版 `phase-string` 出现 3 个失败，叠加版 2 个；主评额外检查的“九轮逐轮统计全部相同”断言未通过。两边均检出 `/api/auth/status` 的两次预设修改。仅独立版该轮的 `backup.create.core.normal` 另有 `response.headers.content-disposition` 差异：左 `mediatree_backup_20261127_211205.db`，右 `mediatree_backup_20261127_211204.db`。报告原因为 `R-002 declares no requirement the harness can check`，没有匹配 049/073/077 或产生豁免。两份无注入直通报告均为零差异；保留该观测，不以重跑覆盖。

受审原树从 `rust/` 执行 ADR-016 离线工作区闸门，各一次，均退出 0。`cargo fmt --all --check` 无输出，`cargo clippy --locked --offline --workspace --all-targets -- -D warnings` 通过，`cargo test --locked --offline --workspace --no-fail-fast` 为 **1393 通过、0 失败、1 忽略**，`cargo deny --offline check bans licenses sources` 输出 `bans ok, licenses ok, sources ok`，`cargo xtask check-all` 输出 `all 6 checks passed`。依赖检查采用 ADR-016 的离线三项，未在线更新公告库。

**A9c 合并条件另列。** 签署 `4d0a22d` 的非豁免 `the_exit_watcher_reports_a_killed_child_and_the_backoff_restarts_it`（`wiring.rs:311:58: new pid`）继续阻断 A9c。ADR-016 只豁免指定的 `supervision` 单例。已核受审树与 A9c 签署树的 `rust/services/host` 对象均为 `d8cfbbbc7a348420fbf6664723596bccf7b13176`；本轮的正常闸门运行一次，不以反复转绿清除旧证据。临时叠加仅证明两套约束可以同时载入。正式集成须在实际基线执行当时的闸门，产品消费者的实现与操作顺序 CCR 仍待对应车道。
