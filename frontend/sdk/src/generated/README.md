# `frontend/sdk/src/generated/`

由任务卡 **C2** 生成，**不要手改**。生成器：
`rust/crates/contracts/tools/generate_typescript.py`。

## 来源

`fixtures/http-corpus/`（A6 语料，250 条记录，基线 commit
`7975fff6be395f3505728a189ac67b1c86ff1b74`）。与 Rust 侧
`rust/crates/contracts/src/dto/generated.rs` **同源同规则**。

## 重新生成

```bash
python3.11 rust/crates/contracts/tools/generate_typescript.py
```

生成后必须通过 `tsc`（见 `docs/rust-refactor/lanes/C/C2.md` 的验收命令）。

## 与 Rust DTO 的三点差异（都是刻意的）

| 项目 | Rust | TypeScript | 原因 |
|---|---|---|---|
| `int` vs `float` | `crate::dto::Number` 保留 | `number` | JS 只有一个数字类型 |
| `0`/`1` vs `true`/`false` | 各自保留 | 各自保留 | 后端确实两种都发，不得统一 |
| 键顺序 | 契约的一部分 | 不适用 | JS 对象顺序不参与比较 |

`null` vs 缺省字段在两边都保留：TS 用 `field?: T` / `field?: T | null`
区分，Rust 用 `Option<T>` / `crate::dto::TriState<T>` 区分。
