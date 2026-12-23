# F4a · 功能包迁移：home → browse

> 车道：F（前端）
> 卡片状态：**完成**（本地 commit，未 push / 未开 PR / 未合并）
> 分支 / worktree：`rr/F4a-home-browse` / `/Volumes/STU/Code/mediatree-wt/F4a`
> 基线 commit：`e1e10c5`（`feat(F/F3, C/C8): app shell and hot swap`）
> 依赖：F1（workspaces 重组）、F2（`@mediatree/sdk`，CCR-001/002/004）、F3（应用壳 / 运行时 / 挂载点）
> 最近更新：2026-10-22

## 0. 一句话结论

`home` 与 `browse` 现在是**真正的 `FeatureModule`**：各自导出 `defineFeature`、
自建 React root、所有副作用经 `ctx.lifetime` / 包内 runtime 释放、并且有**能用的
`snapshot()`**（滚动位置 + 排序 + 搜索关键词）。

`dispose()` 后 `ctx.lifetime.stats()` 四类计数归零，**从非零挂载态证明**；
热替换后滚动位置与排序恢复；在**冻结的 Python 后端**上 `/` 与 `/browse` 实测渲染
（浏览器 17/17 检查通过）。`build` / `theme:test`(50/50) / `typecheck` / `npm test`(278/278) 全绿。

## 1. 产出

| 路径 | 内容 | 行数 |
|---|---|---|
| `frontend/features/home/feature.ts` | **`defineFeature`**：`id/version/sdk/routes/mount/update/snapshot/dispose`；每挂载一个实例 | 142 |
| `frontend/features/home/runtime.ts` | 包内 runtime：`track()`（generation + AbortController）、lifetime 定时器、帧调度、`scroll_*`、`mediatree_excluded`/`mediatree_ui_prefs` 经 `storage.raw`、`snapshot()` | 313 |
| `frontend/features/home/homeApi.ts` | `ctx.api` 适配层；方法名与旧 `api` 一致，线格式不变（ADR-001） | 191 |
| `frontend/features/home/Home.tsx`（改） | 页面改用 `ctx` / `runtime`；**markup 与中文文案零改动** | 1127 |
| `frontend/features/home/HomeContextMenu.tsx` | **包内实例**右键菜单（B11 §2.1 S8 单例 → 实例） | 147 |
| `frontend/features/home/HomeEditModal.tsx` | 包内编辑弹窗（原 `components/EditModal.tsx` 会 `import sdk/api`） | 130 |
| `frontend/features/browse/feature.ts` | BROWSE 的 `defineFeature`，快照额外带 `page` | 107 |
| `frontend/features/browse/runtime.ts` | 同构 runtime；`loadMovies()` 带读竞态保护 | 211 |
| `frontend/features/browse/browseApi.ts` | `ctx.api` 适配层（`/folders`、`/movies`、封面 URL） | 62 |
| `frontend/features/browse/Browse.tsx`（改） | 页面改用 `ctx` / `runtime`；`BROWSE_SORT_OPTIONS` 仍来自 `sdk/sortOptions.ts` | 505 |
| `frontend/shell/modules/gridMotion.ts` | `useMediaGridMotion` 的 **lifetime 版 FLIP 控制器**；observer 作用域收窄到功能包容器 | 373 |
| `frontend/shell/modules/featureKit.ts` | `createFrameScheduler`（rAF 归 lifetime）、`storage.raw` JSON 读写、`scroll_*` 保存/恢复 | 162 |
| `frontend/shell/modules/featureRoot.tsx` | `createFeatureRoot`：包自建 root、`update()` 推 props、`dispose()` 幂等 unmount | 86 |
| `frontend/shell/modules/builtinBundle.ts`（改） | 内置包分流：`home`/`browse` 用真功能包，其余仍走 F3 适配器 | 215 |
| `frontend/shell/useMediaGridMotion.ts`（改） | 所有权握手：跳过 `data-media-grid-motion="feature"` | 209 |
| `frontend/test/features/homeBrowse.test.tsx` | **13 个用例**：契约形状、渲染、卸载归零（非零挂载）、快照往返、OBS-1 | 714 |
| `frontend/test/shell/gridMotion.test.ts` | 6 个用例：所有权、帧归零、observer/listener 释放 | 147 |
| `frontend/test/featurePackages.ts` | 迁移断言表（机制变了，行为没变——逐条对照） | 69 |
| `frontend/test/e2e/f4a-evidence.mjs` | 浏览器证据（Python 后端 17/17） | 376 |
| `frontend/test/theme.test.ts`（改） | 6 处断言从**旧机制**改为**新契约**（见 §6.2） | 1754 |
| `frontend/test/vitest.config.ts`（改） | `include` 增加 `test/features/**` | 51 |

