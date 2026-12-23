**English** | [简体中文](CHANGELOG_zh-CN.md)

# Changelog

All notable changes to MediaTree are documented here.

---

## 1.2.00 (2026-12-23)

The backend was rewritten from Python to Rust. The database schema and configuration file are unchanged, so you can go back to 1.1.03 with the same data.

### Added

- **Pinyin search**: typing `zangsong` or `zsdfll` finds “葬送的芙莉莲”
- **Library health check**: lists missing episodes, unmatched titles, missing covers and likely duplicates
- **Automatic backups**: back up the database on a schedule, choose how many copies to keep, and restore from Settings
- **Task center**: follow scans, scrapes and backups, and cancel them
- **Service status**: see whether each service is running and restart one from Settings
- **New episodes fill themselves in**: episodes added to a matched series get their details automatically. If a title or still is not available on air day, it is checked again daily
- **Unmark as watched**
- **Subtitle fonts**: upload and delete subtitle fonts in Settings instead of copying files by hand

### Data safety

- Renaming or moving a file keeps its progress, favorites and tags
- A disconnected disk, a replaced disk or a failed mount no longer deletes movie records. Records removed by a scan are kept for 180 days and return when the file does
- A failed restore is undone instead of leaving a damaged database
- With a damaged database the app still starts and can restore a backup; the old files are kept
- If a new version fails to start, the last working version is started again and the reason is shown
- If files of the installed app package are damaged, the last working version is used. A service that was stopped after repeated errors is tried again when the container restarts
- Folder actions no longer affect other folders with similar names
- If a new cover fails to download, the old one is kept
- A scan no longer replaces a cover you chose, and an episode still no longer replaces the real cover
- When a scan keeps records because files could not be found, it says why

### Fixed

- Movies stored directly in a library's root folder are now scraped and listed on the home page
- Downloading a backup from Settings works. Downloaded backups no longer pile up on the server
- Replacing the full Docker image from Settings keeps ports, networks, resource limits and passwords containing `$`. If a setting cannot be kept, nothing is changed and the manual command is shown
- If the new image cannot serve the web page or one of its services does not start, the previous container is used again
- Logs use the local time zone (set `TZ` in `.env`)
- Title, year, duration and movie IDs from NFO files are used. Movies with an NFO and a poster also get cast, ratings and descriptions online, and what the NFO says is kept
- External subtitles in GBK and Big5 are readable
- Covers can be replaced from an image link
- When a file or folder name contains a year, titles from that year are preferred, so remakes are no longer mixed up
- Episode numbers written as “Title - 01” or in full-width digits are recognized, and technical tags no longer stay in titles
- Transcoded playback shows the full duration and supports seeking and resuming
- Rolling back to the version built into the image takes effect
- Errors from a metadata source are explained instead of being shown as “not found”
- When a sign-in expires, you sign in again on the same page. Playback is not interrupted, and unsaved progress is stored after you sign in
- When the network is unstable or the service is restarting, the page retries and explains the problem instead of staying blank
- The episode list can be opened in full screen and no longer closes by itself
- Dialogs, menus and movie cards work with the keyboard. Ctrl+click opens a card in a new tab
- Folder and Browse pages with many movies respond much faster while opening

### Security

- Repeated wrong passwords require a wait before trying again
- Changing the password signs out other devices immediately
- Uploaded plugins run in isolation and can only reach the sites they declare
- Update packages are signed. Packages with a missing or wrong signature are refused
- Dangerous paths in update packages and backups are rejected

### Before you upgrade

- A full Docker image update is required; the app package cannot be used. Replace the image on the host. Do not use the full image update in the old version's settings, which loses some container settings
- Before upgrading, stop the container and copy the whole data directory. A "full" backup made by the old version can miss recent data, so do not rely on it
- Uploaded Python scraper plugins stop working and must be rewritten in the new format. Libraries that used one switch to the default source, Settings says so, and existing details stay. Built-in sources are not affected
- The first metadata run after upgrading completes movies that used to be skipped. In a large library this takes a while; the task center shows its progress and can cancel it
- The first scan after upgrading records file identities. Renames and moves are recognized from the second scan on
- Memory use is higher: about 150-180 MB when idle, and about 280 MB with 10,000 movies (about 85 MB before), up to about 400 MB after many scans. Check that small devices have room

