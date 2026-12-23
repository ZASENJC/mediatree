# metadata

刮削编排、手动刮削、刮削插件管理和 TMDB 透传。

## 自动刮削的约束

- 每个媒体库一个 `scrape` 任务，由 `scan.completed` 启动。媒体盘掉线时扫描照样会发这个事件。
- 有 NFO 和海报的影片也联网（DIFF-130），所以不再看封面在不在（DIFF-042）。NFO 写明的标题、日期、时长和本地海报
  优先，联网只补空列，用户改过的也留着。扫描读到过 NFO、现在目录却是空的，说明媒体盘掉线了，先跳过，等它回来才知道
  编号。
- NFO 里的编号在刮削时现读（`nfo.rs`），写成文件夹名里的写法交给插件；名字里有编号时以名字为准。季目录用上一级
  `tvshow.nfo` 的编号，单集 NFO 只说那一集，不用它的编号和标题。平铺的影片只认同名的 NFO。
- 有 NFO 而来源里没有的影片，7 天内不再查，改了名字、NFO 编号或刮削器才提前重试（`missing.rs`）。记录跟着任务的
  检查点走，任务历史清掉后会多查一次。
- 检查点先记下要写的目录再提交，续跑时靠它认出已经写进去的，并补发 `metadata.applied`。
- TMDB 没有某一季时，按它前面各季匹配到的最大集号推算偏移，并进前面的季（DIFF-107）。
  前一季末尾缺集时无从得知它真正有多少集，后面的季仍会错位。
- 要合并的季最后才写，因为前面的季得先写完。
- 查分集资料出错的目录什么都不写，下次刮削才会重试；它后面要合并的季也一样（DIFF-108）。
- 同一来源连续 3 部影片连不上就暂停 5 分钟，直接用后面的来源，期满后先试一部。只管整库任务，用户点的
  单次操作每次都真的去试。令牌失效则停止任务，不改用 Bangumi（DIFF-109）。
- 目录里有影片匹配过时，后来加入的影片按那个来源和编号取资料，只补自己空着的列（DIFF-114）。番剧以目录的匹配为准，
  不看文件名；电影要片名和年份对得上，否则跳过。补过就有了编号，这是不反复请求的唯一依据，所以来源里没有的集也要
  写上整部剧的资料。
- 平铺存放的影片逐部刮削，只按影片 ID 写它自己（DIFF-122，`targets.rs` 和 `loose.rs`）。媒体库的根目录总是平铺，
  其他目录由 `mt_naming::is_loose_folder` 判断，扫描也用它。扫描给它们填的番号和封面是整个目录的，不能当作线索。
- 根目录里的剧集由 `mt_naming::episode_names` 认出来，同一部剧只搜索一次，每集按文件名里的季和集号写。文件名里没有
  片名、媒体库的目录名也不像片名时不搜索，记为没有找到。
- 影片指定了编号（写在名字里，或者以前匹配过），来源出错或暂停时整条回退链停下，留给下一次；别的来源搜到的
  可能是另一部。404 和没有配置令牌不算出错（DIFF-108）。
- 刮削时 TMDB 还没有的集，`recheck.rs` 每天补查一次（DIFF-119）：只管 30 天内变动过的目录，绕过缓存，同一季请求
  一次，只补空缺，不换演职员。它不算任务，界面上看不到。上次的时间只在内存里，应用重启后会再查一次。
- 插件的说明会显示给用户。上传的插件不可信：只留一行纯文本，最多 200 字，并注明是谁说的。
- 写入前再看一次影片的匹配。刮削期间用户自己匹配过的，保留用户的选择，记为跳过。

## 手动操作的约束

- 单片操作只写选中的那一部；目录操作写它和子目录里的影片。目录名按字面匹配，特殊集不参与
  （DIFF-072、073、085、087）。
- 操作在后台任务里做完，浏览器断开也不会停在一半。请求绕过插件缓存，也不受“暂停 5 分钟”影响。
- 整体替换会清掉旧的分集资料，所以分集查询出错时什么都不写，只把原因告诉用户。目录里只有某一季出错时，
  跳过那一季，完成数里不算它（DIFF-086）。
- 单片重刮精确匹配后移出待确认队列（DIFF-078）；按编号匹配和目录操作不动队列，与 Python 相同。
- 平铺的目录整体重刮时也逐部进行；用户给它选了一部作品时写整个目录，只有媒体库的根目录不能这样选（DIFF-122）。
- 照抄给其他子目录的列见 `manual_folder.rs` 的 `shared`，没有照抄的列保留原值（DIFF-075）。

## 插件管理的约束

