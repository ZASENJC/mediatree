# scan

扫描媒体库：找出视频，合并本地信息，写入 `movies`，再清理文件已不存在的记录。不联网，刮削由 metadata 接手。
行为以 `scanner.py` 为准，规格见 [scan.md](../../../docs/rust-refactor/specs/scan.md)。

## 任务

一次扫描是一个 `scan` 任务，`scope` 是 `library:<媒体库>`，`trigger` 是 `manual`、`startup`、`watcher` 或 `queued`。

- 触发：`/api/scan`，以及 `system.started`（受 `scan_on_startup` 控制）、`setup.completed`、`library.registered`、`fs.changed`。
- 同一个媒体库同时只扫一次；扫描期间的新请求合并为之后的一次补扫（`queued`）。最多同时扫 3 个库，其余排队，不丢。
- 遍历、写入和清理全程持有该库的租约；释放之后才发布 `scan.completed`，刮削用的是同一个租约。
- 进程被杀后由下一代次从头重扫。记录按路径匹配，id 不变，不需要检查点；连续中断 5 次后标为失败。
- storaged 重启或租约丢失时从头重来，最多 3 次。
- 收到 `database.restored` 时丢弃租约，从头重扫：恢复后的影片 id 可能指向别的影片，读过的 id 不能再用来清理。
- `/api/scan/status` 把最近的 `scan` 任务和 metadata 的 `scrape` 任务合成 Python 的一个状态。scan 完成后 30 秒内刮削还没开始，仍报 `scanned`，免得前端提前收起进度；metadata 不可用时直接报 `done`，并带 `metadata_unavailable: true`。

## 清理的保护

删掉的记录找不回观看进度和收藏，因此按顺序检查，任何一条成立就一条也不删：

1. 库里没有记录。
2. 媒体目录不存在、不是目录，或无法读取。
3. 这次扫描没有找到任何视频。
4. 记录不少于 20 条，且消失的超过一半（正好一半不算）。

通过之后，只删除系统明确回答“不存在”的文件；读不到不算不存在。提示文字与 Python 逐字相同，
放在任务结果、`scan.completed` 和状态接口的 `cleanup_skipped` 里。遍历或写入出错时不会进入清理。

## 与 Python 的差别

- DIFF-090：`/api/scan` 立即返回，`total` 是 0；结果看任务或状态接口。
- DIFF-045：NFO 现在生效。文件夹里有多个视频时只认 `movie.nfo` 和 `tvshow.nfo`，否则一集的标题会套给整季。
- DIFF-031：编码器名不再写进 `code`。旧记录里的假番号（`X2-64`）在下一次扫描时改掉，id、进度和收藏不变。
- DIFF-047：隐藏目录和 `__MACOSX` 一律跳过。
- 遍历按名称排序，新记录的 id 顺序和“从文件名找番号”的结果不再取决于文件系统。
- 失效的符号链接不再先写入、再删除。
- 文件夹时间按 `TZ` 或 `/etc/localtime` 转成本地时间，时区数据读系统的 zoneinfo，镜像里要有 tzdata；找不到时用 UTC 并记警告。

## 测试

`tests/` 里的测试拉起真实的 `mod-scan` 与 `mt-storaged` 进程，host 用 `sdk::testkit` 的内存版。
`tests/recorded.rs` 把扫描写进数据库的行与 Python 的记录逐列比较。
`tests/installation.rs` 用真实的 host 和各模块走完整流程，默认不跑，命令写在文件开头。
金标 `walk_order.json`、`raw_readdir_order.json` 不对照：它们记录的是某个文件系统的目录顺序，这里改为按名称排序；扫到哪些文件由 `scan_items.json` 核对。
性能用 `tests/perf.rs` 量，命令写在文件开头。1 万个文件的首次扫描连写库 2.1 秒，同一台机器上 Python 要 107 秒（2026-12-22，机器负载约 40）。
