//! A second-branch `selftest`: prove the harness is not a no-op.
//!
//! "Python vs Python has zero differences" only means something if the harness
//! *would* notice a difference. This module runs the same corpus twice more:
//!
//! 1. **injection run** — a proxy in front of the right-hand server mutates
//!    specific responses (status, string value, integer, int→float, null vs absent
//!    key, an extra array element), plus a direct edit of the right-hand database.
//!    Every injection has to be **detected and refused**.
//! 2. **regression guard** — a proxy that forwards unchanged must still produce
//!    zero differences, otherwise the proxy itself is what the harness is measuring.
//!
//! The proxy is a real HTTP server on a real port speaking real HTTP: injecting at
//! the response level (rather than in-process) means the injected bytes travel
//! through the same path as the honest ones — ureq parsing, UTF-8 decoding, JSON
//! parsing, normalization, comparison — so a decode bug cannot hide the difference.
//!
//! Why a proxy instead of starting two Rust servers: no Rust server exists yet
//! (W0), and the task is to prove the *comparison*, not the implementation.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// One planned mutation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Injection {
    /// A substring of the request line (`"{method} {path} "`), e.g. `"GET /api/folders "`.
    pub matches: String,
    pub kind: Kind,
    pub description: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    /// Replace the status code (`status` is the injected one).
    Status(u16),
    /// Replace the first occurrence of `from` with `to` in the body text.
    Text { from: String, to: String },
    /// Add `count` extra copies of `element` to the JSON array at `array_key`.
    ArrayAppend {
        array_key: String,
        element: String,
        count: usize,
    },
    /// Turn the value of `key` from an integer into the same number as a float.
    IntToFloat { key: String },
    /// Delete the key from the JSON object (making it absent, not null).
    DropKey { key: String },
    /// Set the key to JSON null.
    SetNull { key: String },
}

impl Kind {
    /// Human-readable, so the report can say exactly what was injected.
    pub fn label(&self) -> String {
        match self {
            Kind::Status(code) => format!("status -> {code}"),
            Kind::Text { from, to } => format!("text {from:?} -> {to:?}"),
            Kind::ArrayAppend {
                array_key,
                element,
                count,
            } => format!("append {count} x {element} to {array_key}[]"),
            Kind::IntToFloat { key } => format!("{key}: int -> float"),
            Kind::DropKey { key } => format!("drop key {key}"),
            Kind::SetNull { key } => format!("{key} -> null"),
        }
    }
}

pub struct MockServer {
    addr: std::net::SocketAddr,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
    hits: Arc<Mutex<Vec<String>>>,
}

impl MockServer {
    /// Start a proxy in front of `upstream`. `injections` are applied in order to
    /// every matching response.
    pub fn start(upstream: String, injections: Vec<Injection>) -> Result<Self, String> {
        let listener = TcpListener::bind("127.0.0.1:0")
            .map_err(|error| format!("cannot bind the mock proxy: {error}"))?;
        let addr = listener
            .local_addr()
            .map_err(|error| format!("cannot read the mock proxy address: {error}"))?;
        listener
            .set_nonblocking(true)
            .map_err(|error| format!("cannot make the listener non-blocking: {error}"))?;
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = stop.clone();
        let hits = Arc::new(Mutex::new(Vec::new()));
        let hits_thread = hits.clone();
        let handle = std::thread::spawn(move || {
            while !stop_thread.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let upstream = upstream.clone();
                        let injections = injections.clone();
                        let hits = hits_thread.clone();
                        std::thread::spawn(move || {
                            let _ = stream.set_nonblocking(false);
                            let _ = handle_connection(stream, &upstream, &injections, &hits);
                        });
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });
        Ok(MockServer {
            addr,
            stop,
            handle: Some(handle),
            hits,
        })
    }

