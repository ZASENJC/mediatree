# Scrapers

A scraper fetches titles, posters, descriptions, cast and episodes from the internet. Choose a **default scraper** (默认刮削器) for each library under **Libraries** (媒体库) in the settings.

## Which one to choose

| What is in the library | Choose | Token |
| --- | --- | --- |
| Movies | TMDB Movie (TMDB 电影) | needed |
| TV shows | TMDB TV (TMDB 剧集/番剧) | needed |
| Anime | Bangumi or TMDB TV | not needed for Bangumi |
| JAV | Javdatabase | not needed |
| A mix of everything | Auto (自动) | recommended |
| Stay offline | None (不刮削) | not needed |

See [Getting a TMDB Read Access Token](/en/guide/configuration#getting-a-tmdb-read-access-token).

If you know what is in the library, the matching scraper is more accurate than Auto.

### When nothing is found

- **TMDB Movie, TMDB TV**: tries Bangumi next.
- **Bangumi**: tries TMDB next.
- **Auto**: searches TMDB by title, then Bangumi.
- **Javdatabase**: only accepts exactly the same code. It never falls back to another source, and Auto never uses it.

If nothing matches, the file name stays as the title.

::: warning Switching a library to None removes the information already scraped for it
Watch progress and favorites are kept.
:::

## Names that match well

- Movies: one folder per movie, with the year in the name, for example `Dune (2021)/Dune.mkv`. Put the year in brackets: among movies with the same title, the one from that year is chosen, give or take a year. Very short titles such as `It (2017)`, `Up (2009)` or `9 (2009)` need the year, because they are not searched for without it. Videos placed directly in the library folder are matched by their own file names.
- TV shows: one folder per show, with the episode in the file name, for example `S01E02`, `1x02`, `[02]` or `第2话`. When shows share a title, add the year the show first aired to the folder name, for example `Doctor Who (2005)`, not the year of a season.
- JAV: the full code in the file name.
- If you know the ID, you can put it in the name, for example `[tmdbid=438631]` or `[imdbid=tt1160419]`. It is then matched by ID.
- Extras: a folder named `sp` inside the movie folder.

NFO files next to the video are read too. Title, date and runtime come from the NFO first, and the scraper fills in the rest. If the NFO holds a TMDB or IMDb ID, the ID is used for matching.

## Fixing a wrong match

1. Right-click the movie or folder and choose **Manual scrape** (手动刮削).
2. Search by title, code or TMDB ID.
3. Pick the right entry and apply it.

To fetch the information again, choose **Rescrape** (重新刮削). To change the cover, choose **Change cover** (更换封面). To write the title or description yourself, choose **Edit** (编辑信息).

## Finding movies that did not match

Click **Health check** (健康检查) under **Libraries** (媒体库). It lists duplicates, possible missing episodes, movies without information, movies without covers, and matches to confirm. Click an entry to open it.

## New episodes

When you add an episode to a show that is already matched, its title and still are filled in automatically. If the source has nothing yet, MediaTree checks again every day for 30 days.

## When it goes online again

Results are saved and reused, to send fewer requests: 7 days for TMDB and Bangumi, 1 day for Javdatabase. Empty results are not saved.

**Rescan** (重新扫描), **Rescrape** (重新刮削) and **Manual scrape** (手动刮削) always ask the source again. Automatic scans use the saved results.

## Managing scrapers

Under **Scrapers** (刮削器) in the settings:

- **Disable** (停用): libraries can no longer choose it.
- **Delete** (删除): a built-in scraper is only hidden.
- **Upload plugin** (上传插件): installs a scraper written by somebody else. The list shows which sites it may contact. It is off until you click **Enable** (启用). A plugin that a library still uses cannot be deleted. Choose another scraper for that library first.

Uploaded plugins run in isolation. They can only reach the sites they declare, and cannot read your files or account. They still decide what information you see, so only install plugins you trust.

To write your own, see the [plugin guide](/development/scraper-plugin-guide) (in Chinese).
