//! Launching, probing and retiring module generations (`04 §2` steps 3, 4, 6, 7).
//!
//! # Why this is generic over a [`Launcher`]
//!
//! Step 3 is "host 以新代次 `gen+1` 启动新进程（旧代次继续服务）", and the only way to
//! test that honestly is to run *two* generations at once and then take one away. A
//! test that spawns real binaries has to ship a mock module binary and gets a flaky
//! 2-second window on every CI machine. So the effects are behind two traits:
//!
//! * [`Launcher`] turns a [`SpawnPlan`] into a [`ChildProcess`];
//! * [`ChildProcess`] is the four things the state machine asks a generation: its pid,
//!   whether it exited, "stop gracefully", "stop now".
//!
//! [`ProcessLauncher`] is the production implementation: `tokio::process` with its own
//! process group (so `SIGTERM` reaches a module's own children, exactly like
//! [`crate::supervisor`]) and the `03 §3.1` environment. The test implementation lives
//! in `tests/hot_swap.rs` and serves a real axum app on the real socket path, which is
//! what makes the end-to-end tests exercise the real probe and drain code.
//!
//! # The internal calls
//!
//! [`probe_ready`] and [`post_drain`] speak HTTP/1.1 over the module's UDS by hand for
//! the same reason `mt-ipc` does: three fixed endpoints do not justify a client stack,
//! and the async version has to live in the host's runtime rather than block a worker
//! thread for `ready_timeout_ms` at a time. Every call sends `X-MT-Internal-Token`
//! (`03 §3.2`) and refuses to follow a redirect, because a module that answers `302` to
//! `/internal/ready` is broken, not running.

use std::path::PathBuf;
use std::pin::Pin;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;

/// The largest `/internal/*` response body the host will buffer.
///
/// `/internal/drain` returns `{"inflight": n, "tasks": [...]}`; a module that lists
/// ten thousand tasks is still under this, and anything above it is a module bug the
/// host should report rather than grow its heap for.
pub const MAX_INTERNAL_BODY: usize = 1024 * 1024;

/// How long one `/internal/*` call may take before it counts as a failure.
pub const INTERNAL_CALL_TIMEOUT: Duration = Duration::from_secs(5);

/// How often `/internal/ready` is re-probed while waiting for a new generation.
///
/// `04 §1` gives `health.ready_timeout_ms` as the *budget*; this is the polling step
/// inside it. 50 ms keeps a warm module's activation snappy without busy-waiting.
pub const READY_POLL_INTERVAL: Duration = Duration::from_millis(50);

/// How often `/internal/drain` is re-polled while waiting for in-flight work.
pub const DRAIN_POLL_INTERVAL: Duration = Duration::from_millis(25);

/// Everything a child needs to become a module generation (`03 §3.1`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnPlan {
    /// Module id (`MT_MODULE_ID`).
    pub module: String,
    /// Generation this process serves (`MT_GEN`).
    pub generation: u64,
    /// The executable, already resolved inside the staged module directory.
    pub program: PathBuf,
    /// Arguments. Empty in production; a test uses it to run `sh -c …`.
    pub args: Vec<String>,
    /// UDS path the process must bind (`MT_SOCKET`).
    pub socket: PathBuf,
    /// The environment of `03 §3.1`, already rendered.
    pub env: Vec<(String, String)>,
    /// Working directory: the staged module directory, so `entry`'s relative paths
    /// (a bundled asset, a plugin directory) resolve without the module guessing.
    pub cwd: Option<PathBuf>,
}

/// The future one [`Launcher::launch`] produces.
///
/// A named alias rather than an inline `Pin<Box<dyn Future …>>`: the trait has four
/// implementations (production, the integration test's stand-in, and two in this file's own
/// tests), and writing the type once is what keeps them from drifting apart.
pub type LaunchFuture<'a> = Pin<
    Box<dyn std::future::Future<Output = Result<Box<dyn ChildProcess>, LaunchError>> + Send + 'a>,
>;

/// The future [`ChildProcess::wait`] produces.
pub type WaitFuture<'a> = Pin<Box<dyn std::future::Future<Output = Option<i32>> + Send + 'a>>;

/// The future [`ChildProcess::terminate`] produces.
pub type TerminateFuture<'a> = Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>>;

