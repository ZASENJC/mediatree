//! 刮削插件的客户端。请求与响应的形状见 `services/plugin-runner/README.md`。

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{header, Request};
use mt_store::parse_json;
use mt_store::pyjson::Value as PyValue;
use sdk::{Capabilities, CapabilityError, Platform};
use serde_json::{json, Value};

use crate::fields::Scraped;
use crate::gate::{bounded, Gate};
use crate::plugin_host::PluginHost;
use crate::scrapers::{COLLECTION, JAVDATABASE};

/// 比插件自己的上限（120 秒）长，正常情况下由插件先报超时。
const TIMEOUT: Duration = Duration::from_secs(130);
const MAX_ANSWER_BYTES: usize = 16 * 1024 * 1024;
/// 暂时性失败之后各等多久再试。手动操作也走这里，加起来要远小于网关的 120 秒。
const RETRY_DELAYS: [Duration; 2] = [Duration::from_secs(1), Duration::from_secs(4)];
/// 插件启动时要编译组件，应用刚启动时尤其慢。最多等它这么久。
const START_LIMIT: Duration = Duration::from_secs(60);
const START_POLL: Duration = Duration::from_millis(500);
/// 等了这么久才失败的，多半是连不上，再试也只是再等一遍。
const SLOW_FAILURE: Duration = Duration::from_secs(10);
/// 插件的说明最多给用户看这么多字。
const MAX_MESSAGE_CHARS: usize = 200;

/// 提供全部 TMDB 刮削器的插件。
pub const TMDB: &str = "tmdb";

pub struct Plugins {
    platform: Platform,
    capabilities: Capabilities,
    host: PluginHost,
    gates: Mutex<BTreeMap<String, Arc<Gate>>>,
}

/// 一次调用的上下文。
#[derive(Debug, Clone, Copy)]
pub struct Context<'a> {
    /// 传给插件的刮削器名，例如 `tmdb_tv`。
    pub scraper: &'a str,
    pub library: &'a str,
    pub bypass_cache: bool,
}

/// 插件没能给出结果。`Display` 是给用户看的中文原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginError {
    pub plugin: String,
    pub reason: Reason,
    /// 插件自己的说明，已清理成一行纯文本。上传的插件写什么都有可能。
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    Unavailable,
    /// 正在换代，稍等就能找到新的代次。
    Draining,
    Timeout,
    /// 前几部都连不上，这次没有请求。
    Paused,
    RateLimited,
    Unauthorized,
    Upstream,
    /// 插件超出时间或内存限额。
    Exhausted,
    Crashed,
    Malformed,
    Rejected,
}

impl Reason {
    fn is_temporary(self) -> bool {
        use Reason::{Draining, Exhausted, RateLimited, Unavailable, Upstream};
        matches!(
            self,
            Unavailable | Draining | RateLimited | Upstream | Exhausted
        )
    }

    /// 来源的网站连不上。连接被丢弃时，插件会先用完自己的时间限额。
    #[must_use]
    pub fn is_unreachable(self) -> bool {
        use Reason::{Exhausted, Timeout, Upstream};
        matches!(self, Upstream | Timeout | Exhausted)
    }

    /// 换一部影片再试也一样会失败。
    #[must_use]
    pub fn is_fatal(self) -> bool {
        use Reason::{Draining, Unauthorized, Unavailable};
        matches!(self, Unavailable | Draining | Unauthorized)
    }
}

/// 给用户看的来源名。
#[must_use]
pub fn display_name(plugin: &str) -> &str {
    match plugin {
        TMDB => "TMDB",
        "bangumi" => "Bangumi",
        JAVDATABASE => "Javdatabase",
        other => other,
    }
}

/// 不可信的文字清理成一行，最多 `limit` 个字。改变文字方向的字符也去掉，它们能让界面显示出别的意思。
pub fn plain_text(message: &str, limit: usize) -> String {
    let visible = message.chars().map(|c| match c {
        '\u{200b}'..='\u{200f}'
        | '\u{2028}'..='\u{202e}'
        | '\u{2060}'..='\u{206f}'
        | '\u{feff}' => ' ',
        c if c.is_control() => ' ',
        c => c,
    });
    let visible: String = visible.collect();
    let line = visible.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(limit) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line,
    }
}