### Known limits

In these rare cases, progress may not follow a file that was renamed, moved or replaced, or may go to another title:

- A file under 1 MB is renamed while it moves to another disk, or any file is renamed while it moves to a FAT or exFAT disk
- Two movies have exactly the same size and modification time
- The file of one movie record was replaced more than once, and an earlier file comes back
- A watched file is deleted while the disk with its copy is not connected. Putting the original file back restores the progress
- Two files with the same title and episode number but different words in the leading brackets count as the same episode, such as “[动画] 三体 第1集” and “[真人] 三体 第1集”
- After you restore an older backup and clear a movie's progress, deleting its file and putting it back brings the old progress back

The “show specials” setting of a folder does not follow when the folder is renamed. Set it again.

---

## 1.1.03 (2026-12-23)

### Data safety

- A scan no longer deletes the records of a library whose disk is offline, not mounted or empty. Previously one scan in that state removed every record, and watch progress and favorites could not be recovered when the disk came back
- Records are also kept when more than half of a library with 20 or more files disappears at once. The scan result and the log say why nothing was deleted
- A full Docker image update started from Settings replays the real environment values. For containers made with `docker run`, the sign-in name and password were replaced with `***`
- That update also keeps named volumes and the user, security, log and device settings. For containers made with `docker run`, the old container is started again if the new one exits within 15 seconds

### Release Type

- App package update; a full Docker image update is not required
- Records that an earlier scan already deleted cannot be restored by this update. Restore them from a backup
- If you once used the full image update in Settings with a `docker run` container, check that the sign-in name and password are not `***`

---

## 1.1.02 (2026-12-22)

### Security

- Media access tokens are rejected until an admin account exists. The signing key no longer falls back to a fixed value, and the undocumented `MEDIATREE_MEDIA_TOKEN_SECRET` variable is no longer read
- An unreadable or damaged `config.json` now locks sign-in and first-run setup with an explanatory 503 instead of reopening admin registration. The damaged file is never overwritten
- `config.json` is written to a temporary file, synced, and renamed into place. Setup and password changes return an error when credentials cannot be saved
- App update packages that contain symbolic or hard links are rejected before extraction

### Release Type

- App package update; a full Docker image update is not required
- If `config.json` is reported as unreadable after upgrading, restore it from a backup in the data directory and restart. Move it away first only if you want to run first-time setup again

---

## 1.1.01 (2026-07-14)

### Folder Browsing

- Added TMDB title artwork to folder headers, preferring Chinese logos, then English logos, and falling back to the folder title when artwork is unavailable
- Enlarged folder titles, simplified the hero controls, and removed the redundant generic folder label and in-page home button
- Changed episode cards to use episode stills first and fall back to shared folder landscape artwork in a responsive two-column mobile and adaptive desktop grid
- Kept shared landscape artwork cacheable across episode cards and stabilized offscreen 16:9 card sizing to avoid repeated downloads and scroll jumps

### Security

- Updated `pydantic-settings` to 2.14.2, `python-multipart` to 0.0.31, and `Pillow` to 12.3.0 to include their current security fixes

### Release Type

- Full Docker image update required so the patched Python dependencies are installed
- Docker Compose users should run `docker compose pull && docker compose up -d` on the host; new installs using `zasenjc/mediatree:latest` receive the refreshed baseline

---

## 1.1.0 (2026-06-21)

### Settings

- Changed Settings into a right-side drawer that opens above the current page instead of replacing the main route
- Expanded the Settings category rail so tab labels stay fully visible, while keeping the text small and the active selection surface wider
- Kept the Settings liquid-glass effect on the drawer panel only, so opening Settings no longer blurs or dims the page underneath
- Added a subtle GitHub project attribution link to the bottom of the Settings drawer
- Removed the deprecated global Javdatabase enable toggle; Javdatabase is now controlled through scraper selection and plugin registration only
- Kept only the TMDB Read Access Token in Settings scraper config and linked it to the token setup tutorial

