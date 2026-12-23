//! A minimal blocking HTTP client for replay.
//!
//! Why not a full HTTP stack: the harness must send exactly what A6 recorded,
//! including `Connection: close`, a `Range` header that Python answers with a
//! negative `Content-Length`, and a request that makes the server drop the
//! connection. Those are properties of the *transport*, not of a high-level
//! client, so `ureq` is used with redirects and status-as-error disabled: a 4xx
//! is a response to compare, and a redirect must be observed, not followed.
//!
//! Basic auth is applied here rather than stored in the corpus so the corpus
//! never carries a credential (A6 records only `app-basic` /
//! `app-basic(new-password)`).

use flate2::read::GzDecoder;
use std::io::Read;
use std::time::Duration;

use crate::corpus::{substitute, substitute_text, Body, MultipartPart, PartSource, Request};

/// A8/A6 recorded the corpus against `admin` / these two passwords (A6 README
/// section 5): the corpus's first write registers the admin, and the last one
/// changes the password. They are test fixtures, not secrets.
pub const ADMIN_USER: &str = "admin";
pub const OLD_PASSWORD: &str = "CorpusPass123";
pub const NEW_PASSWORD: &str = "CorpusPass456";

pub struct Response {
    pub status: Option<u16>,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub error: Option<String>,
    pub elapsed_ms: f64,
}

impl Response {
    pub fn header(&self, name: &str) -> Option<&str> {
        let name = name.to_ascii_lowercase();
        self.headers
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value.as_str())
    }
}

pub struct Client {
    agent: ureq::Agent,
    base_url: String,
    data_dir: String,
    corpus_dir: std::path::PathBuf,
}

impl Client {
    pub fn new(base_url: &str, data_dir: &str, corpus_dir: &std::path::Path) -> Self {
        // `http_status_as_error(false)`: a 4xx/5xx is a comparable response.
        // `max_redirects(0)`: matching httpx's `follow_redirects=False`, which is
        // what recorded the corpus. Without `accept_encoding` ureq asks for gzip, and
        // DIFF-013 then removes Content-Length from every larger right-hand response.
        let config = ureq::Agent::config_builder()
            .accept_encoding(ureq::config::AutoHeaderValue::None)
            .http_status_as_error(false)
            .max_redirects(0)
            .timeout_global(Some(Duration::from_secs(300)))
            .build();
        Client {
            agent: config.new_agent(),
            base_url: base_url.trim_end_matches('/').to_string(),
            data_dir: data_dir.to_string(),
            corpus_dir: corpus_dir.to_path_buf(),
        }
    }

