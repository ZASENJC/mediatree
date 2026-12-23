# CCR-002 · `ctx.storage` 的自动前缀会破坏现有壳级存储键

- 提出者 / 车道 / 任务卡：B11（发现于 `specs/frontend-inventory.md` §9.2 与 §3）
- 日期：2026-10-21
- 影响的契约：`frontend/sdk`（`FeatureContext.storage`）；派生影响 `05-data-compat.md` §5
- 版本变化：`1.0.0` → `1.1.0`（新增成员，向后兼容，升 minor）+ 语义澄清（不改签名）
- 状态：已批准

## 动机

`03-contracts.md` §9 定义 `storage: ScopedStorage`，并规定「localStorage 键自动加前缀 `mediatree:<featureId>:`」；`05-data-compat.md` §5 同时要求「切换前后键名和值的格式都必须保持不变」。

**这两条在“壳级键”上是冲突的。** B11 实测出 11 个 localStorage 键 + 1 个 sessionStorage 族（`05-data-compat.md` §5 已补全），它们全部是**跨功能包共享、且必须保持原名**的：

- `mediatree_token` / `mediatree_library` / `mediatree_server_url` / `mediatree_media_token`：认证与服务器绑定。加上前缀等于升级后所有用户被登出。
- `mediatree_active_theme` / `mediatree_custom_themes`：主题。加前缀等于用户自定义主题全部丢失。
- `mediatree_pos_*` / `mediatree_vr_*` / `mediatree_vol`：播放进度、VR 模式、音量。加前缀等于所有人的续播位置清零。
- `mediatree_excluded` / `mediatree_ui_prefs`：用户偏好。
- `scroll_*`（sessionStorage）：滚动位置。

如果一律强制加前缀，这些键全部失效；如果允许功能包绕过前缀随意读写，前缀机制本身就没有意义。

## 变更内容

```diff
 export interface ScopedStorage {
-  get(key: string): string | null
-  set(key: string, value: string): void
-  remove(key: string): void
+  /** 功能包私有作用域：键自动加 `mediatree:<featureId>:` 前缀。 */
+  get(key: string): string | null
+  set(key: string, value: string): void
+  remove(key: string): void
+
+  /** 读取**壳级**键，不加前缀。只允许读取白名单内的既有键（见 05-data-compat.md §5），
+   *  用于兼容迁移期与壳级共享状态。功能包不得用 raw 写入自己的数据。 */
+  raw: {
+    get(key: ShellStorageKey): string | null
+    set(key: ShellStorageKey, value: string): void   // 仅白名单键
+    remove(key: ShellStorageKey): void
+  }
+
+  /** sessionStorage 的对应版本，用于 scroll_* 族。 */
+  session: {
+    get(key: string): string | null
+    set(key: string, value: string): void
+    remove(key: string): void
+  }
 }
+
+/** 白名单由契约固定，不在运行时扩展。 */
+export type ShellStorageKey =
+  | 'mediatree_token' | 'mediatree_library' | 'mediatree_server_url'
+  | 'mediatree_media_token' | 'mediatree_active_theme' | 'mediatree_custom_themes'
+  | 'mediatree_excluded' | 'mediatree_ui_prefs' | 'mediatree_vol'
  ```

## 影响面

- 受影响的模块 / 功能包：`F2`（实现）、`F3`（壳级键的提供者）、`F4`/`F5`/`F6`（消费）。
- 测试：`F2` 需覆盖「`get` 一定加前缀」「`raw` 一定不加前缀」「`raw` 接受白名单外键时抛错」三条。
- harness 规则：不涉及。
- 是否需要新增 DIFF：**否**。

## 兼容与迁移

- 旧键**一个都不改名**，这是硬约束（`05-data-compat.md` §5 的格式陷阱清单）。
- `mediatree_pos_*` / `mediatree_vr_*` 是**带 id 的族**，不在 `ShellStorageKey` 字面量白名单里；`raw.get` 的签名接受模板前缀，实现时用前缀匹配校验（`mediatree_pos_` + 纯数字），不符则抛错。
- 与 Python 后端无关。

## 审批

- 契约负责人：批准（2026-10-21，总协调兼任）。
- 总协调：同一人。此变更**澄清**而非扩大接口：它把「强制前缀」与「键名不变」的既有冲突显式化，并给出可实现的边界。
