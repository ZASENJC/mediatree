# CCR-005 · 允许 `core-service` 声明"无对外路由"

- 提出者 / 车道 / 任务卡：C9b（P1 验证者），由总协调（契约负责人）受理
- 日期：2026-10-23
- 影响的契约：`03-contracts.md` §2（ModuleManifest）、`rust/crates/contracts`（`ModuleKind::owns_routes`、`validate`）
- 版本变化：`manifest.schema` 语义澄清（不升 major，不新增 kind）
- 状态：已批准

## 动机

`02-architecture.md` §2.1 明确规定 `mt-storaged` 是"唯一写者，**无对外路由**"，`plugin-runner` 同样不拥有任何 `routes.yaml` 中的行——它们的接口是 UDS 内部协议（`/cmd/<name>`、`/call`），不是对外 HTTP 路由。

但 `crates/contracts/src/manifest/mod.rs` 把 `core-service` 归类为"拥有路由"：

```rust
pub fn owns_routes(self) -> bool {
    matches!(self, ModuleKind::NativeModule | ModuleKind::CoreService)
}
```

于是 `validate()` 在 `routes` 为空时返回 `KindNeedsRoutes`，而填入假路由又会被 `xtask check-routes` 拒绝（`storaged` 不是 `routes.yaml` 里任何一行的 owner）。

C9b 在 P1 复评时撞上这个死锁，并证明了它无解：

| 写法 | 结果 |
|---|---|
| `routes: []` | `ModuleManifest::validate` → `KindNeedsRoutes` |
| 填入假路由 | `cargo xtask check-routes` → 该路由的 owner 不是 `storaged` |
| 新增一个 kind | 属破坏性变更，且 `xtask` 与 `validate` 都要改 |

**两个二进制本身是好的**（手工起进程验证过）：`mt-storaged` 的 `/internal/ready` 返回 `{"ok":true,...}` 200，`mt-plugin-runner` 返回 `{"ok":true}` 200。

## 变更内容

`ModuleKind::owns_routes` 不再由 kind 单独决定，改为"kind 声明它**可以**拥有路由"，而"是否必须拥有"由 `routes` 的实际内容与 kind 共同判定：

```diff
 pub fn owns_routes(self) -> bool {
-    matches!(self, ModuleKind::NativeModule | ModuleKind::CoreService)
+    // `native-module` always owns at least one public row. A `core-service`
+    // may own rows (gateway and host do) or none at all (storaged and
+    // plugin-runner are internal-only, 02 §2.1), so "may own" is not
+    // "must own".
+    matches!(self, ModuleKind::NativeModule | ModuleKind::CoreService)
 }
+
+/// Whether this kind MUST declare at least one route.
+pub fn requires_routes(self) -> bool {
+    matches!(self, ModuleKind::NativeModule)
+}
```

`validate()` 改为：

```diff
-if self.kind.owns_routes() && self.routes.is_empty() {
+if self.kind.requires_routes() && self.routes.is_empty() {
     return Err(ManifestError::KindNeedsRoutes { kind: self.kind });
 }
```

`xtask check-routes` 的既有规则**保持不变**：任何声明的路由都必须属于该 owner 在 `routes.yaml` 中的行。所以：

- `core-service` 声明 0 条路由 → 合法（storaged / plugin-runner）
- `core-service` 声明 N 条路由 → 每条都必须是它的，否则拒（gateway / host）
- `native-module` 声明 0 条路由 → 仍拒（catalog / metadata 等）

## 影响面

- 需要新增两份 `module.json`：`services/storaged/module.json`、`services/plugin-runner/module.json`，`kind: core-service`、`routes: []`
- `xtask check-routes` 无需改动
- 无 DIFF：这是契约实现的缺陷修正，不改变任何可观察行为
- 不影响 `state_version`、不影响热替换（`storaged` 与 `plugin-runner` 本来就是 `restart-only`）

## 兼容与迁移

- 旧清单（有路由的 core-service）行为不变
- 新清单（无路由的 core-service）从"被拒"变成"被接受"，是放宽
- 无数据格式变化

## 审批

- 契约负责人：批准（2026-10-23，总协调兼任）。理由：`02 §2.1` 与 `03 §2` 在这里本来就冲突，而架构文档（"storaged 无对外路由"）是更根本的约束；把 `owns_routes` 拆成"可以拥有"与"必须拥有"消除了矛盾，且不新增 kind（避免破坏性变更）。
- 总协调：同一人。
