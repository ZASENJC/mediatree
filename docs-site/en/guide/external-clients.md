# External Clients

## Play with IINA, mpv or VLC

Open a movie and use the buttons below the player:

- **IINA** or **MPV**: opens that player directly. It must be installed on this device and able to open links from a web page.
- **Copy link** (复制链接): copies the address. Paste it into "Open network stream" in VLC or another player.

If the movie has external subtitles, the copied link is a playlist, and the player loads the subtitles too.

The link contains a temporary pass that works for 6 hours. After that, copy it again. Anyone who has the link can play the video during that time.

What you watch in an external player is not recorded in MediaTree.

### A link that keeps working

For a link that does not expire, put the account in the address:

```text
http://user:password@your-address:27580/api/stream/MOVIE_ID
```

The movie ID is the number at the end of the address of the movie page. The password stays readable in the history of the player, so do not do this on a shared device.

### The link does not open

- The player must be able to reach MediaTree. A link with `localhost` does not work on another device. Open the web page through the address of the machine first, then copy the link.
- If you use an HTTPS reverse proxy and the playlist contains `http://` addresses, set [`TRUSTED_PROXIES`](/en/guide/configuration#behind-a-reverse-proxy).

## Android app

Install the separate Android app [ZASENJC/mediatree-app](https://github.com/ZASENJC/mediatree-app) and enter the address of MediaTree, for example:

```text
http://192.168.1.10:27580
```

The app can also connect to Jellyfin, Emby, SMB and WebDAV directly.

Before you allow access from the internet, set up an HTTPS reverse proxy and a strong password.

## Jellyfin and Emby clients

They cannot connect to MediaTree. MediaTree does not implement the Jellyfin or Emby API.
