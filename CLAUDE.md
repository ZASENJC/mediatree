# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Push Workflow

- Before each code change, read the current project guidance (`AGENTS.md`, `CLAUDE.md`, and any task-relevant docs).
- Before each push, sync `CLAUDE.md`, `AGENTS.md`, `CHANGELOG.md`, and `README.md` to reflect the current code state.
- Include documentation updates in the same commit; do not commit them separately.
- Include normative-document updates in the same commit whenever the implementation changes product behavior, architecture, workflows, release/update policy, or future agent instructions.
- Version rule: use `0.0.00` three-level format without `v` prefix (e.g., `1.0.01`, `1.0.02`), increment sequentially, no more skipping major/minor version numbers. When updating the version number, also create a corresponding GitHub Release (`gh release create 1.0.00`) synced with the CHANGELOG entry for that version.
- Default release decision rule: unless the user explicitly overrides it, automatically decide whether a change should ship as `app-package` or require a full Docker image update. Use `app-package` for pure application/frontend changes; require a full image update for Dockerfile/runtime/system-package/python/entrypoint/self-update capability changes or anything unsafe to deliver as an app package. Treat app-package and image releases as sharing one version baseline rather than two separate tracks. Ordinary pushes must not run the release workflow; manually trigger `.github/workflows/release-tag.yml` only when performing an app-package or full Docker image release. Every release refreshes DockerHub `zasenjc/mediatree:latest` from a local build/push (`scripts/push-docker-release.sh`), not GitHub Actions; only full Docker image updates also publish a versioned DockerHub tag such as `zasenjc/mediatree:1.0.10`.
- GitHub Release notes must stay user-facing: include concise functional changes and user upgrade guidance there; keep implementation details, configuration changes, test notes, and maintainer bookkeeping in `CHANGELOG.md` / `CHANGELOG_zh-CN.md`.

## Product Collaboration Rules

- Treat the user as a product manager with no programming background: translate natural-language requests into product goals, user workflows, and acceptance criteria before choosing the technical implementation.
- Do not require the user to provide technical terminology. When a request is vague, first infer the likely product intent from the repository context, state the interpretation in Chinese, and ask only the minimum necessary clarification if implementation would otherwise be risky.
- Build from the product outcome first, then map that outcome to code, tests, docs, and release steps.

## Interaction Language Rules

- All user-facing explanations, plans, summaries, question inquiries, and change reports must use Chinese.
- Keep code identifiers (function names, variable names, class names), file names, paths, commands, config keys, and error logs in their original English.
- Do not translate English API names, function names, class names, or module names into Chinese.

## Commands

### Backend (Python 3.12 + FastAPI)

```bash
# Install dependencies
cd backend && pip install -r requirements.txt -c constraints.txt

# Run backend locally (port 80, proxy from frontend Vite dev server)
cd backend && uvicorn app.main:app --reload --host 0.0.0.0 --port 80

# Run a single test
PYTHONPATH=backend python3.11 -m unittest backend.tests.test_anime_naming

# Run all backend tests
cd backend && PYTHONPATH=. python3.11 -m unittest discover -s tests -p 'test_*.py'
```

The interpreter must be 3.10 or newer. CI pins 3.12; locally use `python3.11`
explicitly, because the macOS system `python3` is 3.9 and fails to import
`config.py` on the `str | None` annotation in `canonical_media_root`.

### Frontend (React 18 + TypeScript 5 + Vite)

```bash
# Install dependencies
cd frontend && npm install

# Dev server (hot reload, proxies /api to localhost:80)
cd frontend && npm run dev

# Production build (tsc -b, then vite build)
cd frontend && npm run build

# Frontend tests (source-text assertions over theme + page markup)
cd frontend && npm run theme:test

# Android native app (requires Capacitor + Android SDK)
cd frontend && npm run android:build
```

`npm run theme:test` is not wired into `.github/workflows/ci.yml` (CI builds the frontend without running its test suites), so run it locally before pushing
frontend changes.

### Docker

```bash
# Build and run locally
docker compose up -d --build

# Multi-arch build + push for the current VERSION
scripts/push-docker-release.sh
```

Default Docker builds are size-optimized. Keep `INCLUDE_FULL_CJK_FONTS=false` and `INCLUDE_EMOJI_FONT=false` unless a release explicitly needs full Noto CJK or emoji packages; the base image keeps `fonts-wqy-microhei` plus the frontend bundled subtitle fallback font. Enabling those build args or changing Dockerfile/runtime font policy requires the full Docker image update path.

Application update packages must be produced by `scripts/build-app-package.sh`. Keep GitHub Actions and local release work on that shared builder so archives strip bytecode, pycache, source maps, and local metadata consistently.

