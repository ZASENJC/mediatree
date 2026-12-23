# 05 · 数据兼容与回退保证

本文列出的格式**必须逐字节兼容**。任何改动都要先走 CCR，并新增 DIFF 条目。D / E / F / G 车道的评审者需要逐项核对。

## 1. 数据库 `data/browser.db`

- **表结构不变**：Rust 只执行与 `db/migrations.py:init_schema` 完全相同的幂等语句——先 ALTER（遇到“duplicate column / no such table”错误按原规则忽略），再 `CREATE TABLE/INDEX IF NOT EXISTS`。**禁止**新增表、列、索引或触发器。所有新数据一律写入 `runtime.db`。
- **连接参数**：`journal_mode=WAL`、`foreign_keys=ON`、`busy_timeout=5000`。
- **ID**：`movies.id` 是 AUTOINCREMENT。扫描按 `path` upsert，**绝不能**通过“先删后插”的方式更新（否则 `user_data.item_id` 会变成孤儿）。
- **时间戳**：保留 `datetime('now')` 的写法和 TEXT 格式（`YYYY-MM-DD HH:MM:SS`，UTC）；扫描时 `created_at` 取文件夹 mtime 的**本地时间**格式化结果（`scanner.py:181`），Rust 必须复现这一时区行为（容器内通常是 UTC）。
  - **这不是"容器内是 UTC 所以可以写死 UTC"**。B2 实测同一个 `mtime=1577836800`：`TZ=UTC` → `2020-01-01 00:00:00`，`TZ=Asia/Shanghai` → `08:00:00`，`TZ=America/New_York` → `2019-12-31 19:00:00`。容器里看着是 UTC，仅仅因为 `Dockerfile`、`docker/entrypoint.sh`、`docker-compose.yml` **都没有设 `TZ`**，这不是可依赖的不变量。Rust 用 `chrono::Local`，不要写死 UTC。
  - 两个边界（B2 实测）：`if folder_mtime` 是真值判断，**mtime 为 0 时 `created_at` 整个字段缺失**；`getmtime` 抛 `OSError` 时同样缺失。`created_at` 是 upsert 之后单独一条 `UPDATE` 写入的（`database.py:246-248`），不是 upsert 的一部分。
