// Each integration test binary compiles this module separately and uses a different
// subset of it (`golden_replay` drives the chain, `apply_fields` projects records,
// `pyjson_parity` re-serialises payloads), so "unused in this binary" is expected and
// not a defect. Keeping one module instead of three copies is what stops the harnesses
// from drifting apart.
#![allow(dead_code)]

//! A tape-backed [`Host`] - the replay harness every integration test uses.
//!
//! `fixtures/upstream/tape.jsonl` (A7) is the *only* source of upstream bytes in
//! this crate's tests: 06-collaboration.md red line 13 forbids real network access,
//! and `MT_NET_OFFLINE` is meaningless inside a Wasm component. The fake host
//! therefore:
//!
//! * serves a recorded response for a canonicalised request key, and **fails the
//!   test** on a miss instead of silently returning nothing (a miss means the
//!   plugin asked for a URL the frozen Python never asked for - a behaviour
//!   difference, not a fixture gap);
//! * records every request so a test can assert the exact sequence, which is how
//!   "three requests, in this order" is pinned rather than inferred;
//! * keeps an in-memory cache that honours the host contract's `bypass-cache`
//!   semantics (skip reads, keep writes) and its empty-payload DELETE rule, so a
//!   cache-hit path can be exercised without SQLite.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::Value;

use plugin_bangumi::plugin::{Host, HttpRequest, HttpResponse};

/// One recorded exchange from `tape.jsonl`.
#[derive(Debug, Clone)]
pub struct Recording {
    /// `"METHOD <canonical URL>"`.
    pub replay_key: String,
    /// `404`, `200`, ...
    pub status: u16,
    /// `application/json`, ...
    pub content_type: String,
    /// The recorded body bytes.
    pub body: Vec<u8>,
    /// `1`, `2` or `3` - which capture round produced it.
    pub round: u32,
    /// Why this recording exists (`for` in the tape).
    pub for_card: String,
}

impl Recording {
    /// The body as UTF-8 text.
    #[must_use]
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    /// The body parsed as a JSON document with Python's value shapes.
    #[must_use]
    pub fn json(&self) -> plugin_bangumi::pyjson::Json {
        plugin_bangumi::json::parse(&self.text()).expect("a recorded JSON body parses")
    }
}

/// The whole recorded tape, keyed by canonical request.
#[derive(Debug)]
pub struct Tape {
    recordings: BTreeMap<String, Recording>,
}

impl Tape {
    /// Loads `fixtures/upstream/tape.jsonl` relative to the crate.
    ///
    /// # Panics
    ///
    /// When the tape or one of the bodies it references is missing: a silently
    /// empty tape would turn every test into a vacuous pass.
    #[must_use]
    pub fn load() -> Self {
        let path = repo_root().join("fixtures/upstream/tape.jsonl");
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
        let mut recordings = BTreeMap::new();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let row: Value = serde_json::from_str(line)
                .unwrap_or_else(|error| panic!("tape row is not JSON: {error}"));
            let body_path = row["body_path"]
                .as_str()
                .expect("tape row has body_path")
                .to_string();
            let body_full = repo_root().join("fixtures/upstream").join(&body_path);
            let body = std::fs::read(&body_full).unwrap_or_else(|error| {
                panic!("cannot read recorded body {}: {error}", body_full.display())
            });
            // The tape carries a digest per body; verifying it here means a corrupted
            // checkout cannot silently change what the plugin is compared against.
            let expected = row["body_sha256"].as_str().unwrap_or_default();
            let actual = sha256_hex(&body);
            assert_eq!(
                actual, expected,
                "recorded body digest mismatch for {body_path}"
            );
            let recording = Recording {
                replay_key: row["replay_key"]
                    .as_str()
                    .expect("tape row has replay_key")
                    .to_string(),
                status: u16::try_from(row["status"].as_u64().expect("status"))
                    .expect("status fits u16"),
                content_type: row["content_type"].as_str().unwrap_or("").to_string(),
                body,
                round: u32::try_from(row["round"].as_u64().unwrap_or(1)).unwrap_or(1),
                for_card: row["for"].as_str().unwrap_or("").to_string(),
            };
            recordings.insert(recording.replay_key.clone(), recording);
        }
        assert!(
            !recordings.is_empty(),
            "the tape parsed but held no recordings"
        );
        Tape { recordings }
    }

    /// How many recordings the tape holds, for the "we really loaded it" assertion.
    #[must_use]
    pub fn len(&self) -> usize {
        self.recordings.len()
    }

    /// Whether the tape holds no recordings (always false after [`Tape::load`]).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.recordings.is_empty()
    }

    /// The recording for a canonical key.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&Recording> {
        self.recordings.get(key)
    }

    /// Every recording whose `for` mentions `needle` (used by the coverage report).
    #[must_use]
    pub fn recordings_for(&self, needle: &str) -> Vec<&Recording> {
        self.recordings
            .values()
            .filter(|recording| recording.for_card.contains(needle))
            .collect()
    }
}

