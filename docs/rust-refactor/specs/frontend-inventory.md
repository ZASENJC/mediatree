# Spec B11 · 前端清单（frontend inventory）

- 规格探索者：B11 agent（`rr/B-B11-frontend-inventory`）
- 基线 commit：`7975fff6be395f3505728a189ac67b1c86ff1b74`（本文所有 `file:line` 均以该 commit 为准；行号相对于仓库根，前端源码前缀 `frontend/src/`）
- 对应实现卡：F1（workspaces 重组）、F2（SDK）、F6（播放器功能包）、F7（测试迁移）
- 金标：本卡按 [07-workstreams.md](../07-workstreams.md) B11 行规定，金标形式即本文件本身，不含 `tools/golden/` 脚本
- 状态：草稿（待评审）
- 只读声明：本卡未修改 `frontend/**` 与 `backend/**` 下任何文件。`git status --short` 在写作前后均为空（除本文件与 `lanes/B/B11.md`）。

---

## 0. 结论摘要（给 F1 / F2 / F6 / F7 的直接输入）

| 结论 | 数值 | 证据 |
|---|---|---|
| 源文件总数 | 66 个 `.ts` / `.tsx` | §7 |
| 源文件总行数 | 13,991 行 | §7 |
| 生产代码可达文件（从 `main.tsx` 走 import 图） | 52 / 62（10 个不可达 = 死文件） | §8 |
| localStorage 键 | **11 个**（9 个固定的 + 2 个前缀族） | §3 |
| sessionStorage 键 | **1 个前缀族**（`scroll_<pathname><search>`，无限多个实例） | §3 |
| 进程内单例 / 模块级可变状态 | **14 处**（S1–S14）：**11 处**必须由壳持有或经 `ctx` 暴露（S1–S8、S11、S13、S14），**3 处**可留在功能包 / extension 内（S9、S10、S12） | §2 |
| 定时器创建点 | **50 处**（`setTimeout` 30 / `setInterval` 4 / `requestAnimationFrame` 16）；其中 **13 处无 `clear*`/`cancel*`**，**7 处会真正出问题** | §4 |
| 事件监听创建点 | **34 处**；**全部有对应 remove**，无一泄漏 | §4 |
| 播放器资源 | ArtPlayer 实例 1 处创建 / 1 处销毁；`<video>` 由 ArtPlayer 内部创建，前端源码**没有** `<video>` 字面量；WebGL 1 处（three.js VR）；Web Worker 1 处（libass）；Web Audio **0 处** | §5 |
| `theme.test.ts` 硬编码路径 | **60 处 `readFileSync`，覆盖 14 个不同文件路径，分布在 31/44 个测试里**；另加 `folderTitle.test.ts` 的 1 处，共 **61** 处 | §6 |
| `theme.test.ts` 中"路径型断言" | 93% 的断言（932 / 999）位于依赖源文件路径的测试中 | §6.3 |
| CLAUDE.md 死文件清单 | 11 个中 **10 个确实无 importer**，**1 个（`constants/sortOptions.ts`）实际有 3 个 importer** | §8 |

---

## 1. 页面与组件依赖矩阵

### 1.1 目录与规模

| 目录 | 文件数 | 说明 |
|---|---|---|
| `frontend/src/`（根） | 14 | 入口、根组件、全局服务 |
| `api/` | 5 | API 客户端分层 |
| `components/` | 18 | 共享组件（其中 7 个是死文件，见 §8） |
| `constants/` | 1 | 排序选项 |
| `hooks/` | 2 | 1 个活（`useMediaGridMotion`）、1 个死（`useSearch`） |
| `pages/*`（8 个目录） | 18 | 8 个页面 + 8 个 `index.ts` 一行再导出 + `folder/FolderPage` 的 `folderTitle.tsx` 与 `folderTitle.test.ts` |
| `player/` | 5 | 播放器侧逻辑 |
| `types/` | 1 | libass-wasm 环境声明 |
| `utils/` | 2 | **两个都是死文件** |

8 个页面目录各有一个只有 1 行的 `index.ts`：
```
frontend/src/pages/home/index.ts:1       export { default } from './Home'
frontend/src/pages/browse/index.ts:1     export { default } from './Browse'
frontend/src/pages/folder/index.ts:1     export { default } from './FolderPage'
frontend/src/pages/detail/index.ts:1     export { default } from './Detail'
frontend/src/pages/favorites/index.ts:1  export { default } from './Favorites'
frontend/src/pages/settings/index.ts:1   export { default } from './Settings'
frontend/src/pages/login/index.ts:1      export { default } from './Login'
frontend/src/pages/setup/index.ts:1      export { default } from './SetupWizard'
```

### 1.2 路由表与页面级组件

路由全部集中在 `App.tsx`，且**全部是静态 import**（K-04 的直接证据）：

```
frontend/src/App.tsx:10-17   静态 import 8 个页面
frontend/src/App.tsx:569-571 未登录分支：<Route path="*" element={<Login/>}/>
frontend/src/App.tsx:581-584 首次设置分支：<Route path="/login"|"*" element={<Login/>}/>
frontend/src/App.tsx:799-804 主分支：
    /              -> <Home />
    /browse        -> <Browse />
    /folder        -> <FolderPage />
    /detail/:id    -> <Detail />
    /favorites     -> <Favorites />
    /settings      -> <Home />      ← 注意：/settings 渲染的是 Home，Settings 是叠加的抽屉
```

`/settings` 的抽屉模式：`App.tsx:804` 把 `/settings` 路由指向 `<Home />`，真正的设置面板由 `App.tsx:806-808` 的 `{settingsDrawerOpen && <Settings open onClose={...}/>}` 以浮层形式渲染，`mainRouteLocation`（`App.tsx:98-106`）负责还原抽屉背后应该显示的页面。**F1/F4 拆分设置面板时必须保留这个"抽屉背后仍是上一个页面"的语义**，否则会丢失背景滚动位置恢复（`App.tsx:233-272`）。

`App.tsx` 内还内联了 3 个组件（这就是 `components/ScanToast.tsx` 等成为死文件的原因）：
```
frontend/src/App.tsx:854  function ScanToast(...)      ← 取代 components/ScanToast.tsx
frontend/src/App.tsx:880  function LibraryModal(...)   ← 取代 components/LibraryModal.tsx
frontend/src/App.tsx:930  function PasswordModal(...)  ← 取代 components/PasswordModal.tsx
```

### 1.3 import 依赖矩阵（importer 数降序）

| 模块 | importers | importer 列表（`frontend/src/` 相对路径） |
|---|---|---|
| `api.ts` | 23 | App.tsx、components/{EditModal,JavdbPanel✝,LibraryModal✝,ManualScrapeModal✝,MovieCard,MovieInfoPanel✝,PasswordModal✝,VideoPlayer,movieCardCover}.ts*、hooks/useSearch✝.ts、movieTitle.ts、pages/{browse,detail,favorites,folder,home,login,settings,setup}、player/{EpisodeMenu,subtitles}.ts、scrapers.ts |
| `store.ts` | 6 | App.tsx、components/VideoPlayer.tsx、pages/{browse,folder,home,settings} |
| `toast.ts` | 5 | App.tsx、components/{ManualScrapeModal✝,MovieCard}、pages/{folder,home} |
| `scroll.ts` | 5 | components/MovieCard.tsx、pages/{browse,favorites,folder,home} |
| `cache.ts` | 5 | api/client.ts、components/MovieCard.tsx、pages/{browse,folder,home} |
| `theater.tsx` | 4 | App.tsx、components/VideoPlayer.tsx、main.tsx、pages/detail/Detail.tsx |
| `scrapers.ts` | 4 | components/ManualScrapeModal✝、components/MovieCard.tsx、pages/{home,settings} |
| `components/SortDropdown.tsx` | 4 | pages/{browse,favorites,folder,home} |
| `api/session.ts` | 4 | api.ts、api/{client,endpoints,mediaUrls}.ts |
| `theme.ts` | 3 | main.tsx、pages/settings/Settings.tsx、theme.test.ts |
| `taskProgress.ts` | 3 | App.tsx、components/MovieCard.tsx、pages/home/Home.tsx |
| `constants/sortOptions.ts` | 3 | pages/{browse,favorites,folder} |
| `components/WatchedBadge.tsx` | 3 | components/MovieCard.tsx、pages/{browse,favorites} |
| `api/client.ts` | 3 | api.ts、api/{endpoints,mediaUrls}.ts |
| `components/{EditModal,CoverPickerModal,ContextMenu}.tsx` | 2 each | components/MovieCard.tsx、pages/home/Home.tsx |
| `movieTitle.ts` | 2 | components/MovieCard.tsx、pages/detail/Detail.tsx |
| `components/movieCardCover.ts` | 2 | components/MovieCard.tsx、theme.test.ts |
| `player/useAmbientColor.ts` | 2 | components/VideoPlayer.tsx、theme.test.ts |
| `pages/folder/folderTitle.tsx` | 2 | pages/folder/FolderPage.tsx、pages/folder/folderTitle.test.ts |
| `components/{MovieCard,Lightbox,VideoPlayer,VRVideoLayer,artplayerPluginAss}.tsx/ts` | 1 each | MovieCard←FolderPage；Lightbox←Detail；VideoPlayer←Detail；VRVideoLayer←VideoPlayer；artplayerPluginAss←VideoPlayer |
| `player/{EpisodeMenu,gesture,subtitles,usePlaybackTitle}` | 1 each | 全部 ← components/VideoPlayer.tsx |
| `hooks/useMediaGridMotion.ts` | 1 | App.tsx |
| `api/endpoints.ts` | 1 | api.ts |

✝ = 死文件（见 §8），其 importer 计数不计入活依赖。

**关键结构事实**：
1. `api.ts` 是**唯一**允许被页面引用的 API 入口，`api/endpoints.ts` 只被 `api.ts` 引用（`frontend/src/api.ts:1`）。CLAUDE.md 中"不要从页面直接 import `api/endpoints`"的约束在实际代码里**成立且无违规**（`grep -rn "api/endpoints"` 只有 `api.ts:1` 一处）。
2. 8 个页面之间**零相互 import**，页面只依赖 `api`/`store`/`scroll`/`toast`/`taskProgress`/`cache` 和共享组件。这对 F4 逐页拆分为功能包非常有利：唯一跨页耦合是 `App.tsx` 的路由与顶栏状态。
3. 播放器子系统是一个闭合簇：`Detail.tsx` → `VideoPlayer.tsx` → {`artplayerPluginAss`, `VRVideoLayer`, `player/*`, `theater`, `store`}。F6 只需要把这 8 个文件迁进 `features/player` + 2 个 extension，不需要动其它页面。
4. `components/MovieCard.tsx` 只被 `pages/folder/FolderPage.tsx:8` 引用（1 个 importer），**首页网格没有复用 MovieCard**（`pages/home/Home.tsx` 自己写卡片），这是 `theme.test.ts` 里大量"home poster card"与"media card"两套断言并存的原因。拆分功能包时 `MovieCard` 应归 `features/folder`，不要误放进共享层。

### 1.4 共享层候选（F1 应放进 `frontend/sdk` 或 `shell` 的）

按"被 >=3 个活页面/组件引用"统计，共享层 = `api.ts` + `api/*`、`store.ts`、`scroll.ts`、`toast.ts`、`taskProgress.ts`、`cache.ts`、`theater.tsx`、`scrapers.ts`、`movieTitle.ts`、`theme.ts`、`components/SortDropdown.tsx`、`components/WatchedBadge.tsx`、`constants/sortOptions.ts`。

这 14 项分成两半：

- **进 SDK / 壳（对应 `FeatureContext` 成员，见 2.3）**：`api.ts` + `api/*` -> `ctx.api` / `ctx.session` / `ctx.media`；`store.ts` -> `ctx.storage`；`toast.ts` -> `ctx.ui.toast`；`taskProgress.ts` -> `ctx.ui.taskProgress`；`cache.ts` -> `ctx.api` 内建；`theme.ts` -> `ctx.theme`。
- **可留作共享 chunk（纯 UI / 纯函数，不必进 SDK）**：`scroll.ts`、`theater.tsx`、`scrapers.ts`、`movieTitle.ts`、`components/SortDropdown.tsx`、`components/WatchedBadge.tsx`、`constants/sortOptions.ts`。这 7 个没有跨服务器的可变状态，功能包直接 import 也不会破坏隔离。

