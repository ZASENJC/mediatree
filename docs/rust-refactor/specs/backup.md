# Spec B10 · 备份与恢复

- 规格探索者：B10（spec-explorer，独立 agent）
- 基线 commit：`7975fff6be395f3505728a189ac67b1c86ff1b74`（版本 `1.1.01`）
- 对应实现卡：E15（backup 模块）、D3（`admin.snapshot` / `admin.restore` 存储命令）
- 金标：`tools/golden/backup.py` → `fixtures/golden/backup/`（9 个文件）
- 状态：**已定稿，待 E15 / D3 实现者与契约负责人评审**；本文所有 DIFF 引用均为**已批准**条目（DIFF-002、DIFF-007），本文不自行批准任何新 DIFF

> **数据安全优先级最高的一张卡。** 本卡最重的结论不是"备份怎么打"，而是 **F-06 能在生产条件下把用户数据库写坏**：`POST /api/restore` 返回 `200 {"ok":true}` 的同时，`/api/movies` 已经开始 `500`，日志里是 `database disk image is malformed`（§4）。这是 DIFF-007 的实现范围依据，E15 / D3 必须按 §4.3 的清单逐条落地。

---

## 0. 六个关键问题的结论（先给答案）

### Q1 · core vs full 的精确差异

两个分支在 `api_backup()`（`backend/app/routers/backup.py:18-57`）里按 `backup_type` 二选一，**默认值是 `core`**（`:19` 的 `Query("core")`）。

| 维度 | `core` | `full` |
|---|---|---|
| 分支 | `:45-57` | `:28-43` |
| 生成方式 | `sqlite3.connect(db_path)` + `src.backup(dst)`（`:46-52`） | `tar.add(db_path, arcname="browser.db")`（`:31`） |
| 是否包含 WAL 里已提交数据 | **包含**（在线备份 API 读的是库的逻辑内容，会看到 WAL 中已提交的页） | **丢失**（只打包主库文件，`-wal` 从不入包） |
| 输出物 | `<data_dir>/backups/mediatree_backup_<%Y%m%d_%H%M%S>.db`，**落盘** | 无落盘，内存里拼 `tar.gz` |
| 响应 | `FileResponse`（`application/octet-stream`，`filename="mediatree_backup_<ts>.db"`，**带引号**） | `Response`（`application/gzip`，`content-disposition` 值**不带引号**） |
| 内容 | 仅数据库 | `browser.db` + `covers/` + `stills/` |
| 归档内 `browser.db` 的大小 | 等于 `sqlite3.backup` 产物（页大小 4096、`VACUUM` 过的形态） | 等于**当前磁盘上的主库文件字节数**，与 `-wal` 无关 |

**核心不可互换性**：`full` 的 `browser.db` 成员是"主库文件的字节快照"。实测（`backup_matrix.json → backup.full.with_uncheckpointed_wal`）：应用侧 `GET /api/categories` 能看到 `b10wal` 这一行，而同一个 `full` 归档解出来的库 `categories=0`、`user_data=0` —— **用户刚保存的播放进度和新建分类会静默丢失**，而备份返回 200。这就是 K-01 与 DIFF-002 的全部内容。

`core` 侧没有这个问题：同一时刻的 `core` 归档解出来 `categories=1`、`user_data=1`、`movies=24`、`integrity_check=ok`（`backup.core.with_uncheckpointed_wal`）。

### Q2 · full 备份的 tar 内容（完整清单）

`full` 只加**三项**，且都带 `if <dir>.exists()` 守卫（`:33-37`）：

| `arcname` | 来源 | 守卫 | 递归 |
|---|---|---|---|
| `browser.db` | `settings.db_path` = `<data_dir>/browser.db`（`config.py:88-89`） | `db_path.exists()`，否则 **404 `Database not found`**（`:21-22`） | — |
| `covers` | `settings.covers_dir` = `<data_dir>/covers`（`config.py:92-95`，**该 property 会顺手 `os.makedirs`**） | `covers.exists()` | 是（`tar.add` 递归） |
| `stills` | `<data_dir>/stills`（`:35`，硬编码拼接，**不走 settings**） | `stills.exists()` | 是（`tar.add` 递归） |

实测成员清单（金标 `backup_matrix.json → backup.full.initial → members`）：

```
browser.db      (file)
covers/         (dir)
stills/         (dir)
```

有内容时会展开成 `<dir>/`、`<dir>/<sub>/`、`<dir>/<sub>/<file>`（实测 9 个成员：`browser.db` + `covers/ab/` 下 2 个 jpg + `stills/continue/` + `stills/s1.jpg`）。

**明确不进包**（`data/` 下其它目录全部缺席）：`config.json`、`fonts/`、`logs/`、`backups/`、`releases/`、`updates/`、`scraper_plugins/`、`runtime.db`（Rust 新增）。也就是说**用户的配置、上传字体、更新状态都不在"完整备份"里**。`frontend/features/settings/Settings.tsx:995` 的文案"完整备份包含数据库 + 所有封面图片缓存"是准确的，不夸大。

`arcname` 不带前导 `./`，也不带父目录名，所以解包后的布局与 `data/` 同构——这正是 `_safe_restore_members()`（`:77-90`）只放行 `browser.db` / `covers/` / `stills/` 三个前缀的原因。

### Q3 · 内存问题：精确代码路径与估算

**代码路径**（`backend/app/routers/backup.py:28-43`）：

```
buf = io.BytesIO()                      # :29  ← 第 1 份：完整的 tar.gz 字节在堆上
with tarfile.open(fileobj=buf, mode="w:gz") as tar:   # :30
    tar.add(str(db_path), arcname="browser.db")        # :31  每个成员都被完整读入
    tar.add(str(covers_dir), arcname="covers")         # :34
    tar.add(str(stills_dir), arcname="stills")         # :37
buf.seek(0)                             # :38
return Response(content=buf.getvalue()) # :40  ← 第 2 份：getvalue() 再复制一次整包
```

三个内存放大点：

1. **`BytesIO` 收下整个 gzip 输出**（不可流式，`Response` 需要 `content` 是 `bytes`）；
2. **`buf.getvalue()` 返回副本**，不是视图 → 峰值至少是归档大小的 2 倍；
3. **`tar.add()` 逐成员整块读**：内部是 `copyfileobj` 到 gzip 压缩器，文件对象 + 压缩器缓冲都常驻，裁剪不掉。

**实测**（`memory.json`，三轮取中位数，`data/` 放 120 MiB 不可压缩载荷）：

