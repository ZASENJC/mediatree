# 开发指南

想接入新的资料网站，看[刮削器插件开发指南](/development/scraper-plugin-guide)。想改外观，看[主题开发指南](/development/theme-development)。这两件事都不用改 MediaTree 本身。

要修改 MediaTree，从这一页开始。环境要求、完整的检查命令和提交约定以仓库里的 [CONTRIBUTING.md](https://github.com/ZASENJC/mediatree/blob/main/CONTRIBUTING.md) 为准。

## 项目结构

```text
mediatree/
├── rust/
│   ├── services/     # 启动与监管、网关、数据库写入、插件运行
│   ├── modules/      # 业务模块：扫描、刮削、播放、字幕、备份、更新等
│   ├── crates/       # 共享库
│   └── plugins/      # 内置刮削器插件、接口定义和示例
├── frontend/         # React 18 + TypeScript + Vite
├── contracts/        # 接口定义
├── docs/             # 仓库文档
└── docs-site/        # 本文档站
```

后端由多个进程组成，跑在同一个容器里。改代码前先看[架构地图](https://github.com/ZASENJC/mediatree/blob/main/docs/ARCHITECTURE.md)，每个模块的目录里也有自己的 README。

## 在本机运行

先构建并启动后端：

```bash
docker build -f Dockerfile.rust -t mediatree:local .
docker run --rm --name mediatree-dev -p 80:80 \
  -v "$PWD/data:/app/data" \
  -v /path/to/your/media:/media/movies:ro \
  mediatree:local
```

再启动前端。修改前端代码后，页面会自动刷新：

```bash
cd frontend
npm ci --legacy-peer-deps
npm run dev
```

打开 `http://localhost:5173`。`/api` 会转发到 `localhost:80`。

## 检查

```bash
# 后端
cd rust
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace --no-fail-fast
cargo xtask check-all
```

```bash
# 前端
cd frontend
npm run typecheck && npm test && npm run theme:test && npm run build
```

内置刮削器插件要单独测试，命令见 `CONTRIBUTING.md`。

## 添加一个接口

1. 在 `contracts/routes-native.yaml` 登记路径、所属模块和是否需要登录。
2. 在 `rust/modules/<模块>/` 实现，并补上测试。
3. 在 `frontend/sdk/api/` 添加调用方法。

模块只能读数据库，写入要通过 `storaged` 的命令。是否需要登录由网关统一判断，模块不用自己检查。

## 修改文档站

```bash
cd docs-site
npm ci
npm run dev
```

提交前用 `npm run build` 检查链接。中文是主版本，改完后请同步英文和日文。