---

## 2. 进程内单例清单

### 2.1 真正的模块级可变状态（必须进入 `ctx` 或显式销毁）

| # | 位置 | 内容 | 生命周期问题 | 新架构落点（`03-contracts.md` §9） |
|---|---|---|---|---|
| S1 | `frontend/src/api/session.ts:6-8` | `memoryToken` / `memoryActiveLibrary` / `memoryServerUrl` 三个模块级 `let` | 跨功能包共享；无 per-server 隔离；`getToken()` 在 `localStorage` 抛错时回退到它 | `ctx.session.token()` / `ctx.session.activeLibrary()` / `ctx.session.serverUrl()`；模块级变量由壳持有，功能包只读 + `onChange` |
| S2 | `frontend/src/api/session.ts:9` | `const resetHandlers = new Set<() => void>()` | 只增不减（`registerSessionResetHandler` 返回 unsubscribe，但 `api/mediaUrls.ts:106` 的注册**永不注销**） | `ctx.session.onChange(cb)` 返回 `Unsubscribe`，由壳在 `dispose` 时统一摘掉 |
| S3 | `frontend/src/api/mediaUrls.ts:6-8` | `memoryMediaToken` / `memoryMediaTokenExpiresAt` / `mediaTokenPromise`（single-flight） | 同上；`mediaTokenPromise` 是全局去重，跨功能包共享同一个 pending promise | `ctx.media.ensureToken(force?)`；`mediaTokenPromise` 的 single-flight 语义必须保留（同 key 请求合并，见 §9 API 缓存规则） |
| S4 | `frontend/src/cache.ts:1` | `const apiCache = new Map<string,{data,timestamp}>()`，TTL 120 秒（`cache.ts:2`） | **K-05 本体**：缓存键只有调用方拼的字符串，不含 serverUrl / token / activeLibrary / featureId | `ctx.api` 内置的按作用域隔离缓存；键格式 `serverUrl｜sha256(token)[:8]｜activeLibrary｜featureId｜contractVersion｜url`（`03-contracts.md:319`） |
| S5 | `frontend/src/toast.ts:6` | `const listeners = new Set<ToastListener>()` | 模块级订阅表；`showToast` 是全局单例广播 | `ctx.ui.toast(msg)` |
| S6 | `frontend/src/taskProgress.ts:11` | `const listeners = new Set<TaskProgressListener>()` | 同上；`showTaskProgress` / `hideTaskProgress` 是全局单例 | `ctx.ui.taskProgress` |
| S7 | `frontend/src/theme.ts:137` | `let appliedTokenNames = new Set<string>()` | 记住上次应用过哪些 CSS 变量名，用于切换主题时精确 `removeProperty` | `ctx.theme.onChange(cb)` + 壳持有的主题状态；`appliedTokenNames` 应随主题服务一起搬进壳 |
| S8 | `frontend/src/components/ContextMenu.tsx:16` | `let activeOnClose: (() => void) \| null = null`（**"单例右键菜单"**） | 新菜单挂载时主动关掉上一个（`ContextMenu.tsx:65-67`）。多实例并存时行为是"后挂载的赢"，跨功能包也无隔离 | 壳级 UI 单例：`ctx.ui.openModal(spec): ModalHandle`，或明确保留为壳内一个模块级变量并加 `// allow-global` 说明 |
| S9 | `frontend/src/components/artplayerPluginAss.ts:22-23` | `_cachedObjectWorkerUrl` / `_workerLoadPromise` | **Worker URL 故意永不 revoke**（`artplayerPluginAss.ts:67` 注释 "Worker URL is cached globally, do not revoke"）；`URL.createObjectURL` 产生一个进程级 blob | `extension-ass` 模块级缓存，但**必须在 `dispose()` 时 revoke 并把两个变量置空**，否则 F7 的卸载检查（`04-hot-swap.md:105`）里的 Worker/URL 计数归不了零 |
| S10 | `frontend/src/components/VRVideoLayer.tsx:11-12` | `_threeCache` / `_threeLoadPromise` | three.js 模块对象与动态 import 的 single-flight | `extension-vr` 模块级缓存，`capabilities()` 里声明；`dispose()` 时置空引用（模块对象本身由浏览器 ESM 缓存持有，无法真正卸载，见 `04-hot-swap.md:102`） |
| S11 | `frontend/src/index.css` + `index.html` 的 `#ambient-root` | `frontend/index.html:10` 注入一个 `position:fixed` 的全局容器；`VideoPlayer.tsx:237` 写 `--ambient-r/g/b`，`VideoPlayer.tsx:1305` 用它做 `createPortal` 目标 | DOM 单例，跨功能包共享；播放器卸载时只 `removeProperty`（`VideoPlayer.tsx:243-247`），容器本身留在 DOM | 壳级容器：`ctx.ui` 提供 portal 根节点，或播放器功能包自带容器并随 `dispose()` 移除 |
| S12 | `frontend/src/components/VideoPlayer.tsx:48-52` | **对 Artplayer 类本身做静态赋值**：`PLAYBACK_RATE`、`SEEK_STEP`、`FAST_FORWARD_VALUE`、`CONTROL_HIDE_TIME`、`REMOVE_SRC_WHEN_DESTROY` | 这是跨实例、跨功能包的全局配置，且**在模块求值时执行**（import 即有副作用） | 播放锁定与配置应属于 `features/player` 的模块初始化；`REMOVE_SRC_WHEN_DESTROY=true` 是卸载检查的前提，必须保留 |
| S13 | `frontend/src/player/usePlaybackTitle.ts:4` | `SITE_TITLE = 'MediaTree'`（配合 `document.title` 的三个写入点 `:31,36,41`） | `document.title` 是全局单例；`documentTitleBeforePlaybackRef` 是每实例 ref，卸载时恢复（`VideoPlayer.tsx:1117`） | `ctx.ui` 或壳提供的 `documentTitle` API；至少要让壳知道"当前是否有功能包占用了标题" |
| S14 | `frontend/src/hooks/useMediaGridMotion.ts:113-208` | 挂在 `App.tsx:64` 的全局动画驱动：`MutationObserver` 观察整个 `document.body`（`:197`）、`ResizeObserver` 观察所有 `.media-grid`、改 `__mediaGridAnimationCount` 自定义 DOM 属性（`:103-105`） | **全局 DOM 观察者**；它扫的是 `document.querySelectorAll('.media-grid...')`（`:131`），意味着任何功能包只要用 `.media-grid` class 就会被它接管 | 必须留在壳（它是跨页面的布局动画基础设施），并在 `dispose()` 时 `disconnect()` 两个 observer |

### 2.2 纯常量 / 不可变单例（无需迁移，仅登记）

`frontend/src/theme.ts:135-136`（`BUILTIN_THEME_NAMES`、`builtInTokenNames`）、`theme.ts:184`（`ALLOWED_THEME_CAPABILITY_SET`）、`components/VideoPlayer.tsx:45-46`（`AUTO_TRANSCODE_AUDIO`、`BROWSER_UNSUPPORTED_AUDIO`）、`scrapers.ts:3-11`（`FALLBACK_SCRAPER_OPTIONS`）、`constants/sortOptions.ts:6-24`（三个排序数组）、`pages/home/Home.tsx:46`（内联的 `sortOptions`）。这些是只读的，不构成全局可变状态。

### 2.3 与 `FeatureContext` 的映射汇总

| 现状 | `FeatureContext` 成员 |
|---|---|
| S1 + S2（session） | `session: { token, activeLibrary, serverUrl, onChange }` |
| S3（media token） | `media: { resolve, ensureToken, downloadUrl }` |
| S4（apiCache） | `api: ApiClient`（作用域隔离 + single-flight） |
| S5 / S6（toast、taskProgress） | `ui: { toast, confirm, openModal, taskProgress }` |
| S7（主题） | `theme: { tokens, onChange }` |
| S8（ContextMenu 单例） | `ui.openModal` |
| S9 / S10（Worker、three） | `lifetime.onDispose` + `extension-ass` / `extension-vr` 的 `dispose()` |
| S11（`#ambient-root`） | 壳提供 portal 容器 |
| S12 / S13（Artplayer 静态配置、`document.title`） | `host.capabilities()` + `ctx.ui`；标题占用需壳仲裁 |
| S14（grid motion） | 壳内部，不下发给功能包 |
| §3 全部存储键 | `storage: ScopedStorage`（自动加 `mediatree:<featureId>:` 前缀） |
| §4 全部定时器与监听 | `lifetime: { signal, setTimeout, setInterval, addEventListener, onDispose }` |

**注意一处契约缺口**：`FeatureContext` 目前**没有**"路由状态 / `location.state` 传递"的成员，但现有代码重度依赖它做页面切换动画（`pages/home/Home.tsx:170-173` 读 `location.state.homeReturnTransition`，`pages/folder/FolderPage.tsx` 读 `folderTransition`，`App.tsx:98-106` 读 `settingsBackgroundLocation`）。`ctx.navigate(to, opts?: { state })` 支持写入，但**没有对应的读取 API**。建议在 `ccr/` 提交 CCR 给 `FeatureContext` 补 `location: { pathname, search, state }`，否则 F4 拆分后会丢掉首页↔文件夹的入场动画。这一点列为对 F2 的**阻塞级建议**，但本卡不做契约改动。

---

## 3. 全部 localStorage / sessionStorage 键

### 3.1 我用的方法（可复现）

直接 `grep "localStorage.getItem('...')"` 会漏掉两类写法，本卡用三步交叉核对：

1. **常量定义扫描**：`grep -rn "^const .*KEY\|^const .*_KEY\|^const .*PREFIX\|^const KEY"` → 找到 `SERVER_URL_KEY`、`MEDIA_TOKEN_KEY`、`ACTIVE_THEME_KEY`、`CUSTOM_THEMES_KEY`、`KEY`、`UI_PREFS_KEY`、`POS_KEY`。
2. **存储 API 全量扫描**：`grep -rn "localStorage\|sessionStorage"` → 28 处命中，逐条判断是直接字面量还是常量/模板。
3. **前缀族补扫**：`grep -rn "mediatree_"` → 找出所有以 `mediatree_` 开头的字符串字面量（含模板字符串里的前缀），确认没有"拼接出来但常量不可见"的键。

同时确认**没有**其它浏览器存储面：`grep -rn "document.cookie\|indexedDB\|navigator.storage\|caches\."` → **0 命中**。

### 3.2 完整键清单

#### localStorage（9 个固定键 + 2 个前缀族）