### Library

- Reworked the home page so "Continue Watching" appears as a compact horizontal strip above the media library poster grid, with lighter section labels and no tab switcher
- Stabilized the home media library's initial layout so poster rows no longer slide down while the page finishes rendering
- Made home media library poster repositioning animate more naturally at a 60fps-tuned cadence when sorting or layout changes move cards

### Playback

- Made the detail page open with an autoplaying player fitted to the first viewport, while keeping title, metadata, and galleries below the player
- Let mobile and touch detail pages use the normal stacked player layout instead of forcing the first-viewport fit
- Preserved the normal embedded-player default so reused `VideoPlayer` instances do not autoplay unless a page opts in

### Maintenance

- Updated the frontend build toolchain and transitive development dependencies to clear current `npm audit` findings

### Release Type

- App-package update; no full Docker image update is required
- Docker Compose users can update from Settings; new installs using `zasenjc/mediatree:latest` receive the refreshed baseline

### Scraping

- Converted application-shipped scrapers to manifest-driven built-in plugins under `backend/app/builtin_plugins/scrapers`
- Kept uploaded scraper plugins isolated under `settings.data_dir/scraper_plugins` while `/api/scrapers` exposes built-ins and enabled uploaded plugins through the same registry

---

## 1.0.16 (2026-06-15)

### Library

- Changed home-page folder cards to show the source folder's raw video count while keeping Settings media-library counts grouped by TV season/display item

### Release Pipeline

- Slimmed Docker builds by making full Noto CJK and emoji fonts opt-in build arguments while keeping the default WenQuanYi and bundled subtitle fallback fonts
- Added a shared `scripts/build-app-package.sh` builder so local and GitHub release packaging strip pycache, bytecode, source maps, and local metadata consistently
- Updated the build/update rules to keep Docker and app-package artifacts small by default, with full Docker image updates required for runtime font policy changes

### Release Type

- Full Docker image update is required because this changes the Dockerfile/runtime font policy and release packaging path
- Docker Compose users should run `docker compose pull && docker compose up -d`

---

## 1.0.15 (2026-06-14)

### Library

- Media library counts now treat TV-season and folder entries as one displayed item, avoiding over-counting season-based content on the home page

### Playback

- Tuned player chrome auto-hide timing to reduce controls covering the video during playback
- Refined the episode switcher button glass styling so the player tool area feels lighter

### Removed

- Removed the Jellyfin/Emby compatibility API layer, including legacy `/System`, `/Users`, `/Items`, `/Videos`, `/Sessions`, `/Shows`, `/Library`, `/DisplayPreferences`, `/Genres`, and `/emby` routes
- Removed the separate Jellyfin token/auth mapper modules; browser playback, media-token streaming, external-player M3U handoff, and Web playback progress remain supported through MediaTree's native API

### Docs

- Removed the repository-maintained GitHub Wiki mirror under `docs/wiki*`; the VitePress docs site is now the canonical documentation entry
- Updated README and development docs to point users to the docs site instead of the legacy Wiki
- Updated README and docs-site pages so current setup guidance no longer advertises Jellyfin/Emby-compatible server access

### Release Pipeline

- Release publishing remains manually triggered, so ordinary `push` events do not publish a new version

### Release Type

- App-package update; no full Docker image update is required

---

## 1.0.14 (2026-06-10)

### Playback

- Updated the browser tab title on the detail playback page to reflect playback state: `▶ <title> - MediaTree` while playing and `⏸ <title> - MediaTree` while paused or ended
- Kept the playback title active while staying on the playback page and restored the original site title only after leaving the page
- Preferred the active episode label for the tab title when series episode data is available

### Updates

- Changed Settings update cards so older app-package versions show `回滚此版本`, while newer app-package versions show `下载并更新`
- Aligned confirmation, progress, and error wording with rollback vs update actions

### Release Type

- App-package update; no full Docker image update is required

---

## 1.0.13 (2026-06-09)

### Library

