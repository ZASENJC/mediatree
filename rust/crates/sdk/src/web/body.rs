use axum::body::Bytes;
use axum::extract::{FromRequest, Request};
use axum::http::{header, HeaderMap, HeaderValue};
use contracts::body::is_json;
use contracts::error::ValidationError;
use mt_store::pyjson::{py_json_dumps, Value};
use mt_store::pyjson_parse::{parse_json, ParseErrorKind};

use super::{to_json, Failure};

/// JSON 对象请求体，对应 FastAPI 的 `data: dict` 参数。成员保持客户端发送的顺序。
///
/// 缺失、`null`、不是对象、不是 JSON 时返回与 FastAPI 相同的 422。唯一的差别是部分非法
/// JSON 的 `ctx.error` 文字和偏移，见测试 `documented_json_invalid_gaps`。
#[derive(Debug, Clone, PartialEq)]
pub struct JsonObject(Vec<(String, Value)>);

impl<S: Send + Sync> FromRequest<S> for JsonObject {
    type Rejection = Failure;

    async fn from_request(request: Request, state: &S) -> Result<Self, Failure> {
        let headers = request.headers().clone();
        let raw = Bytes::from_request(request, state)
            .await
            .map_err(|error| Failure::text(error.status().as_u16(), error.body_text()))?;
        Self::read(&headers, &raw)
    }
}

impl JsonObject {
    /// 解析原始请求体。`Content-Type` 不是 JSON 时不解析，直接拒绝。
    pub fn read(headers: &HeaderMap, raw: &[u8]) -> Result<Self, Failure> {
        let content_type = headers.get(header::CONTENT_TYPE);
        if !raw.is_empty() && !is_json(content_type.map(HeaderValue::as_bytes)) {
            return Err(not_a_dictionary(String::from_utf8_lossy(raw).into()));
        }
        Self::parse(raw)
    }

    fn parse(raw: &[u8]) -> Result<Self, Failure> {
        if raw.is_empty() {
            return Err(Failure::missing_body());
        }
        let Ok(text) = std::str::from_utf8(raw) else {
            return Err(Failure::invalid_json(0, EXPECTING_VALUE));
        };
        if text.trim().is_empty() {
            return Err(Failure::invalid_json(text.len(), EXPECTING_VALUE));
        }
        let parsed = parse_json(text).map_err(|error| {
            let message = cpython_message(&error.kind, text, error.offset);
            Failure::invalid_json(error.offset, message)
        })?;
        match parsed {
            Value::Null => Err(Failure::missing_body()),
            Value::Object(pairs) => Ok(Self(pairs)),
            other => Err(not_a_dictionary(to_json(&other))),
        }
    }

    /// 成员 `key`。
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.0
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value)
    }

    /// 成员 `key`，只在它确实是字符串时返回。
    #[must_use]
    pub fn exact_string(&self, key: &str) -> Option<&str> {
        self.get(key)?.as_str()
    }

    /// 成员 `key` 的文本：缺失和 `null` 是 `None`，其他类型转成 JSON 文本。
    #[must_use]
    pub fn string(&self, key: &str) -> Option<String> {
        match self.get(key)? {
            Value::String(text) => Some(text.clone()),
            Value::Null => None,
            other => Some(py_json_dumps(other)),
        }
    }

    /// 成员 `key`，只在 [`is_truthy`] 时返回，对应 `data.get(key) or …`。
    #[must_use]
    pub fn truthy(&self, key: &str) -> Option<&Value> {
        self.get(key).filter(|value| is_truthy(value))
    }

    /// 是否出现了 `key`，包括值为 `null` 的情况。
    #[must_use]
    pub fn contains(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    /// 全部成员。
    #[must_use]
    pub fn pairs(&self) -> &[(String, Value)] {
        &self.0
    }
}

