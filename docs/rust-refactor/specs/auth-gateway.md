# Spec B8 · 鉴权、配置与网关行为

- 规格探索者：B8（spec-explorer，独立 agent）
- 基线 commit：`7975fff6be395f3505728a189ac67b1c86ff1b74`（版本 `1.1.01`）
- 对应实现卡：**C5**（`mt-gateway`：冻结白名单、Basic/Bearer/媒体 token/下载 token 鉴权、`X-MT-*` 头清理与注入、UDS 反代、按路由超时、SPA 回退、CORS、静态资源、`/modules/*`）、C4（host 配置服务，DIFF-006）、C7（DIFF-004 的安全用例）
- 金标：`tools/golden/auth_gateway.py` → `fixtures/golden/auth_gateway/`（6 个 JSON + MANIFEST，624 KB）
- 状态：**已定稿，待 C5 实现者与契约负责人评审**。本文引用的 DIFF 全部是 `09-diff-registry.md` 中**已批准**的条目（DIFF-003/004/006/011/013/048/054）；本文不自行批准任何新 DIFF

> 这张卡决定 C5 能不能做对。C5 的实现者读完这一篇应该不需要再翻 Python 源码就能写出网关，
> 只有一处例外：`/api/stream` 的 Range 与转码由 E13 负责，本文只覆盖到鉴权层与响应头。

---

## 0. 八个问题的结论（先给答案）

| # | 问题 | 一句话结论 | 详见 |
|---|---|---|---|
| 1 | 公开白名单的精确集合 | 7 条谓词的布尔或，**改写前**执行；`GET/HEAD` 限定表达两次（列表路径与 catch-all 路径各一条），所以 `GET /api/subtitle-fonts` 公开而 `POST /api/subtitle-fonts/upload` 不公开 | §1 |
| 2 | 中间件顺序 | **SPA fallback → CORS → Auth**。`add_middleware` 每次 `insert(0)`，`build_middleware_stack` 用 `reversed()` 逐层包裹，所以最后注册的在最外层；SPA 在 `INDEX_HTML` 非空时才注册，因此它是最后注册 → 最外层 | §2 |
| 3 | token 字节布局 | `kind:expiry:nonce:hexsig`，32 字节 HMAC-SHA256、小写 hex；secret = `f"{auth_user}:{auth_password_hash or auth_pass}"`；会话 7 天、媒体 6 小时；校验是 **`expiry < now` 严格小于**（`expiry == now` 仍然通过） | §3 |
| 4 | F-04 的精确路径 | 三条同时成立：`auth_secret()` 在材料为空时返回**公开常量**、`_verify_media_token()` **不检查** `auth_configured`、媒体路由在 `_is_media_route` 分支里只要 token 通过就放行 | §4 |
| 5 | 密码哈希 | `pbkdf2:<salt 16B hex>:<key 32B hex>`，sha256 × 100000；透明升级的触发条件是「哈希不是 `pbkdf2:` 前缀 **且** `sha256(password) == stored`」，写回发生在 `verify_auth_credentials()` 返回之前，即同一次登录请求内 | §5 |
| 6 | `config.json` 与 `.env` | 10 个字段、**非原子写**、键顺序即字典字面量顺序；4 个内部策略键与 2 个 env-only 键读回时被跳过；`auth_pass` 永不从 json 读回；`.env` 是「仓库根 → 工作目录，后者覆盖」，环境变量高于两者 | §6 |
| 7 | CORS | `allow_origins=["*"]`、`allow_credentials=False`、`allow_methods=["*"]`（展开成 7 个动词）、`allow_headers=["*"]`（预检时**镜像**请求头）；预检由 CORS 自己回答、**不经过 Auth**；`max-age=600` | §7 |
| 8 | SPA 回退 | 401 **和** 404 都改写，条件是 `INDEX_HTML` 非空 + 路径不以 `/api`、`/assets`、`/fonts` 开头 + 不是两个品牌文件；改写后状态码变 **200**、正文是 `index.html`、**丢掉 CORS 头** | §8 |

三条已定稿的用户决定（本文按此写，实现者不得再自行决定）：

- **OPEN-5：保留 Basic 认证**。IINA / VLC / mpv 与用户脚本依赖它，`Authorization: Basic base64(user:pass)` 必须继续工作（§3.4）。
- **OPEN-6：JSON gzip 开启（DIFF-013）**，但 `/api/stream`、`/api/media`、`/api/subtitle-file`、`/api/backup` 等字节流除外（§9）。
- **OPEN-2：媒体库密码保持服务端不生效（DIFF-011）**，只在前端提示（§10）。

---

## 1. 范围

### 1.1 Python 来源（函数级）

| 文件 | 函数 / 区域 | 行号 | 本文覆盖 |
|---|---|---|---|
| `backend/app/security.py` | `PUBLIC_FRONTEND_FILES` / `PUBLIC_FRONTEND_PATHS` | 13-14 | §1 |
| | `MEDIA_TOKEN_TTL_SECONDS` / `AUTH_SESSION_TTL_SECONDS` | 16-17 | §3 |
| | `MEDIA_ROUTE_PREFIXES` | 18-31 | §1.3 |
| | `AuthMiddleware.dispatch` | 34-51 | §1、§2 |
| | `_is_media_route` | 54-55 | §1.3 |
| | `_auth_secret` | 58-59 | §3.1 |
| | `_sign_token` | 62-65 | §3.2 |
| | `_verify_signed_token` | 68-82 | §3.3 |
| | `create_auth_session_token` | 85-88 | §3.2 |
| | `_verify_auth_session_token` | 91-94 | §3.3 |
| | `sign_media_token` | 97-98 | §3.2 |
| | `_verify_media_token` | 101-102 | §4 |
| | `has_app_auth` | 105-118 | §3.4 |
| | `require_media_access` | 121-124 | §1.3 |
| | `has_media_access` | 127-133 | §1.3 |
| `backend/app/auth.py` | `auth_secret` | 8-13 | §3.1、§4 |
| | `verify_auth_credentials` | 16-28 | §5.3 |
| | `store_auth_credentials` | 31-35 | §5.2 |
| | `valid_new_auth_credentials` | 38-43 | §5.5 |
| `backend/app/config.py` | `Settings.model_config` | 47-51 | §6.3 |
| | `Settings` 字段 | 53-77 | §6.1 |
| | `_apply_internal_scraper_policy_defaults` | 83-85 | §6.2 |
| | `auth_configured` | 105-107 | §6.5 |
| | `load_persisted_config` | 158-172 | §6.4 |
| | `save_config` | 174-192 | §6.2 |
| `backend/app/main.py` | `lifespan` | 55-73 | §2.5 |
| | `add_middleware` 三处 | 115-122、1152-1153 | §2 |
| | `_mask_sensitive` | 348-353 | §6.6 |
| | `api_get_config` / `api_update_config` | 356-395 | §6.6 |
| | `api_change_password` | 407-423 | §5.4 |
| | SPA 挂载与 `INDEX_HTML` | 1097-1122 | §8 |
| | `SPAFallbackMiddleware` | 1125-1150 | §8 |
| | `api_media_file` | 911-933 | §10 |
| `backend/app/routers/auth.py` | `api_auth_login` | 18-26 | §3.5 |
| | `api_auth_setup` | 29-39 | §3.5 |
| | `api_auth_status` | 42-44 | §3.5 |
| | `api_media_token` | 47-53 | §3.5 |
| `backend/app/database.py` | `_hash_password` | 728-733 | §5.1 |
| | `_verify_password` | 736-760 | §5.3 |
| | `close_db_pool` | 84-88 | 金标脚本的 `finally` |

### 1.2 前端调用方

| 调用方 | 用途 | 与本文的关系 |
|---|---|---|
| `frontend/sdk/api/mediaUrls.ts:70` `ensureMediaToken()` | `POST /api/media-token` 拿 token 并缓存到 `localStorage.mediatree_media_token` | 决定 token 必须以 `?token=` 出现在 `<img src>` / `<video src>` 上 |
| `frontend/sdk/api/mediaUrls.ts:79` `appendMediaToken()` | 给 9 个媒体前缀拼 `?token=` | **注意**：前端只拼 9 个前缀，而 `security.py` 有 12 个。差集见 §1.3 |
| `frontend/sdk/api/mediaUrls.ts:4` `mediaTokenStillValid()` | 提前 60 秒判定过期 | token 的真实有效期比前端以为的长 60 秒 |
| `frontend/src/pages/settings/Settings.tsx`（备份下载） | `<a href>` 直接导航 | 没有 `Authorization` 头 → 401（K-03 / DIFF-003） |

### 1.3 不在本规格范围内

- `/api/stream` 的 Range 解析、ffmpeg 转码参数、`X-Content-Duration` / `X-Transcode-*`（E13）
- 各业务路由的 handler 行为（A6 语料 + 各模块金标）
- 下载 token 的实际签发与消费逻辑（DIFF-003，C5 + F5 共同实现；本文只定 `?dl=` 的校验位与一次性语义）
- 前端如何展示媒体库密码提示（F5）

