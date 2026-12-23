# `contracts`

MediaTree 的契约 crate（任务卡 **C2**）。它是 Rust 实现与前端 SDK 之间唯一的类型来源，
也是 `contracts/*.schema.json` 的生成者。

所有者车道见 `docs/rust-refactor/07-workstreams.md` 第 1 节；成员列表见 `rust/Cargo.toml`。
`cargo xtask check-owners` 会检查本 README 仍然存在。

## 模块

| 模块 | 内容 | 规格 |
|---|---|---|
| `error` | 错误信封（7 种场景），逐字复刻 FastAPI 的 `{"detail": ...}` | 03 §1.1 |
| `manifest` | `ModuleManifest`（`module.json`）与其全部字段、枚举、校验 | 03 §2 |
| `events` | 事件信封（ULID `id`、`type`、`version`、`source`、`ts`、`key`、`data`）与已登记的事件类型 | 03 §5、02 §3.2 |
| `routes` | `contracts/routes.yaml` 的 103 行路由表（生成物，勿手改） | 03 §1 |
| `dto` | 各路由的请求/响应 DTO | 03 §1.2、§1.2 序列化规则 |
| `pyjson` | `py_json_dumps` 的边界说明与再导出 | 03 §1.2、05 §1 |
| `schema` | `contracts/*.schema.json` 的生成入口（测试里跑） | 03 §2、§5 |

## 三条序列化规则（03 §1.2，不得"顺手修正"）

1. **`null` 与缺省字段不同。** 语料里有 `absent + null + present` 三态字段（例如
   `metadata.alternative_covers` 的 `covers[].language`）。三态用
   `Option<Option<T>>` + `skip_serializing_if` 表达：`None` = 缺省，`Some(None)` = `null`，
   `Some(Some(v))` = 有值。
2. **`int` 与 `float` 不同。** `user_state.progress.get` / `progress.save` 的 `position` 与
   `progress_percent` 在语料里既有 `1800.0` 也有 `0`。用
   [`dto::ProgressNumber`] 原样保留两种形态（Python 里 `position = int(...)/10_000_000`
   在 0 时是 `int`，其余是 `float`）。
3. **`0/1` 与 `true/false` 不同。** `catalog.library_settings.list` 的 `enabled` 是 `1`，
   `catalog.detail` 的 `pending_review` 是 `0`；它们保持整数。真正的布尔字段保持
   `true/false`。**不得**把任何一边改成另一边。

## `py_json_dumps`

`docs/rust-refactor/03-contracts.md` §1.2 的原话是"`mt-store` 提供 `py_json_dumps()`"。
D2 已按该要求在 `mt-store::pyjson` 实现并通过 CPython 对照测试，所以本 crate **不重新实现**：

- 需要写 JSON TEXT 列的调用方（storaged / mt-store）直接用 `mt_store::py_json_dumps`；
- `contracts` 只提供 [`pyjson`] 边界文档与 `pyjson::roundtrip`（把 `serde_json::Value`
  按 Python 规则重新写出，用于**测试与对账**），不复制浮点/转义算法。

为什么不在 contracts 里再写一份：两份实现必然漂移，而 `py_json_dumps` 的失败模式是
"数据库里出现另一种 JSON 文本"，属于 05-data-compat.md 的逐字节兼容承诺，只能有一个所有者。

## 生成物

| 文件 | 生成命令 |
|---|---|
| `contracts/manifest.schema.json` | `cargo test -p contracts --test generate_schemas -- --ignored --nocapture` |
| `contracts/events.schema.json` | 同上 |
| `contracts/routes.yaml` → `src/routes/generated.rs` | `cargo test -p contracts --test generate_routes -- --ignored` |
| `frontend/sdk/src/generated/*.ts` | `cargo test -p contracts --test generate_typescript -- --ignored` |

生成物提交进仓库，CI 用同名测试的"未修改"断言（不带 `--ignored`）防止手改漂移。
