# mt-net

所有出网请求的唯一入口。模块和插件不直接使用 `reqwest`。

## 构建

- 默认构建没有任何能建立连接的代码，只能回放录制。发布构建须加 `online` 特性：
  `cargo build --release --workspace --features mt-net/online`。
- `online` 构建里设 `MT_NET_OFFLINE=1` 同样只回放。
- 录制目录由 `MT_NET_REPLAY_DIR` 指定，格式同 `fixtures/upstream/`。没有录制的请求返回
  `NetError::NotRecorded`，不会改走网络。
- TLS 用 rustls 和内置根证书，不读系统证书。

## 用法

```rust
let transport = mt_net::transport_from_env()?;          // 每个进程一份
let client = Client::new(transport.clone(), policy);    // 每个调用方一份，克隆共享请求间隔
let response = client.fetch(Request::get(url), deadline).await?;
let cover = fetch_image(transport.as_ref(), &plugin_hosts, url, &headers, IMAGE_TIMEOUT).await?;
```

- `Client::with_hosts` 换主机名单，请求间隔不重置；`Hosts::with_host_of` 把用户配置的地址加进名单。
- 丢弃 `fetch` 的 future 就会放弃请求。

## 规则

- 每一跳都先核对主机名单，再等请求间隔，再发送。名单条目包含子域名；写了端口就只认该端口。
  单段域名和 `co.uk` 这类公共后缀会被拒绝；判断用的是简单规则，不认识 `github.io` 之类的托管域名。
- `fetch_image` 只访问 5 个固定的图片网站和 `plugin_hosts`，后者是上传的插件声明的网站，按
  `Source::ThirdParty` 处理，并且不带调用方的请求头，只发一个通用的 `User-Agent`。
- `deadline` 覆盖等待间隔和全部跳转，过期后不再发起新的一跳。`Policy::timeout` 是等待上游
  响应的最长静默时间，与 httpx 的超时含义一致。
- 响应体上限 8 MiB，策略只能调低。
- 跳转规则同 httpx，只有一处更严：换源时只保留 `Accept`、`Accept-Language`、`Content-Type`
  和 `User-Agent`。
- `Source::ThirdParty`（默认值，来源不明也按此处理）：域名解析出的地址只要有一个属于本机、
  局域网、链路本地或保留网段就拒绝，连接只用检查过的地址，并且不走系统代理。
  `198.18.0.0/15` 放行，因为透明代理会把所有域名解析到这个网段。
- `Source::Builtin` 不检查地址，hosts 文件和局域网代理照常可用（ADR-018）。
- 设置了系统代理而上传的插件连接失败时，提示会说明它不使用代理（DIFF-103）。
- 错误信息是可以直接给用户看的中文句子，只写主机名或来源（`https://主机:端口`），避免带出密钥；
  系统的原始错误只进日志。提示和日志都不写代理地址。
- `Request` 与 `Hop` 的 `Debug` 输出只含主机和路径，请求头除少数无害的以外一律遮盖。