    /// Replay one recorded request.
    ///
    /// `assets/*` multipart payloads come from the corpus directory; a
    /// `generated_at_record_time` payload is read from this side's own data
    /// directory (A6's "self-backup" case feeds a backup the server just
    /// produced back into `/api/restore/upload`).
    pub fn send(&self, request: &Request) -> Response {
        let started = std::time::Instant::now();
        let url = self.build_url(request);
        // One request type for every method: `ureq::Agent::run` takes an
        // `http::Request`, which keeps GET-with-no-body and POST-with-a-body in
        // a single code path (the ergonomic builders have distinct body types).
        let method = match ureq::http::Method::from_bytes(request.method.as_bytes()) {
            Ok(method) => method,
            Err(error) => {
                return Response {
                    status: None,
                    headers: Vec::new(),
                    body: Vec::new(),
                    error: Some(format!("invalid method {:?}: {error}", request.method)),
                    elapsed_ms: started.elapsed().as_secs_f64() * 1000.0,
                }
            }
        };
        let mut http_request = ureq::http::Request::builder()
            .method(method)
            .uri(url.as_str());
        for (name, value) in &request.headers {
            http_request =
                http_request.header(name.as_str(), substitute_text(value, &self.data_dir));
        }
        if let Some(credentials) = self.basic_auth(&request.auth) {
            http_request = http_request.header("Authorization", credentials.as_str());
        }
        // A6 recorded `Connection: close` on every request (uvicorn drops the
        // keep-alive connection after an unhandled 500). Send it too: a reused
        // connection would make the transport-error case flaky instead of fixed.
        http_request = http_request.header("Connection", "close");

        let payload: Vec<u8> = match &request.body {
            Body::None => Vec::new(),
            Body::Json(value) => {
                let substituted = substitute(value, &self.data_dir);
                if std::env::var_os("CONTRACT_HARNESS_TRACE_BODY").is_some() {
                    eprintln!(
                        "[trace] {} {} body -> {}",
                        request.method,
                        url,
                        serde_json::to_string(&substituted).unwrap_or_default()
                    );
                }
                http_request = http_request.header("Content-Type", "application/json");
                serde_json::to_vec(&substituted).unwrap_or_default()
            }
            Body::Raw { content_type, text } => {
                http_request = http_request.header("Content-Type", content_type.as_str());
                text.clone().into_bytes()
            }
            Body::Multipart(parts) => match self.multipart_body(parts) {
                Ok((content_type, payload)) => {
                    http_request = http_request.header("Content-Type", content_type.as_str());
                    payload
                }
                Err(error) => {
                    return Response {
                        status: None,
                        headers: Vec::new(),
                        body: Vec::new(),
                        error: Some(error),
                        elapsed_ms: started.elapsed().as_secs_f64() * 1000.0,
                    }
                }
            },
        };
        let http_request = match http_request.body(payload) {
            Ok(http_request) => http_request,
            Err(error) => {
                return Response {
                    status: None,
                    headers: Vec::new(),
                    body: Vec::new(),
                    error: Some(format!("cannot build request for {url}: {error}")),
                    elapsed_ms: started.elapsed().as_secs_f64() * 1000.0,
                }
            }
        };

        let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        match self.agent.run(http_request) {
            Ok(response) => Self::collect(response, elapsed_ms),
            Err(error) => Response {
                status: None,
                headers: Vec::new(),
                body: Vec::new(),
                error: Some(format!("{error}")),
                elapsed_ms,
            },
        }
    }

    fn collect(response: ureq::http::Response<ureq::Body>, elapsed_ms: f64) -> Response {
        let status = response.status().as_u16();
        let mut headers = Vec::new();
        for (name, value) in response.headers().iter() {
            headers.push((
                name.as_str().to_ascii_lowercase(),
                value.to_str().unwrap_or_default().to_string(),
            ));
        }
        let mut body = Vec::new();
        let mut error = None;
        let mut reader = response.into_body();
        // A body that fails mid-read is *not* an empty body: keep it as a
        // transport error so a truncated stream cannot masquerade as a match.
        match reader.read_to_vec() {
            Ok(bytes) => body = bytes,
            Err(read_error) => error = Some(format!("body read failed: {read_error}")),
        }
        // Compare what the browser sees; the header itself stays in the report.
        if headers.contains(&("content-encoding".into(), "gzip".into())) {
            let mut plain = Vec::new();
            match GzDecoder::new(body.as_slice()).read_to_end(&mut plain) {
                Ok(_) => body = plain,
                Err(gzip_error) => error = Some(format!("bad gzip body: {gzip_error}")),
            }
        }
        Response {
            status: Some(status),
            headers,
            body,
            error,
            elapsed_ms,
        }
    }

    fn build_url(&self, request: &Request) -> String {
        let path = substitute_text(&request.path, &self.data_dir);
        let mut url = format!("{}{}", self.base_url, path);
        if !request.query.is_empty() {
            let mut pairs = Vec::new();
            for (key, value) in &request.query {
                pairs.push(format!(
                    "{}={}",
                    percent_encode(key),
                    percent_encode(&substitute_text(value, &self.data_dir))
                ));
            }
            url.push('?');
            url.push_str(&pairs.join("&"));
        }
        url
    }