### Configuration

Copy `.env.example` to `.env` and configure:
- `AUTH_USER` / `AUTH_PASS` — optional preconfigured web UI credentials; leave blank for first-run admin setup
- `PUID` / `PGID` — Docker Compose runtime UID/GID used by `user: "${PUID:-1000}:${PGID:-1000}"`
- `TMDB_ACCESS_TOKEN` (optional) — enables TMDB API; Settings exposes only the TMDB read access token. Keep legacy `TMDB_API_KEY` backend compatibility hidden from Settings unless a future migration explicitly removes or redesigns it.
- Media mounts — configure directly in `docker-compose.yml` as `/host/path:/media/alias:ro`
- Data mount — configure directly in `docker-compose.yml`, default `./data:/app/data`
- Host port — configure directly in `docker-compose.yml`, default `27580:80`
- Javdatabase is provided as a built-in scraper plugin. Select `Javdatabase` per library in Settings; there is no separate environment/config toggle for it. Scraper cache TTLs and the Javdatabase request interval are internal runtime policy, not user-facing env/config knobs.

## Architecture

### Two-process development
In production, the backend serves the built frontend at `/`. In development, run the backend on port 80 (`uvicorn --port 80`) and the Vite dev server on port 5173 — Vite proxies `/api/*` to `localhost:80` (configured in `vite.config.ts`).

### All backend logic lives in `backend/app/`
- `main.py` — FastAPI app construction, lifespan hooks, static mounts, and the 64 route handlers that have not yet been extracted (~1150 lines). Six routers are registered on top of it: `app.include_router()` for `routers/{auth,backup,media,scrapers,subtitles,update}.py`. Middleware is added in this order — `AuthMiddleware`, then `CORSMiddleware` (all origins), then `SPAFallbackMiddleware` (only when `INDEX_HTML` loaded); because Starlette wraps later-added middleware on the outside, the effective request order is SPA fallback → CORS → Auth. `SPAFallbackMiddleware` must stay outermost: it rewrites Auth's 401 into `INDEX_HTML` so a browser hitting a deep link lands on the SPA login screen instead of a raw 401.
- `security.py` — `AuthMiddleware` plus the whole request-authorization surface: the public path allowlist, `has_app_auth()`, `has_media_access()`, `require_media_access()`, and HMAC signing/verification for auth-session and media tokens. Route-level auth belongs here, not in `main.py`.
- `auth.py` — credential storage and verification: `auth_secret()` (token signing material), `verify_auth_credentials()` with transparent hash upgrade, `store_auth_credentials()`, `valid_new_auth_credentials()` (username required, password ≥ 8 chars).
- `routers/auth.py` — `/api/auth/login`, `/api/auth/setup`, `/api/auth/status`, `/api/media-token`.
- `routers/update.py` — `/api/version` and all `/api/update/*` endpoints.
- `routers/backup.py` — `GET /api/backup`, `POST /api/restore`, `POST /api/restore/upload`.
- `routers/media.py` — streaming, media info, covers, cached covers, episode stills, thumbnails.
- `routers/subtitles.py` — subtitle tracks/content/files, external `.m3u` playlists, subtitle font upload and delivery.
- `routers/scrapers.py` — scraper listing and scraper-plugin install/enable/disable/delete.
- `scanner.py` — Core scanning and scraping engine (~1770 lines): `scan_media()` walks filesystem, `scrape_for_library()` runs the fallback chain, per-library lock prevents duplicate concurrent scans, `cleanup_deleted_files()` prunes vanished files behind mount-safety guards.
- `auto_scrape.py` — Automatic scrape scheduling and watcher path policy. Coalesces affected media roots, filters relevant file/folder changes, and centralizes container-safe watcher polling defaults.
- `database.py` — All SQLite CRUD (~1520 lines): connection pool, movie/folder/tag/category ops, password hashing helpers, and Web playback progress in `user_data`. `init_db()` is a thin wrapper that delegates to `db/migrations.py:init_schema()`.
- `db/migrations.py` — Schema creation and every migration (`init_schema()`); `_is_expected_migration_error()` swallows the "duplicate column" style errors that a re-run ALTER TABLE raises.
- `services/folders.py` — Filesystem-side folder helpers shared by the scanner: `should_skip_dir()`, `find_cover()` / `find_cover_recursive()`, `find_nfo_file()`, `parse_nfo()`, `extract_year_from_name()`, `build_local_metadata()`, `detect_special_parent_levels()`.
- `config.py` — `pydantic-settings` + JSON config persistence. `Settings.model_config` declares the dotenv sources (repo-root `.env`, then a `.env` in the working directory — later wins) with `extra="ignore"`, because `.env.example` also ships non-Settings keys such as `PUID`/`PGID`. `load_persisted_config()` then overlays `data/config.json` except for internal scraper cache/request policy keys. Runtime changes via `/api/config` POST write back to `config.json`.
- `models.py` — Pydantic v2 models: `Movie`, `JavdbCache`, `Category`, `Tag`, `ScanResult`, `FolderNode`.
- `stream.py` — Video streaming with HTTP Range support (byte-range seeking), ffmpeg transcoding, media info extraction via ffprobe.
- `covers.py` — Cover image management: download, compress (Pillow, max 500px, JPEG q=80), episode still generation.
- `title_match.py` — Title matching utilities: code extraction, TMDB ID token parsing, CJK/romaji extraction, season inference, folder clean name generation.
- `updater.py` — Two-tier self-update system (~1830 lines). App-package mode: downloads `mediatree-app-<version>.tar.gz` into `data/releases/`, supports rollback to previous version, and cleans older packages after successful restart. Docker mode: `get_available_versions()` polls DockerHub tags, `perform_docker_update()` pulls the target image then rebuilds the container. `fetch_github_release_body()` fetches full GitHub release notes for the CHANGELOG modal.