---

## 2. 中间件顺序（10 个问题里最重要的一条）

### 2.1 结论

```
请求方向 →  SPAFallbackMiddleware  →  CORSMiddleware  →  AuthMiddleware  →  app.router
响应方向 ←  SPAFallbackMiddleware  ←  CORSMiddleware  ←  AuthMiddleware  ←  app.router
```

`fixtures/golden/auth_gateway/auth_gateway.middleware.json` 的实测结果：

| 场景 | `user_middleware`（外层在前） |
|---|---|
| 没有 `frontend/dist`（`INDEX_HTML == ""`） | `["CORSMiddleware", "AuthMiddleware"]` |
| 有 `frontend/dist`（`INDEX_HTML` 非空） | `["SPAFallbackMiddleware", "CORSMiddleware", "AuthMiddleware"]` |

### 2.2 证据链（三段，全部可复现）

**第一段：注册顺序（`main.py`）**

```python
115  app.add_middleware(AuthMiddleware)                       # 先注册
116  app.add_middleware(CORSMiddleware, allow_origins=["*"],   # 后注册
117                        allow_credentials=False,
118                        allow_methods=["*"],
119                        allow_headers=["*"])                  # 122 结束
...
1152 if INDEX_HTML:                                             # 只有当 index.html 存在
1153     app.add_middleware(SPAFallbackMiddleware)              # 最后注册
```

**第二段：Starlette 的两行源码（决定性的一步）**

```python
# starlette/applications.py:98-101
def add_middleware(self, middleware_class, *args, **kwargs) -> None:
    if self.middleware_stack is not None:
        raise RuntimeError("Cannot add middleware after an application has started")
    self.user_middleware.insert(0, Middleware(middleware_class, *args, **kwargs))
    #                        ^^^^^^^^ 每次都是 PREPEND
```

```python
# starlette/applications.py:57-77
def build_middleware_stack(self) -> ASGIApp:
    ...
    middleware = (
        [Middleware(ServerErrorMiddleware, handler=error_handler, debug=debug)]
        + self.user_middleware
        + [Middleware(ExceptionMiddleware, handlers=exception_handlers, debug=debug)]
    )
    app = self.router
    for cls, args, kwargs in reversed(middleware):        # 75-76
        app = cls(app, *args, **kwargs)                   # 77
    return app
```

**第三段：推理**

1. `add_middleware` 是 `insert(0, ...)`，所以注册顺序 `[Auth, CORS, SPA]` 变成 `user_middleware = [SPA, CORS, Auth]`。
2. `build_middleware_stack` 先构造 `[ServerError, SPA, CORS, Auth, Exception]`，再 **`reversed()` 从右往左**逐层包裹：
   先 `Auth(router)`，再 `CORS(Auth(router))`，最后 `SPA(CORS(Auth(router)))`。
3. 因为包裹是从里往外，**列表里的第 0 个元素是最外层**。`user_middleware[0] == SPAFallbackMiddleware`，所以 SPA 最外层。
4. 等效的记忆法：`add_middleware` 的**最后一个**调用在最外层，因为每次 prepend 之后再被 reversed 反转回来。

### 2.3 顺序为什么必须是这样（而不是"随便"）

| 现象 | 原因 | 实测 |
|---|---|---|
| 浏览器访问深层链接 `/settings/deep` 落回登录页而不是看到 401 | Auth 在最内层返回 401 JSON → CORS 原样透传（补 `ACAO`）→ **SPA 把 401 的正文换成 `index.html`、状态码改成 200** | `status=200`、`content-type=text/html`、正文含 index 标记 |
| `/api/folders` 未认证仍是 401 | SPA 有 `not path.startswith("/api")` 的保护 | `401 {"detail":"Unauthorized"}` |
| 预检请求从不返回 401 | CORS 在 Auth **外面**，带 `Access-Control-Request-Method` 的 `OPTIONS` 由 CORS 自己回答，根本不调 `Auth` | `OPTIONS /api/folders` → `200 OK`，正文 `OK` |
| 401 响应带 `Access-Control-Allow-Origin: *` | CORS 包裹了 Auth，`send()` 时给内层响应补头 | 401 的 `acao=*` |
| **被 SPA 改写的响应丢掉了 CORS 头** | 顺序是 `SPA(CORS(...))`：CORS 只修饰**内层**响应，SPA 在最外层又造了一个全新的 `Response(index.html)`，CORS 已经"下班"了 | `GET /nonexistent-page` + `Origin` → 200 + `acao=None` |

最后一条是**真实的顺序副作用**，不是理论推演。F8（Android）必须知道：从 `capacitor://localhost` 这类跨源环境直接导航到一个深层链接时，改写的 `index.html` 没有 CORS 头，浏览器可能拒绝。Rust 实现有两条路：①严格复现（保留这个缺陷，把它登记成 DIFF）；②让 CORS 包在 SPA 外面（那么 401 的 `index.html` 也带 CORS 头）。**这条需要总协调拍板**，见 §11 的 `OPEN-B8-2`。

### 2.4 协议层的前置条件（裸 socket 实测，`TestClient` 测不到）

`AuthMiddleware` 用的是 `request.url.path`，它在 uvicorn 那一层就已经被 `unquote()` 过
（`uvicorn/protocols/http/h11_impl.py:201`）。因此 Rust 网关必须**先解码再匹配**，且解码规则要与 uvicorn 一致，否则会出现「Python 401、Rust 放行」的差异。实测（裸 socket，`HTTP/1.1`、`Connection: close`）：

| 请求行 | 结果 | 说明 |
|---|---|---|
| `GET //api/folders` | `200` + `index.html` | 双斜杠不会规范化成 `/api`，所以不是 media/app 路由，最后被 SPA 改写 |
| `GET /./api/health` | `200` + `index.html` | 同上 |
| `GET /api/%66olders` | `401` | `%66` → `f`，路径变成 `/api/folders`，命中 app 鉴权 |
| `GET /api/health/../folders` | `401` | 未规范化，路径不以 `/api/health` 精确匹配 → app 鉴权 |
| `GET /assets%2f..%2fapi%2ffolders` | `404` | 解码后是 `/assets/../api/folders`，不以 `/assets` 前缀匹配（前缀是 `/assets`，这里是 `/assets/..`，**会**匹配……实测是 404，见下） |
| `GET /fonts/../api/folders` | `404` | 命中 `/fonts/` 前缀 → 公开 → 交给 StaticFiles → 404 |
| `GET /api/subtitle-fonts/../../folders` | `404` | 命中谓词 7（GET + 前缀）→ 公开 → 交由路由 → 404 |
| `GET /page`、`GET /%2e%2e/etc` | `200` + `index.html` | SPA 改写 |

> `%2f` 那一行需要解释：`/assets%2f..%2fapi%2ffolders` 解码后是 `/assets/../api/folders`，
> `startswith("/assets")` 为真 → 公开 → 交给 `StaticFiles` → 它拒绝 `..` → 404。
> 也就是说 **白名单前缀匹配发生在路径规范化之前**，一个形如 `/assets/../api/xxx` 的请求
> 绕过了鉴权，只是随后被静态文件层挡住。Rust 若用 axum 的 `Router`（会自动规范化）就会得到不同的结果。
> 这一条必须写进 C5 的验收：**要么同样不规范化，要么登记成 DIFF 并证明不可利用**。

### 2.5 无 SPA 的情况

`main.py:1152` 的条件是 `if INDEX_HTML:`，而 `INDEX_HTML` 只在 `frontend/dist/index.html` 存在时才被赋值（`main.py:1118-1122`）。
所以：

- **Docker 生产镜像**：`frontend/dist` 存在 → SPA 注册 → 顺序是 SPA → CORS → Auth。
- **纯后端开发**（`cd backend && uvicorn`，且没跑过 `npm run build`）：`INDEX_HTML == ""` → SPA **不注册** → 顺序是 CORS → Auth → 深层链接返回原始 401 JSON。

C5 的网关**总是**有前端静态资源（Rust 版把 `frontend/dist` 打进镜像），所以必须按「SPA 已注册」实现。
但在影子对比时，如果 Python 侧是纯后端起的，两边的 401 形状会不同 —— 这是**测试环境配置问题**，不是行为差异。

### 2.6 `lifespan` 里与鉴权相关的副作用

```python
55  @asynccontextmanager
56  async def lifespan(app: FastAPI):
57      await init_db()                        # 建表 + 迁移
58      setup_file_logging(settings.data_dir)
59      mark_update_success_after_restart()    # 可能写 data/updates/status.json
61      startup_task = None
62      if settings.scan_on_startup and await has_any_library_setting():
63          startup_task = asyncio.create_task(run_startup_scan())
66      if os.environ.get("FILE_WATCHER_ENABLED", "true").lower() not in {"0", "false", "no"}:
67          from .watcher import start_file_watcher
68          watch_task = asyncio.create_task(start_file_watcher(startup_task))
73      yield
    ...
73      await close_db_pool()
```

