# 怎样写一个模块

下面的代码是 `examples/labels/`，测试是 `tests/labels.rs`；`tests/readme.rs` 保证本页与它们逐字相同。
真实模块放在 `modules/<id>/`：`src/main.rs` 只有入口，其余在 `src/lib.rs` 及子模块，二进制名为 `mod-<id>`，
`Cargo.toml` 依赖 `sdk`、`mt-store`、`axum`、`serde_json`、`tokio`、`tracing`，`[dev-dependencies]` 加
`sdk = { workspace = true, features = ["testkit"] }`。

**入口**。`run_module` 负责环境变量、日志、运行时、监听、信号和排空，退出码 0 / 1 / 2 = 正常 / 失败 / 配置有误。

```rust
pub mod labels;

pub fn main() -> std::process::ExitCode {
    sdk::run_module(|platform| async move { labels::Labels::new(platform) })
}
```

**`module.json`**。`routes` 必须与 `contracts/routes.yaml` 一致；能读的表、能发的命令、能读的配置键都要写明。

```json
{
  "schema": 1,
  "id": "labels",
  "kind": "native-module",
  "version": "0.0.1",
  "platform": ["linux-amd64", "linux-arm64"],
  "entry": "bin/mod-labels",
  "protocol": { "ipc": "http1-uds@1", "contracts": ">=1.0.0, <2.0.0", "sdk": "1" },
  "provides": ["labels.read@1"],
  "requires": [{ "cap": "storage.write@1" }, { "cap": "events@1" }],
  "routes": [
    { "id": "labels.categories", "method": "GET", "path": "/api/labels/categories", "auth": "app", "timeout_ms": 120000, "stream": false },
    { "id": "labels.add", "method": "POST", "path": "/api/labels/movies/{movie_id}", "auth": "app", "timeout_ms": 120000, "stream": false }
  ],
  "events": { "publish": [], "subscribe": ["scan.completed"] },
  "storage": { "read": { "categories": ["*"] }, "commands": ["labels.*"] },
  "permissions": { "fs": [], "net": [], "exec": [] },
  "config_keys": [],
  "state_version": 1,
  "resources": { "rss_soft_mb": 64 },
  "health": { "ready_timeout_ms": 10000 },
  "drain": { "mode": "requests", "timeout_ms": 30000 },
  "hot_swap": "allowed",
  "files": []
}
```

**模块本体**。`start` 在读到配置之后、报告就绪之前调用一次。

```rust
// 每个模块只能执行自己的命令，命令登记在 `storage-api` 的 `CommandName` 里。
const ADD_TAG: &str = "labels.add_tag";

pub struct Labels {
    manifest: ModuleManifest,
    platform: Platform,
    database: Database,
}

impl Labels {
    pub fn new(platform: Platform) -> Result<Self, String> {
        let manifest = ModuleManifest::from_json(include_str!("module.json"))
            .map_err(|error| error.to_string())?;
        let database =
            Database::open(platform.context(), &manifest).map_err(|error| error.to_string())?;
        Ok(Self {
            manifest,
            platform,
            database,
        })
    }
}

impl Module for Labels {
    fn manifest(&self) -> &ModuleManifest {
        &self.manifest
    }

    fn routes(self: Arc<Self>) -> ModuleRoutes {
        Routes::new(&self.manifest, Arc::clone(&self))
            .add("labels.categories", categories)
            .add("labels.add", add)
            .finish()
    }

    fn start(self: Arc<Self>) {
        let module = Arc::clone(&self);
        self.platform
            .events()
            .subscribe(&[EventType::ScanCompleted], move |event| {
                let module = Arc::clone(&module);
                async move { module.scan_completed(event).await }
            });
        let module = Arc::clone(&self);
        self.platform
            .tasks()
            .adopt_interrupted("labels.refresh", move |task, before| {
                let done = before.checkpoint["done"].as_u64().unwrap_or(0);
                Arc::clone(&module).refresh(task, done)
            });
    }
}
```

**读路由**。查询用 `mt-store`，经 `Database::read` 在阻塞线程池里执行。

