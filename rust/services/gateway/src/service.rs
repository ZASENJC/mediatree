//! The router. One fallback handler receives every request and decides in this order:
//! static file, access, which route it is, then a local answer or the owning module.
//!
//! Access comes before "does this route exist", like in Python: a stranger learns nothing
//! from the difference between `404` and `401`. The layer around the handler answers CORS
//! preflights, applies the SPA fallback and negotiates the representation, in that order.

mod forward;
mod json;
mod json_error;
mod query;
mod representation;

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{header, request::Parts, HeaderMap, HeaderValue, StatusCode, Uri};
use axum::response::Response;
use axum::routing::any;
use axum::Router;
use contracts::Route;
use serde_json::{json, Value};

use crate::allowlist::{self, Verdict};
use crate::auth::{self, DOWNLOAD_TOKEN_PARAM, MEDIA_TOKEN_HEADER, MEDIA_TOKEN_PARAM};
use crate::client::{is_private, Client};
use crate::download;
use crate::gateway::{AuthPhase, AuthSnapshot, Gateway};
use crate::routing::{self, Lookup};
use crate::static_files::{self, Mount};
use crate::{compression, cors, headers, local, paths, proxy, spa, timeouts};
use query::{binding_target, query_param};

/// The state every request shares.
pub type GatewayState = Arc<Gateway>;

/// Build the public router. It answers nothing under `/internal`.
pub fn build_router(gateway: GatewayState) -> Router {
    Router::new()
        .fallback(any(handle))
        .layer(axum::middleware::from_fn_with_state(
            gateway.clone(),
            compress_layer,
        ))
        .with_state(gateway)
}

async fn handle(State(gateway): State<GatewayState>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let path = paths::routing_path(&parts.uri);
    if Mount::match_path(&path).is_some() {
        return static_file(&gateway, parts, path).await;
    }
    let config = &gateway.config;
    let client = Client::of(
        &parts,
        &config.trusted_proxies,
        &config.scheme,
        &config.default_port,
    );
    notice_unknown_proxy(&gateway, &parts.headers, &client);
    let auth = gateway.auth.load_full();
    if let Err(refusal) = check_access(&gateway, &auth, &parts, &path, &client).await {
        return *refusal;
    }
    match routing::lookup(parts.method.as_str(), &path) {
        Lookup::Found(route) if route.owner == "gateway" => {
            answer(&gateway, route, &parts, body, &client).await
        }
        Lookup::Found(route) => forward::forward(&gateway, route, parts, body, client, auth).await,
        Lookup::WrongMethod(allow) => static_files::method_not_allowed(allow),
        Lookup::TrailingSlash => without_trailing_slash(&parts.uri),
        Lookup::Unknown => static_files::empty(StatusCode::NOT_FOUND),
    }
}

/// Say once that a proxy seems to be in front of the gateway without being configured.
fn notice_unknown_proxy(gateway: &Gateway, headers: &HeaderMap, client: &Client) {
    let Some(address) = client.address.filter(|address| is_private(*address)) else {
        return;
    };
    if gateway.config.trusted_proxies.is_empty()
        && headers.contains_key(crate::headers::FORWARDED_FOR)
    {
        gateway.proxy_notice.call_once(|| {
            tracing::warn!(
                "收到来自 {address} 的转发请求，但没有设置 TRUSTED_PROXIES，登录限速会把所有访客\
                 当成同一个来源。如果 {address} 是你的反向代理，请设置环境变量 \
                 TRUSTED_PROXIES={address}（多个地址或网段用逗号分隔）并重启。"
            );
        });
    }
}

async fn static_file(gateway: &Gateway, parts: Parts, path: String) -> Response {
    let files = gateway.files.clone();
    let served = tokio::task::spawn_blocking(move || files.serve(&parts.method, &path)).await;
    served
        .ok()
        .flatten()
        .unwrap_or_else(|| static_files::empty(StatusCode::NOT_FOUND))
}