与 B8 相关的是两件事：

1. **`/api/health` 会写盘**（`main.py:141-146`：在 `data_dir` 下写 `.healthcheck` 再删掉）。所以
   「健康检查只读」是错觉；健康检查需要一个可写的 `data_dir`，否则返回 503。
2. **`scan_on_startup` 默认 True**，但它前面还有 `await has_any_library_setting()` 这个门（`main.py:62`）。
   首次部署时没有 library_settings，所以**不会**触发启动扫描 —— 这与「首次部署到建号之前」的 F-04 窗口期叠加，
   意味着那段窗口期里服务器几乎没有负载，攻击面却最大。

---

## 3. token 字节布局与校验

### 3.1 签名密钥

```python
# backend/app/auth.py:8-13
def auth_secret() -> str:
    secret_material = settings.auth_password_hash or settings.auth_pass
    secret = f"{settings.auth_user}:{secret_material}"
    if secret == ":":
        return os.environ.get("MEDIATREE_MEDIA_TOKEN_SECRET", "") or "mediatree-uninitialized-token-secret"
    return secret
```

| 状态 | `auth_password_hash` | `auth_pass` | `auth_user` | `auth_secret()` |
|---|---|---|---|---|
| 未初始化 | `""` | `""` | `""` | `"mediatree-uninitialized-token-secret"`（或环境变量） |
| 只写了用户名 | `""` | `""` | `"admin"` | `"admin:"` ← **可预测，F-04-4** |
| 环境变量预置凭据 | `""` | `"pw"` | `"admin"` | `"admin:pw"` |
| 正常（建号后） | `"pbkdf2:…"` | `""` | `"admin"` | `"admin:pbkdf2:…"` |
| 改密码中途崩溃 | `""`（刚被清空） | `""` | `"admin"` | `"admin:"` ← 同上 |

**关键点**：判据是 `secret == ":"`（字符串比较），**不是** `not auth_configured`。
这两个条件在「只写了用户名」时**不等价**：`auth_configured` 为 False，但 secret 不是 `":"`。
DIFF-004 修的是后者——`auth_configured` 为假时一律拒绝签发与校验。

`auth_password_hash` 优先于 `auth_pass`：建号（`auth.py:31-35`）会把 `auth_pass` 置空并只写 hash。

### 3.2 签发

```python
# security.py:62-65
def _sign_token(kind, expiry, nonce):
    payload = f"{kind}:{expiry}:{nonce}"
    signature = hmac.new(_auth_secret().encode(), payload.encode(), "sha256").hexdigest()
    return f"{payload}:{signature}"
```

```
会话：expiry = int(time.time()) + 7*24*60*60       # security.py:17,86
        nonce  = secrets.token_urlsafe(18)          # security.py:87  → 24 个 base64url 字符
        kind   = "auth"
        例：auth:1735756800:b8Nonce0-_abcdefghijklm:<64 位小写 hex>

媒体：expiry = int(time.time()) + 6*60*60           # security.py:16,51
        nonce  = secrets.token_urlsafe(18)          # routers/auth.py:52
        kind   = "media"
        例：media:1735689600:b8Nonce0-_abcdefghijklm:<64 位小写 hex>
```

四个字段共 **4 段**，用 `:` 分隔，**没有任何转义**。因此：

- nonce 里出现 `:` 会让 token 变成 5 段 → 校验直接 False（`media.nonce-with-colon` 金标）。
- `secrets.token_urlsafe` 的字母表是 `A-Za-z0-9-_`，本身不含 `:`，所以现实中不会触发；但 Rust 必须知道这个约束，不能把 nonce 当任意字符串处理。

### 3.3 校验（精确步骤）

```python
# security.py:68-82
1  parts = (token or "").split(":")
2  if len(parts) != 4:                        return False      # 69-71
3  token_kind, expiry_raw, nonce, signature = parts
4  if not hmac.compare_digest(token_kind, kind): return False   # 73-74
5  try: expiry = int(expiry_raw)
6  except ValueError:                         return False      # 75-78
7  if expiry < int(time.time()) or not nonce: return False      # 79-80
8  expected = _sign_token(kind, expiry, nonce).rsplit(":", 1)[-1]
9  return hmac.compare_digest(signature, expected)             # 82
```

逐条翻译成 Rust 的**硬约束**：

| # | 约束 | 容易写错的地方 |
|---|---|---|
| 1 | 先 `split(':')` 再判段数，不是正则 | 用 `splitn(4, ':')` 会让 5 段的 token 通过 |
| 2 | 恰好 4 段 | 3 段、5 段、1 段全部 False |
| 4 | kind 用**常数时间**比较 | 普通 `==` 不是常数时间；行为相同但安全要求不同 |
| 5 | `int()` 的宽松性：接受 `+42`、` 42 `、`1_000`、Unicode 数字 | Rust `i64::from_str` 接受 `+42`，不接受 `1_000` 与全角数字。**差异不影响结论**（见下一格） |
| 5b | **签名覆盖的是 `int()` 之后的归一化值**，不是原始字面量（`security.py:79` 调 `_sign_token(kind, expiry, nonce)`，传的是 `expiry` 而非 `expiry_raw`） | 所以 `+1704...` **与 ` 1704...`、`1_704...` 全部能通过**——只要 `int()` 能解析，重签用的就是归一化后的十进制值。**Rust 必须先解析成整数，再用整数重签**（不是用原始字面量）。C7 已实测确认，并由金标 `media.expiry-plus-sign` 钉住。~~原始字面量~~ 的说法是错的（总协调 2026-10-21 更正） |
| 7 | **`<` 严格小于**：`expiry == now` 通过 | 写成 `<=` 会让边界差 1 秒（金标 `media.expiry-equal-now` = True） |
| 7b | `nonce` 空串即 False | 与签名无关，单独一条 |
| 9 | 只比较字符串，不做 hex 解码 | 大写 hex 被**拒绝**（`media.sig-uppercase-hex` = False） |
| — | 没有最大有效期、没有 `iat`、没有吊销列表 | 会话 token 签发后 7 天内无法作废 |

**没有服务端会话表**，所以：

- 改密码**不会**让已签发的会话 token 立即失效——但只要密码变了，`auth_password_hash` 变了，secret 也就变了，
  旧 token 的签名对不上 → **实际会失效**。注意这是"因为密钥变了"而不是"因为吊销"，两者在 Rust 里都必须成立。
- 但**改密码后**如果 `auth_password_hash` 为空（例如只用了 `auth_pass` 的部署），secret 仍可能不变。
- 登出只是前端删掉 `localStorage`。

### 3.4 `has_app_auth`：Basic 与 Bearer（OPEN-5 保留 Basic）

```python
# security.py:105-118
def has_app_auth(request) -> bool:
    if not settings.auth_configured:                       return False   # 106-107
    auth = request.headers.get("Authorization", "")
    if auth.startswith("Bearer ") and _verify_auth_session_token(auth[7:]):  return True   # 109-110
    if auth.startswith("Basic "):
        try:
            decoded = base64.b64decode(auth[6:]).decode()
            user, _, pwd = decoded.partition(":")
            return verify_auth_credentials(user, pwd)
        except Exception:
            return False                                    # 116-117
    return False                                            # 118
```

| 约束 | 值 | 证据 |
|---|---|---|
| scheme 大小写 | **敏感**，`basic` / `BASIC` / `bearer` 全部拒绝 | `startswith`（实测 15 种写法全部 False） |
| 分隔 | 恰好一个空格；`auth[7:]` / `auth[6:]` | 多空格会让 payload 多一个空格 |
| Bearer 与 Basic 的优先级 | Bearer 先试，失败**不会**回落到 Basic（`if/if` 而非 `if/elif`，但 Bearer 失败时 `_verify_auth_session_token` 返回 False，接着走第二个 `if`；如果头是 `Bearer xxx` 则第二个 `if` 不成立） | 结构如此 |
| Basic 解码 | `base64.b64decode`（默认 `validate=False`，忽略非法字符） | `Basic **notbase64**` → 解码后 `bytes` 不是合法 UTF-8 → `.decode()` 抛错 → False，**不产生 500** |
| Basic 分割 | `partition(":")` 只按**第一个**冒号切 | 密码里可以有冒号；用户名里不能 |
| 会话检查 | `_verify_auth_session_token` 先查 `auth_configured`（`security.py:92-93`） | 伪造的 auth token 在未初始化时被挡住（F-04-5）|
| `auth_configured` 为假 | 直接 False，**不看任何头** | 这条就是「未初始化时服务器不放行」的依据 |

`verify_auth_credentials`（`auth.py:16-28`）的细节见 §5.3。

### 3.5 四个 auth 路由的精确契约