```rust
// 读路由
async fn categories(State(module): State<Arc<Labels>>) -> Result<Response, Failure> {
    let rows = module
        .database
        .read(|store| get_categories(store.connection()))
        .await?;
    let rows = rows.iter().map(|row| row.to_value()).collect();
    Ok(web::value(&Value::Array(rows)))
}
```

**写路由**。模块不写库，把命令发给 storaged。

```rust
// 写路由
async fn add(
    State(module): State<Arc<Labels>>,
    Path(movie_id): Path<String>,
    body: JsonObject,
) -> Result<Response, Failure> {
    let movie_id = path_int("movie_id", &movie_id)?;
    let tag = body.string("tag").unwrap_or_default();
    if tag.is_empty() {
        return Err(Failure::text(400, "tag required"));
    }
    let args = json!({ "movie_id": movie_id, "tag": tag });
    let storage = module.platform.storage();
    storage
        .command(ADD_TAG, args)
        .await?;
    Ok(web::json(&json!({ "ok": true })))
}
```

**事件与长任务**

```rust
impl Labels {
    // 事件处理：可能重复收到同一事件，所以要幂等；耗时工作转成任务
    async fn scan_completed(self: Arc<Self>, event: EventEnvelope) -> Result<(), sdk::ClientError> {
        let new = NewTask::new("labels.refresh", event.key, "scan");
        if let Started::Created(task) = self.platform.tasks().start(new).await? {
            tokio::spawn(self.refresh(task, 0));
        }
        Ok(())
    }

    // 长任务：每完成一段就存检查点，进程被杀后从那里继续
    async fn refresh(self: Arc<Self>, task: TaskHandle, done: u64) {
        task.run(|task| async move {
            for movie_id in done + 1..=TOTAL {
                let args = json!({ "movie_id": movie_id, "tag": "已扫描" });
                let storage = self.platform.storage();
                storage
                    .command(ADD_TAG, args)
                    .await?;
                task.progress(json!({ "current": movie_id, "total": TOTAL }));
                task.checkpoint(json!({ "done": movie_id })).await;
                tokio::time::sleep(STEP).await;
            }
            Ok::<_, StorageError>(json!({ "tagged": TOTAL }))
        })
        .await;
    }
}
```

**测试**。`TestWorld` 起内存版 host 和 storaged；`world.spawn(env!("CARGO_BIN_EXE_mod-<id>"), 1)` 拉起独立进程，
可以 `kill()` 后换代次再起。

```rust
#[tokio::test]
async fn a_scan_event_starts_one_task_that_can_be_cancelled() {
    let world = world().await;
    let _app = world.mount(|platform| Labels::new(platform).unwrap()).await;
    let seq = scan_completed(&world);
    eventually("the event is committed", || {
        world.host().committed(EventType::ScanCompleted) == seq
    })
    .await;

    let task = world.host().tasks().remove(0);
    assert_eq!(
        (task.kind.as_str(), task.scope.as_str()),
        ("labels.refresh", "library:/media/anime")
    );
    world.host().cancel_task(&task.id);
    eventually("the task stops", || {
        world.host().tasks()[0].state == TaskState::Cancelled
    })
    .await;
}
```

## 平台客户端

都从 `Platform` 取得，可克隆，共用连接。没有 host 时返回 `ClientError::NoHostSocket`。

| 句柄 | 要点 |
|---|---|
| `storage()` | `command`、`batch`；写同一媒体库的成批数据用 `with_lease(&Scope::library(root)?, wait, \|lease\| …)`，里面用 `lease.command` / `lease.batch`，租约丢失时闭包被丢弃。storaged 恢复备份或忙时命令没有执行，自动退避重试，最多 20 秒 |
| `tasks()` | 同一 `(kind, scope)` 只有一个未结束的任务；`TaskHandle::run` 处理完成、失败、取消和排空；`progress` 每秒最多上报一次；`list` 默认只查本模块，设置 `TaskQuery.owner` 可查其他模块的任务 |
| `events()` | `publish`；`subscribe` 至少送达一次，同一事件连续失败 10 次后跳过；同一类型只订阅一次 |
| `capabilities()` | `call("metadata.apply@1", request)`；先在清单 `requires` 里声明，`CapabilityError::Unavailable` 时降级 |
| `config()` | `snapshot()` 只含清单 `config_keys` 授权的键 |