fn not_a_dictionary(input: serde_json::Value) -> Failure {
    Failure::validation(vec![ValidationError {
        kind: "dict_type".to_owned(),
        loc: vec!["body".to_owned()],
        msg: "Input should be a valid dictionary".to_owned(),
        input,
    }])
}

const EXPECTING_VALUE: &str = "Expecting value";
const EXPECTING_PROPERTY: &str = "Expecting property name enclosed in double quotes";

/// A best-effort CPython `json` decoder message for one parse error.
///
/// `text` and `offset` are needed for the one case where the kind is not enough:
/// CPython says "Expecting property name" when the decoder ran out of input *inside
/// an object* (`{`, `{oops`, `{"a": 1,}`) and "Expecting value" everywhere else
/// (`"  "`, `[`, `""`). The surrounding character is what tells the two apart.
fn cpython_message(kind: &ParseErrorKind, text: &str, offset: usize) -> &'static str {
    match kind {
        ParseErrorKind::UnexpectedEnd => {
            if inside_object(text, offset) {
                EXPECTING_PROPERTY
            } else {
                EXPECTING_VALUE
            }
        }
        // The inputs the probe recorded (`{`, `{oops`) fail while looking for a
        // member name, which CPython words exactly like this.
        ParseErrorKind::UnexpectedCharacter(_) => EXPECTING_PROPERTY,
        ParseErrorKind::InvalidLiteral => EXPECTING_VALUE,
        ParseErrorKind::UnterminatedString => "Unterminated string starting at",
        ParseErrorKind::InvalidEscape => "Invalid \\escape",
        ParseErrorKind::InvalidNumber => EXPECTING_VALUE,
        ParseErrorKind::TrailingData => "Extra data",
    }
}

fn inside_object(text: &str, offset: usize) -> bool {
    text[..offset.min(text.len())]
        .chars()
        .rev()
        .find(|character| !character.is_whitespace())
        .is_some_and(|character| character == '{' || character == ',')
}

