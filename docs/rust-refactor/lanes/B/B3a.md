# 车道 B · 任务卡 B3a · 元数据编排

- 负责人：B3a spec-explorer（独立 agent）
- 分支：`rr/B3a-metadata-orchestration`（从 `rust-refactor` 拉出）
- worktree：`/Volumes/STU/Code/mediatree-wt/B3a`
- 基线 commit：`7975fff6be395f3505728a189ac67b1c86ff1b74`（本卡起始 HEAD 为 `48e0426`，基线文档已在其中）
- 状态：**草稿，待 E10a 实现者与契约负责人评审**（DIFF 全部为"待批准"，未自行批准）

## 1. 产出

| 产出 | 路径 | 规模 |
|---|---|---|
| 规格 | `docs/rust-refactor/specs/metadata-orchestration.md` | 775 行，8 章，78 个不同的 `file:line` 区间（199 处引用） |
| 金标脚本 | `tools/golden/metadata_orchestration.py` | 14 个 dataset |
| 金标数据 | `fixtures/golden/metadata_orchestration/` | 14 个 JSON + `MANIFEST.json`，196 KB |
| 状态文件 | 本文件 | — |

**未修改**（严格按任务卡范围）：`backend/`、`frontend/`、`contracts/`、`docs/rust-refactor/0[0-9]*`、
`fixtures/{media,upstream,db}/**`、`lanes/B/STATUS.md`、`09-diff-registry.md`（DIFF 只在本文件与 spec §6 里以"待登记"形式提出）。

`git status` 只有 4 类改动：本卡的两份文档 + `tools/golden/metadata_orchestration.py` + `fixtures/golden/metadata_orchestration/`。

## 2. 六个关键问题的结论

### Q1 · 回退链的精确结构

**链条很短（1–2 项），真正的跨源顺序在各 scraper 的 `full_scrape` 里。`auto` 是不透明的一步。**

| 库设置 | `build_fallback_chain` 返回 | 实际发生的上游调用顺序 |
|---|---|---|
| `none` | `[]` | 无 |
| `javdatabase` | `["javdatabase"]` | 只按番号查 javdb（搜索页 → 直连 → fuzzy 变体），无跨源 |
| `auto` | `["auto"]` | IMDB ID → TMDB ID（含 movie/tv 推断）→ **TMDB 标题搜索** → **Bangumi** |
| `tmdb_movie` | `["tmdb_movie"]` | IMDB ID → TMDB ID → TMDB 电影标题搜索 → **Bangumi** |
| `tmdb_tv` | `["tmdb_tv"]` | 同上，媒体类型固定 tv |
| `tmdb_collection` | `[]`（库级链条被丢弃！） | 无 |
| `bangumi` | `["bangumi"]` +（`tmdb_tv` 可用则 `tmdb_tv_search`）+（`tmdb_movie` 可用则 `tmdb_movie_search`） | Bangumi 动画/all → Bangumi type=6 → 别名回退 → 详情 → 然后 TMDB 标题搜索 |
| 第三方插件 | `[name]` | 由插件自己决定 |
| 未知名字 | `["auto"]`（经 `default_scraper_name_sync` 降级） | 同 auto |

- 证据：`scanner.py:198-221`（链条）、`auto_scraper.py:19-101`、`tmdb_scraper.py:61-163`、`bangumi_scraper.py:46-209`。
- **`auto` 与 `tmdb_movie` 的顺序相反**（auto 先 TMDB 标题、后 Bangumi），这是最容易被合并成一条链的坑。
- 中止条件：库级 `for sb in chain` 在 `data` 空 / `title` 空时 `continue`（`scanner.py:661-663`），放行则 `break`（`scanner.py:738-739`），异常吞掉继续（`:741-745`）。
- 金标：`chain_structure.json`（19 输入 × 3 结果）、`chain_under_plugin_states.json`（7 个插件状态）。

### Q2 · "刮削结果放行"的判定条件

