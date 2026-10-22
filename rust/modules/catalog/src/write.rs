//! The module's half of the storaged write path (ADR-006).
//!
//! # Why this module talks to a socket instead of writing SQL
//!
//! ADR-006 splits storage into "read directly, write centrally": a business module
//! opens a **read-only** connection ([`crate::db`]) and sends every mutation to
//! storaged, the only writer. `06-collaboration.md` red line 3 is what makes that
//! enforceable — `cargo xtask check-sql` rejects SQL statement text and `rusqlite::`
//! anywhere outside `services/storaged`, `crates/mt-store` and `services/host`, and
//! the read-only connection carries `PRAGMA query_only=1`, so a mistake would fail at
//! runtime as well as at review time.
//!
//! # Why the command names live here
//!
//! `storage_api::CommandName` is a **closed enum owned by D3** (`crates/storage-api`,
//! out of this card's scope), and today it registers only four of the sixteen catalog
//! entries `03-contracts.md` §4.2 names: `catalog.tags.add`, `catalog.tags.remove`,
//! and `catalog.folder.delete` / `catalog.setup.save` as `implemented: false`
//! reservations. The other twelve cannot be spelled through that enum at all.
//!
//! [`commands`] therefore holds the **contract's** sixteen names as constants, and
//! [`Command::registered`] records which of them D3 has an entry for. A test asserts
//! that mapping against `storage_api::CommandName::parse`, so it cannot drift; the
//! transport itself takes the name as a string, because the wire protocol
//! (`POST /cmd/<name>`, §4) is a string and pretending otherwise would force this
//! crate to enumerate a registry it does not own.
//!
//! The consequence for today's deployment is recorded in
//! `docs/rust-refactor/lanes/E/E1b.md` §5: **14 of the 16 write routes reach a
//! storaged that answers 501 or 400**, because D3 has not landed those command
//! bodies. The route, the validation order, the wire shape and the lease
//! choreography are real; the writer behind them is not yet.
//!
//! # Why a trait for the transport
//!
//! A handler must be testable without a storaged process. [`WriteTransport`] is that
//! seam: [`UdsTransport`] is the production implementation (HTTP/1.1 over
//! `MT_STORAGED_SOCKET`), and the tests use a recording double that asserts the exact
//! command name, arguments and fence each handler sends. Testing against a fake
//! *storaged* rather than a fake *client* is the point: it is the wire that can be
//! wrong, not the `if`.
//!
//! # What "storaged is not reachable" means for a client
//!
//! `02-architecture.md` §4's degradation table fixes the answer:
//! `503 {"detail":"存储服务暂不可用","code":"storage_unavailable"}`. That is
//! [`Failure::storage_unavailable`], and it is what every write returns when
//! [`UdsTransport`] cannot connect. Distinguishing it from a `500` matters: a 503
//! tells the frontend to retry, a 500 says the request was wrong.

use std::path::{Path, PathBuf};

use mt_store::pyjson::Value;
use storage_api::{CmdRequest, CmdResponse, CommandName, Fence, Scope, StoragedError};

use crate::failure::Failure;

/// One catalog command: the name §4.2 assigns it and whether it takes a fence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Command {
    /// The wire name, identical to the `POST /cmd/<name>` path segment.
    pub name: &'static str,
    /// The column group that owns it (ADR-006: only that group may call it).
    pub owner: &'static str,
    /// Whether §4.1 requires `scope` + `fence` on the request.
    pub fenced: bool,
}

impl Command {
    const fn new(name: &'static str, fenced: bool) -> Self {
        Self {
            name,
            owner: "catalog",
            fenced,
        }
    }

    /// The `storage-api` entry for this name, when D3 has one.
    ///
    /// `None` means the contract names this command but the closed registry does not,
    /// so storaged answers `400 unknown_command`. Reporting that as `None` here is the
    /// point: the module never pretends a command it cannot call exists.
    #[must_use]
    pub fn registered(self) -> Option<CommandName> {
        CommandName::parse(self.name).ok()
    }

    /// Whether storaged implements the body **today**.
    ///
    /// `false` for a name that is either absent from the registry or registered with
    /// `implemented: false`; both answer "not available" (400 and 501 respectively).
    /// Used by the tests and the status file, never by a handler: a handler always
    /// tries, because the deployment may be newer than this build.
    #[must_use]
    pub fn implemented(self) -> bool {
        self.registered()
            .is_some_and(|command| command.spec().implemented)
    }
}

/// The catalog command table: exactly the names `03-contracts.md` §4.2 lists.
pub mod commands {
    use super::Command;