/// A launched generation.
///
/// The four operations are deliberately the smallest set the state machine needs;
/// anything richer (`signal`, `stdio`) belongs to the supervisor, which owns the
/// long-running half of a module's life.
pub trait ChildProcess: Send {
    /// The OS pid, when the implementation has one.
    fn pid(&self) -> Option<u32>;
    /// Has it exited? `None` means it is still running.
    ///
    /// Synchronous on purpose: the engine asks this on every drain poll (every 25 ms), and
    /// a `wait` future that is polled once and dropped would have to be rebuilt on each
    /// iteration. `tokio::process::Child::try_wait` is exactly this.
    fn try_exit(&mut self) -> Option<Option<i32>>;
    /// Resolves when the process exits, with its exit code (`None` for a signal).
    fn wait(&mut self) -> WaitFuture<'_>;
    /// `SIGTERM` to the process group, then `SIGKILL` after
    /// [`crate::lifecycle::DRAIN_KILL_GRACE`] (`04 §1`).
    fn terminate(&mut self) -> TerminateFuture<'_>;
}

/// Creates generations.
pub trait Launcher: Send + Sync {
    /// Launches one generation.
    ///
    /// `Fn`-style (`&self`) rather than `&mut self` so the engine can be an `Arc`
    /// field on the host's state without an exclusive borrow for the whole swap.
    fn launch<'a>(&'a self, plan: &'a SpawnPlan) -> LaunchFuture<'a>;
}

/// Why a generation could not be launched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchError {
    /// Module id.
    pub module: String,
    /// Generation attempted.
    pub generation: u64,
    /// What went wrong.
    pub detail: String,
}

impl std::fmt::Display for LaunchError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "无法启动 {} 的第 {} 代次：{}",
            self.module, self.generation, self.detail
        )
    }
}

impl std::error::Error for LaunchError {}

/// Why an `/internal/*` call failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InternalCallError {
    /// `connect()` failed: nothing is listening on that socket (yet).
    Connect(String),
    /// The call did not finish inside its deadline.
    Timeout,
    /// The peer accepted the connection and then misbehaved.
    Malformed(String),
    /// An I/O error mid-request.
    Io(String),
}

impl std::fmt::Display for InternalCallError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            InternalCallError::Connect(detail) => write!(formatter, "连接失败：{detail}"),
            InternalCallError::Timeout => formatter.write_str("调用超时"),
            InternalCallError::Malformed(detail) => write!(formatter, "响应无法解析：{detail}"),
            InternalCallError::Io(detail) => write!(formatter, "读写出错：{detail}"),
        }
    }
}

impl std::error::Error for InternalCallError {}

/// One `/internal/*` response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InternalResponse {
    /// Status code.
    pub status: u16,
    /// Body bytes.
    pub body: Vec<u8>,
}

impl InternalResponse {
    /// Is the status 2xx?
    #[must_use]
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }

    /// The body as UTF-8, lossily.
    #[must_use]
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).to_string()
    }

    /// The body parsed as JSON, when it is one.
    #[must_use]
    pub fn json(&self) -> Option<serde_json::Value> {
        serde_json::from_slice(&self.body).ok()
    }
}

