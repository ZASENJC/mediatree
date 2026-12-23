# ECC for Codex CLI

This supplements `CLAUDE.md` with Codex-specific guidance for this repository.

## Project Scope

- This repository is the full MediaTree web/backend project.
- Backend code lives under `backend/app/` and uses FastAPI, SQLite, ffmpeg/ffprobe, and scraper integrations.
- Frontend code lives under `frontend/` and uses React 18, TypeScript, Vite, Tailwind, ArtPlayer, and Capacitor.
- Media under nested `sp` folders is treated as folder-level specials: keep it out of normal listings, scraping, continue watching, and player episode queues unless a specials-specific path is being changed.
- Folder pages prefer TMDB Chinese title logos, then English logos, with the text title as fallback. Episode cards prefer episode stills and then shared folder landscape artwork; preserve shared-image cache reuse and responsive 16:9 sizing when changing this flow.
- Browser playback compatibility includes automatic AC3 transcoding; preserve this behavior when touching stream or player capability code.
- Playback pages update the browser tab title with `▶` / `⏸` and the current media title while the user stays on the page; restore the site title only when leaving playback.
- Scraper cache TTLs and Javdatabase request spacing are internal backend policy: do not re-expose them as Settings/environment configuration. Manual scans, rescrapes, and manual apply paths must bypass scraper cache.
- Keep user-facing explanations, plans, summaries, questions, and change reports in Chinese.
- Keep code identifiers, file names, paths, commands, config keys, API routes, function names, class names, and logs in their original English.

## Product Collaboration Rules

- Treat the user as a product manager with no programming background: translate natural-language requests into product goals, user workflows, and acceptance criteria before choosing the technical implementation.
- Do not require the user to provide technical terminology. When a request is vague, first infer the likely product intent from the repository context, state the interpretation in Chinese, and ask only the minimum necessary clarification if implementation would otherwise be risky.
- Before every code change, read the current project guidance (`AGENTS.md`, `CLAUDE.md`, and any task-relevant docs) so implementation stays aligned with product constraints, release policy, and local conventions.
- When a change is committed, keep the normative docs updated in the same commit whenever the change affects product behavior, architecture, workflows, release/update policy, or future agent instructions.

## Model Recommendations

| Task Type | Recommended Model |
|-----------|------------------|
| Routine coding, tests, formatting | GPT 5.5 |
| Complex features, architecture | GPT 5.5 |
| Debugging, refactoring | GPT 5.5 |
| Security review | GPT 5.5 |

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

## MCP Servers

Treat project-local `.codex/config.toml` as the Codex baseline for this repo. The baseline enables multi-agent support and declares the standard ECC MCP server entries used by this project:

- GitHub
- Context7
- Exa
- Memory
- Playwright
- Sequential Thinking
- Supabase

The canonical Context7 section name is `[mcp_servers.context7]`. The launcher package remains `@upstash/context7-mcp`; only the TOML section name is normalized for consistency with `codex mcp list` and the ECC reference config.

Keep networked tools read-only by default. Search, inspect, and draft freely within the requested scope, but require explicit user approval before posting, publishing, pushing, merging, opening paid jobs, dispatching remote agents, changing third-party resources, or modifying credentials.

## Multi-Agent Support

Codex multi-agent workflows are enabled in `.codex/config.toml`:

```toml
[features]
multi_agent = true
```

Project-local roles live under `.codex/agents/`:

- `.codex/agents/explorer.toml` - read-only evidence gathering
- `.codex/agents/reviewer.toml` - correctness/security review
- `.codex/agents/docs-researcher.toml` - API and release-note verification

Use agents for bounded parallel review or exploration. Keep implementation ownership clear when delegating edits, and do not let agents revert user-owned changes.

## Commands

### Backend

```bash
cd backend && PYTHONPATH=. python3.11 -m unittest discover -s tests -p 'test_*.py'
python3.11 -m compileall -q backend/app
```

The production image uses Python 3.12. Local `python3` may point to Python 3.9 on macOS and fail on `str | None` syntax, so prefer Python 3.11+ for local checks.

### Frontend

```bash
cd frontend && npm ci --legacy-peer-deps
cd frontend && npm run build
```

### Docker

```bash
docker compose up -d --build
scripts/push-docker-release.sh
```

### Windows Desktop Build