| 指标 | 值 |
|---|---|
| `data_dir_bytes` | 125,829,120（120 MiB） |
| `archive_bytes` | 125,964,0xx（≈ 数据体积，gzip 对不可压缩载荷无收益） |
| `base_rss_mb` | 60.0 |
| `peak_rss_mb` | 465 – 525（三轮） |
| `delta_mb` | **405 – 464（中位数 447.8）** |
| `delta_over_data_ratio` | **3.4 – 3.9（中位数 3.73）** |

**估算公式**（与实测吻合）：

```
峰值增量 ≈ 1.0 × 归档字节 + 1.0 × getvalue() 副本 + 0.5~1.0 × 压缩器/文件缓冲
        ≈ (2.5 ~ 3.5) × 归档字节
归档字节 ≈ 数据库大小 + Σ(covers) + Σ(stills)     （JPEG 几乎不可压，取 1:1 最坏情形）
```

即 **120 MiB 数据 → 约 450 MiB 额外 RSS**；生产里 20 GiB 的封面缓存会直接 OOM。DIFF-002 要求 Rust 改成"在线备份 API 生成一致性快照 → 流式写出 tar.gz"，正是为了消掉这个系数。

> 一个**必须记住的陷阱**：`covers_dir` 是 property，读它就会 `os.makedirs`（`config.py:92-95`）。`full` 备份因此**一定**会创建 `covers/` 并把它打进包（实测 `backup.full.initial` 就带 `covers/` 空目录）。Rust 若改成"目录不存在就不入包"，成员清单会少一项——归档文件名/结构是 DIFF-002 明确要求"不变"的部分，必须保留这个副作用。

### Q4 · 恢复流程与 F-06 失效链路

**两条路由的分工**（都在 `routers/backup.py`）：

| 路由 | 入参 | `.db` 分支 | `.gz` 分支 | 成功响应 |
|---|---|---|---|---|
| `POST /api/restore`（`:100-138`） | JSON `{"path": "<data_dir> 内的 .db/.gz"}` | `:132-136` | `:112-130` | `{"ok":true,"message":"Database restored successfully"}`（`.db`）/ `"Full backup restored successfully"`（`.gz`） |
| `POST /api/restore/upload`（`:141-182`） | multipart `file` | `:172-175` | `:156-171` | `{"ok":true,"message":"Backup restored successfully"}`（**两条分支同一句**） |

`.db` 分支的**全部**逻辑就是三行（`:133-135`）：

```python
await close_db_pool()                                  # 只关池
shutil.copy2(backup_source, Path(settings.db_path))     # 覆盖主库文件
await _reset_database_pool()                           # _db_pool = None; await init_db()
```

`_reset_database_pool()`（`:93-97`）只做两件事：`db_module._db_pool = None` + `await init_db()`（= `init_schema(get_db)`）。

**F-06 的三条独立缺陷**（对应用户报告的两种症状）：

| # | 缺陷 | 证据 | 后果 |
|---|---|---|---|
| 1 | **只把 `_db_pool = None`**，没有"暂停写入"的租约/闸门 | `:93-97` | 任何持有 `get_db()` 的协程会**立即重新打开**数据库（`database.py:72-81`），拿到的是刚被覆盖的文件；同时旧连接不会被主动关闭（`close_db_pool` 只在 `_db_pool` 非空时 close） |
| 2 | **没暂停写入者**：扫描 / 刮削 / 进度保存全走 `get_db()`，没有检查"正在恢复" | `database.py:91-92`；调用方 `scanner.py`、`main.py:334` | 恢复过程中 / 恢复后，写入者继续写**同一个文件句柄**，SQLite 会把它写进被换掉的 inode 或新库 |
| 3 | **没处理 `-wal` / `-shm`** | `:132-136`（`.db`）、`:112-130`（`.gz`） | 旧库的 `-wal` 留在原地。若还有别的连接活着，SQLite 不会 checkpoint；新库起来时 `-wal` 被当成"新库的 WAL"应用 → 页内容错位 → `malformed` |

**症状 A（200 但库已坏）**——`f06_repro.json → min_hold`：

| 步骤 | 观察 |
|---|---|
| 恢复前 | `browser.db-wal` = 20,632 B；`integrity_check=ok`、`movies=24`、`categories=1`、`user_data=1` |
| `POST /api/restore` | `200 {"ok":true,"message":"Database restored successfully"}` |
| 恢复后 | `browser.db` 593,920 → 143,360（换库成功），但 **`-wal` 仍是 20,632 B**、`-shm` 仍是 32,768 B |
| `integrity_check`（副本上） | **`wrong # of entries in index idx_user_data_item`** |
| 读接口 | 全部 200，但 `movies=0`、`user_data` 里还留着 1 行 |

**症状 B（500 + `malformed`）**——`f06_repro.json → scan_restore`（真实 `/api/scan` 并发）：

| 步骤 | 观察 |
|---|---|
| 后台 `GET /api/scan`（41 个库目录、1107 个 mkv，扫描窗口足够长） | — |
| 150 ms 后 `POST /api/restore` | **`500 Internal Server Error`** |
| 扫描返回 | `200 {"total":24, ...}` |
| 恢复后 | `browser.db` 143,360（换库成功）、`-wal` 1,001,192 |
| `integrity_check` | `DatabaseError: database disk image is malformed` |
| 读接口 | `/api/movies`、`/api/categories`、`/api/folders`、`/api/detail/1`、`/api/review-queue`**全部 500** |
| 服务端日志 | `sqlite3.DatabaseError: database disk image is malformed` |

**症状 C（页大小不匹配 → 请求内部就 500）**——`f06_repro.json → page_size_mismatch`：恢复源是合法 sqlite 但 `page_size=1024`（旧库 4096）。`init_db()` 里 `PRAGMA journal_mode=WAL` 读到旧 WAL 的 4096 字节页头，抛 `database disk image is malformed`，恢复请求 500；之后 `data/` 处于"新库 + 旧 WAL"的半死状态（`integrity_check` = `*** in database main ***` + `free space corruption`）。

**关键结论（决定 DIFF-007 的实现范围）**：F-06 的触发条件**不是**"并发很激烈"，而是**"恢复时还有任何一条非池连接活着"**。生产里这种连接至少有三处，都不经过 `_db_pool`：