### Scraper plugin system
- `base.py` — `BaseScraper` abstract class with `search() -> ScrapeCandidate` and `get_detail() -> ScrapeResult`. Dataclasses defined here.
- `registry.py` — Maps scraper names to instances. Built-ins are loaded from `backend/app/builtin_plugins/scrapers/*/plugin.json` manifests. Built-in: `tmdb_movie`, `tmdb_tv`, `tmdb_collection`, `bangumi`, `javdatabase`, `auto` (IMDB/TMDB ID → TMDB title → Bangumi chain), `none` (no-op). Use `get_scraper()` and `list_scrapers()`.
- `scraper_plugins.py` — Scraper plugin management service. Installs trusted local `.zip` plugins into `settings.data_dir/scraper_plugins/<name>/<version>/`, validates archive boundaries and manifests, keeps uploaded plugins disabled until explicitly enabled, prevents names reserved by built-ins/aliases, and stores Settings control state for built-in scrapers. Built-ins can be disabled or hidden from Settings without deleting application-shipped code.
- `tmdb_scraper.py`, `bangumi_scraper.py`, `javdatabase_scraper.py` — Thin adapters wrapping `tmdb.py`, `bangumi.py`, `javdb.py`.
- `auto_scraper.py`, `none_scraper.py` — Core classes used by the built-in `auto` and `none` plugin entrypoints.
- `backend/app/builtin_plugins/scrapers/<name>/plugin.py` — Thin built-in plugin entrypoint that subclasses or configures the reusable scraper class.
- `utils.py` — Shared helper functions for scraper result processing.
- Scraper cache TTLs are internal defaults (TMDB/Bangumi 168h, Javdatabase 24h). Empty results are not cached; manual scans/rescrapes/manual apply bypass scraper cache. Javdatabase network requests are internally spaced at least 3s apart.
- To add an application-shipped scraper: add the reusable class under `backend/app/scrapers/`, then add `plugin.json` and `plugin.py` under `backend/app/builtin_plugins/scrapers/<name>/`. To add a user-installed scraper: upload a valid plugin zip from Settings and enable it.

### Subtitle rendering pipeline
1. Backend: `subtitles.py` detects embedded (ffprobe) + external subtitles (basename + lang suffix matching). ASS passthrough; SRT/other converted to WebVTT via ffmpeg.
2. Frontend: `artplayerPluginAss.ts` renders ASS/SSA via `@jellyfin/libass-wasm` canvas with CJK fallback font (`/fonts/SourceHanSansCN-Bold.woff2`). VTT/SRT use ArtPlayer's native subtitle layer.
3. Font management: System CJK fonts (Noto/WenQuanYi in Docker) + user uploads exposed via `/api/subtitle-fonts`.

### Database (SQLite via aiosqlite)
- WAL mode, `busy_timeout=5000ms`
- Schema creation and migrations live in `db/migrations.py:init_schema()` — ALTER TABLE statements after initial CREATE, with `_is_expected_migration_error()` tolerating re-runs. `database.py:init_db()` only delegates to it
- No `datetime('now')` defaults (SQLite limitation); timestamps set in application code
- Single-writer semaphore serializes SQLite writes across concurrent scrapers
- `user_data` rows are keyed by `item_id = movie.id`, with no foreign key. Movie ids are AUTOINCREMENT and a rescan mints new ones, so deleting a movie row permanently orphans its watch progress, favorite flag and watched flag. Never delete movie rows on weak evidence — see the cleanup guard in the scan flow below

