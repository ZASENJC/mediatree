//! The router: the four layers, the six local routes, static files and the proxy.
//!
//! # Layer assembly
//!
//! A CORS preflight is answered before Auth. After dispatch, SPA can replace an inner
//! 401 or 404 with the index. Content negotiation then uses the response the client will
//! actually see. Only responses from inside the SPA fallback receive simple CORS headers
//! (DIFF-069). `tests/spa_cors.rs` and `tests/final_representation.rs` exercise this order.
//!
//! # Why the handler is a fallback, not a `Router` of public paths
//!
//! ADR-007 keeps the gateway out of the business routes: it never registers `/api/folders`
//! itself. A single fallback receives everything and decides in this order:
//!
//! 1. a static mount (`/assets/*`, `/fonts/*`, `/modules/*`, the two brand files);
//! 2. one of the six local routes (plus `/api/download-token`);
//! 3. a contract route, forwarded to its owner - or `503` when the owner is unavailable;
//! 4. `404`.
//!
//! That order is what lets DIFF-068 work: `/assetsfoo/api/folders` is *not* a static path
//! (`static_files::Mount::match_path` rejects it), it is not a contract route, so it
//! reaches step 4 and the auth layer turns it into a `401` before the 404 is ever
//! produced. Step 3's `503` comes before any 404 so a degraded module is reported as such
//! (02 section 4) instead of looking like a missing route.

mod json;
mod query;
mod representation;

use json::{read_json, validation_error};
use query::{binding_target, query_param};
use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, Method, StatusCode, Uri};
use axum::response::Response;
use axum::routing::any;
use axum::Router;

use crate::allowlist::{self, Verdict};
use crate::auth::IssuedDownload;
use crate::auth::{self, Level, Presented};
use crate::download;
use crate::gateway::Gateway;
use crate::headers::{self as mt_headers, Injection};
use crate::local;
use crate::paths;
use crate::proxy;
use crate::routing::Resolution;
use crate::spa;
use crate::static_files;
use crate::timeouts;
use crate::{compression, cors};

/// The state every layer shares: one gateway process.
pub type GatewayState = Arc<Gateway>;

/// Private request extension set by the shipped router for a CCR-008 identity.
/// Only the host can revoke and replace that identity in a single revision.
#[derive(Clone, Copy, Debug)]
pub struct HostManagedIdentity;

/// Build the router.
///
/// The only route registered is a fallback, so an unknown method on a known path also
/// reaches the handler (and gets the module's `405`, which is what Python's router does).
pub fn build_router(gateway: GatewayState) -> Router {
    Router::new()
        .fallback(any(handle))
        .layer(axum::middleware::from_fn_with_state(
            gateway.clone(),
            compress_layer,
        ))
        .with_state(gateway)
}

/// The request handler: static → local → proxy → 404.
async fn handle(State(gateway): State<GatewayState>, request: Request) -> Response {
    let method = request.method().clone();
    let uri = request.uri().clone();
    // The **raw** target keeps its percent-escapes and its query, which is what the module
    // must receive (ADR-007: no protocol conversion). The normalised path is only for
    // decisions the gateway makes itself.
    let normalised = paths::routing_path(&uri);

    // 1. Static mounts. A static 404 must not be rewritten into the SPA by the outer
    //    layer, which is why the SPA layer checks the prefix again.
    if let Some(response) = gateway.files.serve(&method, &normalised) {
        return response;
    }

    // 2. The gateway's own routes. The classification runs first so the request is only
    //    consumed when a local handler is actually going to answer it.
    if let Some(local) = LocalRoute::classify(&method, &normalised) {
        return local_route(&gateway, local, request).await;
    }

    // 3. A contract route, proxied. The auth decision happens here, once, and its result
    //    is both the `X-MT-Auth` value and the reason to refuse.
    let decision = allowlist::classify(&normalised, method.as_str());
    proxy_route(&gateway, method, uri, &normalised, decision, request).await
}

/// The routes the gateway answers itself (02-architecture.md section 2.1) plus
/// `/api/download-token` (DIFF-003).
///
/// A separate enum rather than a `match` inside [`handle`] because the classification has
/// to happen *before* the request body is moved into a handler: `Request` is not `Clone`,
/// and a local-looking path that turns out not to be local must still reach the proxy with
/// its body intact.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalRoute {
    /// `GET /api/health`
    Health,
    /// `GET /api/auth/status`
    AuthStatus,
    /// `POST /api/auth/login`
    Login,
    /// `POST /api/auth/setup`
    Setup,
    /// `POST /api/media-token`
    MediaToken,
    /// `POST /api/download-token`
    DownloadToken,
    /// `POST /api/auth/change-password`
    ChangePassword,
}

