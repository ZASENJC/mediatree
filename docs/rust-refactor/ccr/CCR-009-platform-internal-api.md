# CCR-009 · 平台内部接口 v1（身份、路由发布、配置写入、任务、事件）

- 提出者：总协调。日期：2026-12-22。状态：**已批准**（ADR-020）。
- 影响：`services/{host,gateway,storaged,plugin-runner}`、`crates/{sdk,mt-ipc}`、全部业务模块。
- 取代：CCR-006、CCR-008 的实现方式（判定目标不变，办法改简单，见 §3）。
- 目的：让 host、gateway、sdk、storaged 与各模块在同一份约定上并行开发。改动本文须先通知总协调。

所有接口走 UDS，JSON 用 UTF-8。时间一律是毫秒整数（`*_ms`）或 `YYYY-MM-DDTHH:MM:SS.sssZ`。错误体为 `{"detail": "...", "code": "..."}`。

## 1. 身份

- host 每次启动生成 32 字节随机根密钥 `R`，只在内存中。
- 进程 `P` 第 `g` 代的令牌 `T(P,g) = hex(HMAC-SHA256(R, "P@g"))`，通过 `MT_INTERNAL_TOKEN` 交给该进程。
- **进来的请求**：带 `X-MT-Internal-Token: T(自己)` 才接受。SDK 现有中间件不变。
- **出去的请求**（到 host、storaged）：带 `X-MT-Module: P@g` 与 `X-MT-Internal-Token: T(P,g)`。对方重算并用常量时间比较。
- `storaged` 与 `gateway` 是核心服务，另外得到 `MT_INTERNAL_ROOT = hex(R)`。gateway 用它给目标模块签令牌，storaged 用它核验调用者。其他进程不得拿到它，host 拉起子进程时必须清掉。
- host 拒绝不属于当前代次的调用者（`403 stale_generation`）。storaged 只核验身份与命令归属；旧代次写入由租约挡住。
- **模块调用模块**：先 `GET /internal/capabilities/resolve?capability=…`，响应在现有字段上增加 `token`（目标进程的令牌）。host 只对清单 `requires` 声明了该能力的调用者返回地址与令牌，否则 `403 capability_not_declared`。

目的是防止接错线和误用，不是防御被攻破的原生模块：同一用户下的进程本来就能读到同样的文件。

## 2. 路由发布（host → gateway）

`GET /internal/routes?after=<revision>&wait_ms=<0..25000>`，只允许 gateway。

```json
{"revision": 42, "modules": [
  {"id": "catalog", "generation": 3, "state": "ready", "socket": "/run/mediatree/catalog/3.sock",
   "routes": ["folders.list", "…"]}]}
```

`revision` 大于 `after` 立即返回，否则等到有变化或 `wait_ms` 到期（到期返回当前内容）。任何状态、代次变化都让 `revision` 加一。gateway 循环长轮询；连不上 host 时保留现有路由表并每 500 ms 重试。host 自己的公开路由固定转发到 host socket。

### 2.1 整个版本是否能用

`GET /internal/ready` 不要求身份（套接字目录只有当前用户能进），返回 `{"restoring": bool, "missing": [{"id","trouble","reason"}]}`，内容是应用自带的服务里还不能用的那些，用户停用的不算。

命令 `mt-host ready [忽略的模块…]` 读它。完整镜像更新时，旧容器里的更新器用 `docker exec` 在新容器里执行，所以**退出码和两行输出以后不能再改**：`0` 全部就绪、`3` 还在启动、`4` 有服务放弃了或镜像缺文件、`5` 正在撤销没做完的恢复、`1` 问不到；第一行是没就绪的服务名，第二行是原因。
同理，`data/updates/docker-update.result` 由旧版本写、新版本读：第一行 `watching`、`done` 或 `rolled back`，后面是原因。

## 3. 账号与配置写入

### 3.1 判定（取代 CCR-006 / 008 的来源证明）

`GET /internal/config` 顶层增加：`revision`（每次落盘加一）、`auth_state`：

| `auth_state` | 条件（按顺序取第一个命中） |
|---|---|
| `locked` | `config.json` 存在但读不出或不是 JSON 对象（host 按 DIFF-006 拒绝启动，所以实际不会出现在响应里） |
| `configured` | 有持久化的用户名和哈希 |
| `env` | 没有持久化哈希，环境变量 `AUTH_USER` 与 `AUTH_PASS` 都有值。语义与 Python 相同 |
| `lost` | 以上都没有，但本实例曾有管理员（`runtime.db` 的 `admin_configured` 标记，或 `browser.db` 里已有媒体库设置或影片） |
| `setup` | 以上都不是：全新实例，允许首次建号 |

- `lost` 时网关拒绝建号，返回 `503 {"code":"admin_lost"}`，中文说明两条恢复办法：恢复 `config.json`，或在宿主机执行 `docker exec <容器> mt-host reset-admin`。
- `mt-host reset-admin`：交互或参数给出用户名，生成或读取新密码（从 stdin，不进参数列表），原子写入 `config.json`，提示重启。能执行它的人已经有宿主机权限。
- 兼容字段 `first_setup_pending = (auth_state == "setup")`。

### 3.2 写入

| 接口 | 允许的调用者 | 请求 |
|---|---|---|
| `POST /internal/config/credentials` | gateway | `{"mode": "setup"\|"change"\|"upgrade", "expected_revision": n, "auth_user": "...", "auth_password_hash": "..."}` |
| `POST /internal/config/tmdb-token` | catalog、metadata | `{"tmdb_access_token": "..."}` |

