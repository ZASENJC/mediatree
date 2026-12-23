//! Corpus loading: `fixtures/http-corpus/{normal,boundary,error}.jsonl`.
//!
//! A6 recorded three files and `<their README>` is explicit that they must be
//! merged and replayed in `seq` order: the corpus contains write requests, and
//! later cases depend on earlier writes. Loading refuses a corpus that is not
//! contiguous from 1 for exactly that reason — a gap would silently change what
//! the later cases observe.

use std::path::Path;

use serde_json::Value;

pub const CLASS_FILES: [&str; 3] = ["normal.jsonl", "boundary.jsonl", "error.jsonl"];

/// The only placeholder the corpus is allowed to contain (A6 README section 3).
pub const DATA_DIR_PLACEHOLDER: &str = "${DATA_DIR}";

#[derive(Debug, Clone)]
pub struct Case {
    pub seq: u64,
    pub case_id: String,
    pub route_id: String,
    pub class: String,
    pub request: Request,
    pub response: RecordedResponse,
    /// JSON paths whose value changes between recordings (A6 `volatile`).
    pub volatile: Vec<String>,
    /// `ORDER BY RANDOM()` route: compare as a set (A6 `unordered`).
    pub unordered: bool,
    /// Response value depends on the host (A6 `environment_dependent`).
    pub environment_dependent: bool,
    /// DIFF ids A6 recorded for this case. Advisory only: `rules.rs` decides.
    pub diffs: Vec<String>,
    pub notes: Vec<String>,
    /// Where this response body must be written before a later case can use it.
    ///
    /// A6's recorder has a `save_body_to` option that writes `GET /api/backup`'s
    /// bytes into the data directory so the following `/api/restore/upload` can
    /// feed them back ("自产自销"). The recorder did not persist the field itself,
    /// only the sentence describing it in `notes`
    /// ("响应正文已落盘到 ${DATA_DIR}/backups/self-backup.db"), so it is recovered
    /// from there. Without it the upload case has no input file and the restore
    /// path is never exercised.
    pub save_body_to: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub query: Vec<(String, String)>,
    pub headers: Vec<(String, String)>,
    /// `none` / `app-basic` / `app-basic(new-password)`.
    pub auth: String,
    pub body: Body,
}

#[derive(Debug, Clone)]
pub enum Body {
    None,
    Json(Value),
    Multipart(Vec<MultipartPart>),
    /// Sent as it is, for bodies that are not valid JSON.
    Raw {
        content_type: String,
        text: String,
    },
}

#[derive(Debug, Clone)]
pub struct MultipartPart {
    pub field: String,
    pub filename: String,
    pub content_type: String,
    /// Where the bytes come from. A6 has two kinds: a committed asset under
    /// `assets/`, and a file the server generated during its own run (the
    /// "self-backup" case, which feeds `GET /api/backup` output into
    /// `POST /api/restore/upload`).
    pub source: PartSource,
}

#[derive(Debug, Clone)]
pub enum PartSource {
    /// Relative to the corpus directory, e.g. `assets/cover.jpg`.
    Asset(String),
    /// Relative to *this side's* data directory; recorded as `${DATA_DIR}/...`.
    Generated(String),
}

#[derive(Debug, Clone, Default)]
pub struct RecordedResponse {
    /// `None` means the request failed at the transport layer (A6 records one).
    pub status: Option<u16>,
    pub body: Option<RecordedBody>,
}

#[derive(Debug, Clone)]
pub struct RecordedBody {
    pub encoding: String,
    /// Original text when `inline` is true; empty otherwise.
    pub text: String,
    pub sha256: Option<String>,
    pub length: Option<u64>,
    pub content_type: String,
    pub inline: bool,
}

impl RecordedBody {
    /// The parsed JSON value, when the recording kept the text and it parses.
    ///
    /// Parsing here (not at compare time) keeps float/int fidelity visible: the
    /// corpus stores the exact bytes Python sent, so `1` and `1.0` stay distinct.
    pub fn json(&self) -> Result<Option<Value>, String> {
        if !self.inline || self.encoding != "utf-8-json" {
            return Ok(None);
        }
        serde_json::from_str(&self.text)
            .map(Some)
            .map_err(|error| format!("recorded body is not valid JSON: {error}"))
    }
}