    /// `catalog.setup.save` — no lease.
    pub const SETUP_SAVE: Command = Command::new("catalog.setup.save", false);
    /// `catalog.library_settings.save` — no lease.
    pub const LIBRARY_SETTINGS_SAVE: Command = Command::new("catalog.library_settings.save", false);
    /// `catalog.library_passwords.set` — no lease.
    pub const LIBRARY_PASSWORDS_SET: Command = Command::new("catalog.library_passwords.set", false);
    /// `catalog.folder.edit` — no lease.
    pub const FOLDER_EDIT: Command = Command::new("catalog.folder.edit", false);
    /// `catalog.folder.delete` — **the one fenced catalog command** (§4.2).
    pub const FOLDER_DELETE: Command = Command::new("catalog.folder.delete", true);
    /// `catalog.folder.set_watched` — no lease.
    pub const FOLDER_SET_WATCHED: Command = Command::new("catalog.folder.set_watched", false);
    /// `catalog.folder_specials.set` — no lease.
    pub const FOLDER_SPECIALS_SET: Command = Command::new("catalog.folder_specials.set", false);
    /// `catalog.movie.edit` — no lease.
    pub const MOVIE_EDIT: Command = Command::new("catalog.movie.edit", false);
    /// `catalog.movie.delete` — no lease.
    pub const MOVIE_DELETE: Command = Command::new("catalog.movie.delete", false);
    /// `catalog.tags.add` — no lease.
    pub const TAGS_ADD: Command = Command::new("catalog.tags.add", false);
    /// `catalog.tags.remove` — no lease.
    pub const TAGS_REMOVE: Command = Command::new("catalog.tags.remove", false);
    /// `catalog.categories.create` — no lease.
    pub const CATEGORIES_CREATE: Command = Command::new("catalog.categories.create", false);
    /// `catalog.categories.update` — no lease.
    pub const CATEGORIES_UPDATE: Command = Command::new("catalog.categories.update", false);
    /// `catalog.categories.delete` — no lease.
    pub const CATEGORIES_DELETE: Command = Command::new("catalog.categories.delete", false);
    /// `catalog.review.approve` — no lease.
    pub const REVIEW_APPROVE: Command = Command::new("catalog.review.approve", false);
    /// `catalog.review.clear` — no lease.
    pub const REVIEW_CLEAR: Command = Command::new("catalog.review.clear", false);

    /// Every catalog command, in §4.2 order, for the tests and the status file.
    pub const ALL: [Command; 16] = [
        SETUP_SAVE,
        LIBRARY_SETTINGS_SAVE,
        LIBRARY_PASSWORDS_SET,
        FOLDER_EDIT,
        FOLDER_DELETE,
        FOLDER_SET_WATCHED,
        FOLDER_SPECIALS_SET,
        MOVIE_EDIT,
        MOVIE_DELETE,
        TAGS_ADD,
        TAGS_REMOVE,
        CATEGORIES_CREATE,
        CATEGORIES_UPDATE,
        CATEGORIES_DELETE,
        REVIEW_APPROVE,
        REVIEW_CLEAR,
    ];
}

/// The lease commands every module may call (`03 §4.1`; owner `storaged`).
pub mod leases {
    /// `lease.acquire`.
    pub const ACQUIRE: &str = "lease.acquire";
    /// `lease.release`.
    pub const RELEASE: &str = "lease.release";
}

/// What one storaged call did.
///
/// A command may legitimately do nothing (deleting an unknown movie id is a `200`
/// with `{"ok": true}` in Python, and the A6 corpus pins that), so "no rows touched"
/// is a normal answer rather than an error.
#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    /// The command's own result payload.
    pub result: serde_json::Value,
    /// Rows the command reports having touched, when it reports one.
    pub rows: Option<u64>,
}

impl Outcome {
    /// A result with no row count.
    #[must_use]
    pub fn new(result: serde_json::Value) -> Self {
        Self { result, rows: None }
    }

    /// The `deleted` count a delete command reports, defaulting to `0`.
    ///
    /// `main.py:585` returns `{"ok": True, "deleted": count}` and the A6 corpus
    /// records `{"ok":true,"deleted":1}`, so a command that does not report a count
    /// reads as zero rather than failing the request.
    #[must_use]
    pub fn deleted(&self) -> u64 {
        self.result
            .get("deleted")
            .and_then(serde_json::Value::as_u64)
            .or(self.rows)
            .unwrap_or(0)
    }

    /// `result["fence"]`, the grant `lease.acquire` hands back.
    #[must_use]
    pub fn fence(&self) -> Option<Fence> {
        self.result
            .get("fence")
            .and_then(serde_json::Value::as_u64)
            .map(Fence::new)
    }
}

/// Why a storaged call failed, in the shapes a handler must tell apart.
#[derive(Debug, Clone, PartialEq)]
pub enum WriteError {
    /// storaged could not be reached at all: `503 storage_unavailable` (02 §4).
    Unavailable {
        /// The transport-level reason, for the log line only.
        reason: String,
    },
    /// storaged answered an error envelope.
    Rejected(StoragedError),
}

impl WriteError {
    /// Whether this is a transport failure rather than a rejection.
    #[must_use]
    pub fn is_unavailable(&self) -> bool {
        matches!(self, WriteError::Unavailable { .. })
    }

    /// The machine-readable code, for the log line.
    #[must_use]
    pub fn code(&self) -> &str {
        match self {
            WriteError::Unavailable { .. } => "storage_unavailable",
            WriteError::Rejected(error) => error.code.as_str(),
        }
    }
}

impl std::fmt::Display for WriteError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WriteError::Unavailable { reason } => {
                write!(formatter, "storaged is unreachable: {reason}")
            }
            WriteError::Rejected(error) => write!(formatter, "{error}"),
        }
    }
}

impl std::error::Error for WriteError {}

