# mt-proc

启动 ffprobe、ffmpeg、docker 等外部进程。模块不得自己使用 `std::process::Command`。

## 用法

```rust
// 模块启动时各建一份，克隆共享名额。
let probe = Pool::probe();          // ffprobe：同时 4 个
let stills = Pool::stills();        // 截图：同时 2 个
let transcode = Pool::transcode();  // 转码：不限，active() 可读活动数量

// 收集输出：默认 stdout 上限 8 MiB、stderr 保留前 500 字节。
let output = probe.run(Spec::ffprobe(args).with_timeout(Some(Timeouts::PROBE))).await?;

// 流式：Running 同时是 AsyncRead 和 Stream<Item = io::Result<Bytes>>。
let running = transcode.stream(&Spec::ffmpeg(args)).await?;
let body = axum::body::Body::from_stream(running);
```

- 预设：`Spec::ffprobe` 15 秒，`Spec::ffmpeg` 20 秒，其余调用用 `Timeouts` 里的 Python 原值。流式输出没有时限。
- 非零退出码不是错误，看 `Output::success()`。流式进程读完后可用 `Running::finish()` 取退出码和 stderr。
- `run(spec)` 是阻塞版本，供没有异步环境的启动代码使用，不占名额。

## 约束

- 每个进程自成一个进程组。丢弃 `Running`、取消 `run`、超时，都会对整个组先发 `SIGTERM`，1.5 秒后发 `SIGKILL`，
  合计 2 秒内结束（08 §4.4）。回收由独立线程完成，不依赖 tokio 运行时是否还在。
- 组长退出后，仍留在组里的进程立即被 `SIGKILL`。用 `setsid` 脱离进程组的后代管不到，但它占着管道也只会让结果晚 1 秒返回。
- 组长在清理完同组成员之后才回收，否则组号可能已属于别的进程。改动 `group.rs` 时必须保持这个顺序。
- 名额由监管线程持有，进程回收后才归还；请求取消不会让实际并发超过上限。
- 子进程继承环境变量，但去掉 `MT_INTERNAL_TOKEN` 与 `MT_INTERNAL_ROOT`。

测试需要 `PATH` 中有 ffmpeg，回收相关的测试只在 Linux 上运行。