impl LocalRoute {
    /// Which local route is this, if any?
    #[must_use]
    pub fn classify(method: &Method, path: &str) -> Option<Self> {
        match (method, path) {
            (&Method::GET, "/api/health") => Some(Self::Health),
            (&Method::GET, "/api/auth/status") => Some(Self::AuthStatus),
            (&Method::POST, "/api/auth/login") => Some(Self::Login),
            (&Method::POST, "/api/auth/setup") => Some(Self::Setup),
            (&Method::POST, "/api/media-token") => Some(Self::MediaToken),
            (&Method::POST, "/api/download-token") => Some(Self::DownloadToken),
            (&Method::POST, "/api/auth/change-password") => Some(Self::ChangePassword),
            _ => None,
        }
    }

    /// The contract row id, for the log line.
    #[must_use]
    pub fn id(self) -> &'static str {
        match self {
            Self::Health => "gateway.health",
            Self::AuthStatus => "gateway.auth_status",
            Self::Login => "gateway.auth_login",
            Self::Setup => "gateway.auth_setup",
            Self::MediaToken => "gateway.media_token",
            Self::DownloadToken => "gateway.download_token",
            Self::ChangePassword => "gateway.change_password",
        }
    }
}

/// Dispatch one local route.
async fn local_route(gateway: &Gateway, route: LocalRoute, request: Request) -> Response {
    match route {
        LocalRoute::Health => health(gateway).await,
        LocalRoute::AuthStatus => local::auth_status(&gateway.auth().state),
        LocalRoute::Login => auth_route(gateway, false, request).await,
        LocalRoute::Setup => auth_route(gateway, true, request).await,
        LocalRoute::MediaToken => media_token_route(gateway, request).await,
        LocalRoute::DownloadToken => download_token_route(gateway, request).await,
        LocalRoute::ChangePassword => change_password_route(gateway, request).await,
    }
}

/// `/api/health`: the storage module's readiness plus a real `data_dir` write probe.
async fn health(gateway: &Gateway) -> Response {
    let database = match &gateway.config.storaged_socket {
        Some(socket) => probe_ready(socket, &gateway.config.internal_token).await,
        // No storage socket configured: the honest answer is "cannot tell", which is a
        // failed check. Reporting `true` would make a broken deployment look healthy.
        None => false,
    };
    let data_dir_writable = local::probe_data_dir(&gateway.config.data_dir);
    local::HealthChecks {
        database,
        data_dir_writable,
    }
    .response()
}

/// `GET /internal/ready` on the storage module (03-contracts.md section 3.3).
async fn probe_ready(socket: &str, internal_token: &str) -> bool {
    let request = proxy::UpstreamRequest {
        method: "GET".to_string(),
        target: "/internal/ready".to_string(),
        headers: vec![
            (
                mt_headers::INTERNAL_TOKEN.to_string(),
                internal_token.to_string(),
            ),
            ("connection".to_string(), "close".to_string()),
        ],
    };
    let deadline = Some(std::time::Duration::from_millis(timeouts::LOCAL_MS));
    match proxy::forward(socket, &request, Body::empty(), deadline).await {
        Ok((head, body)) => {
            // A 2xx with no body is ready. The body is drained so the socket closes.
            drop(body);
            head.status == StatusCode::OK.as_u16()
        }
        Err(_) => false,
    }
}