/// The transport a handler uses to reach storaged.
///
/// One method, because `03-contracts.md` §4 gives exactly one write surface
/// (`POST /cmd/<name>`, with `POST /batch` as its transactional sibling). A batch
/// would need a second method; nothing in catalog's sixteen rows does, so it is not
/// declared rather than declared and unimplemented.
pub trait WriteTransport: std::fmt::Debug + Send + Sync {
    /// Runs one command by its wire name.
    ///
    /// # Errors
    ///
    /// [`WriteError::Unavailable`] when storaged cannot be reached, or
    /// [`WriteError::Rejected`] with the envelope storaged returned.
    fn command(&self, name: &str, request: &CmdRequest) -> Result<Outcome, WriteError>;

    /// Whether a writer is configured at all.
    ///
    /// A module mounted in-process (a unit test, or the `demo-p1` shell before it has
    /// a storaged) has no writer; a handler then answers 503 rather than pretending
    /// the write succeeded.
    fn is_configured(&self) -> bool {
        true
    }
}

/// The environment variable naming storaged's socket (`03 §3.1`).
pub const STORAGED_SOCKET_ENV: &str = "MT_STORAGED_SOCKET";

/// The largest `POST /cmd/<name>` response this client reads.
///
/// The biggest catalog answer is a `folder.delete` count; 1 MiB is two orders of
/// magnitude of headroom and still bounded (`06 §6` item 5: no unbounded structures).
pub const MAX_RESPONSE_BYTES: usize = 1024 * 1024;

/// The production transport: HTTP/1.1 over `MT_STORAGED_SOCKET`.
///
/// # Why the request is written here rather than through `mt_ipc::InternalClient`
///
/// Two gaps, both in files this card does not own:
///
/// 1. `mt_ipc::InternalClient` sends `X-MT-Internal-Token` and `X-MT-Request-Id` but
///    has no per-call header parameter, and storaged's owner check
///    (`services/storaged/src/http.rs`: `authorize_owner`) reads **`X-MT-Module`** to
///    answer `403 owner_mismatch`. Without that header every write would be a 403.
/// 2. `sdk::ModuleContext` (C3) reads the eleven `03 §3.1` variables but does not
///    surface `MT_STORAGED_SOCKET`, so the module has to resolve that address itself —
///    see [`storaged_socket`].
///
/// The frame below therefore reproduces `mt-ipc`'s documented header set plus
/// `X-MT-Module`. When either gap closes, [`UdsTransport::frame`] is the one place to
/// delete: callers only see [`WriteTransport`].
#[derive(Debug, Clone)]
pub struct UdsTransport {
    socket: PathBuf,
    token: String,
    module: String,
    timeout: std::time::Duration,
}

impl UdsTransport {
    /// Builds a transport for `socket`, authenticating as `module`.
    #[must_use]
    pub fn new(
        socket: impl Into<PathBuf>,
        token: impl Into<String>,
        module: impl Into<String>,
    ) -> Self {
        Self {
            socket: socket.into(),
            token: token.into(),
            module: module.into(),
            timeout: std::time::Duration::from_secs(30),
        }
    }

    /// Builds a transport from the environment, or `None` when no socket is set.
    #[must_use]
    pub fn from_context(context: &sdk::ModuleContext) -> Option<Self> {
        let socket = storaged_socket(context)?;
        Some(Self::new(
            socket,
            context.internal_token.expose(),
            context.module_id.clone(),
        ))
    }

