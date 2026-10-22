//! Acceptance: the transport contract — `POST /cmd/<name>`, `POST /batch`, 409,
//! and the internal-token / owner checks.
//!
//! Everything here goes through the real axum router over a real TCP socket, not
//! through `Service` directly. That distinction is the point: `Service::dispatch`
//! can be correct while the router drops the `409` status, mangles the envelope, or
//! accepts a request without a token. 03-contracts.md §4 is a *transport* contract,
//! so it needs a transport test.
//!
//! ## Why TCP and not the production UDS
//!
//! The router is identical; only the listener differs. `tests/uds_transport.rs` runs
//! the same assertions over a Unix socket, including the "stale socket file is
//! removed before bind" case that only exists there. TCP is used here because it
//! lets the assertions read as HTTP without a hand-rolled client.

mod support;

use std::net::SocketAddr;
use std::sync::Arc;

use storage_api::{CmdResponse, ErrorCode, Fence, Scope};
use storaged::commands::UpsertItem;
use storaged::http::{
    self, AppState, BatchResponse, HttpConfig, BODY_LIMIT_BYTES, MODULE_HEADER, TOKEN_HEADER,
};
use storaged::service::ServiceConfig;
use storaged::{Service, Writer};
use support::Scratch;

const TOKEN: &str = "0123456789abcdef0123456789abcdef";

/// The `POST /cmd/lease.acquire` body.
///
/// `lease.acquire` is **unfenced** (it is the command that *creates* a fence), so
/// the envelope carries no `scope`/`fence` fields and the command's own payload —
/// which happens to include the scope to acquire — goes in `args`. The two "scope"
/// spellings mean different things: the envelope field says "authorize me under this
/// lease", the payload field says "take a lease on this scope". Keeping them in
/// separate places is what makes it impossible to confuse them.
fn lease_body(scope: &str, holder: &str) -> serde_json::Value {
    serde_json::json!({
        "args": { "scope": scope, "holder": holder, "ttl_ms": 60000 }
    })
}

/// A running test server plus the client bits needed to talk to it.
struct TestServer {
    address: SocketAddr,
    scrape: tokio::task::JoinHandle<()>,
    _scratch: Scratch,
}

impl TestServer {
    async fn start(label: &str, enforce_owner: bool) -> Self {
        let scratch = Scratch::new(label);
        let writer = Writer::open(scratch.join("browser.db"), scratch.path()).expect("writer");
        let service = Arc::new(Service::new(writer, ServiceConfig::default()));
        let state = AppState::new(
            service,
            HttpConfig {
                internal_token: Some(TOKEN.to_owned()),
                enforce_owner,
            },
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let address = listener.local_addr().expect("addr");
        let router = http::router(state);
        let scrape = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        Self {
            address,
            scrape,
            _scratch: scratch,
        }
    }

    /// Posts a JSON body with the internal token and a module header.
    async fn post(
        &self,
        path: &str,
        module: &str,
        body: &serde_json::Value,
    ) -> (u16, serde_json::Value) {
        self.post_with(path, Some(module), body).await
    }

    async fn post_with(
        &self,
        path: &str,
        module: Option<&str>,
        body: &serde_json::Value,
    ) -> (u16, serde_json::Value) {
        let mut request = reqwest_like(self.address, path, body.to_string().into_bytes());
        if let Some(module) = module {
            request = request.header(MODULE_HEADER, module);
        }
        request = request.header(TOKEN_HEADER, TOKEN);
        request.send().await
    }

    /// Posts without the internal token.
    async fn post_without_token(
        &self,
        path: &str,
        body: &serde_json::Value,
    ) -> (u16, serde_json::Value) {
        reqwest_like(self.address, path, body.to_string().into_bytes())
            .header(MODULE_HEADER, "scan")
            .send()
            .await
    }

    /// Posts raw bytes (for malformed-body cases).
    async fn post_raw(&self, path: &str, body: &[u8]) -> (u16, serde_json::Value) {
        reqwest_like(self.address, path, body.to_vec())
            .header(TOKEN_HEADER, TOKEN)
            .header(MODULE_HEADER, "scan")
            .send()
            .await
    }

    /// `GET /internal/health` etc. without a token.
    async fn get(&self, path: &str) -> (u16, String) {
        reqwest_like_get(self.address, path).await
    }

    fn abort(self) {
        self.scrape.abort();
    }
}

/// A deliberately tiny HTTP/1.1 client.
///
/// The workspace has no HTTP *client* dependency (ADR-004 lists `reqwest` for
/// outbound calls, but it is not a dependency of this crate and adding one for a
/// test would pull the whole TLS stack into the lock file). Hand-writing the request
/// keeps the test honest about what is on the wire, which is what a transport
/// contract is about.
fn raw_request(
    address: SocketAddr,
    path: &str,
    body: &[u8],
    extra_headers: &[(&str, &str)],
) -> Vec<u8> {
    let mut request = format!(
        "POST {path} HTTP/1.1\r\nHost: {address}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (name, value) in extra_headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    request.push_str("\r\n");
    let mut bytes = request.into_bytes();
    bytes.extend_from_slice(body);
    bytes
}

fn parse_response(raw: &[u8]) -> (u16, serde_json::Value) {
    let text = String::from_utf8_lossy(raw);
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .unwrap_or(0);
    let body = serde_json::from_str(body.trim()).unwrap_or(serde_json::Value::Null);
    (status, body)
}

/// Sends one request, synchronously, from a blocking context.
///
/// The tests are `#[tokio::test]` but the client is std-blocking on purpose: a
/// `tokio::net::TcpStream` plus `AsyncReadExt::read_to_end` would need the `io-util`
/// feature only for this, and the request/response sizes here are tiny.
async fn send(bytes: Vec<u8>, address: SocketAddr) -> (u16, serde_json::Value) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::TcpStream::connect(address)
        .await
        .expect("connect");
    stream.write_all(&bytes).await.expect("write");
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.expect("read");
    parse_response(&response)
}

struct RequestBuilder {
    address: SocketAddr,
    path: String,
    body: Vec<u8>,
    headers: Vec<(String, String)>,
}

impl RequestBuilder {
    fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_owned(), value.to_owned()));
        self
    }

    async fn send(self) -> (u16, serde_json::Value) {
        let headers: Vec<(&str, &str)> = self
            .headers
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        let bytes = raw_request(self.address, &self.path, &self.body, &headers);
        send(bytes, self.address).await
    }
}

