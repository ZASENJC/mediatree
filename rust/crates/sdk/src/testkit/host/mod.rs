mod api;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use axum::extract::Request;
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::IntoResponse as _;
use axum::Router;
use contracts::events::{EventEnvelope, EventType};
use serde_json::{json, Map, Value};
use tokio::sync::watch;

use super::{serve, token_for, ServerTask};
use crate::headers::INTERNAL_TOKEN_HEADER;
use crate::platform::{Task, TaskState};
use crate::token::InternalToken;
use crate::ModuleManifest;

/// host 替身：配置、能力解析、任务和事件，全部在内存里，规则与 CCR-009 一致。
#[derive(Clone)]
pub struct FakeHost {
    shared: Arc<Shared>,
    dir: PathBuf,
    socket: PathBuf,
    _server: Arc<ServerTask>,
}

struct Shared {
    state: Mutex<HostState>,
    /// 有新事件或连接被切断时变化。
    changed: watch::Sender<u64>,
}

#[derive(Default)]
struct HostState {
    config: Map<String, Value>,
    revision: u64,
    tmdb_tokens: Vec<String>,
    down: bool,
    /// 每次断线加一，事件流发现变化就结束。
    connection_epoch: u64,
    current_generation: Option<u64>,
    declared: Option<Vec<String>>,
    providers: BTreeMap<String, Provider>,
    tasks: Vec<Task>,
    task_updates: Vec<(String, Value)>,
    events: Vec<EventEnvelope>,
    committed: BTreeMap<String, u64>,
}

struct Provider {
    module: String,
    generation: u64,
    socket: PathBuf,
    _server: ServerTask,
}

impl std::fmt::Debug for FakeHost {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("FakeHost")
            .field("socket", &self.socket)
            .finish_non_exhaustive()
    }
}

impl FakeHost {
    pub(super) fn start(dir: &Path) -> Self {
        let socket = dir.join("host.sock");
        let shared = Arc::new(Shared {
            state: Mutex::default(),
            changed: watch::channel(0).0,
        });
        Self {
            _server: Arc::new(serve(&socket, api::router(Arc::clone(&shared)))),
            shared,
            dir: dir.to_path_buf(),
            socket,
        }
    }

    pub(super) fn socket(&self) -> &Path {
        &self.socket
    }

    pub(super) fn declare(&self, manifest: &ModuleManifest) {
        let required = manifest.requires.iter().map(|need| need.cap.clone());
        self.state(|state| state.declared = Some(required.collect()));
    }

    fn state<T>(&self, read: impl FnOnce(&mut HostState) -> T) -> T {
        read(&mut crate::lock(&self.shared.state))
    }

    /// 设置一个配置项；已连接的模块会收到 `config.changed`。
    pub fn set_config(&self, key: &str, value: Value) {
        self.state(|state| {
            state.config.insert(key.to_owned(), value);
            state.revision += 1;
        });
        self.emit(EventType::ConfigChanged, "config", json!({ "keys": [key] }));
    }

    /// 模块通过 [`crate::Config::save_tmdb_token`] 写入过的令牌。
    #[must_use]
    pub fn saved_tmdb_tokens(&self) -> Vec<String> {
        self.state(|state| state.tmdb_tokens.clone())
    }

    /// `true` 时所有接口返回 503，已建立的事件流也会断开。
    pub fn set_down(&self, down: bool) {
        self.state(|state| state.down = down);
        self.drop_streams();
    }

    /// 切断所有事件流，模块应当自动重连。
    pub fn drop_streams(&self) {
        self.state(|state| state.connection_epoch += 1);
        self.shared.wake();
    }

    /// 模拟热替换：此后只承认第 `generation` 代，其余得到 403 `stale_generation`。
    pub fn set_current_generation(&self, generation: u64) {
        self.state(|state| state.current_generation = Some(generation));
    }