- 落盘（临时文件、fsync、改名、目录 fsync）成功后才返回 `200 {"revision": n}`，随后发布 `config.changed`。
- `setup` 只在 `auth_state == "setup"` 时成功；`expected_revision` 不符返回 `409 revision_conflict`。并发建号最多一个成功。
- 日志、事件、错误里不出现令牌、密码、哈希。

### 3.3 算出来的配置项与插件的配置（2026-12-23 增补）

- `plugin_image_hosts`：字符串数组，启用中的上传插件在 `plugin.json` 的 `permissions.net` 里声明的网站，去重并排序。它不写进 `config.json`，不改变 `revision`，照常按清单的 `config_keys` 裁剪，目前只有 artwork 读取。插件启用、停用、更新或删除使名单变化时，host 发布 `config.changed`；模块收到任何 `config.changed` 都重新读取配置，不看 `revision`。
- 名单只说明主机名合法。地址是否在内网由 `mt-net` 按 `Source::ThirdParty` 在每一跳检查。
- 每个插件进程的清单都带 `scraper_http_timeout`，由 plugin-runner 用作单次请求的上限。插件自己仍然只读得到它在 `config_keys` 里声明的项。

## 4. 任务

表在 `runtime.db`，由 host 写。状态机见 03 §6。

| 接口 | 说明 |
|---|---|
| `POST /internal/tasks` | `{"kind","scope","trigger","payload"?}` → `201` 任务对象。同一 `(kind, scope)` 已有未结束任务时返回 `200` 和那个任务，带 `"created": false` |
| `PATCH /internal/tasks/{id}` | `{"state"?,"progress"?,"checkpoint"?,"result"?,"error"?}`，字段缺省即不变。返回完整任务对象，其中 `cancel_requested` 告诉模块该停了 |
| `GET /internal/tasks?kind=&scope=&owner=&state=&active=1&limit=` | 查询 |
| `GET /internal/tasks/{id}` | 单个 |
| `POST /internal/tasks/{id}/cancel` | 模块侧取消（例如刮削器改为 `none`） |

任务对象：`id`(ULID)、`kind`、`scope`、`owner`、`trigger`、`state`、`cancel_requested`、`progress`(对象，模块自定)、`checkpoint`、`payload`、`result`、`error`、`created_at`、`updated_at`、`finished_at`。

- 只有 `owner` 能 PATCH。终态不可再改（`409 task_finished`）。
- 进度更新只写内存并合并落盘，每任务每秒最多一次；状态、检查点变化立即落盘。
- 模块进程退出时，它名下 `running` / `cancelling` 的任务转 `interrupted`；host 启动时同样处理。模块就绪后自己查 `state=interrupted` 并决定续跑（PATCH 回 `running`）或标记 `failed`。
- 结束超过 30 天、且不在最近 200 条内的任务会被清理。

公开接口（`app`）：`GET /api/tasks?active=1&limit=`、`GET /api/tasks/{id}`、`POST /api/tasks/{id}/cancel`。不返回 `checkpoint` 和 `payload`。

## 5. 事件

- `POST /internal/events/publish`：现有形态不变，增加校验 `source` 必须是调用者自己。
- `GET /internal/events/subscribe?consumer=<id>&types=a,b[&after=n]`：NDJSON 长连接。给了 `consumer` 而没给 `after` 时，**从已提交的位置继续**；从未提交过则从 `0` 开始，所以模块首次上线能补收积压。每 15 秒发一个空行作为心跳。
- `POST /internal/events/commit`：`{"consumer","types":[...],"seq":n}`，只增不减。每行事件外层带 `seq`。
- 新事件到达要立即唤醒订阅者，不能靠固定间隔轮询数据库。
- 保留策略：所有已知消费者都提交过的事件保留 24 小时；总量超过 10 万条时，从最旧的已消费事件开始清理。
- `GET /api/events`（`app`）：只推 UI 事件（`module.state_changed`、`task.updated`、`scan.completed`、`metadata.applied`、`library.*`），从当前位置开始，不带内部字段。`task.updated` 是只推不落盘的瞬时消息，`data` 为公开任务对象，每任务每秒最多一条。

## 6. SDK 对应物（`crates/sdk`）

模块只用这些，不自己拼 HTTP：

| 名称 | 用途 |
|---|---|
| `sdk::run_module(build)` | `main.rs` 的全部内容：读环境、初始化日志、建运行时、挂载、监听、信号、排空 |
| `sdk::Platform` | 从 `ModuleContext` 构造的句柄，可克隆：`.storage()`、`.tasks()`、`.events()`、`.capabilities()`、`.config()` |
| `StorageClient::{command, batch, with_lease}` | 异步调用 storaged；`with_lease` 自动续租、结束或出错时释放，租约丢失时取消闭包 |
| `Tasks::{start, resume, active, cancel}` → `TaskHandle::{progress, checkpoint, finish, fail, cancelled}` | `cancelled()` 返回可 await 的取消信号 |
| `Events::{publish, subscribe}` | `subscribe(types, handler)`：断线重连、按序处理、处理成功后提交位置、失败退避重试；同一事件连续失败 10 次后记错误日志并跳过 |
| `Capabilities::call(cap, request)` | 解析（带短缓存）、签名、转发；目标不可用时返回类型化错误供降级 |
| `sdk::testkit` | `FakeHost`、`FakeStoraged`（内存实现，可断言收到的命令与事件）、独立进程拉起与 `kill -9` 工具 |

## 7. 上线顺序

host、sdk、storaged、gateway 四条车道同时按本文实现，各自用桩测试。合并后由真实 `mt-host` 拉起全部二进制做联验，联验不过不算完成。
