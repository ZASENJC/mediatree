# mt-ipc

由任务卡 **C7** 实现。UDS client/server, `X-MT-*` headers, internal token, NDJSON
event streams.

行为来自 [03-contracts.md](../../../docs/rust-refactor/03-contracts.md) 第 3 节。

所有者车道见 `docs/rust-refactor/07-workstreams.md` 第 1 节；成员列表见
`rust/Cargo.toml` 的注释。`cargo xtask check-owners` 会检查本 README 仍然存在。

## API

| 模块 | 内容 |
|---|---|
| `incoming` | `strip_client_headers`（网关第一步）、`verify_internal_token`、`authenticate`、`authorize`、`AuthLevel::satisfies` |
| `socket` | `Endpoint`（绝对、无 `..`、长度不超过 `sockaddr_un`）、`connect` |
| `server` | UDS 上的最小 HTTP/1.1 服务端与五个 `/internal/*` 端点所需的解析 |
| `client` | `InternalClient`：模块 → host / storaged 的阻塞调用 |
| `ndjson` | 事件流的行帧，读端有行上限，写端拒绝内嵌换行 |

## 两条安全不变量

1. **网关剥离、模块校验。** `strip_client_headers` 是网关的动作（大小写不敏感，
   `X-MT-*` 三种拼写都会被删）；`verify_internal_token` 是模块的动作，常数时间比较，
   空 token 视为"拒绝一切"而不是"关闭鉴权"。
2. **鉴权级别要按路由复核。** `AuthLevel::satisfies` **不是**一个偏序：`media` token
   不能开 `app` 路由，`app` 会话可以开 `media` 路由，`download` 只能开它自己那一条。
   写成 `>=` 就会把这条关系搞错。

## 不做 chunked / keep-alive

内部调用者是我们自己的代码，走的是 0700 目录下的 socket。chunked 请求体、`Expect:`、
upgrade、pipelining 全部拒绝并返回 `400`：每一种都是解析器攻击面，而请求走私恰好住在
"同时接受两种 body 帧"的地方。重复 `Content-Length`、`Transfer-Encoding`、折行头一律拒绝。

## 测试

`cargo test -p mt-ipc` 覆盖：真实 UDS 往返、缺 token / 错 token **不进入 handler**、
级别降级的 403、目录权限 0700、重复 `Content-Length`、chunked、折行头、超大 body、
HTTP/2 preface、请求行多余 token、body 原样透传、NDJSON 超长行与内嵌换行。