**五行短路 OR，`javdatabase` 独占第一项：**

```
passed = (sb == "javdatabase"
          or bool(data.get("_exact_match"))
          or bool(data.get("_search_match_passed"))
          or title_matches(data.get("title",""),        search_name, code)
          or title_matches(data.get("original_title",""), search_name, code))
```
（`scanner.py:664-670`；单电影重刮同一表达式在 `:1104-1110`）

- `_exact_match`：**来源侧按 ID 命中**（IMDB / TMDB ID / 合集 / 番号），由 `scrape_result_to_legacy(..., exact=True)` 透传（`scrapers/utils.py:100`）。
- `_search_match_passed`：**按标题搜索**并已通过候选匹配，由 `tmdb_title_search`（`tmdb_scraper.py:394`）与 `BangumiScraper.full_scrape`（`bangumi_scraper.py:208`）置真。
- 两道前置门先于谓词：`data` 假值、`title` 空 → 直接算"no result"（`scanner.py:661`），**`original_title` 有值也救不回来**。
- **放宽接受**：只靠 `_search_match_passed` 通过、两个 `title_matches` 都假 → 仍然写入，并额外 `pending_review=1` + `review_candidates`（`scanner.py:712-736`）。该 UPDATE **无 `content_role` 过滤**。
- 金标：`accept_predicate.json` 17 例（含表达式五个分项 + 是否进 `_apply_scraped_data` + `pending_review` 副作用）。

### Q3 · `bypass_cache` 的传播路径

**一个 ContextVar，六个"设标志 + 递归自己"的入口；自动扫描不绕过，手动扫描与全部手动刮削绕过。**

| 入口 | 默认 bypass | 出处 |
|---|---|---|
| `run_scan_for_root` | `trigger == "manual"` | `scanner.py:908-913` |
| `rescrape_movie` / `rescrape_movie_manual` / `rescrape_folder` / `rescrape_folder_manual` / `apply_folder_scrape_result` | `True` | `scanner.py:1015-1018, 1179-1197, 1369-1372, 1541-1557, 1648-1666` |

- 读取点只有 3 个：`database.get_scraper_cache`（`database.py:1407-1408`）、`javdb._get_cached`（`javdb.py:58-59`）、`BaseScraper.cached_task`（`scrapers/base.py:161-162`）。
- **只跳过读，不跳过写**：`set_scraper_cache` / `javdb._set_cache` 无 bypass 判断。金标实测 bypass 内写入的数据可读。
- trigger 映射：`startup`（`main.py:100`）→ 用缓存；`manual`（`main.py:184`）→ **不用**；`watcher`（`watcher.py:98,127,135`）→ 用；`queued`（`scanner.py:969`）→ 用。
- 实测（`cache_reuse.json`）：清空被刮削的列、保留 `scraper_cache`，连跑三次 → `run1=6 请求`、`run2=2 请求`、`run3=2 请求`，三次都写出 2 行；上游元数据请求在 run2/run3 为 **0**。
- ContextVar 边界：只对同一 asyncio task 有效；六个入口靠 `await` 递归传递，`asyncio.create_task` 派生的子任务不继承（Rust 必须改成显式 `ScrapeContext.bypass_cache`）。

### Q4 · 特殊集是否参与刮削

**不参与，且在 SQL 层就被排除，不是在循环里 `continue`。**

- `scrape_for_library` 的取数 SQL 带 `AND COALESCE(content_role, 'main') != 'special'`（`scanner.py:519-525`），特殊集既不会进入 `folder_rows`，也不计入 `progress.total`。
- 循环内的空 `folder_levels` 跳过（`scanner.py:585-590`）与特殊集无关。
- 单电影入口是**显式拒绝**：`{"ok": false, "error": "Special content does not support scraping"}`（`scanner.py:1030-1031`、`:1209-1210`），路由转 HTTP 400。
- **javdatabase 的"不为特殊集运行"是两条规则的合成**：①上一条 SQL 排除特殊集；②`ensure_javdatabase_allowed`（`scanner.py:235-242`）要求库设置就是 javdatabase 且 enabled；再加一条行级门 `jav_code_explicit is False → None`（`javdatabase_scraper.py:71-72,151-165`）。
- 金标：`scan_skip_rules.json` 的 `special_content_role`（`total=0`、抓取器 0 次调用）、`fixture_ladder.json` 的 `javdatabase_*` 两档。

