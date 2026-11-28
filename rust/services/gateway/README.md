# gateway

由任务卡 **C5** 实现。冻结白名单、四种鉴权、`X-MT-*` 头清理与注入、UDS 反向代理
（流式 / Range / 断连传递）、按路由超时、SPA 回退、CORS、静态资源、`/modules/*`、
`/api/download-token`（DIFF-003）。

行为来源：[specs/auth-gateway.md](../../../docs/rust-refactor/specs/auth-gateway.md)（B8，
1098 行），金标在 `fixtures/golden/auth_gateway/`（6 个 dataset + MANIFEST）。
ADR-007 是这张卡的总纲：**网关只做反向代理**，不做协议转换。

所有者车道见 `docs/rust-refactor/07-workstreams.md` 第 1 节；成员列表见
`rust/Cargo.toml` 的注释。`cargo xtask check-owners` 会检查本 README 仍然存在。

## 模块

| 模块 | 内容 | Python 来源 |
|---|---|---|
| `allowlist` | 7 条公开谓词（常量表，模块清单不能声明公开路由）+ 11 条 `PUBLIC_ROUTE_ROWS` + 12 个媒体前缀 | `security.py:13-31,37-44` |
| `paths` | 百分号解码（uvicorn 规则）与 `normpath` 等价规范化（DIFF-068 的前提） | — |
| `basic` | `Authorization` 解析；`Basic` 的 base64 按 CPython `binascii.a2b_base64` 移植（380 条实测向量） | `security.py:105-118` |
| `auth` | 四个级别、`AuthState`（DIFF-004 闸门）、`?token=` 与头的优先级、`DownloadStore`（单次使用） | `security.py:101-133`、`auth.py` |
| `download` | `download:expiry:nonce:sha256(method+path)[:16]:sig`，5 段，60 秒 | 03 §7、DIFF-003 |
| `headers` | 先删客户端全部 `X-MT-*` 与 `X-Forwarded-*`，再注入 8 个；ULID 生成 | 03 §3.2 |
| `proxy` | UDS 上的 HTTP/1.1 客户端；定长/未知长度上传按本跳重新定界，响应分段交付，截断或到期向下游报告错误；取消正文会释放上游 socket | ADR-007 |
| `routing` | `ArcSwap` 快照；`contracts::ROUTES` 的路径模板匹配；按代次选 socket | 04 §4 |
| `cors` | `*` + `allow_credentials=false` + 镜像 `Access-Control-Request-Headers` | `main.py:116-122` |
| `spa` | 401 **和** 404 → `index.html`，6 个子条件，改写后丢 CORS 头（DIFF-069） | `main.py:1125-1150` |
| `static_files` | `/assets`、`/fonts`、`/modules`、两个品牌文件；`mt-fs::Root` 做包含性检查 | `main.py:1097-1122` |
| `compression` | DIFF-013：按路由与表示元数据协商，gzip 分段编码并支持下游背压；字节流、206 和已编码响应透传 | DIFF-013 |
| `timeouts` | 普通路由的同一个绝对期限（默认 120 s）涵盖连接、上传、响应头、响应体和压缩交付；零期限路由不设总时限 | 02 §7 |
| `local` | 六个网关自答路由 + `download-token`；凭据变更是返回值，由 host 落盘（DIFF-006） | `routers/auth.py`、`main.py:124-151,407-423` |
| `service` | 四层装配与请求分派：静态 → 本地 → 反代 → 404 | — |
| `gateway` | `Gateway`：路由快照、鉴权快照、下载 token 表、静态挂载、`index.html` | 04 §4 |

## 请求和响应顺序

CORS 预检在鉴权前返回。其它请求只分派一次；先根据真实鉴权或路由状态决定是否用 `index.html` 回退，再协商浏览器实际接收的表示。普通响应保留相应 CORS 头，SPA 替换的 HTML 按 DIFF-069 省略这些头。`tests/final_representation.rs` 覆盖深链 GET/HEAD、模块离线和预检组合。

## 上传早应答与编码协商