- `scraper_plugins.py:323-348` / `database.py:109-124`：`_enabled_scraper_plugin_exists_sync()` 每次调用新开同步 `sqlite3.connect`，刮削期间反复执行（F-02）；
- `routers/backup.py:46`：`core` 备份自己 `sqlite3.connect`；
- `db/migrations.py` 的 `init_schema(get_db)` 走池，但 `close_db_pool()` 之后 `_db_pool=None`，`init_db()` 会新建连接——若旧连接还没释放，就是"两条连接同时指向同一个文件"。

因此 Rust 的 `admin.restore` 必须做到（DIFF-007 原文）：**全局维护租约 → 暂停 scan 与 metadata 任务 → `integrity_check` + 表结构校验 → 原子替换 → 清理 `-wal`/`-shm` → 恢复写入**。缺任何一步都会重现上面的症状。

### Q5 · 安全解包：备份**不**存在 DIFF-055 的 symlink 漏洞（实测）

**结论先说**：`_safe_restore_members()`（`:77-90`）比 updater 的 `_safe_extract_tar()` 严，**符号链接、硬链接、设备节点一律拒绝**，实测无法写出目标目录。但它**没有**限制解压体积，zip 炸弹可以打进来（`archive_traversal.json → archive.compression_bomb`：51 KB 归档 → 50 MiB 落盘，膨胀比 1026.9）。

**校验规则逐条**：

