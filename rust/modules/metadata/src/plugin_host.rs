//! host 的插件接口：安装、启停上传的插件，由它管理各插件的进程。

use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{header, Method, Request};
use sdk::{InternalClient, Platform};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::plugin::plain_text;

/// 安装时 host 先试运行插件，最多 60 秒；别的上传要排队。比网关的 120 秒短。
const TIMEOUT: Duration = Duration::from_secs(110);
/// 启用后等插件就绪的时间，和两次查看的间隔。
const START_LIMIT: Duration = Duration::from_secs(30);
const START_POLL: Duration = Duration::from_millis(200);
const MAX_ANSWER_BYTES: usize = 1024 * 1024;

pub struct PluginHost(Option<InternalClient>);

/// host 记得的一个插件。
#[derive(Debug, Deserialize)]
pub struct Installed {
    pub name: String,
    pub builtin: bool,
    pub enabled: bool,
    pub version: String,
    state: Option<String>,
    error: Option<String>,
}

/// host 没有照做，附给用户看的原因。
#[derive(Debug)]
pub enum HostError {
    /// host 不认识这个插件，或者没有这个版本的文件。
    NotFound(String),
    Refused(String),
    /// 连不上、超时，或者答复看不懂。命令可能已经执行了。
    Unavailable,
}

impl HostError {
    #[must_use]
    pub fn reason(&self) -> &str {
        match self {
            Self::NotFound(reason) | Self::Refused(reason) => reason,
            Self::Unavailable => "插件服务没有响应，请稍后再试",
        }
    }
}

impl PluginHost {
    #[must_use]
    pub fn new(platform: &Platform) -> Self {
        let client = InternalClient::from_context(platform.context());
        Self(client.map(|client| client.with_timeout(TIMEOUT)))
    }

    pub async fn list(&self) -> Result<Vec<Installed>, HostError> {
        #[derive(Deserialize)]
        struct Answer {
            plugins: Vec<Installed>,
        }
        let answer = self.call(Method::GET, "/internal/plugins", None).await?;
        serde_json::from_value(answer)
            .map(|answer: Answer| answer.plugins)
            .map_err(|error| unavailable(&error))
    }

    /// 插件启用了，但进程还没有就绪。
    pub async fn is_starting(&self, name: &str) -> bool {
        let plugins = self.list().await.unwrap_or_default();
        let mut enabled = plugins.iter().filter(|plugin| plugin.enabled);
        let plugin = enabled.find(|plugin| plugin.name == name);
        plugin.is_some_and(|plugin| {
            let state = plugin.state.as_deref();
            matches!(state, None | Some("stopped" | "starting"))
        })
    }

    /// 试运行 `data/plugins/.staging/<staged>` 里的插件，通过后换入正式目录。
    pub async fn install(&self, name: &str, staged: &str) -> Result<(), HostError> {
        self.command(name, "install", Some(json!({ "staged": staged })))
            .await
    }

    /// 启用并等到插件就绪。host 启动进程后就答复，这时还不能刮削。
    pub async fn enable(&self, name: &str, version: &str) -> Result<(), HostError> {
        let body = json!({ "version": version });
        self.command(name, "enable", Some(body)).await?;
        let started = Instant::now();
        loop {
            let plugins = self.list().await?;
            let plugin = plugins.into_iter().find(|plugin| plugin.name == name);
            let (state, error) = plugin
                .map(|plugin| (plugin.state, plugin.error))
                .unwrap_or_default();
            let is_over = started.elapsed() > START_LIMIT;
            match state.as_deref() {
                Some("ready") => return Ok(()),
                Some("starting" | "draining" | "degraded") if !is_over => {
                    tokio::time::sleep(START_POLL).await;
                }
                _ => {
                    let reason = plain_text(&error.unwrap_or_default(), 200);
                    let reason = Some(reason).filter(|reason| !reason.is_empty());
                    let reason = reason.unwrap_or_else(|| "插件没有正常启动".to_owned());
                    return Err(HostError::Refused(reason));
                }
            }
        }
    }

    /// 没有安装的插件不用停。
    pub async fn disable(&self, name: &str) -> Result<(), HostError> {
        match self.command(name, "disable", None).await {
            Err(HostError::NotFound(_)) => Ok(()),
            answer => answer,
        }
    }

    /// 告诉 host 插件的文件变了；文件不在了就忘掉它。
    pub async fn refresh(&self, name: &str) -> Result<(), HostError> {
        self.command(name, "refresh", None).await
    }

    async fn command(&self, name: &str, verb: &str, body: Option<Value>) -> Result<(), HostError> {
        let path = format!("/internal/plugins/{name}/{verb}");
        self.call(Method::POST, &path, body).await.map(drop)
    }

    async fn call(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, HostError> {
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
        let reason = plain_text(detail, 200);
        Err(match answer["code"].as_str() {
            Some("plugin_not_found") => HostError::NotFound(reason),
            Some("plugin_invalid" | "plugin_failed") => HostError::Refused(reason),
            _ => HostError::Unavailable,
        })
    }
}

fn unavailable(error: &dyn std::fmt::Display) -> HostError {
    tracing::warn!(%error, "the host's plugin service did not answer");
    HostError::Unavailable
}