/// May this request reach the route behind `path`? The error is the finished response.
async fn check_access(
    gateway: &Gateway,
    auth: &Arc<AuthSnapshot>,
    parts: &Parts,
    path: &str,
    client: &Client,
) -> Result<(), Box<Response>> {
    let method = parts.method.as_str();
    let verdict = allowlist::classify(path, method);
    if matches!(verdict, Verdict::Public { .. }) {
        return Ok(());
    }
    if auth.phase == AuthPhase::Unknown && path.starts_with("/api/") {
        return Err(Box::new(local::module_unavailable("host")));
    }
    let query = parts.uri.query().unwrap_or_default();
    let now = mt_auth::now_unix();
    if verdict == Verdict::MediaRoute {
        let in_query = query_param(query, MEDIA_TOKEN_PARAM);
        let in_header = header_text(&parts.headers, MEDIA_TOKEN_HEADER);
        let token = auth::presented_media_token(in_query.as_deref(), in_header);
        if auth.state.verify_media(token, now) {
            return Ok(());
        }
    } else if let Some(token) = query_param(query, DOWNLOAD_TOKEN_PARAM) {
        let target = binding_target(&parts.uri);
        if auth.downloads.verify(&token, method, &target, now).is_ok()
            && gateway.downloads.lock().await.redeem(&token, now)
        {
            return Ok(());
        }
    }
    let authorization = header_text(&parts.headers, header::AUTHORIZATION.as_str());
    gateway
        .app_access(auth, authorization, client.address)
        .await
        .map_err(|refusal| Box::new(refusal.response()))
}

fn header_text<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

/// The gateway's own routes.
async fn answer(
    gateway: &Gateway,
    route: &Route,
    parts: &Parts,
    body: Body,
    client: &Client,
) -> Response {
    match route.id {
        "gateway.health" => return health(gateway).await,
        "gateway.auth_status" => {
            let auth = gateway.auth();
            return match auth.phase {
                AuthPhase::Unknown => local::module_unavailable("host"),
                _ => local::auth_status(&auth.state),
            };
        }
        "gateway.media_token" => return local::media_token(&gateway.auth().state),
        _ => {}
    }
    let body = match json::read_object(parts, body).await {
        Ok(body) => body,
        Err(response) => return *response,
    };
    match route.id {
        "gateway.auth_login" => gateway.login(&body, client.address).await,
        "gateway.auth_setup" => gateway.setup(&body, client.address).await,
        "gateway.change_password" => gateway.change_password(&body).await,
        "gateway.download_token" => download_token(gateway, &body).await,
        _ => static_files::empty(StatusCode::NOT_FOUND),
    }
}

/// `/api/health`: is the database served, can the data directory be written, and has the host
/// ever reported the account state? It may go away later: what it said stays in force.
async fn health(gateway: &Gateway) -> Response {
    let data_dir = gateway.config.data_dir.clone();
    let probe = tokio::task::spawn_blocking(move || local::probe_data_dir(&data_dir));
    let checks = local::HealthChecks {
        database: storage_ready(gateway).await,
        data_dir_writable: probe.await.unwrap_or(false),
    };
    if gateway.auth().phase == AuthPhase::Unknown {
        return checks.not_ready();
    }
    checks.response()
}

async fn storage_ready(gateway: &Gateway) -> bool {
    let Some(socket) = &gateway.config.storaged_socket else {
        return false;
    };
    let mut headers = headers::identity(&gateway.config.process, &gateway.config.internal_token);
    headers.push(("connection".to_owned(), "close".to_owned()));
    let request = proxy::UpstreamRequest {
        method: "GET".to_owned(),
        target: "/internal/ready".to_owned(),
        headers,
    };
    let limit = Some(Duration::from_millis(timeouts::LOCAL_MS));
    proxy::forward(socket, &request, Body::empty(), limit)
        .await
        .is_ok_and(|(head, _)| head.status == 200)
}

