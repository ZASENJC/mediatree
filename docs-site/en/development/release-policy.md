# Release Policy

This page is for maintainers. Users should read [Updates & Rollback](/en/guide/updates).

## Two kinds of release

| Kind | When |
| --- | --- |
| App package | Only programs, frontend or built-in plugins changed |
| Full image | `Dockerfile`, system components, ffmpeg, fonts, the user or the launcher changed, or replacing the package alone is not safe |

Both share one version number in the form `0.0.00`, without `v`, counted up in order.

An ordinary push never releases anything. Run `.github/workflows/release-tag.yml` by hand, and only for a release.

In `.github/release-metadata.json`, state whether the version needs a full image, and why. Users see this on the update page.

## App packages

Build them with `scripts/build-rust-package.sh`. Do not write another packaging process:

```bash
SIGNING_KEY=/path/to/key.pk8 scripts/build-rust-package.sh dist
```

The result:

| File | Content |
| --- | --- |
| `mediatree-app-<version>-linux-amd64.tar.gz` | Package for x86_64 |
| `mediatree-app-<version>-linux-arm64.tar.gz` | Package for ARM64 |
| `mediatree-app-<version>.manifest.json` | Whether a full image is needed, and the checksum of each package |
| `mediatree-app-<version>.manifest.json.sig` | Signature of the manifest. Only with `SIGNING_KEY` |
| `mediatree-app-<version>.sha256` | Checksums of the packages |

Upload all of them to the GitHub Release. If one is missing, some users may not be able to update.

When the image contains a public key, packages without a valid signature are refused. Never put the private key in the repository.

## Images

For every release, build and push `zasenjc/mediatree:latest` from your own machine with `scripts/push-docker-release.sh`, so that new users get the latest version. A full image release also pushes the version tag. GitHub Actions does not push images.

The image only includes WenQuanYi Micro Hei and the Source Han Sans that comes with the frontend. Set `INCLUDE_FULL_CJK_FONTS=true` or `INCLUDE_EMOJI_FONT=true` only when a release really needs full Noto CJK or emoji fonts.

## Release notes

- The GitHub Release is for users: what changed and how to upgrade. Its text comes from `.github/release-notes/<version>.md`, or from that version's section in `CHANGELOG_zh-CN.md` when there is no such file.
- Implementation details, configuration changes and test notes go to `CHANGELOG.md` and `CHANGELOG_zh-CN.md`.

## Before a release

- All backend and frontend checks pass. See the [Development Guide](/en/development/#checks).
- `scripts/test-rust-image.py` has passed on the new image.
- Updating from the previous version and going back both keep the data intact.
- The previous version can open a database that the new version has used. Going back depends on it.
- README, changelogs and this site match the current behavior.

## Documentation site

`.github/workflows/docs-pages.yml` publishes this site to GitHub Pages on its own. It creates no release and does not touch the image.