### Auth system
- `AuthMiddleware` (in `security.py`, not `main.py`) guards every route using Basic auth or signed Bearer session tokens from `/api/auth/login`
- Media delivery routes require app auth or a short-lived media token from `/api/media-token`; the `MEDIA_ROUTE_PREFIXES` tuple in `security.py` covers streams, subtitles, subtitle files, covers, continue-covers, episode stills, thumbnails, media info, external playlists, and `/api/media/*`
- Public bypasses are exactly: `/assets*`, the fixed brand assets `/login-logo.png` and `/site-logo.png`, `/api/auth/login`, `/api/auth/setup`, `/api/auth/status`, `/api/health`, `/api/version`, `/api/cached-cover/*`, `/fonts/*`, and GET/HEAD on `/api/subtitle-fonts` and `/api/subtitle-fonts/*`. Nothing else is public — in particular `/api/setup/status`, `/api/setup/save` and `/api/update/check` all require a session
- First-run order: `GET /api/auth/status` reports `auth_configured: false` → `POST /api/auth/setup` creates the admin account (rejected with 409 once auth is configured) and returns a session token → the token unlocks `GET /api/setup/status` and `POST /api/setup/save`. `App.tsx` only calls `setupStatus()` when a token already exists, so the wizard is always behind auth
- `has_app_auth()` returns False whenever `settings.auth_configured` is False, so a server with no admin account rejects all non-public routes rather than running open
- Library-level passwords stored in `library_settings` table, verified via `/api/library-verify`

### Backup / restore (`routers/backup.py`)
- `GET /api/backup?backup_type=core|full` streams a backup archive; `POST /api/restore` and `POST /api/restore/upload` restore one
- `Settings.tsx` triggers the download with a plain `<a href={api.backupUrl(...)}>`. A link navigation carries no `Authorization` header, and `/api/backup` is not in the public allowlist, so this currently fails with 401 for session-token logins. Fix it by fetching with the auth header and saving the blob (or by issuing a short-lived signed download token) rather than by widening the allowlist

### File watcher (`watcher.py`)
- Uses `watchfiles.awatch()` with 15s debounce on enabled media roots
- Defaults to watchfiles polling inside containers (`poll_delay_ms=1000`) so Docker Desktop bind-mounted libraries do not miss host-side file moves; override with `FILE_WATCHER_FORCE_POLLING` and `FILE_WATCHER_POLL_DELAY_MS`
- Treats file/folder added and deleted events as media-library structure changes; modified events are filtered to video/subtitle/NFO/cover paths and real directories
- Merges batched changes by media_root, triggers `run_scan_for_root(trigger="watcher")`
- If a scan is already in progress for a root, marks "queued" and re-scans after current scan completes

### Update / self-upgrade system (`updater.py`)
- Two-tier update strategy: lightweight app-package (default) and full Docker image (optional, requires Docker socket mount and a Docker-CLI-capable image)
- GitHub Actions publishes the app package for every release. DockerHub sync is local-only: run `scripts/push-docker-release.sh` after release validation to refresh `zasenjc/mediatree:latest`; full image releases additionally publish `zasenjc/mediatree:<version>`
- App-package archives must be built by `scripts/build-app-package.sh`; Docker image pushes use slim defaults unless full CJK or emoji fonts are required and documented for that release.
- App-package flow: `GET /api/update/check` → `POST /api/update/perform` downloads `mediatree-app-<version>.tar.gz` into `data/releases/` → `mark_update_success_after_restart()` on next startup marks success and cleans older packages → `POST /api/update/rollback` to revert to previous version
- Docker flow: `docker pull zasenjc/mediatree:<tag>`, then rebuild the container from its captured runtime configuration
- `GET /api/version` — return the user-visible current version (highest installed version), plus runtime/image details for internal update decisions (public, no auth)
- `GET /api/update/changelog?version=0.0.00` — fetch full GitHub release body for CHANGELOG modal
- `GET /api/update/status` — return current app-package update status
- Frontend auto-checks every 15 minutes in `App.tsx`, shows red dot on the Settings gear in the right action capsule when update available
- Settings page update panel: version list with "更新日志" (modal), app-package "下载并更新", old-version "回滚此版本", and full-image "完整镜像更新" actions
- CHANGELOG modal: full-screen darkened backdrop (`bg-black/60 backdrop-blur-sm`), centered `glass-modal` panel
- Docker self-upgrade requires `docker.sock` access and a Docker-CLI-capable image; app-package mode does not require Docker socket access
- Update comparisons must use the higher of the app-package version and image base version as the effective baseline, so image/package releases do not drift into separate version tracks

