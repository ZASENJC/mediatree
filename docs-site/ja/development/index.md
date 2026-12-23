# 開発ガイド

新しい情報サイトに対応させるなら[スクレイパープラグイン開発ガイド](/development/scraper-plugin-guide)、見た目を変えるなら[テーマ開発ガイド](/development/theme-development)を見てください（どちらも中国語）。MediaTree 本体の変更は必要ありません。

本体を変更するときは、このページから始めます。必要な環境、すべての検査コマンド、コミットの決まりは、リポジトリの [CONTRIBUTING.md](https://github.com/ZASENJC/mediatree/blob/main/CONTRIBUTING.md) が正式です。

## プロジェクトの構成

```text
mediatree/
├── rust/
│   ├── services/     # 起動と監視、ゲートウェイ、データベースの書き込み、プラグインの実行
│   ├── modules/      # 機能ごとのモジュール: スキャン、情報取得、再生、字幕、バックアップ、更新など
│   ├── crates/       # 共通ライブラリ
│   └── plugins/      # 組み込みプラグイン、インターフェース定義、サンプル
├── frontend/         # React 18 + TypeScript + Vite
├── contracts/        # API の定義
├── docs/             # リポジトリ内の文書
└── docs-site/        # このサイト
```

バックエンドは複数のプロセスで、1 つのコンテナの中で動きます。コードを変える前に[アーキテクチャ](https://github.com/ZASENJC/mediatree/blob/main/docs/ARCHITECTURE.md)を読んでください。各モジュールのフォルダにも README があります。

## 手元で動かす

バックエンドをビルドして起動します。

```bash
docker build -f Dockerfile.rust -t mediatree:local .
docker run --rm --name mediatree-dev -p 80:80 \
  -v "$PWD/data:/app/data" \
  -v /path/to/your/media:/media/movies:ro \
  mediatree:local
```

次にフロントエンドを起動します。コードを変えるとページが自動で更新されます。

```bash
cd frontend
npm ci --legacy-peer-deps
npm run dev
```

`http://localhost:5173` を開きます。`/api` は `localhost:80` に転送されます。

## 検査

```bash
# バックエンド
cd rust
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace --no-fail-fast
cargo xtask check-all
```

```bash
# フロントエンド
cd frontend
npm run typecheck && npm test && npm run theme:test && npm run build
```

組み込みプラグインのテストは別に実行します。コマンドは `CONTRIBUTING.md` にあります。

## API を追加する

1. `contracts/routes-native.yaml` に、パス、担当モジュール、ログインが必要かどうかを登録します。
2. `rust/modules/<モジュール>/` に実装し、テストを追加します。
3. `frontend/sdk/api/` に呼び出しを追加します。

モジュールはデータベースを読むことしかできません。書き込みは `storaged` へのコマンドで行います。ログインの確認はゲートウェイがまとめて行うので、モジュールでは不要です。

## このサイトを変更する

```bash
cd docs-site
npm ci
npm run dev
```

コミットの前に `npm run build` でリンクを確認します。中国語が正式な版です。変更したら英語と日本語も合わせてください。
