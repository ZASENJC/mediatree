//! Error envelope — a byte-for-byte reproduction of FastAPI's error responses.
//!
//! `docs/rust-refactor/03-contracts.md` §1.1 fixes seven scenarios. Five of them
//! are "an HTTP status plus a `detail` value", and the contract is *not* free to
//! improve them: the frozen frontend reads `detail` and renders it, and the A6
//! corpus records the exact text (`"Not Found"`, `"Movie not found"`,
//! `"media_root required"`, the Chinese updater messages, …).
//!
//! | scenario | status | body |
//! |---|---|---|
//! | business error (`HTTPException`) | as raised | `{"detail": "<text>"}` |
//! | request validation failure | 422 | `{"detail": [{"type","loc","msg","input",…}]}` |
//! | unauthenticated | 401 | `{"detail": "Unauthorized"}` |
//! | module unavailable | 503 | `{"detail": "模块暂不可用", "code": "module_unavailable", "module": "<id>"}` |
//! | storage unavailable | 503 | `{"detail": "存储服务暂不可用", "code": "storage_unavailable"}` |
//! | plugin unavailable | 503 | `{"detail": "刮削插件暂不可用", "code": "plugin_unavailable", "plugin": "<name>"}` |
//! | unhandled exception | 500 | `{"detail": "Internal Server Error"}` |
//!
//! Only the three 503 shapes add a `code` field. Everything else stays exactly
//! `{"detail": ...}` so an old frontend cannot tell the rewrite apart.
//!
//! # Why the variants are a closed enum
//!
//! A "just build a `serde_json::json!` inline" approach is what drifted in the
//! Python backend: `main.py` returns `detail` strings from 60+ call sites and
//! several of them omit the `detail` key entirely (`{"ok": false, "error": …}` in
//! `save_progress`, `{"error": "Not found"}` in `/api/javdb/fetch`). Those are
//! *success* payloads with an error inside, not the envelope, and they stay on
//! their own response DTOs. [`ErrorEnvelope`] only models the HTTP-level envelope.

use std::fmt;

use serde::{Deserialize, Serialize};

/// The `detail` value of a FastAPI error response.
///
/// FastAPI emits two shapes and only two: a string for `HTTPException`, and a
/// list of validation entries for `RequestValidationError`. Keeping this an enum
/// means a caller cannot accidentally serialize `{"detail": 42}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Detail {
    /// `{"detail": "Not Found"}`
    Text(String),
    /// `{"detail": [{"type": "int_parsing", …}]}`
    Validation(Vec<ValidationError>),
}

impl Detail {
    /// The message when this is the plain-text shape.
    #[must_use]
    pub fn as_text(&self) -> Option<&str> {
        match self {
            Detail::Text(text) => Some(text),
            Detail::Validation(_) => None,
        }
    }
}

impl fmt::Display for Detail {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Detail::Text(text) => formatter.write_str(text),
            Detail::Validation(errors) => {
                formatter.write_str("validation failed: ")?;
                for (index, error) in errors.iter().enumerate() {
                    if index > 0 {
                        formatter.write_str("; ")?;
                    }
                    write!(formatter, "{} at {}", error.msg, error.loc.join("."))?;
                }
                Ok(())
            }
        }
    }
}

/// One entry of a FastAPI 422 `detail` array.
///
/// The field set and the field *order* come from the A6 recordings (11 samples,
/// all four orders identical): `type`, `loc`, `msg`, `input`. `input` is the raw
/// offending value, so it is typed as [`serde_json::Value`] — the corpus contains
/// both `"abc"` and `null` for it, and FastAPI echoes whatever the client sent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidationError {
    /// Pydantic's error kind, e.g. `int_parsing`, `bool_parsing`, `missing`.
    #[serde(rename = "type")]
    pub kind: String,
    /// Where the failure happened: `["query","lines"]`, `["path","movie_id"]`, …
    pub loc: Vec<String>,
    /// The human-readable message, e.g. `Field required`.
    pub msg: String,
    /// The offending input, echoed verbatim.
    pub input: serde_json::Value,
}

/// The full error response body.
///
/// Serialization order is `detail`, then the optional `code` / `module` /
/// `plugin` keys, matching both the Python originals and the 503 shapes added by
/// this rewrite. `#[serde(skip_serializing_if = "Option::is_none")]` is what
/// keeps `{"detail": "Not Found"}` from growing a `"code": null`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorEnvelope {
    /// The FastAPI-compatible `detail` value.
    pub detail: Detail,
    /// Machine-readable reason. Only present on the 503 scenarios.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<ErrorCode>,
    /// Module id, for [`ErrorCode::ModuleUnavailable`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub module: Option<String>,
    /// Plugin name, for [`ErrorCode::PluginUnavailable`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin: Option<String>,
}