| # | 键 | 值格式 | 写入点 | 读取点 | 清理点 | 备注 |
|---|---|---|---|---|---|---|
| L1 | `mediatree_token` | 原始字符串（登录返回的 Bearer token，无 JSON 包装） | `frontend/src/api/session.ts:71` | `session.ts:59`、`pages/settings/Settings.tsx:1014`（备份上传手拼 Authorization 头） | `session.ts:72`（`setToken('')` 时） | **直接字面量**，未用常量。§5 已登记，需补文档时值格式为"裸字符串" |
| L2 | `mediatree_library` | 原始字符串（媒体库路径，例如 `/media/anime`） | `frontend/src/api/session.ts:88` | `session.ts:78` | `session.ts:93`（`clearActiveLibrary`）、`cache.ts:31-34`（`clearAllStoreData`，**该函数无调用方**，见 §8 备注） | 直接字面量 |
| L3 | `mediatree_server_url` | 原始字符串，已被 `normalizeServerUrl()` 规范化：补 `http://` 前缀、去尾部 `/`（`session.ts:24-29`） | `frontend/src/api/session.ts:46` | `session.ts:33` | `session.ts:47`（规范化后为空时） | 常量 `SERVER_URL_KEY` 定义在 `session.ts:4` |
| L4 | `mediatree_media_token` | **JSON**：`{"token":string,"expires_at":number,"api_base":string}`（`api_base` 是写入时的 `getApiBase()`，用于丢弃跨服务器/跨端点的旧 token） | `frontend/src/api/mediaUrls.ts:36` | `mediaUrls.ts:17-19` | `mediaUrls.ts:21`（结构不合法 / `api_base` 不匹配 / 临期）、`mediaUrls.ts:44`（session 重置回调） | 常量 `MEDIA_TOKEN_KEY` 定义在 `mediaUrls.ts:4`。有效期判断留 60 秒余量（`mediaUrls.ts:11`） |
| L5 | `mediatree_active_theme` | 原始字符串（主题 `name`，必须匹配 `/^[a-z0-9][a-z0-9_-]{1,48}$/`，否则回落到 `mediatree-dark`） | `frontend/src/theme.ts:477` | `theme.ts:432` | 无 | 常量 `ACTIVE_THEME_KEY` 定义在 `theme.ts:1` |
| L6 | `mediatree_custom_themes` | **JSON 数组**，元素是 `ThemePackage`（`theme.ts:12-24`）；保存前会经 `normalizeThemePackage()` 再序列化，且 `builtin` 字段被抹掉（`theme.ts:386-392`） | `frontend/src/theme.ts:391` | `theme.ts:377` | 无（删除单个主题只重写数组） | 常量 `CUSTOM_THEMES_KEY` 定义在 `theme.ts:2`。单主题 CSS 上限 60 KiB（`theme.ts:6`），导入文件上限 128 KiB（`theme.ts:5`） |
| L7 | `mediatree_excluded` | **JSON 数组**，字符串元素（被排除的 `folder_levels` 前缀） | `frontend/src/store.ts:24` | `store.ts:15` | 无 | 常量 `KEY` 定义在 `store.ts:1`。两处语义不同：`pages/folder/FolderPage.tsx:193-194` 按 `folder_levels` 的前缀匹配（`levels === ef \|\| levels.startsWith(ef + '/')`）；`pages/home/Home.tsx:236`、`:477` 用 `ex.has(n.path)` 做**精确匹配**（首页排除整个文件夹树节点）。F1 迁移时必须分别保留 |
| L8 | `mediatree_ui_prefs` | **JSON 对象**，字段全部可选（`store.ts:4-11`）：`hideHomeTitleText?:boolean`、`ambientMode?:boolean`、`showSourceName?:boolean`、`updateAvailable?:boolean`、`lastUpdateCheck?:number`、`dismissedUpdateVersion?:string` | `frontend/src/store.ts:38` | `store.ts:29` | 无 | 常量 `UI_PREFS_KEY` 定义在 `store.ts:2`。**注意**：这个键混装了 UI 偏好和"更新提示"状态（`store.ts:42-54`），F1 拆分时应拆成两个键或整包迁到 `mediatree:<featureId>:` 前缀下 |
| L9 | `mediatree_vol` | **JSON** 数字（`JSON.stringify(0..1)`，默认 1） | `frontend/src/components/VideoPlayer.tsx:1084`（`saveJson`，经 `:67`） | `VideoPlayer.tsx:144`（`loadJson('mediatree_vol', 1)`，经 `:63`） | 无 | 键名是**字面量**，通过 `loadJson` / `saveJson` 两个小工具间接使用，没有常量。只在未静音时写（`:1084`）；`loadJson` 用 `JSON.parse`，所以值是 `"0.8"` 这样的 JSON 数字而不是裸字符串 |
| L10 | `mediatree_pos_<movieId>`（前缀族） | 原始字符串，`String(pos)`（浮点秒数）；默认 `'0'` | `frontend/src/components/VideoPlayer.tsx:59`（`savePos`） | `VideoPlayer.tsx:55`（`getSavedPos`） | 无（`savePos(movieId, 0)` 在 `:1079` 播放结束时归零） | 常量 `POS_KEY = 'mediatree_pos_'` 定义在 `VideoPlayer.tsx:39`。每部影片一个键，**无上限**，属于无界缓存 |
| L11 | `mediatree_vr_<movieId>`（前缀族） | 原始字符串，取值是 `VRMode` 联合类型（`VRVideoLayer.tsx:4`）：`off\|360\|180\|sbs360\|tb360\|sbs180\|tb180` | `frontend/src/components/VideoPlayer.tsx:590` | `VideoPlayer.tsx:337` | 无 | 模板字面量，**没有常量**。每部影片一个键，无上限 |

#### sessionStorage（1 个前缀族）

| # | 键 | 值格式 | 写入点 | 读取点 | 清理点 |
|---|---|---|---|---|---|
| S1 | `scroll_<pathname><search>`（前缀族） | 原始字符串，`String(window.scrollY)` | `frontend/src/scroll.ts:7` | `scroll.ts:13` | 无 |

键的拼法：`scroll_${window.location.pathname}${window.location.search}`（`frontend/src/scroll.ts:1-3`）。**注意**：键里带 query string，所以 `?page=1` 和 `?page=2` 是两条独立的记录，且键会随 URL 变化无限增长（无上限、无清理）。

读取方（3 处，都在页面挂载时）：`pages/home/Home.tsx:279`、`pages/favorites/Favorites.tsx:28`、`pages/folder/FolderPage.tsx:205`。

写入方（5 处，都在导航离开前）：`components/MovieCard.tsx:69`、`pages/home/Home.tsx:312`、`pages/home/Home.tsx:341`、`pages/favorites/Favorites.tsx:64`、`pages/browse/Browse.tsx:279`。

**不对称**：`pages/browse/Browse.tsx` 只写不读（`saveScrollPos` 在 `:279`，但组件内无 `restoreScrollPos`），所以从详情页返回浏览页时滚动位置不会恢复；而 `pages/detail/Detail.tsx` **既不写也不读**。这是与 `scroll.ts` 的"保存/恢复"语义不匹配的现状，F1 迁移时应保留行为不变（属 DIFF 候选，见 §10）。

#### 已确认不存在

- `document.cookie`、`indexedDB`、`CacheStorage`（`caches.*`）、`navigator.storage`：全库 **0 命中**。
- `sessionStorage` 除 `scroll.ts` 外无其它使用者。

### 3.3 对 `05-data-compat.md` §5 的补全建议

现有 §5 只列了 4 个键（`mediatree_token`、`mediatree_library`、`mediatree_server_url`、`mediatree_media_token`），并写明"其他键由 F1 全部列出并补充"。按本卡实测，应补 **7 项**：`mediatree_active_theme`、`mediatree_custom_themes`、`mediatree_excluded`、`mediatree_ui_prefs`、`mediatree_vol`、`mediatree_pos_<movieId>`（前缀）、`mediatree_vr_<movieId>`（前缀）；另加 sessionStorage 的 `scroll_<pathname><search>`（前缀）。

**兼容性结论**：切换前后这 11 + 1 个键的**键名和值格式必须逐字节保持不变**；F1/F2 只能新增 `mediatree:<featureId>:` 前缀下的新键，不得重命名或改写上述旧键的格式。特别是 L4 的 JSON 字段名（`token` / `expires_at` / `api_base`）和 L9/L10 的"裸数字/裸字符串"（非 JSON）格式，是最容易在重构中被"顺手规范化"而破坏回退的点。

---

## 4. 定时器与事件监听清单

### 4.1 定时器（50 个创建点：`setTimeout` 30、`setInterval` 4、`requestAnimationFrame` 16）

| 文件 | 创建点 | 类型 | 有清理？ | 清理位置 |
|---|---|---|---|---|
| `App.tsx` | `:191`、`:192`、`:203`、`:211`、`:220` | `requestAnimationFrame` | ✅ | `:197-198`、`:205`、`:212`、`:229` |
| `App.tsx` | `:265`、`:267` | `requestAnimationFrame`（顶部玻璃布局恢复） | ⚠️ **否** | 回调里再排一帧，无 cancel。卸载时最多多跑一帧，可接受但不符合 `04-hot-swap.md:105` 的严格计数 |
| `App.tsx` | `:269` | `setTimeout(restoreScroll, 80)` | ⚠️ **否** | 无 `clearTimeout` |
| `App.tsx` | `:338` | `setInterval(check, 15min)` — 更新检查 | ✅ | `:339`（`return () => clearInterval(t)`） |
| `App.tsx` | `:350` | `setTimeout(..., 300)` — 搜索防抖 | ✅ | `:363` |
| `App.tsx` | `:405` | `setTimeout(..., 4500)` — 扫描 toast 自动隐藏 | ⚠️ **否** | 无 |
| `App.tsx` | `:408` | `setTimeout(poll, 2500)` — 扫描状态轮询（自递归） | ✅ | `:411`（`scanTimerRef`） |
| `components/ContextMenu.tsx` | `:87` | `setTimeout(..., 0)` | ✅ | `:97` |
| `components/MovieCard.tsx` | `:184` | `setTimeout(hideTaskProgress, 3500)` | ⚠️ **否** | 无 |
| `components/VRVideoLayer.tsx` | `:98` | `requestAnimationFrame(render)`（自递归渲染循环） | ✅ | `:151`（`cancelAnimationFrame(raf)`）+ `:149-161` 完整清理 |
| `components/VideoPlayer.tsx` | `:328`、`:333` | `resumeTimerRef` = `setTimeout(5000)` | ✅ | `:319-320`、`:343-344`、`:446`、`:1110` |
| `components/VideoPlayer.tsx` | `:542`、`:545` | `setTimeout(0)` / `setTimeout(450)` — seek OSD | ⚠️ **否** | 无（短命，可接受） |
| `components/VideoPlayer.tsx` | `:609` | `setTimeout(()=>setLinkCopied(false), 2000)` | ⚠️ **否** | 无 |
| `components/VideoPlayer.tsx` | `:1198`、`:1206` | `keyHoldTimer` = `setTimeout(startSpeedHold, 380)` | ✅ | `:1111`、`:1197`、`:1205`、`:1237`、`:1246` |
| `components/VideoPlayer.tsx` | `:1279` | `setTimeout(setTheaterTransition(null), 260)` | ✅ | `:1280` |
| `components/VideoPlayer.tsx` | `:1287` | `setTimeout(dispatch resize, 150)` | ✅ | `:1290` |
| `hooks/useMediaGridMotion.ts` | `:158`、`:168`、`:174` | `requestAnimationFrame`（自递归 resize 跟踪） | ✅ | `:147`、`:201-202` |
| `hooks/useSearch.ts`（死文件） | `:20` | `setTimeout(300)` | ✅ | `:36` |
| `pages/browse/Browse.tsx` | `:151` | `mobileTreeCloseTimer` = `setTimeout` | ✅ | `:141`、`:160`、卸载 effect `:158-162` |
| `pages/browse/Browse.tsx` | `:170` | `setTimeout(setBrowseOpening(false), ...)` | ✅ | `:171` |
| `pages/folder/FolderPage.tsx` | `:176` | **`setInterval(20000)` 背景图轮播** | ✅ | `:179`（effect cleanup）|
| `pages/folder/FolderPage.tsx` | `:214`、`:215` | 入场动画两个 `setTimeout` | ✅ | `:217-218` |
| `pages/home/Home.tsx` | `:287`、`:288` | 返回动画两个 `setTimeout` | ✅ | `:290-291` |
| `pages/home/Home.tsx` | `:300` | `setTimeout(setHomeOpening(false), ...)` | ✅ | `:301` |
| `pages/home/Home.tsx` | `:437` | `setTimeout(hideTaskProgress, 3500)` | ⚠️ **否** | 无 |
| `pages/settings/Settings.tsx` | `:221` | **`setInterval(poll, 1500)`** — 更新进度轮询 | ✅ | `:177-182`（`stopUpdatePolling`）+ 卸载 `:304` |
| `pages/settings/Settings.tsx` | `:454` | **`setInterval(2000)`** — 每库扫描状态轮询，最多 120 次 | ✅ | `:463`（自停）+ **反例见下方说明** |
| `pages/settings/Settings.tsx` | `:501` | `setTimeout(reload, 500)` | ⚠️ 否（整页 reload，无意义） | — |
| `pages/settings/Settings.tsx` | `:519` | `closeTimer` = `setTimeout(SETTINGS_DRAWER_CLOSE_MS)` | ✅ | `:543`、`:557`（卸载） |
| `pages/settings/Settings.tsx` | `:530` | `settingsScrollbarTimer` = `setTimeout(2000)` | ✅ | `:536`、`:545` |
| `pages/settings/Settings.tsx` | `:1023` | `setTimeout(reload, 800)`（备份恢复后） | ⚠️ 否（整页 reload） | — |
| `player/gesture.ts` | `:54` | `timer` = `setTimeout(420)` 长按 | ✅ | `:29`（`clearTimer`）、`:149`（cleanup） |
| `player/useAmbientColor.ts` | `:72-73` | **`requestAnimationFrame` 自递归取色循环**（每帧一次，内部 200ms 节流） | ✅ | `:74` |
| `player/useAmbientColor.ts` | `:97`、`:175` | `requestAnimationFrame` 单帧 | ✅ | `:96`、`:174`、`:109`、`:191` |
| `scroll.ts` | `:15` | `requestAnimationFrame` 单帧 | ⚠️ 否 | 无（一次性，可接受） |
| `toast.ts` | `:18` | `setTimeout(3000)` 自动移除 toast | ⚠️ **否** | 无（若控制器先卸载，`setToasts` 会对已卸载组件调用） |