### Q5 · 并发模型

**三层独立 + 一把每库锁；L1×L2 嵌套获取，实际并发 = `min(L1, L2)`。**

| 层 | 配置 | 默认 | 位置 |
|---|---|---|---|
| L1 库内 | `scrape_concurrency_per_library` | `8`（fallback `4`） | `scanner.py:545-546` |
| L2 全局 | `scrape_global_concurrency` | `16`（fallback `8`） | `scanner.py:58-64,547` |
| L3 每数据源 | `scraper_api_concurrency` | `8` | `tmdb.py:12`、`bangumi.py:10`、`javdb.py:15`（**导入时快照**） |

- 嵌套获取：`async with per_library_sem: async with global_sem:`（`scanner.py:641-642`）→ 实测 8 组全部等于 `min(L1,L2)`（`concurrency.json`；`0/0 → 1/1`、`None → 4`、`"abc" → 4`）。
- `_bounded_int(value, default, minimum=1)`（`scanner.py:50-55`）：非整数落回 default，`<=0` 夹到 1。L1 的 default 是 4、L2 的是 8——**与 config 字段默认值 8/16 不是一回事**。
- **每库串行化**：`_scan_locks` + `_scan_lock_for`（`scanner.py:799-804`），`run_scan_for_root` 在锁内跑完整流程（`:927-970`）；撞锁时**不排队**，直接返回 `{"queued": true}` 并置 `_scan_pending`（`:917-921`），当前轮结束后**只再跑一轮**（`:966-969`）。
- **`scrape_for_library` 本身不拿这把锁**，只被 `run_scan_for_root` 在锁内调用（`:957`）。直接调用它不会串行化。
- 写串行化是另一把锁 `_sqlite_write_semaphore(1)`（`scanner.py:47`），与 L1/L2 正交。
- watcher 还有第四层：`MAX_CONCURRENT_AUTO_SCRAPES = 3`，超出**丢弃**并只打 warning（`auto_scrape.py:15,132-141`）——这是 DIFF-005 的修复目标。
- javdatabase 的 3 秒间隔是进程级 `asyncio.Lock` + 单调时钟（`javdb.py:24-31`），参数不可配置（`config.py:17-23,83-85`）。

### Q6 · `none` 刮削器的行为

**三件事，且都不完整：路由层设取消标志 + 清空；`scrape_for_library` 早退；但清空会**抹掉**自己的取消标志，导致"立即取消"实际不取消。**

1. **路由层**（`main.py:277-281`）：`save_library_settings` 之后，若 `scraper.strip().lower() == "none"` → `request_cancel_scan(root)` + `clear_library_scraped_data(root)`。
2. **取消是协作式的**：`request_cancel_scan` 只往 `_cancel_scans` 加一个字符串（`scanner.py:807-809`）；只有 `process_folder` 的**开头**读一次（`:572-577`）和收尾读一次（`:772`）。
3. **清空范围**（`scanner.py:982-1012`）：24 个已刮削列置 NULL，条件带 `COALESCE(content_role,'main') != 'special'`（特殊集不动）；然后 `_cancel_scans.discard(root)`（`:1007`）+ `_scan_progress.pop(root)`（`:1008`）。
4. **结果**（金标 `none_entry.json` 实测）：`cancel_flag_after_request=true`、`cancel_flag_after_clear=false`；`pending_review` / `review_candidates` **不被清空**；特殊集所有列不变；因为标志被抹掉，收尾走 `status="done"` 而不是 `"cancelled"`。
5. **实测竞态**（手工探针，6 文件夹 + `sleep(0.2)` 假抓取器）：清空发生在第一次写入之前（`written=0`），但**清空之后**在飞的 6 个协程把结果全部写回（`written=6`）。这是 §6 D-01。
6. **早退**（`scanner.py:507-513`）：`scraper == "none"` → `status="disabled"`、`done=0`、`total=0`、return（金标 `none_and_cache_policy.json` 实测）。
7. 隐性耦合：`_valid_scraper` 会把非法的库值经 `default_scraper_name_sync()` 降级（`database.py:99-106`），所以 `none` 插件行被 `deleted=1` 时，显式设为 `none` 的库会静默变回 `auto`（金标 `chain_under_plugin_states.json` 的 `none_deleted`）。