#### Full-image rebuild fidelity (`updater.py`)
A full-image update destroys and recreates the container, so anything
`_inspect_container_config()` fails to capture is silently lost from the user's
deployment. The rules below are load-bearing — regressing any of them looks to
the user like data loss or a permission break after an update.

- `_iter_replayable_mounts()` replays **bind mounts by source path and named volumes by volume name**. Named volumes were previously dropped, which made a user who mounted `/app/data` as a named volume appear to lose every library, cover and watch record. Anonymous volumes are intentionally skipped (no stable name). `/compose.yml` is skipped as a helper artifact.
- `_build_compose_yaml()` must emit a top-level `volumes:` block declaring each named volume as `external: true`. A compose file that references an undeclared volume is a hard `docker compose up` error.
- Both rebuild paths replay `Config.User` (PUID/PGID), `GroupAdd`, `SecurityOpt` (`no-new-privileges`), `Init`, `StopTimeout` / `stop_grace_period`, `LogConfig`, `Devices` and `ExtraHosts`, alongside ports, restart policy, network mode, privileged and cap-add.
- **`_format_command_for_logs()` is for logs only.** It redacts values, so splicing its output into the executed script hands the new container `AUTH_PASS=***`. The executed script is built by `_build_docker_run_script()`, which quotes real values with `shlex.quote`.
- `_build_docker_run_script()` swaps containers via rename so a failed start is recoverable: `docker rename NAME NAME_mediatree_prev` → `docker run --name NAME` → on success `rm -f` the parked container, on failure `rm -f NAME`, rename the parked container back, and `docker start` it. A `had_prev` flag guards the teardown so `rm -f NAME` can never destroy a live container, and the flag is tested with `if ... fi` rather than `&&` so a successful update still exits 0.
- The helper container bind-mounts the app data directory (matched by `Mounts[].Destination == str(DATA_DIR)`, via `_helper_log_mount()`) at `HELPER_LOG_MOUNT_TARGET` (`/out`) and writes `data/updates/docker-update.log`. Without it the helper's output goes to `DEVNULL` and a failed update is undiagnosable.
- Regression coverage lives in `backend/tests/test_docker_update_safety.py`.

### Atomic scan flow
```
scan_media(root)
  → upsert_movie() for each file (fills local fields: path, code, clean_title, episode_number, display_title, cover_local)
  → mark files under `sp` directory segments as `content_role='special'` with `special_parent_levels`
  → cleanup_deleted_files(root, scanned_count=...) (removes DB entries for missing files, behind mount-safety guards)
  → scrape_for_library() (network metadata for unscraped non-special movies, using configured scraper + fallback chain)
```

- Root-level orphan `sp` folders are skipped; nested `sp` folders are treated as specials for their parent folder.
- Specials stay out of home/search/favorites/recent/episode lists by default and are loaded through the folder specials API when shown.

#### Cleanup safety guards (`scanner.py:cleanup_deleted_files`)
An unmounted bind mount or an offline NAS makes every path under a media root
vanish at once. Deleting those rows is unrecoverable (a rescan mints new
AUTOINCREMENT ids, orphaning `user_data`), while keeping stale rows is harmless,
so cleanup skips the whole root rather than risk the library. It returns a
`CleanupResult(removed, skipped_reason)` NamedTuple, and `run_scan_for_root`
surfaces `skipped_reason` as `cleanup_skipped` in its result dict.

Guards, in order:
1. No rows for this root → nothing to do.
2. `_probe_media_root()` says the root is missing, is not a directory, or is unreadable → skip all deletions.
3. The root is reachable but the scan found zero media files while the database still holds rows → skip all deletions (a mount that resolves to an empty directory).
4. At least `CLEANUP_RATIO_GUARD_MIN_ROWS` (20) rows and more than `CLEANUP_MAX_REMOVAL_RATIO` (50%) of them disappeared at once → skip all deletions.
5. Otherwise delete each missing row.

Every skip logs an actionable WARNING telling the user records were preserved and
to verify the mount before rescanning. Genuine single-file deletions still clean
up normally. The user's escape hatches for real staleness are the per-movie
delete, the folder delete, and `/api/library/clear`.