    fn basic_auth(&self, kind: &str) -> Option<String> {
        let password = match kind {
            "app-basic" => OLD_PASSWORD,
            "app-basic(new-password)" => NEW_PASSWORD,
            _ => return None,
        };
        Some(format!(
            "Basic {}",
            base64(format!("{ADMIN_USER}:{password}").as_bytes())
        ))
    }

    fn multipart_body(&self, parts: &[MultipartPart]) -> Result<(String, Vec<u8>), String> {
        let boundary = "----contract-harness-boundary-7d13f0";
        let mut payload = Vec::new();
        for part in parts {
            let bytes = self.part_payload(part)?;
            payload.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
            payload.extend_from_slice(
                format!(
                    "Content-Disposition: form-data; name=\"{}\"; filename=\"{}\"\r\n",
                    part.field, part.filename
                )
                .as_bytes(),
            );
            payload.extend_from_slice(
                format!("Content-Type: {}\r\n\r\n", part.content_type).as_bytes(),
            );
            payload.extend_from_slice(&bytes);
            payload.extend_from_slice(b"\r\n");
        }
        payload.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
        Ok((format!("multipart/form-data; boundary={boundary}"), payload))
    }

    fn part_payload(&self, part: &MultipartPart) -> Result<Vec<u8>, String> {
        let path = match &part.source {
            PartSource::Asset(relative) => self.corpus_dir.join(relative),
            PartSource::Generated(recorded) => {
                let relative = substitute_text(recorded, &self.data_dir);
                let relative = relative.trim_start_matches("${DATA_DIR}/");
                let path = std::path::PathBuf::from(relative);
                if path.is_absolute() {
                    path
                } else {
                    std::path::Path::new(&self.data_dir).join(path)
                }
            }
        };
        std::fs::read(&path).map_err(|error| {
            format!(
                "multipart payload {} for field `{}` is missing: {error}",
                path.display(),
                part.field
            )
        })
    }
}

fn percent_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*byte as char)
            }
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

fn base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in input.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let triple = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(TABLE[(triple >> 18) as usize & 63] as char);
        out.push(TABLE[(triple >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(triple >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[triple as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_encodes_query_values_like_python_does() {
        assert_eq!(
            percent_encode("葬送的芙莉莲 S01E01"),
            "%E8%91%AC%E9%80%81%E7%9A%84%E8%8A%99%E8%8E%89%E8%8E%B2%20S01E01"
        );
        assert_eq!(percent_encode("a-b_c.d~e"), "a-b_c.d~e");
        assert_eq!(percent_encode("+"), "%2B");
    }

    #[test]
    fn base64_matches_the_standard_alphabet_with_padding() {
        assert_eq!(
            base64(b"admin:CorpusPass123"),
            "YWRtaW46Q29ycHVzUGFzczEyMw=="
        );
        assert_eq!(base64(b"a"), "YQ==");
        assert_eq!(base64(b"ab"), "YWI=");
    }

    #[test]
    fn auth_kinds_map_to_the_two_recorded_passwords() {
        let client = Client::new("http://127.0.0.1:1", "/tmp", std::path::Path::new("/tmp"));
        assert!(client.basic_auth("none").is_none());
        assert_eq!(
            client.basic_auth("app-basic").unwrap(),
            "Basic YWRtaW46Q29ycHVzUGFzczEyMw=="
        );
        assert_eq!(
            client.basic_auth("app-basic(new-password)").unwrap(),
            "Basic YWRtaW46Q29ycHVzUGFzczQ1Ng=="
        );
    }

    #[test]
    fn builds_urls_with_substituted_paths_and_query() {
        let client = Client::new(
            "http://127.0.0.1:27581/",
            "/tmp/run/data",
            std::path::Path::new("/tmp"),
        );
        let request = Request {
            method: "GET".into(),
            path: "/api/media/${DATA_DIR}/x".into(),
            query: vec![("q".into(), "a b".into())],
            headers: vec![],
            auth: "none".into(),
            body: Body::None,
        };
        assert_eq!(
            client.build_url(&request),
            "http://127.0.0.1:27581/api/media//tmp/run/data/x?q=a%20b"
        );
    }
}
