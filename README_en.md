<p align="center">
  <img src="docs/assets/logo.png" alt="MediaTree" width="112" />
</p>

<h1 align="center">MediaTree</h1>

<p align="center">
  <strong>Turn local video folders into a polished private streaming library.</strong><br>
  Supports movies, anime, and JAV.
</p>

<p align="center">
  <strong>English</strong> · <a href="README.md">简体中文</a> · <a href="#quick-deploy">Quick Deploy</a> · <a href="https://zasenjc.github.io/mediatree/en/">Docs Site</a> · <a href="CHANGELOG.md">Changelog</a>
</p>

<p align="center">
  <a href="https://github.com/ZASENJC/mediatree/blob/main/CHANGELOG.md"><img src="https://img.shields.io/badge/version-1.1.02-blue?style=flat-square" alt="Version"></a>
  <a href="https://github.com/ZASENJC/mediatree/blob/main/LICENSE"><img src="https://img.shields.io/badge/license-MIT-green?style=flat-square" alt="License"></a>
  <img src="https://img.shields.io/badge/python-3.12+-blue?style=flat-square&logo=python" alt="Python">
  <img src="https://img.shields.io/badge/react-18-61DAFB?style=flat-square&logo=react" alt="React">
  <img src="https://img.shields.io/badge/docker-amd64|arm64-2496ED?style=flat-square&logo=docker" alt="Docker">
  <a href="https://github.com/ZASENJC/mediatree-app"><img src="https://img.shields.io/badge/android-app-3DDC84?style=flat-square&logo=android&logoColor=white" alt="Android App"></a>
</p>

MediaTree is built for people who keep movies, TV shows, anime, and private niche libraries on their own disks. Point it at your folders, let it scan and enrich the files, then watch from the browser or stream to external players without running a heavy media stack.

## Why MediaTree

- **Your files stay where they are** - mount existing folders read-only and keep the original directory structure.
- **Metadata without manual busywork** - scrape posters, titles, cast, seasons, episodes, and details from TMDB, Bangumi, and Javdatabase.
- **Clearer folder browsing** - folder pages can show Chinese or English TMDB title logos, while episodes without stills fall back to shared landscape artwork.
- **A player made for real libraries** - stream directly, seek with HTTP Range, transcode on demand, render ASS/SSA subtitles, show playback state in the browser tab, and open in IINA, mpv, VLC, or PiP.
- **Useful from day one** - browse by library, folder tree, favorites, categories, or seasons; scan on startup or let the file watcher pick up changes.
- **Works with more than the web UI** - the web player can generate external playback links and M3U playlists for VLC, IINA, and mpv.
- **Simple to run at home** - Docker Compose, SQLite, persistent `./data`, linux/amd64 and linux/arm64 images.