pub struct Corpus {
    pub cases: Vec<Case>,
}

impl Corpus {
    pub fn load(dir: &Path) -> Result<Self, String> {
        if !dir.is_dir() {
            return Err(format!("corpus directory not found: {}", dir.display()));
        }
        let mut cases = Vec::new();
        for name in CLASS_FILES {
            let path = dir.join(name);
            let text = std::fs::read_to_string(&path)
                .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
            for (index, line) in text.lines().enumerate() {
                if line.trim().is_empty() {
                    continue;
                }
                let value: Value = serde_json::from_str(line).map_err(|error| {
                    format!("{}:{}: invalid JSON: {error}", path.display(), index + 1)
                })?;
                cases.push(parse_case(&value, &path, index + 1)?);
            }
        }
        cases.sort_by_key(|case| case.seq);
        for (expected, case) in cases.iter().enumerate() {
            let expected = expected as u64 + 1;
            if case.seq != expected {
                return Err(format!(
                    "corpus is not contiguous: expected seq {expected}, found {} ({})",
                    case.seq, case.case_id
                ));
            }
        }
        if cases.is_empty() {
            return Err(format!("corpus directory {} is empty", dir.display()));
        }
        Ok(Corpus { cases })
    }
}

fn parse_case(value: &Value, path: &Path, lineno: usize) -> Result<Case, String> {
    let where_ = format!("{}:{}", path.display(), lineno);
    let seq = value
        .get("seq")
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("{}: missing `seq`", where_))?;
    let request = value
        .get("request")
        .ok_or_else(|| format!("{}: case {seq} has no `request`", where_))?;
    let response = value
        .get("response")
        .ok_or_else(|| format!("{}: case {seq} has no `response`", where_))?;
    let mut query = Vec::new();
    if let Some(map) = request.get("query").and_then(Value::as_object) {
        for (key, item) in map {
            if let Some(text) = item.as_str() {
                query.push((key.clone(), text.to_string()));
            } else {
                query.push((key.clone(), item.to_string()));
            }
        }
    }
    let mut headers = Vec::new();
    if let Some(map) = request.get("headers").and_then(Value::as_object) {
        for (key, item) in map {
            if let Some(text) = item.as_str() {
                headers.push((key.clone(), text.to_string()));
            }
        }
    }
    let body = parse_body(request.get("body"), seq, &where_)?;
    let body_recorded = response.get("body").and_then(|body| {
        if body.is_null() {
            return None;
        }
        Some(RecordedBody {
            encoding: body
                .get("encoding")
                .and_then(Value::as_str)
                .unwrap_or("binary")
                .to_string(),
            text: body
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            sha256: body
                .get("sha256")
                .and_then(Value::as_str)
                .map(str::to_string),
            length: body.get("length").and_then(Value::as_u64),
            content_type: body
                .get("content_type")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            inline: body.get("inline").and_then(Value::as_bool).unwrap_or(false),
        })
    });
    // `response.content_type` is what the drift check compares against the live
    // content type, so keep it.
    // The recorded response is *evidence*, and the harness consumes it to check that
    // its own replay inputs are the ones the recording was made with: an inline JSON
    // body that no longer parses, or a binary record without a digest, means the
    // corpus was edited by hand and every later comparison rests on nothing.
    let recorded = body_recorded.as_ref().map(|body| body.json()).transpose()?;
    if let Some(body) = &body_recorded {
        match body.encoding.as_str() {
            "utf-8-json" => {
                if recorded.is_none() && body.inline {
                    return Err(format!(
                        "{}: case {seq} recorded an inline JSON body that does not parse",
                        where_
                    ));
                }
            }
            "binary" => {
                if body.sha256.is_none() || body.length.is_none() {
                    return Err(format!(
                        "{}: case {seq} recorded a binary body without sha256/length",
                        where_
                    ));
                }
            }
            "utf-8-text" => {}
            other => {
                return Err(format!(
                    "{}: case {seq} has unknown body encoding `{other}`",
                    where_
                ))
            }
        }
    }
    // A6 stores the response headers lowercase (its whitelist pass lowercases them);
    // a mixed-case edit would silently stop matching the comparison whitelist, so
    // the loader validates the shape even though only `status` and the body's
    // content type feed the baseline-drift check.
    if let Some(map) = response.get("headers").and_then(Value::as_object) {
        for (key, item) in map {
            if item.as_str().is_none() {
                return Err(format!(
                    "{}: case {seq} header `{key}` is not a string",
                    where_
                ));
            }
        }
    }
    // A recorded transport failure must carry a status of `null` *and* an error
    // string; one without the other means the corpus was hand-edited.
    if response
        .get("status")
        .map(|value| value.is_null())
        .unwrap_or(true)
    {
        let has_error = response
            .get("error")
            .and_then(Value::as_str)
            .map(|text| !text.is_empty())
            .unwrap_or(false);
        if !has_error {
            return Err(format!(
                "{}: case {seq} has neither a status nor an error",
                where_
            ));
        }
    }
    // Headers are recorded lowercase by A6 (its whitelist pass lowercases them);
    // a mixed-case edit would silently stop matching the comparison whitelist.
    if let Some(map) = response.get("headers").and_then(Value::as_object) {
        for key in map.keys() {
            if key.to_ascii_lowercase() != *key {
                return Err(format!(
                    "{}: case {seq} recorded header `{key}` is not lowercase",
                    where_
                ));
            }
        }
    }
    Ok(Case {
        seq,
        case_id: string_value(value, "case_id", seq, &where_)?,
        route_id: string_value(value, "route_id", seq, &where_)?,
        class: string_value(value, "class", seq, &where_)?,
        request: Request {
            method: string_value(request, "method", seq, &where_)?,
            path: string_value(request, "path", seq, &where_)?,
            query,
            headers,
            auth: string_value(request, "auth", seq, &where_)?,
            body,
        },
        response: RecordedResponse {
            status: response
                .get("status")
                .and_then(Value::as_u64)
                .map(|s| s as u16),
            body: body_recorded,
        },
        volatile: string_list(value.get("volatile")),
        unordered: value
            .get("unordered")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        environment_dependent: value
            .get("environment_dependent")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        diffs: string_list(value.get("diffs")),
        save_body_to: parse_save_body_to(&string_list(value.get("notes"))),
        notes: string_list(value.get("notes")),
    })
}