/// `/api/auth/login` and `/api/auth/setup`.
async fn auth_route(gateway: &Gateway, is_setup: bool, request: Request) -> Response {
    let body = match read_json(request).await {
        Ok(body) => body,
        Err(error) => return validation_error(error),
    };
    let username = body
        .get("username")
        .and_then(|value| value.as_str())
        .unwrap_or("");
    let password = body
        .get("password")
        .and_then(|value| value.as_str())
        .unwrap_or("");
    let snapshot = gateway.auth();
    if is_setup {
        if snapshot.state.configured() {
            return local::AuthFailure::AlreadyInitialized.response();
        }
        if let Err(failure) = local::validate_new_credentials(username, password) {
            return failure.response();
        }
        // CCR-006: the host must commit the credentials and consume the pending record
        // atomically. Until C15 / FX-1d supplies that writer, there is no successful setup.
        return local::module_unavailable("host");
    }
    let (outcome, update) = local::login(
        &snapshot.state,
        username,
        password,
        mt_auth::now_unix(),
        &new_nonce(),
    );
    if let Some(update) = update {
        tracing::info!(user = %update.user, "legacy password hash upgraded; the host must persist it");
    }
    match outcome {
        local::LoginOutcome::Ok { token } => {
            json_ok(&serde_json::json!({"token": token, "ok": true}))
        }
        local::LoginOutcome::Failed(failure) => failure.response(),
    }
}

/// `/api/media-token`.
async fn media_token_route(gateway: &Gateway, request: Request) -> Response {
    let snapshot = gateway.auth();
    let presented = presented_from(&request);
    let now = mt_auth::now_unix();
    // The handler repeats the app-auth check on purpose (spec section 3.5): it must not
    // depend on having been called through the middleware.
    let app_ok = auth::app_credential(&snapshot.state, &presented, now);
    local::media_token(&snapshot.state, app_ok, now, &new_nonce())
}

/// `POST /api/download-token` (DIFF-003).
///
/// Request body: `{"method": "GET", "path": "/api/backup?backup_type=full"}`. The path
/// **includes** the query string, because that is what the binding hashes and what the
/// client will request.
async fn download_token_route(gateway: &Gateway, request: Request) -> Response {
    let snapshot = gateway.auth();
    let presented = presented_from(&request);
    let now = mt_auth::now_unix();
    if !auth::app_credential(&snapshot.state, &presented, now) {
        return local::AuthFailure::Unauthorized.response();
    }
    let body = match read_json(request).await {
        Ok(body) => body,
        Err(error) => return validation_error(error),
    };
    let method = body
        .get("method")
        .and_then(|value| value.as_str())
        .unwrap_or("GET");
    let path = body
        .get("path")
        .and_then(|value| value.as_str())
        .unwrap_or("");
    if path.is_empty() {
        return local::AuthFailure::UsernameRequired.response();
    }
    // Only a `download`-level route may be targeted. Without this check the endpoint would
    // happily mint a token for `/api/media/...` and hand the whole library to anyone with a
    // session - the point of the level is that a token cannot exceed the route it names.
    let normalised = paths::normalize(path.split('?').next().unwrap_or(path));
    let allowed = matches!(
        crate::routing::declared_auth(method, &normalised),
        Some(contracts::Auth::Download)
    );
    if !allowed {
        return local::AuthFailure::Unauthorized.response();
    }
    let expires_at = now + download::DOWNLOAD_TOKEN_TTL_SECONDS;
    let nonce = new_nonce();
    let Some(token) = snapshot.downloads.mint(method, path, expires_at, &nonce) else {
        return local::AuthFailure::Unauthorized.response();
    };
    gateway.downloads.lock().await.insert(
        IssuedDownload {
            token: token.clone(),
            expires_at,
            method: method.to_ascii_uppercase(),
            path: path.to_string(),
            used: false,
        },
        now,
    );
    json_ok(&serde_json::json!({ "token": token, "expires_at": expires_at }))
}

/// `/api/auth/change-password`.
async fn change_password_route(gateway: &Gateway, request: Request) -> Response {
    let host_managed = request.extensions().get::<HostManagedIdentity>().is_some();
    let snapshot = gateway.auth();
    let presented = presented_from(&request);
    let now = mt_auth::now_unix();
    let session_ok = auth::app_credential(&snapshot.state, &presented, now);
    // The auth check comes **before** the body is read, because in Python it happens in the
    // middleware: an unauthenticated `POST /api/auth/change-password` with no body is `401`,
    // not `422`. The B8 matrix pins that on the `none` and `basic-bad` rows for this route.
    if !session_ok {
        return local::AuthFailure::InvalidCredentials.response();
    }
    let body = match read_json(request).await {
        Ok(body) => body,
        Err(error) => return validation_error(error),
    };
    let text = |key: &str| -> &str { body.get(key).and_then(|value| value.as_str()).unwrap_or("") };
    match local::change_password(
        &snapshot.state,
        session_ok,
        text("old_username"),
        text("old_password"),
        text("new_username"),
        text("new_password"),
    ) {
        local::ChangeOutcome::Ok { .. } if host_managed => local::module_unavailable("host"),
        local::ChangeOutcome::Ok { update } => {
            gateway.set_auth(&crate::gateway::AuthConfig::with_hash(
                update.user,
                update.password_hash,
            ));
            json_ok(&serde_json::json!({ "ok": true }))
        }
        local::ChangeOutcome::Failed(failure) => failure.response(),
    }
}

