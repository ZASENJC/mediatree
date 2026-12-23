# リリースポリシー

このページはメンテナー向けです。利用者は[更新とロールバック](/ja/guide/updates)を見てください。

## 2 種類のリリース

| 種類 | 使う場面 |
| --- | --- |
| アプリパッケージ | プログラム、フロントエンド、組み込みプラグインだけを変えた |
| 完全なイメージ | `Dockerfile.rust`、システムの部品、ffmpeg、フォント、実行ユーザー、起動層を変えた。またはパッケージだけの入れ替えでは安全でない |

どちらも同じバージョン番号を使います。形式は `0.0.00` で、`v` は付けず、順番に増やします。

ふつうの push ではリリースされません。リリースするときだけ `.github/workflows/release-tag.yml` を手動で実行します。

`.github/release-metadata.json` に、完全なイメージが必要かどうかと、その理由を書きます。利用者の更新ページに表示されます。

## アプリパッケージ

`scripts/build-rust-package.sh` で作ります。別の手順を作らないでください。

```bash
SIGNING_KEY=/path/to/key.pk8 scripts/build-rust-package.sh dist
```

できるもの:

| ファイル | 内容 |
| --- | --- |
| `mediatree-app-<バージョン>-linux-amd64.tar.gz` | x86_64 用パッケージ |
| `mediatree-app-<バージョン>-linux-arm64.tar.gz` | ARM64 用パッケージ |
| `mediatree-app-<バージョン>.manifest.json` | 完全なイメージが必要か、各パッケージのチェックサム |
| `mediatree-app-<バージョン>.manifest.json.sig` | マニフェストの署名。`SIGNING_KEY` を指定したときだけ |
| `mediatree-app-<バージョン>.sha256` | 各パッケージのチェックサム |

すべてを GitHub Release にアップロードします。足りないと、更新できない利用者が出ることがあります。

イメージに公開鍵が入っているときは、署名がない、または合わないパッケージはインストールできません。秘密鍵をリポジトリに入れないでください。

## イメージ

リリースのたびに、手元のマシンで `scripts/push-docker-release.sh` を使って `zasenjc/mediatree:latest` をビルドして push します。新しい利用者が最新版を入れられるようにするためです。完全なイメージのリリースでは、バージョン番号のタグも push します。GitHub Actions はイメージを push しません。

イメージに入れるのは、WenQuanYi Micro Hei と、フロントエンドに付属する Source Han Sans だけです。Noto CJK 全体や emoji フォントが本当に必要なときだけ、`INCLUDE_FULL_CJK_FONTS=true` または `INCLUDE_EMOJI_FONT=true` を指定します。

## リリースノート

- GitHub Release は利用者向けです。何が変わったか、どう更新するかを書きます。
- 実装の詳細、設定の変更、テストの記録は `CHANGELOG.md` と `CHANGELOG_zh-CN.md` に書きます。

## リリース前の確認

- バックエンドとフロントエンドの検査がすべて通っている。[開発ガイド](/ja/development/#検査)を見てください。
- 新しいイメージで `scripts/test-rust-image.py` が通っている。
- 前のバージョンから更新しても、元に戻しても、データに問題がない。
- 新しいバージョンが使ったデータベースを、前のバージョンが開ける。元に戻せるのはこのためです。
- README、更新履歴、このサイトが今の動作と合っている。

## ドキュメントサイト

このサイトは `.github/workflows/docs-pages.yml` が GitHub Pages に公開します。リリースは作らず、イメージにも影響しません。