fn parse_body(node: Option<&Value>, seq: u64, where_: &str) -> Result<Body, String> {
    let Some(node) = node else {
        return Ok(Body::None);
    };
    if node.is_null() {
        return Ok(Body::None);
    }
    match node.get("kind").and_then(Value::as_str) {
        Some("json") => Ok(Body::Json(node.get("json").cloned().unwrap_or(Value::Null))),
        Some("multipart") => {
            let mut parts = Vec::new();
            let files = node
                .get("files")
                .and_then(Value::as_object)
                .ok_or_else(|| format!("{}: case {seq} multipart body has no `files`", where_))?;
            for (field, meta) in files {
                let (source, filename) = if let Some(asset) =
                    meta.get("asset").and_then(Value::as_str)
                {
                    (
                        PartSource::Asset(asset.to_string()),
                        asset.rsplit('/').next().unwrap_or(asset).to_string(),
                    )
                } else if let Some(generated) =
                    meta.get("generated_at_record_time").and_then(Value::as_str)
                {
                    (
                        PartSource::Generated(generated.to_string()),
                        generated
                            .rsplit('/')
                            .next()
                            .unwrap_or(generated)
                            .to_string(),
                    )
                } else {
                    return Err(format!(
                        "{}: case {seq} multipart entry `{field}` names neither `asset` nor `generated_at_record_time`",
                        where_
                    ));
                };
                parts.push(MultipartPart {
                    field: field.clone(),
                    filename,
                    content_type: meta
                        .get("content_type")
                        .and_then(Value::as_str)
                        .unwrap_or("application/octet-stream")
                        .to_string(),
                    source,
                });
            }
            Ok(Body::Multipart(parts))
        }
        Some("raw") => Ok(Body::Raw {
            content_type: string_value(node, "content_type", seq, where_)?,
            text: string_value(node, "text", seq, where_)?,
        }),
        other => Err(format!(
            "{}: case {seq} has unsupported body kind {other:?}",
            where_
        )),
    }
}