/// The `code` values §1.1 defines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// A module that owns the route is not ready.
    ModuleUnavailable,
    /// storaged (the only writer) is not reachable.
    StorageUnavailable,
    /// A scraper plugin the route needs is disabled or crashed.
    PluginUnavailable,
}

impl ErrorCode {
    /// The wire spelling, identical to the serde output.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorCode::ModuleUnavailable => "module_unavailable",
            ErrorCode::StorageUnavailable => "storage_unavailable",
            ErrorCode::PluginUnavailable => "plugin_unavailable",
        }
    }
}

/// Set by a module on a `500` whose cause is a damaged `browser.db`. The gateway removes it
/// and tells the user what to do instead.
pub const DATABASE_DAMAGED_HEADER: &str = "x-mt-database-damaged";

/// Frozen user-facing error text.
///
/// These live here, not at the call sites, because `06-collaboration.md` red line
/// 9 requires the Chinese strings Python already ships to survive **character for
/// character**, and because the A6 corpus asserts them.
pub mod messages {
    /// §1.1 unauthenticated.
    pub const UNAUTHORIZED: &str = "Unauthorized";
    /// §1.1 unhandled exception. The stack trace never reaches the client.
    pub const INTERNAL_SERVER_ERROR: &str = "Internal Server Error";
    /// §1.1 module unavailable (03 §1.1, verbatim).
    pub const MODULE_UNAVAILABLE: &str = "模块暂不可用";
    /// §1.1 storage unavailable (03 §1.1, verbatim).
    pub const STORAGE_UNAVAILABLE: &str = "存储服务暂不可用";
    /// §1.1 plugin unavailable (03 §1.1, verbatim).
    pub const PLUGIN_UNAVAILABLE: &str = "刮削插件暂不可用";
    /// Starlette's 404 for an unknown path — the single most common corpus body
    /// (27 of 33 404 rows), so it is named rather than retyped.
    pub const NOT_FOUND: &str = "Not Found";
    /// Starlette's 405.
    pub const METHOD_NOT_ALLOWED: &str = "Method Not Allowed";
    /// `HTTPException(status_code=400)` with no explicit detail.
    pub const BAD_REQUEST: &str = "Bad Request";
}

impl ErrorEnvelope {
    /// `401 {"detail": "Unauthorized"}`
    #[must_use]
    pub fn unauthorized() -> Self {
        Self::text(messages::UNAUTHORIZED)
    }

    /// `404 {"detail": "Not Found"}`
    #[must_use]
    pub fn not_found() -> Self {
        Self::text(messages::NOT_FOUND)
    }

    /// `405 {"detail": "Method Not Allowed"}`
    #[must_use]
    pub fn method_not_allowed() -> Self {
        Self::text(messages::METHOD_NOT_ALLOWED)
    }

    /// `500 {"detail": "Internal Server Error"}`
    ///
    /// Deliberately carries no diagnostic: the Python backend already swallows
    /// the traceback (FastAPI's default handler logs it server-side), and 03 §1.1
    /// forbids returning a stack to the client.
    #[must_use]
    pub fn internal_server_error() -> Self {
        Self::text(messages::INTERNAL_SERVER_ERROR)
    }

    /// `{"detail": "<text>"}` with no `code`.
    #[must_use]
    pub fn text(detail: impl Into<String>) -> Self {
        Self {
            detail: Detail::Text(detail.into()),
            code: None,
            module: None,
            plugin: None,
        }
    }

    /// `422 {"detail": [...]}` from Pydantic-style validation failures.
    #[must_use]
    pub fn validation(errors: Vec<ValidationError>) -> Self {
        Self {
            detail: Detail::Validation(errors),
            code: None,
            module: None,
            plugin: None,
        }
    }

    /// `503` — module unavailable. `03 §1.1` / `02 §4`.
    #[must_use]
    pub fn module_unavailable(module: impl Into<String>) -> Self {
        Self {
            detail: Detail::Text(messages::MODULE_UNAVAILABLE.to_string()),
            code: Some(ErrorCode::ModuleUnavailable),
            module: Some(module.into()),
            plugin: None,
        }
    }

    /// `503` — storaged unavailable.
    #[must_use]
    pub fn storage_unavailable() -> Self {
        Self {
            detail: Detail::Text(messages::STORAGE_UNAVAILABLE.to_string()),
            code: Some(ErrorCode::StorageUnavailable),
            module: None,
            plugin: None,
        }
    }