### Fallback chain (in `scanner.py`)
- `javdatabase` scraper: independent (only searches by JAV code, no fallback)
- `javdatabase` should not run for specials, and should require an explicit local code rather than scraping noisy titles.
- `tmdb_movie` scraper: TMDB movie ID/title → Bangumi → TMDB movie title search
- `tmdb_tv` scraper: TMDB tv ID/title → Bangumi → TMDB tv title search
- `bangumi` scraper: Bangumi → TMDB tv title search
- `auto` scraper: TMDB ID exact match (with movie/tv inference) → Bangumi → TMDB title search

### Anime naming (`anime_naming.py`)
- `parse_anime_filename()` strips release groups (e.g., `[ANi]`, `[VCB-Studio]`) and technical tags (`[1080P]`, `[x265_flac]`)
- Extracts episode numbers from `[01]`, `[EP01]`, `S01E01`, `1x01`, `第1话` patterns
- Returns `clean_title`, `episode_number`, `display_title`
- Applied during `scan_media()` — local fields only, won't overwrite TMDB/Bangumi scraped data

### Cover image handling
- `cover_local`: path-based cache key → served via `/api/cached-cover/{key}` (Pillow resized to max 500px, JPEG q=80)
- `cover_remote`: direct URL, used as `<img src>`
- `fanart_local`: folder hero background image
- Episode stills stored in `data/stills/`
- Folder headers prefer TMDB Chinese title logos, then English logos, and finally text. Folder episode cards prefer episode stills before shared landscape artwork; shared artwork must keep one cacheable URL and the responsive cards must retain a 16:9 intrinsic size.

### Frontend workspaces on the W2 branch

- `frontend/shell/main.tsx` creates the shell, starts manifest loading and renders the built-in bundle immediately. See `shell/modules/` for fallback, error handling, safe-point swaps and playback locking.
- `frontend/features/home/feature.ts` and `frontend/features/browse/feature.ts` own mounting, snapshots and disposal. Other pages still use the adapter in `shell/modules/builtinFeature.tsx`.
- Shared client code lives under `frontend/sdk/api/`. See `frontend/sdk/context/` for the feature API. Shared UI is in `frontend/components/`, the player in `frontend/features/player/`, ASS and VR in `frontend/extensions/`.
- Show request failures through `errorText()` in `frontend/sdk/api/errors.ts`. Hide entries for endpoints the server lacks with `isUnsupported()`.
- Backup downloads use a short-lived token from `/api/download-token`, or an authorized request on the Python backend. The 401 described under "Backup / restore" only affects the old `src/` tree.
- Run `npm run typecheck`, `npm test`, `npm run theme:test` and `npm run build` from `frontend/`.

### Frontend key patterns at the frozen Python baseline

