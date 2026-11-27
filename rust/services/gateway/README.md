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
| `proxy` | UDS 上的 HTTP/1.1 客户端；响应是 `BodyStream`（拥有 socket，`Drop` 即断开） | ADR-007 |
| `routing` | `ArcSwap` 快照；`contracts::ROUTES` 的路径模板匹配；按代次选 socket | 04 §4 |
| `cors` | `*` + `allow_credentials=false` + 镜像 `Access-Control-Request-Headers` | `main.py:116-122` |
| `spa` | 401 **和** 404 → `index.html`，6 个子条件，改写后丢 CORS 头（DIFF-069） | `main.py:1125-1150` |
| `static_files` | `/assets`、`/fonts`、`/modules`、两个品牌文件；`mt-fs::Root` 做包含性检查 | `main.py:1097-1122` |
| `compression` | DIFF-013：JSON/text 压缩，字节流与 206 不压；按**路由**判定而非 content-type | DIFF-013 |
| `timeouts` | 120 s 默认；7 条不限（03 §7 的精确集合，不是前缀） | 02 §7 |
| `local` | 六个网关自答路由 + `download-token`；凭据变更是返回值，由 host 落盘（DIFF-006） | `routers/auth.py`、`main.py:124-151,407-423` |
| `service` | 四层装配与请求分派：静态 → 本地 → 反代 → 404 | — |
| `gateway` | `Gateway`：路由快照、鉴权快照、下载 token 表、静态挂载、`index.html` | 04 §4 |

## 层序（不能照抄 axum 的直觉）

Starlette 是"最后注册的在最外层"，tower/axum 是"先加的在最外层"，所以 `service::build_router`
里三层按**反序**添加，得到 `SPA → CORS → Auth`。
`tests/spa_cors.rs::the_layer_order_is_spa_then_cors_then_auth` 一次钉住三条关系
（预检不进 Auth、401 保留 CORS 头、改写后丢 CORS 头）。

## 测试

| 文件 | 覆盖 |
|---|---|
| `tests/matrix.rs` | B8 的 103 路由 × 15 变体，**1311 格零差异**（含 12 格 DIFF-004） |
| `tests/auth_flow.rs` | 伪造 `X-MT-*`、DIFF-004 端到端、白名单边界、四级鉴权矩阵 |
| `tests/golden_tokens.rs` | `auth_gateway.tokens.json` 的 21 条向量与 5 个 F-04 场景逐字节回放 |
| `tests/streaming.rs` | 1 MiB / 8 MiB 流的 sha256、chunked 解帧、Range 头、首帧时延、断连、超时 |
| `tests/tcp.rs` | 真实 TCP：chunked 分帧、Range 206、TCP 挂断 → 上游 socket 关闭（≤ 2 s） |
| `tests/spa_cors.rs` | SPA 改写、DIFF-068、DIFF-069、预检、gzip、download token |
| `src/basic.rs` 的 `vectors` 子模块 | `tests/fixtures/b64decode_vectors.json`（CPython 实测 380 例） |

## 不做什么

- 不解析 Range、不做转码、不读数据库（红线 3：`/api/health` 改读 storaged 的 `/internal/ready`）。
- `config.json` 归 host 写入（DIFF-006）。已有磁盘账号以持久哈希为准。只有确认 `config.json` 缺失、环境用户名和口令齐全且没有已知持久身份冲突时，才使用纯环境预配。旧版已保存同名用户名、哈希明确为空且完整环境预配无冲突时，网关支持通过经双向认证、绑定本实例与网关代次的专用 host 适配器核对实际账号和口令。肯定答复须匹配仍然有效的 `auth_revision`；原会话与媒体 token 沿用原签名材料。适配器尚未接入生产的 C14/C15，实际二进制遇到这类旧卷时会在监听前提示恢复。见 [CCR-008](../../../docs/rust-refactor/ccr/CCR-008-legacy-env-admin-migration.md)。首次建号需要明确未配置的磁盘字段和 host 经受保护的 `/internal/config` 返回的 `first_setup_pending: true`。当 host 的原子建号接口尚未接入时，合法建号请求返回 `503 module_unavailable`（`module: "host"`），待 C15 / FX-1d 完成持久化与资格消费。见 [CCR-006](../../../docs/rust-refactor/ccr/CCR-006-first-setup-authority.md)。
- 不实现媒体库密码校验（DIFF-011 保持现状）。
