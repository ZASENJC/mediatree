# mt-fs

由任务卡 **C7** 实现。path containment, symlink-escape rejection, atomic writes,
safe archive extraction.

行为来自 [02-architecture.md](../../../docs/rust-refactor/02-architecture.md) 第 2.3 节、
[09-diff-registry.md](../../../docs/rust-refactor/09-diff-registry.md) 的 **DIFF-055 / DIFF-066**，
以及 [specs/backup.md](../../../docs/rust-refactor/specs/backup.md) 第 3.4 节（B10 的正确顺序）。

所有者车道见 `docs/rust-refactor/07-workstreams.md` 第 1 节；成员列表见
`rust/Cargo.toml` 的注释。`cargo xtask check-owners` 会检查本 README 仍然存在。

## API

| 项 | 内容 |
|---|---|
| `Root` | 一次性 canonicalise 的根目录；`resolve_existing` / `resolve_for_create` |
| `Contained` | **证明**路径在根内的值；拿不到它就无法取得底层路径 |
| `clean_untrusted` | 去 NUL、`\\`→`/`、拒 `..` 与绝对前缀（纯文本，先于任何 FS 调用） |
| `write_atomic` / `write_atomic_with` | 同级临时文件 + fsync + rename + 目录 fsync（DIFF-006） |
| `read_capped` | 带上限读取，避免无界缓冲 |
| `archive::extract` | 先校验**整个**归档（类型、路径、linkname、总量），再写任何字节 |

## DIFF-055：symlink 穿越怎么被挡住的

Python 的 `_safe_extract_tar()`（`updater.py:1007-1016`）只校验 `member.name` 拼出的路径，
然后 `tar.extractall(target)` —— 而 `extractall` **会跟随已经落盘的符号链接**。归档里先放
`link -> /tmp/outside`、再放 `link/escaped.txt`，校验全部通过，文件被写到目标外（总协调已实测）。

`mt-fs` 按 **B10 的正确顺序** 逐项校验：

1. **先拒类型**：symlink / hardlink / device / FIFO 一律停止（应用包与备份都不需要链接）。
   这一步就切断了攻击链——磁盘上没有链接，后面的成员无从穿越。
2. **再校验 `member.name`**：`clean_untrusted` 之后逐段 canonicalise，`..`、绝对路径、
   以及任何一段是"指向根外的 symlink"都会被拒。
3. **同时校验 `member.linkname`**：即使成员已被拒，也会把 linkname 解析出来放进错误信息，
   这样"链接指向哪里"在日志里可读，将来若有人放开链接也不会悄悄漏掉这一步。

`extract` 还有两道总量闸门（DIFF-066）：成员数与解压后字节总数，在写第一个字节之前判定。

## 测试

`cargo test -p mt-fs` 覆盖：`../` 与绝对路径、根内/根外 symlink、白名单 symlink 放行、
原子写的失败回滚（目标文件保持旧内容、无残留临时文件）、symlink / hardlink / 设备成员、
压缩炸弹、预先存在的 symlink 目录、空成员名。恶意归档用**手写的 512 字节 tar 头**构造，
因为 `tar-rs` 的 builder 拒绝生成含 `..` 的名字——而攻击者不用 `tar-rs`。
