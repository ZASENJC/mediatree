# 09 · 修复差异清单（DIFF Registry）

按 ADR-002，Rust 实现与 Python 基线之间**只允许**存在本表中状态为“已批准”的差异。contract-harness 通过 `contracts/diff-rules.yaml` 中引用的 DIFF 编号放行差异；没有登记的差异一律视为缺陷。

- **新增条目**：任何人都可以提交，状态先写为“待批准”，由总协调审批。
- **批准前**：一律按 Python 原有行为实现。
- **字段说明**：编号、标题、来源（证据所在的 F / K 编号）、Python 行为、Rust 行为、对外影响、对比规则、负责的任务卡、状态。

| 编号 | 标题 | 来源 | Python 行为 | Rust 行为 | 对外影响 | 对比规则 | 任务卡 | 状态 |
|---|---|---|---|---|---|---|---|---|
| DIFF-001 | Range 解析符合规范 | K-02 | `bytes=-N` 返回 500；反向范围得到负长度；终点不裁剪；多段范围解析错误 | 后缀范围按最后 N 字节返回；`start>end` 或 `start>=size` 时返回 416 并带 `Content-Range: bytes */size`；终点裁剪到 `size-1`；多段范围忽略 Range，返回 200 完整内容；格式错误时同样返回 200 完整内容 | 修复播放和拖动进度的异常 | Range 矩阵中的这几类用例按 Rust 的行为判定 | E13 | 已批准 |
| DIFF-002 | 完整备份包含 WAL 中的数据，并改为流式输出 | K-01 | 直接打包主库文件；整个包在内存中拼好 | 先用在线备份 API 生成一致性快照，再流式写出 tar.gz；归档内的文件名与目录结构不变 | 备份更完整，占用内存有上限 | 解包后比较数据库导出，忽略 tar 文件本身的字节差异 | E15 | 已批准 |
| DIFF-003 | 备份下载改用下载 token | K-03 | `<a href>` 不带认证，结果是 401 | 前端先请求 `POST /api/download-token`，再打开 `?dl=` 链接；网关校验 token 绑定的方法与路径 | 修复下载失败 | 新增路由，旧语料中没有对应条目 | C5、F5 | 已批准 |
| DIFF-004 | 管理员未配置时拒绝所有媒体 token 和会话 token | F-04 | 可以用默认密钥伪造媒体 token | `auth_configured` 为假时，签发和校验 token 一律失败 | 关闭安全漏洞 | 未初始化场景的媒体路由按 401 判定 | C5、C7 | 已批准 |
| DIFF-005 | watcher 溢出时合并排队 | F-07 | 已有 3 个扫描在运行时，新的变化直接丢弃 | 按媒体库合并待处理的变化，空出名额后补扫 | 新文件不再被漏掉 | 行为测试（不经过 harness） | E5 | 已批准 |
| DIFF-006 | config.json 原子写入；读取失败时拒绝启动 | F-05 | 直接覆盖写；文件损坏时等同于“未配置管理员” | 写临时文件、fsync、改名覆盖；读取或解析失败时 host 拒绝启动并输出中文日志，`/api/auth/setup` 不会因此重新开放 | 安全与可用性 | 行为测试 | C4 | 已批准 |
| DIFF-007 | 恢复备份时先暂停写入再校验 | F-06 | 只关闭连接，没有暂停写入，也不处理 `-wal` / `-shm` | 获取全局维护租约 → 暂停 scan 和 metadata 任务 → 校验上传的库（`integrity_check`、表结构）→ 原子替换并清理 `-wal` / `-shm` → 恢复写入 | 恢复后数据库不再损坏；返回的 `message` 文案保持不变 | 响应体相同；行为测试 | E15、D3 | 已批准 |
| DIFF-008 | 封面下载移到写事务之外 | F-01 | 在写信号量和隐式事务内下载封面 | metadata 先提交字段，再发布 `metadata.applied`；artwork 下载完成后单独写 `cover_local` | 刮削吞吐提升；写事务变短 | 最终的数据库导出相同；中间状态允许不同 | E10、E11 | 已批准 |
| DIFF-009 | 清理 `media_root=''` 的数据改为一次性迁移 | F-08 | 每次启动都执行 `DELETE` | 只在首次启动 Rust 时执行一次，并在 runtime.db 中做标记 | 风险更低 | 无（启动行为） | C4、D1 | 已批准 |
| DIFF-010 | 探测与截图改为异步并限流 | F-03 | 在事件循环中同步执行 `subprocess.run` | 通过 `mt-proc` 异步执行，并设并发上限和超时 | 卡住的探测不再拖慢全站 | 响应内容相同 | E11、E12、E13、E14 | 已批准 |
| DIFF-011 | 媒体库密码维持现状 | F-09 | 服务端实际不生效 | 保持不生效（等待 OPEN-2 决策） | 无 | 无 | E1 | 已批准（临时） |
| DIFF-012 | 非确定字段归一化 | — | 时间戳、nonce、随机排序 | 同左 | 无 | 按字段路径归一化后再比较 | A10 | 已批准 |
| DIFF-013 | JSON 响应启用 gzip | OPEN-6 | 不压缩 | 客户端声明 `Accept-Encoding: gzip` 时，压缩 JSON 和文本响应；字节流响应不压缩 | 列表接口传输更快 | 比较解压后的内容；忽略 `Content-Encoding` 和 `Content-Length` | C5 | 待批准 |
| DIFF-014 | 旧 Python 插件显示为“需要迁移” | ADR-008 | 动态加载 `plugin.py` | 不再加载；`/api/scraper-plugins` 中这些插件的 `error` 字段为中文的“需要迁移到 Wasm 插件”，且不能启用；正在使用它们的媒体库回退到默认刮削器 | 第三方插件需要按新规范重写 | 插件相关接口按规则判定 | E10 | 已批准 |
| DIFF-015 | `/api/version` 改由 host 提供 | F-12 | 由 updater 提供 | 由 host 提供，字段完全相同 | 无 | 响应相同 | C4 | 已批准 |
| DIFF-016 | 字体上传保留原始文件名 | F-13 | 保存为临时文件名 | 待 B7 确认（建议使用经过清理的原始文件名，并校验字体内容） | 字体列表显示正确的名称 | 待定 | E14 | 待批准 |
| DIFF-017 | `user_data.is_favorite` 是死列，Rust 保留列但永不写非零、永不读 | B6 Q1 | 建表有该列（`db/migrations.py:224`），`save_progress` 的 INSERT 把 `is_favorite` 硬编码为 `0`（`database.py:1349,1358-1360`），全仓无任何读取点（`grep -rn is_favorite backend/ frontend/` 只命中这两行） | 列保留（05-data-compat 禁止改表结构），`save_progress` 继续显式写 `0`，任何查询都不读该列；收藏语义只走 `tags('favorite')` | 无（现状即如此） | 逐列比较导出时该列恒为 0 | E1、E2、D2 | 待批准 |
| DIFF-018 | 收藏与已看分裂在 `tags` 与 `user_data` 两处，且 `played` 不可撤销 | B6 Q1 | `tags` 有 `favorite`/`watched` 两种 tag（`database.py:1161-1213`）；`user_data.played` 由 `save_progress` 在 `pos/total>=0.9` 时置 1（`:1345,1354`）且永不清零；读取时 `played` 会补回 `watched` tag（`:394-395`）。因此 `DELETE /api/movies/{id}/tags/watched` 与 `POST /api/folder/watched {watched:false}` 都无法真正取消已看 | 完全复现 Python 行为：`catalog.tags.remove` 不联动 `user_data`；已看判定为 `played OR watched_tag OR (pos/duration>=0.9)` 的 OR 关系（`:494-499`、`:788-790`）。是否提供真正的"取消已看"由 OPEN-B6-1 决定 | 用户点了"取消已看"后徽标仍显示已看（现状） | 响应与导出逐字段相同 | E1、E2 | 待批准 |
| DIFF-019 | `/api/review-queue` 缺特殊集过滤 | B6 §6.5 | `SELECT COUNT(*) FROM movies WHERE pending_review=1`（`database.py:1474`）与对应 SELECT（`:1486`）都没有 `content_role` 条件；上游 `scanner.py:731,1145` 的 `pending_review` UPDATE 按 `folder_levels` 全量打标，也不过滤 | Rust 在两处查询都加 `COALESCE(content_role,'main') != 'special'`，并在 approve/clear 时同样跳过特殊集 | 特殊集不再出现在待审队列 | 只比较非特殊集行；`total` 相应变小 | E1、E10 | 待批准 |
| DIFF-020 | `/api/folder-backdrops` 缺特殊集过滤 | B6 §6.5 | 三段查询 `WHERE folder_levels=?` / `LIKE ?` / `(folder_levels=? OR folder_levels LIKE ?)` 都没有 `content_role` 条件（`main.py:956,962,969`）。只有特殊集的目录会命中特殊集的 `tmdb_id`（实测命中 `tmdb_id=999`） | Rust 加 `COALESCE(content_role,'main') != 'special'`；只有特殊集的目录返回 `{"backdrops":[],"logos":[]}` | 特殊集目录不再借用错误的 TMDB 背景 | 该路由按 DIFF 后的响应判定 | E1 | 待批准 |
| DIFF-021 | 目录树按 `folder_levels` 单键聚合，跨媒体库串味 | B6 Q3 | `GROUP BY folder_levels` 且 `media_root` 取 `MAX(media_root)`（`database.py:783-791`），不同库的同名目录被合并；父子节点可能标着不同的库名（金标 `folder_tree_all.json`：`Show/S01.media_root=/media/library2`，父节点 `/media/library`），`Show.movie_count` 因此是 4 而非同库的 3 | Rust 按 `(media_root, folder_levels)` 聚合；`/api/folders` 不带 `media_root` 时改为按库分组或以库为根节点 | 多库用户不再看到合并后的错误计数和错标库名 | 单库场景（harness 主要语料）结果相同；多库场景按 DIFF 判定 | E1 | 待批准 |
| DIFF-022 | `save_progress` 的 `stopped` 参数是死参数 | B6 Q2 | `stopped` 只在签名里出现（`database.py:1316`），函数体无任何引用；路由层读取后原样传入（`main.py:334`） | Rust 保留请求字段以兼容前端（`api.saveProgress` 会发 `stopped`），但忽略其值 | 无 | 响应与导出相同 | E2 | 待批准 |
| DIFF-023 | `round()` 语义差异（banker's rounding） | B6 §3.1.2 | `_attach_progress` 用 Python `round((pos/duration)*100)`（`database.py:391`），是 round-half-to-even：`round(2.5)=2`、`round(0.5)=0`。另 `get_folder_tree_from_db` 的 `round(watched/item*100)`（`:918`）同理 | Rust 用 `f64::round_ties_even()`，不用默认的 `round()`（away-from-zero） | `progress_percent` 在 .5 边界上差 1 | 逐字段比较 `progress_percent` | E2、D2 | 待批准 |
| DIFF-024 | `limit`/`offset` 负值的宽松语义 | B6 Q3.6 | `get_movies` 把 `limit=-1` 直接拼进 SQL，SQLite 视为无限制（返回全部）；`offset=-3` 视为 0（`database.py:343`）。`get_recent_watched` 则用 `max(0,int(...))` 把负数夹到 0，`limit=-5` 返回空数组（`:655-656`）。两者行为不同 | Rust 逐字复现两者差异（`/api/movies` 宽松、`/api/recent-watched` 夹紧），或在 CLI 层登记收紧 | 无（负值不是正常输入） | 金标 `movies_negative_limit` / `movies_negative_offset` / `recent_negative_limit` | E1、E2 | 待批准 |
| DIFF-025 | `category_id` 指向不存在或空分类时静默返回全部 | B6 §3.1.1 | `category_id` 真值时先查 `categories`；`row` 不存在或 `movie_ids=[]` 时**不加任何条件**（`database.py:311-319`），等于过滤器失效，返回全量 | Rust 复现 Python 行为（不加条件）；是否改为返回空集或其他错误码由 OPEN-B6-5 决定 | 无（异常输入） | 金标 `movies_category_missing` / `movies_category_empty_ids` 各 20 行 | E1 | 待批准 |
| DIFF-026 | `search_movies("")` 与 `/api/search?q=` 语义不一致 | B6 §3.1.4 | 函数层不过滤空 `q`，返回全部（金标 `search_empty_q.json` 20 行）；路由层 `if not q: return {"movies": [], "total": 0}`（`main.py:295-296`） | Rust 在 catalog 模块的路由层保留"空 q → 空结果"，`mt-store` 的查询函数照抄函数层语义 | 无 | 金标两套都记录 | E1、D2 | 待批准 |
| DIFF-027 | `GET /api/detail/{id}` 的响应字段集是动态的 | B6 §2.5 | 命中 `javdb_cache` 时会把缓存里的 `director`/`studio`/`javdb_comments` 等键"补"进响应（`database.py:1094-1120`），因此同一接口的键数不固定（金标：`detail_alpha.json` 56 键、`detail_special.json` 52 键） | Rust 用可选字段 + `skip_serializing_if = "Option::is_none"` 复现，不能定义成固定 DTO；只有缓存命中且库中为空时才补 | 无 | 按字段路径比较，缺省字段视为 null | E1 | 待批准 |
| DIFF-028 | 继续观看的"季兄弟"查询不带 14 天窗口 | B6 §3.1.3 | 主 activity 查询带 `>= datetime('now','-14 days')`（`database.py:571`），但为"看下一集"展开的同季兄弟查询（`:589-608`）**只带特殊集过滤**，不带到期窗口。若某季有一集是 15 天前看完的，主行被过滤后该季不会进入 `season_keys`，因此当前**不会**误推荐；但一旦同一季还有别的近期活动，兄弟行会被全量拉入 | Rust 严格复现现有查询结构（同样不带窗口），不擅自收紧 | 无 | 金标 `recent_watched_matrix` 的 `OLD-S01E02` 不出现 | E2 | 待批准 |
| DIFF-029 | `tags` 与 `library_settings` 的读取没有 `ORDER BY` | B6 §6 | `SELECT movie_id, tag FROM tags WHERE movie_id IN (...)`（`database.py:353-356,995-1005`）、`SELECT tag FROM tags`（`:1065`）、`SELECT * FROM library_settings`（`:1293`）都没有排序，结果顺序依赖表内物理顺序 | Rust 保持无序（不引入额外排序，避免与 Python 顺序不同）；金标比较时 `tags` 按集合、`library_settings` 按 `media_root` 对齐 | 无 | `tags` 数组按集合比较；`library_settings` 按 `media_root` 对齐 | E1、D2、A10 | 待批准 |
| DIFF-030 | 文件夹级封面/背景/编辑会误伤特殊集 | B6 §6.5.3 | `change_folder_backdrop`（`scanner.py:1535`）、`change_folder_cover`（`:1722`）、`edit_folder_movies`（`:1751`）都按 `(folder_levels=? OR folder_levels LIKE ?) AND media_root=?` 全量 UPDATE，**没有** `content_role` 过滤。对 `Show` 执行"换封面/改标题"会把 `Show/sp` 与 `Show/S01/Extras` 下的特殊集一起改掉 | Rust 三处都加 `COALESCE(content_role,'main') != 'special'`；`delete_folder_movies`（`:1766`）保持不过滤（用户显式删除整个目录，含特殊集是正确的） | 特殊集不再被文件夹级编辑波及 | 特殊集行的字段在文件夹编辑后应保持不变 | E1、E10 | 待批准 |

## 登记模板

```
| DIFF-0xx | <标题> | <F-/K-编号或说明> | <Python 行为，附 file:line> | <Rust 行为> | <用户可见影响> | <harness 规则：字段路径 / 比较方式> | <任务卡> | 待批准 |
```