| # | 规则 | 代码 | 失败响应 |
|---|---|---|---|
| 1 | 拒绝 `issym()` / `islnk()` / `isdev()` | `:82-83` | **400 `Unsupported backup member type`** |
| 2 | 名称里的 `\` 统一成 `/` | `:80` | — |
| 3 | `(data_root / name).resolve()` 必须在 `data_root.resolve()` 内 | `:81`、`:85-86` | **400 `Invalid backup archive path`** |
| 4 | 只放行 `browser.db`、`covers/`、`stills/` 前缀 | `:89-90` | 静默跳过（不报错） |
| 5 | 目录成员：`/api/restore` **不过滤** `isdir()`；`/api/restore/upload` 对 `covers`/`stills` **过滤 `not member.isdir()`** | `:120-127` vs `:164-169` | — |

比对 B9 的 `_safe_extract_tar()`（`updater.py:1007-1016`，DIFF-055）：那里**只校验 `member.name`**，随后直接 `tar.extractall(target)`，因此"先落一个指向外部的 symlink，再放 `link/escaped.txt`"可以把文件写出去。备份这边因为**先拒绝掉所有链接成员**，同样的攻击链在第一步就被挡住——实测 `archive.symlink_traversal` 返回 400 且 `outside_written=[]`。

**顺带发现的差异**：备份恢复用 `tar.extract(member, ...)` **逐个成员解包**（不是 `extractall`），且每个成员都重新走一遍校验，所以即便将来放宽链接检查也不会立刻退化成 `extractall` 式漏洞。但 **Python 3.12+ 的 `filter="data"` 在这里没有用**（项目用 3.11 + 3.12 双版本，且 `extract()` 的 filter 参数 3.12 才有），Rust 不需要移植"filter 兜底"，需要的是同等的**成员类型白名单**。

**没有防护的部分**（实测，全部记录在金标）：

| 攻击 | 实测结果 | 判定 |
|---|---|---|
| 路径穿越 `../outer` | 400 `Invalid backup archive path`，`outside_written=[]` | 挡住 |
| 绝对路径成员 | 400 `Invalid backup archive path` | 挡住 |
| **符号链接穿越**（`link -> /outside` + `link/x.txt`） | 400 `Unsupported backup member type` | **挡住**（与 DIFF-055 不同） |
| 硬链接 | 400 `Unsupported backup member type` | 挡住 |
| 纯 symlink 成员 | 400 `Unsupported backup member type` | 挡住 |
| **zip 炸弹**（50 MiB 零字节压到 51 KB） | **200，50 MiB 落盘到 `covers/bomb.bin`** | **未防**（无体积/数量上限） |
| 恢复源本身被换掉（TOCTOU） | `_validate_backup_path` 只 `resolve()` 一次，`shutil.copy2` 之前没有 fd 锁 | 未测（属实现细节，见 §6 D-04） |

### Q6 · `path` 参数的处理

`_validate_backup_path(file_path, allowed_suffixes)`（`:60-74`）规则：

| 步骤 | 条件 | 结果 |
|---|---|---|
| 1 | `not file_path`（空串 / 缺键 / `None`） | 400 `Backup file path required`（`:62-63`；`:102-104` 路由层还有一次同样的检查） |
| 2 | `p.suffix.lower()` 不在 `{".db",".gz"}` | 400 `Invalid backup file type: <suffix>`（**注意 `.gz` 只认这个后缀，`.tgz` 被拒**；`:65-66`） |
| 3 | `p.resolve()` 不在 `data_dir.resolve()` 内 | 400 `Backup file path is outside data directory`（`:68-71`） |
| 4 | `resolve()` / `is_relative_to` 抛 `OSError`/`ValueError` | 400 `Invalid backup file path`（`:73-74`） |
| 5 | 文件不存在 | 400 `Backup file not found`（`:107-108`） |

实测补充（`path_validation.json`，13 个用例）：

- **相对路径可用**：`path` 只要是相对进程 CWD 且 resolve 后落在 data 内就 200（`path.relative_inside_data`）。
- **`..` 字符串被拒**：`.../backups/../../outside.db` → 400 `outside data directory`（因为 `resolve()` 会先规范化）。
- **指向外部的符号链接被拒**：data 内 `link_to_outside.db → /outside.db` → 400 `outside data directory`（`:68` 的 `resolve()` 跟到了真身）。
- **`.DB` 大写后缀可以**（`p.suffix.lower()`），`dir_not_file`（路径是目录）落到后缀检查 → 400 `Invalid backup file type: `（**冒号后为空串，是原文的缺陷**｜A6 也录到了同一条 `backup.restore.bad-suffix`）。
- **`/etc/passwd` → 400 `Invalid backup file type: `**（先撞后缀，不是路径检查）。

**前端现状（A2 的结论复核）**：`POST /api/restore` **没有任何前端调用**。

| 前端位置 | 行为 |
|---|---|
| `frontend/sdk/api/endpoints.ts:326` `backupUrl(type)` | 只拼 `GET /api/backup?backup_type=` 的 URL |
| `frontend/features/settings/Settings.tsx:989,992` | `<a href={api.backupUrl(...)}>` 直接导航（**不带 `Authorization` 头**，即 K-03 / DIFF-003） |
| `frontend/features/settings/Settings.tsx:1015` | 唯一恢复入口：`fetch('/api/restore/upload')` + `FormData` + `Bearer` |

所以 `POST /api/restore`（JSON `path`）是**纯 API / 脚本用**的：浏览器既拿不到服务器路径，也没有 UI 能选。契约仍需完整实现（A6 语料有 4 条样本），但**不需要为它加前端**。

---

## 1. 范围

### 1.1 Python 来源（函数级，附 file:line）

| 文件 | 函数 / 常量 | 行 | 本卡用途 |
|---|---|---|---|
| `backend/app/routers/backup.py` | `api_backup()` | 18-57 | `GET /api/backup`，core / full 两条分支 |
| 同上 | `_validate_backup_path()` | 60-74 | `path` 参数的全部校验 |
| 同上 | `_safe_restore_members()` | 77-90 | 归档成员的类型与路径校验 |
| 同上 | `_reset_database_pool()` | 93-97 | F-06 的核心：只置空 `_db_pool` |
| 同上 | `api_restore()` | 100-138 | `POST /api/restore` |
| 同上 | `api_restore_upload()` | 141-182 | `POST /api/restore/upload` |
| `backend/app/database.py` | `_db_pool` / `get_db_pool()` / `close_db_pool()` / `get_db()` / `init_db()` | 8、72-96 | 恢复前后连接池的生命周期；F-06 的"重新打开"路径 |
| 同上 | `upsert_movie()` | 181-... | 并发写入者走的就是它（金标用它模拟扫描） |
| `backend/app/config.py` | `data_dir` / `db_path` / `covers_dir` | 54、88-89、92-95 | 路径来源；`covers_dir` 是**会 `makedirs` 的 property** |
| `backend/app/security.py` | `AuthMiddleware` 白名单 | 26-47 | 三条路由都需要 app 鉴权（不在公开白名单） |
| `backend/app/db/migrations.py` | `init_schema()` | 全 | `_reset_database_pool()` 会调它；页大小不匹配时在这里抛 `malformed` |
| `backend/app/main.py` | `lifespan` / `run_startup_scan` | 55-104 | 启动时会 `DELETE FROM movies WHERE media_root=''`（DIFF-009），与恢复无直接关系但会影响 `movies` 计数 |
| `frontend/sdk/api/endpoints.ts` | `backupUrl()` | 326 | 仅 GET |
| `frontend/features/settings/Settings.tsx` | 备份 UI / 上传恢复 | 986-1035 | 唯一前端调用方（`/api/restore/upload`） |

### 1.2 前端调用方

- `GET /api/backup?backup_type=core|full`：两个 `<a href>`（`:989`、`:992`），**会有 401**（DIFF-003 已批准，由 C5/F5 修）。
- `POST /api/restore/upload`：`:1015`，`fetch` + `FormData` + `Authorization: Bearer`。
- `POST /api/restore`：**无调用方**。

### 1.3 不在本规格范围内

- 浏览器端备份下载的 token 签发与网关校验（DIFF-003，C5 / F5）。
- `data/backups/` 的清理策略（不存在任何清理逻辑；不属于本次行为契约）。
- 应用包 / 镜像更新（B9 / E16）。
- `runtime.db` 与任务表（part of C6）；本规格只声明 `admin.snapshot` / `admin.restore` 需要"全局维护租约"这个前置条件。

---

## 2. 对外接口

三条路由**全部需要 app 鉴权**（`security.py:26-47` 的公开白名单不含任何一条）；未鉴权 → 401 `{"detail":"Unauthorized"}`。

### 2.1 `GET /api/backup?backup_type=core|full`

| 项 | 内容 |
|---|---|
| Query | `backup_type: str = "core"`。**只判 `== "full"`**，其它任何值（含 `FULL`、`full `、空串）都走 `core` 分支（`:28`） |
| 成功（core） | 200，`application/octet-stream`，`content-disposition: attachment; filename="mediatree_backup_%Y%m%d_%H%M%S.db"`（**带引号**），`accept-ranges: bytes` + `etag` + `last-modified`（`FileResponse` 自带） |
| 成功（full） | 200，`application/gzip`，`content-disposition: attachment; filename=mediatree_full_%Y%m%d_%H%M%S.tar.gz`（**不带引号**） |
| 404 | `{"detail":"Database not found"}`（`:21-22`，`db_path` 不存在；**在创建备份目录之前**） |
| 401 | `{"detail":"Unauthorized"}`（中间件） |
| 副作用 | core：在 `<data_dir>/backups/` 新建一个 `.db`（**永久保留，无清理**）；full：读 `covers_dir` 会创建 `<data_dir>/covers/`（`config.py:92-95`） |

时间戳格式是 `datetime.now().strftime("%Y%m%d_%H%M%S")`（`:26`）——**本地时区**，不是 UTC。金标里归一化成 `${TS}`。

### 2.2 `POST /api/restore`（JSON）

| 项 | 内容 |
|---|---|
| Body | `{"path": "<str>"}`；`data: dict` 直接透传（`:101`），**缺 body 时 FastAPI 返回 422** |
| 400 | `Backup file path required` / `Invalid backup file type: <suffix>` / `Backup file path is outside data directory` / `Invalid backup file path` / `Backup file not found` / `Invalid backup file`（最后一条在 `:138`，实际**不可达**：后缀已经在 `_validate_backup_path` 里限死为 `.db`/`.gz`） |
| 200（`.db`） | `{"ok":true,"message":"Database restored successfully"}` |
| 200（`.gz`） | `{"ok":true,"message":"Full backup restored successfully"}` |
| 500 | 恢复后 `init_db()` 失败（页大小不匹配、旧 WAL 污染、`database is locked`）——**F-06 的症状** |
| 副作用 | 覆盖 `browser.db`；`.gz` 还会写 `covers/`、`stills/`；**不清理 `-wal`/`-shm`** |

### 2.3 `POST /api/restore/upload`（multipart）

| 项 | 内容 |
|---|---|
| Body | `file: UploadFile`；**缺失时 `file` 为 `None` → 400 `No file uploaded`**（注意不是 422，`:142-144`） |
| 400 | `No file uploaded` / `Invalid file type, expected .db or .tar.gz`（后缀取自 `Path(file.filename).suffix`，**大小写敏感**：`.DB` 会被拒） |
| 200 | `{"ok":true,"message":"Backup restored successfully"}`（`.db` 与 `.gz` **同一句**，与 `/api/restore` 的 `.gz` 文案不同） |
| 500 | `.db` 内容不是 sqlite（`shutil.copy2` 之后 `init_db()` 炸）；`.gz` 不是 tar（`tarfile.open` 炸） |
| 临时文件 | `tempfile.NamedTemporaryFile(suffix=suffix, delete=False)`（`:150`），`finally` 里 `unlink()`，异常吞掉（`:176-180`） |
| 副作用 | 与 `/api/restore` 相同，**但没有 `_validate_backup_path` 的路径检查**（上传的字节直接落临时文件，天然不涉及路径） |

实测边界（`upload_validation.json`）：

| 输入 | 结果 |
|---|---|
| 无文件 | 400 `No file uploaded`，库不受影响（`integrity_check=ok`） |
| `backup.txt` / 无后缀 / `backup.tgz` | 400 `Invalid file type, expected .db or .tar.gz` |
| `backup.db` 内容是 `"not a database at all"*100` | **500**，`browser.db` 已被覆盖成 2100 字节垃圾（**不可恢复**） |
| `backup.tar.gz` 是伪造 gzip | **500**，库已被 `close_db_pool()` 之后什么都没换 |
| `backup.db` **0 字节** | **200**！`shutil.copy2` 了一个空文件，`init_db()` 在空库上重建 schema，`movies=0` |

> 上表后两条是重要的数据安全缺陷：**恢复失败时库已经被破坏**，没有回滚点、没有"先校验再替换"。DIFF-007 的"先 `integrity_check` 再原子替换"就是在修这个。见 §6 D-01。

---

## 3. 内部逻辑

### 3.1 `GET /api/backup` 分支表

| # | 条件 | 结果 | 证据 |
|---|---|---|---|
| 1 | `db_path.exists()` 为假 | 404 `Database not found` | `:21-22` |
| 2 | `backup_dir.mkdir(parents=True, exist_ok=True)` | 创建 `<data>/backups/` | `:24-25` |
| 3 | `backup_type == "full"` | 走 full 分支（`io.BytesIO` + `tarfile.open(fileobj=buf, mode="w:gz")`） | `:28-43` |
| 4 | full & `covers.exists()` | `tar.add(covers, arcname="covers")` | `:33-34` |
| 5 | full & `stills.exists()` | `tar.add(stills, arcname="stills")` | `:36-37` |
| 6 | 其余（含 `backup_type=""`、`"CORE"`、`"full "`） | core 分支：`sqlite3.connect` + `src.backup(dst)`，**先 `dst.close()` 再 `src.close()`** | `:45-52` |
| 7 | core 成功 | `FileResponse(path, media_type="application/octet-stream", filename=...)` | `:53-57` |

- core 分支的 `try/finally` 只保证连接关闭；`src.backup(dst)` 失败时**已创建的 `dst` 文件会留在 `backups/`**（无清理）。
- full 分支**没有 `try/finally`**：`tar.add` 中途抛异常（权限、符号链接环）会直接 500，`buf` 随栈回收。

### 3.2 `POST /api/restore` 分支表

| # | 条件 | 结果 | 证据 |
|---|---|---|---|
| 1 | `not data.get("path")` | 400 `Backup file path required` | `:102-104` |
| 2 | `_validate_backup_path` 失败 | 400（六种文案见 §2.2） | `:106`、`:60-74` |
| 3 | `not backup_source.exists()` | 400 `Backup file not found` | `:107-108` |
| 4 | `suffix == ".gz"` | `close_db_pool()` → 逐成员解包 → `finally: _reset_database_pool()` | `:112-130` |
| 5 | `.gz` 内成员 `browser.db` | `tar.extract(member, data_root)` | `:118-119` |
| 6 | `.gz` 内成员 `covers*` | `covers_dir.mkdir(parents=True, exist_ok=True)` 后 `tar.extract` | `:120-123` |
| 7 | `.gz` 内成员 `stills*` | `stills_dir.mkdir(...)` 后 `tar.extract` | `:124-127` |
| 8 | `suffix == ".db"` | `close_db_pool()` → `shutil.copy2` → `_reset_database_pool()` | `:132-136` |
| 9 | 其它后缀 | 400 `Invalid backup file`（**不可达**，见 §2.2） | `:138` |

**`_reset_database_pool()` 的精确语义**（`:93-97`）：

```python
from .. import database as db_module
db_module._db_pool = None     # 只置空引用，不 close 任何东西
await init_db()               # = init_schema(get_db) → get_db() 会新建连接
```

注意：`db_module._db_pool = None` **不调用 `close()`**。如果此时有协程正持有旧连接对象，它继续可用（这就是症状 A 的机制）；`close_db_pool()` 在 `.gz`/`.db` 分支开头**确实**调用了，但它只关"当前池里那一条"，关不到别的连接。

### 3.3 `_validate_backup_path` 规则表

见 §0 Q6（含 13 个实测用例）。补充：

- `Path.is_relative_to` 是 Python 3.9+ 的 API；`resolve()` 默认 `strict=False`，**不存在的路径也能 resolve**，所以"不存在"要在第 5 步单独判。
- 后缀检查用 `p.suffix.lower()`：`.DB` 通过、`.db.gz` 通过（suffix 是 `.gz`）、`.tgz` 不通过。
- 该函数返回 `real`（resolve 后的绝对路径），调用方直接用它做 `exists()` / `copy2`——**存在 TOCTOU 窗口**（校验与使用之间路径被替换）。见 §6 D-04。

### 3.4 `_safe_restore_members` 规则表

见 §0 Q5。补充两点：

- 它是个**生成器**，`raise HTTPException` 发生在迭代时（`for member in ...`），所以 400 响应是在**已经 `close_db_pool()` 之后**发出的（`:113` 在 `:117` 之前）。也就是说**非法归档也会让连接池被关掉并重建**——这一点对 Rust 的实现顺序有直接影响：校验必须在暂停写入**之前**完成，否则非法归档会白白打断服务。
- `member.name` 为空串时会 `(data_root / "").resolve() == data_root`，`is_relative_to` 为真 → 通过路径检查，然后被前缀过滤掉（三选一都不匹配）。

### 3.5 默认值与常量

| 常量 / 默认值 | 值 | 出处 | 是否对外可配 |
|---|---|---|---|
| `backup_type` 默认 | `"core"` | `:19` | 是（query） |
| 允许的后缀 | `{".db", ".gz"}` | `:106` | 否（内部策略） |
| 上传允许的后缀 | `{".db", ".gz"}`（`Path(filename).suffix`，大小写敏感） | `:147` | 否 |
| 文件名时间戳 | `%Y%m%d_%H%M%S`，**本地时区** | `:26` | 否 |
| 备份落盘目录 | `<data_dir>/backups/` | `:24` | 否 |
| 归档内成员白名单 | `browser.db` / `covers/` / `stills/` | `:89` | 否 |

### 3.6 并发与锁

- **没有任何锁**。三条路由都直接操作文件，与扫描/刮削完全无协调。
- `close_db_pool()`（`database.py:84-88`）没有并发保护：两个 restore 同时进来，第二个看到的 `_db_pool` 可能已经是新的。
- `api_restore_upload` 的临时文件用 `delete=False` + `finally unlink`，但**没有互斥**：两次上传用两个不同的临时文件，最终覆盖同一个 `browser.db`，后写的赢。
- 恢复与 `run_startup_scan()`（`main.py:76-104`）之间也没有协调；启动扫描如果正在跑，恢复会把它的写入打断。

### 3.7 时间与时区

- 备份文件名用**本地时区**（`datetime.now()`）。金标归一化为 `${TS}`。
- 归档内成员的 mtime 由 `tar.add` 取自文件系统（真实 mtime），因此**同一个数据库两次 `full` 备份的字节不同**（tar 头里有 mtime + gzip 头有 MTIME 字段）。这也是 DIFF-002 说"忽略 tar 文件本身的字节差异，解包后比较数据库导出"的原因。

---

## 4. F-06 的最小复现清单（E15 / D3 直接照做）

### 4.1 三个形态与判定标准

全部由 `tools/golden/backup_f06.py` 自动执行，结果写入 `fixtures/golden/backup/f06_repro.json`。

| 形态 | 前置条件 | 触发 | 期望（Python 现状） | 判定字段 |
|---|---|---|---|---|
| `min_hold` | ① 池已打开过；② **另有一条非池连接保持打开**；③ 有未 checkpoint 的 WAL（`POST /api/progress` + `POST /api/categories`） | `POST /api/restore {"path": <data>/backups/empty.db}` | 200 但库已坏 | `wal_preserved_after_restore=true`、`integrity_degraded=true` |
| `scan_restore` | ① 媒体根已注册；② 41 个库目录 / 1107 个 mkv；③ 有非池连接 | 后台 `GET /api/scan`，150 ms 后 `POST /api/restore` | **restore 500**，扫描结束后所有读接口 500 | `read_api_500_after=true`、`integrity_degraded=true`、`malformed_in_log=true` |
| `page_size_mismatch` | ① 有未 checkpoint 的 WAL；② 有非池连接；③ 恢复源 `page_size=1024`（旧库 4096） | `POST /api/restore` | 200 但 `integrity_check` 出现 `free space corruption`，`/api/folders` 500 | `malformed_in_log=true`、`integrity_check != ok` |

### 4.2 Rust 侧的验收断言（E15 照抄）

1. **恢复期间拒绝写入**：`admin.restore` 开始时取得全局维护租约，`scan` / `metadata` 的任务进入 `paused`；恢复结束后 release，任务从检查点继续。
2. **恢复后 `-wal` / `-shm` 必须不存在或为 0 字节**：替换完成后显式删除 `browser.db-wal` / `browser.db-shm`，再打开新连接。
3. **恢复前必须校验上传源**：`PRAGMA integrity_check` == `ok`，且 `sqlite_master` 里的表集合是当前 schema 的超集；`page_size` 与当前库不同时必须拒绝（返回 400，而不是把库弄坏）。
4. **失败不破坏现库**：先写到 `browser.db.restore-tmp`，校验通过后 `rename` 覆盖；任何一步失败都保留原库。**对照 Python 的 `upload.db 内容是垃圾 → 500 且库已被覆盖`**（§2.3 表倒数第二行）。
5. **`min_hold` 场景必须不再复现**：即使在恢复窗口内有只读连接存在，`integrity_check` 也保持 `ok`。
6. **`-shm` 不能留**：`integrity_check` 在"db + 旧 wal"副本上必须为 `ok`。

### 4.3 复现脚本

```bash
MT_NET_OFFLINE=1 python3.11 -I tools/golden/backup_f06.py --out /tmp/b10-f06/
# 三个形态的 verdict 全部按上表出现 → 复现成功
```

`--forms min_hold,scan_restore,page_size` 可以只跑其中一个。

---

## 5. 数据读写

### 5.1 读

恢复相关**没有 SQL**：`_safe_restore_members` 只读 tar 元数据；`_validate_backup_path` 只读文件系统元数据。`init_db()` → `init_schema()` 会读 `sqlite_master` 并执行幂等 `ALTER TABLE`（`db/migrations.py`）。

`GET /api/backup` 的 core 分支读的是 **SQLite 逻辑内容**（`sqlite3.Connection.backup` 语义），不是文件字节——这保证了一致性快照（含 WAL 中已提交页）。

### 5.2 写

| 操作 | 目标 | 语义 |
|---|---|---|
| core 备份 | `<data>/backups/mediatree_backup_<ts>.db` | 新建 |
| full 备份 | 无（内存） | 只读 |
| `.db` 恢复 | `<data>/browser.db` | `shutil.copy2` **覆盖**（保留 mode/mtime） |
| `.gz` 恢复 | `<data>/browser.db`、`covers/**`、`stills/**` | `tar.extract` 逐成员覆盖 |
| 恢复后 | `_db_pool = None` → `init_db()` 重建连接、跑迁移 | 见 §3.2 |

### 5.3 storaged 命令草案（D3）

| 命令 | 入参 | 所有者 | 租约 | 语义 |
|---|---|---|---|---|
| `admin.snapshot` | `{dest: <path>, include_artwork: bool}` | backup | **全局维护租约** | 用 SQLite 在线备份 API 生成一致性快照到 `dest`；`include_artwork` 时在**流式**打包阶段读 `covers/`、`stills/`（不进 storaged 内存） |
| `admin.restore` | `{src: <path>, verify: bool}` | backup | **全局维护租约** | 暂停写入 → 在**副本**上跑 `integrity_check` + 表结构校验 + `page_size` 比对 → 原子替换 → 删除 `-wal`/`-shm` → 恢复写入 |

两个命令都要求 `drain.mode = tasks`（`03-contracts.md` §2：backup 在执行任务期间视为 `restart-only`），且必须在 `backup` 模块的 `module.json` 里声明 `hot_swap: "restart-only"`。

---

## 6. 边界与异常

### 6.1 可疑行为（先登记，批准前按 Python 原样实现）

| # | 现象 | 证据 | 建议 | DIFF |
|---|---|---|---|---|
| D-01 | **恢复失败会先把现库破坏掉**：`.db` 分支先 `close_db_pool()` 再 `shutil.copy2`，`init_db()` 失败时没有回滚；上传垃圾内容 → 500 且 `browser.db` 已被覆盖成 2100 字节 | `:132-136`、`:172-175`；`upload_validation.json → upload.db_not_sqlite` | 先校验后替换（`restore-tmp` + `rename`），失败保留原库 | **已由 DIFF-007 覆盖**（"校验上传的库 → 原子替换"） |
| D-02 | **零字节 `.db` 被当成合法恢复源**：`copy2` 一个空文件，`init_db()` 在空库上重建 schema，返回 200 | `upload_validation.json → upload.empty_db` | 拒绝 `< 100` 字节且不是 sqlite 的文件（`PRAGMA schema_version` 或 magic header 检查） | **DIFF-007 覆盖**（`integrity_check` 会判空文件为 `file is not a database`） |
| D-03 | **zip 炸弹不设上限**：51 KB 归档解出 50 MiB | `archive_traversal.json → archive.compression_bomb`（`landed_bytes=52428800`） | 解压前累计 `member.size`，超过阈值（建议 `max(1 GiB, 现有 data/ 体积 × 2)`）直接 400；同时限制成员数量（防 100 万个空文件） | 新增，见 §6.2 |
| D-04 | **TOCTOU**：`_validate_backup_path` `resolve()` 之后到 `shutil.copy2` 之间路径可被替换 | `:106` → `:134` | Rust 用 `open(O_NOFOLLOW)` + `fstat` 校验，或直接 read 到临时文件再校验内容 | 新增，见 §6.2 |
| D-05 | **`.gz` 恢复在非法归档时也会 `close_db_pool()`**：校验发生在迭代时（生成器），失败时池已被关；`finally` 里 `_reset_database_pool()` 又建回来 | `:113` → `:117` | 先完整校验成员清单，再进入"暂停写入"阶段 | 新增，见 §6.2 |
| D-06 | **`.gz` 恢复不清理 `-wal`/`-shm`**（与 `.db` 分支同病） | `:112-130` | 同 DIFF-007 | 已由 DIFF-007 覆盖 |
| D-07 | **`/api/restore` 与 `/api/restore/upload` 的 `.gz` 成功文案不同**：`"Full backup restored successfully"` vs `"Backup restored successfully"` | `:130` vs `:182` | 保留（前端只判 `ok`，文案不参与逻辑） | 无 |
| D-08 | **`backups/` 永不清理**：每次 core 备份留一个 `.db`，无 TTL、无数量上限 | `:45` | Rust 增加保留策略（建议保留最近 N=10 个 + 总大小上限），需要用户批准 | 新增，见 §6.2 |
| D-09 | **`backup_type` 只认精确的 `"full"`**：`"Full"`、`"FULL"`、`"full "` 都静默降级成 core | `:28` | 保留（避免与前端 `?backup_type=full` 的既有调用冲突；加大小写兼容会改变行为） | 无 |
| D-10 | **`Invalid backup file type: `（冒号后空串）**：路径是目录或无后缀时文案残缺 | `:66`；`path_validation.json → path.no_suffix`、`path.dir_not_file` | 保留原文（A6 语料已录制，DIFF 未批准前逐字保留） | 无 |
| D-11 | **`_reset_database_pool()` 不 `close()` 旧连接**：只置空引用 | `:93-97` | Rust 没有等价的"池"概念，`mt-store` 用显式连接生命周期；关键是"替换前确保所有读连接已排空" | 已由 DIFF-007 覆盖 |
| D-12 | **`covers_dir` property 会 `os.makedirs`**：`full` 备份因此总是包含 `covers/`（即使原本不存在） | `config.py:92-95`；`backup_matrix.json → backup.full.initial` 成员含 `covers/` | 保留（DIFF-002 要求归档结构不变） | 无 |

### 6.2 需要新 DIFF 的三条（本文**不**自行批准）

| 建议编号 | 标题 | 优先级 | 说明 |
|---|---|---|---|
| DIFF-0xx | 解包体积与成员数量上限 | **HIGH（资源耗尽）** | Python 无任何上限（D-03 实测 1026× 膨胀）。Rust 必须设上限，否则恢复接口是 DoS 面。属于"新增防护"，不改变正常路径响应。 |
| DIFF-0xx | 恢复源内容校验（拒绝零字节 / 非 sqlite / 页大小不符） | **CRITICAL（数据损坏）** | 严格说已被 DIFF-007 的"校验上传的库"覆盖，但 DIFF-007 没写明"页大小不符要拒绝"，建议在 E15 的验收里显式补一条。 |
| DIFF-0xx | `backups/` 保留策略 | MEDIUM | 现状是无限增长；属于新增行为，需用户确认保留数量。 |

### 6.3 文件或挂载缺失

| 场景 | 现状 | Rust 目标 |
|---|---|---|
| `browser.db` 不存在 | 备份 404 `Database not found`；恢复不检查（`shutil.copy2` 会创建） | 保持一致 |
| `data_dir` 不存在 | `backup_dir.mkdir(parents=True)` 会创建它；`init_db()` 也会 | 保持一致 |
| `covers/` 不存在 | full 备份的 `covers.exists()` 为假 → 不入包（但 `settings.covers_dir` 的 property 副作用会先创建它！） | **注意**：读 `covers_dir` 的瞬间目录就被创建了，所以 `if covers_dir.exists()` **恒为真**。Rust 若直接 `stat` 而不走 property，行为会变 |
| `stills/` 不存在 | 确实不入包（`:35` 是普通拼接，无 makedirs） | 保持一致 |
| 权限不足 | `tar.add` / `copy2` 抛 `PermissionError` → 500 | 返回 500 但**不得**留下半成品（Rust 用临时文件 + rename） |
| 磁盘满 | `tar.add` 写入 `BytesIO` 不占磁盘；core 的 `sqlite3.backup` 会写一半 | 保证失败时删掉半成品 |

---

## 7. 金标说明

### 7.1 生成命令

```bash
MT_NET_OFFLINE=1 python3.11 -I tools/golden/backup.py --out fixtures/golden/backup/
```

`tools/golden/backup.py` 依次调用：

| 脚本 | 产出 | 场景数 |
|---|---|---|
| `backup_matrix.py` | `backup_matrix.json`、`restore_matrix.json`、`f06.json`、`archive_traversal.json`、`path_validation.json`、`upload_validation.json` | 4 + 4 + 1 + 7 + 13 + 7 = **36** |
| `backup_f06.py` | `f06_repro.json` | 3 个形态 |
| `backup_memory.py` | `memory.json` | 3 轮取中位数 |

依赖：`backend/`（冻结 Python）、`fixtures/db/golden.db`、`fixtures/upstream/`（回放表，虽然备份流程不出网，但启动 `app.main` 会构造 httpx 客户端）、`/bin/ps`（内存测量）。

### 7.2 输入集合

| 输入 | 选取理由 |
|---|---|
| `fixtures/db/golden.db`（593,920 B，24 个 movies 行） | A5 已审核的金标库：有真实 rowid、有 `user_data`、有索引，能暴露 `wrong # of entries in index` 这类页级错误 |
| 临时 data 目录（每个场景一份） | 隔离；主仓库 `data/` 零触碰 |
| "合法但空"的恢复源（`rebuild_empty()`，可选 `page_size`） | 空库最容易看出"旧 WAL 被套上去"；`page_size` 变体专门打 `PRAGMA journal_mode=WAL` 的失败路径 |
| 恶意归档（6 种） | `../` / 绝对路径 / symlink / hardlink / only-symlink / zip 炸弹 |
| 120 MiB 不可压缩载荷（内存） | `sha256` 计数器流，gzip 压不动，逼出真实的 `BytesIO` 峰值 |

### 7.3 输出文件（9 个）

| 文件 | 内容 |
|---|---|
| `MANIFEST.json` | 基线 commit、生成器、输入 sha256、每个文件的 sha256 |
| `backup_matrix.json` | core/full × (初始 / 有未 checkpoint WAL) |
| `restore_matrix.json` | 恢复 × (无写入 / 有 WAL / 并发写入 / 并发写入后继续写) |
| `f06.json` | F-06 在恢复矩阵里的那一条（带 `integrity_before` / `after` / 读接口） |
| `f06_repro.json` | **本卡最重要的产出**：三个最小复现形态 |
| `archive_traversal.json` | 6 种恶意归档 + 事后库状态 |
| `path_validation.json` | 13 个 `path` 校验用例 |
| `upload_validation.json` | 7 个上传边界用例 |
| `memory.json` | 内存峰值分档（原始 RSS 不入金标，见下） |

### 7.4 两次生成的 sha256

两次**完整**执行（`rm -rf fixtures/golden/backup/` 后重新跑总入口），8 个数据文件逐字节一致：

| 文件 | sha256（两次相同） | 字节 |
|---|---|---|
| `backup_matrix.json` | `96f12be1c309539adb0434b8c99e26248e4f833f9314bdd814fd5be2f9437630` | 3,137 |
| `restore_matrix.json` | `26abb911e7163ff252af3d7868b437722abb4f7512a85ebd7a5f1c16af06cff6` | 4,990 |
| `f06.json` | `baf7213f3cd51a2ff7356f2e31bc7cd4cfdf8b7f8219f4c4a52b7b947fdfb531` | 2,239 |
| `f06_repro.json` | `074c939ab98e3cc614c705ed171dabf67c99c2f12d6a074b3931d35a5bf265b4` | 6,720 |
| `archive_traversal.json` | `ca2d0f4e558680f60fa456c7127a0e90e4f64de284ae17abc65429118b975802` | 3,895 |
| `path_validation.json` | `adca01662a2c2193c3294fa297ed17821e834ef4466deed1ae120663e9615ecc` | 5,833 |
| `upload_validation.json` | `ecd85c76636580f06f2e4684595c66d1b40c45a7927b4c7b5062117a39acdc2a` | 4,213 |
| `memory.json` | `d21605dc2ee35a71a6cf0456783a84a56bea2cffe1adc1f6681cd2a7701ce542` | 382 |

`MANIFEST.json` 里记录的是同一组值（由 `tools/golden/backup.py` 生成时计算）。

### 7.5 确定性措施

按 A10 的 DIFF-012 口径，以下内容**不入金标**或先归一化：

| 不稳定源 | 处理 |
|---|---|
| `content-disposition` 里的 `%Y%m%d_%H%M%S` | 归一化为 `${TS}` |
| 响应体里的 `created_at` | 归一化为 `${DATETIME}` |
| 临时 `DATA_DIR` / `WORKDIR` 路径 | 归一化为 `${WORKDIR}`（含 `/private/var` → `/var` 折叠） |
| `date` / `last-modified` / `etag` 响应头 | 丢弃 |
| `tar.gz` 的字节（gzip 头带 mtime、tar 头带文件 mtime） | 只记录成员清单与长度量级（`10^N`） |
| 并发场景的行数 / WAL 字节数 / 写入成功次数 | 只记录布尔（`wal_present`、`empty_result`、`writer_can_still_write`、`integrity_check`） |
| 内存测量的原始 RSS | 只记录比值区间（`3.5-5.0`）与 `archive_within_1pct_of_data` |

已验证：**同一台机器连续两次生成，8 个 JSON 逐字节一致**（memory 的第一版记录了原始 RSS，两次差 3 MB，已改为分档；这是必须记住的教训）。

### 7.6 金标如何被 Rust 消费

| 金标 | E15 / D3 的用法 |
|---|---|
| `backup_matrix.json` | `admin.snapshot` 的归档成员清单必须与 `members` 一致；`extracted_integrity` 必须包含 `categories=1`、`user_data=1`（DIFF-002 的核心断言） |
| `restore_matrix.json` | 恢复后的 `integrity_check` 必须为 `ok`；`reads_after` 的状态码必须一致 |
| `f06_repro.json` | **反向断言**：Rust 实现后这三个 `verdict` 必须全部为 `false`（Python 为 `true`）。这是 DIFF-007 的验收门 |
| `archive_traversal.json` | 6 种恶意归档的状态码与 `outside_written=[]` 必须一致；`compression_bomb` 在 Rust 侧应变成 400（新 DIFF） |
| `path_validation.json` / `upload_validation.json` | 逐条比对状态码 + `detail` 原文 |
| `memory.json` | `admin.snapshot` 的峰值 RSS 增量与数据体积的比值必须 **< 0.2**（Python 是 3.7）。这一条由 08-verification 的基准方法采集 |