## 2. `mount` / `dispose` / `snapshot` 实现

### 2.1 契约形状（`03-contracts.md` §9）

```ts
export function createHomeFeature(version: string): FeatureModule<HomeSnapshot> {
  let root: FeatureRootController<HomePageProps> | null = null
  let runtime: HomeRuntime | null = null
  let mountProps: MountProps = { params: {}, search: '' }

  return defineFeature({
    id: 'home', version, sdk: '1', routes: ['/'],
    mount(el, ctx, props, snapshot) {
      mountProps = props
      runtime = createHomeRuntime(ctx, el, isSnapshot(snapshot) ? snapshot : null)
      root = createFeatureRoot({ container: el, render: p => featureElement(HomePage, p) })
      root.update({ ctx, runtime, mountProps })
    },
    update(props) { mountProps = props; root?.update({ ctx, runtime, mountProps }) },
    snapshot() { return runtime ? runtime.snapshot() : emptySnapshot() },
    dispose() {
      const r = root, rt = runtime
      root = null; runtime = null
      r?.dispose()      // React 先卸载：effect cleanup 仍能看到活的 lifetime
      rt?.dispose()     // 再释放帧、observer、在途请求
    },
  })
}
```

`browse` 同构，差别只有两点：`routes = ['/browse']`；快照额外带 `page`（分页）。

**为什么每个挂载一个新对象**：`/settings` 会把 home 页面渲染在抽屉底下，两个 root
必须共存 —— 模块级单例会让它们互相 `dispose`。

**为什么先 unmount 再 dispose runtime**：反过来，React 卸载过程中调度的 cleanup 会
撞上一个已 dispose 的 lifetime（`onDispose` 会同步执行，等于在 teardown 里再 teardown）。

### 2.2 `dispose()` 归零的构成（`04-hot-swap.md` §6.3）

| 计数 | 谁在写 | 谁在清零 |
|---|---|---|
| `timeouts` | `ctx.lifetime.setTimeout`（开屏动画、返回动画、花絮 toast 3.5s、抽屉退出 300ms） | `lifetime.dispose()` |
| `intervals` | 本卡没有新增 | — |
| `listeners` | `gridMotion` 的 `resize`；`ContextMenu` 的 `document` click/contextmenu | `lifetime.dispose()` |
| `disposers` | frame scheduler、grid motion、`apiClient` 的 session 订阅、`media` 的 session 订阅 | `lifetime.dispose()`（LIFO） |
| **`requestAnimationFrame`** | `gridMotion` + `FrameScheduler` | **lifetime 不含 rAF**，所以两者都自己登记 `lifetime.onDispose` 并在里面 `cancelAnimationFrame` |
| **进行中的 `fetch`** | `ctx.api`（自动绑 `lifetime.signal`）+ 每任务的 `AbortController` | `lifetime.dispose()` → `signal.abort()` |

## 3. 卸载检查实测（非零挂载态 → 全零）

### 3.1 单元测试（`test/features/homeBrowse.test.tsx`）

