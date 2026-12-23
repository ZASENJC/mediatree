# Updates & Rollback

Open **Data and updates** (数据与更新) in the settings and click **Check for updates** (检查更新). Each new version shows how to install it:

| Shown | What to do |
| --- | --- |
| App package update (应用包更新) | Click **Download and update** (下载并更新). The service restarts by itself. |
| Full image update needed (需要完整镜像更新) | Run the two commands below on the machine that runs Docker. |

```bash
docker compose pull
docker compose up -d
```

Neither changes your libraries, watch history or settings.

## App package updates

Most updates are of this kind. You do not download the image again. There is one package for `linux-amd64` and one for `linux-arm64`, and the right one is chosen automatically.

After an update, the current and the previous version are kept. Older ones are removed.

### When a new version does not start

You do not need to do anything. MediaTree goes back to the version you had and gives the reason on the update page.

An update only counts as successful after every part of the new version has run normally for 1 minute. If it cannot start, keeps exiting, or is not ready within 5 minutes, MediaTree goes back.

### Going back to the previous version

If the update worked but you do not like it, click **Switch to X** (切换到 X) on the update page. X is the version you will get. The service restarts and your data stays the same. Click again to return.

If the version inside the image is newer than the previous one, the button says **Switch to the version in the image** (切换到镜像自带的版本). It is hidden when there is nothing to switch to.

## Full image updates

Changes to ffmpeg, fonts, system components or the startup process need a new image.

Note down the current image first, as in [step 1 below](#from-the-python-version-to-the-rust-version). After an image update with `docker compose`, MediaTree cannot go back by itself. You need to put the old image back.

::: details Updating the image from the settings page
The **Full image update** (完整镜像更新) button needs two things: `/var/run/docker.sock` mounted, and the Docker CLI in the image. The official image has no Docker CLI. You would have to build your own with `INCLUDE_DOCKER_CLI=true`.

Mounting `docker.sock` gives the container full control over Docker on your machine. If you are not sure, use the two commands above.

After you press the button, do not run `docker compose up` until the update page says the update is complete (更新已完成). It would remove the old container that is kept as a fallback, so a new version that does not work could no longer be undone automatically.

**The power went out during an update and the service did not come back?** Open `updates/docker-update.log` in your data folder. Find the last line that reads “如果更新中断后服务没有恢复，请在宿主机执行” (if the service did not recover, run this on the host), then copy and run the command on the line below it. The old version starts again, your data is not affected, and you can repeat the update.
:::

## From the Python version to the Rust version

The MediaTree backend moved from Python to Rust in 1.2.00. Versions up to 1.1.03 are the Python version. If your settings have a **Service status** (服务状态) section, you already have the Rust version and can skip this part.

This step needs a new image. An app package cannot do it. Libraries, playback progress, continue watching, favorites, tags, categories, library passwords, the administrator account, sign-ins, settings and covers are all kept.

::: danger Do not upgrade with the full image update in the old version's settings
In 1.1.02 and earlier, this turns the sign-in name and password of containers made with `docker run` into `***`, and if your data is in a named volume, the library looks empty afterwards. 1.1.03 fixed both, but it still drops settings such as memory limits, and a password with `$` in a Compose setup may change. Follow the steps below on the host instead.

If you already updated that way, create the container again with its original options. The data is still in the original folder or volume.
:::

Work in the folder with your `docker-compose.yml`:

**1. Note down the current image.** Apart from 1.1.03, old versions have no separate tags, so this digest is the only way back to the version you had:

```bash
docker image inspect --format '{{index .RepoDigests 0}}' \
  "$(docker inspect --format '{{.Image}}' mediatree)" | tee old-image.txt
```

The result looks like `zasenjc/mediatree@sha256:…` and is now saved in `old-image.txt`. If your container has another name, use that instead of `mediatree`.

**2. Stop the container, then copy the whole data folder.**

```bash
docker compose stop
cp -a data data-backup
```

If permission is denied, put `sudo` in front of `cp`. This copy also contains the account, tokens and fonts.

::: warning Do not rely on the "full backup" of the old version
**Download full backup** (下载完整备份 (含封面图)) in the old version can miss recent data. Restoring it may give you an empty library.

If you cannot copy the folder, use **Download database backup** (下载数据库备份) in the old version before you stop the container. It contains no covers, account or tokens. If it says that you are not signed in, use the method above.
:::

**3. Switch to the new image.**

```bash
docker compose pull
docker compose up -d
```

**4. Open the web page and check.** Look at your libraries, continue watching and favorites. Until you are sure that everything is fine, do not run `docker image prune` and do not delete `data-backup`.

### After the upgrade

- Python scraper plugins that you uploaded no longer work. The author has to rewrite them in the new format. A library that used one switches to the default scraper, and both the library settings and the scrape task say so. Your videos, the information already scraped and playback are not affected. Ask the author for a new version, or choose another scraper for the library. Built-in scrapers are not affected.
- The first scan after the upgrade records what each file looks like. Renames and moves are recognized from the second scan on. Wait for the first scan to finish before you reorganize files.
- The first scrape after the update adds cast, ratings and summaries to videos that have an NFO file and a poster. This can take a long time for a large library. You can follow or cancel it under **Tasks** (任务中心) in the settings.
- If you use a reverse proxy, set [`TRUSTED_PROXIES`](/en/guide/configuration#behind-a-reverse-proxy).

## Back to the Python version

In `docker-compose.yml`, set `image` to what you noted down before the upgrade:

```yaml
    image: zasenjc/mediatree@sha256:the-digest-you-noted
```

If you did not note it down, use `zasenjc/mediatree:1.1.03`, the last Python version.

Then run:

```bash
docker compose up -d
```

You do not need to change the data or restore a backup. Progress, favorites, tags and settings added after the upgrade are still there, and you stay signed in.

- **Switch to X** (切换到 X) and **Roll back to this version** (回滚此版本) on the update page cannot return to the Python version. Only the image can.
- If the version is now lower than before the upgrade, update to the earlier one with an app package in the settings.
- Do not rename or move videos while you use the Python version. It treats them as new videos, so their progress and favorites are lost, and moving to the Rust version again does not bring them back.
- The update page will offer the new version again. To stay on Python, do not start a full image update and do not set `image` back to `latest`.

To move to the Rust version again, set `image` back to `zasenjc/mediatree:latest`, then run `docker compose pull` and `docker compose up -d`.
