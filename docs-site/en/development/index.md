# Development Guide

To add a new metadata site, see the [scraper plugin guide](/development/scraper-plugin-guide). To change the look, see the [theme guide](/development/theme-development). Both are in Chinese, and neither needs changes to MediaTree itself.

To change MediaTree, start here. [CONTRIBUTING.md](https://github.com/ZASENJC/mediatree/blob/main/CONTRIBUTING.md) in the repository has the full requirements, all checks and the commit rules.

## Project layout

```text
mediatree/
├── rust/
│   ├── services/     # startup and supervision, gateway, database writer, plugin runner
│   ├── modules/      # features: scan, metadata, playback, subtitles, backup, updates and more
│   ├── crates/       # shared libraries
│   └── plugins/      # built-in scraper plugins, the interface and an example
├── frontend/         # React 18 + TypeScript + Vite
├── contracts/        # API definitions
├── docs/             # repository documents
└── docs-site/        # this site
```

The backend is several processes in one container. Read the [architecture map](https://github.com/ZASENJC/mediatree/blob/main/docs/ARCHITECTURE.md) before you change code. Each module also has its own README.

## Run it locally

Build and start the backend:

```bash
docker build -f Dockerfile.rust -t mediatree:local .
docker run --rm --name mediatree-dev -p 80:80 \
  -v "$PWD/data:/app/data" \
  -v /path/to/your/media:/media/movies:ro \
  mediatree:local
```

Then start the frontend. The page reloads when you change frontend code:

```bash
cd frontend
npm ci --legacy-peer-deps
npm run dev
```

Open `http://localhost:5173`. Requests to `/api` go to `localhost:80`.

## Checks

```bash
# Backend
cd rust
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace --no-fail-fast
cargo xtask check-all
```

```bash
# Frontend
cd frontend
npm run typecheck && npm test && npm run theme:test && npm run build
```

The built-in scraper plugins have separate tests. See `CONTRIBUTING.md`.

## Add an API endpoint

1. Register the path, the module that owns it and whether it needs a sign-in in `contracts/routes-native.yaml`.
2. Implement it in `rust/modules/<module>/` and add tests.
3. Add the client method in `frontend/sdk/api/`.

Modules can only read the database. They write through commands to `storaged`. The gateway checks sign-ins, so modules do not.

## Change this site

```bash
cd docs-site
npm ci
npm run dev
```

Run `npm run build` before you commit. It checks the links. Chinese is the main version. Update English and Japanese together with it.
