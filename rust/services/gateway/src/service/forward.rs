//! Hand one accepted request to the module that owns the route.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{header, request::Parts, HeaderMap, Method, StatusCode, Uri};
use axum::response::Response;
use contracts::routes::Auth;
use contracts::Route;
use futures_util::future::select;
use futures_util::StreamExt;

use super::{DuplexUpload, OfflineModule};
use crate::client::Client;
use crate::connection::ConnectionClosed;
use crate::gateway::{AuthSnapshot, Gateway};
use crate::headers::{self, Injection};
use crate::proxy::{self, BodyStream, ProxyError, ResponseHead};
use crate::routing::ModuleEndpoint;
use crate::{local, timeouts};

pub(super) async fn forward(
    gateway: &Gateway,
    route: &'static Route,
    parts: Parts,
    body: Body,
    client: Client,
    auth: Arc<AuthSnapshot>,
) -> Response {
    let endpoint = gateway.routes().endpoint_for(route).cloned();
    let Some(endpoint) = endpoint else {
        let mut response = local::module_unavailable(route.owner);
        response.extensions_mut().insert(OfflineModule);
        return response;
    };
    let request_id = headers::ulid();
    let upstream = proxy::UpstreamRequest {
        method: parts.method.as_str().to_owned(),
        target: target_with_query(&parts.uri),
        headers: headers::inject(
            headers::strip(&collect_headers(&parts.headers)),
            &Injection {
                credentials: credentials(gateway, &endpoint),
                // The level the route asks for has been proven, by whichever credential.
                auth: route.auth.as_str(),
                request_id: &request_id,
                generation: endpoint.gen,
                forwarded: client.forwarded,
            },
        ),
    };
    let timeout = timeouts::for_route(route.timeout_ms);
    let connection = parts
        .extensions
        .get::<axum::extract::ConnectInfo<ConnectionClosed>>()
        .map(|info| info.0.clone());
    if let Some(connection) = connection.as_ref().filter(|_| route.auth != Auth::Public) {
        connection.keep();
    }
    match proxy::forward_wire(&endpoint.socket, &upstream, body, timeout, connection).await {
        Ok((head, stream)) if route.id == "host.events" => {
            // This stream has no end of its own. It must not outlive the session it was
            // opened with, nor hold up a shutdown.
            let over = select(
                Box::pin(gateway.signed_out(auth)),
                Box::pin(gateway.stopping()),
            );
            let mut response = respond(route, &parts.method, head, stream);
            let events = std::mem::take(response.body_mut()).into_data_stream();
            *response.body_mut() = Body::from_stream(events.take_until(over));
            response
        }
        Ok((head, stream)) => respond(route, &parts.method, head, stream),
        Err(ProxyError::ClientGone) => local::request_timeout(),
        Err(error) => {
            tracing::warn!(
                module = %endpoint.id,
                generation = endpoint.gen,
                route = route.id,
                %error,
                request_id,
                "the module did not answer"
            );
            local::module_unavailable(&endpoint.id)
        }
    }
}

fn credentials(gateway: &Gateway, endpoint: &ModuleEndpoint) -> Vec<(String, String)> {
    match &endpoint.token {
        Some(token) => vec![(headers::INTERNAL_TOKEN.to_owned(), token.clone())],
        None => headers::identity(&gateway.config.process, &gateway.config.internal_token),
    }
}

fn respond(
    route: &'static Route,
    method: &Method,
    head: ResponseHead,
    stream: BodyStream,
) -> Response {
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
    *response.status_mut() = StatusCode::from_u16(head.status).unwrap_or(StatusCode::BAD_GATEWAY);
    for (name, value) in head.headers {
        // A non-range duplex result can arrive incrementally. Keep the existing
        // client-hop streaming framing, independent of the upload's lifetime.
        let incremental = duplex
            && name == "content-length"
            && !matches!(head.status, 204 | 206 | 304)
            && method != Method::HEAD;
        if incremental || headers::is_internal(&name) {
            continue;
        }
        if let Ok(name) = header::HeaderName::from_bytes(name.as_bytes()) {
            response.headers_mut().append(name, value);
        }
    }
    response
}

/// The target exactly as the client sent it.
fn target_with_query(uri: &Uri) -> String {
    uri.path_and_query()
        .map_or_else(|| uri.path(), |target| target.as_str())
        .to_owned()
}

fn collect_headers(headers: &HeaderMap) -> Vec<(String, Vec<u8>)> {
    headers
        .iter()
        .map(|(name, value)| (name.as_str().to_owned(), value.as_bytes().to_vec()))
        .collect()
}