**无 `clear*`/`cancel*` 的 13 处**，按危害分三档：

**A. 会真正出问题（7 处，F6/F7 必须修）**
1. `components/VideoPlayer.tsx:542`（`setTimeout(..., 0)`）、`:545`（`setTimeout(setSeekOsd(null), 450)`）、`:609`（`setTimeout(setLinkCopied(false), 2000)`）：三个都调用 `setState`，播放器卸载后触发 React "update on unmounted component"，且会污染 F7 的定时器计数。
2. `components/MovieCard.tsx:184`、`pages/home/Home.tsx:437`：`setTimeout(hideTaskProgress, 3500)`，会让**全局** taskProgress 在功能包卸载后才关闭，直接干扰 `04-hot-swap.md:105` 的计数基线。
3. `toast.ts:18`：`setTimeout(3000)` 里调 `setToasts`，若 toast 控制器先卸载（壳重建），会对已卸载组件 `setState`。
4. `App.tsx:405`：`setTimeout(() => setScanToast(...), 4500)`，卸载后在 4.5 秒内仍会触发 `setState`。
5. `pages/settings/Settings.tsx:454` 的扫描轮询（虽然它自己有 `clearInterval`）：`clearInterval` 只在检测到完成时执行（`:463`），卸载时依赖 `:298-305` 的 effect cleanup 遍历 `scanTimers.current`；**但如果 `doScan` 在组件已卸载后才把 timer 写进 `scanTimers.current`（`:473`），这个 timer 就永远不被清理**。这是 F5/F6 拆分设置面板时必须修的竞态。

**B. 一次性、可接受但不符合严格计数（4 处）**
`App.tsx:265`、`:267`（回调里再排一帧）、`App.tsx:269`（`setTimeout(restoreScroll, 80)`）、`scroll.ts:15`（`requestAnimationFrame` 单帧）。最多多跑一帧，无副作用。

**C. 紧跟整页 reload，无意义（2 处）**
`pages/settings/Settings.tsx:501`（`:500` 之后 `window.location.reload()`）、`:1023`（备份恢复后 reload）。

### 4.2 事件监听（34 个创建点）

| 文件 | 添加点 | 移除点 | 完整？ |
|---|---|---|---|
| `App.tsx` | `:176` `window wheel`（passive） | `:178` | ✅ |
| `App.tsx` | `:226` `window resize` | `:228`（并 `cancelAnimationFrame`） | ✅ |
| `App.tsx` | `:472` `document pointerdown`（capture） | `:473` | ✅ |
| `components/ContextMenu.tsx` | `:89` `document click`、`:90` `document contextmenu` | `:92-93` | ✅ |
| `components/Lightbox.tsx` | `:25` `document keydown` | `:26` | ✅ |
| `components/SortDropdown.tsx` | `:83` `document pointerdown`、`:84` `document keydown`、`:95` `window resize`、`:96` `window scroll`（capture） | `:86-87`、`:98-99` | ✅ |
| `components/VRVideoLayer.tsx` | `:124-128` 宿主 5 个 pointer/wheel、`:129` `window resize` | `:135-140` | ✅ |
| `components/VideoPlayer.tsx` | `:352` `matchMedia change` | `:353` | ✅ |
| `components/VideoPlayer.tsx` | `:1241` `window keydown`、`:1242` `window keyup` | `:1244-1245`（并 `clearTimeout(keyHoldTimer)`） | ✅ |
| `components/VideoPlayer.tsx` | `:1271` `window keydown`（剧院模式） | `:1272` | ✅ |
| `hooks/useMediaGridMotion.ts` | `:108`、`:109` `Animation finish/cancel`（`{once:true}`） | 自动 | ✅ |
| `hooks/useMediaGridMotion.ts` | `:198` `window resize` | `:203`（并 `disconnect()` 两个 observer） | ✅ |
| `pages/detail/Detail.tsx` | `:27` `matchMedia change` | `:28`（另有 `addListener` 兼容分支 `:30-33`） | ✅ |
| `pages/settings/Settings.tsx` | `:557` `window keydown`（ESC 关抽屉） | `:558` | ✅ |
| `player/gesture.ts` | `:144-147` 元素 4 个 pointer | `:150-153`（并 `clearTimer`） | ✅ |
| `player/useAmbientColor.ts` | `:28` `document visibilitychange` | `:29` | ✅ |
| `player/useAmbientColor.ts` | `:105` `window scroll`、`:106` `window resize` | `:111-112`（并 `ro.disconnect()`） | ✅ |
| `player/useAmbientColor.ts` | `:187` `window resize`、`:188` `visualViewport resize` | `:193-194` | ✅ |

**结论**：**所有** `addEventListener` 都有配对的 `removeEventListener`，且都放在 React effect 的 cleanup 里。这一点对 F6 是好消息——但 `04-hot-swap.md:105` 要求的是"`window` / `document` 上的事件监听计数回到挂载前的值"，React 的 effect cleanup 只在 `root.unmount()` 时触发，所以 F6 必须真的调用 `root.unmount()`（`03-contracts.md:317`），不能只把 DOM 节点摘掉。

**一处隐式依赖**：`components/VideoPlayer.tsx:352` 用可选链 `mq.addEventListener?.()`，Safari 13 以前的 `MediaQueryList` 没有该方法，此时监听**根本没注册**，也就无泄漏。F6 打桩计数时需要兼容这个分支，否则计数基线对不上。

**另外 3 类非 `addEventListener` 的全局订阅**（F7 计数时容易漏）：
- `ResizeObserver`：`components/VRVideoLayer.tsx:131`、`hooks/useMediaGridMotion.ts:183`、`player/useAmbientColor.ts:103`、`:185`
- `MutationObserver`：`hooks/useMediaGridMotion.ts:188`（观察 `document.body` 的 `childList+subtree`）
- 模块级 `Set` 订阅表：`toast.ts:6`、`taskProgress.ts:11`、`api/session.ts:9`（见 §2）

---

## 5. 播放器相关资源清单

本节直接对应 `04-hot-swap.md:105`（§6.3 卸载检查）要求计数的 8 类对象。

### 5.1 ArtPlayer 实例

| 项 | 位置 |
|---|---|
| 唯一创建点 | `frontend/src/components/VideoPlayer.tsx:987` `const art = new Artplayer(option)` |
| 保存引用 | `VideoPlayer.tsx:107` `artRef`、`:159` `artInstance` state |
| 唯一销毁点 | `VideoPlayer.tsx:1118` `art.destroy()`（在 `:1097-1131` 的 effect cleanup 内） |
| 销毁前的顺序 | `:1109-1111` 清 3 个 timer → `:1112` 手势 cleanup → `:1114` 清字幕 → `:1115` `emit('artplayer-plugin-ass:destroy')` → `:1116` `pause()` → `:1117` 恢复标题 → `:1118` `destroy()` → `:1119-1121` 兜底移除残留 ASS canvas → `:1122-1127` 清 body/html 的 class 与 style |
| 插件注册 | `VideoPlayer.tsx:672` `art.plugins.add(artplayerPluginAss(...))`，通过 `assPluginAddPromiseRef` 去重（`:671-680`） |
| 静态类配置 | `VideoPlayer.tsx:48-52`（5 个 `Artplayer.*` 静态赋值，模块求值即生效，见 S12） |
| 其它引用类型 | `components/VRVideoLayer.tsx:2`、`components/artplayerPluginAss.ts:1`、`player/{subtitles,useAmbientColor,usePlaybackTitle}.ts` 都只是 `import type`，不产生实例 |

**F6 计数口径**：全局 ArtPlayer 实例数在挂载后应为 1、`dispose()` 后应为 0。注意 `Artplayer.REMOVE_SRC_WHEN_DESTROY = true`（`:52`）是 `destroy()` 真能释放 `<video>.src` 的前提。

### 5.2 `<video>` 元素

- 前端源码中**没有 `<video>` 字面量**，也没有 `document.createElement('video')`（`grep -rn "<video\|createElement('video')"` → 0 命中）。
- `<video>` 由 ArtPlayer 内部创建，前端只能通过 `art.video`（`VideoPlayer.tsx:1012`）和 `art.template.$video`（`artplayerPluginAss.ts:86`、`VRVideoLayer.tsx:33`）拿到。
- `artplayerPluginAss.ts:86` 把 `art.template.$video` 传给 `SubtitlesOctopus`；`VRVideoLayer.tsx:33` 把它当 `VideoTexture` 的源（`:61`）。
- **结论**：F6 的"`<video>` 元素数量归零"实际上是"`art.destroy()` 是否真的移除了它"。当前 `REMOVE_SRC_WHEN_DESTROY=true` + `art.destroy()` 满足，但 `VideoPlayer.tsx:1118` 用 `try/catch` 包裹且只 `console.warn`，**失败时不会阻止后续清理，也不会让测试失败**。F6 应该把"destroy 失败"升级为可见错误。

### 5.3 WebGL / three.js

| 项 | 位置 |
|---|---|
| 动态 import | `components/VRVideoLayer.tsx:11-19`（`_threeCache` / `_threeLoadPromise` single-flight） |
| 唯一 `WebGLRenderer` 创建 | `VRVideoLayer.tsx:56` `new THREE.WebGLRenderer({antialias:true, alpha:true})` |
| 挂载 DOM | `VRVideoLayer.tsx:59` `host.appendChild(renderer.domElement)` |
| 渲染循环 | `VRVideoLayer.tsx:87-99`（自递归 `requestAnimationFrame`，`:98`） |
| 纹理源 | `VRVideoLayer.tsx:61` `new THREE.VideoTexture(video)` |
| 几何与材质 | `VRVideoLayer.tsx:72-77` |
| 清理 | `VRVideoLayer.tsx:149-161`：`cancelAnimationFrame` → `cleanupFns`（`:134-142` 移除 6 个监听 + `ro.disconnect()`）→ `mesh.geometry.dispose()` / `mesh.material.dispose()`（`:154-157`）→ `texture.dispose()`（`:158`）→ `renderer.dispose()`（`:159`）→ 从父节点移除 canvas（`:160`） |
| 唯一 2D canvas | `player/useAmbientColor.ts:48-52`（1×1 canvas 取环境色，`getContext('2d')`），随组件 ref 释放，无显式 `dispose`（2D context 无需释放） |

**风险**：`VRVideoLayer.tsx:52` 的 `loadThree().then(...)` 是**异步**的，而 cleanup 在 `:149` 同步执行。如果 `dispose` 发生在 `loadThree` resolve 之前，靠 `disposed` 标志（`:36`、`:53`）挡住，**不会**创建 renderer——这条是正确的。但反过来，如果 `mode` 在 three 加载期间从 `360` 变成 `180`，旧 effect 的 cleanup 会先跑、新 effect 再创建一套，理论上不会泄漏。**这一点未做运行时验证，标注"未验证"**；F6 的自动化测试应当覆盖"快速切换 VR 模式 10 次后 WebGL context 数归零"。

`WebGLRenderingContext` 计数口径：整个前端只有 `VRVideoLayer.tsx:56` 一处创建，因此 F6 只需盯这一个文件。

### 5.4 Web Worker

