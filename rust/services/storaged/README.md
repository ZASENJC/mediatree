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
- **写入限定在信封的媒体库内。** SQL 同时带库根和 ID 或路径；目录按字面匹配，区分大小写（DIFF-101）。
  扫描的路径必须在库根之下，且不含 `.`、`..` 和空段。一个媒体库不能放在另一个里面：界面建不出来，
  storaged 也不处理，外层的扫描会把内层的影片改到自己名下。
- **排队有上限。** 同时最多接纳 `MAX_WAITING_REQUESTS` 个请求。名额由写任务自己持有，调用方断开也要等它做完才归还。
- **审计在提交之后才写**，日志不含参数、令牌、密码和哈希。
- **删影片行只有** `scan.cleanup_missing`、`catalog.folder.delete`、`catalog.movie.delete` 和 `admin.migrate` 的一次性清理。
  影片 ID 不复用，误删会让观看记录永久失联。

## 快照与恢复

快照用独立的只读连接在线备份，不暂停写入，校验通过才改名到 `data/backups/` 里的目标。

恢复期间所有写命令立即返回 `maintenance_in_progress`：

1. 候选复制成 `browser.db.restore-candidate`，在副本上迁移，与全新 schema 逐表比较，
   再给每张表试写一行并回滚（`admin/candidate.rs`）。
2. 在役库在线备份成 `browser.db.restore-undo` 并落盘。**这个文件存在就表示恢复没有完成**，下次启动先用它还原。
3. 候选经 SQLite Backup API 写进原文件。目标在 WAL 模式下，这是一个事务：中途失败自动回滚，其他进程的读连接不用关闭。
4. 确认可读写后，把 undo 改名为 `browser.db.pre-restore`（或删除）。这一步就是提交。

还原本身也失败时写连接保持关闭，进程退出，由 host 重启后完成第 2 步的还原。

`admin/restore_tests.rs` 在每一步各做一次“失败”和一次“按当时磁盘上的文件重启”。改动顺序时先改那里的 `Step`。
