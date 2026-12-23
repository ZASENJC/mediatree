# FAQ

## I forgot the password

Run this on the machine that runs Docker:

```bash
docker exec -it mediatree mt-host reset-admin
docker restart mediatree
```

It first asks for the user name. Press Enter to keep it. Then it asks for a new password with at least 8 characters. Press Enter to have one generated and shown. If your container has another name, use that instead of `mediatree`.

The second command restarts the container. The new password works after the restart. Do not change settings in the web page before that.

To use it in a script, pass the password through standard input:

```bash
echo 'new-password' | docker exec -i mediatree mt-host reset-admin
docker restart mediatree
```

Libraries, watch progress and favorites are not affected. All devices have to sign in again.

## The page says the administrator account is lost

`data/config.json` is missing or has no account, but the library is still there. The web page then refuses to create a new administrator, so that nobody else can do it first.

Restore `config.json` from a backup and restart, or reset the password as described above.

## I have to wait before signing in, or everybody is locked out together

After 5 wrong passwords in a row you have to wait. The wait gets longer with every mistake, up to 15 minutes. Devices that are already signed in are not affected.

Behind a reverse proxy without `TRUSTED_PROXIES`, all visitors count as one. One person's mistakes make everybody wait, for up to 1 minute each time. See [Behind a reverse proxy](/en/guide/configuration#behind-a-reverse-proxy).

## Do I lose movies when a disk goes offline?

No. If a media folder cannot be opened, is empty, or suddenly has far fewer movies, MediaTree assumes a disk problem, keeps the records and tells you in the scan result. Scan again when the disk is back.

Files that stay missing are only removed from the library after every scan for 30 days in a row has failed to find them.

## I deleted a video by mistake. Is the progress back when I restore the file?

Yes. A deleted video leaves the library after the next scan, but its record is kept for another 180 days. Put the file back and scan again. Progress, favorites and tags come back with it.

Movies that you delete in the web page are not kept.

## Is the progress kept when I rename or move files?

Yes. After a scan, progress, favorites and tags follow the file.

In these cases the file counts as a new movie:

- No scan has finished yet since the upgrade from the Python version.
- The file was renamed and its content changed, for example by encoding it again.
- A file under 1 MB was renamed and moved to another disk.
- The file was copied to a FAT or exFAT disk and its time changed.

## The database is damaged

MediaTree still starts and shows a red notice at the top of the page. Select **去恢复** (Restore) and choose a backup. Automatic backups work too.

Until you restore, the container is reported as `unhealthy`. If you use a tool such as autoheal that restarts containers, stop it first, or it may interrupt the restore.

The old files are not deleted. They are in `browser.db.damaged-<time>/` in the data folder. Once you are sure the restore worked, you can delete them.

No backup yet? Turn on [automatic backup](/en/guide/configuration#automatic-backup) now.

## How do I go back to an older version?

- To the previous version: click **Switch to X** (切换到 X) under **Data and updates** (数据与更新).
- From the Rust version to the Python version: change the image. See [Back to the Python version](/en/guide/updates#back-to-the-python-version).

## There are no posters after a scan

Check in this order:

1. Is a scraper chosen for the library under **Libraries** (媒体库)?
2. If you use TMDB, is a read access token set under **Scrapers** (刮削器)? If the token is no longer valid, scraping stops and tells you.
3. Can the server reach TMDB or Bangumi? For a proxy, see [Scraping](/en/guide/configuration#scraping).
4. Are the file names easy to match? See [Names that match well](/en/guide/scrapers#names-that-match-well).

If it is still wrong, right-click the movie and choose **Manual scrape** (手动刮削).

## I set the TMDB token in `.env` but nothing changed

Once the administrator exists, the token in the settings page counts. Enter it under **Scrapers** (刮削器).

## A new movie does not appear

- Wait until the file is fully copied. With a large library it can take a minute or two to be found.
- Click **Rescan** (重新扫描) under **Libraries** (媒体库).
- Check that the file is in a folder mounted to `/media`: `docker exec mediatree ls /media`

## There is no sound, or the video does not play

Browsers do not support every audio and video format. Click **Transcode audio** (音频转码) on the player. If that does not help, click **Full transcode** (完整转码), which uses more CPU. You can also play with [IINA, mpv or VLC](/en/guide/external-clients).

## What is the `sp` folder?

A folder named `sp` inside a movie folder holds extras. They do not appear on the home page, in search or in continue watching. You can open them from the movie's folder.

## One feature stopped working

Open **Service status** (服务状态) in the settings and click **Restart** (重启) next to the one with a problem. The others keep running. A service that keeps failing is stopped. Click **Enable** (启用) or restart the container to try it again. If that does not help, look at the log:

```bash
docker logs --tail 200 mediatree
```

## Do I have to mount the Docker socket?

No. Mounting `/var/run/docker.sock` gives the container full control over Docker on your machine, so it is not recommended. See [Updates & Rollback](/en/guide/updates).

## What does a library password protect?

It keeps people from casually opening a library in the web interface. It is not a separate account. Anyone who can sign in can still read that library through other clients or the API, so do not share the account with people who should not see it.

## Can I run it without a password?

No. Without an administrator, only the page that creates one is available. Use HTTPS and a strong password when MediaTree is reachable from the internet.