impl PluginError {
    /// 不带插件说明的原因，种类有限。
    #[must_use]
    pub fn summary(&self) -> String {
        let plugin = display_name(&self.plugin);
        let reason = match self.reason {
            Reason::Unavailable => "插件没有运行",
            Reason::Draining => "插件正在重启，请稍后再试",
            Reason::Timeout => "响应超时",
            Reason::Paused => "无法连接，已暂停使用",
            Reason::RateLimited => "请求过于频繁，已被限流，请稍后再试",
            Reason::Unauthorized if self.plugin == TMDB => {
                "拒绝了访问凭据，请检查设置里的令牌是否正确，或清空令牌，只用 Bangumi"
            }
            Reason::Unauthorized => "拒绝了访问凭据，请检查设置里的令牌是否正确",
            Reason::Upstream => "网站返回错误或无法连接",
            Reason::Exhausted => "插件处理超时或超出内存限额",
            Reason::Crashed => "插件运行出错",
            Reason::Malformed => "返回的数据无法识别",
            Reason::Rejected => "插件不支持这次请求",
        };
        format!("{plugin} {reason}")
    }
}

impl std::fmt::Display for PluginError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use Reason::{Rejected, Unauthorized, Upstream};
        let Self {
            plugin,
            reason,
            message,
        } = self;
        let name = display_name(plugin);
        let is_builtin = [TMDB, "bangumi", JAVDATABASE].contains(&plugin.as_str());
        match reason {
            _ if message.is_empty() => formatter.write_str(&self.summary()),
            Upstream if is_builtin && message.contains(name) => formatter.write_str(message),
            Upstream if is_builtin => write!(formatter, "{name}：{message}"),
            Upstream | Unauthorized | Rejected if !is_builtin => {
                write!(formatter, "{}。插件说明：{message}", self.summary())
            }
            _ => formatter.write_str(&self.summary()),
        }
    }
}

impl std::error::Error for PluginError {}

/// 提供这个刮削器的插件。
#[must_use]
pub fn plugin_of(scraper: &str) -> &str {
    match scraper {
        "auto" | "tmdb_movie" | "tmdb_tv" | COLLECTION => TMDB,
        other => other,
    }
}

impl Plugins {
    #[must_use]
    pub fn new(platform: &Platform) -> Self {
        Self {
            platform: platform.clone(),
            capabilities: platform.capabilities().clone().with_timeout(TIMEOUT),
            host: PluginHost::new(platform),
            gates: Mutex::default(),
        }
    }

    pub async fn search(
        &self,
        context: Context<'_>,
        query: &str,
        media_type: Option<&str>,
    ) -> Result<Vec<Value>, PluginError> {
        let call = json!({ "op": "search", "query": query, "media_type": media_type, "limit": 10 });
        match self.call(context, call).await? {
            Some(Value::Array(candidates)) => Ok(candidates),
            None => Ok(Vec::new()),
            Some(_) => Err(self.malformed(context)),
        }
    }

    pub async fn detail(
        &self,
        context: Context<'_>,
        source_id: &str,
        media_type: Option<&str>,
    ) -> Result<Option<Scraped>, PluginError> {
        let call = json!({ "op": "detail", "source_id": source_id, "media_type": media_type });
        let fields = self.call(context, call).await?.unwrap_or_default();
        Scraped::from_wire(fields, true, false).map_err(|()| self.malformed(context))
    }

    /// `input` 是 `resolve-input`。
    pub async fn resolve(
        &self,
        context: Context<'_>,
        input: Value,
    ) -> Result<Option<Scraped>, PluginError> {
        let call = json!({ "op": "resolve", "input": input });
        let Some(mut found) = self.call(context, call).await? else {
            return Ok(None);
        };
        let flag = |name: &str| found.get(name).and_then(Value::as_bool);
        let (Some(exact), Some(matched)) = (flag("exact-match"), flag("search-match-passed"))
        else {
            return Err(self.malformed(context));
        };
        let fields = found["fields"].take();
        Scraped::from_wire(fields, exact, matched).map_err(|()| self.malformed(context))
    }

    /// 上游的原始数据，没有时是 `None`。
    pub async fn extras(
        &self,
        context: Context<'_>,
        kind: &str,
        args: Value,
    ) -> Result<Option<PyValue>, PluginError> {
        let call = json!({ "op": "extras", "kind": kind, "args_json": args.to_string() });
        let answer = self.call(context, call).await?;
        let answer = answer.map(|value| parse_json(&value.to_string()));
        answer.transpose().map_err(|_| self.malformed(context))
    }

