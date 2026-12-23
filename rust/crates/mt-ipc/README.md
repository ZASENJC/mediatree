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
| `socket` | `Endpoint` 校验路径；`connect` 在默认期限内返回阻塞流，`connect_async` 供 Tokio 调用方使用，期限自理。`mt_ipc::bind(&endpoint, create_parent)` 返回 `std::os::unix::net::UnixListener`，可交给自己的接受循环。 |
| `server` | `Server::bind` 复用 `mt_ipc::bind`，并提供五个 `/internal/*` 端点需要的 HTTP/1.1 解析。 |
| `client` | `InternalClient::get`、`post`、`send` 保留同步入口。Tokio 调用方可等待 `send_async` 并通过丢弃该 future 取消等待。连接、连接重试、写入和完整响应读取共享 `with_timeout` 设置的总期限。 |
| `ndjson` | 每帧最多 1 MiB UTF-8 载荷，LF 或 CRLF 分隔符单独计数。读端遇到超限帧返回一次 `TooLarge` 并结束，写端在输出前检查载荷。 |

## 绑定与调用期限

绑定入口验证运行根目录和 socket 目录的属主及 `0700` 权限，并将新 socket 的权限设为 `0600`。各启动者锁定同一个目录 inode，在锁内检查目标类型、属主、监听状态及 inode。探测和绑定使用 Linux 的 `/proc/self/fd` 或 macOS 的 `/.vol` 引用，目录改名后仍指向原目录。端点原路径和内核引用加文件名都须满足 103 字节上限。只有两类非阻塞 socket 探测都明确返回 `ECONNREFUSED` 时才回收旧文件。`create_parent` 只控制是否创建缺少的目录。C11 可以把返回的监听器设为非阻塞后传给 `tokio::net::UnixListener::from_std`。

Darwin 还检查目录链的扩展 ACL，并在取得目录锁后对同一目录描述符复核属主、模式和 ACL。其他主体拥有新增、删除或更改权限等授权时，绑定返回错误并保留现有节点。只读元数据授权及服务用户本人的授权可以通过；如果系统无法确认权限，绑定会返回相应错误。Linux 通过原有目录模式与属主检查。

异步调用取消或超时会关闭客户端连接。请求一旦送达，对端仍可能完成操作；库只重试尚未发送请求的连接阶段。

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
