//! 用 `fixtures/upstream` 回放上游的宿主。未录制的请求直接让测试失败。
#![allow(dead_code)]

use plugin_support::json::Json;
use plugin_support::types::{Host, HttpRequest, HttpResponse, Level, ScrapeContext};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::PathBuf;

pub fn repo_root() -> PathBuf {
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."))
}

pub fn golden(path: &str) -> serde_json::Value {
    let path = repo_root().join("fixtures/golden").join(path);
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path:?}: {e}"));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{path:?}: {e}"))
}

/// 便于与金标比较；对象相等不看键顺序。
pub fn value(json: &Json) -> serde_json::Value {
    serde_json::from_str(&json.dumps()).expect("合法 JSON")
}

pub fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .fold(String::new(), |mut out, byte| {
            let _ = write!(out, "{byte:02x}");
            out
        })
}

pub fn context(scraper_name: &str) -> ScrapeContext {
    ScrapeContext {
        scraper_name: scraper_name.to_string(),
        bypass_cache: false,
        media_type_hint: None,
    }
}

/// 录制用的请求键：查询参数排序，凭据打码。
pub fn replay_key(url: &str) -> String {
    let (base, query) = url.split_once('?').unwrap_or((url, ""));
    let mut pairs: Vec<String> = query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| match pair.split_once('=') {
            Some(("api_key", _)) => "api_key=REDACTED".to_string(),
            _ => pair.to_string(),
        })
        .collect();
    pairs.sort();
    if pairs.is_empty() {
        format!("GET {base}")
    } else {
        format!("GET {base}?{}", pairs.join("&"))
    }
}

pub struct Tape(BTreeMap<String, (u16, String, String)>);

impl Tape {
    pub fn load() -> Self {
        let path = repo_root().join("fixtures/upstream/tape.jsonl");
        let text = std::fs::read_to_string(path).expect("tape.jsonl");
        let row = |line: &str| {
            let row: serde_json::Value = serde_json::from_str(line).expect("录制行");
            let text = |key: &str| row[key].as_str().expect("文本字段").to_string();
            let status = row["status"].as_u64().expect("状态码") as u16;
            (
                text("replay_key"),
                (status, text("body_path"), text("body_sha256")),
            )
        };
        Tape(text.lines().map(row).collect())
    }

    pub fn get(&self, key: &str) -> Option<HttpResponse> {
        let (status, path, digest) = self.0.get(key)?;
        let body = std::fs::read(repo_root().join("fixtures/upstream").join(path)).expect("录制");
        assert_eq!(&sha256(&body), digest, "{path}");
        Some(HttpResponse {
            status: *status,
            headers: Vec::new(),
            body,
        })
    }
}

pub struct FakeHost {
    tape: Tape,
    pub synthetic: BTreeMap<String, (u16, String)>,
    /// 设置后所有请求都得到这个结果。
    pub outage: Option<Result<HttpResponse, String>>,
    pub config: BTreeMap<String, String>,
    pub cache: BTreeMap<String, String>,
    pub cache_reads: Vec<String>,
    pub ttls: Vec<u32>,
    pub requests: Vec<HttpRequest>,
    pub logs: Vec<(Level, String)>,
}

impl FakeHost {
    pub fn new() -> Self {
        let token = ("tmdb_access_token".to_string(), "test-token".to_string());
        FakeHost {
            tape: Tape::load(),
            synthetic: BTreeMap::new(),
            outage: None,
            config: BTreeMap::from([token]),
            cache: BTreeMap::new(),
            cache_reads: Vec::new(),
            ttls: Vec::new(),
            requests: Vec::new(),
            logs: Vec::new(),
        }
    }

    pub fn keys(&self) -> Vec<String> {
        self.requests.iter().map(|r| replay_key(&r.url)).collect()
    }

    /// 合成响应，仅用于录制覆盖不到的分支。
    pub fn answer(&mut self, path: &str, status: u16, body: serde_json::Value) {
        let key = format!("GET https://api.themoviedb.org/3{path}");
        self.synthetic.insert(key, (status, body.to_string()));
    }

    pub fn answer_search(&mut self, kind: &str, query: &str, titles: &[(&str, &str)]) {
        let rows: Vec<serde_json::Value> = titles
            .iter()
            .enumerate()
            .map(|(id, (title, original))| {
                serde_json::json!({"id": id + 1, "title": title, "original_title": original})
            })
            .collect();
        let path = format!("/search/{kind}?language=zh-CN&query={query}");
        self.answer(&path, 200, serde_json::json!({"results": rows}));
    }

    pub fn answer_detail(&mut self, kind: &str, id: u32, status: u16, title: &str) {
        let append = "credits%2Cexternal_ids%2Ckeywords%2Crelease_dates%2Ccontent_ratings";
        let path = format!("/{kind}/{id}?append_to_response={append}&language=zh-CN");
        self.answer(&path, status, serde_json::json!({"title": title}));
    }
}

impl Host for FakeHost {
    fn http_get(&mut self, request: HttpRequest) -> Result<HttpResponse, String> {
        let key = replay_key(&request.url);
        self.requests.push(request);
        if let Some(outage) = &self.outage {
            return outage.clone();
        }
        if let Some((status, body)) = self.synthetic.get(&key) {
            return Ok(HttpResponse {
                status: *status,
                headers: Vec::new(),
                body: body.clone().into_bytes(),
            });
        }
        Ok(self
            .tape
            .get(&key)
            .unwrap_or_else(|| panic!("未录制：{key}")))
    }

    fn cache_get(&mut self, key: &str) -> Option<String> {
        self.cache_reads.push(key.to_string());
        self.cache.get(key).cloned()
    }

    fn cache_put(&mut self, key: &str, value: &str, ttl_secs: u32) {
        self.ttls.push(ttl_secs);
        if matches!(value, "null" | "{}" | "[]") {
            self.cache.remove(key);
        } else {
            self.cache.insert(key.to_string(), value.to_string());
        }
    }

    fn log(&mut self, level: Level, message: &str) {
        self.logs.push((level, message.to_string()));
    }

    fn config_get(&mut self, key: &str) -> Option<String> {
        self.config.get(key).cloned()
    }
}
