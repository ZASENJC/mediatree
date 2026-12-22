# `@mediatree/shell`

应用壳负责导航、主题、清单加载、内置回退和播放期间的替换保护。`main.tsx` 在初始化主题后创建应用壳，异步请求清单，首屏直接使用内置功能。旧 Python 服务缺少清单时仍可打开页面。

`modules/builtinBundle.ts` 按需加载各页面：首页和浏览页有独立入口，其余页面通过 `modules/builtinFeature.tsx` 适配。`App.tsx` 使用 `FeatureMountPoint` 挂载页面。功能包与应用壳共用导航历史，切换时由 `modules/safePoint.ts` 判断时机。参见 [F3](../../docs/rust-refactor/lanes/F/F3.md) 与 [F4a](../../docs/rust-refactor/lanes/F/F4a.md)。

当前内容与旧 `src/` 布局的对应关系：

| 现路径 | 旧路径 | 职责 |
|---|---|---|
| `main.tsx` | `src/main.tsx` | React 根、`HistoryRouter`、`TheaterProvider`、`initializeTheme()` |
| `App.tsx` | `src/App.tsx` | 路由表、顶栏、搜索、库弹窗、扫描 toast（内联 `ScanToast` / `LibraryModal` / `PasswordModal` 组件） |
| `index.css` | `src/index.css` | Tailwind 三层 + `@layer components` 的 glass-* / apple-focus 等全局类。**`theme.test.ts` 有 19 处读它** |
| `theater.tsx` | `src/theater.tsx` | 剧院/沉浸模式状态 |
| `toast.ts` | `src/toast.ts` | toast 单例广播（S5） |
| `TaskIndicator.tsx` | （新增） | 顶栏的任务提示，只在有任务运行时出现 |
| `useLibrarySearch.ts` | `src/hooks/useSearch.ts` 的思路 | 顶栏搜索：防抖、取消旧请求、输入法组字期间不搜 |
| `useScanToast.ts` | `App.tsx` 内联 | 右下角扫描进度 |
| `taskProgress.ts` | `src/taskProgress.ts` | 任务进度单例广播（S6） |
| `useMediaGridMotion.ts` | `src/hooks/useMediaGridMotion.ts` | 全局网格 FLIP 动画（S14） |
| `vite-env.d.ts` | `src/vite-env.d.ts` | Vite 客户端类型引用 |