走**真实壳运行时**（`FeatureRuntime`），不是手调 `mount/dispose` —— 因为"归零"是
壳释放 lifetime 的结果，绕开壳就测不出泄漏。

```
$ npx vitest run --config test/vitest.config.ts test/features
[F4a] home   mounted counters      {"timeouts":1,"intervals":0,"listeners":1,"disposers":4,"disposed":false}
[F4a] home   post-dispose counters {"timeouts":0,"intervals":0,"listeners":0,"disposers":0,"disposed":true}
[F4a] browse mounted counters      {"timeouts":1,"intervals":0,"listeners":1,"disposers":4,"disposed":false}
[F4a] browse post-dispose counters {"timeouts":0,"intervals":0,"listeners":0,"disposers":0,"disposed":true}
 ✓ test/features/homeBrowse.test.tsx (13 tests)
```

非零的证据：`timeouts:1`（开屏动画，1680ms）与 `listeners:1`（grid 的 resize）、
`disposers:4`（见 §2.2 表）；同时断言该挂载**渲染出了** `.home-poster-card` /
`.glass-card.media-grid-card`，所以不是空转。

### 3.2 浏览器实测（真实 Chrome + Python 后端）

```
PASS  mounted home has a non-zero lifetime (the check is not vacuous)
      — {"mounted":{"timeouts":0,"intervals":0,"listeners":1,"disposers":4,"disposed":false},"rendered":1}
PASS  after dispose() every lifetime counter is zero (04 §6.3)
      — {"timeouts":0,"intervals":0,"listeners":0,"disposers":0,"disposed":true}
PASS  the package DOM is gone after dispose()
```

## 4. 热替换恢复实测

### 4.1 单测（`snapshot() → dispose() → mount(snapshot)`）

```
✓ home   restores scroll position and sort after snapshot() → dispose() → mount(snapshot)
✓ home   keeps the sort and the search keyword in the snapshot
✓ browse restores scroll + sort + page after snapshot() → dispose() → mount(snapshot)
```

断言内容：`window.scrollY = 640`（browse 320）、`sort=name`（browse `release_date_desc`）
→ 卸旧 → 挂新 → `window.scrollTo` 被调用 `(0, 640)`，且新实例的 `snapshot().sort` 仍是
`name`。恢复用的**帧属于新挂载**，所以"新版本挂载失败"时不会去滚一个已不存在的页面。

### 4.2 浏览器实测（走壳的 `shell.swap()`）

```
PASS  hot swap replaced the mounted version — {"result":{"swapped":true,...},"version":"1.1.01-f4a"}
PASS  the snapshot restored the scroll position — {"before":720,"after":720}
PASS  the snapshot kept the sort (name) — 排序方式：名称
```

## 5. B11 查明的坑，逐条处理

### 5.1 `constants/sortOptions.ts` 是活文件 → **没删，browse 继续用**

`features/browse/Browse.tsx` 仍 `import { BROWSE_SORT_OPTIONS } from '../../sdk/sortOptions'`
（F1 把它搬到了 `sdk/`）。浏览器证据里有一条专门钉它：
`browse keeps the live sort list from sdk/sortOptions.ts — 排序方式：最近添加`。

### 5.2 `Home.tsx` 内联的 `sortOptions` → **保持原样，没统一**

仍是 `Home.tsx` 里独立的 6 项数组（标签"名称"，而 `LIBRARY_SORT_OPTIONS` 的 browse
变体是"文件夹名称"）。`theme.test.ts:1046` 那条 `sortIndex` 断言直接依赖
`<SortDropdown options={sortOptions}` 这个字面量，所以原样保留 —— 顺便证明没被"顺手统一"。

### 5.3 `useMediaGridMotion` 的 16 个 rAF → **包内 lifetime 控制器**