/// One HTTP/1.1 request over a module's UDS.
///
/// `Connection: close` and read-to-EOF, matching `mt-ipc`'s client: an internal call
/// is one request, and keep-alive would need half-close detection to avoid hanging on
/// the next call.
///
/// # Errors
///
/// [`InternalCallError`] when the socket cannot be reached, the call times out, or the
/// response is not HTTP/1.x with a numeric status. A `500` is **not** an error here:
/// the caller decides what a status means (`/internal/ready` uses 503 as its
/// "not ready yet").
pub async fn internal_call(
    socket: &std::path::Path,
    method: &str,
    path: &str,
    module: Option<&str>,
    token: &str,
    body: Option<&str>,
    timeout: Duration,
) -> Result<InternalResponse, InternalCallError> {
    let work = async {
        let mut stream = UnixStream::connect(socket)
            .await
            .map_err(|error| InternalCallError::Connect(error.to_string()))?;
        let body = body.unwrap_or("");
        let mut head = format!("{method} {path} HTTP/1.1\r\n");
        head.push_str("Host: mediatree\r\n");
        if let Some(module) = module {
            head.push_str(&format!("X-MT-Module: {module}\r\n"));
        }
        head.push_str(&format!("X-MT-Internal-Token: {token}\r\n"));
        head.push_str("X-MT-Auth: app\r\n");
        if !body.is_empty() {
            head.push_str("Content-Type: application/json\r\n");
        }
        head.push_str(&format!("Content-Length: {}\r\n", body.len()));
        head.push_str("Connection: close\r\n\r\n");
        stream
            .write_all(head.as_bytes())
            .await
            .map_err(|error| InternalCallError::Io(error.to_string()))?;
        if !body.is_empty() {
            stream
                .write_all(body.as_bytes())
                .await
                .map_err(|error| InternalCallError::Io(error.to_string()))?;
        }
        stream
            .flush()
            .await
            .map_err(|error| InternalCallError::Io(error.to_string()))?;

        let mut buffer = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            let read = stream
                .read(&mut chunk)
                .await
                .map_err(|error| InternalCallError::Io(error.to_string()))?;
            if read == 0 {
                break;
            }
            buffer.extend_from_slice(&chunk[..read]);
            if buffer.len() > MAX_INTERNAL_BODY {
                return Err(InternalCallError::Malformed(format!(
                    "响应超过 {MAX_INTERNAL_BODY} 字节"
                )));
            }
        }
        parse_response(&buffer)
    };
    match tokio::time::timeout(timeout, work).await {
        Ok(result) => result,
        Err(_) => Err(InternalCallError::Timeout),
    }
}

/// Split one HTTP response into a status and a body.
///
/// Framing: `content-length` when present, otherwise "everything after the head",
/// which is correct because the client always sends `Connection: close`.
fn parse_response(bytes: &[u8]) -> Result<InternalResponse, InternalCallError> {
    let head_end = bytes
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .ok_or_else(|| InternalCallError::Malformed("没有找到响应头结束标记".to_string()))?;
    let head = std::str::from_utf8(&bytes[..head_end])
        .map_err(|error| InternalCallError::Malformed(error.to_string()))?;
    let mut lines = head.split("\r\n");
    let status_line = lines
        .next()
        .ok_or_else(|| InternalCallError::Malformed("空的状态行".to_string()))?;
    let mut parts = status_line.split(' ');
    let version = parts.next().unwrap_or_default();
    if !version.starts_with("HTTP/1.") {
        return Err(InternalCallError::Malformed(format!(
            "不支持的响应版本 {version:?}"
        )));
    }
    let status: u16 = parts
        .next()
        .ok_or_else(|| InternalCallError::Malformed("缺少状态码".to_string()))?
        .parse()
        .map_err(|_| InternalCallError::Malformed("状态码不是数字".to_string()))?;
    let mut content_length: Option<usize> = None;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("content-length") {
                content_length = value.trim().parse().ok();
            }
        }
    }
    let rest = &bytes[head_end + 4..];
    let body = match content_length {
        Some(length) if length <= rest.len() => rest[..length].to_vec(),
        Some(_) => {
            return Err(InternalCallError::Malformed(
                "响应体短于 Content-Length".to_string(),
            ))
        }
        None => rest.to_vec(),
    };
    Ok(InternalResponse { status, body })
}

/// `GET /internal/ready` — `03 §3.3`.
///
/// # Errors
///
/// [`InternalCallError`] when the socket is unreachable or the response is malformed.
/// A module that answers `503` is `Ok` with `status == 503`: "not ready yet" is the
/// ordinary case during step 4, not a transport failure.
pub async fn probe_ready(
    socket: &std::path::Path,
    token: &str,
) -> Result<InternalResponse, InternalCallError> {
    internal_call(
        socket,
        "GET",
        "/internal/ready",
        None,
        token,
        None,
        INTERNAL_CALL_TIMEOUT,
    )
    .await
}

/// `POST /internal/drain` — `03 §3.3`, `04 §2` step 6.
///
/// # Errors
///
/// As [`probe_ready`].
pub async fn post_drain(
    socket: &std::path::Path,
    token: &str,
) -> Result<InternalResponse, InternalCallError> {
    internal_call(
        socket,
        "POST",
        "/internal/drain",
        None,
        token,
        Some("{}"),
        INTERNAL_CALL_TIMEOUT,
    )
    .await
}