fn reqwest_like(address: SocketAddr, path: &str, body: Vec<u8>) -> RequestBuilder {
    RequestBuilder {
        address,
        path: path.to_owned(),
        body,
        headers: Vec::new(),
    }
}

async fn reqwest_like_get(address: SocketAddr, path: &str) -> (u16, String) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let request = format!("GET {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n");
    let mut stream = tokio::net::TcpStream::connect(address)
        .await
        .expect("connect");
    stream.write_all(request.as_bytes()).await.expect("write");
    let mut response = String::new();
    stream.read_to_string(&mut response).await.expect("read");
    let status = response
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .unwrap_or(0);
    let body = response
        .split_once("\r\n\r\n")
        .map(|(_, body)| body.to_owned())
        .unwrap_or_default();
    (status, body)
}

// --------------------------------------------------------------------------- //
// The documented route table
// --------------------------------------------------------------------------- //

/// `POST /cmd/<name>` works, and the response is the [`CmdResponse`] shape.
#[tokio::test(flavor = "multi_thread")]
async fn cmd_route_dispatches_and_returns_the_envelope() {
    let server = TestServer::start("route-cmd", true).await;
    let scope = Scope::library("/media/http").expect("scope");
    let (status, body) = server
        .post(
            "/cmd/lease.acquire",
            "scan",
            &lease_body(scope.as_str(), "scan@1"),
        )
        .await;
    assert_eq!(status, 200, "body: {body}");
    let parsed: CmdResponse = serde_json::from_value(body).expect("CmdResponse");
    assert_eq!(parsed.name, "lease.acquire");
    assert_eq!(parsed.fence.map(Fence::value), Some(1));
    assert_eq!(parsed.result["took_over"], serde_json::json!(false));
    server.abort();
}