- Added folder-level specials support for media stored under `sp` directories, hidden from main listings by default and displayed in a separate specials section when enabled
- Kept specials out of scraping, search, favorites, continue watching, folder movie counts, and player episode lists while preserving original file titles for specials
- Changed detail-page specials into a local expand/collapse section so detail selection no longer toggles folder-page specials visibility
- Tightened Javdatabase scraping so explicit JAV code extraction drives scraping and prefix noise is cleaned before code matching

### Scraping

- Added the TMDB Collection scraper for movie-series collection metadata, including collection posters, backdrops, and overview data
- Added TMDB Collection to the automatic scraping search chain so manual auto searches can show collection candidates alongside TMDB Movie, TMDB TV, Bangumi, and allowed Javdatabase results
- Changed manual auto scraping to search and display all candidates from the automatic scraping chain instead of applying a scrape immediately
- Unified card rescrape behavior so right-click "Rescrape" uses the scraper configured on that media library and applies the result
- Limited Javdatabase to libraries explicitly configured with the Javdatabase scraper; it is not included in the automatic scraping chain for other libraries
- Changed scraper cache TTLs and Javdatabase request spacing into internal backend policy, removing the Settings/environment tuning knobs
- Made manual scans, rescrapes, manual scrape apply, and selected-result apply bypass scraper cache so user-requested refreshes fetch current data
- Stopped caching empty scraper results and automatically removes legacy empty cache rows when they are read
- Normalized Javdatabase throttling so search, direct, fuzzy, and detail requests all use the internal 3-second request interval

### Playback

- Added AC3 audio auto-transcoding for browser playback compatibility
- Prevented specials playback progress from appearing in continue watching

### Release Pipeline

- Added Docker image version labels so `zasenjc/mediatree:latest` exposes the application version baseline
- Added update-page detection for DockerHub `latest` drift after app-package releases, with maintainer guidance when the registry is behind the latest GitHub release
- Passed `MEDIATREE_VERSION` through `scripts/push-docker-release.sh` so local DockerHub pushes label both `latest` and versioned image releases correctly

### Release Type

- Full Docker image update is required because this release changes the Docker image metadata/update baseline, release publishing path, and Docker/runtime scraper policy defaults
- Docker Compose users should run `docker compose pull && docker compose up -d`

---

## 1.0.12 (2026-06-06)

### Branding

- Fixed the login page logo by serving `login-logo.png` and `site-logo.png` as explicit public frontend assets before authentication
- Removed the legacy runtime `frontend/public/logo.png` asset so runtime branding now uses only `login-logo.png` and `site-logo.png`
- Kept documentation logo references on `docs/assets/logo.png`, which remains separate from runtime UI assets

### Security

- Kept the public static asset allowlist limited to fixed brand asset filenames
- Preserved Jellyfin-compatible route 401 responses instead of letting the SPA fallback rewrite them to the frontend shell

### Release Pipeline

- Limited the GitHub Actions release workflow to tests, app-package assets, tag updates, and GitHub Release publication; it no longer logs in to DockerHub or publishes Docker images
- Changed DockerHub `latest` sync after app-package updates to a maintainer-local `scripts/push-docker-release.sh` build and push

### Release Type

- App-package update; no full Docker image update is required

---

## 1.0.11 (2026-06-06)

### Updates

- App-package updates now clean stale older app package directories and downloaded archives after the new package restarts successfully
- The current package and one valid previous package are retained so rollback and startup fallback remain available
- Unknown directories under `data/releases/` are ignored by cleanup to avoid removing user or future runtime files

### Security & Dependencies

- Updated the production React Router dependency chain to clear the same-origin redirect advisory reported by `npm audit --omit=dev`

### Release Pipeline

- App-package releases now also refresh DockerHub `zasenjc/mediatree:latest`, so new Docker installs start from the newest application baseline
- Full image releases continue to publish both the versioned Docker tag and `latest`

### Branding & Docs

- Restored login and favicon assets to local bundled files instead of remote image URLs
- Clarified Docker socket mounting for optional full image updates in README, compose examples, and wiki docs

### Release Type

- App-package update; no full Docker image update is required

---