/// `GET /internal/state` — the checkpoint handover of `03 §3.3` / `04 §2` step 6.
///
/// # Errors
///
/// As [`probe_ready`].
pub async fn read_state(
    socket: &std::path::Path,
    token: &str,
) -> Result<InternalResponse, InternalCallError> {
    internal_call(
        socket,
        "GET",
        "/internal/state",
        None,
        token,
        None,
        INTERNAL_CALL_TIMEOUT,
    )
    .await
}

/// What `POST /internal/drain` reported.
///
/// `tasks` is the list `03 §3.3` makes the module publish; the host only counts them
/// and looks at `state`, because the task registry is C6's and the checkpoint format
/// belongs to the module (`state_version`-guarded).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DrainReport {
    /// Requests still being served.
    pub inflight: u64,
    /// Tasks the module still owns.
    pub tasks: Vec<DrainTask>,
}

/// One entry of `/internal/drain`'s `tasks` array (`03 §6`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DrainTask {
    /// Task id.
    pub id: String,
    /// `scan` / `scrape` / `backup` / `restore` / `update` / `plugin-install`.
    pub kind: String,
    /// `queued` / `running` / `cancelling` / `cancelled` / `done` / `failed` /
    /// `interrupted`.
    pub state: String,
    /// Whether the module reported a checkpoint, which is what makes handover safe.
    pub checkpointed: bool,
}

impl DrainTask {
    /// Whether this task has reached a point the next generation can resume from.
    ///
    /// `04 §2` step 6: `mode=tasks` means "旧代次在下一个检查点保存进度，释放租约，
    /// 任务状态改为 interrupted". So a task still `running` without a checkpoint is the
    /// one thing the host must keep waiting for.
    #[must_use]
    pub fn is_handed_over(&self) -> bool {
        self.checkpointed
            || matches!(
                self.state.as_str(),
                "interrupted" | "cancelled" | "done" | "failed"
            )
    }
}

impl DrainReport {
    /// Parses `{"inflight": n, "tasks": [...]}`.
    ///
    /// A body that is not the contract shape is an error rather than "assume drained":
    /// assuming zero would let the host kill a generation mid-write.
    ///
    /// # Errors
    ///
    /// [`InternalCallError::Malformed`] when the body is not the contract object.
    pub fn parse(response: &InternalResponse) -> Result<Self, InternalCallError> {
        let value = response.json().ok_or_else(|| {
            InternalCallError::Malformed("/internal/drain 的响应不是 JSON".to_string())
        })?;
        let inflight = value
            .get("inflight")
            .and_then(serde_json::Value::as_u64)
            .ok_or_else(|| {
                InternalCallError::Malformed("/internal/drain 缺少 inflight".to_string())
            })?;
        let mut tasks = Vec::new();
        if let Some(list) = value.get("tasks").and_then(serde_json::Value::as_array) {
            for entry in list {
                tasks.push(DrainTask {
                    id: entry
                        .get("id")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    kind: entry
                        .get("kind")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    state: entry
                        .get("state")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    checkpointed: entry
                        .get("checkpoint")
                        .is_some_and(|value| !value.is_null()),
                });
            }
        }
        Ok(Self { inflight, tasks })
    }

    /// Whether the generation has nothing left to finish.
    #[must_use]
    pub fn is_idle(&self) -> bool {
        self.inflight == 0 && self.tasks.iter().all(DrainTask::is_handed_over)
    }

    /// The tasks that still need a checkpoint (`04 §2` step 6's handover decision).
    #[must_use]
    pub fn pending_tasks(&self) -> Vec<&DrainTask> {
        self.tasks
            .iter()
            .filter(|task| !task.is_handed_over())
            .collect()
    }
}

/// The production [`Launcher`]: `tokio::process` in its own process group.
#[derive(Debug, Clone, Copy, Default)]
pub struct ProcessLauncher;

