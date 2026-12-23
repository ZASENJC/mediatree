<!--
切换到 Rust 版时，用本文件替换仓库根目录的 AGENTS.md，并删掉这段说明。替换前的核对项见同目录 CLAUDE.md 开头。
-->

# Codex Project Instructions

This supplements `CLAUDE.md` with Codex-specific guidance for this repository.

## Project Scope

- This repository is the full MediaTree web/backend project.
- Backend code lives under `rust/`: several Rust processes in one container, SQLite, ffmpeg/ffprobe, and Wasm scraper plugins. `docs/ARCHITECTURE.md` is the map, and each crate and module has a `README.md` with its rules.
- Frontend code lives under `frontend/` and uses React 18, TypeScript, Vite, Tailwind, ArtPlayer, and Capacitor.
- Media under nested `sp` folders is treated as folder-level specials: keep it out of normal listings, scraping, continue watching, and player episode queues unless a specials-specific path is being changed.
- Folder pages prefer TMDB Chinese title logos, then English logos, with the text title as fallback. Episode cards prefer episode stills and then shared folder landscape artwork; preserve shared-image cache reuse and responsive 16:9 sizing when changing this flow.
- Browser playback compatibility includes automatic AC3 transcoding; preserve this behavior when touching stream or player capability code.
- Playback pages update the browser tab title with `▶` / `⏸` and the current media title while the user stays on the page; restore the site title only when leaving playback.
- Scraper cache TTLs and Javdatabase request spacing are internal policy: do not re-expose them as Settings/environment configuration. Manual scans, rescrapes, and manual apply paths must bypass scraper cache.
- Keep user-facing explanations, plans, summaries, questions, and change reports in Chinese.
- Keep code identifiers, file names, paths, commands, config keys, API routes, function names, class names, and logs in their original English.

## Product Collaboration Rules

- Treat the user as a product manager with no programming background: translate natural-language requests into product goals, user workflows, and acceptance criteria before choosing the technical implementation.
- Do not require the user to provide technical terminology. When a request is vague, first infer the likely product intent from the repository context, state the interpretation in Chinese, and ask only the minimum necessary clarification if implementation would otherwise be risky.
- Before every code change, read the current project guidance (`AGENTS.md`, `CLAUDE.md`, and any task-relevant docs) so implementation stays aligned with product constraints, release policy, and local conventions.
- When a change is committed, keep the normative docs updated in the same commit whenever the change affects product behavior, architecture, workflows, release/update policy, or future agent instructions.

## Global Codex Configuration

Follow the global Codex instructions in `~/.codex/AGENTS.md`, runtime settings in `~/.codex/config.toml`, and roles in `~/.codex/agents/`. Model selection, reasoning effort, delegation, fallback, and MCP configuration are inherited from those global settings; do not maintain project-local overrides.

## Skills Discovery

Project skills are available from `.agents/skills/`. Each installed skill contains:

- `SKILL.md` - detailed instructions and workflow
- `agents/openai.yaml` - Codex interface metadata, when provided by ECC

Installed skills:

- `tdd-workflow` - test-driven development with 80%+ coverage expectations
- `security-review` - security checklist and threat review
- `coding-standards` - universal coding standards
- `frontend-patterns` - React/Next.js/frontend patterns
- `frontend-slides` - viewport-safe HTML presentations and PPTX-to-web conversion
- `article-writing` - long-form writing from notes and voice references
- `content-engine` - platform-native social content and repurposing
- `market-research` - source-attributed market and competitor research
- `investor-materials` - decks, memos, models, and one-pagers
- `investor-outreach` - personalized investor outreach and follow-ups
- `backend-patterns` - API design, database, caching
- `e2e-testing` - Playwright E2E tests
- `eval-harness` - eval-driven development
- `strategic-compact` - context management
- `api-design` - REST API design patterns
- `verification-loop` - build, test, lint, typecheck, security
- `deep-research` - multi-source research
- `exa-search` - neural search via Exa MCP
- `x-api` - X/Twitter API integration
- `crosspost` - multi-platform content distribution
- `fal-ai-media` - AI image/video/audio generation via fal.ai
- `dmux-workflows` - multi-agent orchestration