给其他模块调用的接口用 `Routes::internal("/internal/<id>/…", method_router)` 登记，不写进清单，网关不会转发。

## 媒体库

- 接口收到 `media_root` 参数时用 `sdk::enabled_library(&platform, &database, &requested).await?`：空值 400、未知 404、
  停用 400，文字与 Python 相同；返回列表里的规范写法，之后的查询和命令都用它。
- `Libraries::discover(&platform).await` 给出当前全部的库；`canonical` 只做规范化，不看是否停用。
- 只要媒体根目录本身时用 `sdk::libraries::media_root(&platform)`，不要直接读 `MT_MEDIA_ROOT`：
  它只能是绝对路径，而部署用相对路径时，数据库里的库也是相对写法。

清单要有 `"config_keys": ["media_root"]`；`enabled_library` 还要 `storage.read` 里的 `library_settings`。

没有缓存，模块也不要自己加：查找 50 个库约 0.3 毫秒，而新挂载的目录不产生事件，缓存无从失效。

## JSON 用哪一个

- **HTTP 响应体**：`sdk::web::json`（任意 `Serialize`）或 `sdk::web::value`（`mt-store` 的值）。紧凑分隔符，浮点数按 Python `repr`。
  不要用 `axum::Json`，它的浮点写法不同。
- **数据库 JSON TEXT 列**：`mt_store::pyjson::py_json_dumps`，分隔符带空格，与 Python `json.dumps(ensure_ascii=False)` 相同。
- 不要用 `contracts::pyjson`，它的浮点写法只是近似。

错误返回 `Result<Response, Failure>`：`Failure::text(400, "…")` 对应 `HTTPException`；`Params`、`path_int`、`JsonObject`
给出与 FastAPI 相同的 422；平台客户端的错误可以直接 `?`，不可用是 503，其余记日志后是 500。

## 返回磁盘上的文件

`OpenFile::new(file)` 只接受已打开的文件：先用 `mt_fs::Root` 打开（请求里的路径用 `resolve_existing(…)?.open()`，
数据库里的媒体路径用 `open_library_file`），在 `web::blocking` 里进行。大小、`ETag` 与内容都取自这个句柄。

- `file.respond_cacheable(&headers, content_type, extra)` 对应 Starlette 的 `FileResponse`：`ETag` 算法相同，识别 `Range`
  （DIFF-001）与 `If-Range`，不处理 `If-None-Match`。`Cache-Control`、`Content-Disposition`、CORS 等放进 `extra`，
  没有就传 `HeaderMap::new()`；416 不带它们。
- `file.respond(file.requested_range(&headers), content_type)` 不带校验头，用于 `/api/stream`。
- `guess_type(path)` 按扩展名给出类型；HTML、SVG、脚本和不认识的都是 `application/octet-stream`。

每个下载只占一块内存（256 KiB），客户端收走后才读下一块，断开即停。文件中途变短时连接会中断。

## HEAD

清单里的 `GET` 路由同时接受 `HEAD`，鉴权级别相同，不用另外声明（DIFF-097）；确实声明了 `HEAD` 时以它那一行为准。
`HEAD` 运行同一个处理函数，SDK 只去掉响应体，`Content-Length` 等响应头不变；`OpenFile` 因此不读文件内容。

处理函数在返回响应之前就启动转码、生成快照之类工作的，要自己取 `Method`，遇到 `HEAD` 只给响应头，不启动。

## 约束

- 收到 SIGTERM 后 1.2 秒切断未完成的请求；host 在 2 秒后发 SIGKILL。长任务靠检查点续跑，不靠拖延退出。
- 有 `MT_HOST_SOCKET` 时，读到配置之前不会就绪。
- socket 目录必须是 0700 且属于运行用户，上级目录不能被其他用户写。
- `scan`、`metadata`、`backup`、`updater` 的 `drain.mode` 用 `tasks`，其余用 `requests`。