For a mobile experience, pair it with the standalone Android client [ZASENJC/mediatree-app](https://github.com/ZASENJC/mediatree-app). It can connect to MediaTree, and it also works as an independent client for Jellyfin, Emby, SMB, and WebDAV.

## Screenshots

| Library | Player |
|---|---|
| ![Home](https://img.qunq.de/file/1779640696711_home_no_text.png) | ![Player](https://img.qunq.de/file/1779640693184_movie.png) |
| Poster grid for scanned libraries | Streaming with rich details and subtitles |

| Browse | Settings |
|---|---|
| ![Browse](https://img.qunq.de/file/1779640700855_browser.png) | ![Settings](https://img.qunq.de/file/1779640699625_settings.png) |
| Folder tree and season navigation | Library, scraper, backup, and update controls |

## Quick Deploy

Create `.env` and `docker-compose.yml`, update the data and media paths in the comments, then start the container. You can either preset the admin account or create it on first launch.

```yaml
services:
  mediatree:
    image: zasenjc/mediatree:latest
    container_name: mediatree
    restart: unless-stopped
    init: true
    stop_grace_period: 30s
    user: "${PUID:-1000}:${PGID:-1000}"
    security_opt:
      - no-new-privileges:true

    ports:
      # Left side is the host port. Open http://localhost:27580 after startup.
      - "27580:80"

    volumes:
      # Persistent data: database, covers, fonts, backups, and app-package updates.
      - ./data:/app/data

      # Mount your media folder as read-only. Change the left side to your real host path.
      - /path/to/your/movies:/media/movies:ro
      # Add more media folders if needed.
      # - /path/to/your/anime:/media/anime:ro

      # Optional: let Settings perform full Docker image updates.
      # This gives the container Docker control on the host; app-package updates do not need it.
      # - /var/run/docker.sock:/var/run/docker.sock

    env_file:
      - .env
    environment:
      # Internal service port. Usually keep this unchanged.
      PORT: "80"

    healthcheck:
      test: ["CMD", "curl", "-fsS", "http://127.0.0.1:80/api/health"]
      interval: 30s
      timeout: 5s
      retries: 3
      start_period: 20s

    logging:
      driver: "json-file"
      options:
        max-size: "10m"
        max-file: "3"
```

Start:

```bash
docker compose up -d
```

Open `http://localhost:27580`, sign in, scan your library, and start watching. If `AUTH_USER` / `AUTH_PASS` are not preset, the first launch asks you to create an admin account.

You can also clone the repo and use the example config:

```bash
git clone https://github.com/ZASENJC/mediatree.git
cd mediatree
cp .env.example .env
cp docker-compose.example.yml docker-compose.yml

# Edit .env and docker-compose.yml, then start.
docker compose up -d
```

Docker Hub image: `zasenjc/mediatree:latest`

The default image is size-optimized. It includes the lightweight `fonts-wqy-microhei` package and the bundled frontend subtitle fallback font, but it does not include full Noto CJK or emoji font packages by default. Upload custom fonts in Settings when you need wider subtitle coverage; maintainers only build with `INCLUDE_FULL_CJK_FONTS=true` or `INCLUDE_EMOJI_FONT=true` when a release explicitly needs those larger font packages.

## Configuration You Usually Need

| Variable | What it does |
|---|---|
| `AUTH_USER` / `AUTH_PASS` | Presets the admin login; leave empty to create it on first launch |
| `PUID` / `PGID` | UID/GID used to run the container; on Linux/macOS check them with `id -u` and `id -g` |
| Media mounts | Configure in `docker-compose.yml` `volumes`, for example `/host/movies:/media/movies:ro` |
| Data mount | Configure in `docker-compose.yml` `volumes`, for example `./data:/app/data` |
| Web port | Configure in `docker-compose.yml` `ports`, for example `27580:80` |
| `TMDB_ACCESS_TOKEN` | Optional, improves TMDB scraping; see the [docs](https://zasenjc.github.io/mediatree/en/guide/configuration#getting-a-tmdb-read-access-token) |

Javdatabase is now provided as a built-in scraper plugin; choose `Javdatabase` for the relevant library in Settings to use it. Scraper cache TTLs and the Javdatabase request interval are managed internally instead of being tuned from Settings or environment variables. Manual scans, rescrapes, and manual apply actions bypass cache, and empty results are not cached, so stale empty responses do not block later metadata fixes.

See [.env.example](.env.example) for all options. Detailed setup, scraper behavior, playback, and troubleshooting live in the [Docs Site](https://zasenjc.github.io/mediatree/en/).

## Updates

Most updates can be installed directly from Settings. MediaTree downloads a small app package into `./data`, so you usually do not need to pull a new Docker image. After an app-package update restarts successfully, MediaTree keeps the current package and one rollback package, then removes older packages. New installs that use `zasenjc/mediatree:latest` also start from the newest version.

For app-package releases, maintainers now build and push `zasenjc/mediatree:latest` locally instead of syncing DockerHub through GitHub Actions. Existing installs keep using the Settings app-package path, while new installs still start from the latest application baseline.

Some releases show "full image update required". That usually means the runtime changed too, such as Python, ffmpeg, fonts, or startup behavior. The simplest path is to run the two host-side commands below. If you want Settings to perform full image updates automatically, mount `/var/run/docker.sock:/var/run/docker.sock` in `docker-compose.yml` and use an image that includes the Docker CLI; this gives the container control over Docker on the host, so leave it unmounted if you are unsure.

For full image updates:

```bash
docker compose pull
docker compose up -d
```

## Windows Desktop App

The Windows desktop app is a native client for a MediaTree server that is already running. It lets you browse and play your library on a PC. It has no server of its own: libraries, scanning and metadata stay on the server. It needs 64-bit Windows 10 version 2004 or later, and a server running 1.0.15 or later.

> There is no public installer yet. Once released, it will be on the [Releases](https://github.com/ZASENJC/mediatree/releases) page as a file starting with `MediaTree-Windows-`.

- **First start**: enter the server address (for example `192.168.1.10:27580`), user name and password, then choose "测试连接" (Test connection). If it fails, the app tells you why. If the server has no admin account yet, you can create one here.
- **Several servers**: add, edit, remove and switch servers in "设置 → 服务器" (Settings → Servers). Jellyfin and Emby servers work too. Windows encrypts saved passwords for the current user.
- **Lost connections**: when the server cannot be reached, a banner says so and keeps checking. If playback stops, "重试" (Retry) continues from the same position.
- **HTTPS**: only certificates that Windows trusts are accepted. For a self-signed certificate, install its root certificate in Windows first.
- **Two kinds of updates**: "设置 → 更新" (Settings → Updates) shows the server version and the version of this Windows app separately.

**Upgrading from a version with a built-in server**: the new version no longer runs a server on your PC, and it does not touch your old data. On first start it shows where the old data is. To keep using it, stop your server, copy everything in the old data folder into the server's `data` folder, start the server, and sign in with your old account. File paths on the server differ from Windows, so videos have to be scanned again, and earlier watch progress and favorites are not matched automatically.

The app's interface is in Chinese.

## Documentation

| Document | Description |
|---|---|
| [Docs Site](https://zasenjc.github.io/mediatree/en/) | Recommended entry for deployment, configuration, scraping, updates, API, and development docs |
| [README.md](README.md) | 简体中文 README |
| [CHANGELOG.md](CHANGELOG.md) | Version history and release notes |
| [CLAUDE.md](CLAUDE.md) | Development and AI-assisted maintenance notes |

## Community / Channels

- Telegram group: [Join the discussion](https://t.me/mediatree_group)
- Telegram update channel: [Subscribe to updates](https://t.me/mediatreex)

## License

MIT © [ZASENJC](https://github.com/ZASENJC)