- **遍历顺序**：`os.walk` 的目录顺序**不排序**（`readdir` 顺序），目录内的 `media_files` 用 `sorted`。两者顺序实测不同，而 `movies.id` 是 AUTOINCREMENT，所以顺序会影响新行的 id 分配。`08-verification.md` §2 的数据库对比按 `path` 对齐，因此不要求 id 一致——但**任何"清库重扫"的路径都会破坏这一点**，见 [specs/scan.md](specs/scan.md) §3.1.3 的 `R-ORD-2`。
- **JSON TEXT 列**：使用 `py_json_dumps()` 复现 Python `json.dumps(ensure_ascii=False)` 的输出（见 [03-contracts.md](03-contracts.md#12-序列化规则)）；`local_metadata` 中键的顺序与 Python 字典的插入顺序保持一致。
- **特殊集过滤**：所有列表查询都带 `COALESCE(content_role,'main') != 'special'`。
- **LIKE 转义**：`\` → `\\`、`%` → `\%`、`_` → `\_`，配合 `ESCAPE '\'`（`database.py:35-40`）。
- `user_data`：`user_id='web'`；已看阈值为 0.9；续播最少 60 秒、最多保留 14 天（`database.py:9-12`）。完整语义由 B6 规格补全。

## 2. 鉴权数据

| 项 | 格式 |
|---|---|
| 会话 token | `auth:<expiry_unix>:<nonce>:<hex(hmac_sha256(secret, "auth:<expiry>:<nonce>"))>`，有效期 7 天 |
| 媒体 token | 前缀为 `media:`，其余同上，有效期 6 小时；可通过 `?token=` 或 `X-MediaTree-Media-Token` 头携带 |
| 下载 token（新增） | `download:<expiry>:<nonce>:<scope16>:<sig>`，有效期 60 秒，只能用一次（DIFF-003） |
| secret | `f"{auth_user}:{auth_password_hash or auth_pass}"`；**管理员未配置时，拒绝签发和校验任何 token**（DIFF-004） |
| nonce | `secrets.token_urlsafe(18)`，即 24 个字符的 base64url |
| 密码哈希 | `pbkdf2:<salt 16B hex>:<key 32B hex>`，sha256，迭代 100000 次；遇到旧的 sha256 hex 哈希时，校验通过即透明升级并写回 |
| Basic 认证 | `Authorization: Basic base64(user:pass)`，保留（OPEN-5） |

升级到 Rust 后，已签发的会话 token 和媒体 token **继续有效**：签名算法、密钥都不变，用户不需要重新登录。

## 3. 配置 `data/config.json`

- 字段集合与 `config.py:177-188` 完全相同；读取时同样跳过内部策略键和只允许来自环境变量的键（`config.py:17-24,158-172`）。
- `.env` 的加载优先级：先读仓库根目录的 `.env`，再读工作目录的 `.env`，后者覆盖前者；未知键直接忽略（`config.py:47-51`）。容器内实际生效的是环境变量。
- 写入方式改为原子写入：先写临时文件，`fsync` 后改名覆盖（DIFF-006）。读取失败时**不得**把系统当作“未配置管理员”：host 拒绝启动，并在日志中给出中文提示（DIFF-006 的一部分）。

## 4. 文件缓存键

| 缓存 | 路径 | 键 |
|---|---|---|
| 远程封面 | `data/covers/<key>.jpg` | `md5(cover_remote_url).hexdigest()[:16]`；最大宽度 500，JPEG q=80，`optimize=True` |
| 上传封面 | `data/covers/<key>.jpg` | `md5(上传文件内容).hexdigest()[:16]`，JPEG q=80 |
| 远程剧照 | `data/stills/<key>.jpg` | 由调用方提供（B3 规格中查明），最大宽度 300，q=75 |
| 视频截图 | `data/stills/<key>.jpg` | `md5(cache_key or f"{path}:{st_mtime_ns}:{st_size}")[:16]`；封面兜底时 `cache_key = "cover:<path>"`，截取第 1 秒；剧集截图截取第 30 秒；宽度 ≤ 480 |
| 续播截图 | `data/stills/continue/<key>.jpg` | `md5("continue:" + f"{resolved_path}:{st_mtime_ns}:{st_size}")[:16]`；宽度 ≤ 640；位置为 `max(1.0, position)` |

缩放算法：Python 用 Pillow 的 LANCZOS，Rust 用 `image` / `fast_image_resize` 的 Lanczos3。像素不要求逐字节一致（OPEN-4：SSIM ≥ 0.98），但**文件名和路径必须完全一致**，否则升级后所有缓存都会重新生成。

## 5. 前端本地存储

切换前后键名和值的格式都必须保持不变；新代码只允许**新增**键。

完整清单由 [specs/frontend-inventory.md](specs/frontend-inventory.md) §3 实测得出（B11）。

| 键 | 存储 | 值格式 | 读写位置 |
|---|---|---|---|
| `mediatree_token` | localStorage | 裸字符串 | `api/session.ts:71` / `:59`、`pages/settings/Settings.tsx:1014` |
| `mediatree_library` | localStorage | 裸字符串 | `api/session.ts:88` / `:78` |
| `mediatree_server_url` | localStorage | 裸字符串（已规范化，Android 用） | `api/session.ts:46` / `:33` |
| `mediatree_media_token` | localStorage | JSON `{"token", "expires_at", "api_base"}` | `api/mediaUrls.ts:36` / `:17-19` |
| `mediatree_active_theme` | localStorage | 裸字符串 | `theme.ts:477` / `:432` |
| `mediatree_custom_themes` | localStorage | JSON 数组（`ThemePackage[]`） | `theme.ts:391` / `:377` |
| `mediatree_excluded` | localStorage | JSON 字符串数组 | `store.ts:24` / `:15` |
| `mediatree_ui_prefs` | localStorage | JSON 对象（6 个可选字段） | `store.ts:38` / `:29` |
| `mediatree_vol` | localStorage | **JSON 数字**（不是裸字符串） | `components/VideoPlayer.tsx:1084` / `:144` |
| `mediatree_pos_<movieId>` | localStorage | 裸字符串数字（`String(pos)`） | `components/VideoPlayer.tsx:59` / `:55` |
| `mediatree_vr_<movieId>` | localStorage | 裸字符串（`VRMode`） | `components/VideoPlayer.tsx:590` / `:337` |
| `scroll_<pathname><search>` | sessionStorage | 裸字符串数字（`scrollY`） | `scroll.ts:7` / `:13` |

**格式陷阱（一次“顺手规范化”就会破坏回退）**：
- `mediatree_vol` 存的是 JSON 数字，`mediatree_pos_*` 存的是裸字符串——两者格式**不同**，不得统一。
- `mediatree_media_token` 的 `api_base` 字段在每次读取时与当前服务器地址比对，不一致时主动清除（这是正确行为，不要“优化”掉）。
- `scroll_*` 的键包含 query string，没有数量上限，也没有清理逻辑。现状即基线。
- 以上 11 个 localStorage 键 + 1 个 sessionStorage 族**都不允许加前缀**，否则升级后用户被登出、主题与播放进度全部丢失。

新功能包使用 `ctx.storage`，存储键自动加 `mediatree:<featureId>:` 前缀，不会和旧键冲突；但**壳级代码读写上表的旧键时必须绕过前缀**，见 [03-contracts.md](03-contracts.md#9-前端-sdk-契约) 中 `ctx.storage.raw` 的说明（CCR-002）。

## 6. `data/` 目录布局

| 路径 | 现状 | 切换到 Rust 后 |
|---|---|---|
| `browser.db` (+`-wal`/`-shm`) | Python | 不变 |
| `config.json` | Python | 不变（改为原子写入） |
| `covers/`、`stills/`、`stills/continue/` | Python | 不变 |
| `fonts/` | 上传的字幕字体 | 不变 |
| `logs/mediatree.log`（2 MB × 3 轮转） | Python | 不变（由 host 聚合写入） |
| `backups/` | 核心备份文件 | 不变 |
| `scraper_plugins/<name>/<ver>/` | Python 插件 | 保留，但不再加载；界面显示“需要迁移”（DIFF-014） |
| `releases/{current,previous,<ver>/}` | 应用包 | 布局不变；Rust 应用包的目录结构见第 7 节。新增 `failed`（启动失败的版本和原因）与 `starting`（正在试启动的版本），由 host 写 |
| `updates/{status.json,docker-update.log,mediatree-app-*.tar.gz}` | 更新器 | 不变 |
| `removed/` | — | **新增**：扫描移除的影片存档，保留 180 天，文件回来时恢复（DIFF-121）；完整备份包含它。恢复完整备份时换下的一份留在 `removed.pre-restore/` |
| `runtime.db` | — | **新增**：模块、代次、任务、事件、更新记录。损坏时改名为 `runtime.db.damaged` 并重建，模块开关恢复默认；这个文件在，就按“曾有管理员”处理 |
| `browser.db.damaged-<时间>/` | — | **新增**：恢复备份时原库已损坏，原来的文件原样留在这里，不自动清理 |
| `modules/<id>/<sha>/` | — | **新增**：热替换暂存区 |
| `plugins/<name>/<ver>/plugin.wasm`、`plugins/cache/<name>.db` | — | **新增**：Wasm 插件及其缓存 |

## 7. 应用包与镜像

程序是原生二进制，所以**每个架构一个应用包**：`mediatree-app-<ver>-linux-amd64.tar.gz`、`mediatree-app-<ver>-linux-arm64.tar.gz`。目录结构（镜像里的 `/opt/mediatree/base` 与它完全相同）：
```
VERSION
manifest.json          # version、base_api: 2、platform、files（逐文件 sha256）
bin/mt-host  bin/mt-gateway  bin/mt-storaged  bin/mt-plugin-runner
modules/<id>/module.json  modules/<id>/bin/mod-<id>
plugins/<name>/plugin.json  plugins/<name>/plugin_<name>.wasm
frontend/dist/...            # 超过 1 KB 的 js、css、json、svg、wasm 旁边另有一份 .gz，网关直接发送
```

GitHub Release 附带的文件：

| 文件 | 内容 |
|---|---|
| `mediatree-app-<ver>-<platform>.tar.gz` | 应用包 |
| `mediatree-app-<ver>.manifest.json` | `version`、`base_api: 2`、`requires_image_update`、`reason`、`notes`、`archives.<platform>.{archive,sha256,size}`。顶层 `archive` / `sha256` / `size` 重复 amd64 一项：旧 Python 更新器读这些字段，看到 `base_api: 2` 后会提示做完整镜像更新。`requires_windows_base_update` 和 `windows_reason` 给旧的 Windows 桌面版看，它因此不会安装，并显示这里写的原因 |
| `mediatree-app-<ver>.manifest.json.sig` | `<密钥名> <base64>`，对清单文件原始字节的 ed25519 签名 |
| `mediatree-app-<ver>.sha256` | 各应用包的 sha256 |

更新器先核对签名，再按 `archives.<本机平台>.sha256` 核对下载内容。公钥只在镜像里提供（`/opt/mediatree/keys/<密钥名>.pub`，来自 `docker/keys/`）。镜像里没有公钥时跳过签名核对并记一条警告；有公钥时，缺签名或签名不符一律拒绝。

构建入口：`Dockerfile`（镜像）、`scripts/build-rust-package.sh`（应用包、清单、签名），两者都用 `cargo xtask bundle` 组装目录。

测试镜像用 `CHANNEL=rust-beta scripts/push-docker-release.sh` 发布，只打 `rust-beta` 标签，不动 `latest` 和版本号标签，用户不会自动升级到它。不要用 GitHub 的预发布代替：更新器会把列表里的每个版本都提示给用户。

- 应用包中**没有** `app/main.py`。旧 Python entrypoint 的 `valid_app_dir()` 会因此判定它无效（`docker/entrypoint.sh:19-22`），不会去启动它。
- 新 entrypoint（由 `mt-host` 承担）的判定规则：目录中有 `bin/mt-host`、`VERSION` 和 `frontend/dist/index.html`，`manifest.platform` 与本机一致，且 `manifest.base_api` ≤ 镜像的 `BASE_API_VERSION`。遇到旧 Python 应用包（含 `app/main.py`）时视为无效，回退到镜像内置版本。版本比较沿用“镜像内置版本更高时优先使用镜像”的规则。
- 选哪个版本由 `data/releases/` 里的指针决定：`current` 是正在用的应用包，没有它就用镜像内置版本；`previous` 是换回去的目标，`__base__` 代表镜像内置版本；`starting` 和 `failed` 只供启动层使用。
- 选版本的是镜像里的 `mt-host`（常驻启动层），不随应用包更新。新版本第一次启动须让全部自带模块连续就绪 60 秒，否则自动退回（DIFF-135）；退回条件见 [host README](../../rust/services/host/README.md)。改动启动层或指针规则属于必须更换镜像的更新。
- 镜像必须保持不变的约定：`/app/data` 数据卷、`PORT` 环境变量、uid/gid 1000、`HEALTHCHECK curl /api/health`、`MEDIA_ROOT` / `DATA_DIR` 环境变量、`INCLUDE_FULL_CJK_FONTS` / `INCLUDE_EMOJI_FONT` / `INCLUDE_DOCKER_CLI` 构建参数、`fonts-wqy-microhei`、`ffmpeg`。这样旧 Python 更新器回放容器配置时，能正确拉起 Rust 镜像。
- `HEALTHCHECK` 固定访问 `127.0.0.1:$PORT`。改端口用 `PORT`；`MT_LISTEN` 只供测试和特殊部署使用，把它改成别的端口或非回环地址时要同时改健康检查。

## 8. 回退到 Python 镜像的保证

切换后如果出现严重问题，用户可以把镜像回退到最后一个 Python 版本（`zasenjc/mediatree:1.1.03`）。以下几点保证回退后可以直接使用：

1. `browser.db` 的表结构没有任何新增，Python 的 `init_schema` 可以照常运行；Rust 写入的 JSON TEXT 格式与 Python 一致。
2. `config.json` 的字段集合不变。
3. `runtime.db`、`modules/`、`plugins/` 这些新增文件 Python 完全不认识，也不会去读，所以不影响回退。
4. `releases/current` 指向的 Rust 应用包里没有 `app/main.py`，Python entrypoint 会判定它无效，回退到镜像内置的 Python 版本。
   导出的备份和 `browser.db.pre-restore` 保留 WAL 文件头，旧版可以直接恢复。
5. 会话 token 和媒体 token 格式不变，回退后用户不需要重新登录。
6. G6 任务卡必须实际演练“Python → Rust → Python”的往返，并核对 `movies` / `user_data` / `tags` 三张表的内容哈希。