`claude-api` was listed in the upstream ECC inventory but is not present in the local user-level ECC install used to initialize this repo. A placeholder is kept at `.agents/skills/claude-api/` so future installs can fill it without ambiguity.

## External Action Boundaries

Keep networked tools read-only by default. Search, inspect, and draft freely within the requested scope, but require explicit user approval before posting, publishing, pushing, merging, opening paid jobs, dispatching remote agents, changing third-party resources, or modifying credentials.

## Commands

The commands are in `CLAUDE.md` (Commands) and `CONTRIBUTING.md`. Before you publish, run the backend checks, the plugin tests, the frontend checks, and `scripts/test-rust-image.py` against the built image.

## Security Without Hooks

Codex does not provide Claude Code hooks in this repo, so enforce security through review and verification:

1. Validate inputs at API, file, and archive boundaries.
2. Never hardcode secrets; use environment variables or ignored local config.
3. Review auth bypass lists carefully before shipping.
4. Run the backend and frontend checks before publishing.
5. Review `git diff` before any push.
6. Treat Docker socket access, restore/upload, self-update, and media streaming as high-risk surfaces.

## Git Hygiene

- Preserve user changes and ignored local files unless the user explicitly asks to remove or reset them.
- Before each code change, read the current project guidance (`AGENTS.md`, `CLAUDE.md`, and any task-relevant docs).
- Before each push, sync `CLAUDE.md`, `AGENTS.md`, `CHANGELOG.md`, and `README.md` to reflect the current code state.
- Include any required normative-document updates in the same commit as the implementation they describe.
- `docker-compose.yml`, `.env`, `data/`, `rust/target/`, `frontend/node_modules/`, and `frontend/dist/` are local/runtime artifacts.
- Do not revert unrelated changes.

## Scraper Plugin Management

- 设置的“刮削器”同时管理内置刮削器和用户上传的插件。
- 停用内置刮削器会让它从 `/api/scrapers` 和媒体库的下拉选项中消失，但仍保留在插件管理中，可重新启用。
- 删除内置刮削器只会在当前配置中隐藏该内置项，不删除应用自带代码。用户上传的插件被媒体库使用时禁止删除。
- 上传的插件默认停用，在隔离环境里运行，只能访问它声明的网站。不要放宽这些限制。
- 如果变更影响刮削器可用性，保持 `rust/modules/metadata/`、`rust/services/plugin-runner/`、`rust/services/storaged/` 和设置页展示一致。插件接口变了，同时更新 `docs-site/development/scraper-plugin-guide.md`。

## Update Release Policy

- App-package updates and full Docker image updates share one version baseline. When either side reaches a version, subsequent update comparisons must continue from the higher installed version instead of the currently running layer alone.
- Unless the user explicitly overrides it, automatically choose the release/update path before push or release work:
  - Use `app-package` when the change is limited to application code, built-in plugins, or built frontend assets and does not require a new base image/runtime layer.
  - Use full Docker image update when the change touches the runtime/base image surface, including Dockerfile, system packages, ffmpeg/fonts, container user/permissions, launcher behavior, signing keys, Docker self-update prerequisites, or any change that cannot be delivered safely by replacing only the app package.
- Ordinary pushes must not run the release workflow. Trigger `.github/workflows/release-tag.yml` manually only when performing an app-package or full Docker image release.
- Keep build artifacts small by default: app-package releases use `scripts/build-rust-package.sh`; DockerHub pushes use `scripts/push-docker-release.sh` with the default font build args unless the release notes call out a runtime-font requirement.
- Every release must refresh DockerHub `zasenjc/mediatree:latest` so new Docker installs start from the newest application baseline. Do this from a local build/push with `scripts/push-docker-release.sh`, not GitHub Actions. App-package releases publish only `latest`; full Docker image releases publish both `zasenjc/mediatree:<version>` and `latest`.
- Keep GitHub Release notes user-facing: write concise functional changes and upgrade guidance for users there, and put implementation details, configuration changes, test notes, and maintainer bookkeeping in `CHANGELOG.md` / `CHANGELOG_zh-CN.md`.
- When the chosen path is full Docker image update, keep Settings/release messaging aligned so users are guided to host-side `docker compose pull && docker compose up -d` when in-container image replacement is unavailable.
