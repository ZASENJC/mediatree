# backup

备份下载、上传恢复和自动备份。行为基准是 `docs/rust-refactor/specs/backup.md`，数据库的快照与替换由
[`storaged`](../../services/storaged/README.md) 执行，本模块只调用 `admin.snapshot` 和 `admin.restore`（都在 `src/admin.rs`）。

## 备份

- 归档里是 `browser.db`、`covers/`、`stills/`，与 Python 相同（DIFF-002），两个版本可以互相恢复。
  设置（含登录账号）和上传的字体不在里面，`GET /api/backups` 的 `note` 向用户说明这一点。
- 完整备份另带 `removed/`，即扫描清理掉的影片的存档（DIFF-121），Python 恢复时会忽略它。
  在数据库快照前后各复制一次：中间恢复的影片只在前一次里，中间清理的只在后一次里，少复制哪次都会丢。
- 下载的备份不在服务器上留副本（DIFF-141）：核心备份的快照传完或中断后删除，进程被杀时下次启动删除。
- 完整备份的封面直接从数据目录读。下载途中有人开始恢复时，下载报错中断，不会给出新旧混合的归档。
- `browser.db` 一律来自快照，不直接复制正式库和它的 `-wal`。
- 自动备份的设置和上次结果存在 `data/backups/schedule.json`，文件名以 `mediatree_auto_` 开头。
  超出份数时只删这个前缀的文件。先写 `.partial-*`，校验后再改名。

## 恢复

数据库、封面和清理存档要么一起换成功，要么一起还原：

1. 上传、解包到 `data/.restore/<随机名>/`，检查上限、路径和文件头。这时没有动过任何数据。
2. 写日志 `journal.json`：换库前 `browser.db.pre-restore` 的修改时间与大小、已有的 `browser.db.damaged-*`，
   以及这次会新增的封面。
3. 换下的文件移到 `replaced/`，新文件移到原位，落盘。封面只换同名的；`removed/` 整个换掉，
   因为旧存档里的影片在恢复后的库里可能还在。
4. 调用 `admin.restore`。**storaged 把旧库改名为 `browser.db.pre-restore` 就是提交点**；旧库已损坏时
   改为新增一个 `browser.db.damaged-<时间>/`，`.pre-restore` 不变，所以两样都要比较。
5. 成功：日志改成 `restored`，换下的存档移到 `removed.pre-restore/`（只留最近一份），发布
   `database.restored`，确认收到后删除目录。失败：还原换下的文件，删除目录。

备份里没有 `removed/`、或只恢复 `.db` 时，现有的存档不动：恢复核心备份不能顺带失去它，重复的条目由 storaged 去掉。

| 中断的位置 | 怎样恢复 |
|---|---|
| 第 1 步 | 目录里没有日志，下次启动直接删除 |
| 第 2–4 步 | 等 `browser.db.restore-candidate` 和 `-undo` 消失（storaged 已了结），再看有没有提交：提交了按成功处理，没有就还原换下的文件 |
| 第 5 步 | 日志还在，下次启动重新发布事件；重复发布无害 |

等待期间其他备份和恢复最多等 30 秒，然后返回 503。界面在第 3、4 步之间会短暂看到新封面配旧数据库。
正在运行时手动删除 `browser.db.pre-restore` 会让第 4 步的判断失准。

数据库损坏时三种恢复方式都照常可用，下载和新建备份说明原因后拒绝，因为损坏的快照不能当备份。
损坏的旧库不自动清理，恢复成功的 `notice` 里写明文件夹名和大小。

## 测试

- `tests/interrupted.rs`、`tests/faults.rs` 起真实的 `mt-storaged`，在各步骤 `kill -9` 或写满磁盘。
  写满磁盘用 `unshare` 挂一个小的 tmpfs，系统不允许用户命名空间时跳过。
- `tests/damaged.rs` 用四种损坏的数据库走一遍每个接口。
- `tests/approved.rs` 按编号测已批准的差异改后的行为。
- `tests/roundtrip.rs` 需要 Python 版源码和装好依赖的解释器：`MT_PARITY_PYTHON=<目录> MT_PYTHON=<venv>/bin/python cargo test -p backup --test roundtrip`。