| 路由 | 鉴权 | 请求 | 成功响应 | 错误 |
|---|---|---|---|---|
| `POST /api/auth/login` | public | `{"username", "password"}` | `{"token": "<auth token>", "ok": true}` | `409 {"detail":"Authentication is not initialized"}`（未配置）<br>`401 {"detail":"Invalid credentials"}` |
| `POST /api/auth/setup` | public | `{"username", "password"}` | `{"token": "<auth token>", "ok": true}` | `409 {"detail":"Authentication is already initialized"}`<br>`400 {"detail":"username required"}`<br>`400 {"detail":"password must be at least 8 characters"}` |
| `GET /api/auth/status` | public | — | `{"need_auth": true, "auth_configured": <bool>}` | — |
| `POST /api/media-token` | **app** | — | `{"token": "<media token>", "expires_at": <unix int>}` | `401 {"detail":"Unauthorized"}` |

顺序细节（`routers/auth.py`）：

- `login` 先判 `auth_configured`（`:22`）**再**验凭据，所以未初始化时是 409 而不是 401。
- `setup` 先判 `auth_configured`（`:31`）再校验新凭据（`:35`），所以重复建号是 409 而不是 400。
- `setup` 的 `username` 会 `strip()`（`:33`），`password` **不会**。
- `media-token` 的 `has_app_auth(request)`（`:49`）在中间件里其实**已经跑过一次**——中间件放行后才进 handler。
  这是冗余检查，但**不要删**：它保证了 handler 被内部调用时也安全。Rust 侧可以保留为一次廉价断言。

---

## 4. F-04：初始化前可伪造媒体 token

### 4.1 三条同时成立才形成漏洞

```
① auth.py:11-12   secret 材料为空时 → 返回公开常量 "mediatree-uninitialized-token-secret"
② security.py:101-102  _verify_media_token 直接 _verify_signed_token(token, "media")
                        —— 不检查 settings.auth_configured
③ security.py:45-48     if _is_media_route(path): if has_media_access(request): 放行
                        has_media_access (127-133) 先试 app auth，再试 token
                        —— 只要 token 通过就 True
```

对比**会话**分支：`_verify_auth_session_token` 在 `security.py:92-93` **有** `auth_configured` 检查，
所以伪造的 `auth:` token 不能当 Bearer 用。**差别只存在于 media 分支。**

### 4.2 五种伪造场景（金标 `auth_gateway.tokens.json` → `f04_forgery.scenarios`）

| # | 场景 | 密钥 | Python | Rust（DIFF-004 后） |
|---|---|---|---|---|
| **F-04-1** | 未初始化 + 用公开默认密钥签 `media:` token，走 `?token=` | `mediatree-uninitialized-token-secret` | **200，读得到文件** | 401 |
| **F-04-2** | 同上，走 `X-MediaTree-Media-Token` 头 | 同上 | **200** | 401 |
| **F-04-3** | 部署时设了可预测的 `MEDIATREE_MEDIA_TOKEN_SECRET`（`.env.example` 里**没有**这个变量，所以多数部署用的是默认值） | 运维选的值 | 200 | 401（`auth_configured` 为假时该变量不再能绕过） |
| **F-04-4** | `auth_user` 有值但密码材料为空 → secret = `"admin:"`，同样可猜 | `"admin:"` | **200** | 401 |
| **F-04-5** | 用同一密钥签 `auth:` token 冒充 Bearer | 同上 | **401（已被挡住）** | 401（保持） |

实测记录（`/tmp` 下的探测，与金标一致）：

```
1) forged media, far-future expiry, ?token=      -> 200
2) forged media via X-MediaTree-Media-Token      -> 200
3) forged kind=auth as Bearer                    -> 401   ← 会话分支已经正确
4) forged media, non-media route                 -> 401   ← 只在 media 路由上有效
5) auth_user=admin, secret='admin:'              -> 200
```

### 4.3 受影响的 12 条媒体路由

`MEDIA_ROUTE_PREFIXES`（`security.py:18-31`）覆盖：

| 前缀 | 攻击者可读到的内容 |
|---|---|
| `/api/stream/` | 整部视频（可配合 Range 分块下载） |
| `/api/media/` | **媒体挂载下的任意文件**（路径穿越由 `_resolve_media_path` 挡住，但挂载内全开） |
| `/api/cover/`、`/api/continue-cover/`、`/api/episode-still/`、`/api/thumbnail/` | 所有封面与截图 |
| `/api/subtitle-tracks/`、`/api/subtitle/`、`/api/subtitle-content/`、`/api/subtitle-file/` | 所有字幕（含内嵌 ASS 的完整文本） |
| `/api/media-info/` | 文件路径、时长、编码 |
| `/api/external-play/` | `.m3u` 播放列表（**含外部可用的 URL**） |

### 4.4 Rust 的正确行为（DIFF-004）

```
if not auth_configured:
    - 不签发任何 token（/api/media-token、/api/auth/login、/api/auth/setup 以外的路径全部拒绝）
    - 不校验任何 token（media token、session token 一律 False）
    - 媒体路由一律 401
    - /api/media-token 返回 401（它本身是 app 级）
```

**边界**：`/api/auth/setup` 在未初始化时**必须仍然可用**，否则首次部署无法建号。
`/api/auth/status` 仍返回 `{"need_auth": true, "auth_configured": false}`（前端靠它决定进向导）。
`/api/health`、`/api/version` 仍是 public（运维与健康检查）。

### 4.5 相关的 `python-drift.md` 状态

按 ADR-002 与 2026-10-21 的补充，F-04 与 F-05 **不在 Python 中修**，随迁移一起修。
`python-drift.md` 目前只有 7 行（无内容），B8 没有改动它。

---

## 5. 密码哈希

### 5.1 存储格式

```python
# backend/app/database.py:728-733
def _hash_password(password: str) -> str:
    salt = os.urandom(16)
    key = hashlib.pbkdf2_hmac('sha256', password.encode(), salt, 100000)
    return 'pbkdf2:' + salt.hex() + ':' + key.hex()
```

```
pbkdf2:<32 个 hex 字符 = 16 字节 salt>:<64 个 hex 字符 = 32 字节 key>
        ↑ 每次随机（os.urandom）        ↑ sha256 输出 32 字节
```

- 3 段；前缀**固定小写** `pbkdf2:`。
- 迭代 **100000** 次，盐 16 字节，key 32 字节。
- **函数本身不校验密码长度**；`>= 8` 的规则在 `valid_new_auth_credentials`（`auth.py:41-42`），
  只在建号与改密码时生效，登录时不做长度检查。
- 同一密码每次哈希结果不同（随机盐），所以**金标里的哈希必须用固定盐生成**（`PBKDF2_SALT = bytes.fromhex("b8"*16)`）。

### 5.2 写入时机

| 位置 | 触发 | 写什么 |
|---|---|---|
| `auth.py:31-35` `store_auth_credentials` | `POST /api/auth/setup`、`POST /api/auth/change-password` | `auth_pass=""`、`auth_password_hash=_hash_password(pw)`、`save_config()` |
| `auth.py:24-26` 透明升级 | 登录时命中旧格式 | `auth_password_hash=upgraded`、`auth_pass=""`、`save_config()` |
| `database.py:1251` | 媒体库密码 | 写 `library_passwords` 表（不是 config.json） |
| `main.py:248-249` | `POST /api/setup/save` 的 `libraries[].password` | 同上 |

**注意 `store_auth_credentials` 的顺序**（`auth.py:32-34`）：先改三个内存字段，再 `save_config()`。
如果在 `auth_pass = ""` 之后、`auth_password_hash = ...` 之前崩溃，磁盘上会留下
`auth_user` 有值、两个密码字段都为空的状态 —— 这正是 §3.1 表格里的「改密码中途崩溃」，
也是 **F-04-4** 的触发条件之一。

### 5.3 校验与透明升级（精确触发条件）

```python
# backend/app/database.py:736-760
def _verify_password(password, stored_hash) -> tuple[bool, str | None]:
    if not stored_hash:                                  return (True, None)        # 744-745 ⚠️
    if stored_hash.startswith('pbkdf2:'):
        parts = stored_hash.split(':')
        if len(parts) == 3:
            try:
                salt = bytes.fromhex(parts[1]); key = bytes.fromhex(parts[2])
                new_key = hashlib.pbkdf2_hmac('sha256', password.encode(), salt, 100000)
                return (new_key == key, None)            # 754              ⚠️ 非常数时间
            except (ValueError, IndexError):
                return (False, None)
    legacy = hashlib.sha256(password.encode()).hexdigest()
    if legacy == stored_hash:
        return (True, _hash_password(password))          # 759 ← 升级信号
    return (False, None)
```

**透明升级的精确触发条件**（三条同时成立）：

1. `stored_hash` **不是** `pbkdf2:` 前缀（`startswith` 失败 → 落到 legacy 分支）；
2. `stored_hash` 不为空（否则在 744 行就返回 `(True, None)`，不升级）；
3. `sha256(password).hexdigest() == stored_hash`（**不区分大小写**？不——`hexdigest()` 是小写，
   所以大写 hex 的旧哈希**不会**匹配。这一点与 token 签名一致）。