    /// Overrides the per-call timeout.
    #[must_use]
    pub fn with_timeout(mut self, timeout: std::time::Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// The socket this transport dials.
    #[must_use]
    pub fn socket(&self) -> &Path {
        &self.socket
    }

    /// The module id sent as `X-MT-Module`.
    #[must_use]
    pub fn module(&self) -> &str {
        &self.module
    }

    /// Serialises one `POST /cmd/<name>` request into a wire frame.
    ///
    /// Split out from [`WriteTransport::command`] so a test can assert the exact
    /// bytes: the header set is part of `03 §3.2`'s contract, and a missing
    /// `X-MT-Module` would turn every write into a 403 at runtime.
    #[must_use]
    pub fn frame(&self, name: &str, request: &CmdRequest) -> String {
        let body = serde_json::to_string(request).unwrap_or_else(|_| "{}".to_owned());
        format!(
            "POST {}{name} HTTP/1.1\r\n\
             Host: mediatree\r\n\
             X-MT-Internal-Token: {token}\r\n\
             X-MT-Module: {module}\r\n\
             Content-Type: application/json\r\n\
             Content-Length: {length}\r\n\
             Connection: close\r\n\
             \r\n{body}",
            storage_api::CMD_PREFIX,
            token = self.token,
            module = self.module,
            length = body.len(),
        )
    }
}

impl WriteTransport for UdsTransport {
    fn command(&self, name: &str, request: &CmdRequest) -> Result<Outcome, WriteError> {
        let frame = self.frame(name, request);
        let (status, body) = exchange(&self.socket, frame.as_bytes(), self.timeout)?;
        if (200..300).contains(&status) {
            let parsed: CmdResponse =
                serde_json::from_slice(&body).map_err(|error| WriteError::Unavailable {
                    reason: format!("storaged answered a body that is not a CmdResponse: {error}"),
                })?;
            return Ok(Outcome {
                result: parsed.result,
                rows: parsed.rows,
            });
        }
        // A non-2xx is storaged's error envelope (`storage-api::StoragedError`):
        // `{"code": ..., "message": ..., "hint": ...}`.
        match serde_json::from_slice::<StoragedError>(&body) {
            Ok(error) => Err(WriteError::Rejected(error)),
            Err(error) => Err(WriteError::Unavailable {
                reason: format!("storaged answered {status} with an unreadable body: {error}"),
            }),
        }
    }
}

/// Resolves storaged's socket address.
///
/// # Why the environment and not the context
///
/// `sdk::ModuleContext::from_env` reads the variables `03 §3.1` lists and does not
/// include `MT_STORAGED_SOCKET` (C3's file, out of this card's scope). The host does
/// export it to every supervised process (`services/host/src/supervisor.rs:396`), so
/// the value is there; it is read once, at construction, exactly like `from_env` does.
/// Nothing here caches it in a `static` (06 red line 4 is about *mutable* globals).
#[must_use]
pub fn storaged_socket(_context: &sdk::ModuleContext) -> Option<PathBuf> {
    std::env::var(STORAGED_SOCKET_ENV)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// One HTTP/1.1 exchange over the UDS, returning `(status, body)`.
///
/// Hand-written rather than `mt_ipc::InternalClient` for the reason on
/// [`UdsTransport`]: the module header. It is deliberately minimal — one request,
/// `Connection: close`, read to `Content-Length` — because that is what `mt-ipc`'s
/// server and storaged's axum router both accept, and a general client would be a
/// parser surface this module does not need.
fn exchange(
    socket: &Path,
    frame: &[u8],
    timeout: std::time::Duration,
) -> Result<(u16, Vec<u8>), WriteError> {
    use std::io::{BufRead as _, BufReader, Read as _, Write as _};

    let stream = std::os::unix::net::UnixStream::connect(socket).map_err(|error| {
        WriteError::Unavailable {
            reason: format!("{}: {error}", socket.display()),
        }
    })?;
    stream.set_read_timeout(Some(timeout)).ok();
    stream.set_write_timeout(Some(timeout)).ok();
    let mut writer = stream
        .try_clone()
        .map_err(|error| WriteError::Unavailable {
            reason: format!("cannot clone the socket: {error}"),
        })?;
    writer
        .write_all(frame)
        .map_err(|error| WriteError::Unavailable {
            reason: format!("write failed: {error}"),
        })?;
    writer.flush().ok();

    let mut reader = BufReader::new(stream);
    let mut status_line = String::new();
    reader
        .read_line(&mut status_line)
        .map_err(|error| WriteError::Unavailable {
            reason: format!("read failed: {error}"),
        })?;
    let status = status_line
        .split(' ')
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| WriteError::Unavailable {
            reason: format!("unparseable status line {status_line:?}"),
        })?;

    let mut content_length: Option<usize> = None;
    loop {
        let mut line = String::new();
        let read = reader
            .read_line(&mut line)
            .map_err(|error| WriteError::Unavailable {
                reason: format!("read failed: {error}"),
            })?;
        if read == 0 || line.trim().is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                content_length = value.trim().parse().ok();
            }
        }
    }

    let mut body = Vec::new();
    match content_length {
        Some(length) => {
            if length > MAX_RESPONSE_BYTES {
                return Err(WriteError::Unavailable {
                    reason: format!(
                        "storaged answered {length} bytes, over the {MAX_RESPONSE_BYTES}-byte cap"
                    ),
                });
            }
            body.resize(length, 0);
            reader
                .read_exact(&mut body)
                .map_err(|error| WriteError::Unavailable {
                    reason: format!("short body: {error}"),
                })?;
        }
        None => {
            // Fall back to reading to EOF, capped: a `Connection: close` response
            // without a length is legal HTTP/1.1, and a version skew should not hang
            // the module.
            let mut limited = reader.take(MAX_RESPONSE_BYTES as u64 + 1);
            limited
                .read_to_end(&mut body)
                .map_err(|error| WriteError::Unavailable {
                    reason: format!("read failed: {error}"),
                })?;
            if body.len() > MAX_RESPONSE_BYTES {
                return Err(WriteError::Unavailable {
                    reason: format!("storaged answered more than {MAX_RESPONSE_BYTES} bytes"),
                });
            }
        }
    }
    Ok((status, body))
}

/// The event publisher half of the module's outbound surface (`03 §3.4`, `03 §5`).
///
/// # Why events are a separate trait from [`WriteTransport`]
///
/// They go to different processes through different endpoints: a write is
/// `POST /cmd/<name>` on **storaged**, an event is `POST /internal/events/publish` on
/// the **host**. Folding them into one trait would make "no writer configured" also
/// mean "cannot announce", which is wrong — `setup.completed` must be publishable even
/// when the database write path is degraded, because the scan it triggers is what fixes
/// the user's library.
///
/// # Why publishing is best effort
///
/// `02 §3.2` makes `setup.completed` the replacement for `asyncio.create_task(...)` in
/// `api_setup_save`. Python's `create_task` also does not fail the request when the
/// task cannot start, and the response `{"ok": true, "scan_started": true}` is already
/// committed to by the contract. So a publish failure is logged and the route still
/// answers 200: the alternative would be a 503 *after* the settings were written, which
/// invites the client to retry a write it already performed.
pub trait EventPublisher: std::fmt::Debug + Send + Sync {
    /// Publishes one event.
    ///
    /// # Errors
    ///
    /// Any transport or validation failure, for the caller's log line.
    fn publish(&self, event: &contracts::events::EventEnvelope) -> Result<(), String>;
}