The remaining frontend path references below describe the original `src/` tree at `7975fff`. Use the workspace paths above for this branch.
- `api.ts` is a re-export barrel only. The real client lives in `src/api/`: `client.ts` (single `request()` with 120s TTL cache + `clearCache`), `endpoints.ts` (all typed API methods, exported as `api`), `session.ts` (token, active library, server URL, `isNativeApp`), `mediaUrls.ts` (media-token acquisition, `resolveApiUrl` / `resolveMediaUrl`), `types.ts` (shared response types). Supports `VITE_API_BASE_URL` env override for the Capacitor native app. Import from `../api` — do not reach into `api/endpoints` directly from pages.
- `cache.ts`: `clearCache()` called after mutations (rescrape, delete, edit)
- `store.ts`: excluded folders and UI preferences (e.g. `hideHomeTitleText`, `ambientMode`, `showSourceName`) persisted in localStorage
- `scroll.ts`: scroll position save/restore in sessionStorage
- `theater.tsx`: theater/cinema mode state management for immersive playback
- `toast.ts`: toast notification system for transient messages
- `taskProgress.ts`: task progress tracking for scrape/scan operations
- `theme.ts`: the theme-package system — `ThemePackage` schema, `BUILTIN_THEMES`, custom-theme import/export with `sanitizeCustomCss()` (128 KiB file cap, 60 KiB CSS cap, scoped to `:root[data-mediatree-theme]`), localStorage persistence, and `applyTheme()` / `initializeTheme()`. `main.tsx` calls `initializeTheme()` at boot; `pages/settings/Settings.tsx` is the UI.
- `movieTitle.ts`, `scrapers.ts`: shared title formatting and scraper display metadata
- Each page is a directory under `src/pages/` with an `index.ts` re-export: `home/Home.tsx` (media grid), `folder/FolderPage.tsx` + `folder/folderTitle.tsx` (folder tree), `browse/Browse.tsx` (seasonal tabs), `detail/Detail.tsx`, `favorites/Favorites.tsx`, `settings/Settings.tsx`, `login/Login.tsx`, `setup/SetupWizard.tsx`
- `src/components/` (live): `MovieCard.tsx` + `movieCardCover.ts`, `VideoPlayer.tsx`, `EditModal.tsx`, `CoverPickerModal.tsx`, `ContextMenu.tsx`, `Lightbox.tsx` (image lightbox with gesture navigation), `SortDropdown.tsx`, `WatchedBadge.tsx`, `VRVideoLayer.tsx` (VR/360° video via Three.js), `artplayerPluginAss.ts`
- `src/player/`: player-side concerns split out of `VideoPlayer.tsx` — `EpisodeMenu.tsx`, `gesture.ts`, `subtitles.ts`, `useAmbientColor.ts`, `usePlaybackTitle.ts`
- `src/hooks/`: `useMediaGridMotion.ts`
- **Dead files — do not treat as live architecture, and do not extend them.** `components/ScanToast.tsx` and `components/LibraryModal.tsx` were inlined into `App.tsx` (which defines its own local `ScanToast` and `LibraryModal`); `components/PasswordModal.tsx`, `components/ErrorBoundary.tsx`, `components/JavdbPanel.tsx`, `components/ManualScrapeModal.tsx`, `components/MovieInfoPanel.tsx`, `hooks/useSearch.ts`, `utils/polling.ts` and `utils/vttParser.ts` have no importers at all. Delete them in a dedicated cleanup change rather than editing them by mistake.
- **`constants/sortOptions.ts` is NOT dead** (verified in `docs/rust-refactor/specs/frontend-inventory.md` §8). It exports `LIBRARY_SORT_OPTIONS`, `FAVORITES_SORT_OPTIONS` and `BROWSE_SORT_OPTIONS`, still imported by `pages/favorites/Favorites.tsx`, `pages/folder/FolderPage.tsx` and `pages/browse/Browse.tsx`. `Home.tsx` merely defines its own inline `sortOptions` array for the home grid; that does not make the shared module unused. Deleting this file breaks three imports at compile time.
- `hooks/useSearch.ts` being dead is worth remembering when touching search: it carries the codebase's only `abortRef`-based race protection, while the inline search in `App.tsx` has none. Port the pattern before deleting the file (`frontend-inventory.md` OBS-1).
- `App.tsx`: root component with glassmorphism nav bar, route definitions (`/`, `/folder`, `/browse`, `/detail/:id`, `/favorites`, `/settings`, `/login`, `/setup`), search overlay (desktop dropdown + mobile standalone bar), library modal, scan toast. Modal/overlay backdrops generally use `bg-black/40 backdrop-blur-2xl z-[60]` to sit above sticky header (`z-50`); the Settings drawer is the exception and keeps a transparent click-capture backdrop so liquid glass applies only to the drawer panel.
- `ContextMenu.tsx`: singleton right-click menu with glassmorphism inline styles (backdrop blur, rounded-2xl, semi-transparent background)
- `theme.test.ts` asserts against **source text** (regex over `.tsx` files), so renaming a component, moving a page, or reformatting matched JSX breaks tests without any behavior change. Run `npm run theme:test` after frontend edits.

### UI Design System (Glassmorphism + Apple style)
- `tailwind.config.js` defines custom color palettes: `apple-*` (blue/purple/pink/mint/yellow), `glass-*` (surface/elevated/border/muted), `dark-*` (retained for legacy), plus custom shadows (`glass`, `glow`, `card`) and `aurora` background.
- `index.css` defines reusable `@layer components` classes — use these instead of raw Tailwind classes for consistency:
  - `glass-panel` — large container (rounded-3xl, heavy blur, shadow-glass)
  - `glass-card` — card element (rounded-2xl, medium blur, shadow-card)
  - `glass-button` / `glass-button-primary` — pill buttons (rounded-full, glass or apple-blue tinted)
  - `glass-input` — form input (rounded-2xl, glass surface, apple-blue focus ring)
  - `glass-popover` — dropdown/popover (rounded-2xl, white-based translucent glass, heavy blur)
  - `glass-modal` — modal dialog (rounded-3xl, white-based translucent glass, heavy blur)
  - `glass-chip` — inline tag/pill (rounded-full, translucent)
  - `apple-focus` — card hover animation (translate-y -1, scale 1.02, glow shadow)
  - `liquid-glass` — animated liquid glass background effect
- Also includes: theater/cinema mode styles (`.theater-active`), player customizations, scroll optimization (content-visibility, will-change), markdown changelog rendering styles
- Navigation header: two separate glass capsules (brand+nav left, actions right). Settings lives as a gear icon in the right action capsule next to search, with the update red dot anchored to that icon. Below 440px (380px in the old `src/` tree), "MediaTree" abbreviates to "MT"; Favorites is hidden in the "..." dropdown on mobile.
- Search: desktop inline search in actions capsule; mobile standalone search bar triggered by magnifying glass icon. Both share same results panel (`glass-popover`).

