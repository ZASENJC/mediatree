# mt-gateway

唯一对外的进程：校验身份、提供页面、自己回答账号类接口，其余请求原样转给拥有该路由的模块。

## 约束

- **归属看契约，不看模块**：路由由 `contracts::routes::all()` 决定；host 只告诉网关哪一代在运行、状态如何。公开名单固定在 `src/allowlist.rs`，模块不能把自己的路由变成公开。
- **先鉴权，再判断路由是否存在**：未登录时 404、405、307 一律表现为 401。
- **网关不存任何东西**：建号、改密、旧哈希升级先由 host 落盘，成功后才换内存里的凭据并报成功。结果不明时向 host 核对实际存储的内容。
- **`X-MT-*` 与 `X-Forwarded-*` 只有网关能写**：客户端带来的全部丢弃，`Authorization` 和媒体令牌不转给模块，模块响应里的 `X-MT-*` 不转给客户端。`X-MT-Auth` 是该路由要求的级别，表示已经满足。
- **流式转发**：正文不缓冲，两个方向互不等待；断开会传到模块。时限取契约的 `timeout_ms`，`0` 为不限。
- **压缩只是优化**（DIFF-013）：同时压缩的响应数按核数限制，名额用完就原样发送，不排队也不报错。因此同一个 `ETag` 可能对应两种正文：压缩版的标签改成弱标签，`304` 不写 `Content-Encoding`，带 `Range` 或强条件的请求一律按原文处理。
- **静态文件**从启动时打开的 `dist` 目录逐级打开，不跟随任何符号链接。旁边有 `.gz` 时（`cargo xtask bundle` 生成），客户端接受 gzip 就直接发它，不占压缩名额；带 `Range` 或强条件的请求照发原文。`.gz` 本身没有网址，访问得到 404。

## 与 host 的关系（CCR-009）

- 长轮询 `/internal/routes`；host 不在时保留最后一张表，每 500 ms 重试。
- 订阅 `config.changed` 和 `database.restored`，每次都重新读取 `/internal/config`。换了凭据，旧会话、媒体令牌和下载令牌立即失效，用旧会话打开的 `/api/events` 随即结束；账号丢失时也一样。正在播放的视频和进行中的下载不中断，下一次请求才需要新的凭据。
- 拿到第一份账号状态和路由表之后才开放端口，所以第一个请求就能得到正确答复；端口冲突在启动时立即报错。host 10 秒内没有答复时照常开放并记一条警告，此时页面能打开，API 返回 `503 module=host`，`/api/health` 也返回 503。拿到过一次之后，host 暂时离开不影响健康检查。
- `/internal/health` 与 `/internal/ready` 只在自己的 Unix socket 上，并校验令牌。端口开放后才算就绪。host 会重启 `module.json` 中 `ready_timeout_ms`（20 秒）内没有就绪的网关，这个值必须比上面的 10 秒长。

## 数据库损坏时

- `/api/health` 返回 503，模块因此失败的请求也返回 503，两处是同一句话和 `code=database_damaged`，只在 `src/damage.rs` 判断、`src/local.rs` 写出。
- 损坏有两个来源：storaged 打开数据库时发现的，由 `/internal/ready` 的 `damaged` 给出；运行中才坏的，由模块在 500 上加 `X-MT-Database-Damaged` 告知（SDK 的 `Failure` 自动加），网关记住，直到收到 `database.restored`。
- `backup`、`host`、`updater` 自己写明了失败原因，原样转给用户。

## 登录限速

按来源地址计失败次数（IPv6 按 /64），5 次后开始等待，从 1 秒起翻倍，最长 15 分钟，返回 `429` 与 `Retry-After`。登录、建号与 Basic 共用一个计数；会话令牌和媒体令牌完全不受限速影响，改密也不计入。反向代理后应设置 `TRUSTED_PROXIES`，否则所有访客共用代理的地址；为此，未设置时回环和私网地址最长只等 60 秒，并在首次见到 `X-Forwarded-For` 时记一条警告。校验过的 Basic 凭据按地址记住 5 分钟，键是带随机密钥的摘要，因此播放器的 Range 请求不会反复计算 PBKDF2，也不受同地址其他人失败的影响。

## 连接与超时

网关自己接收连接（`src/server.rs`），因为 `axum::serve` 不能设下面这些限制：

- 请求头从开始到收完最多 30 秒，零碎地发也不延长。登录等由网关自己读取的小正文最多 10 秒。
- 转发的上传不限总时长，连续 60 秒没有新数据才中止，返回 `408`。
- 连接数上限按文件描述符限额推算，最多 1024。满了以后依次关闭最早的：没发完请求头的、空闲的、未登录的请求。已登录的请求不会被关；没有可关的连接时拒绝新连接。
- 空闲连接、播放中的流和 `/api/events` 没有时限。
- 上传没读完就已答复（413、401 等）时，先发完答复，再继续读掉客户端发来的数据：静默 5 秒或满 30 秒后关闭。直接关闭会重置连接，客户端可能因此看不到答复。

## 环境变量

| 变量 | 说明 |
|---|---|
| `MT_INTERNAL_ROOT`、`MT_INTERNAL_TOKEN`、`MT_HOST_SOCKET`、`MT_SOCKET` | 必需，由 host 传入 |
| `MT_MODULE_ID`、`MT_GEN`、`MT_STORAGED_SOCKET`、`MT_DATA_DIR`、`MT_LOG_FORMAT` | 由 host 传入 |
| `MT_DIST_DIR` | 前端目录；缺省时只提供 API |
| `PORT` | 监听 `0.0.0.0:<PORT>`，默认 80 |
| `MT_LISTEN` | 完整监听地址，优先于 `PORT`；空串表示不监听 TCP |
| `AUTH_USER`、`AUTH_PASS` | 只在 host 报告 `auth_state=env` 时使用 |
| `TRUSTED_PROXIES` | 逗号分隔的 IP 或网段；只有来自这些地址的 `X-Forwarded-*` 才被采信 |

收到 SIGTERM 后停止接受新连接，最多用 5 秒送完进行中的响应；`/api/events` 立即结束。

## 测试

`cargo test -p gateway`。`tests/support/host.rs` 是按 CCR-009 应答的桩 host；`tests/binary.rs` 用真实 TCP 驱动发布的二进制；`tests/matrix.rs` 重放 Python 鉴权金标。`tests/damaged_database.rs` 里有一条默认跳过，要先编译其他程序，做法见文件开头。
