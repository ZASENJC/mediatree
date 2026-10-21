# CCR-004 · SDK 增加 `FeatureLifetime` 的 teardown 与 `ApiClient` 的自省接口

- 提出者 / 车道 / 任务卡：F2（实现中发现，见 `lanes/F/F2.md` §2.2）
- 日期：2026-10-21
- 影响的契约：`frontend/sdk`（`03-contracts.md` §9）；无后端影响
- 版本变化：`1.0.0` → `1.1.0`（新增成员，向后兼容）
- 状态：已批准

## 动机

F2 实现 `FeatureContext` 时发现两处**只增不改**的缺口，不补则下游卡无法完成验收：

### 1. `FeatureLifetime` 没有 teardown 入口

`03-contracts.md` §9 只写了"所有定时器、事件监听、请求、Worker … 必须通过 `ctx.lifetime` 创建"，**没有定义如何统一释放**。

后果是具体的：
- **F3（应用壳）无法卸载任何功能包** —— 没有 `dispose()` 就没有"卸载"这个动作；
- **F6（播放器）的卸载检查无法断言** —— 04 §6.3 要求 dispose 后 8 类计数归零，但没有入口就无法触发、也无法读取计数。

### 2. `ApiClient` 无法自省

契约要求缓存键包含 6 个维度（`serverUrl | sha256(token)[:8] | activeLibrary | featureId | contractVersion | url`），也要求"按标签失效"。但没有任何接口能：
- **验证键格式符合契约**（否则"键符合契约"只是一句声明，不是可测的事实）；
- **触发按标签失效 / 整体清空**（`session.onChange` 时的清空语义无法测试）。

## 变更内容

```diff
 export interface FeatureLifetime {
   signal: AbortSignal
   setTimeout: typeof setTimeout
   setInterval: typeof setInterval
   clearTimeout(id: unknown): void
   clearInterval(id: unknown): void
   addEventListener(...): void
   onDispose(fn: () => void | Promise<void>): void
+  /** 释放全部受管资源。幂等，返回同一个 promise。 */
+  dispose(): Promise<void>
+  /** dispose 是否已完成。 */
+  readonly disposed: boolean
+  /** 受管资源计数，供 04 §6.3 的卸载检查断言。 */
+  stats(): { timeouts: number; intervals: number; listeners: number; disposers: number }
 }

 export interface ApiClient {
   request<T>(...): Promise<T>
+  /** 按契约规则算出这个 URL 的缓存键（可测）。 */
+  cacheKey(url: string): string
+  /** 按失效标签清除（例如 `movies:/m1`）。 */
+  invalidate(tags: readonly string[]): void
+  /** 整体清空（`session.onChange` 使用）。 */
+  clear(): void
+  /** 缓存自省：条目数与进行中的合并数。 */
+  stats(): { cached: number; inflight: number }
+  readonly scope: string
 }
```

## 影响面

- **F2 已按此实现**（123 个测试覆盖），不需返工；
- F3 用 `dispose()` 卸载、用 `stats()` 做安全保障；F6 用 `stats()` 完成 04 §6.3 的计数断言；
- F7 的测试迁移会依赖 `cacheKey()` 与 `stats()`；
- 不影响任何 HTTP 行为，不需要新增 DIFF。

## 兼容与迁移

- 纯新增成员，旧功能包不使用即可；
- 不影响 `state_version`（前端功能包无该字段）；
- 与 Python 后端完全无关。

## 审批

- 契约负责人：批准（2026-10-21，总协调兼任）。不补则 F3 的"卸载"与 F6 的"计数归零"都无法实现或断言。
- 总协调：同一人，确认不属破坏性变更。