/// The repository root, derived from the crate location
/// (`rust/plugins/bangumi` → three levels up).
#[must_use]
pub fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .expect("the crate lives three levels below the repository root")
        .to_path_buf()
}

/// `sha256` of `bytes`, lowercase hex. Uses the `sha2` dev-dependency; the plugin
/// itself never hashes anything (the host does).
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest as _;
    let digest = sha2::Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// `sha256` of the **canonical** JSON form the goldens hash:
/// `json.dumps(payload, ensure_ascii=False, sort_keys=True, separators=(",", ":"))`.
///
/// Key sorting is what makes the digest independent of insertion order, so this is
/// the comparison used against `_raw_sha256` in `bangumi.apply_fields.json` and
/// `bangumi.full_scrape.json`.
#[must_use]
pub fn sha256_canonical_json(value: &plugin_bangumi::pyjson::Json) -> String {
    let sorted = sort_keys(value);
    let mut text = String::new();
    write_compact(&mut text, &sorted);
    sha256_hex(text.as_bytes())
}

/// Compares two values ignoring object key **order** (the goldens are written with
/// `sort_keys=True`, and this crate's `Json` keeps insertion order).
#[must_use]
pub fn json_equivalent(
    left: &plugin_bangumi::pyjson::Json,
    right: &plugin_bangumi::pyjson::Json,
) -> bool {
    use plugin_bangumi::pyjson::Json;
    match (left, right) {
        (Json::Null, Json::Null) => true,
        (Json::Bool(a), Json::Bool(b)) => a == b,
        (Json::Int(a), Json::Int(b)) => a == b,
        (Json::Float(a), Json::Float(b)) => a.to_bits() == b.to_bits() || a == b,
        (Json::Int(a), Json::Float(b)) | (Json::Float(b), Json::Int(a)) => *b == *a as f64,
        (Json::String(a), Json::String(b)) => a == b,
        (Json::Array(a), Json::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| json_equivalent(x, y))
        }
        (Json::Object(a), Json::Object(b)) => {
            a.len() == b.len()
                && a.iter().all(|(key, value)| {
                    b.iter()
                        .find(|(other, _)| other == key)
                        .is_some_and(|(_, other)| json_equivalent(value, other))
                })
        }
        _ => false,
    }
}

/// Renders a value the way a failing assertion should show it (Python separators).
#[must_use]
pub fn render(value: &plugin_bangumi::pyjson::Json) -> String {
    plugin_bangumi::pyjson::py_json_dumps(value)
}

fn sort_keys(value: &plugin_bangumi::pyjson::Json) -> plugin_bangumi::pyjson::Json {
    use plugin_bangumi::pyjson::Json;
    match value {
        Json::Object(pairs) => {
            let mut sorted: Vec<(String, Json)> = pairs
                .iter()
                .map(|(key, item)| (key.clone(), sort_keys(item)))
                .collect();
            sorted.sort_by(|left, right| left.0.cmp(&right.0));
            Json::Object(sorted)
        }
        Json::Array(items) => Json::Array(items.iter().map(sort_keys).collect()),
        other => other.clone(),
    }
}

fn write_compact(out: &mut String, value: &plugin_bangumi::pyjson::Json) {
    use plugin_bangumi::pyjson::Json;
    match value {
        Json::Object(pairs) => {
            out.push('{');
            for (index, (key, item)) in pairs.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                plugin_bangumi::pyjson::write_string(out, key);
                out.push(':');
                write_compact(out, item);
            }
            out.push('}');
        }
        Json::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_compact(out, item);
            }
            out.push(']');
        }
        other => plugin_bangumi::pyjson::py_json_dumps_into(out, other),
    }
}

