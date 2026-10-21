# contract-harness

由任务卡 **A10** 实现。08-verification.md 第 2 节的契约对比工具：把 `fixtures/http-corpus/`
录制的 250 条请求按 `seq` 回放到两个 base URL，归一化后按 `contracts/diff-rules.yaml`
放行，对比两侧数据库导出，产出 JSON（供 CI）与 HTML（供人看）报告。

```text
contract-harness run \
  --left  http://127.0.0.1:27581 \
  --right http://127.0.0.1:27582 \
  --corpus fixtures/http-corpus/ \
  --rules contracts/diff-rules.yaml \
  --db-left data-a/browser.db --db-right data-b/browser.db \
  --left-data-dir data-a --right-data-dir data-b \
  --report out/harness/
```

退出码：`0` 通过｜`1` 存在差异（CI 门槛）｜`2` 工具无法运行（参数、规则文件、目录）。
`1` 与 `2` 分开是刻意的：「实现有差异」和「harness 自己坏了」需要不同的反应。

## 0. 本 crate 不在 `rust/` workspace 里

`rust/Cargo.toml` 的 `members` 由 C1 拥有，A10 无权修改。所以本 crate 在
`rust/tools/contract-harness/Cargo.toml` 里声明了 `[workspace]`，是**只含自己的独立
workspace**：

```bash
cd rust/tools/contract-harness
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

代价是两件事，都在评审时说明：

- `cargo xtask check-owners` 会报 `a Cargo.toml exists here but the crate is not in
  [workspace] members`。这是**预期**的：C1 的注释里 `tools/contract-harness` 已被列为
  计划成员，把这一行取消注释即可，但那是 C1 的文件。
- `cargo clippy --workspace` 不会覆盖本 crate，所以上面三条要单独跑（CI 里见 G4）。

## 1. 一次对比里发生了什么

```
load rules ──> load corpus ──> for each case in seq order:
                                 send left, send right
                                 save_body_to（A6 的自产自销）
                                 normalize (rules layer, then corpus layer)
                                 compare
                                 waive
                                 snapshot both databases（写请求边界）
                              compare databases（每个快照 + 最终状态）
                              write report.json / report.html
