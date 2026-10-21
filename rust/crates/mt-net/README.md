# mt-net

由任务卡 **C7** 实现。outbound HTTP: host allowlist, manual redirects, response size
cap, `MT_NET_OFFLINE`.

行为来自 [03-contracts.md](../../../docs/rust-refactor/03-contracts.md) 第 8 节（宿主执行的网络规则）
与 [02-architecture.md](../../../docs/rust-refactor/02-architecture.md) 第 2.3 / 7 节。

所有者车道见 `docs/rust-refactor/07-workstreams.md` 第 1 节；成员列表见
`rust/Cargo.toml` 的注释。`cargo xtask check-owners` 会检查本 README 仍然存在。

## API

| 项 | 内容 |
|---|---|
| `Allowlist` | 精确主机匹配（无后缀、无通配符），空表**拒绝一切** |
| `Url` | 只解析 scheme / host / port / path；拒绝 userinfo 与百分号编码主机 |
| `Client::fetch` / `fetch_allowing_status` | 手动跟随重定向，**每一跳重新检查白名单** |
| `Transport` | 注入点：生产用 `HttpTransport`（reqwest + rustls），测试用 `FakeTransport` |
| `MAX_RESPONSE_BYTES` | 8 MiB，`with_max_bytes` 只能下调 |
| `MT_NET_OFFLINE` | 打开后**不建立任何连接**（红线 13） |

## 为什么自己跟重定向

reqwest 的 `redirect::Policy` 是整次请求的决策：它能限制跳数，但无法在跳之间问"这一跳的主机
允许吗"，而返回 `stop()` 的回调会把所有重定向都终止。所以客户端用
`.redirect(Policy::none())`，由 `Client` 自己走链。这样"每一跳都检查"才是真话。

挡住的形态：白名单主机返回 `302 Location: http://169.254.169.254/latest/meta-data/`。
自动跟随会连元数据服务并把内容交给调用方；逐跳检查在第二跳直接拒绝，连接不会建立。

## 离线模式

`MT_NET_OFFLINE=1` 时 `fetch` 在解析后、任何 socket 之前返回 `NetError::Offline`。
红线 13 要求测试环境如此，证据是测试自己起的 loopback listener 记录 **0 次 accept**。

## 与限流的关系

Javdatabase 的 3 秒间隔不在本 crate：B5 查明它是**宿主级**规则（single Mutex + monotonic，
start-to-start），由 `mt-proc::MinInterval` 实现并在宿主执行，这样多个 `plugin-runner` 进程
共享同一个节流器。本 crate 只负责单次请求的合规。
