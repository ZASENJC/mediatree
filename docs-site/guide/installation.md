# 安装指南

## 准备

- 一台装好 Docker 和 Docker Compose 的机器，`linux/amd64` 或 `linux/arm64`。
- 存放视频的目录。字幕、封面和 NFO 放在视频旁边即可。
- 至少 2 GB 可用磁盘空间。镜像约占 1 GB，其余留给数据库、封面和更新包。

## 安装

### 1. 写好配置

新建一个目录，在里面放一个 `docker-compose.yml`：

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

把 `/path/to/your/media` 换成你的视频目录。有多个媒体库时，每个目录写一行，右边用不同的名字：

```yaml
      - /path/to/movies:/media/movies:ro
      - /path/to/anime:/media/anime:ro
```

末尾的 `:ro` 表示只读，MediaTree 不会改动你的视频。

再新建一个 `.env`，内容可以留空。能填什么见[配置说明](/guide/configuration)。也可以直接用仓库里的示例：

```bash
git clone https://github.com/ZASENJC/mediatree.git
cd mediatree
cp .env.example .env
cp docker-compose.example.yml docker-compose.yml
```

### 2. 启动

```bash
mkdir -p data
docker compose up -d
```

### 3. 打开网页

打开 `http://localhost:27580`。在别的设备上访问时，把 `localhost` 换成这台机器的地址。

第一次打开会先创建管理员账号，密码至少 8 位，然后选择每个媒体库的刮削器。保存后自动开始扫描。

## 遇到问题

### 数据目录写不进去

容器默认用 UID `1000`、GID `1000` 运行。先用 `id -u` 和 `id -g` 看自己的编号，不是 `1000` 就写进 `.env`：

```bash
PUID=1001
PGID=1001
```

再把数据目录交给这个用户，然后重新启动：

```bash
sudo chown -R "$(id -u):$(id -g)" ./data
docker compose up -d
```

### 端口被占用

改 `ports` 里左边的数字，右边的 `80` 不用动：

```yaml
    ports:
      - "3000:80"
```

然后打开 `http://localhost:3000`。

### 容器反复重启

看日志，最后几行会写明原因：

```bash
docker logs --tail 50 mediatree
```

常见原因是某个环境变量填错了，或者 `data/config.json` 损坏。`config.json` 损坏时 MediaTree 会拒绝启动，避免别人趁机重新创建管理员，请从备份里恢复这个文件。

### 字幕缺字

ASS / SSA 特效字幕会用到指定的字体。镜像自带文泉驿微米黑和思源黑体，中文一般不会缺字。

仍然缺字时，在设置的“通用”里找到“字幕字体”，点“上传字体”，不用刷新就能用上。支持 `.ttf`、`.otf`、`.ttc`、`.woff` 和 `.woff2`，单个文件不超过 128 MB。