fn string_value(node: &Value, key: &str, seq: u64, where_: &str) -> Result<String, String> {
    node.get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| format!("{}: case {seq} has no `{key}`", where_))
}

/// Recover `save_body_to` from A6's note sentence.
fn parse_save_body_to(notes: &[String]) -> Option<String> {
    const MARKER: &str = "已落盘到";
    for note in notes {
        let Some(index) = note.find(MARKER) else {
            continue;
        };
        let tail = note[index + MARKER.len()..].trim_start();
        let end = tail.find(['，', ',', '。', ' ']).unwrap_or(tail.len());
        let candidate = tail[..end].trim();
        if candidate.contains(DATA_DIR_PLACEHOLDER) {
            return Some(candidate.to_string());
        }
    }
    None
}

fn string_list(node: Option<&Value>) -> Vec<String> {
    node.and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// Replace `${DATA_DIR}` with this run's data directory, recursively.
///
/// A6's README says only `${DATA_DIR}` may appear, but the recording does not
/// always keep it: `backup.restore.normal` recorded the *substituted* absolute
/// path (`/private/var/.../T/a6-corpus-data-xxxx/backups/corpus-restore.db`),
/// because the recorder replaced the placeholder before recording the request and
/// only kept the pre-substitution form in its own source. Replaying that literal
/// path fails with 400 `Backup file not found` on both sides — which does compare
/// equal, but silently skips the restore branch entirely.
///
/// So: when a string looks like a path under a data directory (`.../backups/x.db`)
/// and that exact file does not exist here, the *tail* is re-rooted at this run's
/// data directory. Only the segment from `/backups/`, `/covers/`, `/stills/`,
/// `/fonts/`, `/releases/` or `/updates/` onward is kept, and only when the file
/// then exists; anything else is left alone so a genuinely wrong path still fails.
pub fn substitute(value: &Value, data_dir: &str) -> Value {
    match value {
        Value::String(text) => Value::String(substitute_path(text, data_dir)),
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| substitute(item, data_dir))
                .collect(),
        ),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, item)| (key.clone(), substitute(item, data_dir)))
                .collect(),
        ),
        other => other.clone(),
    }
}

pub fn substitute_text(text: &str, data_dir: &str) -> String {
    substitute_path(text, data_dir)
}

/// The data-directory subdirectories a recorded absolute path may point into.
const DATA_SUBDIRS: [&str; 6] = [
    "backups", "covers", "stills", "fonts", "releases", "updates",
];

/// Is `path` inside `data_dir` (comparing resolved spellings)?
fn under_data_dir(path: &str, data_dir: &str) -> bool {
    let resolved = |value: &str| {
        std::fs::canonicalize(value).unwrap_or_else(|_| std::path::PathBuf::from(value))
    };
    resolved(path).starts_with(resolved(data_dir))
}