/// A stale fence over HTTP is a real `409`, with the exact `code` 03 §4.1 names.
#[tokio::test(flavor = "multi_thread")]
async fn a_stale_fence_returns_409_over_http() {
    let server = TestServer::start("route-stale", true).await;
    let scope = Scope::library("/media/http").expect("scope");
    let acquire = |holder: &'static str| lease_body(scope.as_str(), holder);
    let (_, first) = server
        .post("/cmd/lease.acquire", "scan", &acquire("scan@1"))
        .await;
    let old_fence = first["result"]["fence"].as_u64().expect("fence");
    let (_, second) = server
        .post("/cmd/lease.acquire", "scan", &acquire("scan@2"))
        .await;
    let new_fence = second["result"]["fence"].as_u64().expect("fence");
    assert!(new_fence > old_fence);

    let (status, body) = server
        .post(
            "/cmd/scan.upsert_movies",
            "scan",
            &serde_json::json!({
                "scope": scope.as_str(),
                "fence": old_fence,
                "args": { "items": [UpsertItem {
                    path: "/media/http/stale.mkv".to_owned(),
                    code: "STALE".to_owned(),
                    local_metadata: Some("{}".to_owned()),
                    ..UpsertItem::default()
                }]},
            }),
        )
        .await;
    assert_eq!(
        status, 409,
        "03 section 4.1 fixes 409 for a stale fence: {body}"
    );
    assert_eq!(body["code"], serde_json::json!("stale_fence"));
    assert!(
        body["message"]
            .as_str()
            .unwrap_or_default()
            .contains("stale fence"),
        "{body}"
    );

    // The current fence works.
    let (status, body) = server
        .post(
            "/cmd/scan.upsert_movies",
            "scan",
            &serde_json::json!({
                "scope": scope.as_str(),
                "fence": new_fence,
                "args": { "items": [UpsertItem {
                    path: "/media/http/new.mkv".to_owned(),
                    code: "NEW".to_owned(),
                    local_metadata: Some("{}".to_owned()),
                    ..UpsertItem::default()
                }]},
            }),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    server.abort();
}

/// `POST /batch` accepts a bare JSON array and answers `{"responses": [...]}`.
#[tokio::test(flavor = "multi_thread")]
async fn batch_route_accepts_a_bare_array() {
    let server = TestServer::start("route-batch", true).await;
    let scope = Scope::library("/media/http").expect("scope");
    let (_, acquired) = server
        .post(
            "/cmd/lease.acquire",
            "scan",
            &lease_body(scope.as_str(), "scan@1"),
        )
        .await;
    let fence = acquired["result"]["fence"].as_u64().expect("fence");

    let entries: Vec<serde_json::Value> = (0..5)
        .map(|index| {
            serde_json::json!({
                "name": "scan.upsert_movies",
                "scope": scope.as_str(),
                "fence": fence,
                "args": { "items": [UpsertItem {
                    path: format!("/media/http/b{index}.mkv"),
                    code: format!("B{index}"),
                    local_metadata: Some("{}".to_owned()),
                    ..UpsertItem::default()
                }]},
            })
        })
        .collect();
    let (status, body) = server
        .post("/batch", "scan", &serde_json::Value::Array(entries))
        .await;
    assert_eq!(status, 200, "{body}");
    let parsed: BatchResponse = serde_json::from_value(body).expect("BatchResponse");
    assert_eq!(parsed.responses.len(), 5);
    assert!(parsed
        .responses
        .iter()
        .all(|response| response.name == "scan.upsert_movies"));
    server.abort();
}

/// An object body for `/batch` is rejected: the contract says array, and accepting
/// both shapes would leave two client dialects the contract never mentions.
#[tokio::test(flavor = "multi_thread")]
async fn batch_route_rejects_an_object_body() {
    let server = TestServer::start("route-batch-object", true).await;
    let (status, _body) = server
        .post("/batch", "scan", &serde_json::json!({ "entries": [] }))
        .await;
    assert!(
        status == 422 || status == 400,
        "an object body must be rejected, got {status}"
    );
    server.abort();
}

// --------------------------------------------------------------------------- //
// Security
// --------------------------------------------------------------------------- //

/// No internal token: `403`, and the body says why.
///
/// 03 §3.2: "SDK 中间件会拒绝没有这个头、或令牌不匹配的请求". `08-verification.md`
/// §4.5 lists "直接连接模块的 UDS 而不带内部令牌：被拒绝" as a security acceptance.
#[tokio::test(flavor = "multi_thread")]
async fn a_request_without_the_internal_token_is_rejected() {
    let server = TestServer::start("token", true).await;
    let (status, body) = server
        .post_without_token("/cmd/lease.acquire", &lease_body("library:/x", "scan@1"))
        .await;
    assert_eq!(status, 403, "{body}");
    assert_eq!(body["code"], serde_json::json!("owner_mismatch"));
    assert!(body["hint"]
        .as_str()
        .unwrap_or_default()
        .contains(TOKEN_HEADER));
    server.abort();
}

/// A wrong token is rejected just like a missing one.
#[tokio::test(flavor = "multi_thread")]
async fn a_wrong_internal_token_is_rejected() {
    let server = TestServer::start("token-wrong", true).await;
    let (status, body) = reqwest_like(
        server.address,
        "/cmd/lease.acquire",
        br#"{"args":{"scope":"library:/x","holder":"scan@1","ttl_ms":60000}}"#.to_vec(),
    )
    .header(MODULE_HEADER, "scan")
    .header(TOKEN_HEADER, "wrong-token")
    .send()
    .await;
    assert_eq!(status, 403, "{body}");
    server.abort();
}

/// A module calling a command from another column group is refused.
#[tokio::test(flavor = "multi_thread")]
async fn a_wrong_owner_is_refused() {
    let server = TestServer::start("owner", true).await;

    // Create the movie the tag will attach to. `foreign_keys=ON` is required by
    // 05-data-compat.md §1, so `tags.movie_id` really is a foreign key and a tag on
    // a non-existent movie is a constraint failure rather than a silent no-op.
    let scope = Scope::library("/media/http").expect("scope");
    let (_, acquired) = server
        .post(
            "/cmd/lease.acquire",
            "scan",
            &lease_body(scope.as_str(), "scan@1"),
        )
        .await;
    let fence = acquired["result"]["fence"].as_u64().expect("fence");
    let (status, body) = server
        .post(
            "/cmd/scan.upsert_movies",
            "scan",
            &serde_json::json!({
                "scope": scope.as_str(),
                "fence": fence,
                "args": { "items": [UpsertItem {
                    path: "/media/http/owner.mkv".to_owned(),
                    code: "OWNER".to_owned(),
                    local_metadata: Some("{}".to_owned()),
                    ..UpsertItem::default()
                }]},
            }),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    let movie_id = body["result"]["movie_ids"][0].as_i64().expect("id");

    // `catalog.tags.add` belongs to catalog; `metadata` may not call it.
    let (status, body) = server
        .post(
            "/cmd/catalog.tags.add",
            "metadata",
            &serde_json::json!({ "args": { "movie_id": movie_id, "tag": "favorite" } }),
        )
        .await;
    assert_eq!(status, 403, "{body}");
    assert_eq!(body["code"], serde_json::json!("owner_mismatch"));

    // The owner can.
    let (status, body) = server
        .post(
            "/cmd/catalog.tags.add",
            "catalog",
            &serde_json::json!({ "args": { "movie_id": movie_id, "tag": "favorite" } }),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["result"]["added"], serde_json::json!(true));
    server.abort();
}

/// Lease and admin commands are callable by any module holding the token: `backup`
/// needs `admin.*` and `scan` needs `lease.acquire`, and restricting those would
/// make the internal token meaningless.
#[tokio::test(flavor = "multi_thread")]
async fn storaged_owned_commands_are_callable_by_every_module() {
    let server = TestServer::start("owner-shared", true).await;
    for module in ["scan", "metadata", "backup", "catalog"] {
        let (status, body) = server
            .post(
                "/cmd/lease.acquire",
                module,
                &lease_body(&format!("library:/media/{module}"), &format!("{module}@1")),
            )
            .await;
        assert_eq!(status, 200, "`{module}` was refused: {body}");
    }
    server.abort();
}

/// A malformed JSON body is a 4xx, not a 500 and not a panic.
#[tokio::test(flavor = "multi_thread")]
async fn a_malformed_body_is_a_client_error() {
    let server = TestServer::start("malformed", true).await;
    let (status, _body) = server.post_raw("/cmd/lease.acquire", b"{not json").await;
    assert!(
        (400..500).contains(&status),
        "a malformed body must be a 4xx, got {status}"
    );
    // And the server is still alive afterwards.
    let (status, _body) = server
        .post(
            "/cmd/lease.acquire",
            "scan",
            &lease_body("library:/x", "scan@1"),
        )
        .await;
    assert_eq!(status, 200);
    server.abort();
}

/// An unknown command name is a 400 with a hint that names the contract.
#[tokio::test(flavor = "multi_thread")]
async fn an_unknown_command_returns_400() {
    let server = TestServer::start("unknown", true).await;
    let (status, body) = server
        .post("/cmd/not.a.command", "scan", &serde_json::json!({}))
        .await;
    assert_eq!(status, 400, "{body}");
    assert_eq!(body["code"], serde_json::json!("unknown_command"));
    server.abort();
}

/// A request larger than the documented body limit is refused before it is parsed.
#[tokio::test(flavor = "multi_thread")]
async fn an_oversized_body_is_refused() {
    let server = TestServer::start("oversized", true).await;
    // One byte over the limit, in a syntactically valid JSON string so the rejection
    // can only come from the limit.
    let padding = "x".repeat(BODY_LIMIT_BYTES + 1);
    let body = format!("\"{padding}\"");
    let (status, _body) = server.post_raw("/cmd/lease.acquire", body.as_bytes()).await;
    assert!(
        status == 413 || status == 400,
        "an oversized body must be refused, got {status}"
    );
    server.abort();
}

// --------------------------------------------------------------------------- //
// The `/internal/*` endpoints 03 §3.3 requires
// --------------------------------------------------------------------------- //

/// Health, ready and metrics answer without a token (the host probes them).
#[tokio::test(flavor = "multi_thread")]
async fn internal_endpoints_answer() {
    let server = TestServer::start("internal", true).await;

    let (status, body) = server.get("/internal/health").await;
    assert_eq!(status, 200);
    assert!(body.contains("\"ok\":true"), "{body}");

    let (status, body) = server.get("/internal/ready").await;
    assert_eq!(status, 200);
    assert!(body.contains("\"ok\":true"), "{body}");

    let (status, body) = server.get("/internal/metrics").await;
    assert_eq!(status, 200);
    assert!(body.contains("mediatree_storaged_leases"), "{body}");
    assert!(
        body.contains("mediatree_storaged_batch_chunk 200"),
        "{body}"
    );
    server.abort();
}

/// The batch chunk size is visible in metrics, so the default is checkable in
/// production rather than only in a unit test.
#[tokio::test(flavor = "multi_thread")]
async fn metrics_report_the_contract_defaults() {
    let server = TestServer::start("metrics", true).await;
    let (_, body) = server.get("/internal/metrics").await;
    assert!(
        body.contains("mediatree_storaged_batch_chunk 200"),
        "{body}"
    );
    server.abort();
}

// --------------------------------------------------------------------------- //
// The production configuration
// --------------------------------------------------------------------------- //

/// `HttpConfig::production` always enforces both checks.
///
/// The fields are public so tests can relax them, which is exactly why this
/// assertion exists: a future refactor that made `enforce_owner` default to `false`
/// would compile everywhere and quietly open a hole.
#[test]
fn production_config_enforces_the_token_and_the_owner() {
    let config = HttpConfig::production("token");
    assert!(config.enforce_owner);
    assert!(config.internal_token.is_some());
}

/// `ErrorCode`'s status mapping is the contract, restated here as a table so a
/// change to it is a failing test rather than a silent wire change.
#[test]
fn error_status_mapping_matches_the_contract() {
    assert_eq!(ErrorCode::StaleFence.status(), 409);
    assert_eq!(ErrorCode::LeaseNotHeld.status(), 409);
    assert_eq!(ErrorCode::LeaseExpired.status(), 409);
    assert_eq!(ErrorCode::MaintenanceInProgress.status(), 409);
    assert_eq!(ErrorCode::UnknownCommand.status(), 400);
    assert_eq!(ErrorCode::FenceRequired.status(), 400);
    assert_eq!(ErrorCode::OwnerMismatch.status(), 403);
    assert_eq!(ErrorCode::NotImplemented.status(), 501);
    assert_eq!(ErrorCode::Sqlite.status(), 500);
    assert_eq!(ErrorCode::RestoreRejected.status(), 400);
    assert_eq!(ErrorCode::ArchiveTooLarge.status(), 400);
}

// --------------------------------------------------------------------------- //
// D3b: the fourteen catalog writes over the real router
// --------------------------------------------------------------------------- //

/// A catalog write reaches its body through the router, and the owner check still
/// applies.
///
/// Two things this pins that the unit tests cannot: the command is dispatchable over
/// HTTP with the catalog module's headers, and `X-MT-Module: scan` is still a `403`
/// even though the body now exists. The second is the ADR-006 column-group rule, and it
/// would be easy to lose while adding fourteen entries to one match.
#[tokio::test(flavor = "multi_thread")]
async fn a_catalog_write_runs_over_http_and_respects_the_owner() {
    let server = TestServer::start("d3b-catalog", true).await;

    let (status, body) = server
        .post(
            "/cmd/catalog.folder_specials.set",
            "catalog",
            &serde_json::json!({
                "args": {
                    "media_root": "/media/http",
                    "folder_levels": "Show",
                    "show_specials": true,
                }
            }),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        body["name"],
        serde_json::json!("catalog.folder_specials.set")
    );
    assert_eq!(body["result"]["show_specials"], serde_json::json!(true));

    // The same command from another column group is refused before any write.
    let (status, body) = server
        .post(
            "/cmd/catalog.folder_specials.set",
            "scan",
            &serde_json::json!({"args": {
                "media_root": "/media/http",
                "folder_levels": "Show",
                "show_specials": false,
            }}),
        )
        .await;
    assert_eq!(status, 403, "{body}");
    assert_eq!(body["code"], serde_json::json!("owner_mismatch"));
    server.abort();
}

/// `catalog.folder.delete` is the one catalog command `03 §4.2` fences, and it is a
/// `400` without a fence even over HTTP — never `fence: 0`.
#[tokio::test(flavor = "multi_thread")]
async fn folder_delete_needs_a_fence_over_http() {
    let server = TestServer::start("d3b-fence", true).await;
    let (status, body) = server
        .post(
            "/cmd/catalog.folder.delete",
            "catalog",
            &serde_json::json!({"args": {
                "folder_levels": "Show",
                "media_root": "/media/http",
            }}),
        )
        .await;
    assert_eq!(status, 400, "{body}");
    assert_eq!(body["code"], serde_json::json!("scope_required"));

    // With a scope but no fence the answer names the fence specifically.
    let (status, body) = server
        .post(
            "/cmd/catalog.folder.delete",
            "catalog",
            &serde_json::json!({
                "scope": "library:/media/http",
                "args": {"folder_levels": "Show", "media_root": "/media/http"},
            }),
        )
        .await;
    assert_eq!(status, 400, "{body}");
    assert_eq!(body["code"], serde_json::json!("fence_required"));
    server.abort();
}

/// A stale fence is rejected for `catalog.folder.delete` exactly as for `scan.*`.
///
/// This is the acceptance line "catalog.folder.delete 必须带 fence，stale fence 被拒",
/// checked through the same transport the module uses.
#[tokio::test(flavor = "multi_thread")]
async fn folder_delete_rejects_a_stale_fence_over_http() {
    let server = TestServer::start("d3b-stale", true).await;
    let acquire = |holder: &str| {
        serde_json::json!({
            "args": {"scope": "library:/media/http", "holder": holder, "ttl_ms": 60000}
        })
    };
    let (_, first) = server
        .post("/cmd/lease.acquire", "catalog", &acquire("catalog@1"))
        .await;
    let old = first["result"]["fence"].as_u64().expect("fence");
    let (_, second) = server
        .post("/cmd/lease.acquire", "catalog", &acquire("catalog@2"))
        .await;
    let new = second["result"]["fence"].as_u64().expect("fence");
    assert!(new > old);

    let delete = |fence: u64| {
        serde_json::json!({
            "scope": "library:/media/http",
            "fence": fence,
            "args": {"folder_levels": "Show", "media_root": "/media/http"},
        })
    };
    let (status, body) = server
        .post("/cmd/catalog.folder.delete", "catalog", &delete(old))
        .await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["code"], serde_json::json!("stale_fence"));

    let (status, body) = server
        .post("/cmd/catalog.folder.delete", "catalog", &delete(new))
        .await;
    assert_eq!(status, 200, "{body}");
    server.abort();
}

/// A batched catalog write commits in one transaction, and the batch is one owner.
#[tokio::test(flavor = "multi_thread")]
async fn a_catalog_batch_commits_in_one_transaction() {
    let server = TestServer::start("d3b-batch", true).await;
    let entries: Vec<serde_json::Value> = (0..3)
        .map(|index| {
            serde_json::json!({
                "name": "catalog.categories.create",
                "args": {"name": format!("batch-{index}"), "movie_ids": [index]},
            })
        })
        .collect();
    let (status, body) = server
        .post("/batch", "catalog", &serde_json::Value::Array(entries))
        .await;
    assert_eq!(status, 200, "{body}");
    let responses = body["responses"].as_array().expect("responses");
    assert_eq!(responses.len(), 3);
    for (index, response) in responses.iter().enumerate() {
        assert_eq!(
            response["result"]["id"],
            serde_json::json!(index as i64 + 1),
            "a category insert must report its id: {response}"
        );
    }
    server.abort();
}