- The Windows app is a client only. It connects to a running MediaTree server (or Jellyfin/Emby) and never starts, bundles, or updates a server on the PC. Do not bring back a bundled Python runtime, ffmpeg, web assets, or a local port.
- 目录分工：
  - `windows/MediaTree.Windows.Core/`（`net8.0`）：与界面无关的代码，包括地址处理、连接测试、会话与重新登录、服务器列表、API 客户端、播放中断判断、旧数据检测。新逻辑优先放这里，并在 `windows/MediaTree.Windows.Tests/` 写测试。
  - `windows/MediaTree.Windows/`（WinUI 3）：页面、控件、libmpv 播放器和 DPAPI。页面用 C# 搭建，每个 `Page` 仍要有一个同名的小 `.xaml` 文件，否则 `Frame.Navigate` 找不到它。
  - `packaging/windows/`：`build-windows.ps1` 生成 portable 和 MSIX；`prepare-mpv.ps1` 下载 libmpv 并核对 SHA-256。
- 不变的规则：
  - 密码和令牌只存进经 DPAPI 加密的凭据文件（`MediaSourceCredentialStore`），不写进普通设置文件、日志或错误提示。带令牌的播放和字幕地址不得写日志。
  - 不放行不受信任的证书。播放器使用从 Windows 证书库导出的根证书（`TrustedRoots`），与 API 请求保持一致。
  - 不删除、不改动旧版留下的 `%APPDATA%\MediaTree\data`。
  - 面向用户的错误用 `MediaServerException.Message`，写明原因和下一步；不要把异常原文给用户看。
  - 播放进度只在确实播放过之后才保存（`PlaybackMonitor.CanSave`），避免断线后用 0 覆盖原进度。
- Windows 端不复用 Web 前端。Windows 任务不得为了自己新增或修改服务端接口；只调用新旧两种服务端都有的接口，差异见 `docs/rust-refactor/09-diff-registry.md`（`rust-refactor` 分支）。`GET /api/scan` 可能立即返回，进度一律查 `/api/scan/status`。
- 用户要求“Win 端同步 Web 端更新”时，先确认哪些改动需要在 WinUI 里单独实现；纯 Web 界面改动不会自动进入 Windows。
- 检查方法：
  - 任何系统：`dotnet test windows/MediaTree.Windows.Tests/MediaTree.Windows.Tests.csproj`。设置 `MEDIATREE_TEST_SERVER=<地址:端口>` 会再对一台真实服务器跑一遍完整场景；它会创建管理员、改密码、恢复备份，只能指向一次性的空服务器。
  - Linux 和 macOS 不能编译 WinUI 工程（XAML 编译器只有 Windows 版）。那里最多做到 C# 类型检查，汇报时要写明“没有在 Windows 上编译或运行”。
  - WinUI 界面、libmpv 播放、DPAPI、portable、MSIX 和真实启动必须在 Windows 上验证。
- Windows 构建固定连接本地 `mediatree-windows` 主机：`Administrator@192.168.100.102:22`，固定目录 `C:\Users\Administrator\Documents\code\mediatree-codex-win-live`。用 Git/SSH 同步同一个提交，不另建临时源码目录。
- 典型远端构建命令：`ssh mediatree-windows 'cd C:\Users\Administrator\Documents\code\mediatree-codex-win-live; pwsh packaging\windows\build-windows.ps1 -Configuration Release'`。脚本失败必须返回非 0，产物写入 `dist/windows/`。
- 除非用户明确要求打包或发布，常规验证只构建并启动动态 exe；交付以 portable 包为主，MSIX / `.appinstaller` 只在用户明确要求时使用。
- 冒烟至少确认：`MediaTree.Windows.exe` 能启动，没有服务器时出现连接页，连接后能看到媒体库并播放，停掉服务器后有提示、恢复后能继续，日志没有明显错误。涉及打包时记录产物路径和关键日志。
- 若用户说明“我手动测试就好”，Windows 界面以用户手动验收为准：把改动同步到 Windows、完成构建并启动测试 exe，汇报中标明“已启动测试 exe，UI 效果待用户手动验收”，不要用截图或 UI 自动化替代。

Default Docker builds are size-optimized. Keep `INCLUDE_FULL_CJK_FONTS=false` and `INCLUDE_EMOJI_FONT=false` unless a release explicitly needs the full Noto CJK or emoji font packages; the default image keeps `fonts-wqy-microhei` plus the bundled frontend subtitle fallback font. If full Noto fonts are enabled or Dockerfile/runtime font policy changes, treat the release as a full Docker image update.

