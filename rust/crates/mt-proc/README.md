# mt-proc

由任务卡 **C7** 实现。external processes: process groups, timeouts, `kill_on_drop`,
concurrency caps, bounded stderr.

行为来自 [02-architecture.md](../../../docs/rust-refactor/02-architecture.md) 第 7 节（并发与超时默认值）
与 [specs/playback-subtitles.md](../../../docs/rust-refactor/specs/playback-subtitles.md) 的 Q2 / Q7
（B7 实测的 8 处同步 subprocess 与进程组回收语义）。

所有者车道见 `docs/rust-refactor/07-workstreams.md` 第 1 节；成员列表见
`rust/Cargo.toml` 的注释。`cargo xtask check-owners` 会检查本 README 仍然存在。

## API

| 项 | 内容 |
|---|---|
| `Spec` | 程序 + **数组形式**的 argv、cwd、env、超时、stdout/stderr 上限 |
| `spawn` / `spawn_with` | 启动到独立进程组（`start_new_session=True` 等价） |
| `Child::wait_with_output` | 等待并回收；超时则按 SIGTERM → 2s → SIGKILL |
| `Child::terminate` / `Drop` | 同一序列；`Drop` 保证异常路径也不泄漏转码进程 |
| `run` | 一次跑完；**非零退出码不是错误**（Python 的 `subprocess.run` 也不抛） |
| `TruncatedStderr` | 前 N 字节 + 截断标记，按 UTF-8 边界切 |
| `Concurrency` / `Permit` | 并发上限（ffprobe 4、截图 2、转码不限），`Drop` 归还 |
| `MinInterval` | "发起-发起" 限流，Javdatabase 3 秒（B5 的 `rate_limit.json`） |
| `Timeouts` | B7 表格里的五个常量，具名而不写裸数字 |

## 进程组回收

`stream.py:181` 用 `start_new_session=True` 启动 ffmpeg，回收序列是
`killpg(SIGTERM)` → `wait(2s)` → `killpg(SIGKILL)`（`:194-214`）。只杀直接子进程是不够的：
ffmpeg 派生的 helper 会握住管道，读端永远等不到 EOF，响应挂到 socket 超时。
`mt-proc` 复现这条序列，`Drop` 也调用它。

`src/lib.rs` 里有唯一的 `unsafe`（`libc::kill` 发组信号）：`std` 没有稳定 API 能对进程组发信号，
而 `Child::kill()` 只覆盖直接子进程。两处调用各自附了安全论证；`06-collaboration.md` 第 3 节
红线 6 允许 `mt-*` 共享库这样做，只要求模块与插件保持 `forbid(unsafe_code)`。

## 测试

`cargo test -p mt-proc` 覆盖：超时、忽略 SIGTERM 后的升级、**整个进程组（含孙进程）一起死**、
`Drop` 回收、stderr 截断边界、并发计数、限流的 start-to-start 语义、argv 不被 shell 解释。
进程组那条用例做过负向对照：把 `killpg` 换成只杀直接子进程，它会失败。