/// `POST /api/download-token` with `{"method": "GET", "path": "/api/backup?…"}`. The query
/// is part of what the token is bound to.
async fn download_token(gateway: &Gateway, body: &Value) -> Response {
    let text = |key: &str| body.get(key).and_then(Value::as_str);
    let method = text("method").unwrap_or("GET").to_ascii_uppercase();
    let target = text("path").unwrap_or_default();
    // A session may only hand out links to downloads, never to the rest of the API.
    let path = paths::routing_form(target.split('?').next().unwrap_or_default());
    if routing::declared_auth(&method, &path) != Some(contracts::Auth::Download) {
        let body = json!({ "detail": "这个地址不能生成下载链接", "code": "not_downloadable" });
        return local::json_response(StatusCode::BAD_REQUEST, &body);
    }
    let now = mt_auth::now_unix();
    let expires_at = now + download::DOWNLOAD_TOKEN_TTL_SECONDS;
    let auth = gateway.auth.load_full();
    let Some(nonce) = local::nonce() else {
        return local::module_unavailable("gateway");
    };
    let Some(token) = auth.downloads.mint(&method, target, expires_at, &nonce) else {
        return local::AuthFailure::Unauthorized.response();
    };
    if !gateway.downloads.lock().await.issue(nonce, expires_at, now) {
        let detail = "未使用的下载链接过多，请一分钟后重试。";
        let body = json!({ "detail": detail, "code": "too_many_downloads" });
        return local::json_response(StatusCode::TOO_MANY_REQUESTS, &body);
    }
    let body = json!({ "token": token, "expires_at": expires_at });
    local::json_response(StatusCode::OK, &body)
}

/// Starlette's redirect for `/api/folders/`. The location stays relative: an address built
/// from `Host` or from a path like `//elsewhere/` could lead to another site.
fn without_trailing_slash(uri: &Uri) -> Response {
    let bare = uri.path().trim_end_matches('/');
    let location = match uri.query() {
        Some(query) => format!("{bare}?{query}"),
        None => bare.to_owned(),
    };
    let within_api = bare.len() < uri.path().len() && bare.starts_with("/api/");
    let (true, Ok(location)) = (within_api, HeaderValue::from_str(&location)) else {
        return static_files::empty(StatusCode::NOT_FOUND);
    };
    let mut response = Response::new(Body::empty());
    *response.status_mut() = StatusCode::TEMPORARY_REDIRECT;
    response.headers_mut().insert(header::LOCATION, location);
    response
        .headers_mut()
        .insert(header::CONTENT_LENGTH, HeaderValue::from_static("0"));
    response
}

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
    fn the_binding_target_drops_only_the_presented_token() {
        for (target, bound) in [
            (
                "/api/backup?backup_type=full&dl=download:1:a:b:c",
                "/api/backup?backup_type=full",
            ),
            (
                "/api/backup?dl=x&backup_type=core&a=1",
                "/api/backup?backup_type=core&a=1",
            ),
            ("/api/backup", "/api/backup"),
            ("/api/backup?dl=x", "/api/backup"),
            ("/api/backup?q=%2B&&%64l=x", "/api/backup?q=%2B&"),
        ] {
            assert_eq!(binding_target(&target.parse().unwrap()), bound);
        }
    }

    #[test]
    fn query_lookup_decodes_names_and_values_once_and_takes_the_last() {
        assert_eq!(
            query_param("tag=a&%74ag=b+%2B%253A", "tag").as_deref(),
            Some("b +%3A")
        );
        assert_eq!(query_param("tag=a&tag", "tag").as_deref(), Some(""));
        assert!(query_param("x=1", "tag").is_none());
    }

    #[test]
    fn a_trailing_slash_redirects_within_the_site() {
        for (target, location) in [
            ("/api/folders/", Some("/api/folders")),
            (
                "/api/folders//?path=a%2Fb&x",
                Some("/api/folders?path=a%2Fb&x"),
            ),
            ("//elsewhere.example/api/folders/", None),
            ("/x/../api/folders/", None),
            ("/api/folders%2f", None),
        ] {
            let response = without_trailing_slash(&target.parse().unwrap());
            let sent = response.headers().get(header::LOCATION);
            assert_eq!(sent.and_then(|value| value.to_str().ok()), location);
            let expected = if location.is_some() { 307 } else { 404 };
            assert_eq!(response.status(), expected, "{target}");
        }
    }
}