**写回时机与位置**（`auth.py:21-27`）：

```python
if settings.auth_password_hash:
    valid, upgraded = _verify_password(password or "", settings.auth_password_hash)
    if valid and upgraded:
        settings.auth_password_hash = upgraded    # 24
        settings.auth_pass = ""                   # 25
        settings.save_config()                    # 26 ← 同步落盘
    return valid
```

- 写回发生在 `verify_auth_credentials()` **返回之前**，即**同一次登录请求内**完成。
- `save_config()` 内部吞掉所有异常（`config.py:191-192`），所以 `data/` 只读时
  「登录成功但升级丢失」，用户无感、日志有一条 `Failed to save config`。
- 升级**只在登录时**发生。Bearer 会话认证（`_verify_auth_session_token`）不会触发升级，
  因为那条路径根本不查密码。

### 5.4 改密码（`main.py:407-423`）

```python
if not _has_app_auth(request) or not verify_auth_credentials(old_user, old_pass):
    raise HTTPException(401, "Invalid credentials")          # 415-417
valid, reason = valid_new_auth_credentials(new_user, new_pass)
if not valid:
    raise HTTPException(400, reason)                          # 418-420
store_auth_credentials(new_user, new_pass)
return {"ok": True}
```

- **要求 token 与旧密码同时正确**（注释写明 `prevent token-only attacks`）。
- 旧凭据用**请求体里的** `old_username` / `old_password`，不是 Basic 头里的。
- 成功响应只有 `{"ok": true}`，**不返回新 token** → 旧 token 的签名立刻失效（secret 变了）。
  前端必须在改密码后重新登录。

### 5.5 新凭据规则（`auth.py:38-43`）

```python
if not (username or "").strip():      return False, "username required"
if len(password or "") < 8:           return False, "password must be at least 8 characters"
return True, ""
```

- `username` 会 `strip()` 后判空；**存的是 strip 过的值**（`routers/auth.py:33` 与 `main.py:411` 都 strip）。
- `password` **不 strip**，长度按字符数（不是字节数），`>= 8`。
- 两条文案**逐字保留**（红线 9），Rust 不得翻译。

---

## 6. `config.json` 与 `.env`

### 6.1 字段集合（`config.py:177-188`，10 个，顺序即写入顺序）

```python
data = {
    "javdb_base_url": self.javdb_base_url,
    "tmdb_access_token": self.tmdb_access_token,
    "scrape_concurrency_per_library": self.scrape_concurrency_per_library,
    "scrape_global_concurrency": self.scrape_global_concurrency,
    "scraper_api_concurrency": self.scraper_api_concurrency,
    "scraper_http_timeout": self.scraper_http_timeout,
    "update_check_enabled": self.update_check_enabled,
    "update_check_interval_hours": self.update_check_interval_hours,
    "auth_user": self.auth_user,
    "auth_password_hash": self.auth_password_hash,
}
```

写入格式：`json.dump(data, f, indent=2)` → 缩进 2、**没有 `sort_keys`**、**没有尾随换行**、`ensure_ascii=True`。
所以磁盘上的键顺序**就是上面这个顺序**。Rust 要写出逐字节相同的文件，必须保持这个顺序。

**不在文件里的 Settings 字段**（存在于进程内，但不持久化）：
`media_root`、`data_dir`、`enable_builtin_scraper_plugins`、`javdb_cache_hours`、`javdb_request_interval`、
`tmdb_cache_hours`、`bangumi_cache_hours`、`tmdb_api_key`、`scan_on_startup`、`auth_pass`、`scraper_api_concurrency` 之外的全部。
完整字段表见 `fixtures/golden/auth_gateway/auth_gateway.config.json` 的 `settings_fields`。

### 6.2 哪两类键"读了也不生效"

| 类别 | 键 | 机制 | 证据 |
|---|---|---|---|
| **内部策略键**（4 个） | `javdb_cache_hours`、`javdb_request_interval`、`tmdb_cache_hours`、`bangumi_cache_hours` | ① `load_persisted_config` 显式跳过（`config.py:164`）<br>② `Settings.__init__` 在 pydantic 读完 env **之后**用硬编码字典覆盖（`config.py:79-85`）<br>③ `save_config` 根本不写它们 | 实测：`JAVDB_CACHE_HOURS=999`（env）→ `24`；`config.json` 写 `999` → `24` |
| **仅环境变量键**（2 个） | `enable_builtin_scraper_plugins`、`tmdb_api_key` | `load_persisted_config` 跳过（`config.py:164`）；`save_config` 不写 | 实测：`config.json` 写 `"enable_builtin_scraper_plugins": false` → 仍是 `True` |

理由（`CLAUDE.md`）：刮削缓存 TTL 与 Javdatabase 请求间隔属于**内部运行时策略**，不是用户配置；
`tmdb_api_key` 是历史兼容键，设置页只暴露 `tmdb_access_token`。

Rust 侧要求：这 6 个键**不进 `config.json`**、**不进模块清单的 `config_keys`**、**不接受 `/api/config` 修改**。

### 6.3 `.env` 加载优先级

```python
# backend/app/config.py:47-51
model_config = SettingsConfigDict(
    env_file=(str(_REPO_ROOT / ".env"), ".env"),
    env_file_encoding="utf-8",
    extra="ignore",
)
```

| 层级 | 来源 | 优先级 |
|---|---|---|
| 1（最高） | 进程环境变量 | 覆盖一切 |
| 2 | 工作目录的 `.env` | 覆盖仓库根的 |
| 3 | 仓库根的 `.env`（`_REPO_ROOT = backend/app/config.py` 的 `parents[2]`） | 被上面覆盖 |
| 4（最低） | `Settings` 的类默认值 | — |

实测（清空环境后）：

```
tuple (a, b) -> second      # 后面的赢
tuple (b, a) -> first
```

`extra="ignore"` 是**必须**的：`.env.example` 里有 `PUID` / `PGID`，它们不是 `Settings` 字段，
默认的 `extra="forbid"` 会在导入期抛 `ValidationError`。

**容器内**：`docker-compose.yml` 注入真实环境变量，所以 `.env` 文件的顺序在 Docker 部署里不起作用；
这个顺序只影响「裸机 `uvicorn`」的场景。Rust 的 host 配置服务应该照抄这个顺序（`ADR` 无异议）。

### 6.4 读回规则（`config.py:158-172`）

```python
for key, val in data.items():
    if key in _INTERNAL_SCRAPER_POLICY_KEYS or key in _ENV_ONLY_KEYS:
        continue                                              # 164-165
    if hasattr(self, key):                                    # 166
        if key in ("auth_user", "auth_password_hash") and val:
            setattr(self, key, val)                           # 167-168
        elif key not in ("auth_user", "auth_pass"):
            setattr(self, key, val)                           # 169-170
```

四条规则：

1. **两个跳过名单**（内部策略 + env-only）。
2. **`hasattr` 过滤**：不在 `Settings` 里的键静默丢弃（`not_a_field` 实测被丢）。
3. **`auth_user` / `auth_password_hash` 只在真值时应用** → 空字符串不会清空已有值。
   这条很关键：它让「用户清空用户名」无法通过 config.json 生效。
4. **`auth_pass` 永不从 json 读回**（`elif key not in ("auth_user", "auth_pass")` 把它排除），
   但 `auth_user` 也会被这个 `elif` 排除（已在第 3 条处理）。实测：`config.json` 里写
   `"auth_pass": "plain-from-json"` → `auth_pass` 仍是 `""`。

**F-05（DIFF-006）**：`except Exception: logger.exception(...)`（`config.py:171-172`）——
JSON 解析失败、文件读到一半被截断、权限不足，全都变成「沿用默认值」。
默认值是 `auth_user=""`、`auth_password_hash=""` → `auth_configured=False` →
**`POST /api/auth/setup` 重新开放，任何人都能注册管理员**。

实测：

```
corrupt config.json -> json.JSONDecodeError 被记录，auth_configured 仍为 False
```

Rust 正确行为（DIFF-006）：**读或解析失败 → host 拒绝启动**，输出中文日志，
绝不让 `auth_configured` 静默变假。这是安全级修复，不是体验优化。

### 6.5 `auth_configured` 真值表（`config.py:106-107`）

```python
return bool(self.auth_user and (self.auth_pass or self.auth_password_hash))
```

| `auth_user` | `auth_pass` | `auth_password_hash` | `auth_configured` |
|---|---|---|---|
| `""` | `""` | `""` | **False** |
| `"admin"` | `""` | `""` | **False** ← F-04-4 的状态 |
| `""` | `"x"` | `""` | **False** ← 只有密码没有用户名 |
| `"admin"` | `"x"` | `""` | True（纯 `AUTH_PASS` 部署） |
| `"admin"` | `""` | `"pbkdf2:…"` | True（正常） |
| `"   "`（全空格） | `"x"` | `""` | **True**（truthiness 不去空格） |

