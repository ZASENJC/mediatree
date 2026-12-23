# A9d · 元数据与封面操作的比较契约

> 状态：首评三项已返修，待同一评审者复核。分支 `rr/A-A9d-adr019`，起点 `rust-refactor@894b96f`，冻结 Python `7975fff`。本卡交付登记表、机器规则、路由引用及验收证据。产品实现归 D3c/D3d、E10/E11。

## 0. 决策与验收边界

[ADR-019](../../00-decisions.md#adr-019-单片季海报和元数据清理2026-11-28用户批准) 与[产品决策单](../_orchestrator/DECISIONS-B3.md)批准了 15 项取舍。16 个编号中，072 是按影片 ID 操作的唯一主决议，087 只从 B3c 的两个入口反查 072。B3b/B3c 的原始行、响应和录带继续提供冻结对照。[字段合并规格](../../specs/metadata-merge.md) · [手动操作规格](../../specs/metadata-manual.md)

| DIFF | 批准条件 | 验收时须同时成立的对照 |
|---|---|---|
| 072 / 087 | 自动重刮、手动按 ID 或关键词选片，只写选中普通影片 | 自动成功只数选中行，手动响应结构如旧。其他片的演员、剧集、待审和最终封面保旧；文件夹入口仍处理目录。087 单独不能放行。 |
| 073 / 085 | 选择字面目录与后代 | 073 包括写目标，以及 M5 对同一字面父目录的直接兄弟季枚举、较早兄弟子树的已匹配行计数和 TMDB 季号读取。核对最终集号和提供偏移的路径。085 管手动目录计数、代表项、传播目标与显式换图。 |
| 074 / 084 | 一季的海报只在目标季生效。无目标时先提示 | 074 查两种封面列和原始写入时间，包括兄弟季及空季。单片操作再限 072。084 查应用候选、换封面、换背景三个入口的反馈，以及数据库原值与无引用文件。 |
| 075 | 首个子目录仅复制实际提供的投影 | 13 个可复制库列列于 R-075 `copy_columns`。输入 `source` 是 `scraper_source` 的回退。用已有非空旧值核对未提供列；`cast`、`crew` 各编码一次，比较原始 TEXT 和读取后的类型。 |
| 076 | 显式清理和切 `none` 两个入口 | 同库普通片额外清空 `genre`、`keywords`、`studios`、`tagline`、`status`、`content_rating`。六列以外按冻结后态和另行批准的 062 验收。特殊集、其他库、观看记录、标签及缓存逐表核对。 |
| 077 | 逐行确认旧来源和新来源不同 | 只清旧源对应的专用 ID；新源与通用 ID 按输入合并。旧源专用 URL 可以清除，也可以作为历史原文保留；两者都必须使详情/UI 识别、可用链接和上游取图脱离旧目标。同源和未确认换源沿用原行为，第三源 ID、目录名显式 ID 回退及其他影片保持有效。 |
| 078 / 079 | 待审片重新精确命中，或无法确定待写影片所属库 | 前者仅将该片两列置 `0,NULL`，回读队列核对该片和其他待审项。后者先拒绝并提示，查原始行、文件、租约、事件与后继写入。库归属和 `folder_levels` 分开验证。 |
| 080 / 081 | 文件夹或单片 URL 下载失败保旧图并报错；单片 URL 成功使用裸键 | 失败涵盖原图两列、原始时间和旧缓存。成功核对响应、所选行、按 URL 派生的键及缓存 GET 字节。049 管 JSON 入口；成功断言适用于冷缓存下载成功，或命中已核验、可读取且与所选 URL 对应的图片。multipart 继续按原规则。 |
| 082 / 083 | 文件夹应用的空 ID 返回缺参错误；手动目录和应用入口接受第 0 季 | null、缺键、空串均为 400 `folder and source_id required`；数字 0、其他合法整数仍按原路径处理。第 0 季核对真实调用、普通有集号行、无集号行与特殊集；单片本已支持，作为严格对照。 |
| 086 | 直接与递归重刮分别统计目标及实际成功写入的影片 | 去重计数，已成功但新旧值相同的写入仍计成功，失败目录和重复传播不能虚增；两个数字需独立关联提交结果。 |

## 1. 变更范围

登记前 072…087 的 16 个 `registry_status` 都为 `pending`；按 ADR-019 断言全部获批时，测试失败。登记后 16 个编号均为 `approved`。参考读取器仅凭编号、状态与路由即可初步裁决，真实 A10 的 HTTP 候选与要求另由 `compare.rs`、`waive.rs` 实现，不能证明本卡的输入条件和操作后态。故这批规则均为 `not_applicable / do-not-waive`，产品验收条件写入各条 `verify`。`primary_diff: DIFF-072` 标明 087 的引用关系。`A9d-G1` 列出比较器缺口与下游归属。

15 条路由的 `diffs` 新增 34 对索引；073 是写入层的目录选择规则。只修改相应路由的 `diffs`，103 条 Rust 路由用既有生成器同步。未添加全局忽略、列白名单或数值容差。写入与消费端、公共错误信封、冻结金标均按原卡归属。

## 2. 验收证据

### 2.1 两套输入和路由一致性

在当前分支运行下列命令，`MT_NET_OFFLINE=1`、`CARGO_NET_OFFLINE=true`、`PATH="$HOME/.cargo/bin:$PATH"`。工作树位于 `/Volumes/STU`，起步可用 109 GiB。

```bash
python3.11 -IB tools/golden/validate_diff_rules.py
python3.11 -IB tools/golden/validate_diff_rules.py --coverage
python3.11 -IB tools/golden/validate_diff_rules.py --self-test
python3.11 -IB tools/golden/validate_routes.py
python3.11 -IB rust/crates/contracts/tools/generate_routes.py
cargo test --offline --locked --manifest-path rust/Cargo.toml -p contracts --test routes_parity
cargo fmt --manifest-path rust/Cargo.toml -p contracts -- --check
```

| 输入 | 默认 / 覆盖 / 自测 | 读取器 / 负测 | 路由与 Rust 一致性 |
|---|---|---|---|
| A9d 单独，集成基线 `894b96f` | 三次均 `87 DIFF rules, 2 warning(s), 0 error(s)` | `8/8 passed`，`18/18 caught`。该输入仍有 23 条 A9c 待批记录 | `103 decorators / 101 handlers`，`6 passed; 0 failed`；格式检查通过 |
| 文件级合成已签署 A9c `4d0a22d`（含作者 `1ca36c4`）和本卡 | 三次均 `90 DIFF rules, 1 warning(s), 0 error(s)` | `8/8 passed`，`18/18 caught`。真实待批为零，自测使用 A9c 的合成样本 | 同为 103/101，重新生成后真实 `routes_parity` 6/6 |

两套输入都报告尚未出现在路由表的 `gateway.download_token`（A9-G4）。仅 A9d 单独运行还报告待批准 R-023 原有的 `max_abs_delta`。逐条将 16 个编号交给参考读取器，覆盖自身路由、其他路由及无 route_id 三种情况：已观察到差异均 `fail`，无差异均 `pass`。

**合成方法。** 在忽略目录按 `DIFF` 和 `R-` 编号取两个分支相对 `894b96f` 的独立决定；`known_gaps` 按 ID 核对，路由按 route ID 取 `diffs` 并集，每行所有其他字段要求相等。先逐对象验证所有规则和非规则顶层段，再以签署版校验器实际读取合成文件。在同一目录导出 `894b96f` 的 Rust 源码、重新生成路由并编译 `routes_parity`。`catalog.detail` 同时保留 018/023/027/029/060/061/077。合成视图不创建提交或移动 Git 引用；正式集成仍需重跑两种校验。

### 2.2 冻结入口与局部后态模型

- B3c 选取 `recursive_failure`、`folder_rescrape`、`season_zero`、`empty_folder`、`search_apply`、`folder_cover`、`direct_movie_cover`、`movie_manual`，使用系统禁网和原 ASGI 录制器重跑。31 个样本，录带命中 25、未命中 0。8 份数据文件与签入金标逐字节相同，12 段展开原文一致。`direct_movie_cover` 是直接调用冻结处理函数，其成功路径与冻结 HTTP JSON 入口分别核对。
- 083 另用三个独立目录，各新增一条普通 `S00E01.mkv` 和一条特殊 `S00E02.mkv`，保留原来的 `Bonus.mkv`。冻结单片路由查第 0 季，落库 `(0,1,"第 1 集")`；两个目录路由均回 200 且跳过季查询、集号仍为 NULL。对这两个目录分别显式调用冻结的 `match_episodes_in_folder`，各写入一条，结果同单片；特殊集全行和无集号行的集号保原值。录带命中 5 次，未录的逐集详情、剧照各 3 次；只验证了季录带支持的逐集字段。
- 072/073/074/075/078/079/085/086 的数据层样本使用金标原始操作及逐 path 变化，构造 12 组正确结果与 46 组错误结果作为验收示例。举例：只取目标季的 3 条普通片，排除父层、兄弟季及相似父目录；子目录 `cast` 能解为数组，未提供的旧 `genre` 和 `episode_overview` 保留。079 使用静态旧快照与合成的拒绝轨迹。`recursive_failure` 的冻结 HTTP 计数为 3/3，却只有 A、C 成功，B 在写前失败；相同条件的批准计数为 2/3。模型用于区别正确与错误后态，Rust 消费者另需按相同输入执行。

### 2.3 076 六列和 077 旧源 ID

使用每例独立的 SQLite 副本。076 直接调用冻结的显式清理和设置 `none` 路由函数。077 实际调用 `_apply_scraped_data`，按 B3b `fields.json` 比对全部 7 步。独立断言在 Python 后态上逐目标、逐列构造批准后态，和试验模型逐表、逐行、逐单元格核对。

| 验收 | 实测正例 | 注入并拒绝 |
|---|---|---|
| 两条清理入口 | 每次检查 12 表、33 部影片、每部 50 列，含普通影片、特殊集、另一个库和旁表。冻结行为每次保留 6 部目标普通影片的全部 36 个扩展值；模型每次恰好多清这 36 个值。保存设置本身的正常写入另计 | 每个入口 64/64，共 128/128。逐列漏清、越过目标、删除标签、改变观看进度都失败 |
| 初版 077 的字段试验（历史） | 10 个输入覆盖换源、无换源及混合目录。TMDB→Bangumi 保留新 `bangumi_id='007'`、`source_id='007'`；混合目录四行中仅两行涉及旧源 ID 清理。 | 旧模型报告 144 次拒绝，其中把清旧 `javdb_url` 判错。该项已撤回，077 验收以 §4.1 的替代试验为准。 |

两次独立离线运行得同一份结果，SHA-256 为 `2169efd6051c2c1501ef20daa716d8b929b3c2e0c1c19100b288b0b206672a09`。切 `none` 样本预先清空待审两列，单独度量 076 的六列；062 仍另验。077 的原始行验证未代替 E10a 对旧链接、详情、图片请求的端到端验证。

### 2.4 真实 A10 的能力边界

使用 `894b96f` 的 release CLI（SHA-256 `89c9ecf783b4caf82bfcee6c7631fc60ec5c328fd323195386090d1846f962b6`），每组独立的左右库、回环 HTTP 和操作记录。`pass` 表示左右可观察结果相同；双方返同一错误也可能通过。按实际报告核对 HTTP、数据库和整个进程退出码。

64 个用例覆盖 072、080、081、082、083、084、086。HTTP `pass=38, fail=26, waived=0`。其中 12 例由 DB 单独阻断；进程退出 0 共 26 例，退出 1 共 38 例。62 个写请求快照与终态重复观察到 24 项不同的数据库单元格差异，共报告 48 次。

| 受控条件 | 已观察到的真实 CLI 结果 |
|---|---|
| 单片 URL 下载失败，左右都命中回环 503；正确反馈及旧图、旧行相同 | 通过。仅改新 URL、将旧键写空、改旧 `updated_at` 三个独立用例均被数据库拒绝。此处时间戳是历史值；运行窗口内仍须查原始值。 |
| 冻结 URL 函数成功假报与受控失败反馈相对、右侧假报成功 | 两种方向均失败，匹配规则为空。探针的 502 是示例，非定稿产品状态码。 |
| JSON 入口从冻结 400 变为正确成功，或错键、错误 URL、多余字段、错误 `ok`、错误状态 | 真实 CLI 均拒绝；049 未吞掉 081。两侧同返错误裸键可通过。显式请求缓存图时，等长图片内容不同会以 `bytes-digest` 失败。 |
| 两侧 HTTP、DB 相同，另改原封面字节、留下无引用文件、额外请求上游，或成功提交分别为 3 和 2 | 可通过。须另核文件摘要、上游调用、实际提交清单，不能据 A10 的零差异签署产品功能。 |

正式版与合成签署版分别运行同一组 64 例。报告同时保存 `verdict`、`waived`、退出码、数据库表列、文件差异及上游次数。

### 2.5 初版独立复核入口（提交 `1a97ec0`）

以下归档和命令复现首评所查看的历史输入。返修后的有效验收及复跑材料见 §4。

共享评审笔记中的 `A9d-ADR019-13b2bf34d527-evidence.tar.gz`（SHA-256 `4fa18f35305cddf75ce58d3ae473b9dac6f20a0ef29d96f4bd417c3dbdc5548f`）含脚本、冻结重放指纹、两套规则的门禁日志、逐字段 SQLite 见证、64 份 CLI 原始报告和两套逐例矩阵。归档内路径均相对本工作树；正式规则 SHA-256 `13b2bf34d527a4327cc029832b401ee973da2448c1a6146893155439b84186fb`，合成规则 `656fb07a6a9fd0bfdf2856deb1a5fe9afd42edfe257423ccf17c340fbbc87936`。两套矩阵除规则指纹外逐项相等。下列命令从对应提交的工作树根目录运行，先将归档的 `rust/tools/contract-harness/target/a9d-*` 放回同名忽略目录。录带用例需 Python 3.11 和已安装的后端依赖；CLI 用例只连回环服务。

```bash
export MT_NET_OFFLINE=1 CARGO_NET_OFFLINE=true TZ=UTC PATH="$HOME/.cargo/bin:$PATH"
A9D=rust/tools/contract-harness/target
A9D_PY="$HOME/.local/share/uv/python/cpython-3.11.15-macos-aarch64-none/bin/python3.11"
mkdir -p "$A9D/a9d-contract/tmp" "$A9D/a9d-fields/tmp"
export TMPDIR="$PWD/$A9D/a9d-contract/tmp"
python3.11 -IB "$A9D/a9d-contract/integrate.py"
python3.11 -IB "$A9D/a9d-contract/cases.py"
"$A9D_PY" -IB "$A9D/a9d-contract/replay.py"
"$A9D_PY" -IB "$A9D/a9d-contract/season.py"
env -i PATH=/usr/bin:/bin TZ=UTC MT_NET_OFFLINE=1 TMPDIR="$PWD/$A9D/a9d-fields/tmp" \
  /usr/bin/sandbox-exec -p '(version 1)(allow default)(deny network*)' "$A9D_PY" -IB "$A9D/a9d-fields/verify.py"
cargo build --release --offline --locked --manifest-path rust/tools/contract-harness/Cargo.toml
python3.11 -IB "$A9D/a9d-cli/verify.py"
```

## 3. 下游 CCR 与集成条件

- E10/D3c 须通过 CCR 明确 `explicit_clear` 与 `scraper_disabled` 的来源，按已定字段投影和逐行原来源实施 075/076/077。单片后继逐集、打标与封面必须绑定同一选片范围。
- E10/E11/D3c/D3d 须约定持久操作标识、原始逐行目标、写序、幂等和事件恢复。按手动选图 → 旧下载迟到 → 重投的顺序验收，包含重启和同 URL 重选。封面操作失败、零目标与缺库的公共错误信封尚待定稿，不以合成 HTTP 样本中的具体错误码替代 CCR。
- A10 后续需将 POST 正文中的图片 `url`、下载结果、所选影片原行、正确缓存裸键和能读回的图片关联到同一次操作。049 已批准 JSON/multipart 分派；目前 R-049 为 `not_applicable / do-not-waive`。通用回放可报告 HTTP/DB/显式 GET 的差异，缺少上述证据时仍按严格比较。080 负责下载失败保全，081 负责成功裸键。

## 4. 作者检查与签署

提交前对照决策单第 14 行补齐单片 URL 下载失败的保旧图及错误反馈；将单片季海报和目录背景图回读列入 074/077，并将原本支持第 0 季的单片入口仅保留为 083 的对照。提交后的独立评审由总协调安排。

### 4.1 R1-01 · 已换源影片的旧链接

首评 `4c6e38c` 指出，`1a97ec0` 的字段模型把清除旧 `javdb_url` 误判为越界，并漏验只清 `javdb_id` 后仍然可用的旧 URL。现按读取和使用结果验收。以原先非空的 Javdatabase URL 换到 TMDB 为例，三种后态均保留新 `tmdb_id=9`、`source_id="009"`，均已清旧 `javdb_id`。

| 已确认换源后的处理 | 原始 URL / 对外有效 URL | 详情演员栏 | 读详情的模拟客户端请求旧目标 | 验收 |
|---|---|---|---|---|
| 仅清专用 ID | 旧值 / 旧值 | 女优 | 1 次 | 拒绝 |
| 同时清旧 URL | NULL / 无 | 演员 | 0 次 | 接受 |
| 保留历史值，依据该行换源记录屏蔽读取 | 旧值 / 无 | 演员 | 0 次 | 接受 |

试验实际运行冻结的合并函数、详情查询、详情路由和取图处理函数，并用 React/jsdom 挂载原 `Detail.tsx`，检查演员标签、点击和展开链接。演员按钮的实际动作是站内导航；上表的外部请求是在内存传输上观察到的模拟客户端行为。两种获准后态均为模型。对照同源、来源缺失或空值、第三源 ID、通用 ID、目录名显式 ID 和其他影片。两个视图分别通过 076 原来的 128 个负例、077 的 7 步冻结金标与 10 组原始输入。077 保留 142 个 DB 负例，替换旧模型两次错误的 URL 裁决，新增 24 个同源/未确认来源的保护断言及 2 个读取与使用分离的反例。两个视图的完整结果均为 `b3f12ced03ef08bc00995a1b4daf0022c9f44dd8db4378063c2c0da64a34ef96`。

### 4.2 R1-02 · 偏移读取与最终集号

初版只查改写的路径。即使所有兄弟行原值未动，错误读取也能改变目标片。修订试验用冻结 `match_episodes_in_folder`、私有 SQLite 数据库和内存季数据，给目录查询接入仅将绑定前缀作字面匹配的测试适配器；计数、取季、剧集匹配和提交均执行冻结函数。目标为普通 `S02E01`，提供第 2 季空数据触发现有偏移分支。处理前后直接重读 SQLite，再核对候选目录、每个计数来源行、供给季号的行、待写影片以及季请求。每例均含不同库和特殊集对照。

| 可用的较早兄弟季 | 请求季号 | 实际写入目标片 | 写入数 |
|---|---|---|---:|
| 无，或只有父目录名称相似的早季 | 2 | 原值 `(NULL,NULL,NULL)` | 0 |
| 只有真实兄弟季，其中一集已匹配 | 2、1 | `(1,2,"S1E2")` | 1 |
| 真实兄弟季与相似目录并存 | 2、1 | `(1,2,"S1E2")`，相似目录对偏移贡献为零 | 1 |
| 两者并存，真实兄弟下另有已匹配的普通后代 | 2、1 | `(1,3,"S1E3")` | 1 |
| 真实兄弟有可计数行但无可用季号，相似目录有季号 | 2 | 原值 `(NULL,NULL,NULL)` | 0 |

六组试验逐一检查了库内每条非目标影片全行保旧；每组分别扰动枚举、计数行、读季来源、待写集合、上游轨迹和写后季集，36/36 个反例被拒。首评 §4 的原冻结观察与这里的字面匹配模型分开记录。D3c/E10 的实际消费者仍需验证相同的读取和落库结果。

### 4.3 R1-03 · 049 的真实比较能力

初版将 049 标为 `applicable`，参考读取器对 `DIFF-049/artwork.movie_cover` 返回 `waived`。生产 `compare.rs::candidate_diffs` 不会选出 049，`WaiveContext` 不带解析后的 JSON 正文；通用 `request.url` 以 API 服务基址和路径拼成。现在该规则和 A9d-G1 明确以正文图片 URL、可信下载结果、原行、同次写入的裸键、可读文件和对应图片为验收输入。两套参考读取器对本路由差异均返回 `fail`。冷缓存用取图结果与新文件核对；热缓存可直接复用已存在且确实对应正文 URL 的可读图片，核对原文件字节、返回值及目标行即可。合法命中允许零上游请求。multipart 保留按上传原字节派生键的行为，空输入保留原 400。

两套视图各跑 26 个封面用例。每侧记录 POST 地址、JSON 正文 `url`、冻结取图函数的实际结果、6 条影片原行及后态、响应、缓存 GET 的字节与可解码内容。冷缓存的受控上游输入包括有效 PNG、503 和返回 200 但无法解码的内容。两次合法 multipart 对照将同一 PNG 换文件名上传，冻结 HTTP 均返回内容键 `4c6aabe93e0abad8`，目标行 `cover_remote` 为 SQL NULL；同一图片的 JSON URL 键为 `a1480e12f59227cc`。JSON 修复侧使用受控模型。

| 证据 | 独立封面判据 | A10 实测 |
|---|---|---|
| 正确 URL、键、原缓存及读回图片；另设同键、相同尺寸但像素明显不同的既有 JPEG | 零上游命中两例，前者通过、后者拒绝 | 两例都通过 |
| 相同错误 URL 或无效键、缺文件、不可解码、错误图片、双方同改其他影片等 | 左右分别判定，右侧违规时拒绝 | 12 例右侧违规仍整体通过；匹配规则均为空 |
| 正确修复 JSON 分派、返回裸键、失败保留原行并报错，与冻结表现有别 | 右侧正确 | 3 例被拒绝 |

两种规则下逐例结果一致。每套 A10 整体 19 通过、7 拒绝、0 豁免。36 次 HTTP 比较中 30 次通过、6 次失败，另有 1 例由 DB 单独拒绝；独立判据接受 10 个右侧结果、拒绝 16 个。两个热缓存对照用同一受控图样验证像素内容，判据只用于这组 JPEG 样本。

### 4.4 两套契约视图复验

本轮从 `1a97ec0` 分别导出两棵源码树；一棵使用本轮独立规则，另一棵以 §2.1 的逐编号方法加入 A9c `4d0a22d` 及签署版校验器。参考读取器、路由生成器和 Rust 测试均在各自源树中运行。两边实际改动的旧规则对象只有 049、073、077，另更新 A9d-G1；其他规则、顶层策略和 DB 归一化逐对象相等。相对作者初版，路由表及生成文件字节相同。

| 本轮验收 | A9d 独立 | 加入签署版 A9c |
|---|---|---|
| 默认、覆盖、自测 | 87 条，2 条原有告警，0 错误 | 90 条，1 条原有告警，0 错误 |
| 读取器自测 / 负测 | 8/8、18/18 | 8/8、18/18 |
| 路由与生成表 | 103 decorators / 101 handlers，重复生成相同，`routes_parity` 6/6 | 103/101，重复生成相同，6/6 |
| 冻结入口与数据见证 | B3c 31 个样本，25 次录带命中，0 次缺录；第 0 季三入口、原有 12 组数据示例及 46 个反例通过 | 相同；新旧生成物分别复核 |
| 076、077、073 专项 | 076 两入口、077 详情与实际 UI、073 六组真实 SQLite 季集结果 | 077 完整报告、073 读取与写后结果逐字节相同 |
| 标准九轮回放 | 每轮 250 请求；7 组 HTTP 注入全部检出；DB 注入 `fail=2 db_differences=6`；直通 `fail=0 waived=0 unregistered=0` | 同样结果，九轮均通过 |
| 原 64 例与新增 26 例封面矩阵 | 原 64 例 HTTP 26 个失败、另有 12 个仅 DB 拒绝；新增 26 例见 §4.3。均零豁免 | 两组矩阵分别与独立版逐例一致 |

### 4.5 复跑本轮见证

共享评审笔记中的 `A9d-r1-1a5f223a7b34-evidence.tar.gz`（SHA-256 `f67f1bccef9ba2ac6fe56ed51b2ec0c7420a6d2d4708b2305ad43e8c02b8c9d5`）包含脚本、双视图门禁日志、逐例矩阵、封面专项的左右原始观察与 CLI 报告。两套规则的 SHA-256 分别为 `69a9104d6f396986fec8dd511ac5a7f3910f0d81688562d173b99958438e8381` 和 `6cd9cfdccc517cfecc512e85b815478c5b0011b01a08edf283b565ad24798a7f`。

在本卡返修提交的工作树中，将共享证据包内脚本放回原相对路径。需要原仓库的 3.11.15 后端环境和本机已安装的前端 React/jsdom 依赖；独立视图和合成视图各自编译离线 release CLI。下列变量只用于本机复跑。

```bash
export PATH="$HOME/.cargo/bin:$PATH" MT_NET_OFFLINE=1 CARGO_NET_OFFLINE=true TZ=UTC
A9D=rust/tools/contract-harness/target/a9d-r1
A9D_PY="$HOME/.local/share/uv/python/cpython-3.11.15-macos-aarch64-none/bin/python3.11"
python3.11 -IB "$A9D/gates/integrate.py"
"$A9D_PY" -IB "$A9D/link/verify.py"
for view in standalone overlay; do
  python3.11 -IB "$A9D/gates/view.py" "$view" &&
    python3.11 -IB "$A9D/gates/witness.py" "$view" &&
    python3.11 -IB "$A9D/gates/link_views.py" "$view" || exit 1
done
cargo build --locked --offline --release --manifest-path rust/tools/contract-harness/Cargo.toml
"$A9D_PY" -IB "$A9D/cover/verify.py"
"$A9D_PY" -IB "$A9D/cover/verify.py" --rules "$A9D/gates/combined/contracts/diff-rules.yaml" --registry "$A9D/gates/combined/docs/rust-refactor/09-diff-registry.md"
```

## 5. 卡外发现

A9c 作者 `1ca36c4` 与三评 `4d0a22d` 独立保留。`wiring::the_exit_watcher_reports_a_killed_child_and_the_backoff_restarts_it` 继续阻断 A9c 合并。A9d 的文件级合成验收验证契约可共存，不改变这个集成门禁。
