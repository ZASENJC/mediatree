//! host 的插件接口：安装、启停上传的插件，由它管理各插件的进程。

use std::time::Duration;

use axum::body::Body;
use axum::http::{header, Method, Request, StatusCode};
use sdk::{InternalClient, Platform};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::plugin::plain_text;

/// 安装时 host 先试运行插件（最多 60 秒）再启动它。要比网关的 120 秒短。
const TIMEOUT: Duration = Duration::from_secs(110);
const MAX_ANSWER_BYTES: usize = 1024 * 1024;

pub struct PluginHost(Option<InternalClient>);

/// host 记得的一个插件。
#[derive(Debug, Deserialize)]
pub struct Installed {
    pub name: String,
    pub builtin: bool,
    pub enabled: bool,
    pub version: String,
}

/// host 没有照做。
#[derive(Debug)]
pub struct Refused {
    /// host 不认识这个插件，或者没有这个版本的文件。
    pub not_found: bool,
    /// 给用户看的原因。
    pub reason: String,
}

impl PluginHost {
    #[must_use]
    pub fn new(platform: &Platform) -> Self {
        let client = InternalClient::from_context(platform.context());
        Self(client.map(|client| client.with_timeout(TIMEOUT)))
    }

    pub async fn list(&self) -> Result<Vec<Installed>, Refused> {
        #[derive(Deserialize)]
        struct Answer {
            plugins: Vec<Installed>,
        }
        let answer = self.call(Method::GET, "/internal/plugins", None).await?;
        serde_json::from_value(answer)
            .map(|answer: Answer| answer.plugins)
            .map_err(|error| unavailable(&error))
    }

    /// 试运行 `data/plugins/.staging/<staged>` 里的插件，通过后换入正式目录。
    pub async fn install(&self, name: &str, staged: &str) -> Result<(), Refused> {
        self.command(name, "install", Some(json!({ "staged": staged })))
            .await
    }

    pub async fn enable(&self, name: &str, version: &str) -> Result<(), Refused> {
        self.command(name, "enable", Some(json!({ "version": version })))
            .await
    }

    /// 没有安装的插件不用停。
    pub async fn disable(&self, name: &str) -> Result<(), Refused> {
        match self.command(name, "disable", None).await {
            Err(refused) if refused.not_found => Ok(()),
            answer => answer,
        }
    }

    /// 告诉 host 插件的文件变了；文件不在了就忘掉它。
    pub async fn refresh(&self, name: &str) -> Result<(), Refused> {
        self.command(name, "refresh", None).await
    }

    async fn command(&self, name: &str, verb: &str, body: Option<Value>) -> Result<(), Refused> {
        let path = format!("/internal/plugins/{name}/{verb}");
        self.call(Method::POST, &path, body).await.map(drop)
    }

    async fn call(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, Refused> {
        let client = self.0.as_ref().ok_or_else(|| unavailable(&"no host"))?;
        let body = body.map(|body| body.to_string()).unwrap_or_default();
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body))
            .map_err(|error| unavailable(&error))?;
        let work = async {
            let response = client.send(request).await.map_err(|e| unavailable(&e))?;
            let status = response.status();
            let bytes = axum::body::to_bytes(response.into_body(), MAX_ANSWER_BYTES).await;
            Ok((status, bytes.map_err(|error| unavailable(&error))?))
        };
        let (status, bytes) = tokio::time::timeout(TIMEOUT, work)
            .await
            .map_err(|error| unavailable(&error))??;
        let answer: Value = serde_json::from_slice(&bytes).unwrap_or_default();
        if status.is_success() {
            return Ok(answer);
        }
        let detail = answer["detail"].as_str().unwrap_or_default();
        tracing::warn!(%status, path, detail, "the host refused a plugin command");
        Err(match answer["code"].as_str() {
            Some("plugin_not_found" | "plugin_invalid" | "plugin_failed") => Refused {
                not_found: status == StatusCode::NOT_FOUND,
                reason: plain_text(detail, 200),
            },
            _ => unavailable(&status),
        })
    }
}

fn unavailable(error: &dyn std::fmt::Display) -> Refused {
    tracing::warn!(%error, "the host's plugin service did not answer");
    Refused {
        not_found: false,
        reason: "插件服务没有响应，请稍后再试".to_owned(),
    }
}