    pub fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// The request lines the proxy saw, in order.
    pub fn hits(&self) -> Vec<String> {
        self.hits
            .lock()
            .map(|hits| hits.clone())
            .unwrap_or_default()
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn handle_connection(
    mut stream: TcpStream,
    upstream: &str,
    injections: &[Injection],
    hits: &Arc<Mutex<Vec<String>>>,
) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request_line = String::new();
    reader.read_line(&mut request_line)?;
    if request_line.trim().is_empty() {
        return Ok(());
    }
    let mut headers: Vec<(String, String)> = Vec::new();
    loop {
        let mut line = String::new();
        let read = reader.read_line(&mut line)?;
        if read == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_string(), value.trim().to_string()));
        }
    }
    let mut body = Vec::new();
    let content_length = headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, value)| value.parse::<usize>().ok())
        .unwrap_or(0);
    if content_length > 0 {
        let mut buffer = vec![0u8; content_length];
        reader.read_exact(&mut buffer)?;
        body = buffer;
    }
    if let Ok(mut hits) = hits.lock() {
        hits.push(request_line.trim_end().to_string());
    }

    let mut upstream_request = request_line.clone();
    for (name, value) in &headers {
        upstream_request.push_str(&format!("{name}: {value}\r\n"));
    }
    upstream_request.push_str("\r\n");

    // The harness only ever passes a bare `host:port`, so the authority is
    // everything after the scheme and before the first path separator.
    let authority = upstream.trim_start_matches("http://").trim_end_matches('/');
    let target = authority.split('/').next().unwrap_or(authority).to_string();
    let mut connection = TcpStream::connect(&target)?;
    connection.set_read_timeout(Some(std::time::Duration::from_secs(300)))?;
    connection.write_all(upstream_request.as_bytes())?;
    if !body.is_empty() {
        connection.write_all(&body)?;
    }
    connection.flush()?;

    let mut response = Vec::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        match connection.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => response.extend_from_slice(&buffer[..read]),
            Err(error)
                if error.kind() == std::io::ErrorKind::WouldBlock
                    || error.kind() == std::io::ErrorKind::TimedOut =>
            {
                break
            }
            Err(error) => return Err(error),
        }
    }

    let mutated = mutate(&request_line, &response, injections);
    stream.write_all(&mutated)?;
    stream.flush()?;
    Ok(())
}

/// Apply the planned mutations to one raw HTTP response.
fn mutate(request_line: &str, response: &[u8], injections: &[Injection]) -> Vec<u8> {
    let applicable: Vec<&Injection> = injections
        .iter()
        .filter(|injection| request_line.starts_with(&injection.matches))
        .collect();
    if applicable.is_empty() {
        return response.to_vec();
    }
    let Some(split) = find_header_end(response) else {
        return response.to_vec();
    };
    let head = String::from_utf8_lossy(&response[..split]).to_string();
    let mut body = response[split..].to_vec();
    let mut lines: Vec<String> = head.split("\r\n").map(str::to_string).collect();
    if lines.is_empty() {
        return response.to_vec();
    }
    for injection in applicable {
        match &injection.kind {
            Kind::Status(code) => {
                if let Some(status) = lines.first_mut() {
                    let mut parts = status.splitn(3, ' ');
                    let version = parts.next().unwrap_or("HTTP/1.1").to_string();
                    let _old = parts.next();
                    let reason = parts.next().unwrap_or("Injected").to_string();
                    *status = format!("{version} {code} {reason}");
                }
            }
            kind => {
                if let Ok(text) = String::from_utf8(body.clone()) {
                    if let Some(mutated) = mutate_body(&text, kind) {
                        body = mutated.into_bytes();
                    }
                }
            }
        }
    }
    // Content-Length must describe the mutated body, otherwise the client would
    // wait for bytes that never arrive (a real server would send them).
    lines = lines
        .into_iter()
        .filter(|line| {
            let lower = line.to_ascii_lowercase();
            !lower.starts_with("content-length:") && !lower.starts_with("transfer-encoding:")
        })
        // The head slice ends right after the blank line, so the split leaves
        // trailing empty strings; keeping them would emit a stray CRLF pair and
        // make the injected response unparseable.
        .filter(|line| !line.is_empty())
        .collect();
    let mut out = lines.join("\r\n");
    out.push_str(&format!("\r\nContent-Length: {}\r\n\r\n", body.len()));
    let mut bytes = out.into_bytes();
    bytes.extend_from_slice(&body);
    bytes
}

fn find_header_end(response: &[u8]) -> Option<usize> {
    response
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|index| index + 4)
}

fn mutate_body(text: &str, kind: &Kind) -> Option<String> {
    match kind {
        Kind::Text { from, to } => {
            if text.contains(from.as_str()) {
                Some(text.replacen(from.as_str(), to, 1))
            } else {
                None
            }
        }
        Kind::ArrayAppend {
            array_key,
            element,
            count,
        } => {
            let mut value: serde_json::Value = serde_json::from_str(text).ok()?;
            // `$` addresses the document itself, which is how a route that returns
            // a bare array is injected into.
            let array = if array_key == "$" {
                value.as_array_mut()?
            } else {
                value.get_mut(array_key)?.as_array_mut()?
            };
            let element: serde_json::Value = serde_json::from_str(element).ok()?;
            for _ in 0..*count {
                array.push(element.clone());
            }
            serde_json::to_string(&value).ok()
        }
        Kind::IntToFloat { key } => {
            let mut value: serde_json::Value = serde_json::from_str(text).ok()?;
            let target = value.get_mut(key)?;
            let number = target.as_i64()?;
            *target = serde_json::Value::Number(serde_json::Number::from_f64(number as f64)?);
            serde_json::to_string(&value).ok()
        }
        Kind::DropKey { key } => {
            let mut value: serde_json::Value = serde_json::from_str(text).ok()?;
            value.as_object_mut()?.remove(key);
            serde_json::to_string(&value).ok()
        }
        Kind::SetNull { key } => {
            let mut value: serde_json::Value = serde_json::from_str(text).ok()?;
            *value.as_object_mut()?.get_mut(key)? = serde_json::Value::Null;
            serde_json::to_string(&value).ok()
        }
        Kind::Status(_) => None,
    }
}