    /// `503` — scraper plugin unavailable.
    #[must_use]
    pub fn plugin_unavailable(plugin: impl Into<String>) -> Self {
        Self {
            detail: Detail::Text(messages::PLUGIN_UNAVAILABLE.to_string()),
            code: Some(ErrorCode::PluginUnavailable),
            module: None,
            plugin: Some(plugin.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render(envelope: &ErrorEnvelope) -> String {
        serde_json::to_string(envelope).expect("error envelopes are always serializable")
    }

    /// The A6 corpus bodies, asserted against the constructors that produce them.
    #[test]
    fn matches_the_recorded_python_bodies() {
        assert_eq!(
            render(&ErrorEnvelope::unauthorized()),
            r#"{"detail":"Unauthorized"}"#
        );
        assert_eq!(
            render(&ErrorEnvelope::not_found()),
            r#"{"detail":"Not Found"}"#
        );
        assert_eq!(
            render(&ErrorEnvelope::method_not_allowed()),
            r#"{"detail":"Method Not Allowed"}"#
        );
        assert_eq!(
            render(&ErrorEnvelope::internal_server_error()),
            r#"{"detail":"Internal Server Error"}"#
        );
        // seq 65 / 162 / 166 / 180 / 239 in fixtures/http-corpus/*.jsonl.
        assert_eq!(
            render(&ErrorEnvelope::text("folder required")),
            r#"{"detail":"folder required"}"#
        );
    }

    /// §1.1's three new 503 shapes, in both `detail` and `code` order.
    #[test]
    fn the_new_503_envelopes_keep_detail_first() {
        assert_eq!(
            render(&ErrorEnvelope::module_unavailable("catalog")),
            r#"{"detail":"模块暂不可用","code":"module_unavailable","module":"catalog"}"#
        );
        assert_eq!(
            render(&ErrorEnvelope::storage_unavailable()),
            r#"{"detail":"存储服务暂不可用","code":"storage_unavailable"}"#
        );
        assert_eq!(
            render(&ErrorEnvelope::plugin_unavailable("javdatabase")),
            r#"{"detail":"刮削插件暂不可用","code":"plugin_unavailable","plugin":"javdatabase"}"#
        );
    }

    /// The 422 shape, byte-for-byte as recorded by A6 (seq 42).
    #[test]
    fn validation_errors_round_trip_from_the_corpus() {
        let recorded = r#"{"detail":[{"type":"int_parsing","loc":["path","movie_id"],"msg":"Input should be a valid integer, unable to parse string as an integer","input":"abc"}]}"#;
        let parsed: ErrorEnvelope =
            serde_json::from_str(recorded).expect("recorded 422 body must parse");
        assert_eq!(render(&parsed), recorded);
        match &parsed.detail {
            Detail::Validation(errors) => {
                assert_eq!(errors.len(), 1);
                assert_eq!(errors[0].kind, "int_parsing");
                assert_eq!(errors[0].loc, ["path", "movie_id"]);
                assert_eq!(errors[0].input, serde_json::json!("abc"));
            }
            Detail::Text(text) => panic!("expected a validation envelope, got text {text:?}"),
        }
    }

    /// A missing `input` in the recorded no-value case must stay `null`, not
    /// vanish: seq 91 / 189 record `"input": null`.
    #[test]
    fn a_missing_input_is_recorded_as_null() {
        let recorded = r#"{"detail":[{"type":"missing","loc":["query","version"],"msg":"Field required","input":null}]}"#;
        let parsed: ErrorEnvelope = serde_json::from_str(recorded).expect("parse");
        assert_eq!(render(&parsed), recorded);
    }

    /// `code: None` must not serialize as `"code": null`; the 401/404/422/500
    /// shapes are asserted by the corpus round-trip test, and this pins the
    /// mechanism.
    #[test]
    fn absent_optional_keys_are_omitted_not_nulled() {
        let rendered = render(&ErrorEnvelope::text("x"));
        assert!(!rendered.contains("code"));
        assert!(!rendered.contains("module"));
        assert!(!rendered.contains("plugin"));
    }

    #[test]
    fn error_codes_have_stable_wire_names() {
        assert_eq!(ErrorCode::ModuleUnavailable.as_str(), "module_unavailable");
        assert_eq!(
            ErrorCode::StorageUnavailable.as_str(),
            "storage_unavailable"
        );
        assert_eq!(ErrorCode::PluginUnavailable.as_str(), "plugin_unavailable");
        assert_eq!(
            serde_json::to_string(&ErrorCode::PluginUnavailable).unwrap(),
            r#""plugin_unavailable""#
        );
    }
}
