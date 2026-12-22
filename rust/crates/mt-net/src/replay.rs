use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use sha2::{Digest, Sha256};
use url::{form_urlencoded, Url};

use crate::{Hop, NetError, Response, SendFuture, Transport};

/// Query parameters whose value was masked when the tape was recorded.
const PERSONAL: [&str; 8] = [
    "api_key",
    "apikey",
    "access_token",
    "token",
    "session_id",
    "guest_session_id",
    "user_id",
    "email",
];

/// Answers from recordings and refuses everything else. The default holds none.
#[derive(Default)]
pub struct Replay {
    directory: PathBuf,
    recordings: HashMap<String, Recording>,
}

#[derive(Deserialize)]
struct Recording {
    replay_key: String,
    status: u16,
    #[serde(default)]
    content_type: String,
    body_path: PathBuf,
    body_sha256: String,
}

impl std::fmt::Debug for Replay {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Replay")
            .field("directory", &self.directory)
            .field("recordings", &self.recordings.len())
            .finish()
    }
}

impl Replay {
    /// Reads `tape.jsonl` in `directory`, in the format of `fixtures/upstream`.
    ///
    /// # Errors
    ///
    /// When the tape is missing, empty or malformed.
    pub fn load(directory: &Path) -> Result<Self, NetError> {
        let failed = |reason: String| NetError::Upstream(format!("无法读取离线录制：{reason}"));
        let tape = std::fs::read_to_string(directory.join("tape.jsonl"))
            .map_err(|error| failed(error.to_string()))?;
        let recordings: HashMap<_, _> = tape
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| {
                serde_json::from_str::<Recording>(line).map(|it| (it.replay_key.clone(), it))
            })
            .collect::<Result<_, _>>()
            .map_err(|error| failed(error.to_string()))?;
        if recordings.is_empty() {
            return Err(failed("录制为空".to_string()));
        }
        Ok(Self {
            directory: directory.to_path_buf(),
            recordings,
        })
    }

    fn answer(&self, hop: &Hop) -> Result<Response, NetError> {
        let key = replay_key(&hop.method, &hop.url);
        let Some(recording) = self.recordings.get(&key) else {
            return Err(NetError::NotRecorded(key));
        };
        let body = std::fs::read(self.directory.join(&recording.body_path))
            .map_err(|error| NetError::Upstream(format!("无法读取离线录制：{error}")))?;
        let digest: String = Sha256::digest(&body)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        if digest != recording.body_sha256 {
            return Err(NetError::Upstream(format!("离线录制已损坏：{key}")));
        }
        Ok(Response {
            status: recording.status,
            headers: vec![("content-type".to_string(), recording.content_type.clone())],
            body: body.into(),
        })
    }
}

impl Transport for Replay {
    fn send(&self, hop: Hop) -> SendFuture<'_> {
        Box::pin(async move { self.answer(&hop) })
    }
}

/// The tape's key for a request; must stay identical to `canonical_url` in
/// `tools/golden/upstream_replay.py`.
#[must_use]
pub fn replay_key(method: &str, url: &Url) -> String {
    let mut pairs: Vec<(String, String)> =
        form_urlencoded::parse(url.query().unwrap_or("").as_bytes())
            .map(|(name, value)| {
                // The recorder decodes twice.
                let name = decode(&name);
                let value = if PERSONAL.contains(&name.to_lowercase().as_str()) {
                    "REDACTED".to_string()
                } else {
                    encode(&decode(&value), "")
                };
                (encode(&name, ""), value)
            })
            .collect();
    pairs.sort();
    let query: Vec<String> = pairs
        .into_iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect();
    let port = url.port().map(|it| format!(":{it}")).unwrap_or_default();
    let separator = if query.is_empty() { "" } else { "?" };
    format!(
        "{} {}://{}{port}{}{separator}{}",
        method.to_uppercase(),
        url.scheme(),
        url.host_str().unwrap_or_default(),
        encode(&decode(url.path()), "/:@!$&'()*+,;=~"),
        query.join("&"),
    )
}

fn decode(text: &str) -> String {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let [first, tail @ ..] = rest {
        let escaped = match (first, tail) {
            (b'%', [high, low, ..]) => hex(*high).zip(hex(*low)),
            _ => None,
        };
        if let Some((high, low)) = escaped {
            bytes.push(high << 4 | low);
            rest = &tail[2..];
        } else {
            bytes.push(*first);
            rest = tail;
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn hex(digit: u8) -> Option<u8> {
    char::from(digit)
        .to_digit(16)
        .and_then(|it| u8::try_from(it).ok())
}

fn encode(text: &str, safe: &str) -> String {
    text.bytes()
        .map(|byte| {
            let kept = byte.is_ascii_alphanumeric()
                || b"_.-~".contains(&byte)
                || safe.as_bytes().contains(&byte);
            if kept {
                char::from(byte).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect()
}