### Android / Capacitor native app
- `capacitor.config.ts` — Capacitor 8 config: `appId: com.zasenjc.mediatree`, web dir is `dist/`
- `npm run android:sync` — build frontend + `cap sync android`
- `npm run android:build` — sync + `sh scripts/build-android.sh`
- `npm run android:open` — `cap open android`
- Native app uses `VITE_API_BASE_URL` env to point to backend server (read in `src/api/session.ts`)

### Where to modify for common tasks
- Style changes: `index.css` (`@layer components` for global glass-* / apple-focus classes) + `tailwind.config.js` (color palette, shadows, backgrounds) + `src/pages/<page>/*.tsx` / `src/components/*.tsx` (use predefined component classes). Theme-package tokens live in `src/theme.ts`, not in Tailwind config
- Glass component class reference: `glass-panel` (large container), `glass-card` (card), `glass-button` (default button), `glass-button-primary` (primary button), `glass-input` (input field), `glass-popover` (popover), `glass-modal` (dialog), `glass-chip` (tag), `apple-focus` (hover animation)
- New API: the matching `backend/app/routers/*.py` if one owns that area (auth / update / backup / media / subtitles / scrapers), otherwise `main.py` + `backend/app/database.py` (CRUD) + `frontend/src/api/endpoints.ts` (client method) + `frontend/src/api/types.ts` (response type). Route-level auth checks belong in `security.py` helpers (`has_app_auth` / `require_media_access`), not hand-rolled per route
- New built-in scraper: create the reusable class under `backend/app/scrapers/`, then add `plugin.json` and `plugin.py` under `backend/app/builtin_plugins/scrapers/<name>/`
- Scan logic: `scanner.py` `scan_media()` / `scrape_for_library()`. Anything that deletes movie rows must go through `cleanup_deleted_files()`'s guards
- Cover handling: `scanner.py:_apply_scraped_data()` + `database.py:_normalize_cover_path()`
- Player/subtitles: `components/VideoPlayer.tsx` + `components/artplayerPluginAss.ts` + `src/player/*`; playback pages update `document.title` with `▶` / `⏸` plus the current title until the user leaves the page
- File watching: `watcher.py`
- Update / self-upgrade: `updater.py` + `routers/update.py` (`/api/update/*` routes) + `pages/settings/Settings.tsx` (update panel). App-package mode (default) does not require Docker socket; Docker image mode requires `docker.sock` mount. Changing the `docker run` rebuild path means updating `backend/tests/test_docker_update_safety.py` too

## Rust Refactor (In Progress)

- Start from `docs/README.md` (documentation map), `docs/ARCHITECTURE.md` (architecture and completion map) and `CONTRIBUTING.md` (environment and checks on macOS and Linux). `docs/ROADMAP.md` was approved on 2026-12-22 (ADR-020) and sets the order of work; `docs/rust-refactor/11-w2-plan.md` keeps the task-card details.
- The Rust rewrite is in W2-0 platform stabilization. P0 and the P1 demo passed. P2 and production cutover are pending. See the [branch snapshot](docs/rust-refactor/snapshots/2026-12-22/README.md) for current checks and unmerged work. The single source of truth is `docs/rust-refactor/README.md`; read it (and the documents it lists for your role) before touching anything under `rust/`, `contracts/`, `fixtures/`, `tools/golden/`, or the frontend workspace restructure.
- Decisions in `docs/rust-refactor/00-decisions.md` are binding: big-bang cutover after shadow comparison (no Python and Rust writing production data at the same time); known Python defects are fixed in Rust and registered in `docs/rust-refactor/09-diff-registry.md`, not patched in Python.
- `backend/app/**` is frozen during the refactor. Only security or data-corruption fixes are allowed, each one logged in `docs/rust-refactor/python-drift.md` so specs and golden data get regenerated.
- `rust-refactor` on GitHub is the only integration branch (ADR-020). Use `docs/rust-refactor/06-collaboration.md` for lane rules and `docs/rust-refactor/ccr/CCR-009-platform-internal-api.md` for the platform interface. Follow `docs/rust-refactor/11-w2-plan.md` and `docs/rust-refactor/lanes/BOARD.md` for W2. The independent `codex/rust-refactor-w2` snapshot stores A9c and FX-5a as unapplied patches.
- Until cutover, everything above keeps describing the live Python backend.
