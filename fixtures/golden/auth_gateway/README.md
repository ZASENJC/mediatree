# fixtures/golden/auth_gateway · B8 鉴权与网关金标

> 生成者：B8（规格探索者）　基线 commit：`7975fff6be395f3505728a189ac67b1c86ff1b74`
> 生成脚本：`tools/golden/auth_gateway.py`
> 规格：`docs/rust-refactor/specs/auth-gateway.md`
> 原始记录：`docs/rust-refactor/lanes/B/B8.md`

本目录回答一个问题：**`mt-gateway` 到底要复现哪些鉴权与网关行为，才能和冻结的 Python 一模一样。**
它不是 A6 `fixtures/http-corpus/` 的替代品，而是它的**补集**。

## 1. 文件

| 文件 | 内容 |
|---|---|
| `auth_gateway.policy.json` | 冻结的策略数据：公开白名单 7 条谓词（含 `file:line`）、12 个 `MEDIA_ROUTE_PREFIXES`、两个 TTL、token 字节布局、`AuthMiddleware.dispatch` 的 5 步判定树、Basic/Bearer 的解析规则、`?token=` 与头的优先级 |
| `auth_gateway.middleware.json` | 中间件包装顺序（**实测**，不是引用 `CLAUDE.md`）、Starlette 的两行源码依据、每个包装层对 401/404/CORS 的实际影响 |
| `auth_gateway.tokens.json` | 21 条 token 向量（固定密钥 / 固定时钟 / 固定 nonce，签名可逐字节复现）+ F-04 的 5 个伪造场景 |
| `auth_gateway.config.json` | `config.json` 的 10 个字段与写入顺序、哪些键读回时被跳过、`.env` 优先级、`auth_configured` 真值表、`/api/config` 的掩码规则 |
| `auth_gateway.passwords.json` | `pbkdf2:<salt>:<key>` 格式、9 条校验向量、透明升级的精确触发条件与写回时机 |
| `auth_gateway.matrix.json` | 请求矩阵：**103 条路由 × 15 种认证变体 = 1545 格**，逐格记录状态码、正文分类与判定 |
| `MANIFEST.json` | 基线 commit、生成命令、脚本 sha256、被覆盖源文件的 sha256、各文件 sha256、计数 |

## 2. 与 A6 语料的关系（互补，不重复）

`fixtures/http-corpus/` 的 250 条样本里，`request.auth` 只有三种取值：

| A6 标签 | 条数 |
|---|---|
| `app-basic` | 216 |
| `none` | 29 |
| `app-basic(new-password)` | 5 |

也就是说 A6 证明了「**有没有** app 凭据」这一维度，其余维度都是空白。本目录补的正是那些空白：

| 变体 | A6 有吗 | 本目录覆盖 |
|---|---|---|
| `none` | 有（29 条） | 103 条路由全跑 |
| `basic-ok` | 有（`app-basic`） | 103 条路由全跑 |
| `basic-bad` | **无** | 103 条路由全跑 |
| `basic-wrong-user` | 无 | 103 |
| `basic-malformed` | 无 | 103 |
| `bearer-session` | **无**（A6 从没用过 Bearer 头） | 103 |
| `bearer-forged` | 无 | 103 |
| `bearer-expired` | 无 | 103 |
| `bearer-kind-swap` | 无 | 103 |
| `media-query`（`?token=`） | 仅 1 条坏值 | 103 |
| `media-header`（`X-MediaTree-Media-Token`） | **无** | 103 |
| `media-forged` | 1 条（`playback.media_file.bad-media-token`） | 103 |
| `media-expired` | 无 | 103 |
| `media-query-shadow`（好头 + 坏 query） | 无 | 103 |
| `uninitialized`（未初始化 + 默认密钥） | 无 | 103 |

另外 A6 的 250 条里**一条 `text/html` 都没有**，也就是说 SPA 回退从未被语料覆盖。本目录不重复录 HTTP，而是把 SPA 的行为作为中间件证据写进 `auth_gateway.middleware.json`，并由 `policy.json` 的判定树固定。

## 3. 矩阵的判定口径