Application update packages must be built with `scripts/build-app-package.sh`. Do not reintroduce inline release-workflow packaging logic; the shared builder strips bytecode, pycache, source maps, and local metadata before creating the release archive.

## Security Without Hooks

Codex does not provide Claude Code hooks in this repo, so enforce security through review and verification:

1. Validate inputs at API, file, and archive boundaries.
2. Never hardcode secrets; use environment variables or ignored local config.
3. Review auth bypass lists carefully before shipping.
4. Run backend tests and frontend build before publishing.
5. Review `git diff` before any push.
6. Treat Docker socket access, restore/upload, self-update, and media streaming as high-risk surfaces.

## Git Hygiene

- Preserve user changes and ignored local files unless the user explicitly asks to remove or reset them.
- Before each code change, read the current project guidance (`AGENTS.md`, `CLAUDE.md`, and any task-relevant docs).
- Before each push, sync `CLAUDE.md`, `AGENTS.md`, `CHANGELOG.md`, and `README.md` to reflect the current code state.
- Include any required normative-document updates in the same commit as the implementation they describe.
- `docker-compose.yml`, `.env`, `data/`, `frontend/node_modules/`, and `frontend/dist/` are local/runtime artifacts.
- Do not revert unrelated changes.

## Scraper Plugin Management

- Settings 的“插件管理”同时管理内置刮削器和用户上传插件。
- 停用内置刮削器会让它从 `/api/scrapers`、媒体库下拉选项和运行时 registry 中消失，但仍保留在插件管理中，可重新启用。
- 删除内置刮削器只会在当前配置中隐藏该内置项，不删除应用自带代码；仍在使用该内置项的媒体库会回退到当前可用默认刮削器。用户上传插件删除才会移除运行时安装目录，且上传插件被媒体库使用时仍禁止删除。
- 如果变更影响刮削器可用性，保持 `scraper_plugins.py`、`scrapers/registry.py`、`database._valid_scraper()` 和设置页展示一致。

## Update Release Policy

- App-package updates and full Docker image updates share one version baseline. When either side reaches a version, subsequent update comparisons must continue from the higher installed version instead of the currently running layer alone.
- Unless the user explicitly overrides it, automatically choose the release/update path before push or release work:
  - Use `app-package` when the change is limited to application code or built frontend assets and does not require a new base image/runtime layer.
  - Use full Docker image update when the change touches the runtime/base image surface, including Dockerfile, system packages, Python version or pinned dependency layer, ffmpeg/fonts, container user/permissions, entrypoint/bootstrap behavior, Docker self-update prerequisites, or any change that cannot be delivered safely by replacing only the app package.
- Ordinary pushes must not run the release workflow. Trigger `.github/workflows/release-tag.yml` manually only when performing an app-package or full Docker image release.
- The Windows app has its own version and its own files. An app package or Docker image never updates it.
  - Publish a new Windows build when `windows/` or `packaging/windows/` changed in a way users should get. Run `.github/workflows/windows-release.yml` by hand; it only adds files to an existing release when `upload_to_release` is set.
  - When a server API changes, check the consumers in `windows/MediaTree.Windows.Core/Services/MediaTreeApiClient*.cs`. If an older Windows app would break, say so in the release notes.
- Keep build artifacts small by default: app-package releases use `scripts/build-app-package.sh`; DockerHub pushes use `scripts/push-docker-release.sh` with the default font build args unless the release notes call out a runtime-font requirement.
- Every release must refresh DockerHub `zasenjc/mediatree:latest` so new Docker installs start from the newest application baseline. Do this from a local build/push with `scripts/push-docker-release.sh`, not GitHub Actions. App-package releases publish only `latest`; full Docker image releases publish both `zasenjc/mediatree:<version>` and `latest`.
- Keep GitHub Release notes user-facing: write concise functional changes and upgrade guidance for users there, and put implementation details, configuration changes, test notes, and maintainer bookkeeping in `CHANGELOG.md` / `CHANGELOG_zh-CN.md`.
- When the chosen path is full Docker image update, keep Settings/release messaging aligned so users are guided to host-side `docker compose pull && docker compose up -d` when in-container image replacement is unavailable.
