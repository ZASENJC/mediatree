# CCR-001 · `FeatureContext` 缺少读取 `location.state` 的成员

- 提出者 / 车道 / 任务卡：B11（规格探索者，发现于 `specs/frontend-inventory.md` §9.2）
- 日期：2026-10-21
- 影响的契约：`frontend/sdk`（`FeatureContext`）；派生影响 `03-contracts.md` §9
- 版本变化：`1.0.0` → `1.1.0`（新增成员，向后兼容，升 minor）
- 状态：已批准

## 动机

现有前端用 React Router 的导航状态传递跨页面的过渡信息，共 3 处：

| 位置 | 用途 |
|---|---|
| `App.tsx:62,98-106` | `settingsBackgroundLocation`：设置抽屉以背景路由方式打开，关闭后回到原页面 |
| `pages/home/Home.tsx:169-173` | `homeReturnTransition`：从文件夹返回首页时播放入场动画 |
| `pages/folder/FolderPage.tsx:46-48` | `folderTransition`：首页进入文件夹时的过渡方向 |

`03-contracts.md` §9 当前的 `FeatureContext` 只有 `navigate(to, opts?: { replace, state })`，**能写不能读**。功能包被拆分后，`Home` / `FolderPage` 各自是独立包，无法直接 `useLocation()`（那是 shell 的职责）。若不补，F4 拆分后首页与文件夹之间的入场动画会静默消失——这是用户可见的产品回退。

## 变更内容

```diff
 export interface FeatureContext {
   ...
   navigate(to: string, opts?: { replace?: boolean; state?: unknown }): void
+  /** 读取当前路由的导航状态。返回值即最近一次 navigate 传入的 state。 */
+  locationState<T = unknown>(): T | null
+  /** 订阅导航变化（含 state 变化）。用于功能包在不重新 mount 的情况下响应返回动画。 */
+  onNavigate(cb: (info: { pathname: string; search: string; state: unknown }) => void): Unsubscribe
   ...
 }
```

## 影响面

- 受影响的模块 / 功能包：`F2`（SDK 实现）、`F3`（应用壳提供实现）、`F4`（home / folder / settings 三个功能包消费）。
- 测试：`F2` 需新增单元测试覆盖 state 的读写往返与 `onNavigate` 的退订。
- harness 规则：不涉及（纯前端）。
- 是否需要新增 DIFF：**否**。这是新增能力，不改变任何现有 HTTP 行为或数据格式。

## 兼容与迁移

- 新旧代次可以共存：新增成员，旧功能包不使用即可。
- 不影响 `state_version`（前端功能包没有该字段）。
- 与 Python 后端完全无关，回退到 Python 后端时同样可用。

## 审批

- 契约负责人：批准（2026-10-21，总协调兼任）。理由：不补则 F4 必然丢失用户可见的过渡动画，且该能力无法在功能包边界外自行实现。
- 总协调：同一人，已确认不属破坏性变更。