impl Launcher for ProcessLauncher {
    fn launch<'a>(
        &'a self,
        plan: &'a SpawnPlan,
    ) -> Pin<
        Box<
            dyn std::future::Future<Output = Result<Box<dyn ChildProcess>, LaunchError>>
                + Send
                + 'a,
        >,
    > {
        Box::pin(async move {
            let mut command = tokio::process::Command::new(&plan.program);
            command
                .args(&plan.args)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                // The engine owns termination explicitly (`04 §1`'s SIGTERM → 2 s →
                // SIGKILL), so a dropped handle must not kill a generation that is
                // still serving.
                .kill_on_drop(false);
            if let Some(cwd) = &plan.cwd {
                command.current_dir(cwd);
            }
            for (key, value) in &plan.env {
                command.env(key, value);
            }
            #[cfg(unix)]
            {
                // The same `setpgid(0, 0)` the supervisor performs, so the group signal
                // reaches a module's own children.
                command.process_group(0);
            }
            let child = command.spawn().map_err(|error| LaunchError {
                module: plan.module.clone(),
                generation: plan.generation,
                detail: error.to_string(),
            })?;
            let group = child_group(&child);
            Ok(Box::new(ProcessChild { child, group }) as Box<dyn ChildProcess>)
        })
    }
}

/// A real child process.
struct ProcessChild {
    child: tokio::process::Child,
    /// The process group to signal: the child is its own group leader, so this is its
    /// pid.
    group: Option<u32>,
}

impl std::fmt::Debug for ProcessChild {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ProcessChild")
            .field("group", &self.group)
            .finish()
    }
}

fn child_group(child: &tokio::process::Child) -> Option<u32> {
    child.id()
}

impl ChildProcess for ProcessChild {
    fn pid(&self) -> Option<u32> {
        self.child.id()
    }

    fn try_exit(&mut self) -> Option<Option<i32>> {
        match self.child.try_wait() {
            Ok(Some(status)) => {
                self.group = None;
                Some(status.code())
            }
            Ok(None) => None,
            // A reaped-but-unreadable status means it is gone; report an exit.
            Err(_) => {
                self.group = None;
                Some(None)
            }
        }
    }

    fn wait(&mut self) -> WaitFuture<'_> {
        Box::pin(async move {
            let status = self.child.wait().await.ok()?;
            self.group = None;
            status.code()
        })
    }

    fn terminate(&mut self) -> TerminateFuture<'_> {
        Box::pin(async move {
            signal_group(self.group, Signal::Term);
            match tokio::time::timeout(crate::lifecycle::DRAIN_KILL_GRACE, self.child.wait()).await
            {
                Ok(Ok(_)) => {}
                _ => {
                    signal_group(self.group, Signal::Kill);
                    let _ = self.child.wait().await;
                }
            }
            self.group = None;
        })
    }
}

/// The two signals the engine sends, mirroring [`crate::supervisor`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Signal {
    Term,
    Kill,
}

