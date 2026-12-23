# API Reference

スクリプトや外部クライアント向けです。完全な定義はリポジトリにあります: [`contracts/routes.yaml`](https://github.com/ZASENJC/mediatree/blob/main/contracts/routes.yaml) と [`contracts/routes-native.yaml`](https://github.com/ZASENJC/mediatree/blob/main/contracts/routes-native.yaml)。

## ログイン

次のどちらかを使います。

**ユーザー名とパスワード**（スクリプト向け）:

```bash
curl -u ユーザー名:パスワード http://localhost:27580/api/media-roots
```

**セッショントークン**（クライアント向け）。`POST /api/auth/login` に `{"username": "…", "password": "…"}` を送り、返ってきた `token` をヘッダーに入れます:

```text
Authorization: Bearer <token>
```

セッショントークンは 7 日間使えます。パスワードを変えると、それまでのトークンはすべて無効になります。

パスワードを 5 回続けて間違えると `429` が返ります。`Retry-After` ヘッダーの秒数だけ待ってください。

ヘッダーを付けられないプレーヤーでは、`POST /api/media-token` でメディアトークンを取り、動画、字幕、画像のアドレスに `?token=` で付けます。6 時間使えます。ほかの API には使えません。

## エラー

エラーのときは、ステータスコードと `{"detail": "理由"}` が返ります。

| コード | 意味 |
| --- | --- |
| `401` | ログインしていない、またはトークンの期限切れ |
| `409` | 実行中の操作と重なった（すでに更新中など） |
| `429` | パスワードの間違いが多すぎる。しばらく待つ |
| `503` | この機能を担当するサービスが今は動いていない。あとでもう一度試す |

## アカウント

| メソッド | パス | 説明 |
| --- | --- | --- |
| `GET` | `/api/auth/status` | 管理者を作成済みか。ログイン不要。 |
| `POST` | `/api/auth/setup` | 初回に管理者を作成する。ログイン不要。 |
| `POST` | `/api/auth/login` | ログインする。ログイン不要。 |
| `POST` | `/api/auth/change-password` | ユーザー名とパスワードを変える。 |
| `POST` | `/api/media-token` | メディアトークンを取る。 |
| `POST` | `/api/download-token` | `/api/backup` 用のダウンロードトークンを取る。60 秒以内に 1 回だけ使える。 |

## ライブラリとスキャン

| メソッド | パス | 説明 |
| --- | --- | --- |
| `GET` | `/api/media-roots` | ライブラリの一覧。 |
| `GET` | `/api/library-settings` | ライブラリの設定。 |
| `POST` | `/api/library-settings` | ライブラリの設定を保存する。 |
| `GET` | `/api/scan` | スキャンを始め、すぐにタスクの ID を返す。`media_root` で 1 つのライブラリだけを指定できる。 |
| `GET` | `/api/scan/status` | スキャンと情報取得の進み具合。 |
| `GET` | `/api/scan/log` | スキャンのログ。 |
| `GET` | `/api/library/health` | ヘルスチェック。`media_root` が必要。`summary=1` で件数だけを返す。 |
| `POST` | `/api/library/clear` | 1 つのライブラリの記録を消す。動画ファイルは消えない。 |

## 閲覧と検索

| メソッド | パス | 説明 |
| --- | --- | --- |
| `GET` | `/api/folders` | フォルダツリー。 |
| `GET` | `/api/movies` | 作品の一覧。 |
| `GET` | `/api/loose-movies` | ライブラリのフォルダに直接置いた作品。 |
| `GET` | `/api/search` | 検索。語句は `q` で指定する。中国語のピンインも使える。 |
| `GET` | `/api/detail/{movie_id}` | 作品の詳細。 |
| `GET` | `/api/favorites` | お気に入り。 |
| `GET` | `/api/recent-watched` | 続きから見る。 |
| `GET` / `POST` | `/api/progress/{movie_id}` | 視聴の進み具合を読む、保存する。 |
| `GET` / `POST` | `/api/categories` | カテゴリの一覧、作成。 |
| `PUT` / `DELETE` | `/api/categories/{cat_id}` | カテゴリの変更、削除。 |
| `POST` | `/api/movies/{movie_id}/tags` | タグを付ける。 |
| `DELETE` | `/api/movies/{movie_id}/tags/{tag}` | タグを外す。 |
| `PUT` | `/api/movies/{movie_id}` | 作品の情報を編集する。 |

## 再生と字幕

ここにあるものは、メディアトークンが使えます。

| メソッド | パス | 説明 |
| --- | --- | --- |
| `GET` | `/api/stream/{movie_id}` | 動画。Range に対応。 |
| `GET` | `/api/media-info/{movie_id}` | 長さやコーデックなどの情報。 |
| `GET` | `/api/external-play/{movie_id}.m3u` | 外部字幕を含むプレイリスト。 |
| `GET` | `/api/subtitle-tracks/{movie_id}` | 字幕の一覧。 |
| `GET` | `/api/subtitle/{movie_id}/{track_index}` | Web プレーヤー用の字幕。 |
| `GET` | `/api/subtitle-file/{movie_id}/{track_index}/{filename}` | 字幕ファイル。 |

## 画像

| メソッド | パス | 説明 |
| --- | --- | --- |
| `GET` | `/api/cover/{movie_id}` | 作品のカバー。メディアトークン可。 |
| `GET` | `/api/episode-still/{movie_id}` | エピソードの画像。メディアトークン可。 |
| `GET` | `/api/thumbnail/{movie_id}/{index}` | サムネイル。メディアトークン可。 |
| `GET` | `/api/cached-cover/{cache_key}` | 保存済みのカバー。ログイン不要。 |
| `POST` | `/api/movies/{movie_id}/cover` | 作品のカバーを変える。 |
| `POST` | `/api/folder/cover` | フォルダのカバーを変える。 |
| `POST` | `/api/folder/backdrop` | フォルダの背景画像を変える。 |

## 情報の取得

| メソッド | パス | 説明 |
| --- | --- | --- |
| `POST` | `/api/search-scrape` | 候補を検索する。 |
| `POST` | `/api/movies/{movie_id}/rescrape` | 作品の情報を取り直す。 |
| `POST` | `/api/movies/{movie_id}/manual-scrape` | 選んだ候補を作品に適用する。 |
| `POST` | `/api/rescrape-folder` | フォルダの情報を取り直す。 |
| `POST` | `/api/apply-folder-scrape` | 選んだ候補をフォルダに適用する。 |
| `POST` | `/api/javdb/fetch` | 品番で Javdatabase を調べる。 |
| `GET` | `/api/scrapers` | 選べるスクレイパー。 |
| `GET` | `/api/scraper-plugins` | インストール済みのプラグイン。 |
| `POST` | `/api/scraper-plugins/install` | プラグインをアップロードする。フォームの項目名は `file`。 |

## タスクとサービス

| メソッド | パス | 説明 |
| --- | --- | --- |
| `GET` | `/api/health` | 正常に動いているか。ログイン不要。 |
| `GET` | `/api/tasks` | タスクの一覧。`active=1` で実行中のものだけ。 |
| `GET` | `/api/tasks/{id}` | 1 つのタスクの進み具合と結果。 |
| `POST` | `/api/tasks/{id}/cancel` | タスクを取り消す。 |
| `GET` | `/api/events` | リアルタイムのイベント。1 行に 1 つの JSON。 |
| `GET` | `/api/modules` | 各サービスの状態。 |
| `POST` | `/api/modules/{id}/restart` | サービスを再起動する。`enable` は有効化、`disable` は停止。 |

## バックアップ

| メソッド | パス | 説明 |
| --- | --- | --- |
| `GET` | `/api/backup` | バックアップをダウンロードする。`backup_type=full` でカバーも含む。 |
| `POST` | `/api/restore/upload` | バックアップをアップロードして復元する。今のデータは上書きされる。 |
| `GET` / `POST` | `/api/backup/schedule` | 自動バックアップの設定を読む、変える。 |
| `GET` / `POST` | `/api/backups` | サーバー上のバックアップの一覧、今すぐ 1 つ作成。 |
| `POST` | `/api/backups/{name}/restore` | そのうち 1 つを復元する。 |
| `DELETE` | `/api/backups/{name}` | そのうち 1 つを削除する。 |

たとえば、別のマシンから毎日バックアップをダウンロードするには:

```bash
curl -u ユーザー名:パスワード -OJ http://localhost:27580/api/backup
```

## 設定と更新

| メソッド | パス | 説明 |
| --- | --- | --- |
| `GET` / `POST` | `/api/config` | 設定を読む、保存する。トークンはそのままでは返らない。 |
| `GET` | `/api/version` | 今のバージョン。ログイン不要。 |
| `GET` | `/api/update/check` | 更新を確認する。失敗したときは `error` に理由が入る。 |
| `POST` | `/api/update/perform` | 指定したバージョンに更新する。 |
| `GET` | `/api/update/status` | 更新の進み具合。 |
| `POST` | `/api/update/rollback` | 前のバージョンに戻す。 |
| `GET` | `/api/update/changelog` | `version` で指定したバージョンの更新内容。 |

## ヒント

- 必要な項目だけを読んでください。新しいバージョンで項目が増えることがあります。
- スキャンとバックアップは裏で動きます。何度も送らず、`/api/tasks/{id}` で進み具合を確認してください。
- 再生アドレスのトークンは一時的なパスワードと同じです。ログに書いたり公開したりしないでください。
