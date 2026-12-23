# API Reference

For scripts and third-party clients. The full definitions are in the repository: [`contracts/routes.yaml`](https://github.com/ZASENJC/mediatree/blob/main/contracts/routes.yaml) and [`contracts/routes-native.yaml`](https://github.com/ZASENJC/mediatree/blob/main/contracts/routes-native.yaml).

## Signing in

Use either of these.

**User name and password**, good for scripts:

```bash
curl -u user:password http://localhost:27580/api/media-roots
```

**Session token**, good for clients. Send `{"username": "…", "password": "…"}` to `POST /api/auth/login`, then put the returned `token` in a header:

```text
Authorization: Bearer <token>
```

A session token works for 7 days. All earlier tokens stop working when the password changes.

After 5 wrong passwords in a row the answer is `429`. Wait for the number of seconds in the `Retry-After` header.

For players that cannot send headers, get a media token from `POST /api/media-token` and add it as `?token=` to video, subtitle and image addresses. It works for 6 hours and only for these.

## Errors

Errors come with a status code and `{"detail": "reason"}`.

| Status | Meaning |
| --- | --- |
| `401` | Not signed in, or the token has expired |
| `409` | Conflicts with something in progress, such as another update |
| `429` | Too many wrong passwords. Try again later |
| `503` | The service for this feature is not running at the moment. Try again later |

## Account

| Method | Path | Description |
| --- | --- | --- |
| `GET` | `/api/auth/status` | Whether an administrator exists. No sign-in needed. |
| `POST` | `/api/auth/setup` | Creates the administrator on first use. No sign-in needed. |
| `POST` | `/api/auth/login` | Signs in. No sign-in needed. |
| `POST` | `/api/auth/change-password` | Changes the user name and password. |
| `POST` | `/api/media-token` | Gets a media token. |
| `POST` | `/api/download-token` | Gets a download token for `/api/backup`. It works once, within 60 seconds. |

## Libraries and scanning

| Method | Path | Description |
| --- | --- | --- |
| `GET` | `/api/media-roots` | Lists the libraries. |
| `GET` | `/api/library-settings` | Library settings. |
| `POST` | `/api/library-settings` | Saves library settings. |
| `GET` | `/api/scan` | Starts a scan and returns the task IDs at once. `media_root` limits it to one library. |
| `GET` | `/api/scan/status` | Progress of scanning and scraping. |
| `GET` | `/api/scan/log` | Scan log. |
| `GET` | `/api/library/health` | Health check. `media_root` is required. `summary=1` returns only the counts. |
| `POST` | `/api/library/clear` | Clears the records of a library. Video files are not deleted. |

## Browsing and search

| Method | Path | Description |
| --- | --- | --- |
| `GET` | `/api/folders` | Folder tree. |
| `GET` | `/api/movies` | Lists movies. |
| `GET` | `/api/loose-movies` | Movies placed directly in the library folder. |
| `GET` | `/api/search` | Searches for `q`. Pinyin works too. |
| `GET` | `/api/detail/{movie_id}` | Movie details. |
| `GET` | `/api/favorites` | Favorites. |
| `GET` | `/api/recent-watched` | Continue watching. |
| `GET` / `POST` | `/api/progress/{movie_id}` | Reads or saves the watch progress. |
| `GET` / `POST` | `/api/categories` | Lists or creates categories. |
| `PUT` / `DELETE` | `/api/categories/{cat_id}` | Changes or deletes a category. |
| `POST` | `/api/movies/{movie_id}/tags` | Adds a tag. |
| `DELETE` | `/api/movies/{movie_id}/tags/{tag}` | Removes a tag. |
| `PUT` | `/api/movies/{movie_id}` | Edits movie information. |

## Playback and subtitles

A media token works for all of these.

| Method | Path | Description |
| --- | --- | --- |
| `GET` | `/api/stream/{movie_id}` | The video. Supports Range. |
| `GET` | `/api/media-info/{movie_id}` | Runtime, codecs and so on. |
| `GET` | `/api/external-play/{movie_id}.m3u` | Playlist with external subtitles. |
| `GET` | `/api/subtitle-tracks/{movie_id}` | Lists subtitles. |
| `GET` | `/api/subtitle/{movie_id}/{track_index}` | Subtitle for the web player. |
| `GET` | `/api/subtitle-file/{movie_id}/{track_index}/{filename}` | Subtitle file. |

## Images

| Method | Path | Description |
| --- | --- | --- |
| `GET` | `/api/cover/{movie_id}` | Movie cover. A media token works. |
| `GET` | `/api/episode-still/{movie_id}` | Episode still. A media token works. |
| `GET` | `/api/thumbnail/{movie_id}/{index}` | Thumbnail. A media token works. |
| `GET` | `/api/cached-cover/{cache_key}` | Saved cover. No sign-in needed. |
| `POST` | `/api/movies/{movie_id}/cover` | Changes the cover of a movie. |
| `POST` | `/api/folder/cover` | Changes the cover of a folder. |
| `POST` | `/api/folder/backdrop` | Changes the backdrop of a folder. |

## Scraping

| Method | Path | Description |
| --- | --- | --- |
| `POST` | `/api/search-scrape` | Searches for candidates. |
| `POST` | `/api/movies/{movie_id}/rescrape` | Scrapes a movie again. |
| `POST` | `/api/movies/{movie_id}/manual-scrape` | Applies a candidate to a movie. |
| `POST` | `/api/rescrape-folder` | Scrapes a folder again. |
| `POST` | `/api/apply-folder-scrape` | Applies a candidate to a folder. |
| `POST` | `/api/javdb/fetch` | Looks up a code on Javdatabase. |
| `GET` | `/api/scrapers` | Scrapers you can choose. |
| `GET` | `/api/scraper-plugins` | Installed plugins. |
| `POST` | `/api/scraper-plugins/install` | Uploads a plugin. The form field is `file`. |

## Tasks and services

| Method | Path | Description |
| --- | --- | --- |
| `GET` | `/api/health` | Whether MediaTree is running normally. No sign-in needed. |
| `GET` | `/api/tasks` | Lists tasks. `active=1` shows only running ones. |
| `GET` | `/api/tasks/{id}` | Progress and result of a task. |
| `POST` | `/api/tasks/{id}/cancel` | Cancels a task. |
| `GET` | `/api/events` | Live events, one JSON object per line. |
| `GET` | `/api/modules` | Status of each service. |
| `POST` | `/api/modules/{id}/restart` | Restarts a service. `enable` and `disable` turn it on and off. |

## Backups

| Method | Path | Description |
| --- | --- | --- |
| `GET` | `/api/backup` | Downloads a backup. `backup_type=full` includes covers. |
| `POST` | `/api/restore/upload` | Uploads and restores a backup. Replaces the current data. |
| `GET` / `POST` | `/api/backup/schedule` | Reads or changes the automatic backup settings. |
| `GET` / `POST` | `/api/backups` | Lists the backups on the server, or makes one now. |
| `POST` | `/api/backups/{name}/restore` | Restores one of them. |
| `DELETE` | `/api/backups/{name}` | Deletes one of them. |

For example, to download a backup from another machine every day:

```bash
curl -u user:password -OJ http://localhost:27580/api/backup
```

## Settings and updates

| Method | Path | Description |
| --- | --- | --- |
| `GET` / `POST` | `/api/config` | Reads or saves settings. Tokens are masked. |
| `GET` | `/api/version` | Current version. No sign-in needed. |
| `GET` | `/api/update/check` | Checks for updates. If the check fails, `error` has the reason. |
| `POST` | `/api/update/perform` | Updates to a given version. |
| `GET` | `/api/update/status` | Progress of the update. |
| `POST` | `/api/update/rollback` | Goes back to the previous version. |
| `GET` | `/api/update/changelog` | Release notes of the version given in `version`. |

## Tips

- Read only the fields you need. New versions may add fields.
- Scans and backups run in the background. Follow them with `/api/tasks/{id}` instead of starting them again.
- A token in a playback address is a temporary password. Do not log it or share it publicly.
