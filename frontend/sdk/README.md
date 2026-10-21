# `@mediatree/sdk`（骨架）

> **本目录的类型定义归契约负责人**（`06-collaboration.md` §3 红线 1、`07-workstreams.md` §1）。
> F1 只建立包边界，不改任何对外类型。

## F1 做了什么

- 把旧 `src/` 中"跨功能包共享"的模块搬进来：`api.ts`、`api/*`、`cache.ts`、`store.ts`、
  `scroll.ts`、`theme.ts`、`movieTitle.ts`、`scrapers.ts`、`sortOptions.ts`。
- 新增 `index.ts` 作为包入口（**纯 re-export，等价于旧的 `sdk/api.ts`**）。
- 每个模块内部逻辑**一行都没改**，只改了相对 import 路径。

## F2 要做的事（本卡不做）

按 `03-contracts.md` §9 实现：

- `FeatureContext`：`api` / `media` / `session` / `navigate` / `locationState` / `onNavigate` /
  `events` / `ui` / `theme` / `storage` / `lifetime` / `host`。
- 按作用域隔离的 API 缓存，键为
  `serverUrl | sha256(token)[:8] | activeLibrary | featureId | contractVersion | url`，同键请求合并且
  **每次请求自动绑定 `ctx.lifetime.signal`**（现状全库只有 1 处传 signal，见 B11 §9.3.1）。
- `ScopedStorage`：`get/set/remove` 自动加 `mediatree:<featureId>:` 前缀；`raw` 只接受
  `05-data-compat.md` §5 白名单里的壳级键且**不加前缀**；`session` 对应 `scroll_*` 族（CCR-002）。
- 生命周期工具：`signal`、受控 `setTimeout/setInterval`、`addEventListener`、`onDispose`。

## 目录

| 路径 | 旧路径 | 说明 |
|---|---|---|
| `index.ts` | （新增） | 包入口，纯 re-export |
| `api.ts` | `src/api.ts` | 唯一允许被页面引用的 API 桶（B11 §1.3 约束，实际无违规） |
| `api/client.ts` | `src/api/client.ts` | 单一 `request()`，120s TTL 缓存 + `clearCache` |
| `api/endpoints.ts` | `src/api/endpoints.ts` | 全部类型化接口方法 |
| `api/mediaUrls.ts` | `src/api/mediaUrls.ts` | 媒体 token、`resolveApiUrl` / `resolveMediaUrl`（含 single-flight） |
| `api/session.ts` | `src/api/session.ts` | token / 媒体库 / 服务器地址（S1、S2） |
| `api/types.ts` | `src/api/types.ts` | 共享响应类型 |
| `cache.ts` | `src/cache.ts` | 进程内 API 缓存（S4 / K-05） |
| `store.ts` | `src/store.ts` | `mediatree_excluded`、`mediatree_ui_prefs` |
| `scroll.ts` | `src/scroll.ts` | `scroll_*` sessionStorage 族 |
| `theme.ts` | `src/theme.ts` | 主题包系统（S7） |
| `movieTitle.ts` | `src/movieTitle.ts` | 标题格式化纯函数 |
| `scrapers.ts` | `src/scrapers.ts` | 刮削器显示元数据与归一化纯函数 |
| `sortOptions.ts` | `src/constants/sortOptions.ts` | 三组排序选项。**不是死文件**（B11 §8.3）：`Favorites` / `FolderPage` / `Browse` 都在用 |

## 明确不在本包

- `components/`：跨功能包共享的 UI（`SortDropdown`、`WatchedBadge`、`ContextMenu`、`EditModal`、
  `CoverPickerModal`）。它们不含跨服务器可变状态（B11 §1.4），F4 时按需内联进功能包或保留为共享 chunk。
- `shell/`：壳级单例与全局样式，F2 的 `ctx` 由它提供。