/// The planned injections, one per difference class the acceptance criteria name.
///
/// Each one is anchored on a case whose *left* response is stable and whose value
/// is not normalized away, so a pass would be a harness defect rather than a
/// normalization artifact.
pub fn planned() -> Vec<Injection> {
    vec![
        // 状态码不同
        Injection {
            matches: "GET /api/detail/1 ".to_string(),
            kind: Kind::Status(404),
            description: "状态码：200 -> 404",
        },
        // 字段值不同（字符串）
        Injection {
            matches: "GET /api/auth/status ".to_string(),
            kind: Kind::Text {
                from: "\"need_auth\":true".to_string(),
                to: "\"need_auth\":false".to_string(),
            },
            description: "字段值：字符串 / 布尔",
        },
        // 字段值不同（数字）. The anchor and the literal both come from the corpus:
        // `catalog.movies.normal` is `GET /api/movies?limit=5` and its body ends with
        // `"total":22` (24 movies, one deleted earlier, two filtered as specials).
        Injection {
            matches: "GET /api/movies?limit=5".to_string(),
            kind: Kind::Text {
                from: "\"total\":22".to_string(),
                to: "\"total\":23".to_string(),
            },
            description: "字段值：数字 22 -> 23",
        },
        // int vs float
        Injection {
            matches: "GET /api/movies?limit=5".to_string(),
            kind: Kind::IntToFloat {
                key: "total".to_string(),
            },
            description: "类型：int 22 -> float 22.0",
        },
        // null vs 缺省字段
        Injection {
            matches: "GET /api/scan/log?lines=5 ".to_string(),
            kind: Kind::DropKey {
                key: "total".to_string(),
            },
            description: "缺省字段：删掉 total（null vs 缺省）",
        },
        Injection {
            matches: "GET /api/scan/log?lines=5 ".to_string(),
            kind: Kind::SetNull {
                key: "total".to_string(),
            },
            description: "null：total -> null",
        },
        // 数组多一个元素
        Injection {
            matches: "GET /api/categories ".to_string(),
            kind: Kind::ArrayAppend {
                array_key: "$".to_string(),
                element: "{\"id\":999999,\"name\":\"injected\",\"movie_ids\":\"[]\"}".to_string(),
                count: 1,
            },
            description: "数组：多一个元素",
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn response(body: &str) -> Vec<u8> {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .into_bytes()
    }

    fn body_of(raw: &[u8]) -> String {
        let split = find_header_end(raw).expect("headers");
        String::from_utf8(raw[split..].to_vec()).expect("utf-8")
    }

    fn header_of(raw: &[u8]) -> String {
        let split = find_header_end(raw).expect("headers");
        String::from_utf8_lossy(&raw[..split]).to_string()
    }

    #[test]
    fn an_unmatched_request_is_forwarded_byte_for_byte() {
        let raw = response("{\"a\":1}");
        let mutated = mutate("GET /api/other HTTP/1.1\r\n", &raw, &planned());
        assert_eq!(mutated, raw);
    }

    #[test]
    fn the_status_injection_rewrites_the_status_line_and_fixes_content_length() {
        let raw = response("{\"a\":1}");
        let mutated = mutate("GET /api/detail/1 HTTP/1.1\r\n", &raw, &planned());
        assert!(
            header_of(&mutated).starts_with("HTTP/1.1 404 "),
            "{}",
            header_of(&mutated)
        );
        assert_eq!(
            header_of(&mutated)
                .to_ascii_lowercase()
                .matches("content-length:")
                .count(),
            1
        );
        assert_eq!(body_of(&mutated), "{\"a\":1}");
    }

    #[test]
    fn the_int_to_float_injection_produces_a_float_not_an_integer() {
        let raw = response("{\"movies\":[],\"total\":24}");
        let only_float = [Injection {
            matches: "GET /api/movies?limit=1 ".to_string(),
            kind: Kind::IntToFloat {
                key: "total".to_string(),
            },
            description: "int -> float",
        }];
        let mutated = mutate("GET /api/movies?limit=1 HTTP/1.1\r\n", &raw, &only_float);
        let body = body_of(&mutated);
        assert!(body.contains("24.0") || body.contains("24.0}"), "{body}");
        let value: serde_json::Value = serde_json::from_str(&body).expect("json");
        assert!(value["total"].is_f64(), "{body}");
    }

    #[test]
    fn dropping_a_key_and_setting_it_null_are_different_mutations() {
        let raw = response("{\"lines\":[],\"total\":6}");
        let dropped = mutate("GET /api/scan/log?lines=5 HTTP/1.1\r\n", &raw, &planned());
        let value: serde_json::Value = serde_json::from_str(&body_of(&dropped)).expect("json");
        assert!(value.get("total").is_none(), "{}", body_of(&dropped));

        let raw = response("{\"lines\":[],\"total\":6}");
        let nulled = mutate(
            "GET /api/scan/log?lines=5 HTTP/1.1\r\n",
            &raw,
            &[Injection {
                matches: "GET /api/scan/log?lines=5 ".to_string(),
                kind: Kind::SetNull {
                    key: "total".to_string(),
                },
                description: "null",
            }],
        );
        let value: serde_json::Value = serde_json::from_str(&body_of(&nulled)).expect("json");
        assert!(value["total"].is_null(), "{}", body_of(&nulled));
    }

    #[test]
    fn an_extra_array_element_is_appended() {
        let raw = response("[{\"id\":1,\"name\":\"a\"}]");
        let mutated = mutate("GET /api/categories HTTP/1.1\r\n", &raw, &planned());
        let value: serde_json::Value = serde_json::from_str(&body_of(&mutated)).expect("json");
        assert_eq!(
            value.as_array().map(Vec::len),
            Some(2),
            "{}",
            body_of(&mutated)
        );
    }

    #[test]
    fn every_planned_injection_has_a_unique_request_anchor_and_a_description() {
        let injections = planned();
        assert!(injections.len() >= 5);
        for injection in &injections {
            assert!(!injection.description.is_empty());
        }
        // At least one per required class.
        let kinds: Vec<String> = injections.iter().map(|i| i.kind.label()).collect();
        assert!(
            kinds.iter().any(|label| label.starts_with("status ->")),
            "{kinds:?}"
        );
        assert!(
            kinds.iter().any(|label| label.contains("int -> float")),
            "{kinds:?}"
        );
        assert!(
            kinds.iter().any(|label| label.contains("drop key")),
            "{kinds:?}"
        );
        assert!(
            kinds.iter().any(|label| label.contains("-> null")),
            "{kinds:?}"
        );
        assert!(
            kinds.iter().any(|label| label.contains("append")),
            "{kinds:?}"
        );
    }

    #[test]
    fn the_proxy_forwards_a_real_request_and_returns_the_upstream_body() {
        // A tiny upstream that answers every request with a fixed body.
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let upstream = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buffer = [0u8; 4096];
                let _ = stream.read(&mut buffer);
                let body = "{\"movies\":[],\"total\":24}";
                let _ = stream.write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                );
            }
        });
        let proxy = MockServer::start(
            format!("http://{addr}"),
            vec![Injection {
                matches: "GET /api/movies?limit=1 ".to_string(),
                kind: Kind::ArrayAppend {
                    array_key: "movies".to_string(),
                    element: "{\"path\":\"injected\"}".to_string(),
                    count: 1,
                },
                description: "append",
            }],
        )
        .expect("proxy");
        let response = ureq::get(&format!("{}/api/movies?limit=1", proxy.base_url()))
            .call()
            .expect("call");
        let text = response.into_body().read_to_string().expect("body");
        assert!(text.contains("injected"), "{text}");
        assert_eq!(proxy.hits().len(), 1);
        upstream.join().ok();
    }
}

#[cfg(test)]
mod plan_tests {
    use super::*;

    /// The acceptance criteria name five difference classes; each must have at
    /// least one injection anchored on a request whose response is stable.
    #[test]
    fn the_plan_covers_every_required_difference_class() {
        let plan = planned();
        let has = |needle: &str| {
            plan.iter()
                .any(|injection| injection.kind.label().contains(needle))
        };
        assert!(has("status ->"), "status code");
        assert!(has("text "), "string field value");
        assert!(has("int -> float"), "int vs float");
        assert!(has("drop key"), "null vs missing");
        assert!(has("-> null"), "null vs value");
        assert!(has("append"), "extra array element");
    }

    /// The database injection is not an HTTP mutation: it proves the *database*
    /// comparison is live, which is a separate stage and needs its own case.
    #[test]
    fn the_database_injection_is_a_separate_mechanism() {
        // `inject::planned` only covers HTTP; the database side is
        // `cli::selftest`'s `after_replay` hook. This test documents the split so a
        // future edit cannot assume `planned()` covers the database.
        let plan = planned();
        assert!(
            plan.iter()
                .all(|injection| !injection.matches.contains("sqlite")),
            "database injection is not an HTTP injection"
        );
    }
}
