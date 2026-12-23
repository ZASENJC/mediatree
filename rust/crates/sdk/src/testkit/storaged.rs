use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{Path as UrlPath, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use storage_api::{
    BatchRequest, CmdRequest, CmdResponse, CommandName, Fence, LeaseAcquire, LeaseGrant,
    LeaseRelease, LeaseRenew,
};

use super::{serve, ServerTask};
use crate::headers::MODULE_HEADER;

/// storaged 替身收到的一条命令（不含 `lease.*`）。
#[derive(Debug, Clone, PartialEq)]
pub struct RecordedCommand {
    /// 命令名。
    pub name: String,
    /// 发送者，`<模块>@<代次>`。
    pub module: String,
    /// 租约范围。
    pub scope: Option<String>,
    /// 参数。
    pub args: Value,
    /// 所在批次的序号；单条命令为 `None`。
    pub batch: Option<u64>,
}

type Handler = Arc<dyn Fn(&Value) -> Result<Value, (u16, String)> + Send + Sync>;

struct Lease {
    fence: Fence,
    expires: Instant,
}

#[derive(Default)]
struct Inner {
    commands: Vec<RecordedCommand>,
    handlers: HashMap<String, Handler>,
    leases: HashMap<String, Lease>,
    next_fence: u64,
    batches: u64,
    down: bool,
    held: Vec<String>,
}

/// storaged 替身：记录命令，按预设回答，不真正写库。
///
/// 没有预设的已登记命令返回 `{}`；未登记的命令返回 `unknown_command`。租约按真实规则
/// 检查过期与 fence。
#[derive(Clone)]
pub struct FakeStoraged {
    inner: Arc<Mutex<Inner>>,
    socket: PathBuf,
    _server: Arc<ServerTask>,
}

impl std::fmt::Debug for FakeStoraged {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("FakeStoraged")
            .field("socket", &self.socket)
            .finish_non_exhaustive()
    }
}

type Shared = Arc<Mutex<Inner>>;
type Refusal = (u16, String, String);

impl FakeStoraged {
    pub(super) fn start(dir: &Path) -> Self {
        let socket = dir.join("storaged.sock");
        let inner = Shared::default();
        let router = Router::new()
            .route("/cmd/{name}", post(command))
            .route("/batch", post(batch))
            .layer(axum::middleware::from_fn_with_state(
                Arc::clone(&inner),
                refuse_when_down,
            ))
            .with_state(Arc::clone(&inner));
        Self {
            _server: Arc::new(serve(&socket, router)),
            inner,
            socket,
        }
    }

    pub(super) fn socket(&self) -> &Path {
        &self.socket
    }

    /// 收到的全部命令，按到达顺序，包括被拒绝的。
    #[must_use]
    pub fn commands(&self) -> Vec<RecordedCommand> {
        crate::lock(&self.inner).commands.clone()
    }

    /// 名为 `name` 的命令的参数。
    #[must_use]
    pub fn args_of(&self, name: &str) -> Vec<Value> {
        self.commands()
            .into_iter()
            .filter(|command| command.name == name)
            .map(|command| command.args)
            .collect()
    }

    /// 预设 `name` 的 `result`，对之后的每次调用生效。
    pub fn respond(&self, name: &str, result: Value) {
        self.on(name, move |_| Ok(result.clone()));
    }

    /// 让 `name` 失败，例如 `reject(…, 404, "not_found")`。
    pub fn reject(&self, name: &str, status: u16, code: &str) {
        let code = code.to_owned();
        self.on(name, move |_| Err((status, code.clone())));
    }

    /// 用函数决定 `name` 的结果：`Ok(result)` 或 `Err((状态码, 错误码))`。
    pub fn on(
        &self,
        name: &str,
        handler: impl Fn(&Value) -> Result<Value, (u16, String)> + Send + Sync + 'static,
    ) {
        crate::lock(&self.inner)
            .handlers
            .insert(name.to_owned(), Arc::new(handler));
    }

    /// `true` 时所有请求都返回 503。
    pub fn set_down(&self, down: bool) {
        crate::lock(&self.inner).down = down;
    }

    /// 让所有在世的租约立即过期。
    pub fn expire_leases(&self) {
        crate::lock(&self.inner).leases.clear();
    }

    /// 模拟另一个写者占用 `scope`：之后的 `lease.acquire` 返回 409 `lease_held`。
    pub fn hold_lease(&self, scope: &str) {
        crate::lock(&self.inner).held.push(scope.to_owned());
    }

    /// 结束 [`FakeStoraged::hold_lease`] 的占用。
    pub fn release_held(&self, scope: &str) {
        crate::lock(&self.inner).held.retain(|held| held != scope);
    }

    /// 当前有人持有的租约范围。
    #[must_use]
    pub fn active_leases(&self) -> Vec<String> {
        let now = Instant::now();
        let inner = crate::lock(&self.inner);
        let active = inner.leases.iter().filter(|(_, lease)| lease.expires > now);
        active.map(|(scope, _)| scope.clone()).collect()
    }
}