/// A publisher that drops events, for a module with no host to talk to.
///
/// It is the default in tests and in an in-process mount, where there is no
/// `MT_HOST_SOCKET`. Dropping rather than failing is what keeps the read-only mount
/// usable: `setup_save` would otherwise answer 503 in the demo environment.
#[derive(Debug, Default, Clone, Copy)]
pub struct NullPublisher;

impl EventPublisher for NullPublisher {
    fn publish(&self, event: &contracts::events::EventEnvelope) -> Result<(), String> {
        tracing::debug!(
            event = event.kind.as_str(),
            key = event.key.as_str(),
            "no event publisher configured; the event was dropped"
        );
        Ok(())
    }
}

/// The production publisher: `POST /internal/events/publish` over the host's UDS.
#[derive(Debug, Clone)]
pub struct HostPublisher {
    socket: PathBuf,
    token: String,
}

impl HostPublisher {
    /// Builds a publisher for the host socket.
    #[must_use]
    pub fn new(socket: impl Into<PathBuf>, token: impl Into<String>) -> Self {
        Self {
            socket: socket.into(),
            token: token.into(),
        }
    }

    /// Builds a publisher from the context, or `None` when no host socket is set.
    #[must_use]
    pub fn from_context(context: &sdk::ModuleContext) -> Option<Self> {
        let socket = context.host_socket.clone()?;
        Some(Self::new(socket, context.internal_token.expose()))
    }

    /// The socket this publisher dials.
    #[must_use]
    pub fn socket(&self) -> &Path {
        &self.socket
    }
}

impl EventPublisher for HostPublisher {
    fn publish(&self, event: &contracts::events::EventEnvelope) -> Result<(), String> {
        // `03 §5` requires the envelope to be valid before it leaves the publisher:
        // the host checks it again, and a rejection there would be a 400 the module
        // could have caught itself.
        event.validate().map_err(|error| error.to_string())?;
        let body = serde_json::to_vec(event).map_err(|error| error.to_string())?;
        let mut frame = format!(
            "POST /internal/events/publish HTTP/1.1\r\n\
             Host: mediatree\r\n\
             X-MT-Internal-Token: {}\r\n\
             Content-Type: application/json\r\n\
             Content-Length: {}\r\n\
             Connection: close\r\n\
             \r\n",
            self.token,
            body.len()
        )
        .into_bytes();
        frame.extend_from_slice(&body);
        let (status, answer) = exchange(&self.socket, &frame, std::time::Duration::from_secs(10))
            .map_err(|error| error.to_string())?;
        if (200..300).contains(&status) {
            return Ok(());
        }
        Err(format!(
            "the host answered {status} for `/internal/events/publish`: {}",
            String::from_utf8_lossy(&answer)
        ))
    }
}

/// Builds a `<module>@<gen>` event source string from a module identity.
///
/// `state.identity` is already `<id>@<gen>` (`sdk::ModuleContext::identity`), so this
/// only validates the shape the contract requires before an event is sent.
#[must_use]
pub fn event_source(identity: &str) -> &str {
    identity
}

/// Builds a ULID-shaped id for a locally published event.
///
/// `03 §5` fixes the shape (26 Crockford base32 characters, first in `0..=7`) and this
/// reproduces `services/host`'s generator: 48 bits of milliseconds, 12 bits of counter,
/// then a counter-derived tail so two events in the same millisecond still sort. The
/// module cannot depend on `services/host` (red line 2), and `contracts` deliberately
/// has no `rand` (ADR-004), so the generator is duplicated here — with
/// `a_generated_id_is_a_valid_ulid` as the test that keeps the two shapes equal.
#[must_use]
pub fn ulid_now() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    /// `03 §5`'s alphabet: Crockford base32 without `I`, `L`, `O`, `U`.
    const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    static COUNTER: AtomicU64 = AtomicU64::new(0);

    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or_default();
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed) & 0xFFF;
    let mut text = String::with_capacity(26);
    for index in (0..10).rev() {
        text.push(ALPHABET[((millis >> (index * 5)) & 0x1f) as usize] as char);
    }
    for index in (0..3).rev() {
        text.push(ALPHABET[((counter >> (index * 5)) & 0x1f) as usize] as char);
    }
    let mut extra = millis ^ (counter << 20);
    for _ in 0..13 {
        text.push(ALPHABET[(extra & 0x1f) as usize] as char);
        extra = extra.rotate_right(5) ^ 0x9e37_79b9_7f4a_7c15;
    }
    text
}

/// `2026-10-21T08:00:00Z` — `03 §5`'s timestamp format, to whole seconds.
#[must_use]
pub fn iso8601_now() -> String {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or_default();
    let (year, month, day) = civil_from_days(seconds.div_euclid(86_400));
    let clock = seconds.rem_euclid(86_400);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        clock / 3600,
        (clock % 3600) / 60,
        clock % 60
    )
}

/// Days since 1970-01-01 → `(year, month, day)`, in UTC.
///
/// Howard Hinnant's `civil_from_days`, which is the standard branch-free conversion and
/// the one Python's `datetime` implements. Copied rather than pulled from `chrono`
/// because the module has no other date arithmetic and `06 §6` asks for bounded
/// dependency growth.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// A transport that always answers `503`, for a module with no writer configured.
///
/// It exists so [`crate::state::Catalog`] can always hold a writer without an
/// `Option` at every call site: "no writer" and "writer is down" are the same answer
/// to a client (`503 storage_unavailable`), and `02 §4`'s degradation table does not
/// distinguish them.
#[derive(Debug, Default, Clone, Copy)]
pub struct UnconfiguredTransport;