「同一路由 × 15 种认证方式」听起来只是 1545 个状态码，但直接比状态码会误判：`/api/detail/abc` 在鉴权通过后是 422，鉴权失败是 401 —— 两者都不等于期望的 `not-401` 语义。所以每格给一个 `verdict`：

| verdict | 含义 | 数量 |
|---|---|---|
| `auth-layer-as-expected` | 鉴权层判定与预期一致 | 1134 |
| `diff-004-would-reject` | **Python 现在接受，DIFF-004 之后 Rust 必须拒绝** | 12 |
| `handler-result` | public 路由：状态码只由 handler 决定，与凭据无关 | 165 |
| `not-run` | 该路由的 handler 有不可逆副作用（删库、改密码、起长任务） | 234 |
| `auth-layer-differs` | 鉴权层与预期不符 —— **必须为 0** | 0 |

`auth-layer-differs == 0` 是这张卡最重要的结论：150 多种「组合」里没有任何未解释的行为，
唯一的已知漏洞（F-04）被单独记成 `diff-004-would-reject`，与 DIFF-004 一一对应。

### 为什么有 234 格没跑

被跳过的路由都属于「跑一次就改变后续 1545 格的前提」：

- `POST /api/auth/change-password` 会改掉矩阵用的凭据；
- `POST /api/restore`、`POST /api/library/clear`、`DELETE /api/movies/{id}` 改数据；
- `GET /api/scan`、`POST /api/setup/save` 是长阻塞请求（F-10）；
- `POST /api/update/*` 需要出网和容器操作。

对这些行仍跑 `none` 与 `basic-bad` 两个变体（鉴权层在 handler 之前就拒绝，不会触达副作用），
所以「鉴权层是否正确」的覆盖是完整的；缺的只是「正确凭据时 handler 做什么」，而那部分属于 A6 与各模块自己的金标。

## 4. 可复现性

```bash
MT_NET_OFFLINE=1 TZ=UTC PYTHONPATH=backend python3.11 -I \
    tools/golden/auth_gateway.py --out fixtures/golden/auth_gateway/

# 两次运行逐字节一致
MT_NET_OFFLINE=1 TZ=UTC PYTHONPATH=backend python3.11 -I \
    tools/golden/auth_gateway.py --out /tmp/a
MT_NET_OFFLINE=1 TZ=UTC PYTHONPATH=backend python3.11 -I \
    tools/golden/auth_gateway.py --out /tmp/b
sha256sum /tmp/a/*.json /tmp/b/*.json
```

脚本的硬约束：

- `MT_NET_OFFLINE=1` 与 `TZ=UTC` 都会断言，缺一个立刻退出；
- 上游全部走 `fixtures/upstream/tape.jsonl` 回放，`socket.connect` 被替换成抛错（红线 13）；
- 数据目录是 `tempfile.mkdtemp()`，**不写仓库 `data/`**；
- `DATA_DIR` 与凭据必须在 `import app.main` **之前**设置（`settings` 是模块级单例）；
- 所有 `aiosqlite` 连接在 `finally` 里 `close_db_pool()`，否则解释器退出会挂住（B2 踩过）；
- 输出 `sort_keys=True, ensure_ascii=False, indent=2` + 换行；
- 矩阵的正文只记**形状**（`detail-unauthorized` / `json` / `html` / `binary`），不记 sha256——
  token、时钟、temp 路径、gzip 的 mtime 都会让两次运行的哈希不同。

## 5. 已知边界

- `fixtures/http-corpus/` 的 250 条仍是**端到端**语料的权威来源；本目录的矩阵是**进程内**（`TestClient`）测的，
  不经过 uvicorn，所以不覆盖 HTTP 协议层（例如 uvicorn 的百分号解码）。协议层的证据在
  `specs/auth-gateway.md` §2.4，用裸 socket 逐条测过。
- `updater.rollback` 的成功分支可能 `os._exit(0)`，矩阵把它放进跳过名单。
- 媒体路由的 5 条 404（`/api/subtitle/5/0` 等）来自夹具库里没有对应轨道，与鉴权无关，
  因此 `body_class` 只用来区分「是不是 401 信封」。