Rust 侧不得"顺手"把全空格当空：现状是 True，改动要登记 DIFF。

### 6.6 `/api/config` 的掩码

```python
# main.py:348-353
def _mask_sensitive(value: str) -> str:
    if not value:           return ""
    if len(value) <= 8:     return value[:2] + "***"
    return value[:4] + "***" + value[-4:]
```

| 输入 | 输出 |
|---|---|
| `""` | `""` |
| `"abcdefgh"`（8 字符） | `"ab***"` |
| `"abcdefghi"`（9 字符） | `"abcd***fghi"` |
| `"replay-corpus-token-0123456789abcdef"` | `"repl***cdef"` |

`POST /api/config` 的回写规则（`main.py:371-378`）：值等于 `""` → 清空；值含 `***` → **忽略**（不会把掩码写回去）。

### 6.7 原子写（DIFF-006）

Python `open(config_path, "w")` 先截断 → 崩溃/ENOSPC 留下空文件或半截文件 → 下次启动
`json.JSONDecodeError` → 落到 §6.4 的 F-05。

Rust 必须：写同目录临时文件 → `fsync` → `rename` 覆盖 → （可选）`fsync` 目录。
**"同目录"很重要**：跨文件系统 rename 不是原子操作。

---

## 7. CORS

### 7.1 配置（`main.py:116-122`）

```python
app.add_middleware(
    CORSMiddleware,
    allow_origins=["*"],
    allow_credentials=False,
    allow_methods=["*"],
    allow_headers=["*"],
)
```

展开后的实际值（Starlette `middleware/cors.py`）：

| 参数 | 传入 | 实际效果 |
|---|---|---|
| `allow_origins` | `["*"]` | `allow_all_origins=True`；简单响应固定 `Access-Control-Allow-Origin: *` |
| `allow_credentials` | `False` | **不**回发 `Access-Control-Allow-Credentials`；也**不**把 `*` 换成具体 origin |
| `allow_methods` | `["*"]` | 展开为 `("DELETE","GET","HEAD","OPTIONS","PATCH","POST","PUT")`（`ALL_METHODS`） |
| `allow_headers` | `["*"]` | `allow_all_headers=True`；预检时**镜像** `Access-Control-Request-Headers` |
| `expose_headers` | 未传 | 无 `Access-Control-Expose-Headers` ← **前端读不到 `Content-Range`** |
| `max_age` | 默认 | `Access-Control-Max-Age: 600` |

### 7.2 预检（preflight）如何被处理

Starlette 的判断（`middleware/cors.py:80-96`）：

```
if scope["type"] != "http"       -> 直接透传
if 没有 Origin 头                 -> 直接透传（完全不过 CORS）
if method == "OPTIONS" 且有 Access-Control-Request-Method
                                 -> 自己回答 preflight_response()，不调内层 app
否则                              -> simple_response：调内层，再补头
```

预检响应**不经过 Auth**（因为 CORS 在 Auth 外面）。实测：

```
OPTIONS /api/folders  无 Origin                 -> 401  ← 没有 Origin 就不算 CORS，直接进 Auth
OPTIONS /api/folders  有 Origin，无 ACRM        -> 401  ← 同上（不是预检）
OPTIONS /api/folders  有 Origin + ACRM          -> 200 "OK"，ACAO: *  ← 预检，未认证也通过
OPTIONS /api/health   有 Origin + ACRM          -> 200 "OK"，两秒内返回
```

失败时（不存在的 origin、方法不在允许列表等）返回 `400 Disallowed CORS ...`，
但这里 `allow_all_origins` 与 `allow_methods=ALL_METHODS`，所以**永远不会失败**。

### 7.3 简单响应的头

| 响应类型 | 带 `ACAO: *`？ |
|---|---|
| 200 正常响应（有 `Origin`） | 是 |
| 401（Auth 产生，有 `Origin`） | 是（`main.py` 的 `JSONResponse` 被 CORS 包裹） |
| 404 被 SPA 改写（有 `Origin`） | **否**（SPA 在最外层，新的 `Response` 没有 CORS 头） |
| 没有 `Origin` 头的请求 | 无 CORS 头 |

### 7.4 Rust 实现要点

- 必须**镜像** `Access-Control-Request-Headers`，而不是列固定白名单——否则
  Android 用自定义头（如 `X-MediaTree-Media-Token`）会被预检拦下。实测：
  `Access-Control-Request-Headers: authorization,x-media-tree-media-token` 的预检正常返回 200。
- `allow_credentials=False` 与 `allow_origins=*` 必须同时成立。把 credentials 打开（常见"顺手"改动）
  会让浏览器拒绝 `*`，整个 Android 方案崩掉。
- 预检必须在**鉴权之前**回答。Rust 若把 CORS 放在 Auth 内层（等价于 Python 的反向），
  未认证的预检会拿到 401，浏览器直接判定 CORS 失败。
- `expose_headers` 的缺失是现状：Range/转码响应头（`Content-Range`、`X-Content-Duration`）
  在跨源场景下前端**读不到**。E13 若要读 `Content-Range`，必须新增 `expose_headers` 并登记 DIFF。

---

## 8. SPA 回退

### 8.1 精确路径判定（`main.py:1125-1150`）

```python
class SPAFallbackMiddleware(BaseHTTPMiddleware):
    async def dispatch(self, request, call_next):
        try:
            response = await call_next(request)
        except HTTPException:
            raise                                    # 1130-1131
        except Exception:
            if request.url.path.startswith("/api"):
                raise                                # 1133-1134
            return Response(content=INDEX_HTML, media_type="text/html")   # 1137-1138

        if response.status_code == 404 and INDEX_HTML \
                and not request.url.path.startswith("/api") \
                and not request.url.path.startswith("/assets") \
                and not request.url.path.startswith("/fonts") \
                and request.url.path not in PUBLIC_FRONTEND_PATHS:
            return Response(content=INDEX_HTML, media_type="text/html")   # 1136-1139

        if response.status_code == 401 and INDEX_HTML \
                and not request.url.path.startswith("/api") \
                and not request.url.path.startswith("/assets") \
                and not request.url.path.startswith("/fonts") \
                and request.url.path not in PUBLIC_FRONTEND_PATHS:
            return Response(content=INDEX_HTML, media_type="text/html")   # 1143-1146

        return response
```

**改写条件 = 5 个子条件同时成立**：

| # | 条件 | 说明 |
|---|---|---|
| 1 | `response.status_code in (404, 401)` | 只这两个。**403/405/500 不改写** |
| 2 | `INDEX_HTML` 非空 | 即 `frontend/dist/index.html` 存在 |
| 3 | `not path.startswith("/api")` | 注意是 `/api`（不是 `/api/`）：`/apixxx` 也会被挡住 |
| 4 | `not path.startswith("/assets")` | 同上，`/assetsfoo` 也被挡住 |
| 5 | `not path.startswith("/fonts")` | 同上 |
| 6 | `path not in PUBLIC_FRONTEND_PATHS` | 即 `/login-logo.png`、`/site-logo.png` 保留原始 404 |

改写后的响应：

- 状态码 **200**（不是 401/404）
- `content-type: text/html; charset=utf-8`
- 正文 `INDEX_HTML` 原文
- **没有 CORS 头**（§2.3）
- **没有 `Cache-Control`**

另外还有一条**不经过状态码**的改写（`main.py:1132-1138`）：内层抛**非 `HTTPException` 的异常**
且路径不以 `/api` 开头时，也返回 `index.html`（同时 logger.warning 打完整 traceback）。
`HTTPException` 会被重新抛出（交给 FastAPI 的异常处理器）。

### 8.2 实测矩阵

| 请求 | 内层结果 | SPA 之后 |
|---|---|---|
| `GET /`（未认证） | Auth 401 | **200 + index.html** |
| `GET /settings/deep`（未认证） | Auth 401 | **200 + index.html** |
| `GET /page`、`GET /%2e%2e/etc` | 404 | **200 + index.html** |
| `GET /api/folders`（未认证） | Auth 401 | 401（不匹配条件 3） |
| `GET /assetsfoo`（未认证） | 404（没有这个静态文件） | **404**（不匹配条件 4） |
| `GET /assets/x.js`（不存在） | 404 | **404**（不匹配条件 4） |
| `GET /fonts/x.woff2`（不存在） | 404 | **404**（不匹配条件 5） |
| `GET /fonts`（未认证） | Auth 401（前缀是 `/fonts/`，带斜杠） | **401**（不匹配条件 5） |
| `GET /login-logo.png`（文件缺失） | 404 | **404**（条件 6） |
| `GET /Login-logo.png` | Auth 401（大小写敏感） | 401 还是 index？→ 不在 `PUBLIC_FRONTEND_PATHS`，**不以 `/api`/`/assets`/`/fonts` 开头 → 改写为 index.html** |