| 项 | 位置 |
|---|---|
| 源码中的 `new Worker` | **0 处**（`grep -rn "new Worker"` → 0 命中） |
| Worker 由库内部创建 | `@jellyfin/libass-wasm@4.2.4` 的 `dist/js/subtitles-octopus.js:1146` `self.worker = new Worker(self.workerUrl)` |
| 前端唯一涉及处 | `components/artplayerPluginAss.ts` |
| Worker URL 的自举 | `artplayerPluginAss.ts:30-44`：`fetch(workerUrl)` → 文本替换 wasm 路径（`:36-39`）→ `URL.createObjectURL(new Blob(...))`（`:40`）→ 缓存在 `_cachedObjectWorkerUrl`（`:22`），**永不 revoke**（`:67` 注释） |
| 实例生命周期 | 创建：`artplayerPluginAss.ts:79` `new SubtitlesOctopus({...})`；销毁：`disposeCurrent()` `:60-68` 调 `instance.freeTrack()`（`:64`）+ `instance.dispose()`（`:65`）+ `canvasParent.remove()`（`:66`） |
| Worker 真正终止 | libass 的 `dispose()` 内部执行 `self.worker.terminate()`（`node_modules/@jellyfin/libass-wasm/dist/js/subtitles-octopus.js:1991`） |
| 销毁触发链 | `art.emit('artplayer-plugin-ass:destroy')`（`VideoPlayer.tsx:1115`）→ `destroy()`（`artplayerPluginAss.ts:119-129`）→ `clear()` → `disposeCurrent()`；另有 `art.on('destroy', destroy)`（`:145`）兜底 |

**F6 的两个必查点**：
1. `_cachedObjectWorkerUrl` 的数据来源是 `URL.createObjectURL`，即使 Worker 已 terminate，**这个 blob URL 仍然存在**。`04-hot-swap.md:105` 只要求 Worker 数量归零，严格讲不要求 blob URL 释放；但如果 F6 用 `URL.createObjectURL` 打桩计数，就会看到"1 个未回收"，需要在 spec 层面明确"允许保留 1 个进程级 blob URL"或要求在 `dispose()` 时 revoke。
2. `switchTrack()`（`:70-111`）在并发切换时用 `switchSeq`（`:51`、`:71`、`:101`）防止旧请求覆盖新实例，并在 `:101-105` 对过期实例补一次 `dispose()`。这个逻辑是 Worker 不泄漏的关键，**F6 重构时必须原样保留**。

### 5.5 Web Audio

**不存在**。`grep -rn "AudioContext|webkitAudioContext|createAnalyser|createMediaElementSource|createGain|createOscillator|new Audio("` → 0 命中。

结论：`04-hot-swap.md:105` 列的 "Web Audio" 一项在本项目里**没有对应对象**，F6 的计数桩对它是空跑。这一点应回写到 `04-hot-swap.md` 或 F6 的验收说明里，避免评审者以为漏了。

### 5.6 其它播放器资源（F6 也应纳入计数）

| 资源 | 位置 | 清理 |
|---|---|---|
| 字幕 blob URL（VTT 时间轴偏移） | 创建 `player/subtitles.ts:69` `URL.createObjectURL(blob)`；消费 `VideoPlayer.tsx:723-730` 存入 `subtitleBlobUrlRef` | `VideoPlayer.tsx:275`、`:720`、`:728` 三处 `revokeObjectURL`；卸载时经 `clearRenderedSubtitles`（`:274-277`） |
| 原生字幕 track 的 blob src | `VideoPlayer.tsx:256-260` | `:257` `revokeObjectURL`，`:258-260` 清 `src`、禁 `track.mode` |
| ASS 插件 canvas | 由 libass 创建，`artplayerPluginAss.ts:89` 加 class | `:66` `canvasParent.remove()`；`VideoPlayer.tsx:1120` 再兜底清 `.artplayer-plugin-ass` / `.JASSUB` / `canvas[data-mediatree-subtitle="ass"]` |
| 环境光 portal | `VideoPlayer.tsx:1295-1312` `createPortal(..., document.getElementById('ambient-root'))` | React portal 随组件卸载；`--ambient-*` CSS 变量在 `:243-247` 移除 |
| body / html 的 class 与 style | 写入方是 ArtPlayer 与全屏逻辑；清理在 `VideoPlayer.tsx:1122-1127` | ✅ 但**只是盲清成 `''`**，会覆盖同一页面上其它功能包写入的 `overflow` / `touchAction`。F6 应保存原值再恢复 |
| `document.title` | `player/usePlaybackTitle.ts:31`、`:36`、`:41` | `VideoPlayer.tsx:1117` `restoreDocumentTitle()` |
| 剪贴板降级 textarea | `VideoPlayer.tsx:598` 创建、`:602` `document.body.appendChild(textarea)` | `:606` `textarea.remove()`（同步路径，`execCommand` 抛错时可能残留） |
| `ResizeObserver` | `VRVideoLayer.tsx:131`、`player/useAmbientColor.ts:103`、`:185` | `:141`、`:110`、`:192` 均 `disconnect()` |
| `matchMedia` 监听 | `VideoPlayer.tsx:352` | `:353` |

---

## 6. `theme.test.ts` 中硬编码的源文件路径

### 6.1 运行方式与路径解析方式（决定 F1 的破坏面）

```
frontend/package.json:13      "theme:test": "node scripts/run-theme-tests.mjs"
frontend/scripts/run-theme-tests.mjs:12   absWorkingDir: process.cwd()
frontend/scripts/run-theme-tests.mjs:14   entryPoints: ['src/theme.test.ts']
```

测试用 esbuild 把 `src/theme.test.ts` 打成 mjs 后在临时目录执行（`run-theme-tests.mjs:10-19` 构建，`:21` 动态 import），所以：
- **`readFileSync` 的相对路径以进程 CWD（`frontend/`）为基准，而不是以测试文件所在目录为基准。** 打包后的 mjs 在系统临时目录里，任何 `__dirname` 都不可用。
- 所有 `readFileSync('src/...')` 都是**仓库内相对路径的裸字符串**，没有任何 `__dirname` / `import.meta.url` / `new URL(...)` 兜底（`grep -n "__dirname\|import.meta.url\|new URL(" theme.test.ts` → 0 命中）。

**实测**（在 `/tmp` 的副本上），破坏有两种不同的表现：
- **构建期失败（整套跑不起来）**：入口 `src/theme.test.ts` 或 3 条相对模块说明符（§6.3）找不到时，esbuild 报 `Could not resolve`，进程直接退出。从错误 CWD 运行就是这样。
- **运行期失败（逐个测试报 ENOENT）**：`readFileSync` 的目标不存在时，只有那个测试失败，其余测试照常跑。实验 A/B/C 都是这一类。

因此 F1 的风险是"改一处、挂一批"，而不是一次性全红；这也是为什么 §6.2 要把 60 处逐一列出来。

### 6.2 全部 60 处硬编码路径（`theme.test.ts`）

按测试分组，`文件:行号 → 被读取的路径`：

| 测试起始行 | 测试名 | 读取点 |
|---|---|---|
| `theme.test.ts:236` | global CSS exposes stable theme hook selectors | `:237` `src/index.css` |
| `theme.test.ts:257` | topbar keeps split liquid glass groups | `:258` `src/App.tsx` |
| `theme.test.ts:348` | topbar compact mode animates into two icon spheres | `:349` `src/index.css` |
| `theme.test.ts:487` | settings drawer aligns to the topbar… | `:488` `src/pages/settings/Settings.tsx`、`:489` `src/index.css` |
| `theme.test.ts:655` | settings drawer preserves the background scroll position | `:656` `src/App.tsx`、`:657` `src/index.css` |
| `theme.test.ts:683` | settings data tab constrains width… | `:684` `src/pages/settings/Settings.tsx`、`:685` `src/index.css` |
| `theme.test.ts:778` | settings general tab uses compact theme cards… | `:779` `src/pages/settings/Settings.tsx`、`:780` `src/index.css` |
| `theme.test.ts:879` | liquid glass uses a single-tone dark frosted surface… | `:880` `src/index.css` |
| `theme.test.ts:905` | container surfaces do not render outline borders | `:906` `src/index.css` |
| `theme.test.ts:927` | global layout fills available width responsively | `:928` `src/index.css` |
| `theme.test.ts:974` | project footer shows GitHub open source attribution… | `:975` `src/App.tsx`、`:976` `src/pages/settings/Settings.tsx`、`:977` `src/index.css` |
| `theme.test.ts:1005` | home page stacks continue watching above library grid… | `:1006` `src/index.css`、`:1007` `src/pages/home/Home.tsx`、`:1008` `src/components/SortDropdown.tsx` |
| `theme.test.ts:1052` | browse and favorites keep the aligned page heading pattern… | `:1053` `src/index.css`、`:1054` `src/pages/browse/Browse.tsx`、`:1055` `src/pages/favorites/Favorites.tsx`、`:1056` `src/App.tsx`、`:1057` `src/pages/settings/Settings.tsx` |
| `theme.test.ts:1079` | home library uses poster grid cards… | `:1080` `src/index.css`、`:1081` `src/pages/home/Home.tsx` |
| `theme.test.ts:1155` | home to folder navigation shares the clicked poster… | `:1156` `src/index.css`、`:1157` `src/pages/home/Home.tsx`、`:1158` `src/pages/folder/FolderPage.tsx` |
| `theme.test.ts:1278` | folder episode cards fall back to landscape artwork… | `:1279` `src/index.css`、`:1280` `src/pages/folder/FolderPage.tsx`、`:1281` `src/components/MovieCard.tsx` |
| `theme.test.ts:1330` | folder backdrop header keeps episode controls… | `:1331` `src/pages/folder/FolderPage.tsx` |
| `theme.test.ts:1341` | folder backdrop arrows use bare icon buttons… | `:1342` `src/pages/folder/FolderPage.tsx` |
| `theme.test.ts:1353` | folder headers omit the generic Folder label | `:1354` `src/pages/folder/FolderPage.tsx` |
| `theme.test.ts:1359` | folder titles keep a larger gap before the overview | `:1360` `src/pages/folder/FolderPage.tsx` |
| `theme.test.ts:1366` | folder season selector keeps inactive tab labels white | `:1367` `src/pages/folder/FolderPage.tsx` |
| `theme.test.ts:1376` | continue watching cards use episode stills… | `:1377` `src/pages/home/Home.tsx`、`:1378` `src/index.css`、`:1379` `src/components/MovieCard.tsx`、`:1380` `src/components/movieCardCover.ts`、`:1381` `src/components/VideoPlayer.tsx`、`:1382` `src/pages/detail/Detail.tsx` |
| `theme.test.ts:1424` | detail page opts into autoplay… | `:1425` `src/components/VideoPlayer.tsx`、`:1426` `src/pages/detail/Detail.tsx` |
| `theme.test.ts:1434` | detail page fits the player to the viewport… | `:1435` `src/index.css`、`:1436` `src/components/VideoPlayer.tsx`、`:1437` `src/pages/detail/Detail.tsx` |
| `theme.test.ts:1524` | media grid layout shifts animate with translate-only FLIP motion | `:1525` `src/App.tsx`、`:1526` `src/hooks/useMediaGridMotion.ts` |
| `theme.test.ts:1568` | media grid layout motion compares page coordinates… | `:1569` `src/hooks/useMediaGridMotion.ts` |
| `theme.test.ts:1579` | home page plays a top-to-bottom opening drop animation… | `:1580` `src/index.css`、`:1581` `src/pages/home/Home.tsx`、`:1582` `src/hooks/useMediaGridMotion.ts` |
| `theme.test.ts:1614` | settings theme copy is user-facing | `:1615` `src/pages/settings/Settings.tsx` |
| `theme.test.ts:1623` | settings scraper tab manages built-in and uploaded scrapers… | `:1624` `src/pages/settings/Settings.tsx` |
| `theme.test.ts:1634` | setup wizard includes the TMDB token configuration guide link | `:1635` `src/pages/settings/Settings.tsx`、`:1636` `src/pages/setup/SetupWizard.tsx` |
| `theme.test.ts:1707` | light color schemes remap fixed Tailwind text utilities… | `:1708` `src/index.css` |

**去重后的 14 个路径与出现次数**：

