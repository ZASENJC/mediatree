# fixtures/db · A5 金标数据库

> 生成者：A5（验证者）　基线 commit：`7975fff6be395f3505728a189ac67b1c86ff1b74`
> 生成脚本：`tools/golden/build_golden_db.py`　原始记录：`docs/rust-refactor/lanes/A/A5.md`

## 1. 文件

| 文件 | 说明 |
|---|---|
| `golden.db` | 冻结 Python 扫描 A4 夹具（`fixtures/media/`）并**离线**刮削后的数据库 |
| `user-state.db` | `golden.db` 的副本 + 观看进度 / 收藏 / 已看 / 分类 / 标签 |
| `exports/golden/*.jsonl` | `golden.db` 的规范化导出（每表一文件，按 path / 自然键排序） |
| `exports/user-state/*.jsonl` | 用户态副本的规范化导出 |
| `exports/MANIFEST.json` | 每个导出文件的 sha256 + 每库合并 sha256（重复生成验收依据） |
| `MANIFEST.json` | 输入 / 命令 / 环境 / 回放命中未命中 / 各表行数 / 刮削结果 / 离线证据 |

两个库都是 580 KB，远低于红线 12 允许的 20 MB 金标数据库上限。

## 2. 为什么既给 `.db` 又给 `.jsonl`

`.db` 是**冻结 Python 的真实产物**，Rust 侧可以直接当成"切换前的用户数据库"来跑迁移、
查询和影子对比。

但 `.db` 的字节不可重复：冻结 Python 在 `movies.updated_at`、`user_data.updated_at` /
`last_played_date`、`tags.created_at`、`categories.created_at`、`scraper_cache.fetched_at`
等列里写 `datetime('now')`。而 `get_recent_watched` 依赖这些值与
`datetime('now','-14 days')` 的相对关系（B6 §0-Q2），**不能**改成写死的绝对时间。

所以重复生成的验收做在**导出**上：
`exports/*.jsonl` 会把上述墙钟列归一化成 `<now>` / `<now-3d>` 之类的相对标记
（算法与 B6 `tools/golden/catalog_queries.py:_relative_token` 同源），其余字段逐字节原样。
`movies.created_at` **不归一化**，它必须恒为 `2020-01-01 00:00:00`，脚本对此有硬断言。

## 3. 路径约定（脱敏 + 可移植）

`media_root` 存的是仓库相对路径 `fixtures/media`，所以 `movies.path` 形如
`fixtures/media/Anime/葬送的芙莉莲/Season 1/葬送的芙莉莲 S01E01.mkv`。
库里不含任何生成机的绝对路径（脚本会扫描导出文件做断言）。

## 4. 固定 mtime 的处理（重要）

`scanner.py:181` 用**目录** mtime 生成 `movies.created_at`，而 git 不保存 mtime：
本 worktree 里 `fixtures/media/**` 的实际 mtime 是 checkout 时刻，不是 A4 声明的
`1577836800`。

脚本因此不直接扫描 `fixtures/media/`，而是先按 `fixtures/media/MANIFEST.json`
做一份**只读镜像**：逐文件校验 sha256，再把文件与目录 mtime 全部复原成
`1577836800`，然后切到镜像根目录扫描。这样：

- 仓库里的夹具**不会被 touch**（脚本只读它们）；
- `created_at` 恒为 `2020-01-01 00:00:00`，与 A4 的声明一致；
- `media_root` 仍然是 `fixtures/media`，换 worktree 重新生成结果完全相同。

## 5. 复现

```bash
# 生成（幂等：覆盖 fixtures/db）
TZ=UTC MT_NET_OFFLINE=1 python3.11 -I tools/golden/build_golden_db.py

# 自检：连续生成两次，比较导出 sha256
TZ=UTC MT_NET_OFFLINE=1 python3.11 -I tools/golden/build_golden_db.py --check

# 校验已提交的金标能否被当前冻结 Python 复现
TZ=UTC MT_NET_OFFLINE=1 python3.11 -I tools/golden/build_golden_db.py --verify
```

必须设置 `MT_NET_OFFLINE=1`，否则脚本以退出码 2 结束（红线 13）。

## 6. 刮削覆盖：只有 2 个目录命中

A7 的录制数据是"按 A7 自己挑的 URL"录的（`攻壳机动队`、`白箱`、`Dune`、`SSIS-001` 等），
不是按 A4 夹具的目录名录的。因此用 A4 夹具去跑刮削时，大部分请求的查询串不在回放表里：

| 指标 | 值 |
|---|---|
| 回放表条目 | 48 |
| 命中 | 5 |
| 未命中（去重后） | 114 |
| 刮削成功 | 2 个目录 |

命中并成功刮削的两个目录：

| 目录 | 命中原因 | 结果 |
|---|---|---|
| `Anime/Movie [tmdbid=603]` | 目录名带 `[tmdbid=603]` → 精确 TMDB ID 查询 `/movie/603`（A7 录过） | `黑客帝国`，`cover_local` 有缓存（w500 海报也在录制内） |
| `Movies/TV [tmdbid=tv:1399]` | 同上，`/tv/1399` + 季集 + 单集 | `权力的游戏`，`cover_local` 为 NULL（w500 海报 `38mXO...` 不在录制内） |

其余 20 个条目保持扫描期的本地元数据（`title` = 文件名/文件夹名、`scraper_source` 为空）。
**未命中不会静默联网**：`ReplayTransport` 在 `MT_NET_OFFLINE=1` 下抛
`OfflineMissError`，冻结 Python 的刮削链路把它当成"无结果"，继续走回退链。
在库里这与"真实网络也搜不到"是同一种表现。

要扩大覆盖只能**补录** `fixtures/upstream/`（A7 的范围），不要改这里。

## 7. 已知基线缺陷（按基线记录，不修）

- **DIFF-045**：`parse_nfo` 恒抛 `TypeError`（`resolve_entities` 不是
  `xml.etree` 的参数），所以 `local_metadata` 里没有 `nfo` 键，NFO 标题/年份/时长全部为空。
  金标如实记录这个空值。
- **DIFF-046**：字幕编码误判（偶数长度 GBK → utf-16、Big5 → gb18030）。本库不存解码后的字幕
  文本，只在 `local_metadata` 的动漫命名信息中间接体现。
