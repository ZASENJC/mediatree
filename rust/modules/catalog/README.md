# catalog

媒体目录模块：目录树、影片列表与详情、搜索、收藏、分类、标签、库设置与库密码、待确认队列、
首次设置和媒体库健康检查，共 30 条路由。二进制是 `mod-catalog`，由 host 拉起。

## 约束

- **只读数据库，写入走 storaged。** 读取用 `mt-store` 的查询，可读的表见 `module.json` 的
  `storage.read`；写入一律是 `catalog.*` 命令。删除目录要先持有 `library:<根>` 租约，否则会和扫描互相覆盖。
- **库来自文件系统**（`sdk::libraries`），新挂载的库不用重启就能看到。媒体根目录读不到时，
  目录树改用数据库里出现过的库，已有内容不会消失。
- **响应与 Python 逐字节一致。** 键的顺序、错误文字和校验顺序都有录制数据对照
  （`tests/golden.rs`）；已批准的差异见 `docs/rust-refactor/09-diff-registry.md`。
- **事件在写入提交后发布，发不出去不影响结果。** `library.settings_changed` 里的 `scraper`
  是用户请求的名字：订阅者看到 `none` 会清空刮削数据，所以不能换成停用后回退得到的 `none`。
- **TMDB 令牌只交给 host 保存**，不进数据库，也不出现在命令和日志里。

## 搜索

`/api/search` 先给出原有的 `LIKE` 命中，内容和顺序不变；只由拼音命中的影片排在后面，`total` 是两者之和。
拼音支持从任意一个字开始的全拼（最后一个字可以没打完）和首字母，多音字任一读音都算；按人员搜索时不启用。

标题索引在内存里，数据库文件或 WAL 变化后由下一次搜索重建。

## 健康检查

`GET /api/library/health?media_root=…`，加 `summary=1` 只返回 `counts`。每类最多列 100 条：

| 字段 | 判定 |
| --- | --- |
| `duplicates` | 同一 TMDB 电影、同一剧集的同一集，或 Javdatabase 库里的同一番号有多个文件；附文件大小 |
| `missing_episodes` | 同一季已有集号之间的空缺；不知道总集数，所以不报末尾缺的，也不看第 0 季 |
| `unscraped` | 没有刮削结果，且不在待确认中；刮削器为 `none` 的库不算 |
| `missing_cover` | 没有本地封面也没有远程封面 |
| `pending_review` | 与待确认队列相同 |

都不含特殊集。
