# API Reference

供脚本和第三方客户端使用。完整定义在仓库里：[`contracts/routes.yaml`](https://github.com/ZASENJC/mediatree/blob/main/contracts/routes.yaml) 和 [`contracts/routes-native.yaml`](https://github.com/ZASENJC/mediatree/blob/main/contracts/routes-native.yaml)。

## 登录

两种方式任选一种。

**账号密码**，适合脚本：

```bash
curl -u 用户名:密码 http://localhost:27580/api/media-roots
```

**会话令牌**，适合客户端。先用 `POST /api/auth/login` 登录，提交 `{"username": "…", "password": "…"}`，再把返回的 `token` 放进请求头：

```text
Authorization: Bearer <token>
```

会话令牌 7 天内有效。修改密码后，以前的令牌全部失效。

连续 5 次密码错误后返回 `429`，请按响应头 `Retry-After` 的秒数等待。

播放器不方便带请求头时，用 `POST /api/media-token` 取一个媒体令牌，以 `?token=` 加在播放、字幕和图片的地址后面。它 6 小时内有效，不能用于其他接口。

## 错误

出错时返回对应的状态码和 `{"detail": "原因"}`。

| 状态码 | 意思 |
| --- | --- |
| `401` | 没有登录，或令牌过期 |
| `409` | 和正在进行的操作冲突，例如已经在更新 |
| `429` | 密码错误次数过多，请稍后再试 |
| `503` | 负责这个功能的服务暂时没有运行，稍后再试 |

## 账号

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| `GET` | `/api/auth/status` | 是否已创建管理员。不用登录。 |
| `POST` | `/api/auth/setup` | 第一次使用时创建管理员。不用登录。 |
| `POST` | `/api/auth/login` | 登录。不用登录。 |
| `POST` | `/api/auth/change-password` | 修改用户名和密码。 |
| `POST` | `/api/media-token` | 取媒体令牌。 |
| `POST` | `/api/download-token` | 取一次性的下载令牌，用于 `/api/backup`，60 秒内有效。 |

## 媒体库和扫描

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| `GET` | `/api/media-roots` | 媒体库列表。 |
| `GET` | `/api/library-settings` | 媒体库设置。 |
| `POST` | `/api/library-settings` | 保存媒体库设置。 |
| `GET` | `/api/scan` | 开始扫描，立即返回任务编号。`media_root` 指定只扫一个库。 |
| `GET` | `/api/scan/status` | 扫描和刮削的进度。 |
| `GET` | `/api/scan/log` | 扫描日志。 |
| `GET` | `/api/library/health` | 健康检查。必须带 `media_root`；`summary=1` 只返回数量。 |
| `POST` | `/api/library/clear` | 清空一个媒体库的记录。不会删除视频文件。 |

## 浏览和搜索

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| `GET` | `/api/folders` | 文件夹树。 |
| `GET` | `/api/movies` | 影片列表。 |
| `GET` | `/api/loose-movies` | 直接放在媒体库根目录的影片。 |
| `GET` | `/api/search` | 搜索，关键词用 `q`，支持拼音。 |
| `GET` | `/api/detail/{movie_id}` | 影片详情。 |
| `GET` | `/api/favorites` | 收藏。 |
| `GET` | `/api/recent-watched` | 继续观看。 |
| `GET` / `POST` | `/api/progress/{movie_id}` | 读取、保存观看进度。 |
| `GET` / `POST` | `/api/categories` | 分类列表、新建分类。 |
| `PUT` / `DELETE` | `/api/categories/{cat_id}` | 修改、删除分类。 |
| `POST` | `/api/movies/{movie_id}/tags` | 添加标签。 |
| `DELETE` | `/api/movies/{movie_id}/tags/{tag}` | 删除标签。 |
| `PUT` | `/api/movies/{movie_id}` | 修改影片信息。 |

## 播放和字幕

这一组可以使用媒体令牌。

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| `GET` | `/api/stream/{movie_id}` | 视频，支持 Range。 |
| `GET` | `/api/media-info/{movie_id}` | 时长、编码等信息。 |
| `GET` | `/api/external-play/{movie_id}.m3u` | 播放列表，包含外挂字幕。 |
| `GET` | `/api/subtitle-tracks/{movie_id}` | 字幕列表。 |
| `GET` | `/api/subtitle/{movie_id}/{track_index}` | 网页播放器用的字幕。 |
| `GET` | `/api/subtitle-file/{movie_id}/{track_index}/{filename}` | 字幕文件。 |

## 图片

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| `GET` | `/api/cover/{movie_id}` | 影片封面。可以使用媒体令牌。 |
| `GET` | `/api/episode-still/{movie_id}` | 分集剧照。可以使用媒体令牌。 |
| `GET` | `/api/thumbnail/{movie_id}/{index}` | 缩略图。可以使用媒体令牌。 |
| `GET` | `/api/cached-cover/{cache_key}` | 已保存的封面。不用登录。 |
| `POST` | `/api/movies/{movie_id}/cover` | 更换影片封面。 |
| `POST` | `/api/folder/cover` | 更换文件夹封面。 |
| `POST` | `/api/folder/backdrop` | 更换文件夹背景图。 |

## 刮削

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| `POST` | `/api/search-scrape` | 搜索候选。 |
| `POST` | `/api/movies/{movie_id}/rescrape` | 重新刮削影片。 |
| `POST` | `/api/movies/{movie_id}/manual-scrape` | 把选中的候选应用到影片。 |
| `POST` | `/api/rescrape-folder` | 重新刮削文件夹。 |
| `POST` | `/api/apply-folder-scrape` | 把选中的候选应用到文件夹。 |
| `POST` | `/api/javdb/fetch` | 按番号查询 Javdatabase。 |
| `GET` | `/api/scrapers` | 可以选用的刮削器。 |
| `GET` | `/api/scraper-plugins` | 已安装的插件。 |
| `POST` | `/api/scraper-plugins/install` | 上传插件，表单字段是 `file`。 |

## 任务和服务

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| `GET` | `/api/health` | 是否正常运行。不用登录。 |
| `GET` | `/api/tasks` | 任务列表。`active=1` 只看进行中的。 |
| `GET` | `/api/tasks/{id}` | 一个任务的进度和结果。 |
| `POST` | `/api/tasks/{id}/cancel` | 取消任务。 |
| `GET` | `/api/events` | 实时事件，每行一个 JSON。 |
| `GET` | `/api/modules` | 各服务的状态。 |
| `POST` | `/api/modules/{id}/restart` | 重启一个服务。`enable`、`disable` 分别是启用和停用。 |

## 备份

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| `GET` | `/api/backup` | 下载备份。`backup_type=full` 包含封面。 |
| `POST` | `/api/restore/upload` | 上传备份并恢复，会覆盖现在的数据。 |
| `GET` / `POST` | `/api/backup/schedule` | 读取、修改自动备份设置。 |
| `GET` / `POST` | `/api/backups` | 列出服务器上的备份、立即备份一次。 |
| `POST` | `/api/backups/{name}/restore` | 恢复其中一份。 |
| `DELETE` | `/api/backups/{name}` | 删除其中一份。 |

例如，每天从另一台机器下载一份备份：

```bash
curl -u 用户名:密码 -OJ http://localhost:27580/api/backup
```

## 设置和更新

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| `GET` / `POST` | `/api/config` | 读取、保存设置。令牌不会原样返回。 |
| `GET` | `/api/version` | 当前版本。不用登录。 |
| `GET` | `/api/update/check` | 检查更新。查询失败时，原因在 `error` 里。 |
| `POST` | `/api/update/perform` | 更新到指定版本。 |
| `GET` | `/api/update/status` | 更新进度。 |
| `POST` | `/api/update/rollback` | 换回上一个版本。 |
| `GET` | `/api/update/changelog` | 一个版本的更新日志，用 `version` 指定。 |

## 使用建议

- 只读取用得到的字段。新版本可能增加字段。
- 扫描和备份是后台任务，用 `/api/tasks/{id}` 查进度，不要重复提交。
- 播放地址里的令牌等同于临时密码，不要写进日志或公开分享。
