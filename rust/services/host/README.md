# host

由任务卡 **C4** 实现。占位目录，**还没有 Cargo.toml**：本卡的提交里会同时加入
`Cargo.toml` 和 `rust/Cargo.toml` 的 `members` 条目。

PID 1 supervisor, capability registry, generations/hot swap, `runtime.db`, config service.

所有者车道见 `docs/rust-refactor/07-workstreams.md` 第 1 节；成员列表见
`rust/Cargo.toml` 的注释。`cargo xtask check-owners` 会检查本 README 仍然存在。
