# fixtures/upstream · 上游录制回放表（A7）

冻结的 Python 与后续 Rust 测试**只能**通过这里回放上游响应，禁止访问真实网络
（[06-collaboration.md](../../docs/rust-refactor/06-collaboration.md) 红线 13）。

- 基线 commit：`7975fff6be395f3505728a189ac67b1c86ff1b74`
- 录制工具：`tools/golden/capture_upstream.py`
- 回放加载器：`tools/golden/upstream_replay.py`
- 自检脚本：`tools/golden/verify_upstream_replay.py`

## 目录结构

```
fixtures/upstream/
  MANIFEST.json                 # 聚合清单：来源、能力、覆盖率、脱敏承诺、基线 commit
  tape.jsonl                    # 回放表：一行一个录制，key = "<METHOD> <规范化 URL>"
  responses/<source>/<capability>__<host>_<path>.<sha8>.<ext>
  responses/<source>/<...>.meta.json   # 侧车：请求 URL / 状态码 / 录制时间 / 基线 commit
```

`responses/<source>/` 下的 `source` 取值：`tmdb`、`tmdb_unauthorized`、`bangumi`、`javdatabase`。

## 回放键（tape.jsonl 的 `replay_key`）

`"<METHOD> <规范化 URL>"`。规范化只做三件事，录制端与回放端**共用同一份实现**
（`upstream_replay.canonical_url`，录制脚本直接 import 它，杜绝两份实现漂移）：

1. 查询参数排序；
2. `path` 与 `query` 值统一 percent-decode 再 encode，因此 `攻壳机动队` 与
   `%E6%94%BB%E5%A3%B3%E6%9C%BA%E5%8A%A8%E9%98%9F`、`zh,null` 与 `zh%2Cnull` 归一；
3. 个人化参数（`api_key` / `access_token` / `token` / `session_id` / `guest_session_id` /
   `user_id` / `email`）的值一律替换为 `REDACTED`，所以**带令牌的请求也能命中无令牌录制**。

## 用法

```bash
# 1) 纯查表
python3.11 - <<'PY'
import sys; sys.path.insert(0, "tools/golden")
from upstream_replay import Tape
tape = Tape()                       # 读 fixtures/upstream/tape.jsonl
rec = tape.require("GET", "https://api.themoviedb.org/3/movie/603", {"language": "zh-CN"})
print(rec.status, rec.json()["title"])
PY

# 2) 让冻结的 Python 在离线模式下真跑（推荐）
MT_NET_OFFLINE=1 PYTHONPATH=backend python3.11 - <<'PY'
import sys, asyncio, tempfile, os
sys.path.insert(0, "tools/golden"); sys.path.insert(0, "backend")
os.environ["DATA_DIR"] = tempfile.mkdtemp()
import upstream_replay
tape = upstream_replay.Tape()
upstream_replay.guard_offline()          # 禁掉原生 socket，物理上无法联网
upstream_replay.install_on_httpx(tape, allow_live=False)  # 接管 httpx.Client / AsyncClient
from app.database import init_db
from app import bangumi
async def main():
    await init_db()                      # 刮削缓存表
    print(await bangumi.fetch_bangumi_detail("253"))
asyncio.run(main())
assert not tape.misses, tape.misses      # 有未命中就说明有真实请求溜出去了
PY
```

`install_on_httpx()` 是必需的：冻结的 Python 在四处**自己**构造 httpx 客户端
（`tmdb.py:31`、`bangumi.py:23`、`javdb.py:49`、`config.py:238`），都不传 `transport`，
只能从 `httpx.Client` / `httpx.AsyncClient` 类这一层拦。

`backend/app/**` 处于冻结期，本卡**没有**改动任何 Python 源码；离线能力全部来自
测试侧的 transport 替换 + `MT_NET_OFFLINE=1` 环境变量。

## 轮次（round 1 / round 2）

`tape.jsonl` 的每条记录都有 `round` 与 `for` 两个字段：

| 字段 | 含义 |
|---|---|
| `round` | `1` = 首轮按 02-architecture.md 能力清单录制（48 条）；`2` = B4/B5 撞出缺口后的补录轮（125 条）；`3` = B3a 撞出"搜索有、详情无"缺口后的补录轮（219 条） |
| `for` | 这条录制服务哪张下游卡，例如 `B4/season-merge`、`B4/a4-derived-search (movie)`、`B5/jav-fuzzy-chain`、`B3a/search-result-detail (movie)` |

`MANIFEST.json` 的 `rounds` 按轮汇总条数与能力，`for_downstream_cards` 按下游卡汇总。
下游卡（B4/B5）可以直接查这两节，确认自己缺的样本补没补上，不必自己数文件。

**round 2 为什么存在**：首轮是 A7 自己挑 URL 录的，而下游卡消费的是 **A4 夹具派生的查询串**：
season/2..8 与 episode/2..10 从未被请求过，`image.tmdb.org` 只有 w500/w1280/w185，
`/movie/999999999` 只录了裸 URL（真实调用一定带 `append_to_response`），
夹具目录清洗出的 `The Matrix 1999`（**带年份**）等 query 一条都没有。
round 2 的每一条 URL 都不是猜的：季节/集/append 的形状取证自 `backend/app/tmdb.py` 的实际调用，
query 取证自 `clean_search_title` + `build_search_queries` 的实测输出，
w300 路径取自已录制响应里的 `still_path`。

补录轮的边界：round 2 不覆盖首轮已录的键（打印 `[keep]`），
避免把对照组（如 `Dune`）的轮次归属与录制时间改写成假的。

