# `@mediatree/sdk`

> **本目录的类型定义归契约负责人**（`06-collaboration.md` §3 红线 1、`07-workstreams.md` §1）。
> 改 `context/types.ts` 中的契约成员必须先走 CCR。

## F2 做了什么（当前状态）

按 `03-contracts.md` §9 + CCR-001 + CCR-002 实现了 `FeatureContext`，新增目录 `context/`：

| 模块 | 内容 |
|---|---|
| `context/types.ts` | 契约类型：`FeatureContext`、`ApiClient`、`ScopedStorage`、`FeatureLifetime`、`FeatureModule`、`ShellStorageKey` |
| `context/createFeatureContext.ts` | 组装 `FeatureContext`；`defineFeature()`；`SDK_CONTRACT_VERSION = '1.0.0'` |
| `context/apiClient.ts` | 作用域缓存、single-flight、**每个请求自动绑定 `lifetime.signal`**、401 / `detail` 错误信封 |
| `context/apiCache.ts` / `cacheKey.ts` / `sha256.ts` | 缓存与键：`serverUrl \| sha256(token)[:8] \| activeLibrary \| featureId \| contractVersion \| url` |
| `context/storage.ts` | `get/set/remove` 加 `mediatree:<featureId>:`；`raw` 白名单、不加前缀；`session` 分区 |
| `context/lifetime.ts` | `signal` / 受控 timer / 配对监听 / `onDispose` / `dispose()` / `stats()` |
| `context/media.ts` | `resolve` / `ensureToken`（single-flight）/ `downloadUrl`（DIFF-003） |
| `context/navigation.ts` | `locationState()` / `onNavigate()`（CCR-001）、事件总线（含标签失效） |
| `context/session.ts` / `sessionBridge.ts` | 纯测试替身 / 真实的会话只读视图 |
| `api/staff.ts` | DIFF-061：`staffList()` 显式归一化，传输层不解码 |

## 新旧后端都要能用

新增的接口（任务、服务状态、健康检查、自动备份、下载令牌）在 Python 后端上返回 404。相关模块：

- `api/platform.ts`：新增接口。
- `api/errors.ts`：两套客户端共用的 `ApiError`。`isUnsupported` 为真时隐藏入口，`isUnavailable`
  为真表示服务暂停，会自己恢复。
- `libraryLocks.ts`：哪些上锁的媒体库已经输过密码。显示某个媒体库内容的页面用 `components/LibraryGate.tsx` 包住。
- `live.ts` / `tasks.ts`：`/api/events` 事件流，断开时改为轮询 `/api/tasks`。页面在后台时关闭连接，
  因为 HTTP/1.1 下浏览器对同一服务器只有 6 个连接，不能一直占着影响播放。
- `fetchRead.ts`：读取请求断网时隔 1 秒自动重试一次，两套客户端共用。写入、已有回应的（401、4xx）和
  已取消的请求都不重试。
- `progressOutbox.ts`：没存上的播放进度放在本机（`mediatree:player:progress_outbox`），恢复后补传；
  服务器上已有更新的进度时放弃本机的。

测试：`cd frontend && npm test`（Vitest，`test/sdk/**`）。

## F1 做了什么

- 把旧 `src/` 中"跨功能包共享"的模块搬进来：`api.ts`、`api/*`、`cache.ts`、`store.ts`、
  `scroll.ts`、`theme.ts`、`movieTitle.ts`、`scrapers.ts`、`sortOptions.ts`。
- 新增 `index.ts` 作为包入口（**纯 re-export，等价于旧的 `sdk/api.ts`**）。

## 目录

| 路径 | 旧路径 | 说明 |
|---|---|---|
| `index.ts` | （新增） | 包入口：旧 re-export 全保留 + `context/**` |
| `api.ts` | `src/api.ts` | 唯一允许被页面引用的 API 桶（B11 §1.3 约束，实际无违规） |
| `api/client.ts` | `src/api/client.ts` | 单一 `request()`，120s TTL 缓存 + `clearCache` |
| `api/endpoints.ts` | `src/api/endpoints.ts` | 全部类型化接口方法 |
| `api/mediaUrls.ts` | `src/api/mediaUrls.ts` | 媒体 token、`resolveApiUrl` / `resolveMediaUrl`（含 single-flight） |
| `api/session.ts` | `src/api/session.ts` | token / 媒体库 / 服务器地址（S1、S2） |
| `api/types.ts` | `src/api/types.ts` | 共享响应类型（含 DIFF-061 的 `MovieListItem` / `MovieDetail`） |
| `cache.ts` | `src/cache.ts` | 进程内 API 缓存（S4 / K-05）。写请求结束后自动清掉，`ctx.api` 的缓存同时失效；没有改数据的非 GET 请求加 `keepCache: true` |
| `store.ts` | `src/store.ts` | `mediatree_excluded`、`mediatree_ui_prefs` |
| `scroll.ts` | `src/scroll.ts` | `scroll_*` sessionStorage 族 |
| `theme.ts` | `src/theme.ts` | 主题包系统（S7） |
| `movieTitle.ts` | `src/movieTitle.ts` | 标题格式化纯函数 |
| `scrapers.ts` | `src/scrapers.ts` | 刮削器显示元数据与归一化纯函数 |
| `useFocusScope.ts` | （新增） | 弹窗和菜单的焦点：打开时进入、Tab 不出去、Esc 关最上面一层、关闭后回到原处。弹窗直接用 `components/ModalPanel.tsx` |
| `sortOptions.ts` | `src/constants/sortOptions.ts` | 三组排序选项。**不是死文件**（B11 §8.3）：`Favorites` / `FolderPage` / `Browse` 都在用 |

## 明确不在本包

- `components/`：跨功能包共享的 UI（`SortDropdown`、`WatchedBadge`、`ContextMenu`、`EditModal`、
  `CoverPickerModal`）。它们不含跨服务器可变状态（B11 §1.4），F4 时按需内联进功能包或保留为共享 chunk。
- `shell/`：壳级单例与全局样式，`ctx` 由它提供（F3）。
