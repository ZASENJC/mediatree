# storaged

唯一写 `data/browser.db` 的进程。命令与字段见 [`storage-api`](../../crates/storage-api/README.md)，
只读查询见 [`mt-store`](../../crates/mt-store/README.md)。

## 启动

| 环境变量 | 说明 |
|---|---|
| `MT_INTERNAL_ROOT` | 必填，64 位十六进制，由 host 注入，用来核验调用者（CCR-009 §1） |
| `MT_SOCKET` | 必填，监听的 Unix socket（也认 `MT_STORAGED_SOCKET`） |
| `MT_DATA_DIR`、`MT_DB_PATH` | 默认 `data` 与 `<data>/browser.db` |
| `ENABLE_BUILTIN_SCRAPER_PLUGINS` | 与 Python 同义，默认开启 |

`/internal/health`、`/internal/ready`、`/internal/metrics` 不需要令牌，其余请求在读正文之前核验身份。

## 必须保持的约束

- **只有一个写者。** 进程持有 `browser.db.lock` 的系统排他锁，第二个实例等 20 秒后退出。socket 只有没人监听时才回收。
- **校验与提交在同一把锁里。** `service::Gate` 从核对租约持有到事务提交，换代的租约不会夹在中间。租约只在内存里，
  fence 高位每次启动随机，旧进程的请求一律失效。
- **事务里不联网、不起进程**（DIFF-008）。下载由模块在提交后完成，再发 `artwork.set_cover_local`。
  该命令只改远程地址仍等于所下载地址的行，晚到的下载不会盖掉新封面。
- **用户选的封面**由 `user_state::has_chosen_cover` 一处判断（DIFF-134）：上传的没有远程地址，按网址选的键以 `user-` 开头。
  扫描、改名和自动刮削都不动它，只有 `replace` 的刮削和清空资料会换掉。
- **写入限定在信封的媒体库内。** SQL 同时带库根和 ID 或路径；目录按字面匹配，区分大小写（DIFF-101）。
  扫描的路径必须在库根之下，且不含 `.`、`..` 和空段。一个媒体库不能放在另一个里面：界面建不出来，
  storaged 也不处理，外层的扫描会把内层的影片改到自己名下。
- **排队有上限。** 同时最多接纳 `MAX_WAITING_REQUESTS` 个请求。名额由写任务自己持有，调用方断开也要等它做完才归还。
- **审计在提交之后才写**，日志不含参数、令牌、密码和哈希。
- **删影片行只有** `scan.remove_movies`、`scan.restore_movies`（为存档让位）、`catalog.folder.delete`、`catalog.movie.delete` 和 `admin.migrate` 的一次性清理。
  影片 ID 不复用，误删会让观看记录永久失联。

## 清理掉的影片（DIFF-121）

`scan.remove_movies` 删除之前，把影片存进 `data/removed/`，180 天内文件再出现时由 `scan.restore_movies` 连同原来的
ID、进度、标签、分类和资料一起放回。用户自己删除的不存。格式见 `mt_store::removed`，读写在 `src/removed.rs`。

- **影片任何时候都至少在一处。** 存档落盘之后才提交删除；存不进去就不删，返回 `archive_failed`。
- **恢复之后存档还在**，因为以后可能恢复一份没有这部影片的旧库。数据库取回过哪些，与插入在同一事务里记到 `config` 表的
  `scan.restore_movies`，`list` 和 `load` 跳过它们；换成旧库后这条记录也是旧的，于是又能取。
  同一部再次删除并完整存档后，以前取回过的那份才去掉。
- **删除没有提交成功的存档要去掉。** 启动后、失败后和每 24 小时，下一次写入之前先核对，库里有一模一样的就去掉；
  有差别的不去掉，那可能是恢复了更早的备份。
- **存档可能不属于现在的数据库**，因为核心备份只换 `browser.db`。所以恢复时先清掉那个 ID 名下残留的进度和标签；
  分类先按编号加创建时间认，再按名称认，都没有就新建；缺的列用默认值，多的列忽略。内容不放在内存里，每次重新读。
- **路径上已经有记录时**，只有空白的（`moves::is_blank`）让位。其余的要由扫描用 `replaces` 指明，先存档再删。
- **进度给了 `heir` 的也存档**，但不带进度，并标上 `is_progress_given`。
- **上限** `ServiceConfig::max_removed_bytes`（512 MiB），超过先删全部取回过的，再删最旧的一批，刚写的那批不删。

1 万部（每部约 6 KB，三万部的库，release，ext4）：清理约 2.3 秒，恢复 3～6 秒，列出 0.2 秒，用 `tests/removed_speed.rs` 复测。
`tests/removed_crash.rs` 反复杀掉真实进程后核对，也包括磁盘写满和只读。

## 快照与恢复

快照用独立的只读连接在线备份，不暂停写入，校验通过才改名到 `data/backups/` 里的目标。
快照和 `.pre-restore` 都是单个文件，但保留 WAL 文件头：旧版放好备份后才切到 WAL，从别的模式切换要独占数据库，会报 `database is locked`。
检查这种文件要用 `admin::open_image`（`immutable=1`），否则 SQLite 会在旁边建 `-shm`，目录只读时直接失败。

恢复期间所有写命令立即返回 `maintenance_in_progress`：

1. 候选复制成 `browser.db.restore-candidate`，在副本上迁移，与全新 schema 逐表比较，
   再给每张表试写一行并回滚（`admin/candidate.rs`）。
2. 在役库在线备份成 `browser.db.restore-undo` 并落盘。**这个文件存在就表示恢复没有完成**，下次启动先用它还原。
3. 候选经 SQLite Backup API 写进原文件。目标在 WAL 模式下，这是一个事务：中途失败自动回滚，其他进程的读连接不用关闭。
4. 确认可读写后，把 undo 改名为 `browser.db.pre-restore`（或删除）。这一步就是提交。

**在役库损坏时**（副本通不过 `integrity_check`，或 SQLite 读不了它）第 2～4 步换成 `admin/damaged.rs`：

- undo 是一个目录，里面是主文件、`-wal`、`-shm`、`-journal` 的原样副本。还原就是逐字节放回去，不要求它完好。
- 新内容直接写进原来的文件，不改名、不删除、也不截短 `-shm`，因为各模块的读连接还开着这些文件。
  写完清掉 `-shm` 的头并提交一次，它们才会丢掉记住的旧页。复制前必须先关掉自己的连接，否则会丢掉 SQLite 的文件锁。
- 提交是把目录改名为 `browser.db.damaged-<本地时间>`，路径在结果的 `damaged_path` 里。
  不管 `keep_backup` 都保留，不动 `.pre-restore`，也不自动清理。

启动时库就读不了，进程照样就绪（`/internal/ready` 带 `"damaged": true`），只接受 `admin.restore`，其余命令返回 `database_damaged`。
空的主文件没有 `-wal` 时按新库处理，与 Python 相同。磁盘放不下副本时返回 `disk_full`，什么都不改。

还原本身也失败时写连接保持关闭，进程退出，由 host 重启后完成第 2 步的还原。

`admin/restore_tests.rs` 和 `admin/damaged_tests.rs` 在每一步各做一次“失败”和一次“按当时磁盘上的文件重启”。
改动顺序时先改 `Step`。`tests/restore_damaged.rs` 用真实进程测旁边的读连接、随时被杀和磁盘不够。