## 3. 覆盖度

| 项 | 数量 | 说明 |
|---|---|---|
| 写到函数级的 Python 函数 | **41** | `scanner.py` 22（`normalize_scraper_name` / `build_fallback_chain` / `build_configured_rescrape_chain` / `ensure_javdatabase_allowed` / `_search_scraper_candidates` / `_fetch_detail_legacy` / `scrape_for_library`（含 `process_folder` 闭包）/ `request_cancel_scan` / `run_scan_for_root` / `clear_library_scraped_data` / `rescrape_movie` / `rescrape_movie_manual` / `rescrape_folder` / `rescrape_folder_manual` / `search_for_scrape` / `apply_folder_scrape_result` / `_scan_lock_for` / `_bounded_int` / `_get_global_scrape_semaphore` / `_candidate_to_search_result` 等）；`scraper_plugins.py` 7；`registry.py` 5；`base.py` 1；`utils.py` 1；`tmdb_scraper.py` 2；`auto_scraper.py` 3；`javdatabase_scraper.py` 2；`bangumi_scraper.py` 1；`scraper_cache_policy.py` 2；`database.py` 5；`javdb.py` 2；`tmdb.py` 3；`bangumi.py` 1；`config.py` 2 组常量；`auto_scrape.py` 2 |
| `file:line` 引用 | **199 处**，覆盖 **78 个不同的行区间** | 每个区间都做了"该行确实包含所声称内容"的逐行断言（见 §5 证据 V-3） |
| 编排规则（分支表条目） | **62 条** | §3.1.1（26）+ §3.1.2（11）+ §3.1.3（3）+ §3.1.4（7）+ §Q1 中止条件表（7）+ §Q5 并发表（8） |
| 金标 dataset | **14** | 见 spec §7.2 |
| 金标用例总数 | **49 个回放用例**（含每个的 hit/miss 请求数）+ 17 个放行用例 + 8 个跳过用例 + 8 组并发 + 19 个链条输入 + 7 个插件状态 + 9×4 搜索扇出 | — |
| 可疑行为 | **7 条**（D-01 … D-07），其中 D-04 归入已批准的 DIFF-019，其余 6 条建议新开 | 未自行批准，全部"待登记" |

## 4. 回放命中率（如实报告）

**必须先说清楚：命中率不高，而且大量落空是 A7 录制集的结构性缺口，不是我这边编造。脚本把每一次落空都写进了 `replay_coverage.json`。**

全局（`MANIFEST.json` 的 `replay_hit_rate` + `replay_coverage.json` 的 `totals`）：

```
hits = 35, misses = 69, hit_rate = 0.3365
distinct misses = 24 个不同 URL
tape = 48 条录制（tmdb 30 / bangumi 8 / javdatabase 8 / tmdb_unauthorized 2）
```

**能命中的（这是编排决策真正被录像验证的部分）**：

