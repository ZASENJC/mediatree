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
  <a href="https://github.com/ZASENJC/mediatree/blob/main/CHANGELOG.md"><img src="https://img.shields.io/badge/version-1.2.00-blue?style=flat-square" alt="Version"></a>
  <a href="https://github.com/ZASENJC/mediatree/blob/main/LICENSE"><img src="https://img.shields.io/badge/license-MIT-green?style=flat-square" alt="License"></a>
  <img src="https://img.shields.io/badge/rust-stable-B7410E?style=flat-square&logo=rust" alt="Rust">
  <img src="https://img.shields.io/badge/react-18-61DAFB?style=flat-square&logo=react" alt="React">
  <img src="https://img.shields.io/badge/docker-amd64|arm64-2496ED?style=flat-square&logo=docker" alt="Docker">
  <a href="https://github.com/ZASENJC/mediatree-app"><img src="https://img.shields.io/badge/android-app-3DDC84?style=flat-square&logo=android&logoColor=white" alt="Android App"></a>
</p>

MediaTree is built for people who keep movies, TV shows, anime, and private niche libraries on their own disks. Point it at your folders, let it scan and enrich the files, then watch from the browser or stream to external players without running a heavy media stack.

> **On 1.1.03 or earlier?** Version 1.2.00 moves the backend from Python to Rust and needs a new image. Your data and sign-ins are kept. Read the [upgrade steps](https://zasenjc.github.io/mediatree/en/guide/updates#from-the-python-version-to-the-rust-version) and make a backup first.

## Why MediaTree

- **Your files stay where they are** - mount existing folders read-only and keep the original directory structure.
- **Metadata without manual busywork** - get posters, titles, cast, seasons, episodes, and details from TMDB, Bangumi, and Javdatabase, and from NFO files next to your videos. New episodes are filled in automatically.
- **Your progress stays with you** - watch progress, favorites, and tags follow a file when you rename or move it. A disk that goes offline does not cost you any records.
- **Easy to find things** - search Chinese titles by pinyin, and let the health check list missing episodes, missing covers, and possible duplicates.
- **Clearer folder browsing** - folder pages can show Chinese or English TMDB title logos, while episodes without stills fall back to shared landscape artwork.
- **Extras stay out of the way** - put them in an `sp` folder inside the movie folder. They are hidden by default and shown on request.
- **A player made for real libraries** - stream directly, seek, transcode on demand, render ASS/SSA subtitles, use picture-in-picture, or open in IINA, mpv, and VLC.
- **Updates without worry** - back up the database automatically, and go back to the previous version by itself when a new one does not start.
- **Simple to run at home** - Docker Compose, SQLite, persistent `./data`, linux/amd64 and linux/arm64 images.
- **Extensible** - upload scraper plugins for more sites, and import themes to change the look.

The web interface is in Chinese.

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

Create `.env` (it can be empty) and `docker-compose.yml`, update the data and media paths, then start the container.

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

Open `http://localhost:27580`, create the administrator account, and choose a scraper for each library. Scanning starts when you save.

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

The image includes WenQuanYi Micro Hei and Source Han Sans. If ASS/SSA subtitles still miss characters, put the font files in `data/fonts/`.

## Configuration You Usually Need

| Variable | What it does |
|---|---|
| `AUTH_USER` / `AUTH_PASS` | Presets the admin login; leave empty to create it on first launch |
| `PUID` / `PGID` | UID/GID used to run the container; on Linux/macOS check them with `id -u` and `id -g` |
| `TZ` | Time zone, for example `Europe/London`; UTC when unset |
| Media mounts | Configure in `docker-compose.yml` `volumes`, for example `/host/movies:/media/movies:ro` |
| Data mount | Configure in `docker-compose.yml` `volumes`, for example `./data:/app/data` |
| Web port | Configure in `docker-compose.yml` `ports`, for example `27580:80` |
| `TRUSTED_PROXIES` | IP address or network of your reverse proxy, such as Nginx or Caddy |
| TMDB read access token | Enter it under Scrapers (刮削器) in the settings; see the [docs](https://zasenjc.github.io/mediatree/en/guide/configuration#getting-a-tmdb-read-access-token) |

Libraries, scrapers, automatic backup, and other everyday settings are in the web page. See [Configuration](https://zasenjc.github.io/mediatree/en/guide/configuration) and [.env.example](.env.example) for all options.

## Updates

Open Data and updates (数据与更新) in the settings and click Check for updates (检查更新):

- **App package update** (应用包更新): click Download and update (下载并更新). The service restarts by itself. If the new version does not start, MediaTree goes back automatically. You can also switch back yourself.
- **Full image update needed** (需要完整镜像更新): run these two commands on the host.

```bash
docker compose pull
docker compose up -d
```

For backups, going back, and moving from the Python version, see [Updates & Rollback](https://zasenjc.github.io/mediatree/en/guide/updates).

## Architecture

The backend is written in Rust, the frontend in React and TypeScript. Both run in one container:

- `mt-host` starts and watches the other processes. A service with a problem is restarted alone, and the rest keep running.
- `mt-gateway` handles sign-ins and web requests. `mt-storaged` is the only writer of the SQLite database.
- Scanning, metadata, playback, subtitles, backups, updates, and other features each run in their own process.
- Scrapers are Wasm plugins. They run in isolation and can only reach the sites they declare.

See the [architecture map](docs/ARCHITECTURE.md) (Chinese) for details.

## Development

You need Rust stable, Node.js 22 or newer, and Docker:

```bash
# Build the image
docker build -t mediatree:local .

# Backend checks
cd rust && cargo clippy --locked --workspace --all-targets -- -D warnings && cargo test --locked --workspace

# Frontend
cd frontend && npm ci --legacy-peer-deps && npm run dev
```

[CONTRIBUTING.md](CONTRIBUTING.md) has the full requirements and checks (Chinese). To write a scraper plugin, see the [plugin guide](https://zasenjc.github.io/mediatree/development/scraper-plugin-guide) (Chinese).

## Documentation

| Document | Description |
|---|---|
| [Docs Site](https://zasenjc.github.io/mediatree/en/) | Recommended entry for deployment, configuration, scraping, updates, API, and development docs |
| [Documentation map](docs/README.md) | Index of repository docs (Chinese) |
| [Architecture map](docs/ARCHITECTURE.md) | Processes, modules, and repository layout (Chinese) |
| [CONTRIBUTING.md](CONTRIBUTING.md) | Development setup, checks, and commit conventions (Chinese) |
| [README.md](README.md) | 简体中文 README |
| [CHANGELOG.md](CHANGELOG.md) | Version history and release notes |
| [CLAUDE.md](CLAUDE.md) | Development and AI-assisted maintenance notes |

## Community / Channels

- Telegram group: [Join the discussion](https://t.me/mediatree_group)
- Telegram update channel: [Subscribe to updates](https://t.me/mediatreex)

## License

MIT © [ZASENJC](https://github.com/ZASENJC)