**round 3 为什么存在**：B3a 跑编排回放时 hits=43 / misses=55（hit_rate 0.4388），
24 条 distinct miss 里最关键的一类是**"搜索录了、详情没录"**——
`search/movie?query=Dune` 有候选（TMDB `movie/438631` 沙丘），但详情端点没录；
`search/subject/白箱` 有候选（Bangumi `v0/subjects/132471`），详情同样没录。
于是"标题搜索命中 → 取详情"这条跨源回退链在录像上**永远断在第二步**，
这也是 B3a 无法端到端验证跨源回退的唯一原因。

round 3 的 URL 同样一条都不是手写的：

| 类别 | 取证来源 |
|---|---|
| 详情端点 | 遍历 `responses/` 里**已录制的搜索响应体**，取其 `results[]` / `list[]` 的 id；取"冻结代码实际会选中的那个（命中 title-match 的第一名）+ 第 0 名"（`bangumi_scraper.py:99`、`tmdb_scraper.py:290` 都只看 `results[:3]`） |
| TMDB 详情形状 | `tmdb.py:222-225` 的 `?language=zh-CN&append_to_response=credits,external_ids,keywords,release_dates,content_ratings` |
| Bangumi 详情形状 | `bangumi.py:135-141` 的裸 `v0/subjects/{id}`（无查询参数） |
| 搜索矩阵 | B3a `replay_coverage.json` 里 19 条搜索 miss 的 `(端点, 词)` 组合逐条镜像 |
| w500 海报 | 所有已录制 detail 的 `poster_path`（不手写） |
| lain.bgm.tv 海报 | 所有已录制 bangumi detail 的 `images.large` |
| Javdatabase 封面 | 已录制详情页 HTML + `javdb.py:169-179` 的 `cover_remote` 正则 |
| `/find/{imdb_id}` | 已录制 detail 的 `external_ids.imdb_id` |

round 3 之后 B3a 的命中率是 **hits=97 / misses=0（1.0）**。

## 脱敏

fail-closed：落盘前扫描待写内容，命中即抛错并**不写任何文件**。

- 请求头 `Authorization` / `Cookie` / `Set-Cookie` / `X-API-Key` **一律不落盘**；
  `.meta.json` 里固定写 `"authorization_header_stored": false`，可机器校验。
- 响应头走白名单（`content-type`、`content-length`、`cache-control`、`etag` 等），
  其余丢弃。
- 令牌只以指纹形式出现：`len=239 sha256:ba0ef8ae`（长度 + sha256 前 8 位）。

验证命令（不打印令牌原文）：

```bash
# 单元级负向用例 + 端到端零落盘用例 + 正常响应体不误报
MTREC_TMDB_TOKEN=... python3.11 tools/golden/capture_upstream.py --self-test-redaction
MTREC_TMDB_TOKEN=... python3.11 tools/golden/capture_upstream.py --self-test-redaction-e2e

# 全目录审计
MTREC_TMDB_TOKEN=... python3.11 tools/golden/capture_upstream.py --audit
```

## 重新录制

```bash
# 不需要令牌的来源（Bangumi / Javdatabase / TMDB 无凭据 401 样本）
python3.11 tools/golden/capture_upstream.py --source bangumi,javdatabase,tmdb-unauthorized

# TMDB 需要令牌，只走环境变量显式注入（脚本刻意不读 data/config.json）
MTREC_TMDB_TOKEN=... python3.11 tools/golden/capture_upstream.py --source tmdb

# 只看 TMDB 待录清单（不联网、不需要令牌）
python3.11 tools/golden/capture_upstream.py --plan tmdb

# 补录轮（round 2）全部 5 类：季集 / w300 / 夹具派生搜索 / append 404 / Bangumi+Jav
MTREC_TMDB_TOKEN=... python3.11 tools/golden/capture_upstream.py --source round2

# 补录轮（round 3）全部 9 组：点名 id / 搜索矩阵 / 搜索→详情 / 跨源中转 /
#                          /find 详情 / 结构缺口 / w500+bgm+jav 海报
MTREC_TMDB_TOKEN=... python3.11 tools/golden/capture_upstream.py --source round3

# 只补某一组（round 3）
MTREC_TMDB_TOKEN=... python3.11 tools/golden/capture_upstream.py --source r3-detail
MTREC_TMDB_TOKEN=... python3.11 tools/golden/capture_upstream.py --source r3-search
MTREC_TMDB_TOKEN=... python3.11 tools/golden/capture_upstream.py --source r3-cross-source
MTREC_TMDB_TOKEN=... python3.11 tools/golden/capture_upstream.py --source r3-posters,r3-jav-covers

# 只补某一类
MTREC_TMDB_TOKEN=... python3.11 tools/golden/capture_upstream.py --source r2-season-episode
MTREC_TMDB_TOKEN=... python3.11 tools/golden/capture_upstream.py --source r2-w300
MTREC_TMDB_TOKEN=... python3.11 tools/golden/capture_upstream.py --source r2-search
MTREC_TMDB_TOKEN=... python3.11 tools/golden/capture_upstream.py --source r2-append-404
python3.11 tools/golden/capture_upstream.py --source r2-bangumi,r2-javdatabase
```

机器约束：同主机请求有最小间隔（Javdatabase 3.5 s），非预期状态码会重试至多 3 次，
抛 `CaptureError` 而不是伪造替代数据。每个响应单独一个 `.meta.json` 侧车，标注
请求 URL、状态码、录制时间、基线 commit。