## 1.0.10 (2026-06-06)

### Critical Security Update

- Reissued the authentication hardening as a full Docker image update so deployments refresh the base image and application baseline together
- Anonymous first-open access remains blocked: users without a valid session must stay on the login or first-launch admin setup screen
- Unauthenticated first-run setup, update checks, media library APIs, and selected Jellyfin-compatible media routes remain protected

### Branding

- Restored the runtime site favicon and login page logo to the repository-hosted rounded PNG logo
- Added `frontend/public/logo.png` so Docker image builds include the same logo used by the README and GitHub display

### Update Instructions

- Docker Compose: run `docker compose pull && docker compose up -d`
- Docker run: run `docker pull zasenjc/mediatree:1.0.10`, then recreate the container with your original parameters

### Release Type

- Full Docker image update is required

---

## 1.0.08 (2026-06-06)

### Security & Access Control

- Changed authentication to fail closed by default, so empty `AUTH_USER` / `AUTH_PASS` no longer opens anonymous access
- Added first-launch admin setup with signed session tokens and hashed password storage
- Blocked unauthenticated first-run setup, update checks, media library APIs, and selected Jellyfin-compatible media routes
- Updated the frontend so first-time or incognito visitors without a token stay on the login/setup screen instead of loading the media library UI

### Docs

- Clarified that `AUTH_USER` / `AUTH_PASS` preset the admin account; leaving them empty now starts the first-launch admin creation flow

### Release Type

- App-package update; no Docker image update is required

---

## 1.0.07 (2026-06-04)

### Continue Watching

- Renamed "Recent Watching" entry points to "Continue Watching"
- Refined continue-watching eligibility so unfinished movies, singles, and episodes appear after at least 1 minute of progress, while fully watched items are excluded
- Added next-episode selection for partially watched seasons and cleaned the Continue Watching page cards so only the flag marker remains
- Kept poster width stable while letting Continue Watching card covers adapt their height

### Player

- Restyled the episode switcher as a translucent liquid-glass hamburger button
- Synced the episode switcher visibility with the ArtPlayer control chrome so it appears and hides with the player UI

### Branding & Docs

- Updated README and wiki logo marks to use the new repository-hosted logo asset
- Temporarily switched the login page logo and site favicon to a remote transparent logo URL
- Removed unused local frontend logo/icon assets and a broken README detail screenshot link

### Release Type

- App-package update; no Docker image update is required

---

## 1.0.06 (2026-06-03)

### Auto Scraping

- Split automatic scraping watcher and scheduling policy into dedicated backend helpers so scan triggers are easier to test and maintain
- Changed automatic scraping from fixed-interval checks to media-root file-change triggers, including folder add/delete structure changes
- Default the watcher to polling inside containers, with `FILE_WATCHER_FORCE_POLLING` and `FILE_WATCHER_POLL_DELAY_MS` overrides, fixing missed Docker Desktop bind-mount changes

### Scrapers

- Corrected auto/TMDB scraper fallback descriptions to match the actual IMDB/TMDB ID → TMDB title → Bangumi order

### Release Type

- App-package update; no Docker image update is required

---

## 1.0.05 (2026-06-02)

### Branding

- Replaced the website favicon with the new MediaTree logo asset
- Replaced the login page logo mark with the new transparent PNG logo
- Updated README logo references to use the new repository-hosted PNG asset

### Release Type

- App-package update; no Docker image update is required

---

## 1.0.04 (2026-05-28)

### Full Image Update Required

- Marked this release as requiring a full Docker image update because the base frontend image, pinned backend runtime dependencies, container user, healthcheck, and compose runtime behavior changed
- Release manifests now carry `requires_image_update: true` plus an explicit reason so Settings can route users to the Docker image update path instead of app-package installation
- Settings now treats the highest installed image/app-package version as the single current version shown to users, so image and app-package releases stay on one shared version line without exposing layer-specific version splits in the UI
- When Docker CLI or `docker.sock` is unavailable, Settings now shows explicit host-side guidance to use `docker compose pull && docker compose up -d` instead of exposing raw container errors
- Container startup now automatically prefers the newer base image version over an older persisted app-package, so full image updates are no longer masked by stale `data/releases/current` pointers
- Stale failed Docker update status is now cleared once the target version is already installed, preventing old Docker CLI errors from reappearing on the current-version card