最后一行是一个易漏点：`/Login-logo.png` **不是**公开路径（大小写敏感），所以未认证时 Auth 返回 401，
然后 SPA 把它改写成 `index.html`（200）。用户看到的是登录页而不是"图片 401"。

> 上面 `/Login-logo.png` 的结论来自条件链推导；`/assetsfoo`、`/fonts`、`/login-logo.png` 三行有
> `TestClient` 实测（见 `lanes/B/B8.md` 的证据段）。Rust 实现时用条件链判定即可，不必逐条测。

### 8.3 与 DIFF-048 / DIFF-054 的交叉点（实测）

`/api/subtitle-fonts/`（尾斜杠空名）是白名单与路由分派交互最复杂的一条：

| 方法 | 未认证 | 已认证 | 说明 |
|---|---|---|---|
| `GET` | **500** `text/plain` | **500** | `resolve_font_path('')` → `Path('')` → `FileResponse` 对目录抛 `RuntimeError`，未捕获（DIFF-048） |
| `HEAD` | **500** `text/plain` | **500** | 同一处理函数 |
| `DELETE` | 401 | **405**（`Allow: GET`） | 路径模板 `{*name}` 匹配空串但 DELETE 路由未注册该形状（DIFF-054） |

注意 `GET /api/subtitle-fonts/` **未认证时也是 500**：因为它命中谓词 7（`GET` + `/api/subtitle-fonts/` 前缀），
**公开**放行，然后才在 handler 里炸掉。Rust 按 DIFF-048/054 统一返回 **404**。

对照：`GET /api/subtitle-fonts`（无尾斜杠）= 200 列表；`POST /api/subtitle-fonts` = 401（不满足 GET/HEAD 限定）。

### 8.4 Rust 实现要点

- 判定必须用**未规范化的原始路径**（与 uvicorn 的解码后路径一致），见 §2.4。
- 改写是「整个响应替换」，不是「改状态码」。原响应的头全部丢弃，新响应只有 `content-type` + `content-length`。
- `HEAD` 请求也要能改写（Python 的 `Response` 会正确处理 `HEAD`，正文为空但 `Content-Length` 保留）。
- 静态资源（`/assets`、`/fonts`）必须在 SPA 之前挂载好，否则 SPA 会把它们的 404 变成 index.html，
  导致 JS/CSS 加载失败却返回 HTML（浏览器的报错会非常难懂）。
- 静态资源的 `Cache-Control`：`/assets` 由 `StaticFiles` 自动加（含 ETag/Last-Modified）；
  两个品牌文件是 `public, max-age=86400`（`main.py:1106`）；字体是 `public, max-age=86400`。

---

## 9. gzip（DIFF-013，OPEN-6 已定稿）

用户决定：**开启 JSON gzip**，字节流除外。实现口径：

| 响应类型 | 是否压缩 | 判据 |
|---|---|---|
| `application/json` | **是** | 客户端 `Accept-Encoding` 含 gzip 且响应体 > 阈值 |
| `text/*`（含 `.m3u`、VTT） | **是** | 同上 |
| `image/*`、`video/*`、`font/*` | **否** | 已经压缩过，二次压缩无收益 |
| **Range 响应（206）** | **否** | 压缩会改变 `Content-Length`，破坏拖动 |
| `/api/stream/*`、`/api/media/*`、`/api/subtitle-file/*` | **否** | 字节流 |
| `/api/backup`、`/api/restore/upload` | **否** | tar.gz / 上传流 |
| **401 的 `{"detail":"Unauthorized"}`** | 可压可不压 | 25 字节，压缩后更大；建议不压 |

对比口径（`09-diff-registry.md` DIFF-013）：**比较解压后的内容**，忽略 `Content-Encoding` 与 `Content-Length`。
所以 A6 语料里的 `content-length` 不能直接比。

**一个坑**：`Content-Length` 在压缩后必须改成压缩后的长度（axum/tower-http 的 `CompressionLayer`
默认会移除 `Content-Length` 并改用 chunked）。旧前端如果有代码读 `Content-Length`，会拿到 `null`
—— 目前没有这样的代码（`api/client.ts` 只读 body）。

---

## 10. 媒体库密码（OPEN-2 / DIFF-011）

用户决定：**保持服务端不生效**，只在前端提示。

### 10.1 为什么它是死代码

```python
# main.py:911-933
async def api_media_file(file_path: str, request: Request):
    _require_media_access(request)                         # 913 ← 已经 401 过
    real = _resolve_media_path(file_path)
    for lib in await get_library_passwords():
        lib_root = Path(lib["media_root"]).resolve()
        if real.is_relative_to(lib_root) ...:
            valid = _has_media_access(request)             # 922
            if not valid:                                  # 923 ← 永远为 False
                lib_pwd = ...                              # 924-928 死代码
```

`_require_media_access(request)`（`913`）在 `has_media_access` 为假时**直接抛 401**，
所以走到 `923` 时 `has_media_access` 必然为真 → `not valid` 恒假 → 整个库密码分支不可达。

**而且**：库里 `pwd_hash` 的校验只在这个死分支里发生。其它读取接口
（`/api/cover`、`/api/subtitle-*`、`/api/media-info` 等）**完全不检查**库密码。

### 10.2 Rust 的正确行为

```
- 保留 /api/library-verify 与 /api/library-passwords（前端依赖）
- 媒体路由不检查库密码（与现状一致）
- 不新增服务端访问控制（那是新功能，不在重构范围）
- 若未来要做，必须走 CCR + 新 DIFF
```

**不要"顺手修好"**：给每个读接口加鉴权会给播放路径带来额外开销，而且会改变现有用户的行为
（他们现在输入库密码只是前端提示，真做了服务端校验会让一部分链接失效）。

---

## 11. 请求矩阵

见 `fixtures/golden/auth_gateway/README.md` 与 `auth_gateway.matrix.json`。摘要：

| 项 | 值 |
|---|---|
| 路由行 | 103（`contracts/routes.yaml`） |
| 认证变体 | 15 |
| 理论格数 | 1545 |
| 执行格数 | 1311（1545 − 234，跳过理由逐条记录） |
| 由鉴权层决定的格数 | 1146 |
| `auth-layer-as-expected` | 1134 |
| `diff-004-would-reject` | 12（**正是 F-04**） |
| `handler-result`（public 路由，状态码由 handler 决定） | 165 |
| `auth-layer-differs` | **0** |

与 A6 的互补关系：A6 的 250 条只用了 `app-basic`（216）/ `none`（29）/ `app-basic(new-password)`（5）
三种标签，且**一条 `text/html` 都没有**（SPA 回退从未被端到端覆盖）、**从未用 Bearer 头**、
**从未用 `X-MediaTree-Media-Token` 头**。本文的矩阵补的正是这三块。

---

## 12. 数据读写

B8 本身**不写业务数据**，只涉及两个文件：

| 文件 | 写者 | 格式 |
|---|---|---|
| `data/config.json` | `Settings.save_config()` | §6.1，改为原子写（DIFF-006） |
| `data/logs/mediatree.log` | `logger` + `RotatingFileHandler` | 2 MB × 3 轮转（`config.py:33`） |

对应的 storaged 命令：**无**。配置归 host，不进 `browser.db`。

`/api/health` 会写 `data_dir/.healthcheck` 再删除（`main.py:141-146`），属于"探测可写性"，
不是持久化。Rust 的 host 应保留同样的探测（否则容器只读挂载时健康检查会误报 green）。

---

## 13. 边界与异常

| 场景 | Python 行为 | Rust 要求 |
|---|---|---|
| `Authorization: Basic` 后跟非法 base64 | `except Exception: return False` → 401，**不 500** | 同样不 panic |
| `Authorization: Basic` 后跟合法 base64 但非 UTF-8 | `.decode()` 抛 `UnicodeDecodeError` → 被捕获 → 401 | 同上 |
| token 是 5 段（下载 token 形状） | `len(parts) != 4` → False | 网关要**分别**解析 4 段的会话/媒体 token 与 5 段的下载 token，不能共用一个解析器 |
| `expiry` 是 `1704...０`（全角） | `int()` 接受，但 payload 变了 → 签名不符 → False | 不 panic，返回 false |
| `config.json` 损坏 | 记日志、沿用默认值 → `auth_configured=False` → setup 重新开放（F-05） | **拒绝启动**（DIFF-006） |
| `config.json` 里有未知键 | `hasattr` 过滤，静默丢弃 | 同样丢弃（不要报错） |
| `data/` 只读 | `save_config` 吞异常；日志里一条 error | 记录 error；但**不得**因此把 `auth_configured` 变假 |
| `frontend/dist` 不存在 | `INDEX_HTML=""`，SPA 不注册 | Rust 始终有前端，按 SPA 已注册实现 |
| 请求路径含 `..`（未编码） | 不规范化，靠 `startswith` 判定 | 见 §2.4 的 `OPEN-B8-1` |

---

## 14. 可疑行为（待总协调决定，先登记，不自行修改）

