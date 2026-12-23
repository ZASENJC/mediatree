# MediaTree 前端（npm workspaces）

> 目录沿用 F1 的 npm workspaces 布局。F2 提供 [SDK](sdk/README.md)，F3 引入[应用壳](shell/README.md)，F4a 迁移了首页和浏览页。下文的构建对照数据取自 F1。

## 布局

```
frontend/
  package.json          # npm workspaces 根；所有第三方依赖都在这里（见「为什么依赖不分散」）
  package-lock.json
  index.html            # Vite 入口，script 指向 /shell/main.tsx
  vite.config.ts  tailwind.config.js  postcss.config.js  tsconfig.json
  shell/                # @mediatree/shell —— 应用壳
  sdk/                  # @mediatree/sdk    —— 跨功能包共享层（类型定义归契约负责人）
  components/           # @mediatree/components —— 跨功能包共享 UI
  features/*/           # @mediatree/feature-*  —— 9 个页面 + 播放器
  extensions/*/         # @mediatree/extension-* —— ass / vr
  e2e/                  # Playwright 端到端测试，见下
  test/                 # theme:test 的入口与源文件路径常量表
  types/                # libass-wasm 环境声明
  public/               # 原样保留：fonts/、login-logo.png、site-logo.png
  dist/                 # 构建产物（gitignored）
```

## 对外产物布局（硬约束，05-data-compat.md §7）

`npm run build` 的输出**必须保持**：

```
dist/index.html
dist/assets/*
dist/fonts/*          # 来自 public/fonts
dist/login-logo.png   # 来自 public/
dist/site-logo.png
dist/modules/*        # 计划由 F8 输出，当前内置功能随 Vite 构建打包
```

页面按需加载：入口只含应用壳，每个页面、`marked`、字幕（libass）和 VR（three）各自分包。

## 错误提示

`sdk/api/errors.ts` 是唯一的一处。捕获到的错误一律用 `errorText(error, '页面自己的说法')` 显示：
服务端给了 `detail` / `error` 就用它，断网、429、502–504 有统一说法，都没有时才用第二个参数。
不要在页面里读 `error.message`，也不要写死“失败”。新接口在旧后端上返回 404 / 401 / 405，用 `isUnsupported()` 判断并隐藏入口。

## 为什么依赖全部留在根 `package.json`

`Dockerfile` 的构建顺序是：

```dockerfile
COPY frontend/package.json frontend/package-lock.json ./
RUN npm ci --legacy-peer-deps
COPY frontend/ ./
RUN npm run build
```

`npm ci` 发生在**源码 COPY 之前**，此时各 workspace 子目录还不存在。已实测：
`npm ci` 不会报错，但**子包 `package.json` 里声明的依赖会被静默跳过**（只有根
`package.json` 的依赖被安装）。如果某个子包独占一个依赖（例如 `three`、`artplayer`），
它在 Docker 构建里就会缺失，而本地因为目录齐全不会复现——这是最难查的一类故障。

因此本仓库的约定是：

- **第三方依赖只写在根 `package.json`。** 各成员 `package.json` 只有 `name` / `version` /
  `private` / `type`，不含 `dependencies` / `devDependencies`。
- **成员之间用相对路径互相 import**（`../../sdk/api`），不通过包名解析。这样不依赖
  `node_modules/@mediatree/*` 软链，Docker 顺序下也能工作。
- 如果将来确实需要给某个成员单独装依赖，必须同时调整 `Dockerfile` 的 COPY 顺序
  （先 COPY 全部 `package.json`，再 `npm ci`），属于 G 车道的改动。

## 常用命令

```bash
npm run dev          # Vite dev server :5173，/api 代理到 localhost:80
npm run build        # tsc -b && vite build → dist/
npm run typecheck    # tsc --noEmit -p tsconfig.json
npm run theme:test   # 源码文本断言测试（当前 50/50）
npm test             # Vitest 单元测试
npm run test:scrapers
npm run e2e          # Playwright 端到端测试
npm run android:sync # build + cap sync android（需要 frontend/android 平台目录，见下）
npm run android:build
```

## `theme:test` 与源文件路径

`test/theme.test.ts` 与 `features/folder/folderTitle.test.ts` 会 `readFileSync` 读源文件
做正则断言。**全部 61 处路径都集中在 `test/sourcePaths.ts` 的 `SRC` 常量表里**，
以后再搬目录只需改这一张表。

路径以 `frontend/` 为基准，`scripts/run-theme-tests.mjs` 会 `chdir` 到包根，
所以从仓库根或 `frontend/` 里运行 `npm run theme:test` 结果一致。

## 端到端测试

`e2e/` 用系统的 Chromium 跑，不下载浏览器。后端要是**全新的数据目录**（第一条用例会创建管理员），
媒体用 `fixtures/media` 的副本。

```bash
npm run build                                   # 后端启动时读取 dist/index.html，先构建
E2E_PYTHON=/path/to/venv/bin/python sh e2e/serve-python.sh &   # 冻结的 Python 后端，127.0.0.1:39100
E2E_BASE_URL=http://127.0.0.1:39100 npm run e2e
```

换成 Rust 后端时用 `serve-rust.sh`，`E2E_APP` 是 `scripts/build-rust-app.sh` 组装的目录（debug 构建用
`xtask bundle` 组装也行）。页面取仓库当前的 `dist`，改了前端只需重新构建并重启，不用重新组装；
刮削使用 `fixtures/upstream` 的录制，更新使用 `e2e/releaseRecordings.mjs` 里虚构的发布，后端和浏览器都不访问外网。
用例不要点“完整镜像更新”：开发机上有 Docker 时会真的执行。转码和字幕需要 `ffmpeg`、`ffprobe` 在 `PATH` 里。

```bash
E2E_APP=/path/to/app sh e2e/serve-rust.sh &
E2E_BASE_URL=http://127.0.0.1:39100 npm run e2e
```

依赖某个模块的用例带标签（如 `@backup`）。模块还没合入时用 `npm run e2e -- --grep-invert @backup` 暂时排除，
合入后照常全跑，不要写成 `test.skip`。
`@replay` 的用例要回放录制的上游响应，只有 `serve-rust.sh` 支持，对着 Python 后端跑时排除它。

`E2E_BASE_URL` 必须写明，没设就报错：本机可能同时有别人的测试后端，不能猜端口。
`E2E_CHROMIUM` 可指定浏览器路径，默认 `/usr/bin/chromium`。

## 关于 `frontend/android/`

`cap sync android` 要求 `frontend/android/` 平台目录存在。该目录**不在版本库里**，
基线 commit `7975fff` 上同样没有，因此在新克隆的工作区里 `npm run android:sync`
会在 `build` 成功之后报 `android platform has not been added yet`。
需要时先执行一次：

```bash
npx cap add android
```

之后 `npm run android:sync` 即可正常同步（F1 已在加入平台后实测通过）。