| 次数 | 路径 |
|---|---|
| 19 | `src/index.css` |
| 8 | `src/pages/settings/Settings.tsx` |
| 7 | `src/pages/folder/FolderPage.tsx` |
| 5 | `src/pages/home/Home.tsx` |
| 5 | `src/App.tsx` |
| 3 | `src/pages/detail/Detail.tsx` |
| 3 | `src/hooks/useMediaGridMotion.ts` |
| 3 | `src/components/VideoPlayer.tsx` |
| 2 | `src/components/MovieCard.tsx` |
| 1 | `src/pages/browse/Browse.tsx` |
| 1 | `src/pages/favorites/Favorites.tsx` |
| 1 | `src/pages/setup/SetupWizard.tsx` |
| 1 | `src/components/SortDropdown.tsx` |
| 1 | `src/components/movieCardCover.ts` |

**另有 1 处在 `folderTitle.test.ts`**（被 `theme.test.ts:17` 静态 import，所以跑 `theme:test` 时也会执行）：
```
frontend/src/pages/folder/folderTitle.test.ts:6   const folderTitleSource = readFileSync('src/pages/folder/folderTitle.tsx', 'utf8')
```

**合计 61 处硬编码路径，覆盖 15 个不同的源文件。**

### 6.3 路径之外的第二种硬编码：模块说明符与 import 语句断言

即使把 `readFileSync` 的路径全部改对，还有 3 类断言会因目录重组而失败：

| 位置 | 内容 | 失败原因 |
|---|---|---|
| `theme.test.ts:15` | `import ... from './components/movieCardCover'` | F1 移动 `components/` 后 esbuild 解析失败，**整个套件起不来** |
| `theme.test.ts:16` | `import { calculateTheaterPlayerSize } from './player/useAmbientColor'` | 同上 |
| `theme.test.ts:17` | `import './pages/folder/folderTitle.test'` | 同上 |
| `theme.test.ts:1166` | `assert.match(homeSource, /import \{ useNavigate, useSearchParams, useLocation \}/)` | 断言 Home.tsx 的 import 语句**字面文本**（含大括号内顺序） |
| `theme.test.ts:1168` | `assert.match(homeSource, /import \{ useEffect, useState, useCallback, useRef, useLayoutEffect, type CSSProperties \}/)` | 同上 |
| `theme.test.ts:1195` | `assert.match(folderSource, /import \{ useSearchParams, useNavigate, useLocation \}/)` | 同上 |
| `theme.test.ts:1197` | `assert.match(folderSource, /import \{ useEffect, useState, useMemo, useRef, useCallback, useLayoutEffect, type CSSProperties \}/)` | 同上 |
| `theme.test.ts:1392` | `assert.doesNotMatch(homeSource, /import \{ getMovieCardCover \} from '\.\.\/\.\.\/components\/movieCardCover'/)` | 负向断言：一旦 Home 改从别处 import，这条会**永远通过**（不再是有效约束），但 F1 若同时改了路径就会静默失效 |

**断言密度**（F7 的迁移工作量估算依据）：

| 指标 | 数值 |
|---|---|
| `theme.test.ts` 总测试数 | 44（另有 `folderTitle.test.ts` 6 个，合计 50，与 `npm run theme:test` 输出 `tests 50` 一致） |
| 依赖 `readFileSync` 路径的测试 | **31 / 44（70%）** |
| 全套断言总数 | 999 处 `assert.*` |
| 位于依赖路径的测试里的断言 | **932 处（93%）** |
| 完全不读源文件的测试（纯函数/主题逻辑） | 13 个：`theme.test.ts:103,128,170,181,194,205,229,1315,1489,1505,1645,1671,1685` |

F7 的验收标准是"不再依赖源文件路径的断言 ≥ 80%"（`07-workstreams.md:127`）。按当前 93% 的比例，要达标必须把**绝大多数**"读 `.tsx` 源码再正则匹配"的断言改写成 RTL 行为测试——这 932 处断言是 F7 的真实工作量，而不是 `theme.test.ts` 的 1750 行代码量。

### 6.4 F1 的破坏面（实测，不是估算）

我在 `/tmp` 的真实副本上做了两次破坏性实验（副本已删除，工作区未受影响）：

**实验 A：只把 `src/pages/settings` 移到 `features/settings`**
```
$ npm run theme:test
ℹ tests 50   ℹ pass 42   ℹ fail 8
8 个测试全部报同一错误：
  Error: ENOENT: no such file or directory, open 'src/pages/settings/Settings.tsx'
```
失败测试：`settings drawer aligns…`、`settings data tab…`、`settings general tab…`、`project footer…`、`browse and favorites…`、`settings theme copy…`、`settings scraper tab…`、`setup wizard includes…`。

**实验 B：把 `src/index.css` 移到 `src/styles/index.css`**
```
$ npm run theme:test
ℹ tests 50   ℹ pass 31   ℹ fail 19
  Error: ENOENT: no such file or directory, open 'src/index.css'
```

**实验 C：把 `pages/*`、`components/`、`hooks/`、`player/` 全部移到 `features/*`，只修 3 个模块说明符与 `folderTitle.test.ts` 的 1 条路径**
```
$ npm run theme:test
ℹ tests 50   ℹ pass 27   ℹ fail 23
剩余 ENOENT（按出现次数）：
  7  src/pages/settings/Settings.tsx
  6  src/pages/folder/FolderPage.tsx
  5  src/pages/home/Home.tsx
  2  src/hooks/useMediaGridMotion.ts
  2  src/components/VideoPlayer.tsx
  1  src/pages/browse/Browse.tsx
```

**结论**：F1 的"痛"是**线性且可预测的**——每移动一个被测试读取的文件，就固定失败若干个测试，`index.css` 一动就是 19 个（占全套 38%）。但反过来，**修起来也是机械的**：61 条字符串路径 + 3 条模块说明符，一次性替换即可，不需要改测试逻辑。

**给 F1 的具体建议**（不改任何现有测试逻辑的前提下）：
1. 把测试里的路径提取成一个常量表（例如 `const SRC = { app: 'src/App.tsx', css: 'src/index.css', ... }`），F1 只需改这张表；这也是 F7 迁移时的天然切分点。
2. 把 `readFileSync` 的基准从 CWD 改成相对测试文件（`new URL('../index.css', import.meta.url)`），这样功能包可以带着自己的测试一起搬目录。当前 `run-theme-tests.mjs` 的 `absWorkingDir: process.cwd()` + 裸相对路径是脆弱根因。
3. 保持 `frontend/dist` 产物布局不变（F1 验收要求），但**源目录布局可以任意变**，只要同步改路径表与 3 条模块说明符。
4. F7 应把"读源文件 + 正则"的 31 个测试按功能包分组迁移：`index.css` 相关的 12 个测试留在壳（CSS 属于壳），其余 19 个随功能包走。

---

## 7. 每个文件的行数（含 top 20）

总计 **66 个文件 / 13,991 行**。命令：`find frontend/src -name '*.ts' -o -name '*.tsx' | xargs wc -l`。

| # | 行数 | 文件 |
|---|---|---|
| **1** | **1750** | `theme.test.ts` |
| **2** | **1482** | `pages/settings/Settings.tsx` |
| **3** | **1411** | `components/VideoPlayer.tsx` |
| **4** | **994** | `App.tsx` |
| **5** | **830** | `pages/home/Home.tsx` |
| **6** | **669** | `pages/detail/Detail.tsx` |
| **7** | **559** | `theme.ts` |
| **8** | **559** | `pages/folder/FolderPage.tsx` |
| **9** | **512** | `api/endpoints.ts` |
| **10** | **459** | `components/MovieCard.tsx` |
| **11** | **415** | `pages/browse/Browse.tsx` |
| **12** | **260** | `pages/setup/SetupWizard.tsx` |
| **13** | **257** | `api/types.ts` |
| **14** | **212** | `components/ManualScrapeModal.tsx`（死） |
| **15** | **209** | `hooks/useMediaGridMotion.ts` |
| **16** | **200** | `utils/vttParser.ts`（死） |
| **17** | **199** | `player/useAmbientColor.ts` |
| **18** | **192** | `player/subtitles.ts` |
| **19** | **178** | `components/SortDropdown.tsx` |
| **20** | **171** | `components/VRVideoLayer.tsx` |
| 21 | 166 | `pages/login/Login.tsx` |
| 22 | 162 | `components/artplayerPluginAss.ts` |
| 23 | 155 | `player/gesture.ts` |
| 24 | 127 | `components/ContextMenu.tsx` |
| 25 | 123 | `components/MovieInfoPanel.tsx`（死） |
| 26 | 122 | `components/EditModal.tsx` |
| 27 | 113 | `pages/favorites/Favorites.tsx` |
| 28 | 110 | `components/CoverPickerModal.tsx` |
| 29 | 106 | `api/mediaUrls.ts` |
| 30 | 95 | `components/Lightbox.tsx` |
| 31 | 94 | `api/session.ts` |
| 32 | 85 | `player/EpisodeMenu.tsx` |
| 33 | 82 | `pages/folder/folderTitle.tsx` |
| 34 | 70 | `components/movieCardCover.ts` |
| 35 | 69 | `components/PasswordModal.tsx`（死） |
| 36 | 61 | `player/usePlaybackTitle.ts` |
| 37 | 57 | `pages/folder/folderTitle.test.ts` |
| 38 | 57 | `hooks/useSearch.ts`（死） |
| 39 | 56 | `components/ErrorBoundary.tsx`（死） |
| 40 | 54 | `store.ts` |
| 41 | 52 | `components/LibraryModal.tsx`（死） |
| 42 | 44 | `components/JavdbPanel.tsx`（死） |
| 43 | 42 | `scrapers.ts` |
| 44 | 40 | `api/client.ts` |
| 45 | 36 | `cache.ts` |
| 46 | 34 | `taskProgress.ts` |
| 47 | 33 | `types/libass-wasm.d.ts` |
| 48 | 29 | `toast.ts` |
| 49 | 28 | `api.ts` |
| 50 | 26 | `utils/polling.ts`（死） |
| 51 | 25 | `components/ScanToast.tsx`（死） |
| 52 | 24 | `theater.tsx` |
| 53 | 24 | `constants/sortOptions.ts` |
| 54 | 19 | `main.tsx` |
| 55 | 18 | `scroll.ts` |
| 56 | 14 | `movieTitle.ts` |
| 57 | 12 | `components/WatchedBadge.tsx` |
| 58-65 | 1 each | `vite-env.d.ts`、`pages/{browse,detail,favorites,folder,home,login,settings,setup}/index.ts` |
| 66 | 1 | （合计见上，共 66 个） |

**结构性观察**：
- top 5 占 6,467 行（46%），其中 `theme.test.ts` 是测试而不是产品代码；**真正的产品代码 top 5 是 Settings(1482)、VideoPlayer(1411)、App(994)、Home(830)、Detail(669)，共 5,386 行（38.5%）**。
- 死文件合计 **864 行（6.2%）**，其中 `ManualScrapeModal.tsx`(212) 和 `utils/vttParser.ts`(200) 是两个最大的死文件。
- `pages/settings/Settings.tsx` 单文件 1482 行、含全部 7 个设置分区，是 F5 拆分为 7 个子面板的最直接依据（`07-workstreams.md:125`）。

---

## 8. 死文件清单核实（实际 grep，不照抄 CLAUDE.md）

### 8.1 方法

对 11 个文件逐个做 4 层验证，全部基于实际命令：

1. **路径说明符匹配**：`grep -rn "<basename>" frontend/src --include=*.ts --include=*.tsx`，再筛出 `from '...<basename>'`、`import(...<basename>...)`、`require(...<basename>...)` 三种形式。
2. **符号匹配**：不限 import 形式，搜索同名标识符的所有出现（排除文件自身），确认没有"同名但不同源"的假阳性/假阴性。
3. **import 图可达性**：脚本解析全部 66 个文件的 `import`/`export ... from`/动态 `import()`，解析相对说明符到实际文件，再从 `main.tsx` 做 DFS。
4. **编译单元包含性**：`tsc --noEmit --listFiles` 确认这些文件**确实在 TS program 里**（`tsconfig.json` 的 `include: ["src"]` 使它们都被编译，所以 `tsc` 不会报"无人引用"，`noUnusedLocals: false` 也不会报——这就是死文件能长期存在的原因）。

