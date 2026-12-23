# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Push Workflow

- Before each code change, read the current project guidance (`AGENTS.md`, `CLAUDE.md`, and any task-relevant docs).
- Before each push, sync `CLAUDE.md`, `AGENTS.md`, `CHANGELOG.md`, and `README.md` to reflect the current code state.
- Include documentation updates in the same commit; do not commit them separately.
- Include normative-document updates in the same commit whenever the implementation changes product behavior, architecture, workflows, release/update policy, or future agent instructions.
- Version rule: use `0.0.00` three-level format without `v` prefix (e.g., `1.0.01`, `1.0.02`), increment sequentially, no more skipping major/minor version numbers. A version number change also needs `SHELL_VERSION` in `frontend/shell/modules/shellInfo.ts`, a CHANGELOG entry, an entry in `.github/release-metadata.json`, and a GitHub Release. The release workflow creates the Release from the entry in `CHANGELOG_zh-CN.md`.
- Default release decision rule: unless the user explicitly overrides it, automatically decide whether a change should ship as `app-package` or require a full Docker image update. Use `app-package` for pure application/frontend/built-in plugin changes; require a full image update for Dockerfile/runtime/system-package/launcher/self-update capability changes or anything unsafe to deliver as an app package. Treat app-package and image releases as sharing one version baseline rather than two separate tracks. Ordinary pushes must not run the release workflow; manually trigger `.github/workflows/release-tag.yml` only when performing an app-package or full Docker image release. Every release refreshes DockerHub `zasenjc/mediatree:latest` from a local build/push (`scripts/push-docker-release.sh`), not GitHub Actions; only full Docker image updates also publish a versioned DockerHub tag such as `zasenjc/mediatree:1.0.10`.
- GitHub Release notes must stay user-facing: include concise functional changes and user upgrade guidance there; keep implementation details, configuration changes, test notes, and maintainer bookkeeping in `CHANGELOG.md` / `CHANGELOG_zh-CN.md`.

## Product Collaboration Rules

- Treat the user as a product manager with no programming background: translate natural-language requests into product goals, user workflows, and acceptance criteria before choosing the technical implementation.
- Do not require the user to provide technical terminology. When a request is vague, first infer the likely product intent from the repository context, state the interpretation in Chinese, and ask only the minimum necessary clarification if implementation would otherwise be risky.
- Build from the product outcome first, then map that outcome to code, tests, docs, and release steps.

## Interaction Language Rules

- All user-facing explanations, plans, summaries, question inquiries, and change reports must use Chinese.
- Keep code identifiers (function names, variable names, class names), file names, paths, commands, config keys, and error logs in their original English.
- Do not translate English API names, function names, class names, or module names into Chinese.

## Commands

Requirements, the full list of checks and the commit format are in `CONTRIBUTING.md`. The short version:

```bash
# Backend
cd rust && cargo fmt --all --check && cargo clippy --locked --workspace --all-targets -- -D warnings
cd rust && cargo test --locked -p <crate>          # one crate
cd rust && cargo test --locked --workspace --no-fail-fast
cd rust && cargo xtask check-all                   # architecture rules

# Built-in plugins are separate workspaces
cd rust/plugins/tmdb && cargo test --locked        # same for bangumi, javdatabase, support

# Frontend
cd frontend && npm ci --legacy-peer-deps
cd frontend && npm run dev                         # proxies /api to localhost:80
cd frontend && npm run typecheck && npm test && npm run theme:test && npm run build

# Contracts: after a change to contracts/, the DIFF registry or test names
python3 -I tools/golden/validate_routes.py && python3 -I tools/golden/validate_diff_rules.py
python3 -I tools/golden/check_diff_tests.py
python3 -I rust/crates/contracts/tools/generate_routes.py   # rewrites the generated Rust route table

# Image, and a full run against it
docker build -t mediatree:local .
scripts/test-rust-image.py mediatree:local
```

## Architecture

`docs/ARCHITECTURE.md` is the map. Every crate, module and service has a `README.md` with the rules that code must keep; read it before you change that directory.

| Directory | Contents |
|---|---|
| `rust/services/host` | `mt-host`: launcher (PID 1, picks the version, reverts a bad one) and supervisor (starts processes, owns `config.json`, `runtime.db`, tasks, events) |
| `rust/services/gateway` | The only public process: sign-in, routing, static files |
| `rust/services/storaged` | The only writer of `browser.db` |
| `rust/services/plugin-runner` | Runs one Wasm scraper plugin per process |
| `rust/modules/*` | One process per feature: `catalog`, `user-state`, `scan`, `watcher`, `metadata`, `artwork`, `media-probe`, `playback`, `subtitles`, `backup`, `updater` |
| `rust/crates/*` | Shared libraries |
| `rust/plugins/*` | Built-in scraper plugins, the WIT interface and an example |
| `contracts/` | Routes, manifests, events. `routes.yaml` came from the Python version, `routes-native.yaml` holds later additions |
| `frontend/` | npm workspaces: `shell`, `sdk`, `components`, `features/*`, `extensions/*`. See `frontend/README.md` |

Rules (`cargo xtask check-all` enforces the first three):