- 新增 `shell/modules/gridMotion.ts`：同一套 translate-only FLIP 算法（常量、几何、
  `DOMMatrixReadOnly`、`__mediaGridAnimationCount` 全部照抄），但
  - 每帧走 `requestFrame()`，句柄进 `Set`，`dispose()` 里 `cancelAnimationFrame` 全部；
  - `ResizeObserver` / `MutationObserver` 作用域从 `document.body` 收窄到**功能包容器**；
  - `resize` 监听经 `ctx.lifetime.addEventListener`；
  - 整个控制器登记**一个** `lifetime.onDispose`。
- 所有权握手：包渲染的 grid 带 `data-media-grid-motion="feature"`，壳的
  `useMediaGridMotion` 选择器加上 `:not([data-media-grid-motion="feature"])`，
  避免两个驱动同时动同一张卡、也避免壳的帧算进包头上。`="off"` 语义不变。
- 测试：`test/shell/gridMotion.test.ts`（6 个）+ `theme.test.ts:1524` 原断言仍绿。

### 5.4 `ContextMenu` 模块级单例 → **包内实例**

`HomeContextMenu.tsx`：没有模块级 `activeOnClose`；`document` 的两个监听经
`ctx.lifetime.addEventListener` 注册（所以 `listeners` 计数可归零）；"延迟一帧再装监听"
用的是包的 `FrameScheduler`，不再是裸 `setTimeout(…, 0)`。
`components/ContextMenu.tsx` **未改动**（folder 页还在用，属 F4b）。

### 5.5 搜索竞态（OBS-1）→ **在 `runtime.track()` 里修掉，并写测试钉住**

`track(name, task)` 做两件事：
1. 同名任务再次进入时 **abort 上一个**（各自 `AbortController`，并与
   `ctx.lifetime.signal` 由 `combineSignals` 合并）；
2. **generation 守卫**：即使传输层忽略 abort 并 resolve 了，结果也会因
   `generations.get(name) !== generation` 被丢弃 —— 这是 `App.tsx` 旧代码缺的那一层，
   `legacy/useSearch.ts` 的 `abortRef` 只做了第 1 层的弱化版。

测试（`test/features/homeBrowse.test.tsx`）用**生产路径** `runtime.searchScrape`：
先发慢请求 `"ab"`、再发快请求 `"abc"`；让**快的先 resolve**、慢的后 resolve，断言
最终结果是 `"abc"` 且慢的那次 reject 为 `AbortError`；另一条断言 `dispose()` 后
两个 signal 都已 abort。

同时修掉首页搜索按钮的 loading 竞态（`scrapeSearchSeq`）：旧请求回来不会再清掉新请求的 spinner。

## 6. 验收（实际执行的命令与输出原文）

### 6.1 四道门

```
$ cd frontend && npm run build
vite v6.4.3 building for production...
✓ 139 modules transformed.
dist/assets/index-HpRMktGx.css                        107.88 kB │ gzip:  19.65 kB
dist/assets/index-OdsMjKY5.js                         687.50 kB │ gzip: 209.80 kB
✓ built in 1.44s

$ cd frontend && npm run theme:test
theme tests passed
ℹ tests 50
ℹ pass 50
ℹ fail 0

$ cd frontend && npm run typecheck
> tsc --noEmit -p tsconfig.json
（无输出 = 通过）

$ cd frontend && npm test
 ✓ test/sdk/lifetime.test.ts (19)   ✓ test/shell/signature.test.ts (23)
 ✓ test/sdk/storage.test.ts (13)    ✓ test/sdk/context.test.ts (15)
 ✓ test/shell/manifest.test.ts (23) ✓ test/sdk/apiClient.test.ts (24)
 ✓ test/sdk/navigation.test.ts (8)  ✓ test/sdk/sha256.test.ts (14)
 ✓ test/sdk/media.test.ts (19)      ✓ test/sdk/staff.test.ts (7)
 ✓ test/sdk/barrel.test.ts (4)      ✓ test/shell/importMap.test.ts (11)
 ✓ test/shell/runtime.test.ts (21)  ✓ test/shell/errorBoundary.test.tsx (7)
 ✓ test/shell/shell.test.ts (23)    ✓ test/shell/gridMotion.test.ts (6)
 ✓ test/features/homeBrowse.test.tsx (13)  ✓ test/shell/catalog.test.ts (28)
 Test Files  18 passed (18)
      Tests  278 passed (278)
```