    /// 由 `router` 提供 `capability`。重复调用相当于目标模块换代，旧进程随即消失。
    ///
    /// `router` 收到的请求已核对过内部令牌；`X-MT-Module` 是调用方身份。
    pub fn provide(&self, capability: &str, router: Router) {
        let module = capability.split('.').next().unwrap_or(capability);
        self.state(|state| {
            let previous = state.providers.remove(capability);
            let generation = previous.map_or(1, |provider| provider.generation + 1);
            let socket = self.dir.join(format!("{module}-{generation}.cap.sock"));
            let token = token_for(module, generation);
            let router = router.layer(axum::middleware::from_fn(move |request, next| {
                check_token(token.clone(), request, next)
            }));
            let provider = Provider {
                module: module.to_owned(),
                generation,
                _server: serve(&socket, router),
                socket,
            };
            state.providers.insert(capability.to_owned(), provider);
        });
    }

    /// 停掉 `capability` 的提供者。
    pub fn withdraw(&self, capability: &str) {
        self.state(|state| state.providers.remove(capability));
    }

    /// 以其他模块的名义发布事件，返回序号。
    pub fn emit(&self, kind: EventType, key: &str, data: Value) -> u64 {
        let Value::Object(data) = data else {
            panic!("event data must be a JSON object");
        };
        let id = crate::ids::ulid();
        let event = EventEnvelope::new(id, kind, "host@1", crate::ids::timestamp(), key, data);
        self.shared.append(event)
    }

    /// 被测模块发布过的事件。
    #[must_use]
    pub fn published(&self) -> Vec<EventEnvelope> {
        self.state(|state| {
            let events = state.events.iter();
            let own = events.filter(|event| event.source != "host@1");
            own.cloned().collect()
        })
    }

    /// 被测模块对 `kind` 提交到的序号，从未提交过是 0。
    #[must_use]
    pub fn committed(&self, kind: EventType) -> u64 {
        self.state(|state| state.committed.get(kind.as_str()).copied().unwrap_or(0))
    }

    /// 全部任务，按创建顺序。
    #[must_use]
    pub fn tasks(&self) -> Vec<Task> {
        self.state(|state| state.tasks.clone())
    }

    /// 放入另一个模块的任务，`task` 至少要有 `owner`、`kind`、`scope` 和 `state`。
    pub fn add_task(&self, mut task: Value) -> Task {
        task["id"] = json!(crate::ids::ulid());
        task["created_at"] = json!(crate::ids::timestamp());
        let task: Task = serde_json::from_value(task).expect("a complete task");
        self.state(|state| state.tasks.push(task.clone()));
        task
    }

    /// 任务 `id` 收到的 PATCH 请求体，按顺序。
    #[must_use]
    pub fn task_updates(&self, id: &str) -> Vec<Value> {
        self.state(|state| {
            let updates = state.task_updates.iter().filter(|(task, _)| task == id);
            updates.map(|(_, patch)| patch.clone()).collect()
        })
    }

    /// 模拟用户取消任务。
    pub fn cancel_task(&self, id: &str) {
        self.state(|state| {
            let task = state.tasks.iter_mut().find(|task| task.id == id);
            api::request_cancel(task.expect("the task exists"));
        });
    }

    /// 模拟执行任务的进程退出：未结束的任务变为 `interrupted`。
    pub fn interrupt_tasks(&self) {
        self.state(|state| {
            for task in &mut state.tasks {
                if matches!(task.state, TaskState::Running | TaskState::Cancelling) {
                    task.state = TaskState::Interrupted;
                }
            }
        });
    }
}

impl Shared {
    fn append(&self, event: EventEnvelope) -> u64 {
        let seq = {
            let mut state = crate::lock(&self.state);
            state.events.push(event);
            state.events.len() as u64
        };
        self.wake();
        seq
    }

    fn wake(&self) {
        self.changed.send_modify(|count| *count += 1);
    }
}

async fn check_token(
    token: InternalToken,
    request: Request,
    next: Next,
) -> axum::response::Response {
    let supplied = request.headers().get(INTERNAL_TOKEN_HEADER);
    let supplied = supplied.and_then(|value| value.to_str().ok());
    if supplied.is_some_and(|supplied| token.matches(supplied)) {
        next.run(request).await
    } else {
        StatusCode::UNAUTHORIZED.into_response()
    }
}