1. Only `storaged`, `mt-store` and the host's `runtime.db` code contain SQL. Modules read through `mt-store` queries and write through `storage-api` commands.
2. Modules do not depend on each other. They use internal APIs, events and the shared read-only crates.
3. Whether a route is public is decided only in `rust/services/gateway/src/allowlist.rs`. Do not widen that list to fix a 401; use a media token (`?token=`) or a download token (`?dl=`).
4. Start processes through `mt-proc`, use the network through `mt-net`, handle paths through `mt-fs`.
5. No network access in tests. Upstream answers come from `fixtures/upstream/`.

### Data that must survive

- The schema of `browser.db` and the fields of `config.json` are shared with the old Python image, so that users can go back. See `docs/rust-refactor/05-data-compat.md` before changing either.
- The previous version must be able to open a database the new version has used (`rust/services/host/tests/databases.rs`).
- Watch progress, favorites and tags hang on `movies.id`. Never delete movie rows on weak evidence. Only the commands listed in `rust/services/storaged/README.md` may delete them, and scans archive a row in `data/removed/` first.
- An unmounted disk looks like deleted files. Keep the guards described in `rust/modules/scan/README.md`.
- A damaged `config.json` stops the start. It must never reopen the setup page.

### Full-image rebuild fidelity (`rust/modules/updater/src/docker/`)

A full-image update from Settings destroys and recreates the container. A setting that is not carried over is lost from the user's deployment, and it looks like data loss or a permission problem. `rust/modules/updater/README.md` has the details. Do not regress these:

- The user's settings are the `docker inspect` output minus the defaults of the old image. `options.rs` maps each one to a `docker create` argument. A setting that is neither in that table nor a default stops the update and gives the manual command. Never drop one silently. To support a new one, add a row there and extend the comparison in `real.rs`.
- Containers made by Compose and by `docker run` are replaced the same way (DIFF-125). No Compose file is generated. The Compose labels are copied unchanged, so that `docker compose ps`, `up -d` and `down` still know the container.
- The new container `<name>_mediatree_next` is created before the old one is stopped. The old one is kept as `<name>_mediatree_prev` until the new one serves pages and has had every built-in module ready for 15 seconds (`helper.sh`), and comes back otherwise.
- The local `latest` tag moves to the new image only after that, and only if it named the old container's image.
- Nothing is updated while another container shares MediaTree's network (`network_mode: service:…`).
- `data/updates/docker-update.result` and the output and exit code of `mt-host ready` are read across versions. Do not change them.
- Output for logs and status goes through `redact.rs`. Only the executed commands hold the real values.
- `data/updates/docker-update.log` starts with the commands to recover by hand after a power cut.
- Tests: `src/docker/tests.rs`, `src/docker/swap_tests.rs`, `tests/docker.rs`, and `cargo test -p updater --lib real -- --ignored --test-threads 1`, which rebuilds throwaway containers on a real Docker.

### Updates

- The release steps are in `docs-site/development/release-policy.md`, and those of the 1.2.00 cutover in `docs/RELEASE.md`.
- App packages come from `scripts/build-rust-package.sh`, one per architecture (`linux-amd64`, `linux-arm64`), with a signed manifest. Do not add another packaging path. The format is in `docs/rust-refactor/05-data-compat.md` §7.
- `data/releases/current` decides which version starts. Rewriting it is the single commit point of an update.
- The launcher only changes with the image, so keep features out of it.
- After changing pointers, restarts or update state, run the update rehearsal. The commands are at the top of `rust/modules/updater/tests/rehearsal/main.rs`.
- Keep `INCLUDE_FULL_CJK_FONTS=false` and `INCLUDE_EMOJI_FONT=false` unless a release needs those fonts.

### Frontend

- Use the classes in `frontend/shell/index.css` (`glass-panel`, `glass-card`, `glass-button`, `glass-input`, `glass-popover`, `glass-modal`, `glass-chip`, `apple-focus`) instead of raw Tailwind for panels, cards, buttons and dialogs.
- Show request failures with `errorText()` from `frontend/sdk/api/errors.ts`.
- `theme:test` compares source text. Renaming a component or moving a page can break it without a behavior change.
- The Android app is in the separate repository `ZASENJC/mediatree-app`. The Capacitor shell here uses the same frontend.

## Where to modify for common tasks

| Task | Start in |
|---|---|
| New API route | `contracts/routes-native.yaml`, the owning module, `frontend/sdk/api/` |
| New query or write | `rust/crates/mt-store/`, `rust/crates/storage-api/` and `rust/services/storaged/` |
| Scan, renames, missing files | `rust/modules/scan/` |
| File name parsing | `rust/crates/mt-naming/` |
| Scraping order, manual match, plugin management | `rust/modules/metadata/` |
| A metadata source | `rust/plugins/<name>/` |
| Playback and transcoding | `rust/modules/playback/`, `frontend/features/player/` |
| Subtitles and fonts | `rust/modules/subtitles/`, `frontend/extensions/ass/` |
| Covers | `rust/modules/artwork/` |
| Settings page | `frontend/features/settings/` |
| User documentation | `docs-site/`, Chinese first, then English and Japanese |

## Refactor records

`docs/rust-refactor/` explains why the Rust version behaves as it does. `09-diff-registry.md` lists every intended difference from the Python version (referred to as `DIFF-nnn` in code), and `specs/` describes the original behavior. Read the entry before you change code that cites one.

The Python version is the tag `1.1.03`. `backend/…` paths in contracts, specs, golden data and code comments point there. The tools that run it read the checkout named by `MT_PARITY_PYTHON`, see `CONTRIBUTING.md`.