### 8.2 逐条结论

| # | CLAUDE.md 声称 | 实测 importer 数 | 结论 | 证据 |
|---|---|---|---|---|
| 1 | `components/ScanToast.tsx` 无 importer | **0** | ✅ 属实（死） | 路径说明符 0 命中；`ScanToast` 这个**符号**在 `App.tsx` 有 7 处（`:76,400,404,405,832,836,854`），但 `App.tsx:854` 是**本地函数定义**，不是 import |
| 2 | `components/LibraryModal.tsx` 无 importer | **0** | ✅ 属实（死） | 路径说明符 0 命中；`LibraryModal` 符号在 `App.tsx:815,880` 命中，`:880` 是本地定义 |
| 3 | `components/PasswordModal.tsx` 无 importer | **0** | ✅ 属实（死） | 路径说明符 0 命中；`PasswordModal` 符号在 `App.tsx:824,930` 命中，`:930` 是本地定义 |
| 4 | `components/ErrorBoundary.tsx` 无 importer | **0** | ✅ 属实（死） | 路径说明符 0 命中；符号 `ErrorBoundary` 全库 0 命中 |
| 5 | `components/JavdbPanel.tsx` 无 importer | **0** | ✅ 属实（死） | 路径说明符 0 命中；符号 `JavdbPanel` 全库 0 命中 |
| 6 | `components/ManualScrapeModal.tsx` 无 importer | **0** | ✅ 属实（死） | 路径说明符 0 命中；符号 0 命中。**注意**：它自己 import 了 3 个活模块（`api.ts`、`scrapers.ts`、`toast.ts`），所以它出现在那 3 个模块的 importer 列表里——这是"死文件引用活模块"，不影响它自己是死的 |
| 7 | `components/MovieInfoPanel.tsx` 无 importer | **0** | ✅ 属实（死） | 路径说明符 0 命中；符号 0 命中。它 import 了 `../api` 两次（`:1`、`:3`），是重复 import 的残留 |
| 8 | `hooks/useSearch.ts` 无 importer | **0** | ✅ 属实（死） | 路径说明符 0 命中；符号 `useSearch` 的正则命中全部是 `useSearchParams`（`pages/{home,favorites,folder,browse}` 与 `theme.test.ts:1166,1195`）——**这是 `grep 'useSearch'` 的经典假阳性**，必须用词边界才能判对。`App.tsx:65-69,343-364` 内联了等价的搜索状态机 |
| 9 | `utils/polling.ts` 无 importer | **0** | ✅ 属实（死） | 路径说明符 0 命中；符号 `createAdaptiveInterval` 全库 0 命中。`grep 'polling'` 唯一命中是 `pages/settings/Settings.tsx:299` 的**注释** "Clear all scan polling timers on unmount"，不算使用 |
| 10 | `utils/vttParser.ts` 无 importer | **0** | ✅ 属实（死） | 路径说明符 0 命中；导出符号 `parseSubtitle` / `parseVtt` / `Cue` 全库 0 命中。`player/subtitles.ts:34` 有一个**同名但不同函数**的 `parseVttTimestamp`，不是同一个东西 |
| 11 | `constants/sortOptions.ts`「Home.tsx 内联定义了 sortOptions」 | **3** | ❌ **CLAUDE.md 错误，它仍在使用** | 3 个真实 importer：`pages/favorites/Favorites.tsx:8` `import { FAVORITES_SORT_OPTIONS }`、`pages/folder/FolderPage.tsx:13` `import { LIBRARY_SORT_OPTIONS }`、`pages/browse/Browse.tsx:10` `import { BROWSE_SORT_OPTIONS }` |

### 8.3 唯一一条错误的原因分析

CLAUDE.md 的表述是"`constants/sortOptions.ts`（Home.tsx defines `sortOptions` inline）"。这句话**各自单独成立**：
- `pages/home/Home.tsx:46` 确实内联定义了 `const sortOptions = [...]`；
- 并且 `theme.test.ts:1015,1033,1042` 断言的就是 Home 这个内联变量。

**但 Home 内联 ≠ 这个文件没人用**。`sortOptions.ts` 提供的是另外三个**具名导出**（`LIBRARY_SORT_OPTIONS` / `FAVORITES_SORT_OPTIONS` / `BROWSE_SORT_OPTIONS`），被 favorites / folder / browse 三个页面使用。这是"按 Home 的情况推断全库"的典型误判。

**结论**：`constants/sortOptions.ts` **必须保留**，且应放进 F1 的共享层（3 个功能包共用）。若照 CLAUDE.md 删除，`pages/{favorites,folder,browse}` 三处编译失败。

### 8.4 死文件清单的净结论

- CLAUDE.md 列的 11 个中，**10 个确实没有 importer**（importer 数 = 0，且从 `main.tsx` 不可达）。
- **1 个（`constants/sortOptions.ts`）有 3 个 importer，仍在使用**，不应删除。
- 另有 2 个"确实没人 import 但 CLAUDE.md 未列入"的文件：`theme.test.ts`、`pages/folder/folderTitle.test.ts`（测试入口，不算死文件）、`vite-env.d.ts`、`types/libass-wasm.d.ts`（环境声明，由 `tsc` 自动包含）。这些都不是死代码，**不应**按死文件清理。
- 死文件合计 **864 行 / 6.2%**（10 个文件：25+52+69+56+44+212+123+57+26+200），建议在 F1 之前用**单独一个 PR** 删除（`CLAUDE.md` 也是这么要求："Delete them in a dedicated cleanup change"）。删除这 10 个文件**不会**影响 `npm run build`（`tsc` 会因 `include: ["src"]` 仍编译它们，删掉后自然消失）和 `theme:test`（无测试引用它们）。

**清理前必须确认的 3 个细节**（避免删出问题）：
1. `components/ScanToast.tsx` 的 JSX 与 `App.tsx:854` 的本地实现**不是同一份代码**（本地版多了 `className` 兜底与 `indeterminate` 分支），删文件不会改变行为。反过来，若将来想复用，应从 `App.tsx` 抽出而不是复活旧文件。
2. `hooks/useSearch.ts` 与 `App.tsx:343-364` 的内联搜索逻辑**有行为差异**：hook 版有 `abortRef` 防止竞态（`useSearch.ts:25,29,33`），`App.tsx` 内联版**没有**（`App.tsx:350-362` 直接 `setSearchResults`）。这是 K-04/K-05 之外的一个隐藏缺陷：快速连续输入时，慢响应可能覆盖快响应。**建议登记为待批准 DIFF**（见 §9.2）。
3. `utils/vttParser.ts` 的 `Cue` 类型与 `player/subtitles.ts` 的实现是两套并行方案（前者是自研解析器，后者用 ArtPlayer 原生字幕层）。删除前确认没有计划复活自研字幕渲染。

---

## 9. 给下游任务卡的输入

### 9.1 F1（npm workspaces 重组）

**必须改的东西（否则 `theme:test` 全挂）**：
1. `frontend/scripts/run-theme-tests.mjs:14` 的 `entryPoints: ['src/theme.test.ts']`
2. `theme.test.ts` 里的 60 处 `readFileSync('src/...')`
3. `theme.test.ts:15,16,17` 三处相对模块说明符
4. `folderTitle.test.ts:6` 的 1 处 `readFileSync('src/...')`
5. `frontend/tsconfig.json` 的 `include: ["src"]`
6. `frontend/index.html:12` 的 `src="/src/main.tsx"`

**不需要改的**：`frontend/dist` 的对外布局（F1 验收要求保持不变）。

**建议的目录映射**（与 §1 的依赖矩阵一致）：

| 现状 | 建议归属 |
|---|---|
| `main.tsx`、`App.tsx`、`theme.ts`+`index.css`、`theater.tsx`、`toast.ts`、`taskProgress.ts`、`hooks/useMediaGridMotion.ts` | `shell/` |
| `api.ts`、`api/*`、`cache.ts`、`store.ts`、`scroll.ts`、`constants/sortOptions.ts`、`components/{SortDropdown,WatchedBadge}.tsx`、`movieTitle.ts`、`scrapers.ts` | `sdk/`（类型定义归契约负责人）或 shell 内共享 chunk |
| `pages/home`、`pages/browse`、`pages/favorites` | `features/{home,browse,favorites}/` |
| `pages/folder`、`components/MovieCard.tsx`、`components/movieCardCover.ts`、`pages/folder/folderTitle.tsx` | `features/folder/` |
| `pages/detail`、`components/Lightbox.tsx` | `features/detail/` |
| `pages/login`、`pages/setup` | `features/{login,setup}/` |
| `pages/settings` | `features/settings/` |
| `components/VideoPlayer.tsx`、`components/VRVideoLayer.tsx`、`player/*` | `features/player/` |
| `components/artplayerPluginAss.ts` | `extensions/ass/` |
| `components/VRVideoLayer.tsx` 的 three 部分 | `extensions/vr/` |
| `components/{EditModal,CoverPickerModal,ContextMenu}.tsx` | 被 home 与 folder 共用 → 共享层或各自复制 |

**冲突点**：`components/{EditModal,CoverPickerModal,ContextMenu}.tsx` 被 `MovieCard`（→ folder）和 `Home`（→ home feature）**双向依赖**（§1.3）。按 `03-contracts.md:316`"功能包之间不能互相 import"，这三个必须进共享层（SDK 之外的共享 UI chunk），否则 home 与 folder 无法解耦。

### 9.2 F2（SDK）需要补的契约缺口

| 缺口 | 证据 | 影响 |
|---|---|---|
| **缺少读取路由状态的 API** | `pages/home/Home.tsx:170-173`、`pages/folder/FolderPage.tsx`、`App.tsx:98-106` 都读 `location.state` | F4 拆分后首页↔文件夹入场动画丢失。建议 `FeatureContext` 增加 `location: { pathname, search, state }` |
| **`ctx.storage` 的前缀会破坏现有键** | `05-data-compat.md:60` 规定新键加 `mediatree:<featureId>:` 前缀 | 现有 11 个键**不能**直接套用 `ctx.storage`，否则 `mediatree_token` 会变成 `mediatree:shell:mediatree_token`，导致升级后用户被登出。SDK 必须同时提供"原始键访问"（只给壳用）和"限定前缀访问"（给功能包用） |
| **`mediaTokenPromise` 的 single-flight 必须保留** | `api/mediaUrls.ts:8,56-65` | 多个功能包同时请求媒体 token 时不能并发签发（后端有速率与 token 语义约束） |
| **缓存键需含 `api_base`** | `api/mediaUrls.ts:20` 已用 `api_base` 判断 media token 是否跨服务器失效 | 同理，API 缓存键必须含 `serverUrl`，否则换服务器后读到旧数据（K-05） |
| **`clearCache()` 的调用语义** | 全库 **23 处**显式 `clearCache()`（`api/endpoints.ts` 3、`App.tsx` 2、`cache.ts` 1、`components/MovieCard.tsx` 6、`pages/home/Home.tsx` 6、`pages/settings/Settings.tsx` 5） | 改成按标签失效后需要逐处映射；`03-contracts.md:319` 只给了 `session.onChange` 与"失效标签"两条规则 |
| **`openMpvUrl` / `localPlaybackUrl` 的外部地址推导** | `components/VideoPlayer.tsx:80-90`（`0.0.0.0`→`127.0.0.1` 改写） | 属于后端 `external-play` 的同款规则（`03-contracts.md:118`），前端这份实现需要与后端保持一致 |

### 9.3 F6（播放器功能包）的卸载检查清单

按 `04-hot-swap.md:105` 的 8 类对象逐项对照本卡 §5：