### Security & Access Control

- Replaced static bearer auth with signed session tokens and added short-lived media tokens for streams, covers, thumbnails, subtitles, external playlists, and static media files
- Hardened remote image fetching and local image serving so only safe image URLs and expected local roots are served
- Tightened backup restore extraction to reject unsafe archive members, links, device files, and tar paths escaping `data_dir`
- Redacted sensitive environment values from Docker self-update command logs and status output
- Made Jellyfin name/password authentication fail closed when primary app auth is not configured

### Setup & Scraper Configuration

- Fixed first-run setup so TMDB access token/API configuration can be saved before an authenticated session exists
- Cleared the frontend config cache after Settings saves scraper/TMDB configuration, so manual scraping immediately sees the updated TMDB state

### Build & Release Pipeline

- Added project Codex/ECC initialization files under `.agents/` and `.codex/`, plus CI validation for backend tests, backend compilation, and frontend builds
- Pinned backend dependencies with `backend/constraints.txt` while keeping `uvicorn[standard]` extras in `backend/requirements.txt`
- Updated Docker builds to Node 22, Python 3.12 dependency constraints, a non-root runtime user, and an HTTP healthcheck

---

## 1.0.03 (2026-05-25)

### App-Package Updates

- **Lightweight app-package updates**: Settings now downloads `mediatree-app-<version>.tar.gz` into `/app/data/releases`, so routine releases no longer need a full Docker image pull
- **Docker socket is advanced-only**: the default compose example no longer mounts `/var/run/docker.sock`; full image replacement remains available for base-image changes
- **Rollback and status tracking**: added `/api/update/status` and `/api/update/rollback`; failed app-package updates can roll back to the previous app package or the built-in image version
- **Release artifacts**: GitHub Releases now include the app archive, manifest, and sha256 checksum for update type, size, and integrity checks

### Settings Update UX

- The update panel always shows only the latest 3 versions
- App-package progress now appears inside the matching version card, and completed status no longer appears as a separate bar
- Rollback moved into the matching version row beside the changelog action
- Full image updates show Docker pull/helper logs directly inside the version card

### Player

- Added immersive Theater Mode with a dedicated viewing route, ambient backdrop, and focused playback layout
- Improved Theater Mode routing, controls, and exit behavior

### Deployment & Mobile

- Docker image layout now separates `/opt/mediatree/base` from updateable app packages under `/app/data/releases`
- Added an entrypoint launcher that prefers the current data-volume app package and falls back to the previous package or built-in base app
- Added Capacitor/Android build configuration and native app server URL support

---

## 1.0.02 (2026-05-25)

### UI Improvements

- **Toast z-index fix**: toast notifications and scan progress now render via `createPortal` to `document.body`, fixing an issue where they were hidden behind modal backdrops due to `#root` stacking context
- **Manual scrape progress toast**: after applying a manual scrape result, a progress indicator appears in the bottom-right with indeterminate animation, then auto-dismisses on completion
- **TMDB config warning**: toast reminder to configure TMDB credentials in Settings when performing scrape operations without TMDB credentials

### Backend

- `/api/config` now returns `tmdb_configured` field for frontend TMDB config detection

---

## 1.0.01 (2026-05-24)

### Performance

- **Scroll optimization**: `content-visibility: auto` on all media grid cards — browser skips rendering off-screen cards entirely
- **CSS containment**: `contain: layout style` on grid containers prevents layout thrashing during scroll
- Reduced `glass-card` backdrop-blur from 12px to 6px — negligible visual difference, 50% less GPU blur computation
- Narrowed `apple-focus` transition from `transition-all` to only `transform`, `box-shadow`, `border-color`
- Body noise texture (`feTurbulence` SVG) promoted to GPU compositing layer with `translateZ(0)`
- All 5 grid pages (Home, Folder, Browse, Favorites, MovieCard) now use `media-grid` and `media-grid-card` classes

