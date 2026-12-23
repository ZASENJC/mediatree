# 配置说明

日常设置都在网页右上角的齿轮里改，马上生效。`.env` 只放和部署有关的几项，改完要重新创建容器：

```bash
docker compose up -d
```

::: warning 已经保存过的值，以网页为准
第一次创建管理员或保存设置后，管理员账号、TMDB 令牌和刮削并发数会写进 `data/config.json`。之后再改 `.env` 里的同名项不起作用：账号和令牌在设置里改，并发数见[刮削速度](#刮削速度)。
:::

## 登录账号

| 变量 | 默认值 | 作用 |
| --- | --- | --- |
| `AUTH_USER` | 空 | 预先指定管理员用户名。 |
| `AUTH_PASS` | 空 | 预先指定管理员密码。 |

两项都留空时，第一次打开网页会让你创建管理员。建议用这种方式，密码不会留在 `.env` 里。

之后在设置的“账号安全”里改用户名和密码。改完后，其他设备会立即退出登录。

忘记密码时见[常见问题](/guide/faq#忘记密码怎么办)。

## 目录、端口和运行用户

这几项在 `docker-compose.yml` 里改：

| 要改什么 | 怎么写 |
| --- | --- |
| 视频目录 | `volumes` 里加一行 `/你的目录:/media/名字:ro` |
| 数据目录 | `volumes` 里 `./data:/app/data` 的左边 |
| 访问端口 | `ports` 里 `27580:80` 的左边 |

运行用户和时区写在 `.env`：

| 变量 | 默认值 | 作用 |
| --- | --- | --- |
| `PUID` | `1000` | 用哪个用户运行，用 `id -u` 查看。 |
| `PGID` | `1000` | 用哪个用户组运行，用 `id -g` 查看。 |
| `TZ` | UTC | 时区，例如 `Asia/Shanghai`。决定日志时间和文件夹的添加时间；定好后不要再改，否则新旧记录会差几个小时。 |

`MEDIA_ROOT`、`DATA_DIR` 和 `PORT` 是容器里面的位置，默认分别是 `/media`、`/app/data` 和 `80`。按上面的方法挂载目录和端口时不用管它们。

## 扫描

| 变量 | 默认值 | 作用 |
| --- | --- | --- |
| `SCAN_ON_STARTUP` | `true` | 启动时扫描一次。填 `false` 关闭。 |
| `FILE_WATCHER_ENABLED` | `true` | 文件有变化时自动扫描。填 `false` 关闭。 |
| `FILE_WATCHER_FORCE_POLLING` | 自动 | 怎样发现文件变化。不填时在容器里定时查看目录，NAS、网络盘和 Docker Desktop 都能用。视频在本机硬盘上、想让硬盘多休息时，可以填 `false`，改为等系统通知。 |
| `FILE_WATCHER_POLL_DELAY_MS` | `1000` | 定时查看的最短间隔，单位毫秒。片库大时会自动放慢，最长一分钟一次。 |

## 刮削

| 变量 | 默认值 | 作用 |
| --- | --- | --- |
| `TMDB_ACCESS_TOKEN` | 空 | TMDB 读访问令牌。建议直接填在设置的“刮削器”里。 |
| `JAVDB_BASE_URL` | `https://www.javdatabase.com` | Javdatabase 的网址，一般不用改。 |

需要通过代理访问 TMDB 时，在 `.env` 里填 `HTTP_PROXY` 和 `HTTPS_PROXY`。自己上传的刮削器插件不走代理。

### 刮削速度

| `config.json` 里的名字 | 环境变量 | 默认值 | 作用 |
| --- | --- | --- | --- |
| `scrape_concurrency_per_library` | `SCRAPE_CONCURRENCY_PER_LIBRARY` | `8` | 一个媒体库同时刮削几个文件夹。 |
| `scrape_global_concurrency` | `SCRAPE_GLOBAL_CONCURRENCY` | `16` | 所有媒体库合计同时刮削几个。 |
| `scraper_api_concurrency` | `SCRAPER_API_CONCURRENCY` | `8` | 同时向一个来源发多少个请求。 |
| `scraper_http_timeout` | `SCRAPER_HTTP_TIMEOUT` | `10` | 每次请求最多等几秒，可以填 1 到 60。网络较慢、经常提示“没有及时响应”时调大。 |

默认值适合大多数情况。经常提示请求过多时可以调小。

还没有创建管理员时，写在 `.env` 里就行。已经在用时这样改：

1. 停下容器：`docker compose stop`
2. 修改 `data/config.json` 里对应的数字。
3. 重新启动：`docker compose start`

## 放在反向代理后面

用 Nginx、Caddy、Traefik 等转发时，把代理的地址填进 `.env`：

```bash
TRUSTED_PROXIES=172.16.0.0/12
```

只能填 IP 或网段，多个用逗号分隔。填域名或容器名会无法启动。

不知道填什么时，先不填，从代理访问一次，再看日志。日志会直接给出该填的地址：

```bash
docker logs mediatree 2>&1 | grep TRUSTED_PROXIES
```

不填有两个影响：

- 所有人会被当成同一个来源，有人连续输错密码，其他人登录也要等。
- 外部播放列表里的地址会写成 `http://`，HTTPS 站点上可能播放不了。

放到公网时，请使用 HTTPS 和强密码。

## 自动备份

在设置的“数据与更新”里打开“定时备份数据库”，默认是关着的。

- 可以选多久备份一次、保留几份。默认每天一次，留 7 份。
- 点“立即备份”会马上备份一次。手动备份不会被自动清理。
- 列表里的每一份都能直接恢复或删除。恢复会覆盖现在的数据。
- 文件存在 `data/backups/`。

自动备份包含影片资料、观看记录、收藏和标签，不包含封面。要连封面一起备份，点“下载完整备份 (含封面图)”。

所有备份都不包含设置和你放进去的字体。换机器时，请另外保存 `data/config.json` 和 `data/fonts/`。`config.json` 里有 TMDB 令牌和密码校验信息，不要发给别人。

::: tip 数据目录所在的硬盘坏了，里面的备份也会一起丢
重要的备份请下载一份，存到别的地方。
:::

## 获取 TMDB 读取访问令牌

1. 注册或登录 [TMDB](https://www.themoviedb.org/)。
2. 打开 [API 设置](https://www.themoviedb.org/settings/api)，按提示申请。
3. 复制 **API Read Access Token**，以 `eyJ` 开头。旁边较短的 API Key 不能用。
4. 填到设置的“刮削器”里，点“保存刮削设置”。

没有令牌也能扫描和播放。动漫可以用 Bangumi，电影和电视剧的海报与资料会少很多。