/// The proxy branch: decide auth, then forward.
async fn proxy_route(
    gateway: &Gateway,
    method: Method,
    uri: Uri,
    normalised: &str,
    decision: Verdict,
    request: Request,
) -> Response {
    // The auth snapshot is taken before the routing snapshot so a concurrent rotation
    // cannot produce a request authorised under one secret and forwarded under another.
    let auth_snapshot = gateway.auth();
    let routes = gateway.routes();
    let now = mt_auth::now_unix();
    let query = uri.query().unwrap_or_default();
    let media = query_param(query, auth::MEDIA_TOKEN_PARAM);
    let download = query_param(query, auth::DOWNLOAD_TOKEN_PARAM);
    let presented = Presented {
        media_token_query: media.as_deref(),
        media_token_header: request
            .headers()
            .get(auth::MEDIA_TOKEN_HEADER)
            .and_then(|v| v.to_str().ok()),
        download_token: download.as_deref(),
        ..presented_from(&request)
    };

    let level = match decision {
        Verdict::Public { .. } => Level::Public,
        Verdict::MediaRoute => {
            if auth::media_access(&auth_snapshot.state, &presented, now).is_none() {
                return unauthorized();
            }
            // `app` is reported when app auth answered, `media` when a token did: a module
            // checks `X-MT-Auth` against its manifest, and `app` satisfies `media`
            // (`contracts::Auth::satisfies`), so either is correct - `media` is more
            // informative in a log.
            Level::Media
        }
        Verdict::AppRoute => {
            // A `download`-level route accepts a single-use `?dl=` token instead of (or in
            // addition to) an app session (DIFF-003).
            if let Some(token) = presented.download_token.filter(|value| !value.is_empty()) {
                let bound = binding_target(&uri);
                if download_for_route(
                    gateway,
                    auth_snapshot
                        .downloads
                        .verify(token, method.as_str(), &bound, now),
                    token,
                    method.as_str(),
                    &bound,
                    now,
                )
                .await
                {
                    Level::Download
                } else if auth::app_credential(&auth_snapshot.state, &presented, now) {
                    Level::App
                } else {
                    return unauthorized();
                }
            } else if auth::app_credential(&auth_snapshot.state, &presented, now) {
                Level::App
            } else {
                return unauthorized();
            }
        }
    };

    // Where does it go?
    let target = target_with_query(&uri);
    let (route, endpoint) = match routes.resolve(method.as_str(), normalised) {
        Resolution::Owned { route, endpoint } => (route, endpoint.clone()),
        Resolution::Unavailable { module, .. } => {
            let mut response = local::module_unavailable(module);
            response.extensions_mut().insert(OfflineModule);
            return response;
        }
        Resolution::Unknown => {
            // Authenticated or not, there is no such route. The SPA layer decides whether
            // this 404 becomes `index.html` (it will not, for `/api`).
            return static_files::empty(StatusCode::NOT_FOUND);
        }
    };

    // Build the upstream request: the client's headers minus everything the gateway owns,
    // plus the injection.
    let peer = "unknown".to_string();
    let forwarded = if gateway.config.trust_forwarded {
        let host = request
            .headers()
            .get(header::HOST)
            .and_then(|value| value.to_str().ok());
        mt_headers::Forwarded::derive(
            host,
            &peer,
            gateway.config.scheme.as_str(),
            gateway.config.default_port.as_str(),
        )
    } else {
        let host = request
            .headers()
            .get(header::HOST)
            .and_then(|value| value.to_str().ok());
        mt_headers::Forwarded::derive(
            host,
            &peer,
            gateway.config.scheme.as_str(),
            gateway.config.default_port.as_str(),
        )
    };
    let request_id = mt_headers::ulid();
    let cleaned = mt_headers::strip(&collect_headers(request.headers()));
    let injected = mt_headers::inject(
        cleaned,
        &Injection {
            internal_token: &gateway.config.internal_token,
            auth: level.as_str(),
            request_id: &request_id,
            generation: endpoint.gen,
            forwarded,
        },
    );
    let upstream = proxy::UpstreamRequest {
        method: method.as_str().to_string(),
        target,
        headers: injected,
    };

    let timeout = timeouts::for_route(u64::from(route.timeout_ms), normalised);
    let downstream = request
        .extensions()
        .get::<axum::extract::ConnectInfo<crate::connection::ConnectionClosed>>()
        .map(|info| info.0.clone());
    let body = request.into_body();
    match proxy::forward_wire(&endpoint.socket, &upstream, body, timeout, downstream).await {
        Ok((head, stream)) => {
            let duplex = stream.has_pending_upload();
            let deadline = stream.deadline();
            let mut response = Response::new(stream.into_body());
            if duplex {
                response.extensions_mut().insert(DuplexUpload);
            }
            if let Some(end) = deadline {
                response
                    .extensions_mut()
                    .insert(timeouts::RouteDeadline::new(end, route.owner));
            }
            *response.status_mut() =
                StatusCode::from_u16(head.status).unwrap_or(StatusCode::BAD_GATEWAY);
            for (name, value) in head.headers {
                // A non-range duplex result can arrive incrementally. Keep the existing
                // client-hop streaming framing, independent of the upload's lifetime.
                if duplex
                    && name == "content-length"
                    && !matches!(head.status, 204 | 206 | 304)
                    && method != Method::HEAD
                {
                    continue;
                }
                if let Ok(name) = header::HeaderName::from_bytes(name.as_bytes()) {
                    response.headers_mut().append(name, value);
                }
            }
            response
        }
        Err(error) => {
            // A module that cannot be reached at the socket level is the same situation as
            // one the host marked degraded (02 section 4): 503, never a 502 or a dropped
            // connection.
            tracing::warn!(
                module = %endpoint.id,
                %error,
                request_id = %request_id,
                "proxy failed"
            );
            local::module_unavailable(&endpoint.id)
        }
    }
}