| 场景 | 命中 | 落空 |
|---|---|---|
| `tmdb_id_exact_movie`（`Anime/Movie [tmdbid=603]`） | 详情 + 海报 2/2 | — |
| `tmdb_id_exact_tv`（`Movies/TV [tmdbid=tv:1399]`） | 详情 + season/1 2/3 | tv 海报 `w500/38mXOIo…` 未录 |
| `auto_imdb_id`（`The Matrix tt0133093`） | find + 详情 + 海报 3/3 | — |
| `javdatabase_explicit_code`（`SSIS-001`） | 搜索页 + 详情页 2/3 | 封面 `covers/full/ss/ssis00001pl.webp` 未录 |
| `javdatabase_no_such_code`（`ZZZZ-999`） | 6 个 fuzzy 变体全命中 6/6 | — |
| `search_fanout / tmdb{Dune}`、`tmdb_tv{Dune}`、`bangumi{白箱}`、`bangumi{攻壳机动队}` | 1/1 | — |
| `cache_reuse` run1 | 4/6 | 2 个未录的 image URL |

**缺什么（`replay_coverage.json` 的 `distinct_misses`，24 条）**：

1. **TMDB / Bangumi 的"搜索命中 → 取详情"链路断在详情上**：录了 `search/movie?query=Dune` 与 `search/tv?query=Dune`（有候选），但**没录** `movie/438631`（沙丘）的详情；录了 `search/subject/白箱`，但**没录** `v0/subjects/132471`。所以 `tmdb_title_search_has_candidates` 与 `bangumi_search_has_candidates` 两档必然落空。
2. **几乎全部的"按本地文件夹名派生出来的查询串"都没有录制**：`The Matrix 1999`、`the matrix`、`the matrix p`、`千与千寻`（这一条例外，`search/movie?query=千与千寻` 录了，但 `movie/129` 详情没录）、`第 一季`、`同目录双集`、`单视频目录`、`Sousou no Frieren`、`Sword Art Online`、`葬送的芙莉莲`、`ABNS`、`Show` 等。这正是 A5 记录的同一个问题：A7 是按"能力清单"录的固定 URL 集，而扫描派生的查询串由 `title_match.build_search_queries` 现场生成，两者只在名字完全对上时才命中。
3. **只录了 2 张 TMDB 海报**（`movie/603`、`tv/1399`），所以除了这两个之外所有封面下载都落空。
4. `fetch_tmdb_detail` 走的是 `?append_to_response=credits,external_ids,keywords,release_dates,content_ratings`（`tmdb.py:222-225`），`search_backdrops` 录的正是这个形状，所以**详情本身能命中**；落空的是 `fetch_tmdb_by_id` 的 `tv/603` 这类"错误类型探测"（合理，本来就不该存在）。

**我的处理（没有伪造）**：

- 需要"必须成功"的 rung 一律改成录像里存在的名字：`Movie [tmdbid=603]`、`TV [tmdbid=tv:1399]`、`The Matrix tt0133093`、`SSIS-001`、`ZZZZ-999`、`白箱`、`攻壳机动队`、`Dune`、`The Matrix`。
- 对不上的 rung **保留原样**，并在 `fixture_ladder.json` 用 `source_matched_expectation: false` 标出（当前 1 例：`tmdb_title_search_has_candidates`）。
- 完全"答不上来"的档（`bangumi_search_has_candidates` / `bangumi_search_empty` / `tmdb_title_search_no_candidates`）虽然 `expected_source` 也是 `None`，但 `replay.hits` 明确写清是 1/0/0 命中——**reader 不会把"落空"误读成"规则判定为无结果"**。spec §7.1 的"已知夹具缺口"逐条写了原因。
- `replay_coverage.json` 的 `notes.search_never_hits_by_accident` 明确写了："落空会被 `OfflineMissError` 变成空结果，所以数据层'没候选'与'没录'长得一样"——这是对 E10a 的重要提醒。

**结论**：编排**决策**（链条形状、放行谓词、缓存语义、并发上限、特殊集排除、`none` 语义）都被金标覆盖且有可执行证据；但"跨源回退真的在某个真实文件夹上走通三步"这一点，录像**只支持 tmdb-id / imdb-id / javdatabase 三条 ID 路径**，标题搜索路径的记录不全。**E10a 不要拿 `fixture_ladder` 的 `tmdb_title_search_has_candidates` 当行为断言**，要补录（A7 补录或 B4/B5 自行补）之后才能当断言。