- 数据库记着用户的选择，host 负责运行上传的插件。启动时和恢复备份后，让 host 与数据库一致。
- 上传的包解到 `$DATA_DIR/plugins/.staging/`，查过清单再交给 host 试运行和换入。数据库没写成时撤下刚装的版本。
- 新装和更新后的插件都是停用的，内容变了要用户自己再启用（DIFF-120）。
- 旧的 Python 插件（入口是 `.py`）总是显示为停用并说明原因。`$DATA_DIR/scraper_plugins/` 里的原文件不动
  （DIFF-014）。正在用它的媒体库改用默认刮削器，任务结果的 `errors` 里说明一次。
- 内置刮削器停用后只是不再被选用，进程照常运行，因为 TMDB 的只读接口还要用它。它的清单与 Python 逐字相同，
  换回 Python 版时不用改写数据库。
- 停用插件不改媒体库的设置，刮削时改用默认来源，再启用就恢复。
- host 不答复时安装直接失败，不跳过试运行。它可能已经装好了，所以也要撤下来。
- host 启动插件进程后就答复，这时组件还在编译。启用要等到插件就绪；刮削遇到正在启动的插件也等它（最多 60 秒），
  不能当成来源出错，否则应用重启后第一次刮削会用错来源。

## 测试数据

- `tests/installation.rs` 和 `tests/scans.rs` 启动真实的 host、storaged、gateway 和插件进程（后者还有扫描），自己
  编译需要的程序，要有 `wasm32-wasip2` 目标。其余测试用替身。
- `tests/fixtures/season_merge.json`：并季的期望值，由同目录的 `season_merge.py` 运行 Python 后端生成。
- `tests/fixtures/plugin_answers.jsonl`：真实插件对 `fixtures/upstream` 的应答。缺少应答时，设
  `MT_RECORD_PLUGINS=<目录>` 再跑测试会补录，目录里要有 `bin/plugin-runner`、
  `plugins/<名字>/plugin.json` 和只含测试令牌的 `tmdb.conf`。

## 与 artwork 的约定

封面与剧照由 artwork 下载和保存。任何一步失败都不影响元数据落库：metadata 只记日志，继续往下走。

### 事件 `metadata.applied`

元数据写入提交之后发布，key 为 `library:<media_root>`：

```json
{ "media_root": "/media/anime", "movie_ids": [1, 2], "cover_remote": "https://…", "replace": false }
```

- `movie_ids` 是这次实际写入的影片，不为空。`cover_remote` 是写入的海报地址，空字符串表示没有海报，不用下载。
- `replace` 为 `true` 时，storaged 已在同一事务里把这些影片的 `cover_local` 清空。
- artwork 下载并压缩后调用 `artwork.set_cover_local {media_root, movie_ids, cover_remote, cover_local}`。
  storaged 会跳过 `cover_remote` 已经改变的影片，所以迟到或重复的事件不会盖掉新的选择。
- 事件至少投递一次。续跑时可能对同一批影片重发。

### 能力 `artwork.fetch@1`

`POST /internal/artwork/fetch`：下载一张图片、压缩、存盘，返回缓存键。metadata 用它取分集剧照。

```json
{ "kind": "still", "url": "https://image.tmdb.org/t/p/w300/x.jpg" }
```

`200`：

```json
{ "key": "2d2bb6491d3ec997", "path": "/app/data/stills/2d2bb6491d3ec997.jpg" }
```

- `kind`：`cover` 存 `covers/`（宽 ≤ 500，质量 80），`still` 存 `stills/`（宽 ≤ 300，质量 75）。
- `key` 是 `md5(url)` 十六进制的前 16 位。`path` 是 `<data_dir>/<目录>/<key>.jpg`，`data_dir` 保持配置里的写法。
  `movies.cover_local` 存 `key`，`movies.episode_still_local` 存 `path`，与 Python 相同。
- 幂等：文件已存在就直接返回，不联网。同一地址的并发请求只下载一次。
- 只接受图片白名单内的地址（见 `modules/artwork/README.md`），下载超时 30 秒。metadata 最多等 40 秒。
- 失败返回非 2xx 和 `{"detail": "<中文原因>", "code": "…"}`：`400 invalid_arguments`、`403 url_not_allowed`、
  `502 download_failed`、`415 not_an_image`。metadata 对它们一视同仁，按没有图片处理，不重试。

### 能力 `artwork.serve@1`

`POST /internal/artwork/folder-cover`：替换一个目录的封面，规则与 `POST /api/folder/cover` 相同。

```json
{ "media_root": "/media/anime", "folder_levels": "Show/Season 1", "url": "https://…" }
```

`200`：

```json
{ "updated": 12, "cover_local": "2d2bb6491d3ec997" }
```

- 目录按字面匹配，包括子目录（DIFF-085）。先确认有目标影片再下载，下载成功才写库（DIFF-080、DIFF-084）。
- 失败：`404 no_target`、`403 url_not_allowed`、`502 download_failed`、`415 not_an_image`，信封同上。
- metadata 目前没有流程需要它，换封面由前端直接请求 artwork 的路由。