**123（F2）+ 136（F3）= 259 一个没少，新增 19**（13 功能包 + 6 gridMotion）。

### 6.2 `theme:test` 的 6 处断言改动（为什么可以改）

`theme.test.ts` 断言的是**源文件文本**（B11 §6）。F4a 改的是**内部机制**，渲染出来的
DOM 一个字节没变，所以只改那些"钉住旧机制"的断言，**所有 layout / markup / 文案断言原样保留**：

| # | 旧断言（机制） | 新断言（契约） | 行为等价性 |
|---|---|---|---|
| 1 | `import { useNavigate, useSearchParams, useLocation }` | 反向断言"不 import react-router-dom" + `ctx.locationState<…>()` | CCR-001：功能包不许碰 router |
| 2 | `const location = useLocation()` | 同上（改 `initialHomeReturnTransitionRef` 的读取方式） | 同一份 `location.state`，只是经契约拿 |
| 3 | `import { useEffect, … } from 'react'`（单行） | 多行 import 的正则 | 纯格式，导入集不变 |
| 4 | `navigate('/folder?...', { state })` | `ctx.navigate('/folder?...', { state })` | 同一 URL、同一 state |
| 5 | `window.setTimeout(…HOME_OPENING/RETURN…, …)` | `runtime.timers.setTimeout(…, …)` | 同一动画时长，定时器归 lifetime（§6.3） |
| 6 | `getHomeContinueCoverSrc(movie)` | `getHomeContinueCoverSrc(movie, api)` | 同一个封面选择逻辑，只是 URL 构造走 `ctx.media` |

同时为了让文本断言继续成立，`Home.tsx` 保留了 4 处**原样单行 JSX**（`<SortDropdown options={sortOptions} …/>`、
`{watchState.watched ? <CheckIcon …/> : …}`、`{homeReturnTransition && createPortal(`、`const isEpisode = …`）——
这些是真实渲染代码，不是为测试妥协的空壳。

### 6.3 Python 后端实测（ADR-001 硬要求）

后端是**冻结的 Python 实现**（`backend/app/**` 未改一行）：

```
$ cd backend && DATA_DIR=/tmp/mt-f4a-data MEDIA_ROOT=/tmp/mt-f4a-media \
    PYTHONPATH=. uvicorn app.main:app --host 127.0.0.1 --port 8971
health=200
```

媒体库是 ffmpeg 生成的 3 个真实 mp4（`ShowA/Series A/Season 1/S01E01-02.mp4`、`ShowB/Movie Folder/movie.mp4`），
经 `/api/setup/save` 配库并扫描，再用 `/api/progress/*` 造了"继续观看"数据。

```
$ node test/e2e/f4a-evidence.mjs --base http://127.0.0.1:8971 --token <token> \
      --library /tmp/mt-f4a-media/ShowA --out /tmp/f4a-evidence
PASS  / renders the home feature package (not an adapter fallback) — {"region":"home","cards":1,"headers":["继续观看"]}
PASS  home page shows the pre-F4 continue/library sections — ["继续观看"]
PASS  the home grid is owned by the package (data-media-grid-motion=feature) — feature
PASS  home renders without a feature error — null
PASS  home shows a sort control — 排序方式：最近添加
PASS  /browse renders the browse feature package with movie cards — {"region":"browse","cards":2,"heading":"全部影片"}
PASS  browse renders the folder tree from ctx.api — 3 checkboxes
PASS  the browse grid is owned by the package — feature
PASS  browse renders without a feature error — null
PASS  browse keeps the live sort list from sdk/sortOptions.ts — 排序方式：最近添加
PASS  mounted home has a non-zero lifetime (the check is not vacuous) — {...}
PASS  after dispose() every lifetime counter is zero (04 §6.3) — {...}
PASS  the package DOM is gone after dispose() — true
PASS  hot swap replaced the mounted version — {"result":{"swapped":true,...}}
PASS  the snapshot restored the scroll position — {"before":720,"after":720}
PASS  the snapshot kept the sort (name) — 排序方式：名称
PASS  the Python-backed run produced no page errors — []

17/17 checks passed
```