模块可以在上传结束前返回进度。网关使用 `Content-Length` 或 HTTP 结束块标记请求完成，保留 UDS 读方向接收模块的最终处理结果。模块发完最终应答后，网关立即交付完整响应，包括 204、206 和正常 EOF。仍未结束的上传由请求体和实际连接继续持有，可以在客户端读完响应后发送尾字节。上传只因 HTTP 消息完成、真实取消/断连、写入失败或原路由总期限而结束。单方向半关闭仍允许另一方向继续传输。

静态资源与 API 各有 gzip 编码及等待配额。编码器总数为可用并行度，最少 2 个，保证单核时两类业务各 1 个。等待名额与各池编码席位数相同，满员或等待 10 秒到期时返回无正文 503。网关在承诺 gzip 头前取得许可，实际清理结束才归还。每个编码片段最多 32 KiB，普通短正文探测上限为 256 B。GET、HEAD、304 的表示协商读取全部 `Accept-Encoding` 字段；正常资源没有可接受编码时返回 406。已判定失败的请求保留原状态及重试、鉴权、CORS 等控制头；错误正文可接受时按报价发送，否则省略。带 Range 的条件请求由源模块先重验证，再选择范围；本地静态完整响应也会检查 `If-None-Match: *`。转换为 gzip 时维持 `Vary`，强 ETag 弱化，移除不再匹配字节的摘要与长度。

## 测试

| 文件 | 覆盖 |
|---|---|
| `tests/matrix.rs` | B8 的 103 路由 × 15 变体，**1311 格零差异**（含 12 格 DIFF-004） |
| `tests/auth_flow.rs` | 伪造 `X-MT-*`、DIFF-004 端到端、白名单边界、四级鉴权矩阵 |
| `tests/golden_tokens.rs` | `auth_gateway.tokens.json` 的 21 条向量与 5 个 F-04 场景逐字节回放 |
| `tests/proxy_transport.rs`、`tests/proxy_headers.rs` | 标准 Axum 接收定长/分块上传、双向提前应答、逐段交付、截断、临时响应及可控时钟下的总期限 |
| `tests/streaming.rs` | 1 MiB / 8 MiB 流的 sha256、chunked 解帧、Range 头、首帧时延、断连、超时 |
| `tests/tcp.rs` | 真实 TCP：chunked 分帧、Range 206、TCP 挂断 → 上游 socket 关闭（≤ 2 s） |
| `tests/spa_cors.rs` | SPA 改写、DIFF-068、DIFF-069、预检、gzip、download token |
| `src/basic.rs` 的 `vectors` 子模块 | `tests/fixtures/b64decode_vectors.json`（CPython 实测 380 例） |

## 不做什么

- 不解析 Range、不做转码、不读数据库（红线 3：`/api/health` 改读 storaged 的 `/internal/ready`）。
- `config.json` 归 host 写入（DIFF-006）。已有磁盘账号以持久哈希为准。只有确认 `config.json` 缺失、环境用户名和口令齐全且没有已知持久身份冲突时，才使用纯环境预配。旧版已保存同名用户名、哈希明确为空且完整环境预配无冲突时，网关支持通过经双向认证、绑定本实例与网关代次的专用 host 适配器核对实际账号和口令。肯定答复须匹配仍然有效的 `auth_revision`；原会话与媒体 token 沿用原签名材料。适配器尚未接入生产的 C14/C15，实际二进制遇到这类旧卷时会在监听前提示恢复。见 [CCR-008](../../../docs/rust-refactor/ccr/CCR-008-legacy-env-admin-migration.md)。首次建号需要明确未配置的磁盘字段和 host 经受保护的 `/internal/config` 返回的 `first_setup_pending: true`。当 host 的原子建号接口尚未接入时，合法建号请求返回 `503 module_unavailable`（`module: "host"`），待 C15 / FX-1d 完成持久化与资格消费。见 [CCR-006](../../../docs/rust-refactor/ccr/CCR-006-first-setup-authority.md)。
- 不实现媒体库密码校验（DIFF-011 保持现状）。