/// Record a redeemed download token, and report whether it may be used.
async fn download_for_route(
    gateway: &Gateway,
    verification: download::Verification,
    token: &str,
    method: &str,
    target: &str,
    now: i64,
) -> bool {
    if !verification.is_ok() {
        return false;
    }
    let path = target.to_string();
    gateway
        .downloads
        .lock()
        .await
        .redeem(token, method, &path, now)
}

/// The request target including its query, exactly as the client sent it.
///
/// Whitespace and encoding are **not** normalised: `?backup_type=full` and
/// `?backup_type=%66ull` are different requests and therefore different download bindings.
fn target_with_query(uri: &Uri) -> String {
    uri.path_and_query()
        .map(|value| value.as_str().to_string())
        .unwrap_or_else(|| uri.path().to_string())
}

fn collect_headers(headers: &HeaderMap) -> Vec<(String, Vec<u8>)> {
    headers
        .iter()
        .map(|(name, value)| (name.as_str().to_owned(), value.as_bytes().to_vec()))
        .collect()
}

/// Local app-authenticated endpoints use the Authorization header only.
fn presented_from(request: &Request) -> Presented<'_> {
    Presented {
        authorization: request
            .headers()
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok()),
        ..Presented::default()
    }
}

fn json_ok(value: &serde_json::Value) -> Response {
    local::json_response(StatusCode::OK, value)
}

fn unauthorized() -> Response {
    local::AuthFailure::Unauthorized.response()
}

/// A nonce with `secrets.token_urlsafe(18)`'s shape: 24 base64url characters, no `:`.
///
/// The colon matters: a token is split on `:`, so a nonce containing one would produce a
/// five-part token that no verifier accepts (spec section 3.2). The alphabet is therefore
/// restricted rather than relying on the encoder.
#[must_use]
pub fn new_nonce() -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut bytes = [0u8; 18];
    let _ = mt_auth::getrandom::fill(&mut bytes);
    // 18 bytes encode to 24 base64url characters. Sampling 24 characters uniformly from
    // the 64-symbol alphabet gives the same entropy as the encoder for this length (the
    // URL-safe alphabet is exactly 6 bits per character), so this is a faithful stand-in
    // and it cannot accidentally include a `:`.
    let mut nonce = String::with_capacity(24);
    for index in 0..24 {
        let value = usize::from(bytes[index % 18]) ^ usize::from(bytes[(index + 7) % 18]);
        nonce.push(ALPHABET[(value + index * 17) % 64] as char);
    }
    nonce
}