### Self-Update Rewrite

- **docker inspect driven**: no longer depends on compose file mounts or `COMPOSE_FILE` env var — extracts container runtime configuration via `docker inspect`
- **Dual-path support**: compose-managed containers auto-reconstruct compose YAML + `compose up -d`, bare `docker run` containers auto-replay run commands
- **Version detection**: `get_current_version()` prefers Docker image tag via inspect, VERSION file as fallback; normalization supports `-test` suffix
- **Removed dependency**: no longer needs `docker-compose-plugin`; Dockerfile and compose template cleaned up
- **Version format**: `v` prefix removed, unified `1.0.01` format

### Fixes

- Scraper: switching to "none" immediately stops scraping and clears previously scraped content
- Browse page: removed JavDB score/likes badges, display filename as title, folder tree now follows sort order
- Fixed 10 CodeQL security alerts + subtitle test assertions
- CHANGELOG modal now renders via `createPortal` with proper Markdown rendering
- Removed `docker-compose.yml` from git tracking, replaced with `.example` template
- Logout fix: no longer clears active library on logout; `?logout=1` query param distinguishes explicit logout from fresh visit
- Settings page auto-polls version after update; button renamed to "切换到此版本"

---

## 1.0.00 (2026-05-23) — Initial Public Release

### Core Architecture

- **Backend**: Python 3.12 + FastAPI + Uvicorn, 87 RESTful API endpoints
- **Frontend**: React 18 + TypeScript 5 + TailwindCSS 3 + Vite
- **Database**: SQLite via aiosqlite (WAL mode, busy_timeout=5s)
- **Deployment**: Docker multi-stage build, linux/amd64 + linux/arm64 multi-arch

### Media Management

- Multi-library support with per-library scraper configuration and access passwords
- Recursive filesystem scanner with atomic upsert + cleanup of deleted files
- Folder tree browser with nested directory navigation and seasonal tab switching
- Source filename vs scraped title display toggle on home page
- File watcher (`watchfiles`) with 15s debounce for automatic incremental scanning
- Database-driven folder browsing (10-50x faster than filesystem traversal)

### Scraper System

- Plugin-based architecture with abstract `BaseScraper` class
- **TMDB** — Movie & TV metadata (title, cast/crew, cover, backdrop, reviews, keywords)
- **Bangumi** — Anime metadata for Chinese/Japanese titles
- **Javdatabase** — JAV code-based metadata with fuzzy search fallback (strip dashes, prefix matching)
- Auto scraper with TMDB ID extraction from filenames and intelligent fallback chain
- Season/episode merge for TMDB multi-season compilations
- TMDB data pipeline fixes — genre, keywords, studios, tagline, status now persisted to DB
- 10 new API endpoints: person detail/filmography/photos, media images/videos/release dates/reviews, season posters, episode stills
- Manual scrape with search-and-select UI
- Right-click context menu for folder-level batch scraping
- Scraper cache with configurable TTL (24h - 168h)
- Concurrent scraping with configurable parallelism limits (up to 16 tasks)

### Video Player

- ArtPlayer 5 embed with custom UI and YouTube-style controls
- Direct streaming with HTTP Range support (byte-range seeking)
- On-demand ffmpeg transcoding (H.264 + AAC MP4)
- Touch gesture system — tap/double-tap/swipe for mobile control
- Keyboard shortcuts — Space/K (play), ←→ (seek), ↑↓ (volume), F (fullscreen), M (mute)
- Picture-in-picture support
- VR/360° video support via Three.js equirectangular rendering
- External player support (IINA/mpv/VLC M3U playlist generation)
- Playback progress tracking with resume capability

### Subtitle System

- Embedded subtitle detection via ffprobe (ASS, SSA, SRT, VTT, MOV_TEXT)
- External subtitle auto-matching by basename + language suffix + episode number
- **ASS/SSA rendering** via @jellyfin/libass-wasm with full effects, fonts, and positioning
- CJK fallback font (Source Han Sans CN Bold) for anime subtitles
- SRT → WebVTT conversion (pure Python, no ffmpeg dependency)
- Subtitle encoding auto-detection (16 encodings + charset-normalizer fallback)
- User font upload/management for custom subtitle fonts
- Subtitle track selection with language priority ordering
- External audio track detection (.mka, .aac, .flac, .opus, .ac3, .eac3, .dts)

