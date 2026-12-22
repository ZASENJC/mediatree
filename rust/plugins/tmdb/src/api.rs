//! TMDB 传输层：鉴权、URL、缓存与失败处理。

use plugin_support::json::{parse, Json};
use plugin_support::types::{cache_read, Host, HttpRequest, Level};

const TMDB_BASE: &str = "https://api.themoviedb.org/3";
const IMAGE_BASE: &str = "https://image.tmdb.org/t/p";
const TIMEOUT_MS: u32 = 10_000;
pub const CACHE_TTL_SECS: u32 = 168 * 60 * 60;
pub const LANGUAGE: &str = "zh-CN";

enum Credential {
    Token(String),
    ApiKey(String),
}

pub enum Failure {
    Status(u16),
    Other(String),
}

impl From<String> for Failure {
    fn from(message: String) -> Self {
        Failure::Other(message)
    }
}

pub struct Api<'h, H: Host> {
    pub host: &'h mut H,
    credential: Option<Credential>,
    bypass: bool,
}

impl<'h, H: Host> Api<'h, H> {
    pub fn new(host: &'h mut H, bypass: bool) -> Self {
        let mut config = |key: &str| host.config_get(key).filter(|value| !value.is_empty());
        let credential = config("tmdb_access_token")
            .map(Credential::Token)
            .or_else(|| config("tmdb_api_key").map(Credential::ApiKey));
        Api {
            host,
            credential,
            bypass,
        }
    }

    pub fn has_auth(&self) -> bool {
        self.credential.is_some()
    }

    pub fn cached(&mut self, key: &str) -> Option<Json> {
        cache_read(self.host, self.bypass, key)
    }

    pub fn store(&mut self, key: &str, value: &Json) {
        self.host.cache_put(key, &value.dumps(), CACHE_TTL_SECS);
    }

    /// 一次 GET，非 2xx 与坏 JSON 都算失败，不重试。
    pub fn get(&mut self, path: &str, params: &[(&str, &str)]) -> Result<Json, Failure> {
        let mut params = params.to_vec();
        let mut headers = vec![("Accept".to_string(), "application/json".to_string())];
        match &self.credential {
            Some(Credential::Token(token)) => {
                headers.push(("Authorization".to_string(), format!("Bearer {token}")));
            }
            Some(Credential::ApiKey(key)) => params.push(("api_key", key)),
            None => return Err(Failure::Other("missing credentials".to_string())),
        }
        let response = self
            .host
            .http_get(HttpRequest {
                url: request_url(path, &params),
                headers,
                timeout_ms: TIMEOUT_MS,
            })
            .map_err(|message| Failure::Other(self.redact(message)))?;
        if !(200..300).contains(&response.status) {
            return Err(Failure::Status(response.status));
        }
        let text = std::str::from_utf8(&response.body)
            .map_err(|_| Failure::Other("response is not UTF-8".to_string()))?;
        match parse(text)? {
            data @ Json::Object(_) => Ok(data),
            _ => Err(Failure::Other("unexpected response".to_string())),
        }
    }

    /// 宿主的网络错误可能带完整 URL，其中有 `api_key`。
    fn redact(&self, message: String) -> String {
        match &self.credential {
            Some(Credential::ApiKey(key)) => message.replace(&encode(key), "***"),
            _ => message,
        }
    }

    /// 缓存 → 请求 → 投影 → 写缓存。失败返回 `None` 且不写缓存。
    pub fn fetch(
        &mut self,
        key: &str,
        path: &str,
        params: &[(&str, &str)],
        project: impl FnOnce(Json) -> Result<Json, String>,
    ) -> Option<Json> {
        if !self.has_auth() {
            return None;
        }
        if let Some(cached) = self.cached(key) {
            return Some(cached);
        }
        let result = self
            .get(path, params)
            .and_then(|data| project(data).map_err(Failure::Other));
        match result {
            Ok(value) => {
                self.store(key, &value);
                Some(value)
            }
            Err(failure) => {
                self.log_failure(path, &failure);
                None
            }
        }
    }

    /// 404 表示条目不存在，不算异常。
    pub fn log_failure(&mut self, path: &str, failure: &Failure) {
        let message = match failure {
            Failure::Status(404) => return,
            Failure::Status(status) => format!("TMDB error for {path}: status={status}"),
            Failure::Other(message) => format!("TMDB error for {path}: {message}"),
        };
        self.host.log(Level::Warn, &message);
    }
}

fn request_url(path: &str, params: &[(&str, &str)]) -> String {
    let query: Vec<String> = params
        .iter()
        .map(|(key, value)| format!("{key}={}", encode(value)))
        .collect();
    if query.is_empty() {
        format!("{TMDB_BASE}{path}")
    } else {
        format!("{TMDB_BASE}{path}?{}", query.join("&"))
    }
}

fn encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// `item[key]` 为真时拼成图片 URL，否则 `null`。
pub fn image(item: &Json, key: &str, size: &str) -> Json {
    item.truthy(key).map_or(Json::Null, |path| {
        Json::str(format!("{IMAGE_BASE}/{size}{}", path.py_str()))
    })
}

/// `data.get(key, [])`，要求是对象数组；类型不符时与 Python 一样按异常处理。
pub fn objects<'a>(data: &'a Json, key: &str) -> Result<&'a [Json], String> {
    match data.get(key) {
        None => Ok(&[]),
        Some(Json::Array(items)) if items.iter().all(|item| matches!(item, Json::Object(_))) => {
            Ok(items)
        }
        Some(_) => Err(format!("unexpected `{key}`")),
    }
}