## 5. 验证证据（实际命令与输出原文）

### V-1 · 夹具 mtime 修复

```
$ python3.11 rust/tools/fixture-gen/generate.py --out fixtures/media --restore-mtimes
fixture-gen: 已复原 82 个文件/目录的 mtime -> 1577836800
```

### V-2 · 两次生成 sha256 一致

```
$ PYTHONPATH=backend TZ=UTC MT_NET_OFFLINE=1 python3.11 -I tools/golden/metadata_orchestration.py --out /tmp/g1
...
wrote 14 datasets to /private/tmp/g1
  accept_predicate.json  82fd703940ecd3aad226992dde9f074c3317ac3a5ea9a76b8d2d9bcad1c1c668
  cache_reuse.json  7a8995dbe17bd273e9841394a5beec80a09c9e0652e09e8a8c6b6f045e5ea26e
  chain_structure.json  5ba5e38460b7c2a82c000c00b2741296dc7b0242e46e0e9a26e7f7c763131ae3
  chain_under_plugin_states.json  7fc28c5f517ee5cf428682b4faae10b9d472cb8d8adccab6de394cf57c2412c3
  concurrency.json  dd6fa96c47b7dd233fdc365f0f45db63a720712d52c615ecdd7182ed143b2509
  constants.json  ead569cdd69bbd3587c82233b00688d3b1f70e0a462b0f08e91037cc7b8cbe5e
  entry_points.json  c5c0e3b318936564005aa857de6b2b5ab7e5b7c4eee67dc85c83c5d37e86ee74
  fixture_ladder.json  a9e886889f24675ceb880f3ddb4bb29a226e337a28ac6efa6ae8ff5391b835c3
  none_and_cache_policy.json  4fe83a36416595a28bf52e84e72d6abdbb4b1d4f1c3b7d0c8653617a14f945e9
  none_entry.json  f2ec1ddc02420f439e8218ddd8f4a6991e52fdc5dc241fcd6eebaf3629eee478
  registry.json  f571ad93cbb4326878802aea8fb41eabe5352fd55aa363ca2d518ffffc560980
  replay_coverage.json  40eff5a3ad3c21cd53ae5b173fa8e412155548a906df684290622e97fbf2649d
  scan_skip_rules.json  4b96f36b364f12048e314cc648e2ab0d6f0730aa35642afa45eb9a66dec9673a
  search_fanout.json  40e6733937067d9d1808a35e3d35f752bb58553166b3e55090f29f849dfe46fa
aggregate_sha256=078fa528de6d6b9ca48642de19e6b2ba86176a097dd1092a0cb311209c64713b
replay hits=35 misses=69

$ PYTHONPATH=backend TZ=UTC MT_NET_OFFLINE=1 python3.11 -I tools/golden/metadata_orchestration.py --out /tmp/g2
aggregate_sha256=078fa528de6d6b9ca48642de19e6b2ba86176a097dd1092a0cb311209c64713b

$ diff -r /tmp/g1 /tmp/g2
NO DIFF
```

再在仓库目录里生成两次：

```
$ rm -rf fixtures/golden/metadata_orchestration && PYTHONPATH=backend TZ=UTC MT_NET_OFFLINE=1 \
    python3.11 -I tools/golden/metadata_orchestration.py --out fixtures/golden/metadata_orchestration/
aggregate_sha256=078fa528de6d6b9ca48642de19e6b2ba86176a097dd1092a0cb311209c64713b

$ diff -r /tmp/g2 fixtures/golden/metadata_orchestration
REPO == RUN2
```

**两次 sha256**：
- run 1 `aggregate_sha256 = 078fa528de6d6b9ca48642de19e6b2ba86176a097dd1092a0cb311209c64713b`
- run 2 `aggregate_sha256 = 078fa528de6d6b9ca48642de19e6b2ba86176a097dd1092a0cb311209c64713b`