/// `kill(-group, sig)` through `rustix`, which is safe Rust (red line 6 holds).
fn signal_group(group: Option<u32>, signal: Signal) {
    #[cfg(unix)]
    {
        use rustix::process::{kill_process_group, Pid, Signal as RxSignal};
        let Some(group) = group else {
            return;
        };
        let Ok(raw) = i32::try_from(group) else {
            return;
        };
        let Some(pid) = Pid::from_raw(raw) else {
            return;
        };
        let sig = match signal {
            Signal::Term => RxSignal::TERM,
            Signal::Kill => RxSignal::KILL,
        };
        let _ = kill_process_group(pid, sig);
    }
    #[cfg(not(unix))]
    {
        let _ = (group, signal);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn response(status: u16, body: &str) -> InternalResponse {
        InternalResponse {
            status,
            body: body.as_bytes().to_vec(),
        }
    }

    #[test]
    fn a_response_with_a_content_length_is_sliced_exactly() {
        let parsed = parse_response(
            b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nhiEXTRA",
        )
        .expect("parsed");
        assert_eq!(parsed.status, 200);
        assert_eq!(parsed.text(), "hi");
    }

    #[test]
    fn a_response_without_a_content_length_is_read_to_eof() {
        let parsed = parse_response(b"HTTP/1.1 503 Busy\r\n\r\n{}").expect("parsed");
        assert_eq!(parsed.status, 503);
        assert_eq!(parsed.text(), "{}");
    }

    #[test]
    fn malformed_responses_are_refused_rather_than_guessed() {
        assert!(parse_response(b"not http\r\n\r\n").is_err());
        assert!(
            parse_response(b"HTTP/1.1 200 OK\r\n").is_err(),
            "no head end"
        );
        assert!(
            parse_response(b"HTTP/1.1 200 OK\r\ncontent-length: 9\r\n\r\nab").is_err(),
            "truncated body"
        );
    }

    #[test]
    fn the_drain_report_only_reports_idle_when_every_task_is_handed_over() {
        let report = DrainReport::parse(&response(
            200,
            r#"{"inflight":0,"tasks":[{"id":"01J","kind":"scan","state":"running","checkpoint":{"cursor":9}}]}"#,
        ))
        .expect("parsed");
        assert_eq!(report.inflight, 0);
        assert!(report.is_idle(), "a checkpointed task is handed over");

        let report = DrainReport::parse(&response(
            200,
            r#"{"inflight":0,"tasks":[{"id":"01J","kind":"scan","state":"running"}]}"#,
        ))
        .expect("parsed");
        assert!(!report.is_idle());
        assert_eq!(report.pending_tasks().len(), 1);

        let report = DrainReport::parse(&response(
            200,
            r#"{"inflight":2,"tasks":[{"id":"01J","kind":"scan","state":"interrupted"}]}"#,
        ))
        .expect("parsed");
        assert!(!report.is_idle(), "an in-flight request keeps it alive");

        let report =
            DrainReport::parse(&response(200, r#"{"inflight":0,"tasks":[]}"#)).expect("parsed");
        assert!(report.is_idle());
    }

    #[test]
    fn a_drain_report_must_have_an_inflight_count() {
        assert!(DrainReport::parse(&response(200, r#"{"tasks":[]}"#)).is_err());
        assert!(DrainReport::parse(&response(200, "not json")).is_err());
    }

    /// The production launcher really starts a process, and `terminate` really ends it.
    #[tokio::test]
    async fn the_process_launcher_spawns_and_terminates_a_real_child() {
        let launcher = ProcessLauncher;
        let plan = SpawnPlan {
            module: "probe".to_string(),
            generation: 1,
            program: PathBuf::from("/bin/sh"),
            args: vec!["-c".to_string(), "exec sleep 60".to_string()],
            socket: PathBuf::from("/tmp/mt-hotswap-probe.sock"),
            env: Vec::new(),
            cwd: None,
        };
        let mut child = launcher.launch(&plan).await.expect("launched");
        assert!(child.pid().is_some());
        assert!(child.try_exit().is_none(), "a live child has not exited");
        child.terminate().await;
        // A terminated child's `wait` resolves; the code is `None` because it died from
        // a signal, which is how 04 §1's SIGTERM path is distinguishable from exit 0.
        let started = std::time::Instant::now();
        let code = child.wait().await;
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(code, None);
        assert!(child.try_exit().is_some(), "terminated means exited");
    }

    /// `try_exit` reports the exit code of a child that ended on its own.
    #[tokio::test]
    async fn a_child_that_exits_reports_its_code() {
        let launcher = ProcessLauncher;
        let plan = SpawnPlan {
            module: "quick".to_string(),
            generation: 1,
            program: PathBuf::from("/bin/sh"),
            args: vec!["-c".to_string(), "exit 3".to_string()],
            socket: PathBuf::from("/tmp/mt-hotswap-quick.sock"),
            env: Vec::new(),
            cwd: None,
        };
        let mut child = launcher.launch(&plan).await.expect("launched");
        // The child needs a moment to exit; `wait` is what a test may block on.
        let code = child.wait().await;
        assert_eq!(code, Some(3));
        assert_eq!(child.try_exit(), Some(Some(3)));
    }

    #[tokio::test]
    async fn a_missing_program_is_a_launch_error() {
        let launcher = ProcessLauncher;
        let plan = SpawnPlan {
            module: "ghost".to_string(),
            generation: 1,
            program: PathBuf::from("/nonexistent/mt-module"),
            args: Vec::new(),
            socket: PathBuf::from("/tmp/mt-hotswap-ghost.sock"),
            env: Vec::new(),
            cwd: None,
        };
        match launcher.launch(&plan).await {
            Ok(_) => panic!("a missing program must not launch"),
            Err(error) => {
                assert_eq!(error.module, "ghost");
                assert!(error.to_string().contains("无法启动"), "{error}");
            }
        }
    }

    #[tokio::test]
    async fn a_missing_socket_is_a_connect_error_not_a_panic() {
        let error = probe_ready(std::path::Path::new("/tmp/mt-absent-hotswap.sock"), "tok")
            .await
            .expect_err("nothing is listening");
        assert!(matches!(error, InternalCallError::Connect(_)), "{error:?}");
    }
}