/// A response injected by a test instead of served from the tape.
///
/// B5's own `javdb.fuzzy.json` uses the same device: the within-source fallback chain
/// has branches the real recordings cannot reach (stage 3 needs a title whose
/// candidates all mismatch, stage 2 needs an untyped miss next to a typed hit), so
/// those branches are driven with bodies that are **explicitly marked synthetic**
/// here and nowhere else. Every byte the *real* chain consumes still comes from the
/// tape.
#[derive(Debug, Clone)]
pub struct SyntheticResponse {
    /// Status code to answer with.
    pub status: u16,
    /// `content-type` header value.
    pub content_type: String,
    /// Body bytes.
    pub body: Vec<u8>,
}

/// One entry of [`FakeHost::requests`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestLog {
    /// `"GET <canonical URL>"`.
    pub replay_key: String,
    /// Whether the tape had a recording for it.
    pub hit: bool,
    /// The status the host returned (0 when the request missed).
    pub status: u16,
}

/// A [`Host`] that answers from a [`Tape`].
///
/// The cache behaves like `scraper_cache`: a `cache_put` of `null` / `{}` / `[]`
/// deletes the row, exactly as `database.set_scraper_cache`
/// (`database.py:1432-1435`) does.
pub struct FakeHost<'a> {
    tape: &'a Tape,
    cache: BTreeMap<String, String>,
    /// Every request, in order.
    pub requests: Vec<RequestLog>,
    /// Log lines, in order: `(level, message)`.
    pub logs: Vec<(u8, String)>,
    /// Values `config_get` answers with.
    pub config: BTreeMap<String, String>,
    /// Wall clock for `now-unix`.
    pub clock: u64,
    /// When set, every request gets this answer.
    pub outage: Option<Result<HttpResponse, String>>,
    /// Test-injected responses, keyed by canonical request.
    synthetic: BTreeMap<String, SyntheticResponse>,
}

impl<'a> FakeHost<'a> {
    /// A host with an empty cache and no configuration.
    #[must_use]
    pub fn new(tape: &'a Tape) -> Self {
        FakeHost {
            tape,
            cache: BTreeMap::new(),
            requests: Vec::new(),
            logs: Vec::new(),
            config: BTreeMap::new(),
            clock: 1_700_000_000,
            outage: None,
            synthetic: BTreeMap::new(),
        }
    }

    /// Injects a synthetic response for `url`. The body is wrapped in nothing: the
    /// caller supplies the exact upstream JSON.
    pub fn add_synthetic(&mut self, url: &str, status: u16, body: &str) {
        self.synthetic.insert(
            canonical_request_key(url),
            SyntheticResponse {
                status,
                content_type: "application/json".to_string(),
                body: body.as_bytes().to_vec(),
            },
        );
    }

    /// Number of cache rows currently held.
    #[must_use]
    pub fn cache_len(&self) -> usize {
        self.cache.len()
    }

    /// The cached value for `key`.
    #[must_use]
    pub fn cache_get_raw(&self, key: &str) -> Option<&str> {
        self.cache.get(key).map(String::as_str)
    }

    /// Seeds the cache directly, for the "warm cache" scenarios.
    pub fn seed_cache(&mut self, key: &str, value: &str) {
        self.cache.insert(key.to_string(), value.to_string());
    }

    /// The request keys in order.
    #[must_use]
    pub fn request_keys(&self) -> Vec<String> {
        self.requests
            .iter()
            .map(|entry| entry.replay_key.clone())
            .collect()
    }

    /// Drops the request log, so a test can assert on one stage at a time.
    pub fn reset_requests(&mut self) {
        self.requests.clear();
    }

    /// Drops both the request log and the cache.
    pub fn reset_all(&mut self) {
        self.requests.clear();
        self.logs.clear();
        self.cache.clear();
    }
}

