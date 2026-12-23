# Configuration

Everyday settings are in the web page, behind the gear icon at the top right. They take effect at once. `.env` is only for a few deployment options. After you change it, recreate the container:

```bash
docker compose up -d
```

::: warning Values you have saved win
When you first create the administrator or save the settings, the account, the TMDB token and the scraping limits are written to `data/config.json`. From then on, the same names in `.env` have no effect. Change the account and the token in the settings page. For the limits, see [Scraping speed](#scraping-speed).
:::

## Administrator account

| Variable | Default | Purpose |
| --- | --- | --- |
| `AUTH_USER` | empty | Sets the administrator name in advance. |
| `AUTH_PASS` | empty | Sets the administrator password in advance. |

If both are empty, the first visit asks you to create the administrator. This is the better way, because the password does not stay in `.env`.

Later, change the name and password under **Account security** (账号安全). All other devices are signed out at once.

If you forgot the password, see the [FAQ](/en/guide/faq#i-forgot-the-password).

## Folders, port and user

Change these in `docker-compose.yml`:

| To change | Edit |
| --- | --- |
| Video folders | Add `/your/folder:/media/name:ro` under `volumes` |
| Data folder | The left side of `./data:/app/data` under `volumes` |
| Port | The left side of `27580:80` under `ports` |

Set the user and the time zone in `.env`:

| Variable | Default | Purpose |
| --- | --- | --- |
| `PUID` | `1000` | User to run as. Find yours with `id -u`. |
| `PGID` | `1000` | Group to run as. Find yours with `id -g`. |
| `TZ` | UTC | Time zone, for example `Europe/London`. Used for log times and the time folders were added. Set it once: changing it later leaves old and new records a few hours apart. |

`MEDIA_ROOT`, `DATA_DIR` and `PORT` are locations inside the container: `/media`, `/app/data` and `80`. You do not need them when you mount folders and ports as shown above.

## Scanning

| Variable | Default | Purpose |
| --- | --- | --- |
| `SCAN_ON_STARTUP` | `true` | Scan once at startup. `false` turns it off. |
| `FILE_WATCHER_ENABLED` | `true` | Scan when files change. `false` turns it off. |
| `FILE_WATCHER_FORCE_POLLING` | automatic | How changes are found. When unset, MediaTree looks at the folders regularly inside a container. This works with a NAS, network drives and Docker Desktop. If your videos are on a local disk and you want the disk to rest, set `false` to wait for system notifications instead. |
| `FILE_WATCHER_POLL_DELAY_MS` | `1000` | Shortest time between two looks, in milliseconds. Large libraries slow down by themselves, to once a minute at most. |

## Scraping

| Variable | Default | Purpose |
| --- | --- | --- |
| `TMDB_ACCESS_TOKEN` | empty | TMDB read access token. Better set under **Scrapers** (刮削器) in the settings. |
| `JAVDB_BASE_URL` | `https://www.javdatabase.com` | Address of Javdatabase. Normally left alone. |

If you need a proxy to reach TMDB, set `HTTP_PROXY` and `HTTPS_PROXY` in `.env`. Scraper plugins that you upload do not use the proxy.

### Scraping speed

| Name in `config.json` | Environment variable | Default | Purpose |
| --- | --- | --- | --- |
| `scrape_concurrency_per_library` | `SCRAPE_CONCURRENCY_PER_LIBRARY` | `8` | Folders scraped at the same time in one library. |
| `scrape_global_concurrency` | `SCRAPE_GLOBAL_CONCURRENCY` | `16` | Folders scraped at the same time in all libraries. |
| `scraper_api_concurrency` | `SCRAPER_API_CONCURRENCY` | `8` | Requests sent to one source at the same time. |
| `scraper_http_timeout` | `SCRAPER_HTTP_TIMEOUT` | `10` | Seconds to wait for each request, from 1 to 60. Raise it if your network is slow and sources often time out. |

The defaults suit most people. Lower them if a source often reports too many requests.

Before you create the administrator, setting them in `.env` is enough. Afterwards:

1. Stop the container: `docker compose stop`
2. Change the number in `data/config.json`.
3. Start it again: `docker compose start`

## Behind a reverse proxy

If you use Nginx, Caddy, Traefik or similar, put the address of the proxy in `.env`:

```bash
TRUSTED_PROXIES=172.16.0.0/12
```

Only IP addresses and networks are accepted, separated by commas. MediaTree does not start if you enter a domain or container name.

If you do not know the address, leave it out, open MediaTree through the proxy once, and look at the log. It tells you the value to use:

```bash
docker logs mediatree 2>&1 | grep TRUSTED_PROXIES
```

Without this setting:

- All visitors count as one. When somebody enters a wrong password several times, everybody has to wait before signing in.
- Playlists for external players contain `http://` addresses, which may not play on an HTTPS site.

Use HTTPS and a strong password when MediaTree is reachable from the internet.

## Automatic backup

Turn on **Back up the database regularly** (定时备份数据库) under **Data and updates** (数据与更新). It is off by default.

- Choose how often to back up and how many copies to keep. The default is once a day and 7 copies.
- **Back up now** (立即备份) makes a copy at once. Copies you make yourself are never cleaned up automatically.
- Every copy in the list can be restored or deleted. Restoring replaces the current data.
- The files are in `data/backups/`.

An automatic backup contains movie information, watch history, favorites and tags. It has no covers. To include them, use **Download full backup** (下载完整备份 (含封面图)).

No backup contains the settings or the fonts you uploaded. When you move to another machine, also save `data/config.json` and `data/fonts/`. `config.json` contains your TMDB token and password check data, so do not share it.

::: tip If the disk with the data folder fails, these backups are lost too
Download important backups and keep them somewhere else.
:::

## Getting a TMDB Read Access Token

1. Register or sign in to [TMDB](https://www.themoviedb.org/).
2. Open [API Settings](https://www.themoviedb.org/settings/api) and follow the steps.
3. Copy the **API Read Access Token**. It starts with `eyJ`. The shorter API Key does not work.
4. Enter it under **Scrapers** (刮削器) in the settings and click **Save** (保存刮削设置).

You can scan and play without a token. Bangumi covers anime, but movies and TV shows will have far fewer posters and details.