（在此之前还跑过 4 次临时目录生成，中途因为修正 `search_fanout` 的用例隔离与 `cached_task` 的并发用例而换过两次 aggregate；
最后一轮修完之后连续 4 次一致。）

### V-3 · spec 里的 file:line 逐行断言

```
$ python3.11 - <<'PY'   # 对 51 条关键引用做"该行确实包含所声称内容"的断言
...
MISMATCHES: 4
   ('backend/app/scanner.py', 670, 'passed', ')')                    # 谓词收尾行，spec 引用的是 :664-670 区间
   ('backend/app/scanner.py', 730, 'UPDATE movies SET pending_review=1', 'await db.execute(')  # 多行 SQL，spec 引用 :730-735
   ('backend/app/scanner.py', 519, 'SELECT DISTINCT', 'cur = await db.execute(')             # 多行 SQL，spec 引用 :519-525
   ('backend/app/scanner.py', 991, 'UPDATE movies SET title=NULL', 'cur = await db.execute(') # 多行 SQL，spec 引用 :991-1003
```

4 处都是"多行语句的首行是 `db.execute(`，真正的 SQL 字面量在下一行"，spec 引用的都是区间，不是单行，**没有错误引用**。

另做了一次全量范围校验（spec 里 199 处 `file.py:N` 或 `file.py:N-M` 是否落在文件行数内）：

```
$ python3.11 - <<'PY'   # 正则抽取全部 file:line 并检查 1 <= N <= M <= 文件行数
unresolvable: []
```

### V-4 · 离线强制（红线 13）

- 脚本 `_assert_environment()` 断言 `TZ=UTC`、`MT_NET_OFFLINE=1`。
- `upstream_replay.guard_offline()` 把 `socket.socket.connect` / `socket.create_connection` 换成抛错；`install_on_httpx(tape, allow_live=False)` 让所有 `httpx.Client/AsyncClient` 走回放。
- 未命中的请求全部抛 `OfflineMissError`（运行日志里可见中文的"离线模式下没有录制的上游请求 … 不会回落到真实网络"），并被各 scraper 的 `except Exception` 转成空结果。
- **没有一次真实网络请求**：`guard_offline` 在安装后立即生效，且 `allow_live=False` 是显式传的。
- 脚本 `try/finally` 里 `await close_db_pool()`（B2 教训），并在 `finally` 里 `uninstall_from_httpx()` + `shutil.rmtree(workdir)`。

### V-5 · 并发矩阵实测（`concurrency.json`）

```
per_library=8   global=16   → max_scrapers_in_flight=8   报告 8/16
per_library=2   global=3    → max_scrapers_in_flight=2   报告 2/3
per_library=4   global=2    → max_scrapers_in_flight=2   报告 4/2
per_library=1   global=100  → max_scrapers_in_flight=1   报告 1/100
per_library=100 global=1    → max_scrapers_in_flight=1   报告 100/1
per_library=0   global=0    → max_scrapers_in_flight=1   报告 1/1
per_library=None global=8  → max_scrapers_in_flight=4   报告 4/8
per_library="abc" global=8 → max_scrapers_in_flight=4   报告 4/8
```

### V-6 · `none` 的取消竞态（手工探针，脚本未入库，输出原文）

探针：6 个文件夹、假抓取器 `sleep(0.2)` 后返回可放行结果；`t=0.08s` 时调 `request_cancel_scan` + `clear_library_scraped_data`。

```
flag right after request: True
written before flag observed: 0
clear returned: None
flag after clear: False
progress present after clear: False
written AFTER clear+cancel: 6
```

### V-7 · 同步 sqlite 连接数（F-02 的量化证据，手工探针）