```

四个阶段严格按 `pipeline.stages` 的顺序，而且**归一化不能代替比较**：归一化只改写
被规则点名的字段，比较阶段照旧递归比较整份文档；放行只能作用在「比较已判定为差异」
的对象上，并且必须命中一个已批准的 DIFF 且满足它的 `require`。

### 1.1 归一化（两层，分别计数）

| 层 | 来源 | 本机实测触发 |
|---|---|---|
| rules | `contracts/diff-rules.yaml` 的 `normalization` | 22 次 |
| corpus | A6 每条记录的 `volatile` / `unordered` / `environment_dependent` | 23 次 |

rules 层：

- `timestamps.http_paths` —— 按字段路径把时间戳换成相对标记（算法与
  `tools/golden/build_golden_db.py:_rel_token` 完全一致，含 Python 的 floor 除/取模语义）。
  **超出 `window_days` 的值不归一化**，所以 `movies.created_at = '2020-01-01 00:00:00'`
  仍然逐字比较（这是 UTC 行为的金标证据）。
- `timestamps.http_by_key` —— 同一批时间键在未列出的信封里兜底。
- `identifiers.paths` —— token 只比格式（`auth:` / `media:` / `download:` 的
  `<epoch>:<nonce>:<hex>` 形状），`expires_at` 只比窗口。
- `timestamps.text_paths` —— 日志行内嵌的墙钟时间（A9-G5 补的）。
- `timestamps.header_paths` —— 备份文件名里的时间戳。注意这里的 `pattern`
  （`mediatree_full_<ts>.tar.gz`）是**模板不是正则**，见第 4 节 A10-G2。
- `nondeterministic_choice` —— `random.choice` 挑的封面只要求取值来自候选集合。
- `unordered` —— `ORDER BY RANDOM()` 的接口按自然键排序后再比（集合语义）。

corpus 层：A6 声明的 `volatile` 值（token、临时文件名、日志尾、二进制摘要）、
`unordered`、`environment_dependent`（只比结构，但保留 int/float 区别）。

**没有任何归一化参与、逐字节相同**的用例单独统计在报告里（本机 219 / 250）。
报告把两层分列，评审者能看出「零差异」有多少靠归一化、多少是真的一样。

### 1.2 比较

- 状态码必须完全相同。
- JSON 递归比较，**区分 `int` 与 `float`**（`1` vs `1.0` 是差异）、**区分 `null` 与缺省
  字段**（两个方向都报）。
- 数组按下标；对象键顺序无关。
- 字节流比长度再比 sha256（A6 只存摘要，这是可得的最强比较）。
- 不抽样、不按比例、不打相似度分（`policy.percent_tolerance: forbidden`）。

### 1.3 放行

`rules.rs:verdict_for` 是 `harness_api.decisions` 的九条分支，逐条对应 Python 参考读取器
`tools/golden/validate_diff_rules.py:Ruleset.verdict_for`。任何一条不成立都是 `fail`。
`waive.rs` 再加一层：规则声明的 `require` 必须**在右侧成立**，否则拒绝。所以
R-048（空字体名 500→404）只有右侧真的返回 404 才放行；右侧仍是 500 会失败。

13 条 `pending` 的 DIFF 是 `refuse-pass`，一律不放行。8 条 `do-not-waive` 不授予放行。

### 1.4 数据库导出比较

- 按**自然键**对齐，不按 `id`：`movies` 用 `path`、`user_data` 用 `(user_id, item_path)`
  （`item_id` 映射成 `movies.path`，映射不上的行两侧都必须报同一个 orphan）、`tags` 用
  `(movie_path, tag)`、`categories.movie_ids` 导出成排序后的 path 列表、其余用主键。
- `sqlite_sequence` 当数据比（AUTOINCREMENT 计数器，G6 往返要用）。
- **在每一个写请求边界取一次快照**，不是只在结束时比一次。原因：语料自己包含
  `POST /api/library/clear` 与 `POST /api/folder/delete`，回放结束时表是空的；只在最后
  比等于什么都没比。本机实测 113 个快照、7443 行、159715 个单元格，有数据的表 11 张。
- 快照用 `VACUUM INTO`（SQLite 自己的序列化），不是文件拷贝：服务跑在 WAL 模式，
  直接拷 `browser.db` 会漏掉 WAL 里的新写入（实测漏过一次，导致注入用例漏检）。

### 1.5 报告

`report.json` 字段按 `report.json.fields`：`run` / `summary` / `entries` /
`database` / `normalization` / `notes`。`report.html` 额外把**已放行**与**失败**分表列出，
每条差异带请求、左右响应、命中规则与 DIFF 编号——`policy.waived_difference_still_reported`
要求放行也必须被看见。

## 2. 另外两个子命令

### `bootstrap`

生成一侧启动所需的数据目录，逐项对齐 A6 的 `prepare_data_dir()`：`browser.db` 副本、
`backups/corpus-restore.db`、`covers/4bcf61ea241051a2.jpg`、按
`md5("continue:"+path+":"+mtime_ns+":"+size)[:16]` 预置的续播截图、两个假字体、可回滚的
`releases/1.1.00`、以及**不含管理员**的 `config.json`（语料第一条写请求就是
`POST /api/auth/setup`）。

它打印的是**解析后**的路径（macOS 的 `/tmp` → `/private/tmp`），必须用这个路径启动服务：
`/api/restore` 会拿 `Path.resolve()` 结果比 `is_relative_to(data_dir)`，两种拼写不等价。

### `selftest`

证明 harness 不是空转。每一类注入一次实验，全部要求「被检测并拒绝」：

```bash
rust/tools/contract-harness/scripts/selftest.sh --report /tmp/a10-selftest
```

单独跑一条：

```bash
contract-harness selftest --left ... --right ... --only "类型：int" ...
contract-harness selftest --left ... --right ... --database ...
contract-harness selftest --left ... --right ... --baseline ...
```

注入通过一个**真实的 HTTP 代理**施加（`inject.rs`），不是改内存里的对象：注入的字节走
和正常响应完全相同的路径（ureq 解析、UTF-8 解码、JSON 解析、归一化、比较），所以解码
层的 bug 藏不住差异。

脚本必须**每轮重启一对新服务**：语料最后一条 `updater.rollback.success` 会让服务
`os._exit(0)`（A6 照实录的），同一对服务跑第二轮时所有请求都会变成「连不上」。

## 3. 已知边界

- `updater.perform` 没有正常样本（A6 §5.1），本工具照语料比它的三条失败分支。
- `artwork.thumbnail` / `artwork.continue_cover` / `backup.restore_upload` 的「正常」结果
  本身可能就是 404 或空结果，属正常，不作失败。
- 有一条传输层断开样本（`playback.stream.range-inverted`）。**两侧都断开不等于通过**：
  默认判失败（否则一个配置错误的运行会让 250/250 全部「通过」）。只有语料自己记录成
  `status: null` 的用例，两侧都断开才算正确复现。
- 基线漂移检查：左侧就是录制语料的那个 Python，它的状态码与 `Content-Type` 仍应与录制
  一致；不一致时报告会列出来。

## 4. 发现的契约缺口（需要拍板）

| 编号 | 内容 | 谁要处理 |
|---|---|---|
| A10-G1 | `normalization.nondeterministic_choice.choices[].candidates` 只写了 `$.tree[*].children[*].cover`，但它的 `evidence` 引用的是 `[c.random_cover or c.cover for c in children]`。按 `candidates` 字面实现会拒绝证据行本身描述的值。本工具额外接受 `children[*].random_cover`（有回归测试），建议 A9 把 `candidates` 补成两项 | 契约负责人 |
| A10-G2 | `normalization.timestamps.header_paths[].pattern` 是**模板**（`mediatree_full_<ts>.tar.gz`），不是正则。按正则编译永远不匹配，规则等于没写。本工具按模板实现（`<name>` 匹配一个非空白 token，只替换该 token），建议 A9 在规则里加一行 `pattern_kind: template` 让语义显式 | 契约负责人 |
| A10-G3 | `backup.restore_upload.corrupts-database`（F-06）的结果取决于上一次恢复遗留在 `-wal` 里的页，任何回放都无法逐字节复现；A6 没有把它标成 `environment_dependent`。本工具把它列为「已知状态依赖」并在报告里点名，不计为配置漂移 | A6 / 契约负责人 |
| A10-G4 | `db_export.scraper_plugins.note` 说 `installed_path` 不同就是未登记差异，但两侧**必须**各用一份数据目录才能跑，所以该列必然不同。本工具把本侧 data 目录前缀替换成 `<data_dir>`（前缀之外仍然逐字比），建议 A9 把这个归一化写进 `db_export` | 契约负责人 |
| A10-G5 | 语料里 `backup.restore.normal` 的请求体是**已替换**的绝对路径（`/private/var/.../a6-corpus-data-xxxx/backups/...`），不是 A6 README 说的 `${DATA_DIR}` 占位符。本工具会把落在这类 data 子目录下的绝对路径重根到本侧数据目录（仅当目标存在），并在 `Case.save_body_to` 里从 note 恢复 A6 没有落盘的 `save_body_to` | A6 |
| A10-G6 | 响应里内嵌自身 origin 的接口（`/api/external-play/*.m3u`）在两个端口上必然不同。本工具按「每侧只替换自己的 origin」处理（换成 `<self>`），所以跨 origin 泄漏仍然失败。建议回写 08 §2 的归一化清单 | 总协调 |
| A10-G7 | 08 §2 没有写「两侧都断开」怎么判。本工具按「默认失败、语料声明为断开的除外」处理（见第 3 节）。建议写进 08 §2，否则下一个人很可能把「都断开」当成「都一样」 | 总协调 |

## 5. 模块

| 文件 | 职责 |
|---|---|
| `yaml.rs` | `diff-rules.yaml` 所用 YAML 子集的解析器（与 `tools/golden/yaml_subset.py` 同一套语法；重复键是错误） |
| `rules.rs` | 规则 + `09-diff-registry.md` 读取，九条判定分支 |
| `corpus.rs` | 语料加载（拒绝 `seq` 不连续）、`${DATA_DIR}` 替换、`save_body_to` 恢复 |
| `jsonpath.rs` | 规则文件用到的 JSONPath 子集（`$`、`.a`、`[*]`） |
| `timeutil.rs` | 时间戳解析、相对标记（含 Python floor 语义）、civil/epoch 互转 |
| `normalize.rs` | 两层归一化，并逐条记录命中的路径 |
| `compare.rs` | 结构比较（int/float、null/缺省、数组、字节摘要） |
| `waive.rs` | `require` 求值（Range 矩阵、`Content-Range`、`subset-by-key`）、放行判定 |
| `dbexport.rs` | 12 张表的对齐、导出、`VACUUM INTO` 快照、逐列比较 |
| `report.rs` | JSON + HTML 报告（所有动态值都转义） |
| `run.rs` | 编排：回放、归一化、比较、放行、快照、报告 |
| `bootstrap.rs` | 数据目录引导（对齐 A6 的 `prepare_data_dir()`） |
| `inject.rs` | 注入代理（七类 HTTP 注入） |
| `cli.rs` | 参数解析、三个子命令、退出码 |

## 6. 复现一次完整验收

```bash
cd rust/tools/contract-harness && cargo build --release
cd ../../..                                   # 仓库根

BIN=rust/tools/contract-harness/target/release/contract-harness
WORK=/tmp/a10-demo && rm -rf "$WORK" && mkdir -p "$WORK"
$BIN bootstrap --data-dir "$WORK/data-a"
$BIN bootstrap --data-dir "$WORK/data-b"

S=rust/tools/contract-harness/scripts/start-python-side.sh
"$S" --data-dir "$WORK/data-a" --port 27581 --log "$WORK/left.log" &
"$S" --data-dir "$WORK/data-b" --port 27582 --log "$WORK/right.log" &
sleep 12

$BIN run --left http://127.0.0.1:27581 --right http://127.0.0.1:27582 \
  --left-data-dir "$WORK/data-a" --right-data-dir "$WORK/data-b" \
  --db-left "$WORK/data-a/browser.db" --db-right "$WORK/data-b/browser.db" \
  --report "$WORK/report"
echo "exit=$?"        # 期望 0

pkill -f http_corpus_server.py

rust/tools/contract-harness/scripts/selftest.sh --skip-build --report "$WORK/selftest"
```

`start-python-side.sh` 固定 A6 录制时的启动环境（`MT_NET_OFFLINE=1`、`TZ=UTC`、
`MEDIA_ROOT=fixtures`、清空 `AUTH_*` / `MEDIATREE_*`），两侧必须一致，否则比较量到的是
环境差异。