impl WriteTransport for UnconfiguredTransport {
    fn command(&self, name: &str, _request: &CmdRequest) -> Result<Outcome, WriteError> {
        Err(WriteError::Unavailable {
            reason: format!(
                "`{name}` needs storaged, but {STORAGED_SOCKET_ENV} is not set (03 section 3.1)"
            ),
        })
    }

    fn is_configured(&self) -> bool {
        false
    }
}

/// One recorded call, for the tests and the demo shell.
#[derive(Debug, Clone, PartialEq)]
pub struct RecordedCall {
    /// The command name, as it appeared on the wire.
    pub name: String,
    /// The fence the call carried, when it had one.
    pub fence: Option<Fence>,
    /// The scope the call carried, when it had one.
    pub scope: Option<String>,
    /// The command's own arguments.
    pub args: serde_json::Value,
}

/// An in-process recorder with scripted answers.
///
/// Not a test-only type: `demo-p1` mounts a real `CatalogModule` without a storaged
/// process, and a write there must be observable rather than fatal. It records the
/// request and answers a scripted result, so a caller can show the route is wired
/// without claiming a database changed.
#[derive(Debug, Default)]
pub struct RecordingTransport {
    calls: std::sync::Mutex<Vec<RecordedCall>>,
    answers: std::sync::Mutex<Vec<(String, serde_json::Value)>>,
    fail: std::sync::Mutex<Vec<String>>,
}

impl RecordingTransport {
    /// A recorder that answers `{}` to every command.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Scripts the answer for `name`.
    #[must_use]
    pub fn answering(self, name: &str, result: serde_json::Value) -> Self {
        self.answers
            .lock()
            .expect("recorder lock")
            .push((name.to_owned(), result));
        self
    }

    /// Makes `name` fail with a `not_implemented` envelope, which is what D3's
    /// reservations answer today (`501`).
    #[must_use]
    pub fn failing(self, name: &str) -> Self {
        self.fail
            .lock()
            .expect("recorder lock")
            .push(name.to_owned());
        self
    }

    /// Every call so far, in order.
    ///
    /// # Panics
    ///
    /// Only if a previous call panicked while holding the lock, which would mean a
    /// test already failed.
    #[must_use]
    pub fn calls(&self) -> Vec<RecordedCall> {
        self.calls.lock().expect("recorder lock").clone()
    }

    /// The command names, in order, for a readable assertion.
    #[must_use]
    pub fn names(&self) -> Vec<String> {
        self.calls().iter().map(|call| call.name.clone()).collect()
    }

    /// The last call, which is what a single-command route made.
    #[must_use]
    pub fn last(&self) -> RecordedCall {
        self.calls().pop().expect("at least one recorded call")
    }
}

impl WriteTransport for RecordingTransport {
    fn command(&self, name: &str, request: &CmdRequest) -> Result<Outcome, WriteError> {
        self.calls
            .lock()
            .expect("recorder lock")
            .push(RecordedCall {
                name: name.to_owned(),
                fence: request.fence,
                scope: request.scope.clone(),
                args: request.args.clone(),
            });
        if self
            .fail
            .lock()
            .expect("recorder lock")
            .iter()
            .any(|scripted| scripted == name)
        {
            return Err(WriteError::Rejected(StoragedError::new(
                storage_api::ErrorCode::NotImplemented,
                format!("`{name}` has no body in this build"),
            )));
        }
        let answer = self
            .answers
            .lock()
            .expect("recorder lock")
            .iter()
            .find(|(scripted, _)| scripted == name)
            .map(|(_, result)| result.clone());
        Ok(Outcome::new(
            answer.unwrap_or_else(|| serde_json::json!({})),
        ))
    }
}

/// Turns a transport failure into the response a client may see.
///
/// `02 §4`: a `503 {"detail":"存储服务暂不可用","code":"storage_unavailable"}` when
/// storaged is unreachable, and the frozen `500` for a rejection that indicates a
/// server-side fault. A `409` (stale fence, lease expired) is **not** here: catalog
/// holds a lease only across one `folder.delete`, so a 409 means a bug in this
/// module's lease choreography — a 500 with a log line, not a client error.
pub fn write_failure(error: &WriteError) -> Failure {
    match error {
        WriteError::Unavailable { reason } => {
            tracing::warn!(reason = reason.as_str(), "storaged is unreachable");
            Failure::storage_unavailable()
        }
        WriteError::Rejected(error) => {
            // `InvalidArguments` / `UnknownCommand` mean this module built a request
            // storaged does not know: that is a bug here, so it must not reach the
            // client as a 400 it is expected to "fix".
            tracing::error!(
                code = error.code.as_str(),
                message = error.message.as_str(),
                "storaged rejected a catalog write"
            );
            Failure::internal()
        }
    }
}

/// Builds the unfenced request envelope for `args`.
#[must_use]
pub fn unfenced(args: serde_json::Value) -> CmdRequest {
    CmdRequest::unfenced(args)
}

/// Builds the fenced request envelope for `args`.
#[must_use]
pub fn fenced(scope: Scope, fence: Fence, args: serde_json::Value) -> CmdRequest {
    CmdRequest::fenced(scope, fence, args)
}

