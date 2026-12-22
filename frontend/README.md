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
  features/*/           # @mediatree/feature-*  —— 8 个页面 + 播放器
  extensions/*/         # @mediatree/extension-* —— ass / vr
  legacy/               # @mediatree/legacy —— 10 个已确认无引用的死文件（待独立清理）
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

F1 的实测结果是**11 个产物文件的 sha256 与重组前完全相同**（连内容哈希文件名都一致），
见 `docs/rust-refactor/lanes/F/F1.md`。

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
npm run test:scrapers
npm run android:sync # build + cap sync android（需要 frontend/android 平台目录，见下）
npm run android:build
```

## `theme:test` 与源文件路径

`test/theme.test.ts` 与 `features/folder/folderTitle.test.ts` 会 `readFileSync` 读源文件
做正则断言。**全部 61 处路径都集中在 `test/sourcePaths.ts` 的 `SRC` 常量表里**，
以后再搬目录只需改这一张表。

路径以 `frontend/` 为基准，`scripts/run-theme-tests.mjs` 会 `chdir` 到包根，
所以从仓库根或 `frontend/` 里运行 `npm run theme:test` 结果一致。

## 关于 `frontend/android/`

`cap sync android` 要求 `frontend/android/` 平台目录存在。该目录**不在版本库里**，
基线 commit `7975fff` 上同样没有，因此在新克隆的工作区里 `npm run android:sync`
会在 `build` 成功之后报 `android platform has not been added yet`。
需要时先执行一次：

```bash
npx cap add android
```

之后 `npm run android:sync` 即可正常同步（F1 已在加入平台后实测通过）。
