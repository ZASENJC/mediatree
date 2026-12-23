# Installation

::: tip
The web interface is in Chinese. These pages show the Chinese label next to each button or setting.
:::

## Before you start

- A machine with Docker and Docker Compose, `linux/amd64` or `linux/arm64`.
- A folder with your videos. Keep subtitles, covers and NFO files next to the videos.
- At least 2 GB of free disk space. The image takes about 1 GB. The rest is for the database, covers and update packages.

## Install

### 1. Write the configuration

Create a folder and put a `docker-compose.yml` in it:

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
      - "27580:80"
    volumes:
      - ./data:/app/data
      - /path/to/your/media:/media/movies:ro
    env_file:
      - .env
    environment:
      PORT: "80"
    healthcheck:
      test: ["CMD", "curl", "-fsS", "http://127.0.0.1:80/api/health"]
      interval: 30s
      timeout: 5s
      retries: 3
      start_period: 20s
```

Replace `/path/to/your/media` with your video folder. For several libraries, add one line per folder and use a different name on the right:

```yaml
      - /path/to/movies:/media/movies:ro
      - /path/to/anime:/media/anime:ro
```

The `:ro` at the end means read-only. MediaTree never changes your videos.

Then create a `.env` file. It can be empty. See [Configuration](/en/guide/configuration) for what you can put in it. You can also start from the examples in the repository:

```bash
git clone https://github.com/ZASENJC/mediatree.git
cd mediatree
cp .env.example .env
cp docker-compose.example.yml docker-compose.yml
```

### 2. Start

```bash
mkdir -p data
docker compose up -d
```

### 3. Open the web page

Open `http://localhost:27580`. From another device, use the address of the machine instead of `localhost`.

The first visit asks you to create an administrator account. The password needs at least 8 characters. Then choose a scraper for each library. Scanning starts as soon as you save.

## Troubleshooting

### The data folder is not writable

The container runs as UID `1000` and GID `1000` by default. Check yours with `id -u` and `id -g`. If they are not `1000`, put them in `.env`:

```bash
PUID=1001
PGID=1001
```

Then give the data folder to that user and start again:

```bash
sudo chown -R "$(id -u):$(id -g)" ./data
docker compose up -d
```

### The port is already in use

Change the number on the left in `ports`. Leave the `80` on the right:

```yaml
    ports:
      - "3000:80"
```

Then open `http://localhost:3000`.

### The container keeps restarting

Read the log. The last lines give the reason:

```bash
docker logs --tail 50 mediatree
```

The usual causes are a wrong value in an environment variable or a damaged `data/config.json`. MediaTree refuses to start with a damaged `config.json`, so that nobody else can create a new administrator. Restore this file from a backup.

### Subtitles show missing characters

ASS and SSA subtitles ask for specific fonts. The image includes WenQuanYi Micro Hei and Source Han Sans, which cover Chinese text.

If characters are still missing, open the settings, go to **General** (通用) and click **Upload font** (上传字体) under **Subtitle fonts** (字幕字体). The font works right away, without a refresh. `.ttf`, `.otf`, `.ttc`, `.woff` and `.woff2` files up to 128 MB work.