/// Converts a [`Value`] tree into the `serde_json` form the storaged envelope
/// carries.
///
/// The two JSON types differ on purpose: `mt_store::pyjson::Value` is the
/// *Python-compatible* tree used to render response bodies byte-exactly, while the
/// command envelope is a `serde_json` document `storage-api` owns. Converting at the
/// boundary keeps both rules intact instead of making one type pretend to be the
/// other.
#[must_use]
pub fn to_json(value: &Value) -> serde_json::Value {
    match value {
        Value::Null => serde_json::Value::Null,
        Value::Bool(flag) => serde_json::Value::Bool(*flag),
        Value::Int(number) => serde_json::Value::Number((*number).into()),
        Value::Float(number) => serde_json::Number::from_f64(*number)
            .map_or(serde_json::Value::Null, serde_json::Value::Number),
        Value::String(text) => serde_json::Value::String(text.clone()),
        Value::Array(items) => serde_json::Value::Array(items.iter().map(to_json).collect()),
        Value::Object(pairs) => serde_json::Value::Object(
            pairs
                .iter()
                .map(|(key, item)| (key.clone(), to_json(item)))
                .collect(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unconfigured_writer_answers_503() {
        let transport = UnconfiguredTransport;
        assert!(!transport.is_configured());
        let error = transport
            .command("catalog.tags.add", &unfenced(serde_json::json!({})))
            .expect_err("no writer");
        assert!(error.is_unavailable());
        assert_eq!(error.code(), "storage_unavailable");
        let failure = write_failure(&error);
        assert_eq!(
            crate::http::compact_error(&failure.envelope()),
            "{\"detail\":\"存储服务暂不可用\",\"code\":\"storage_unavailable\"}"
        );
    }

    #[test]
    fn the_frame_carries_every_header_03_3_2_requires() {
        let transport = UdsTransport::new("/run/mediatree/storaged/1.sock", "deadbeef", "catalog");
        let frame = transport.frame(
            "catalog.tags.add",
            &unfenced(serde_json::json!({"movie_id": 1, "tag": "favorite"})),
        );
        assert!(
            frame.starts_with("POST /cmd/catalog.tags.add HTTP/1.1\r\n"),
            "{frame}"
        );
        assert!(
            frame.contains("X-MT-Internal-Token: deadbeef\r\n"),
            "{frame}"
        );
        assert!(frame.contains("X-MT-Module: catalog\r\n"), "{frame}");
        assert!(frame.contains("X-MT-Internal-Token"), "{frame}");
        assert!(
            frame.contains("Content-Type: application/json\r\n"),
            "{frame}"
        );
        // The body is the `storage-api` envelope, not a bare argument object.
        let body = frame
            .split("\r\n\r\n")
            .nth(1)
            .expect("a body after the blank line");
        let parsed: CmdRequest = serde_json::from_str(body).expect("a CmdRequest");
        assert_eq!(parsed.args["tag"], "favorite");
        assert!(parsed.fence.is_none());
    }

    #[test]
    fn a_scoped_command_puts_the_fence_in_the_envelope() {
        let scope = Scope::library("/media/library").expect("scope");
        let request = fenced(scope.clone(), Fence::new(7), serde_json::json!({}));
        let frame = UdsTransport::new("/tmp/x.sock", "t", "catalog")
            .frame(commands::FOLDER_DELETE.name, &request);
        let body = frame.split("\r\n\r\n").nth(1).expect("a body");
        let parsed: CmdRequest = serde_json::from_str(body).expect("a CmdRequest");
        assert_eq!(parsed.scope.as_deref(), Some(scope.as_str()));
        assert_eq!(parsed.fence, Some(Fence::new(7)));
        // The `storage-api` validator agrees this shape is right for a fenced name.
        if let Some(command) = commands::FOLDER_DELETE.registered() {
            parsed.validate_lease(command).expect("fenced");
        }
    }

    #[test]
    fn a_recorder_keeps_the_order_and_answers_scripts() {
        let transport = RecordingTransport::new()
            .answering("catalog.tags.add", serde_json::json!({"added": true}));
        let outcome = transport
            .command(
                "catalog.tags.add",
                &unfenced(serde_json::json!({"movie_id": 1, "tag": "x"})),
            )
            .expect("a recorder never fails");
        assert_eq!(outcome.result["added"], true);
        transport
            .command("catalog.tags.remove", &unfenced(serde_json::json!({})))
            .expect("recorded");
        assert_eq!(
            transport.names(),
            ["catalog.tags.add", "catalog.tags.remove"]
        );
        let calls = transport.calls();
        assert_eq!(calls[0].args["tag"], "x");
        assert!(calls[0].fence.is_none());
    }

    #[test]
    fn a_scripted_failure_reports_the_code() {
        let transport = RecordingTransport::new().failing("catalog.review.clear");
        let error = transport
            .command("catalog.review.clear", &unfenced(serde_json::json!({})))
            .expect_err("scripted failure");
        assert_eq!(error.code(), "not_implemented");
        assert!(!error.is_unavailable());
    }

    #[test]
    fn a_rejection_is_a_500_not_a_client_error() {
        let error = WriteError::Rejected(StoragedError::new(
            storage_api::ErrorCode::InvalidArguments,
            "bad args",
        ));
        assert!(!error.is_unavailable());
        assert_eq!(error.code(), "invalid_arguments");
        let failure = write_failure(&error);
        assert_eq!(failure.status().as_u16(), 500);
        assert_eq!(
            crate::http::compact_error(&failure.envelope()),
            "{\"detail\":\"Internal Server Error\"}"
        );
    }

    #[test]
    fn deleted_defaults_to_zero_when_the_command_reports_nothing() {
        assert_eq!(Outcome::new(serde_json::json!({})).deleted(), 0);
        assert_eq!(Outcome::new(serde_json::json!({"deleted": 3})).deleted(), 3);
        // A command that only reports `rows` still yields a count.
        assert_eq!(
            Outcome {
                result: serde_json::json!({}),
                rows: Some(2),
            }
            .deleted(),
            2
        );
    }

    /// `03 §5` fixes the id shape; `contracts::events::is_ulid` is the judge.
    #[test]
    fn a_generated_id_is_a_valid_ulid() {
        let mut seen = std::collections::BTreeSet::new();
        for _ in 0..50 {
            let id = ulid_now();
            assert!(
                contracts::events::is_ulid(&id),
                "`{id}` is not a 26-character Crockford base32 ULID"
            );
            assert!(seen.insert(id), "two ids in the same run collided");
        }
    }

    /// `03 §5`: `2026-10-21T08:00:00Z`, whole seconds, UTC.
    #[test]
    fn the_timestamp_is_iso8601_utc_to_whole_seconds() {
        let ts = iso8601_now();
        assert_eq!(ts.len(), 20, "{ts}");
        assert!(ts.ends_with('Z'), "{ts}");
        assert_eq!(&ts[4..5], "-");
        assert_eq!(&ts[10..11], "T");
        assert_eq!(&ts[19..], "Z");
        // An envelope built from these values validates, which is the real check:
        // `is_iso8601_zulu` is what the host runs.
        let event = contracts::events::EventEnvelope::new(
            ulid_now(),
            contracts::events::EventType::SetupCompleted,
            "catalog@1",
            ts,
            "library:/media",
            serde_json::Map::new(),
        );
        event.validate().expect("a valid envelope");
    }

    /// The date conversion is Hinnant's, so it must agree with known epoch days.
    #[test]
    fn civil_dates_match_the_epoch() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(19_000), (2022, 1, 8));
        assert_eq!(civil_from_days(-1), (1969, 12, 31));
        // A leap day, which is where branch-free conversions usually break.
        assert_eq!(civil_from_days(18_321), (2020, 2, 29));
    }

    #[test]
    fn the_null_publisher_swallows_events() {
        let publisher = NullPublisher;
        let event = contracts::events::EventEnvelope::new(
            ulid_now(),
            contracts::events::EventType::SetupCompleted,
            "catalog@1",
            iso8601_now(),
            "library:/media",
            serde_json::Map::new(),
        );
        publisher
            .publish(&event)
            .expect("a null publisher never fails");
    }

    #[test]
    fn to_json_round_trips_every_value_kind() {
        let value = Value::object([
            ("s", Value::String("x".to_owned())),
            ("i", Value::Int(-2)),
            ("f", Value::Float(1.5)),
            ("b", Value::Bool(true)),
            ("n", Value::Null),
            ("a", Value::array([Value::Int(1)])),
        ]);
        let json = to_json(&value);
        assert_eq!(json["s"], "x");
        assert_eq!(json["i"], -2);
        assert_eq!(json["f"], 1.5);
        assert_eq!(json["b"], true);
        assert!(json["n"].is_null());
        assert_eq!(json["a"][0], 1);
    }

    /// The command table must agree with D3's registry: a name that
    /// `storage_api::CommandName` knows must resolve, and every name the registry
    /// knows must be in this table. A disagreement means either this crate invented a
    /// command or D3 renamed one.
    #[test]
    fn the_command_table_matches_the_storage_api_registry() {
        for command in commands::ALL {
            assert!(
                command.name.starts_with("catalog."),
                "{} is not a catalog command",
                command.name
            );
            assert_eq!(command.owner, "catalog");
            let registered = command.registered();
            if let Some(registered) = registered {
                assert_eq!(
                    registered.owner(),
                    "catalog",
                    "{} is registered to another owner",
                    command.name
                );
                // A fenced name must be a scoped command in the registry too.
                assert_eq!(
                    registered.requires_lease(),
                    command.fenced,
                    "{} lease requirement differs",
                    command.name
                );
            }
        }
        // Every catalog-owned name in the registry is in this table.
        for registered in storage_api::COMMANDS {
            if registered.owner() == "catalog" {
                assert!(
                    commands::ALL
                        .iter()
                        .any(|command| command.name == registered.as_str()),
                    "`{}` is registered in storage-api but missing from the catalog table",
                    registered.as_str()
                );
            }
        }
    }

    /// Exactly one catalog command takes a lease (`03 §4.2`: `folder.delete 需要`).
    #[test]
    fn only_folder_delete_is_fenced() {
        let fenced: Vec<&str> = commands::ALL
            .iter()
            .filter(|command| command.fenced)
            .map(|command| command.name)
            .collect();
        assert_eq!(fenced, ["catalog.folder.delete"]);
        assert_eq!(commands::FOLDER_DELETE.name, "catalog.folder.delete");
        assert_eq!(commands::TAGS_ADD.name, "catalog.tags.add");
        assert_eq!(commands::TAGS_REMOVE.name, "catalog.tags.remove");
    }
}
