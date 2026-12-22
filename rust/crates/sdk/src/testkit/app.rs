use axum::body::{Body, Bytes};
use axum::http::{header, HeaderMap, Method, Request, StatusCode};
use serde_json::Value;
use tower::ServiceExt as _;

use crate::config::ConfigWatch;
use crate::headers::{AUTH_HEADER, INTERNAL_TOKEN_HEADER};
use crate::module::Module;
use crate::runner::{Mounted, Sdk};

/// 读完的响应。
#[derive(Debug, Clone)]
pub struct Reply {
    /// 状态码。
    pub status: StatusCode,
    /// 响应头。
    pub headers: HeaderMap,
    /// 响应体。
    pub body: Bytes,
}

impl Reply {
    pub(super) async fn read(response: axum::response::Response) -> Self {
        let (parts, body) = response.into_parts();
        Self {
            status: parts.status,
            headers: parts.headers,
            body: axum::body::to_bytes(body, usize::MAX)
                .await
                .expect("read the response body"),
        }
    }

    /// 响应体文本。
    #[must_use]
    pub fn text(&self) -> &str {
        std::str::from_utf8(&self.body).expect("the body is UTF-8")
    }

    /// 响应体 JSON。
    #[must_use]
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body)
            .unwrap_or_else(|error| panic!("not JSON ({error}): {}", self.text()))
    }
}

/// 挂载在测试进程里的模块。丢弃时模块开始收尾，等同于进程退出。
#[derive(Debug)]
pub struct TestApp<M: Module> {
    sdk: Sdk<M>,
    mounted: Mounted,
    _watch: Option<ConfigWatch>,
}

impl<M: Module> TestApp<M> {
    pub(super) async fn start(sdk: Sdk<M>) -> Self {
        let watch = tokio::time::timeout(super::PATIENCE, sdk.activate())
            .await
            .expect("the module reads its configuration");
        Self {
            mounted: sdk.mount(),
            sdk,
            _watch: watch,
        }
    }

    /// 模块本身。
    #[must_use]
    pub fn module(&self) -> &M {
        self.sdk.module()
    }

    /// 运行器，可取平台句柄、生命周期和在途数。
    #[must_use]
    pub fn sdk(&self) -> &Sdk<M> {
        &self.sdk
    }

    /// `GET`，鉴权级别为 `app`。
    pub async fn get(&self, uri: &str) -> Reply {
        self.request(Method::GET, uri, None).await
    }

    /// `POST` JSON，鉴权级别为 `app`。
    pub async fn post(&self, uri: &str, body: Value) -> Reply {
        self.request(Method::POST, uri, Some(body)).await
    }

    /// 任意方法，鉴权级别为 `app`。
    pub async fn request(&self, method: Method, uri: &str, body: Option<Value>) -> Reply {
        let mut request = Request::builder().method(method).uri(uri);
        if body.is_some() {
            request = request.header(header::CONTENT_TYPE, "application/json");
        }
        let body = body.map_or_else(Body::empty, |body| Body::from(body.to_string()));
        self.send(request.body(body).expect("a valid request"))
            .await
    }

    /// 发送自己构造的请求；内部令牌总会补上，`X-MT-Auth` 缺省为 `app`。
    pub async fn send(&self, mut request: Request<Body>) -> Reply {
        let token = self.mounted.token().expose();
        let headers = request.headers_mut();
        headers.insert(INTERNAL_TOKEN_HEADER, token.parse().expect("a hex token"));
        headers
            .entry(AUTH_HEADER)
            .or_insert(axum::http::HeaderValue::from_static("app"));
        let response = self.mounted.clone().oneshot(request).await;
        Reply::read(response.unwrap_or_else(|never| match never {})).await
    }
}

impl<M: Module> Drop for TestApp<M> {
    fn drop(&mut self) {
        self.sdk.handle().request_shutdown();
    }
}