| # | 现象 | 证据 | 建议 | 建议编号 |
|---|---|---|---|---|
| 1 | **CORS 在 SPA 内层，导致被 SPA 改写的响应丢掉 CORS 头** | `main.py:1152-1153` 的注册顺序 + Starlette 的 `reversed()`；实测 `GET /nonexistent-page` + `Origin` → 200 且无 `ACAO` | 两种选择：①严格复现（登记 DIFF，Android 可能受影响）；②把 CORS 移到 SPA 外层（改写后的 index.html 也带 CORS 头）。**我倾向 ①**，因为这是现状且不影响同源浏览器 | OPEN-B8-2 |
| 2 | 白名单前缀匹配发生在路径规范化之前，`/assets/../api/x` 绕过了鉴权（随后被静态文件层挡成 404） | §2.4 的裸 socket 实测 | Rust 用 axum 会自动规范化，结果不同。**要么复现不规范化，要么证明不可利用后登记 DIFF** | OPEN-B8-1 |
| 3 | 会话 token 无法吊销，改密码只能通过"密钥变化"被动使其失效 | `security.py` 无会话表 | 保持现状（现状即基线）。若要真吊销，是新功能 | OPEN-B8-3 |
| 4 | `_verify_password` 对空 `stored_hash` 返回 `(True, None)`，即**空哈希接受任意密码** | `database.py:744-745` | 目前被 `auth_configured` 挡住（有 hash 才可能进这个分支）。Rust 必须保留 `auth_configured` 守卫，**不得**单独调用 `_verify_password` | 与 DIFF-004 合并 |
| 5 | `allow_headers=["*"]` 镜像所有请求头，等于对预检不设限 | `main.py:121` + Starlette `cors.py:130-131` | 保持（Android 需要自定义头）。若要收紧，需先确认前端用了哪些头 | OPEN-B8-4 |
| 6 | 没有 `Access-Control-Expose-Headers`，跨源前端读不到 `Content-Range` / `X-Content-Duration` | `main.py:116-122` 未传 `expose_headers` | E13 若要读这些头，必须新增并登记 DIFF | 交 E13 |
| 7 | `GET/HEAD` 限定在两条谓词里重复表达（列表路径 + catch-all），漏一条就会让 `POST /api/subtitle-fonts` 变成公开 | `security.py:42-43` | Rust 用一张 `(match_kind, pattern, allowed_methods)` 表驱动，避免重复 | 实现约束 |
| 8 | `auth_user` 只有空格时 `auth_configured=True` | `config.py:106-107` 的 truthiness | 保持现状（异常输入） | OPEN-B8-5 |

---

## 15. 金标说明

### 15.1 输入集合

| 输入 | 用途 | 理由 |
|---|---|---|
| `fixtures/db/user-state.db` | 矩阵用的数据库 | A5 产出的固定金标库，`movies.id=5` 是真实条目 |
| `fixtures/media/`（通过 `MEDIA_ROOT=fixtures`） | 媒体路由的可读文件 | `media/JAV/SNIS-001/poster.jpg` 是小文件，读得快 |
| `fixtures/upstream/tape.jsonl` | 离线回放表 | 红线 13；`/api/tmdb-*` 等路由会打上游 |
| `PBKDF2_SALT = 0xb8 * 16` | 固定盐 | 让哈希可复现（`os.urandom` 不可复现） |
| `B8_CLOCK = 1704067200` | 固定时钟 | 让 token 与 `expiry` 可复现 |
| `B8_NONCE = "b8Nonce0-_abcdefghijklm"` | 固定 nonce | 24 字符，与 `token_urlsafe(18)` 长度一致 |

### 15.2 输出文件

| 文件 | 大小 | 关键内容 |
|---|---|---|
| `auth_gateway.policy.json` | 9.9 KB | 7 条公开谓词、12 个媒体前缀、判定树、DIFf-003/004/011/013 的口径 |
| `auth_gateway.middleware.json` | 4.0 KB | 两种注册顺序的实测、Starlette 源码依据、5 个顺序效应的实测 |
| `auth_gateway.tokens.json` | 14.4 KB | 21 条向量 + 5 个 F-04 场景 |
| `auth_gateway.config.json` | 7.0 KB | 10 字段、6 个被跳过的键、4 条读回规则、`auth_configured` 真值表、掩码 |
| `auth_gateway.passwords.json` | 4.4 KB | 9 条校验向量、升级触发条件、写回时机 |
| `auth_gateway.matrix.json` | 584 KB | 1545 行（每行一条：route × variant） |
| `MANIFEST.json` | 2.7 KB | 基线 commit、脚本 sha256、9 个源文件 sha256、各文件 sha256、计数 |

### 15.3 生成命令

```bash
cd /Volumes/STU/Code/mediatree-wt/B8
MT_NET_OFFLINE=1 TZ=UTC PYTHONPATH=backend python3.11 -I \
    tools/golden/auth_gateway.py --out fixtures/golden/auth_gateway/
```

### 15.4 两次生成的 sha256

| 文件 | sha256（两次一致） |
|---|---|
| `MANIFEST.json` | `f4103527c4556caff5b8a2ec230081ec304e8c7e5975f98a3b98229f14116cb8` |
| `auth_gateway.config.json` | `fd1f8f57bab496e367cfbc9b8e9cd73997111da7397c22ab382c40663f4f88bd` |
| `auth_gateway.matrix.json` | `dd1b60d8de6c06a9a4f6bd873660699b5923787c3026f49e1e5b34ede397d481` |
| `auth_gateway.middleware.json` | `b4d283182a64d40535b167e94718d9d50e7b9b72cd811fa4fe1828f70dd74d06` |
| `auth_gateway.passwords.json` | `f104a7edeff5c924666eb38bd14b830251359cf7022fe6e50ccdafe2cb5fe5af` |
| `auth_gateway.policy.json` | `f27668cab9ae9258c496851a029bc0ab04776b2635dcc20066bd18aef66607f0` |
| `auth_gateway.tokens.json` | `8a9f487aa97af6a3d4da0ab9a0bcfcf53ea1849005abea2e4798035aaade54c9` |

> `MANIFEST.json` 的 sha256 会随着它自己内容的变化而变化（它记录了其它文件的 sha256）。
> 上表是**最终提交**的那一次生成的结果；因此 `MANIFEST.json` 里记录的其它文件 sha256 必须与上表一致。
> 校验方式：`python3.11 -c "import json;m=json.load(open('fixtures/golden/auth_gateway/MANIFEST.json'));print(m['sections'])"`。

### 15.5 未覆盖的部分（诚实记录）

- 端到端 HTTP 层（uvicorn 的百分号解码、HTTP/1.1 keep-alive、chunked 编码）：
  只在 §2.4 用裸 socket 抽查了 10 条，没有做成金标。
- `/api/scan` 不带 `media_root` 的分支（长时间阻塞，F-10）。
- `POST /api/update/*` 的正常路径（离线不可得，A6 已记录）。
- 23 条有副作用的路由的「正确凭据下 handler 行为」（属于各模块自己的金标）。
- **gzip 的实际压缩结果**：DIFF-013 要求比较解压后内容，压缩算法本身不需要逐字节一致。
- 多实例共享 `MEDIATREE_MEDIA_TOKEN_SECRET` 的部署形态（F-04-3 只证明了这个变量的存在）。

---

## 16. 给 C5 实现者的清单

按优先级排序，每条都能在本文找到出处：

1. **公开白名单**：用一张表（`match_kind`, `pattern`, `allowed_methods`），7 条，**在媒体/应用鉴权之前**判定。`GET/HEAD` 限定不要漏（§1）。
2. **中间件顺序**：SPA 最外层 → CORS → Auth。Rust 的 `tower` 层顺序与 Python 相反（tower 是"先加的在最外层"），**不要照抄调用顺序**（§2）。
3. **token**：4 段、`split(':')`、`<` 严格比较、**用 `int()` 归一化后的值重签**、小写 hex、常数时间比较（§3.3）。
4. **DIFF-004**：`auth_configured` 为假 → 不签不验，媒体路由一律 401；但 `/api/auth/setup`、`/api/auth/status`、`/api/health`、`/api/version` 仍公开（§4.4）。
5. **Basic（OPEN-5）**：大小写敏感、单空格、`partition(':')`（§3.4）。
6. **`config.json`**：10 个字段、原顺序、原子写、读失败拒启动；6 个键不接受配置文件（§6）。
7. **CORS**：镜像 `Access-Control-Request-Headers`、预检不经过 Auth、`allow_credentials=False`（§7）。
8. **SPA**：401 **和** 404、6 个子条件、改写后是 200 + `text/html`（§8）。
9. **gzip**：JSON 与文本压缩，字节流与 206 不压（§9）。
10. **媒体库密码**：保持不生效（§10）。
11. **`X-MT-*` 头**：客户端带来的全部删掉再注入（`03-contracts.md` §3.2），不能让客户端伪造 `X-MT-Auth: app`（`08-verification.md` §4.5 的验收项）。