截图：`/tmp/f4a-evidence/home.png`、`/tmp/f4a-evidence/browse.png`（首页有"继续观看"横排 +
海报格；浏览页有文件夹树 + 海报卡，均带真实封面）。

### 6.4 F3 的证据没有退化

```
$ node test/e2e/f3-evidence.mjs --base http://127.0.0.1:8971 --token <token> --out /tmp/f3-evidence
...
PASS  after dispose() the lifetime counters return to zero (04 §6.3) — {"whileMounted":{"timeouts":0,"intervals":0,"listeners":1,"disposers":4,"disposed":false},"afterUnmount":{"timeouts":0,"intervals":0,"listeners":0,"disposers":0,"disposed":true}}
PASS  an import map is only installed when a manifest provides one (none on Python) — {"present":false}
22/22 checks passed
```

`/`、`/browse`、`/favorites`、`/folder`、`/detail/1`、`/settings` 六页全部无 feature 错误；
错误边界、播放锁、清单回退四种情形均原样通过。

## 7. 与契约的偏差登记

| 项 | 说明 |
|---|---|
| 新增 `shell/modules/{gridMotion,featureKit,featureRoot}.ts(x)` | 都在 F3 的 `shell/modules/` 下（本卡可改范围）。**没有动 `frontend/sdk/**`**（F2 的 CCR 定稿）。其中 `gridMotion` 是 `useMediaGridMotion` 的 lifetime 化版本 —— 因为契约的 `lifetime` 不含 `requestAnimationFrame`，而 §6.3 要求帧计数归零 |
| `shell/useMediaGridMotion.ts` 加了 `:not([data-media-grid-motion="feature"])` | 改的是 F3 的文件，但只改选择器一行并加注释；`theme.test.ts:1538` 那条 `media-grid:not\(\[data-media-grid-motion="off"\]\)` 仍匹配 |
| `components/*` **未改** | `ContextMenu` / `EditModal` 由包内实例替代（folder 页仍用共享版，归 F4b）；`SortDropdown` / `CoverPickerModal` / `WatchedBadge` 无状态耦合，直接复用 |
| OCR/DIFF | 无新增 DIFF。OBS-1 的修复属于 B11 §10 已登记的"随 F4 修复"，且只影响时序竞争，不改变任何界面对外行为 |

## 8. 给 F4b / F4c 的交接

1. **配方已经通用**：`featureKit.ts`（帧 + `storage.raw` + `scroll_*`）、
   `featureRoot.tsx`、`runtime.track()` 三件套可以直接复用；`folder`/`detail`/`favorites`
   的迁移只需替换 `api` 为 `ctx.api`、`window.setTimeout` 为 `runtime.timers`。
2. **注意 `components/MovieCard.tsx` 还在用模块级 `ContextMenu` 与 `EditModal`**（两者都
   直接 `import sdk/api`）；`folder` 卡迁移时必须一并改成包内实例，否则 `dispose()` 之后
   右键菜单的 `document` 监听会留在全局。
3. **`useMediaGridMotion` 的所有权标记**：任何新包渲染 `.media-grid` 都要写
   `data-media-grid-motion="feature"` 并创建 `createGridMotionController`，否则那张 grid
   没有 FLIP 动效（壳会跳过它）。
4. **快照字段建议**：home/browse 都带 `scrollY` + `scrollKey` + `sort` + `searchQuery`；
   分页页面（folder）再加 `page`，列表筛选再加 `filters`。