impl Host for FakeHost<'_> {
    fn http_fetch(&mut self, request: HttpRequest) -> Result<HttpResponse, String> {
        let key = canonical_request_key(&request.url);
        if let Some(outage) = &self.outage {
            self.requests.push(RequestLog {
                replay_key: key,
                hit: false,
                status: outage.as_ref().map_or(0, |response| response.status),
            });
            return outage.clone();
        }
        if let Some(injected) = self.synthetic.get(&key) {
            self.requests.push(RequestLog {
                replay_key: key,
                hit: true,
                status: injected.status,
            });
            return Ok(HttpResponse {
                status: injected.status,
                headers: vec![("content-type".to_string(), injected.content_type.clone())],
                body: injected.body.clone(),
            });
        }
        match self.tape.get(&key) {
            Some(recording) => {
                self.requests.push(RequestLog {
                    replay_key: key,
                    hit: true,
                    status: recording.status,
                });
                Ok(HttpResponse {
                    status: recording.status,
                    headers: vec![("content-type".to_string(), recording.content_type.clone())],
                    body: recording.body.clone(),
                })
            }
            None => {
                self.requests.push(RequestLog {
                    replay_key: key.clone(),
                    hit: false,
                    status: 0,
                });
                Err(format!(
                    "no recording for {key} (offline replay, red line 13)"
                ))
            }
        }
    }

    fn cache_get(&mut self, key: &str) -> Option<String> {
        self.cache.get(key).cloned()
    }

    fn cache_put(&mut self, key: &str, value: &str, _ttl_secs: u32) {
        let trimmed = value.trim();
        if matches!(trimmed, "null" | "{}" | "[]") {
            self.cache.remove(key);
            return;
        }
        self.cache.insert(key.to_string(), value.to_string());
    }

    fn log(&mut self, level: u8, message: &str) {
        self.logs.push((level, message.to_string()));
    }

    fn config_get(&mut self, key: &str) -> Option<String> {
        self.config.get(key).cloned()
    }

    fn now_unix(&mut self) -> u64 {
        self.clock
    }
}

/// `"GET <canonical URL>"` with the same normalisation as
/// `tools/golden/upstream_replay.canonical_url`:
///
/// 1. query parameters sorted by encoded key then value,
/// 2. path and query values percent-decoded then re-encoded with the same safe set,
/// 3. the host lowercased.
///
/// Only the shapes this plugin emits need to be handled - it never sends a body, a
/// personal parameter or an unencoded path - but the implementation is deliberately
/// the general one so a new URL in a test gets a clear "no recording" failure rather
/// than a wrong hit.
#[must_use]
pub fn canonical_request_key(url: &str) -> String {
    format!("GET {}", canonical_url(url))
}

/// The canonical form of an absolute URL.
#[must_use]
pub fn canonical_url(url: &str) -> String {
    let (scheme, rest) = url.split_once("://").expect("absolute URL");
    let (authority, path_and_query) = match rest.find('/') {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, "/"),
    };
    let (path, query) = match path_and_query.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (path_and_query, None),
    };
    let path = percent_reencode(&percent_decode(path), "/:@!$&'()*+,;=~");
    let mut encoded: Vec<(String, String)> = Vec::new();
    if let Some(query) = query {
        for pair in query.split('&') {
            if pair.is_empty() {
                continue;
            }
            let (key, value) = match pair.split_once('=') {
                Some((key, value)) => (key, value),
                None => (pair, ""),
            };
            encoded.push((
                percent_reencode(&percent_decode(key), ""),
                percent_reencode(&percent_decode(value), ""),
            ));
        }
    }
    encoded.sort();
    let query = encoded
        .iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect::<Vec<_>>()
        .join("&");
    if query.is_empty() {
        format!("{scheme}://{}{path}", authority.to_lowercase())
    } else {
        format!("{scheme}://{}{path}?{query}", authority.to_lowercase())
    }
}

fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let hex = &value[index + 1..index + 3];
            if let Ok(byte) = u8::from_str_radix(hex, 16) {
                out.push(byte);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn percent_reencode(value: &str, safe: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        let ch = *byte as char;
        if ch.is_ascii_alphanumeric() || safe.contains(ch) || ch == '-' || ch == '.' || ch == '_' {
            out.push(ch);
        } else {
            out.push('%');
            out.push_str(&format!("{byte:02X}"));
        }
    }
    out
}