### Jellyfin Compatibility

- 36 Jellyfin-compatible API endpoints for direct client integration
- Compatible with VidHub, Infuse, Kodi, VLC, IINA, mpv as Jellyfin servers
- Multi-client auth — MediaBrowser Token, X-Emby-Token, Bearer, api_key
- Series → Season → Episode hierarchy from folder structure
- Emby path compatibility via rewrite middleware
- Direct-play by default with full subtitle track delivery
- Playback session tracking with progress reporting

### UI Design System

- **Glassmorphism + Apple-style** design language
- Custom TailwindCSS palette — `apple-*` (blue/purple/pink/mint/yellow), `glass-*` (surface/elevated/border/muted)
- Reusable CSS component classes — `glass-panel`, `glass-card`, `glass-button`, `glass-input`, `glass-modal`, `glass-popover`, `glass-chip`
- Liquid glass header with chromatic dispersion effects
- Aurora gradient backgrounds with theater mode ambient lighting
- Responsive navigation — dual glass capsules (brand+nav left, actions right)
- Full mobile adaptation with abbreviated branding on small screens
- Image lightbox with gesture-based swipe navigation
- Toast notification system replacing browser `alert()`

### Cover & Image Handling

- Local cover caching with Pillow resizing (max 500px, JPEG q=80)
- Remote cover URL fallback from TMDB/Bangumi/Javdatabase
- Fanart/backdrop support with cross-fade carousel
- Episode still generation from video via ffmpeg
- Alternative cover picker with TMDB poster/backdrop browsing
- Folder-level cover and backdrop management
- Safe image proxy restricted to trusted CDN domains (TMDB, Bangumi, JavDB)

### Advanced Features

- **Anime naming parser** — strips release groups and technical tags, extracts episode numbers from `[01]`, `[EP01]`, `S01E01`, `第1话` etc.
- **Sort options** — by date added, release date, name, and random
- **Search** — real-time search across titles, codes, and actors with debounce
- **Favorites** — tag-based favorite system with dedicated page
- **Categories** — user-defined collections with custom grouping
- **Excluded folders** — persistent hide mechanism stored in localStorage
- **Scroll position recovery** — sessionStorage-based restoration on navigation
- **API response caching** — 120s TTL client-side cache with smart invalidation
- **Database backup/restore** — core (SQLite) and full (covers + stills) backup options
- **Review queue** — pending review items for unscraped media

### Security

- PBKDF2-SHA256 password hashing (100,000 iterations) with per-password salt
- Container runs as root with Docker socket access for self-update capability
- SSRF prevention — image proxy restricted to allowed CDN domains
- Config endpoint masks sensitive values (TMDB keys/tokens) in API responses
- Password not persisted to config.json; sourced from environment variables only
- Path traversal prevention on font file operations
- CORS properly configured (credentials disabled with wildcard origins)
- NFO XML parsing with external entity resolution disabled

### Documentation

- Comprehensive CLAUDE.md for AI-assisted development
- Startup wizard for first-time configuration
- ENV-based configuration with `.env.example` template

### Auto-Update System

- Docker-based self-upgrade polling DockerHub tags for available versions
- One-click update or rollback to any published DockerHub tag version
- Helper-container architecture — isolates `docker compose up -d` in a separate `docker:cli` container to survive the main container restart (cgroup isolation)
- Full-screen darkened CHANGELOG modal fetching GitHub release notes on demand
- Update notification red dot on Settings navigation (15-minute auto-check interval)
- 4 dedicated API endpoints: `/api/version`, `/api/update/check`, `/api/update/perform`, `/api/update/changelog`
- Requires Docker socket mount (`/var/run/docker.sock`) and `COMPOSE_FILE` environment variable
- Configurable auto-check toggle and interval (`update_check_enabled`, `update_check_interval_hours`)
