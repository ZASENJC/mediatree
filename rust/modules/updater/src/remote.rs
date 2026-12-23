//! 访问 GitHub 与 DockerHub。

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use mt_net::{
    Client, Hop, Hosts, NetError, Policy, Proxy, Request, Response, SendFuture, Transport,
    Unanswered,
};
use serde_json::Value;
use tokio::time::Instant;

pub const HOSTS: [&str; 5] = [
    "github.com",
    "githubusercontent.com",
    "docker.com",
    "docker.io",
    // DockerHub 的镜像层与配置存放在这里。
    "r2.cloudflarestorage.com",
];
const SILENCE: Duration = Duration::from_secs(15);
const DEADLINE: Duration = Duration::from_secs(60);
/// 单次请求可能有几 MB，慢速网络也要能下完。
const RANGE_DEADLINE: Duration = Duration::from_secs(600);
const AGENT: &str = "MediaTree-Updater/1.0";

#[derive(Debug, Clone)]
pub struct Remote {
    transport: Arc<dyn Transport>,
    policy: Policy,
}

impl Remote {
    pub fn new(transport: Arc<dyn Transport>) -> Result<Self, NetError> {
        let policy = Policy {
            source: mt_net::Source::Builtin,
            hosts: Hosts::new(HOSTS)?,
            min_interval: Duration::ZERO,
            timeout: SILENCE,
            max_body: mt_net::MAX_BODY,
            max_redirects: 5,
        };
        Ok(Self { transport, policy })
    }

    /// 非 2xx 是 [`NetError::Status`]。
    pub async fn get(&self, url: &str, headers: &[(&str, &str)]) -> Result<Bytes, NetError> {
        let client = Client::new(Arc::clone(&self.transport), self.policy.clone());
        let response = client.fetch(request(url, headers), Instant::now() + DEADLINE);
        Ok(successful(response.await?)?.body)
    }

    pub async fn json(&self, url: &str, headers: &[(&str, &str)]) -> Result<Value, NetError> {
        let body = self.get(url, headers).await?;
        serde_json::from_slice(&body)
            .map_err(|_| NetError::Upstream("返回的内容不是有效的 JSON".to_owned()))
    }

    /// 取 `first..=last` 这一段。服务器不支持分段时返回 200 和整个文件。
    pub async fn range(&self, url: &str, first: u64, last: u64) -> Result<Response, NetError> {
        let transport = Ranged {
            inner: Arc::clone(&self.transport),
            range: format!("bytes={first}-{last}"),
        };
        let client = Client::new(Arc::new(transport), self.policy.clone());
        let deadline = Instant::now() + RANGE_DEADLINE;
        successful(client.fetch(request(url, &[]), deadline).await?)
    }
}

/// 给用户看的失败原因，`source` 是来源的名字。不含地址、参数和凭据。
pub fn explain(source: &str, error: &NetError) -> String {
    let check = |proxy: &Proxy| match proxy {
        Proxy::Used => "请检查网络连接和代理设置",
        Proxy::Unset | Proxy::Skipped => "请检查网络连接",
    };
    match error {
        NetError::Timeout
        | NetError::Unanswered {
            why: Unanswered::Late,
            ..
        } => format!("连接 {source} 超时"),
        NetError::Unanswered { proxy, .. } => format!("连接不上 {source}，{}", check(proxy)),
        NetError::Interrupted(_) => format!("与 {source} 的连接中断了"),
        NetError::Status(status @ (403 | 429)) => {
            format!("{source} 返回 {status}，请求过于频繁，请稍后再试")
        }
        NetError::Status(status) => format!("{source} 返回 {status}"),
        _ => format!("{source} 没有正常回答"),
    }
}

fn request(url: &str, headers: &[(&str, &str)]) -> Request {
    let mut request = Request::get(url);
    request.headers = std::iter::once(&("user-agent", AGENT))
        .chain(headers)
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect();
    request
}

fn successful(response: Response) -> Result<Response, NetError> {
    match response.status {
        200..=299 => Ok(response),
        status => Err(NetError::Status(status)),
    }
}

/// `mt-net` 换源时会去掉 `Range`，而 GitHub 的下载地址一定会跳到另一个源，所以每一跳都补上。
#[derive(Debug)]
struct Ranged {
    inner: Arc<dyn Transport>,
    range: String,
}

impl Transport for Ranged {
    fn send(&self, mut hop: Hop) -> SendFuture<'_> {
        hop.headers.push(("range".to_owned(), self.range.clone()));
        self.inner.send(hop)
    }
}