| 04 §6.3 要求 | 本项目实际 | 计数位置 |
|---|---|---|
| `setTimeout` / `setInterval` 活动数量 | VideoPlayer 有 9 个创建点（4 个无清理），player/ 子系统另有 6 个 | §4.1 |
| `window` / `document` 事件监听 | 播放器子系统共 12 个添加点，全部有配对移除 | §4.2 |
| 进行中的 `fetch`（AbortController 已触发） | 全库**只有 1 处**使用了 `AbortSignal`：`components/VideoPlayer.tsx:400` 创建 `AbortController`，`:401` 传给 `api.subtitleTracks`，`:436-437` 在 effect cleanup 里 `abort()`；`api/client.ts:4,16-17` 会把它透传给 `fetch`。**其余 22 个 `api.*` 调用点都没有 signal** | §9.3.1 |
| Worker 数量 | libass 内部 1 个，随 `dispose()` → `worker.terminate()` | §5.4 |
| `WebGLRenderingContext` 数量 | 1 个（`VRVideoLayer.tsx:56`） | §5.3 |
| ArtPlayer 实例数量 | 1 个创建 / 1 个销毁 | §5.1 |
| `<video>` 元素数量 | 由 ArtPlayer 创建，靠 `REMOVE_SRC_WHEN_DESTROY`+`destroy()` | §5.2 |
| （04 未列但应加）Web Audio | **0 个**，本项目不用 | §5.5 |

**§9.3.1 一个必须修的缺口**：`api/client.ts:4` 声明了 `options?: RequestInit & { signal?: AbortSignal }`，`client.ts:16-17` 也把它透传给 `fetch`，但全库**只有 `components/VideoPlayer.tsx:400-401` 这一处**真正传了 signal（订阅轨列表请求，`:436-437` 里 `abort()`），其余约 22 个调用点（`pages/*`、`components/*` 的所有 `api.*`）都没有。这意味着功能包 `dispose()` 后，进行中的请求仍会 resolve 并调用 `setState`。`03-contracts.md:286` 要求 "请求自动绑定生命周期的 AbortSignal"，F2 必须真正实现，F6 的卸载检查才有意义。

`components/artplayerPluginAss.ts:34`（`fetch(workerUrl)`）与 `player/subtitles.ts:65`（`fetch(baseUrl)`）是两处**绕过 `api/client.ts` 的原生 `fetch`**，也没有 signal，F6 需要单独处理。

### 9.4 F7（测试迁移）的工作量锚点

- 50 个测试里 **31 个**依赖源文件路径，**932 / 999 处断言**位于这些测试中。
- `theme.test.ts` 里有 13 个测试**完全不读源文件**（纯主题解析 + 两个纯函数库），它们是"保留主题相关的纯函数测试"的天然候选（`07-workstreams.md:127`）。
- 迁移建议顺序：`theme.ts` 纯函数（`:103-229`，7 个测试）→ `movieCardCover` 纯函数（`:1315,1505`）→ `useAmbientColor.calculateTheaterPlayerSize`（`:1489`）→ 其余按功能包逐个改写成 RTL/Playwright。

---

## 10. 可疑行为（建议登记 DIFF，待总协调批准）

按 `06-collaboration.md:35`，以下只是观察，**未改动任何代码**，也**未**写入 `09-diff-registry.md`（本卡无权批准）。

| # | 现象 | 证据 | 影响 | 建议 |
|---|---|---|---|---|
| OBS-1 | `App.tsx` 内联的搜索**没有竞态保护**，快速输入时慢响应会覆盖快响应 | `App.tsx:350-362`（无 request id / abort）；对照 `hooks/useSearch.ts:25,29,33` 有 `abortRef` | 搜索结果可能显示成上一个关键词的结果 | 随 F4/F7 修复；同时删除 `hooks/useSearch.ts` 前先把它的竞态保护移植过来 |
| OBS-2 | `clearAllStoreData()` **没有任何调用方** | `cache.ts:28-36`，`grep` 全库仅定义处 | 死代码；但它会清 `mediatree_library`，若将来用于"登出"需注意不要清掉 `mediatree_token` | F1 清理时一并判断去留 |
| OBS-3 | `components/VideoPlayer.tsx` 卸载时**盲清** `document.body` / `documentElement` 的 `overflow` 与 `touchAction` | `VideoPlayer.tsx:1124-1127` 直接赋 `''` | 若同页面其它功能包设置了这两个属性，会被抹掉 | F6 改为保存原值-恢复 |
| OBS-4 | `theme.test.ts:1392` 是一条**负向断言**（`doesNotMatch` 某个 import 路径） | `assert.doesNotMatch(homeSource, /import \{ getMovieCardCover \} from '\.\.\/\.\.\/components\/movieCardCover'/)` | F1 改了路径后这条永远成立，静默失效 | F7 迁移时直接删除或改成正向断言 |
| OBS-5 | 媒体 token 的 `api_base` 判断在**每次读取时**调用 `getApiBase()` | `api/mediaUrls.ts:20` | 若服务器地址在会话中被改，旧 token 会被主动清除（这是**正确**行为）；但如果 `getServerUrl()` 因 localStorage 抛错而回退到内存值，可能与写入时不一致 | 实现时保持语义，不要"优化"掉 |
| OBS-6 | `03-contracts.md:318` 说"应用壳为每个功能包挂载点包一层错误边界"，但现有代码**没有使用** `components/ErrorBoundary.tsx`（死文件），也没有任何运行时错误边界 | `grep ErrorBoundary` → 0；`main.tsx:11-19` 只有 StrictMode/BrowserRouter/TheaterProvider | 现在任何渲染异常会白屏 | F3 必须新建错误边界，**不要**复活这个死文件（它没有 `onReset`，只有静态 `hasError`） |
| OBS-7 | `constants/sortOptions.ts` 被 CLAUDE.md 误列为死文件 | `Favorites.tsx:8`、`FolderPage.tsx:13`、`Browse.tsx:10` | 若按文档删除会导致 3 处编译失败 | 修正 `CLAUDE.md` 的 "Dead files" 段落（属 G7 或 F1 的文档同步） |
| OBS-8 | 滚动位置"只保存不恢复"的不对称 | 写入 5 处、读取仅 3 处（§3.2）；`pages/browse/Browse.tsx:279` 只写，`pages/detail/Detail.tsx` 完全不参与 | 从详情页返回浏览页时滚动位置丢失 | 现状即基线，F1 迁移时保留；若产品要求修复，需先立 DIFF |

---

## 11. 验证记录（实际执行的命令与输出）

### 11.1 文件与行数

```
$ cd frontend/src && find . -type f \( -name '*.ts' -o -name '*.tsx' \) | wc -l
66
$ cd frontend/src && find . -type f \( -name '*.ts' -o -name '*.tsx' \) -print0 | xargs -0 wc -l | tail -1
13991 total
```

### 11.2 基线：`theme:test` 全绿

因为本 worktree 未安装 `node_modules`（`frontend/node_modules` 不存在），我把主工作区的 `node_modules` 临时软链进来跑测试，跑完已删除（`git status --short` 为空）：

```
$ cd frontend && ln -s /Volumes/STU/Code/mediatree/frontend/node_modules ./node_modules
$ npm run theme:test
> mediatree-frontend@0.1.0 theme:test
> node scripts/run-theme-tests.mjs

theme tests passed
...
ℹ tests 50
ℹ suites 0
ℹ pass 50
ℹ fail 0
ℹ cancelled 0
ℹ skipped 0
ℹ todo 0
ℹ duration_ms 42.397583
```

### 11.3 类型检查

```
$ cd frontend && ln -s /Volumes/STU/Code/mediatree/frontend/node_modules ./node_modules
$ ./node_modules/.bin/tsc --noEmit -p tsconfig.json
$ echo "TSC_EXIT=$?"
TSC_EXIT=0
（无输出）
```
`--listFiles` 确认 66 个 `.ts`/`.tsx` **全部**在 TS program 内（包括 10 个死文件与 2 个测试文件），所以 `tsc`/`npm run build` **不会**发现死文件。

### 11.4 F1 破坏面实验

在 `/tmp` 的完整副本上执行（副本已删除，`git status --short` 为空）：

| 实验 | 改动 | 结果 |
|---|---|---|
| A | 仅移走 `src/pages/settings` | `pass 42 / fail 8`，全部 `ENOENT 'src/pages/settings/Settings.tsx'` |
| B | 仅移走 `src/index.css` | `pass 31 / fail 19`，全部 `ENOENT 'src/index.css'` |
| C | 全目录重组 + 只修 3 条模块说明符与 `folderTitle.test.ts` | `pass 27 / fail 23`，剩余 ENOENT 分布见 §6.4 |
| — | 恢复原状 | `pass 50 / fail 0` |
| — | 从错误 CWD 运行 | esbuild `Could not resolve "src/theme.test.ts"`，套件**完全起不来** |

### 11.5 死文件核实

```
$ cd frontend/src && for f in components/ScanToast components/LibraryModal components/PasswordModal \
    components/ErrorBoundary components/JavdbPanel components/ManualScrapeModal components/MovieInfoPanel \
    hooks/useSearch utils/polling utils/vttParser constants/sortOptions; do
    base=$(basename $f)
    grep -rn "$base" . --include=*.ts --include=*.tsx | grep -E "from ['\"].*$base['\"]|import\(.*$base|require\(.*$base"
  done
（前 10 个：无输出）
./pages/favorites/Favorites.tsx:8:import { FAVORITES_SORT_OPTIONS } from '../../constants/sortOptions'
./pages/folder/FolderPage.tsx:13:import { LIBRARY_SORT_OPTIONS } from '../../constants/sortOptions'
./pages/browse/Browse.tsx:10:import { BROWSE_SORT_OPTIONS } from '../../constants/sortOptions'
```

import 图可达性（DFS from `main.tsx`）：
```
=== NOT reachable from main.tsx (production code) ===
  frontend/src/components/ErrorBoundary.tsx
  frontend/src/components/JavdbPanel.tsx
  frontend/src/components/LibraryModal.tsx
  frontend/src/components/ManualScrapeModal.tsx
  frontend/src/components/MovieInfoPanel.tsx
  frontend/src/components/PasswordModal.tsx
  frontend/src/components/ScanToast.tsx
  frontend/src/hooks/useSearch.ts
  frontend/src/utils/polling.ts
  frontend/src/utils/vttParser.ts
counts: total ts/tsx 66  prod 62  reachable 52
```

### 11.6 未验证项（明确标注）

- **运行时未验证**：所有"清理是否真的生效"的结论来自**静态阅读**（配对检查 `addEventListener`/`removeEventListener`、`setTimeout`/`clearTimeout`）。**没有**在浏览器中实测 04 §6.3 的 8 类计数，因为本 worktree 没有可用浏览器环境，且该检查属于 F6/F7 的产出。
- **未验证**：`VRVideoLayer` 在快速切换 VR 模式时的 WebGL context 是否真的归零（§5.3 已标注）。
- **未验证**：`theme:test` 在 F1 完成后的实际通过情况（只能在 F1 实施后验证）。
- **未验证**：`npm run build`（Vite 产物）是否正常——只跑了 `tsc --noEmit`，因为 `vite build` 会写 `frontend/dist/`，属于构建产物，与本卡只读要求冲突。
- 本卡**未**修改 `docs/rust-refactor/lanes/B/STATUS.md`（ADR-012），状态写在 `docs/rust-refactor/lanes/B/B11.md`。
- 本卡**未**修改 `09-diff-registry.md`；§10 的 8 条观察需由总协调决定是否登记。

---

## 12. 对现有规划文档的反馈

1. **`07-workstreams.md:70`** 把 B11 的范围写成"页面和组件的依赖矩阵、单例、localStorage/sessionStorage 键、定时器、播放器资源、`theme.test.ts` 中硬编码的路径、每个文件的行数"。实际产出还需第 8 项"死文件核实"，本卡已补。建议在该行补上"死文件清单核实"。
2. **`05-data-compat.md:58`** 说"store.ts / theme.ts / scroll.ts 中的其他键由 F1 全部列出"。本卡已列出（§3），建议 F1 完成后把 §3 的表格直接并入 `05-data-compat.md` §5，而不是留在本 spec 里。
3. **`04-hot-swap.md:105`** 的 8 类计数里 "Web Audio" 在本项目**为 0**（§5.5），建议标注，避免 F6 误以为漏项。
4. **`07-workstreams.md:127`** F7 的验收"不再依赖源文件路径的断言 ≥ 80%"。按本卡实测 93% 的断言位于路径依赖测试中，这个门槛的真实工作量是 932 处断言，建议在 F7 拆卡时按功能包再分。
5. **`CLAUDE.md` 的 "Dead files" 段落**有一条错误（`constants/sortOptions.ts`，§8.3），建议在 G7 文档同步时修正。