/// Python 的真值判断：`null`、`false`、零和空的字符串、数组、对象为假。
#[must_use]
pub fn is_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Int(number) => *number != 0,
        Value::Float(number) => *number != 0.0,
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(members) => !members.is_empty(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn object_is_accepted() {
        let body = JsonObject::parse(br#"{"media_root": "fixtures/media", "password": "x"}"#)
            .expect("an object is a valid body");
        assert_eq!(body.string("media_root").as_deref(), Some("fixtures/media"));
        assert_eq!(body.exact_string("password"), Some("x"));
        assert!(!body.contains("missing"));
    }

    #[test]
    fn empty_object_is_valid_but_has_no_members() {
        let body = JsonObject::parse(b"{}").expect("{} is a valid dictionary");
        assert_eq!(body.string("media_root"), None);
    }

    #[test]
    fn null_member_is_not_a_string() {
        let body = JsonObject::parse(br#"{"media_root": null}"#).expect("valid object");
        assert!(body.contains("media_root"));
        assert_eq!(body.string("media_root"), None);
    }

    #[test]
    fn empty_body_is_missing() {
        match JsonObject::parse(b"") {
            Err(Failure::Validation(entries)) => {
                assert_eq!(entries[0].kind, "missing");
                assert_eq!(entries[0].loc, ["body"]);
                assert_eq!(entries[0].msg, "Field required");
                assert_eq!(entries[0].input, serde_json::Value::Null);
            }
            other => panic!("expected missing, got {other:?}"),
        }
    }

    #[test]
    fn json_null_is_missing() {
        match JsonObject::parse(b"null") {
            Err(Failure::Validation(entries)) => assert_eq!(entries[0].kind, "missing"),
            other => panic!("expected missing, got {other:?}"),
        }
    }

    #[test]
    fn array_is_dict_type() {
        match JsonObject::parse(b"[]") {
            Err(Failure::Validation(entries)) => {
                assert_eq!(entries[0].kind, "dict_type");
                assert_eq!(entries[0].loc, ["body"]);
                assert_eq!(entries[0].msg, "Input should be a valid dictionary");
                assert_eq!(entries[0].input, serde_json::Value::Array(Vec::new()));
            }
            other => panic!("expected dict_type, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_body_of_another_type_is_refused_unread() {
        async fn read(
            content_type: Option<&str>,
            body: &'static str,
        ) -> Result<JsonObject, Failure> {
            let mut request = Request::new(body.into());
            if let Some(value) = content_type {
                let value = HeaderValue::from_str(value).unwrap();
                request.headers_mut().insert(header::CONTENT_TYPE, value);
            }
            JsonObject::from_request(request, &()).await
        }
        let body = r#"{"position": 70}"#;
        for content_type in [None, Some(""), Some("text/plain")] {
            match read(content_type, body).await {
                Err(Failure::Validation(entries)) => {
                    assert_eq!(entries[0].kind, "dict_type");
                    assert_eq!(entries[0].input, body);
                }
                other => panic!("expected dict_type, got {other:?}"),
            }
            match read(content_type, "").await {
                Err(Failure::Validation(entries)) => assert_eq!(entries[0].kind, "missing"),
                other => panic!("expected missing, got {other:?}"),
            }
        }
        let read = read(Some("application/json; charset=utf-8"), body).await;
        assert!(read.unwrap().contains("position"));
    }

    #[test]
    fn string_body_is_dict_type() {
        match JsonObject::parse(br#""hi""#) {
            Err(Failure::Validation(entries)) => {
                assert_eq!(entries[0].kind, "dict_type");
                assert_eq!(entries[0].input, serde_json::Value::String("hi".to_owned()));
            }
            other => panic!("expected dict_type, got {other:?}"),
        }
    }

    #[test]
    fn documented_json_invalid_gaps() {
        let cases: [(&str, usize, &str); 4] = [
            // matches CPython
            ("{\"a\": 1} x", 9, "Extra data"),
            // 与 CPython 有差别：偏移或文字不同
            ("{\"a\" 1}", 6, EXPECTING_PROPERTY),
            ("[1,2", 4, EXPECTING_VALUE),
            ("{\"a\": \"x", 8, "Unterminated string starting at"),
        ];
        for (body, position, error) in cases {
            match JsonObject::parse(body.as_bytes()) {
                Err(Failure::InvalidJson {
                    position: actual,
                    error: message,
                }) => {
                    assert_eq!(actual, position, "body {body:?}");
                    assert_eq!(message, error, "body {body:?}");
                }
                other => panic!("expected json_invalid for {body:?}, got {other:?}"),
            }
        }
    }

    #[test]
    fn invalid_json_carries_position_and_message() {
        match JsonObject::parse(b"{") {
            Err(Failure::InvalidJson { position, error }) => {
                assert_eq!(position, 1);
                assert_eq!(error, EXPECTING_PROPERTY);
            }
            other => panic!("expected json_invalid, got {other:?}"),
        }
        match JsonObject::parse(b"  ") {
            Err(Failure::InvalidJson { position, error }) => {
                assert_eq!(position, 2);
                assert_eq!(error, EXPECTING_VALUE);
            }
            other => panic!("expected json_invalid, got {other:?}"),
        }
    }

    #[test]
    fn truthiness_follows_python() {
        let raw =
            br#"{"a":0,"b":0.0,"c":"","d":[],"e":{},"f":false,"g":null,"h":"0","i":-1,"j":[0]}"#;
        let body = JsonObject::parse(raw).unwrap();
        let truthy = body.pairs().iter().filter(|(_, value)| is_truthy(value));
        let truthy: Vec<_> = truthy.map(|(key, _)| key.as_str()).collect();
        assert_eq!(truthy, ["h", "i", "j"]);
        assert!(body.truthy("a").is_none() && body.truthy("h").is_some());
    }
}