async fn refuse_when_down(State(inner): State<Shared>, request: Request, next: Next) -> Response {
    if crate::lock(&inner).down {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    next.run(request).await
}

async fn command(
    State(inner): State<Shared>,
    UrlPath(name): UrlPath<String>,
    headers: HeaderMap,
    Json(request): Json<CmdRequest>,
) -> Response {
    let mut inner = crate::lock(&inner);
    match inner.run(&name, &sender(&headers), &request, None) {
        Ok(response) => Json(response).into_response(),
        Err(refusal) => refuse(refusal),
    }
}

async fn batch(
    State(inner): State<Shared>,
    headers: HeaderMap,
    Json(request): Json<BatchRequest>,
) -> Response {
    let mut inner = crate::lock(&inner);
    inner.batches += 1;
    let batch = Some(inner.batches);
    let sender = sender(&headers);
    let responses: Result<Vec<CmdResponse>, Refusal> = request
        .entries
        .iter()
        .map(|entry| inner.run(&entry.name, &sender, &entry.as_request(), batch))
        .collect();
    match responses {
        Ok(responses) => Json(json!({ "responses": responses })).into_response(),
        Err(refusal) => refuse(refusal),
    }
}

fn sender(headers: &HeaderMap) -> String {
    let value = headers.get(MODULE_HEADER);
    let value = value.and_then(|value| value.to_str().ok());
    value.unwrap_or_default().to_owned()
}

fn refuse((status, code, message): Refusal) -> Response {
    let status = StatusCode::from_u16(status).expect("a valid status code");
    (status, Json(json!({ "code": code, "message": message }))).into_response()
}

fn refusal(status: u16, code: &str, message: impl Into<String>) -> Refusal {
    (status, code.to_owned(), message.into())
}

impl Inner {
    fn run(
        &mut self,
        name: &str,
        sender: &str,
        request: &CmdRequest,
        batch: Option<u64>,
    ) -> Result<CmdResponse, Refusal> {
        let handler = self.handlers.get(name).cloned();
        let preset = |handler: Handler| {
            handler(&request.args)
                .map_err(|(status, code)| refusal(status, &code, "preset by the test"))
        };
        if name.starts_with("lease.") {
            // 预设只能让租约命令失败，成功仍由桩自己记账。
            handler.map(preset).transpose()?;
            return self.lease(name, &request.args);
        }
        self.commands.push(RecordedCommand {
            name: name.to_owned(),
            module: sender.to_owned(),
            scope: request.scope.clone(),
            args: request.args.clone(),
            batch,
        });
        match CommandName::parse(name) {
            Ok(command) => self.check(command, sender, request)?,
            // 还没登记的命令也可以先用预设测试。
            Err(_) if handler.is_some() => {}
            Err(error) => return Err(refusal(400, "unknown_command", error.message)),
        }
        let result = match handler {
            Some(handler) => preset(handler)?,
            None => json!({}),
        };
        Ok(response(name, result, request.fence))
    }

    /// 与真实的 storaged 一样，拒绝别的模块的命令，以及少带或多带的租约。
    fn check(
        &self,
        command: CommandName,
        sender: &str,
        request: &CmdRequest,
    ) -> Result<(), Refusal> {
        let name = command.as_str();
        // `<module>@<generation>`
        if sender.split('@').next() != Some(command.owner()) {
            let message = format!("`{sender}` may not run `{name}`");
            return Err(refusal(403, "owner_mismatch", message));
        }
        if let Err(error) = request.validate_lease(command) {
            return Err(refusal(400, error.code.as_str(), error.message));
        }
        match (&request.scope, request.fence) {
            (Some(scope), Some(fence)) => self.live_lease(scope, fence).map(drop),
            _ => Ok(()),
        }
    }

    fn live_lease(&self, scope: &str, fence: Fence) -> Result<&Lease, Refusal> {
        match self.leases.get(scope) {
            Some(lease) if lease.fence != fence => Err(refusal(409, "stale_fence", "taken over")),
            Some(lease) if lease.expires > Instant::now() => Ok(lease),
            _ => Err(refusal(409, "lease_expired", "the lease has expired")),
        }
    }

    fn lease(&mut self, name: &str, args: &Value) -> Result<CmdResponse, Refusal> {
        match name {
            "lease.acquire" => {
                let request: LeaseAcquire = decode(args)?;
                if self.held.contains(&request.scope) {
                    return Err(refusal(409, "lease_held", "held by another writer"));
                }
                self.next_fence += 1;
                let fence = Fence::new(self.next_fence);
                let ttl = Duration::from_millis(request.ttl_ms);
                let lease = Lease {
                    fence,
                    expires: Instant::now() + ttl,
                };
                let took_over = self.leases.insert(request.scope.clone(), lease).is_some();
                let grant = LeaseGrant {
                    scope: request.scope,
                    fence,
                    expires_at_ms: crate::ids::now_ms() + request.ttl_ms,
                    took_over,
                };
                Ok(response(name, json!(grant), Some(fence)))
            }
            "lease.renew" => {
                let request: LeaseRenew = decode(args)?;
                self.live_lease(&request.scope, request.fence)?;
                let lease = Lease {
                    fence: request.fence,
                    expires: Instant::now() + Duration::from_millis(request.ttl_ms),
                };
                self.leases.insert(request.scope, lease);
                Ok(response(name, json!({}), Some(request.fence)))
            }
            "lease.release" => {
                let request: LeaseRelease = decode(args)?;
                self.live_lease(&request.scope, request.fence)?;
                self.leases.remove(&request.scope);
                Ok(response(name, json!({}), None))
            }
            other => Err(refusal(400, "unknown_command", other)),
        }
    }
}

fn response(name: &str, result: Value, fence: Option<Fence>) -> CmdResponse {
    CmdResponse {
        name: name.to_owned(),
        result,
        rows: None,
        fence,
    }
}

fn decode<T: DeserializeOwned>(args: &Value) -> Result<T, Refusal> {
    T::deserialize(args).map_err(|error| refusal(400, "invalid_arguments", error.to_string()))
}
