# インストール

::: tip
Web 画面は中国語です。このドキュメントでは、ボタンや設定の名前に中国語の表記を添えています。
:::

## 用意するもの

- Docker と Docker Compose が使えるマシン（`linux/amd64` または `linux/arm64`）。
- 動画を入れたフォルダ。字幕、カバー、NFO は動画と同じ場所に置きます。
- 2 GB 以上の空き容量。イメージが約 1 GB、残りはデータベース、カバー、更新パッケージに使います。

## インストール手順

### 1. 設定ファイルを書く

新しいフォルダを作り、`docker-compose.yml` を置きます。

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

`/path/to/your/media` を自分の動画フォルダに書き換えます。ライブラリが複数あるときは、フォルダごとに 1 行ずつ書き、右側の名前を変えます。

```yaml
      - /path/to/movies:/media/movies:ro
      - /path/to/anime:/media/anime:ro
```

末尾の `:ro` は読み取り専用という意味です。MediaTree が動画を書き換えることはありません。

次に `.env` を作ります。中身は空でもかまいません。書ける項目は[設定](/ja/guide/configuration)を見てください。リポジトリのサンプルから始めることもできます。

```bash
git clone https://github.com/ZASENJC/mediatree.git
cd mediatree
cp .env.example .env
cp docker-compose.example.yml docker-compose.yml
```

### 2. 起動する

```bash
mkdir -p data
docker compose up -d
```

### 3. Web ページを開く

`http://localhost:27580` を開きます。ほかの端末から開くときは、`localhost` をこのマシンのアドレスに変えます。

初めて開くと、管理者アカウントを作成します。パスワードは 8 文字以上です。続けてライブラリごとにスクレイパーを選びます。保存するとスキャンが始まります。

## うまくいかないとき

### データフォルダに書き込めない

コンテナは初期設定で UID `1000`、GID `1000` として動きます。`id -u` と `id -g` で自分の番号を確認し、`1000` でなければ `.env` に書きます。

```bash
PUID=1001
PGID=1001
```

データフォルダの所有者をそのユーザーに変えて、起動し直します。

```bash
sudo chown -R "$(id -u):$(id -g)" ./data
docker compose up -d
```

### ポートが使われている

`ports` の左側の数字を変えます。右側の `80` はそのままにします。

```yaml
    ports:
      - "3000:80"
```

そのあと `http://localhost:3000` を開きます。

### コンテナが何度も再起動する

ログを見ます。最後の数行に理由が書かれています。

```bash
docker logs --tail 50 mediatree
```

よくある原因は、環境変数の値の間違いか、`data/config.json` の破損です。`config.json` が壊れているとき、MediaTree は起動しません。ほかの人に管理者を作り直されないためです。バックアップからこのファイルを戻してください。

### 字幕の文字が欠ける

ASS / SSA 字幕は決まったフォントを使います。イメージには WenQuanYi Micro Hei と Source Han Sans が入っています。

それでも欠けるときは、設定の **一般**（通用）にある **字幕フォント**（字幕字体）で **フォントをアップロード**（上传字体）を押します。ページを読み込み直さなくても、すぐに使われます。`.ttf`、`.otf`、`.ttc`、`.woff`、`.woff2` が使え、1 ファイル 128 MB までです。