    async fn call(
        &self,
        context: Context<'_>,
        mut call: Value,
    ) -> Result<Option<Value>, PluginError> {
        let plugin = plugin_of(context.scraper);
        call["ctx"] = json!({
            "scraper_name": context.scraper,
            "bypass_cache": context.bypass_cache,
            "library_root": context.library,
        });
        let config = self.platform.config().snapshot();
        let limit = match plugin {
            // 它自己一次只处理一个请求。在这里排队，等待时间才不会算进超时。
            JAVDATABASE => 1,
            _ => bounded(config.get("scraper_api_concurrency"), 8),
        };
        let gate = {
            let mut gates = self.gates.lock().unwrap_or_else(PoisonError::into_inner);
            Arc::clone(gates.entry(plugin.to_owned()).or_default())
        };
        let _permit = gate.enter(limit).await;
        let started = Instant::now();
        let mut delays = RETRY_DELAYS.into_iter();
        let (reason, mut detail) = loop {
            let asked = Instant::now();
            match self.exchange(plugin, &call).await {
                Ok(value) => return Ok(value),
                Err((Reason::Unavailable, _))
                    if started.elapsed() < START_LIMIT && self.host.is_starting(plugin).await =>
                {
                    tokio::time::sleep(START_POLL).await;
                }
                Err((reason, detail)) => {
                    let again = reason.is_temporary() && asked.elapsed() < SLOW_FAILURE;
                    match delays.next().filter(|_| again) {
                        Some(delay) => tokio::time::sleep(delay).await,
                        None => break (reason, detail),
                    }
                }
            }
        };
        for secret in ["tmdb_access_token", "tmdb_api_key"] {
            if let Some(secret) = config.string(secret).filter(|text| !text.is_empty()) {
                detail = detail.replace(secret, "***");
            }
        }
        tracing::warn!(
            scraper = context.scraper,
            op = call["op"].as_str(),
            query = call["query"]
                .as_str()
                .or(call["input"]["search_name"].as_str()),
            ?reason,
            detail,
            "a scraper plugin call failed"
        );
        Err(PluginError {
            plugin: plugin.to_owned(),
            reason,
            message: plain_text(&detail, MAX_MESSAGE_CHARS),
        })
    }

    /// 成功时 `None` 表示上游没有。
    async fn exchange(
        &self,
        plugin: &str,
        call: &Value,
    ) -> Result<Option<Value>, (Reason, String)> {
        let request = Request::post("/internal/scraper/call")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(call.to_string()))
            .map_err(|error| (Reason::Rejected, error.to_string()))?;
        let capability = format!("scraper.{plugin}@1");
        let work = async {
            let response = self.capabilities.call(&capability, request).await;
            let response =
                response.map_err(|error| (unreachable_reason(&error), error.to_string()))?;
            let status = response.status();
            if !status.is_success() {
                return Err((Reason::Draining, format!("the runner answered {status}")));
            }
            axum::body::to_bytes(response.into_body(), MAX_ANSWER_BYTES)
                .await
                .map_err(|error| (Reason::Malformed, error.to_string()))
        };
        let body = tokio::time::timeout(TIMEOUT, work)
            .await
            .map_err(|_| (Reason::Timeout, "timed out".to_owned()))??;
        let mut answer: Value = serde_json::from_slice(&body)
            .map_err(|error| (Reason::Malformed, error.to_string()))?;
        if answer["ok"] == true {
            return Ok(Some(answer["value"].take()).filter(|value| !value.is_null()));
        }
        let message = answer["message"].as_str().unwrap_or_default().to_owned();
        let reason = match answer["code"].as_str().unwrap_or_default() {
            "not-found" => return Ok(None),
            "rate-limited" => Reason::RateLimited,
            "unauthorized" => Reason::Unauthorized,
            "upstream" => Reason::Upstream,
            "invalid-input" => Reason::Rejected,
            "resource-exhausted" => Reason::Exhausted,
            "trapped" => Reason::Crashed,
            _ => Reason::Malformed,
        };
        Err((reason, message))
    }

    fn malformed(&self, context: Context<'_>) -> PluginError {
        tracing::warn!(
            scraper = context.scraper,
            "a scraper plugin returned unexpected data"
        );
        PluginError {
            plugin: plugin_of(context.scraper).to_owned(),
            reason: Reason::Malformed,
            message: String::new(),
        }
    }
}

fn unreachable_reason(error: &CapabilityError) -> Reason {
    match error {
        CapabilityError::Interrupted { reason, .. } if reason == "timed out" => Reason::Timeout,
        CapabilityError::Interrupted { .. } => Reason::Crashed,
        _ => Reason::Unavailable,
    }
}
