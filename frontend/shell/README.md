# `@mediatree/shell`

应用壳（app shell）。本卡 F1 只完成目录搬迁，**没有**改造成 03-contracts.md §9 描述的
`FeatureModule` / `mount()` 结构——那是 F3 的工作；F2 先提供 `@mediatree/sdk` 的
`FeatureContext`。

当前内容与旧 `src/` 布局的对应关系：

| 现路径 | 旧路径 | 职责 |
|---|---|---|
| `main.tsx` | `src/main.tsx` | React 根、`BrowserRouter`、`TheaterProvider`、`initializeTheme()` |
| `App.tsx` | `src/App.tsx` | 路由表、顶栏、搜索、库弹窗、扫描 toast（内联 `ScanToast` / `LibraryModal` / `PasswordModal`） |
| `index.css` | `src/index.css` | Tailwind 三层 + `@layer components` 的 glass-* / apple-focus 等全局类。**`theme.test.ts` 有 19 处读它** |
| `theater.tsx` | `src/theater.tsx` | 剧院/沉浸模式状态 |
| `toast.ts` | `src/toast.ts` | toast 单例广播（S5） |
| `taskProgress.ts` | `src/taskProgress.ts` | 任务进度单例广播（S6） |
| `useMediaGridMotion.ts` | `src/hooks/useMediaGridMotion.ts` | 全局网格 FLIP 动画（S14），F3 应保持为壳内部件 |
| `vite-env.d.ts` | `src/vite-env.d.ts` | Vite 客户端类型引用 |

## F1 未做的事（留给后续卡）

- `App.tsx` 仍是单体根组件，8 个页面仍是静态 import；F3 才引入清单加载、错误边界与安全点热替换。
- `toast` / `taskProgress` / `theater` 仍是模块级单例，F2 的 `ctx.ui` / `ctx.theater` 才能消除它们。
- 壳级存储键（`mediatree_token` 等 11 个 + `scroll_*` 族）**一个都没有改**，见 `05-data-compat.md` §5 与 CCR-002。