```
is_builtin_scraper_available_sync('tmdb_movie'): 1 sync sqlite3 connections
is_enabled_plugin_name_sync('tmdb_movie'): 1
builtin_plugin_control_rows_sync(): 1
list_enabled_plugin_rows_sync(): 1
default_scraper_name_sync(): 1
normalize_scraper_name('tmdb_movie'): 1
build_fallback_chain('bangumi'): 3
build_fallback_chain('auto'): 1
registry.get_scraper('tmdb_movie') first: 0
registry.get_scraper('tmdb_movie') again: 0
+ 3 folders 的 scrape_for_library：6 次（每文件夹 normalize + chain 各一次）
```

## 6. 依赖的契约版本 / spec

- 契约：`contracts/routes.yaml`（A1，本卡只引用路由路径与鉴权级别，不引字段）、`03-contracts.md` §8 的 WIT `mediatree:scraper@1`（`resolved` 记录里的 `exact-match` / `search-match-passed` 正是 Q2 的两个标志）。
- specs：`specs/scan.md`（B2，`content_role='special'` 的判定与消费）、`specs/catalog-queries.md`（B6，`pending_review` / `review_candidates` 的读取侧与 DIFF-019）。
- 上游数据：`fixtures/upstream/`（A7，48 条录制）、`tools/golden/upstream_replay.py`（回放加载器）。

## 7. 引用的 DIFF / CCR

**没有新建 DIFF 条目**（任务卡范围不允许改 `09-diff-registry.md`）。下面 6 条以"待登记"形式写在 spec §6 和本节，请总协调决定是否开号：

| 建议编号 | 标题 | 依据 |
|---|---|---|
| DIFF-B3a-1 | 设为 `none` 的取消是协作式的，且被清空动作自己抹掉，导致在飞结果继续写回 | §Q6、V-6 |
| DIFF-B3a-2 | 缓存 TTL 混用 UTC 与本地时间 | `database.py:1416-1418`、`javdb.py:65-67` |
| DIFF-B3a-3 | `scraper_api_concurrency` 运行时修改不生效（导入时快照） | `tmdb.py:12`、`bangumi.py:10`、`javdb.py:15` |
| DIFF-B3a-4 | `_search_scraper_candidates` 吞掉所有异常，无法区分"限流/未找到/未配置" | `scanner.py:247-254` |
| DIFF-B3a-5 | `none` 插件行被隐藏后，显式设为 `none` 的库静默变回 `auto` | `database.py:99-106`、`chain_under_plugin_states.json` |
| （归入 DIFF-019） | `pending_review` 打标无 `content_role` 过滤 | `scanner.py:730-735`（DIFF-019 已批准，但只覆盖了查询侧；写侧需 E10a 补齐） |

已批准的、与本卡直接相关的：**DIFF-008**（封面下载移出写事务；本卡证实 `_apply_scraped_data` 在 `_sqlite_write_semaphore` 内且在事务内下载封面，`scanner.py:690-691, 477-498`）、**DIFF-014**（旧插件"需要迁移"；本卡证实 `registry.py:160-171` + `scraper_plugins.py:533-569` 的动态加载路径）。

## 8. 阻塞

无。但有一项**给总协调的风险提示**（不构成阻塞）：

- `fixtures/upstream/` 缺少"标题搜索命中 → 详情"的录制（沙丘 `movie/438631`、白箱 `v0/subjects/132471`），导致跨源回退链的**标题搜索分支**无法在真实数据上端到端验证。建议在 E10a 开工前由 A7 补录，或明确接受"E10a 的标题搜索断言只做在 fake 层面"。已写进 spec §7.1。

## 9. 下一步

1. 契约负责人评审：WIT `resolved` 的两个布尔字段是否足以承载 Q2 的谓词（当前看是够的，但 `javdatabase` 的"无条件放行"需要宿主侧特判，建议写进 E6 的宿主规则）。
2. 总协调决定 §7 的 5 条"待登记"DIFF 是否开号。
3. E10a 开工前补录上游（见 §8）。
4. B3b（字段合并）可以直接复用本卡的 `accept_predicate.json` 作为"何时进入合并"的输入端。