fn substitute_path(text: &str, data_dir: &str) -> String {
    let replaced = text.replace(DATA_DIR_PLACEHOLDER, data_dir);
    if replaced != text {
        return replaced;
    }
    if !replaced.starts_with('/') || data_dir.is_empty() {
        return replaced;
    }
    // Already inside *this* side's data directory: use it verbatim. The check is
    // "inside this run's data dir", not "does this path exist": A6 recorded a
    // literal `/private/var/.../T/a6-corpus-data-xxxx/backups/...` path, and a
    // leftover recording directory from the machine that produced the corpus would
    // satisfy `exists()` and silently keep the wrong file — the restore then reads
    // a database that has nothing to do with this run.
    if under_data_dir(&replaced, data_dir) {
        return replaced;
    }
    for subdir in DATA_SUBDIRS {
        let marker = format!("/{subdir}/");
        let Some(index) = replaced.find(&marker) else {
            continue;
        };
        let candidate = std::path::Path::new(data_dir).join(&replaced[index + 1..]);
        if candidate.exists() {
            return candidate.to_string_lossy().to_string();
        }
    }
    replaced
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_already_substituted_absolute_path_is_re_rooted_at_this_run_s_data_dir() {
        let dir = std::env::temp_dir().join(format!("a10-subst-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("backups")).unwrap();
        std::fs::write(dir.join("backups/corpus-restore.db"), b"x").unwrap();
        let data = dir.to_string_lossy().to_string();
        let recorded =
            "/private/var/folders/xb/whatever/T/a6-corpus-data-zzz/backups/corpus-restore.db";
        let value = json!({"path": recorded});
        assert_eq!(
            substitute(&value, &data),
            json!({"path": format!("{data}/backups/corpus-restore.db")})
        );
        // A path outside any data subdirectory stays verbatim.
        // A file that does not exist under this run's data dir is left alone, so a
        // genuinely wrong path still produces the real error.
        let value =
            json!({"path": "/private/var/folders/xb/T/a6-corpus-data-zzz/backups/missing.db"});
        assert_eq!(substitute(&value, &data)["path"], value["path"]);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_leftover_recording_directory_on_disk_does_not_win() {
        // The failure this guards against: A6's recording temp directory still
        // exists on the machine, so `exists()` said "already fine" and the harness
        // restored a database from a *different* run. The new rule is "inside this
        // side's data dir", which cannot be satisfied by an unrelated directory.
        let dir = std::env::temp_dir().join(format!("a10-leftover-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("backups")).unwrap();
        std::fs::write(dir.join("backups/corpus-restore.db"), b"this run").unwrap();
        let data = dir.to_string_lossy().to_string();

        let leftover = std::env::temp_dir().join(format!("a10-old-{}", std::process::id()));
        std::fs::create_dir_all(leftover.join("backups")).unwrap();
        std::fs::write(leftover.join("backups/corpus-restore.db"), b"stale run").unwrap();
        let recorded = format!("{}/backups/corpus-restore.db", leftover.to_string_lossy());
        assert!(
            std::path::Path::new(&recorded).exists(),
            "the decoy must exist"
        );

        let value = json!({"path": recorded});
        assert_eq!(
            substitute(&value, &data)["path"],
            json!(format!("{data}/backups/corpus-restore.db"))
        );
        std::fs::remove_dir_all(&dir).ok();
        std::fs::remove_dir_all(&leftover).ok();
    }

    #[test]
    fn a_recorded_path_outside_any_data_subdir_is_not_rewritten() {
        let value = json!({"path": "/private/var/folders/xb/T/a6-corpus-data-zzz/secret.txt"});
        assert_eq!(substitute(&value, "/tmp/run/data")["path"], value["path"]);
    }

    #[test]
    fn recovers_save_body_to_from_the_note_a6_kept() {
        assert_eq!(
            parse_save_body_to(&[
                "core 备份走 sqlite3.backup()（正确的那个）；文件名带时间戳".to_string(),
                "响应正文已落盘到 ${DATA_DIR}/backups/self-backup.db，作为后续请求的输入"
                    .to_string(),
            ]),
            Some("${DATA_DIR}/backups/self-backup.db".to_string())
        );
        assert_eq!(parse_save_body_to(&["no marker here".to_string()]), None);
    }

    #[test]
    fn substitutes_only_the_data_dir_placeholder() {
        let value = json!({"path": "${DATA_DIR}/backups/x.db", "keep": "${OTHER}", "n": 1});
        assert_eq!(
            substitute(&value, "/tmp/run/data"),
            json!({"path": "/tmp/run/data/backups/x.db", "keep": "${OTHER}", "n": 1})
        );
    }

    #[test]
    fn parses_a_recorded_body_keeping_int_and_float_distinct() {
        let body = RecordedBody {
            encoding: "utf-8-json".into(),
            text: "{\"a\":1,\"b\":1.0,\"c\":null}".into(),
            sha256: None,
            length: None,
            content_type: "application/json".into(),
            inline: true,
        };
        let value = body.json().expect("parses").expect("inline json");
        assert!(value["a"].is_i64());
        assert!(value["b"].is_f64());
        assert!(value["c"].is_null());
    }

    #[test]
    fn a_non_inline_body_has_no_json_value() {
        let body = RecordedBody {
            encoding: "binary".into(),
            text: String::new(),
            sha256: Some("x".into()),
            length: Some(10),
            content_type: "application/octet-stream".into(),
            inline: false,
        };
        assert!(body.json().expect("ok").is_none());
    }
}