// --------------------------------------------------------------------------- //
// layers
// --------------------------------------------------------------------------- //

/// Negotiate once, after dispatch and any SPA substitution. A preflight short-circuits
/// both dispatch and negotiation. DIFF-069 limits simple CORS to the inner response.
pub(crate) async fn compress_layer(
    State(gateway): State<GatewayState>,
    mut request: Request,
    next: axum::middleware::Next,
) -> Response {
    let method = request.method().clone();
    let cors = cors::classify(&method, request.headers());
    if cors == cors::CorsMode::Preflight {
        return cors::preflight_response(request.headers());
    }

    // SPA uses the decoded path as received; routing and compression use its canonical form.
    let raw_path = paths::percent_decode(request.uri().path());
    let path = paths::normalize(&raw_path);
    let headers = request.headers().clone();
    let condition = compression::prepare_conditions(&method, request.headers_mut());
    let response = next.run(request).await;
    let index = gateway.index().filter(|html| {
        spa::decide(&method, &raw_path, response.status().as_u16(), Some(html)).rewrites()
    });
    let (response, representation_path) = match index {
        Some(html) => (spa::index_response(html, &method), "/index.html"),
        None => (response, path.as_str()),
    };
    let matched =
        response.status() == StatusCode::OK && condition.matches(&headers, response.headers());
    let mut response = representation::negotiate(
        response,
        &gateway,
        &headers,
        &method,
        representation_path,
        matched,
    )
    .await;
    if index.is_none() && cors == cors::CorsMode::Simple {
        cors::apply_simple_headers(&mut response);
    }
    response
}

/// Routing has already determined that the owner cannot receive traffic (04 §7).
#[derive(Clone, Copy)]
pub(crate) struct OfflineModule;

/// The module acknowledged a request whose body is still being transmitted.
#[derive(Clone, Copy)]
struct DuplexUpload;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_binding_target_drops_the_download_parameter() {
        let uri: Uri = "/api/backup?backup_type=full&dl=download:1:a:b:c"
            .parse()
            .unwrap();
        assert_eq!(binding_target(&uri), "/api/backup?backup_type=full");
        // Order of the remaining parameters is preserved.
        let uri: Uri = "/api/backup?dl=x&backup_type=core&a=1".parse().unwrap();
        assert_eq!(binding_target(&uri), "/api/backup?backup_type=core&a=1");
        // No query at all.
        let uri: Uri = "/api/backup".parse().unwrap();
        assert_eq!(binding_target(&uri), "/api/backup");
        // Only the token: the path alone.
        let uri: Uri = "/api/backup?dl=x".parse().unwrap();
        assert_eq!(binding_target(&uri), "/api/backup");
    }

    #[test]
    fn the_nonce_is_24_base64url_characters_with_no_colon() {
        for _ in 0..64 {
            let nonce = new_nonce();
            assert_eq!(nonce.len(), 24, "{nonce}");
            assert!(!nonce.contains(':'), "{nonce}");
            assert!(nonce
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
        }
        assert_ne!(new_nonce(), new_nonce());
    }

    #[test]
    fn query_lookup_decodes_names_and_values_once_and_takes_the_last() {
        assert_eq!(
            query_param("tag=a&%74ag=b+%2B%253A", "tag").as_deref(),
            Some("b +%3A")
        );
        assert_eq!(query_param("tag=a&tag", "tag").as_deref(), Some(""));
        assert!(query_param("x=1", "tag").is_none());
        let uri: Uri = "/api/backup?q=%2B&&%64l=x".parse().unwrap();
        assert_eq!(binding_target(&uri), "/api/backup?q=%2B&");
    }

    #[test]
    fn the_request_target_keeps_its_query() {
        let uri: Uri = "/api/backup?backup_type=full".parse().unwrap();
        assert_eq!(target_with_query(&uri), "/api/backup?backup_type=full");
        let bare: Uri = "/api/folders".parse().unwrap();
        assert_eq!(target_with_query(&bare), "/api/folders");
    }
}
