use axum::body::{Body, Bytes};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use futures_util::Stream;
use mt_store::pyjson::{write_float, Value};
use serde::ser::{SerializeMap as _, SerializeSeq as _};
use serde::{Serialize, Serializer};

/// JSON 响应的 `Content-Type`，与 Starlette 相同，不带 charset。
pub const JSON_CONTENT_TYPE: &str = "application/json";

/// 200 JSON 响应，字节与 FastAPI 一致：紧凑分隔符，不转义非 ASCII，浮点数按 Python `repr`。
#[must_use]
pub fn json(body: &impl Serialize) -> Response {
    status_json(StatusCode::OK, body)
}

/// 同 [`json`]，指定状态码。
#[must_use]
pub fn status_json(status: StatusCode, body: &impl Serialize) -> Response {
    let headers = [(header::CONTENT_TYPE, JSON_CONTENT_TYPE)];
    (status, headers, json_string(body)).into_response()
}

/// 同 [`json`]，用于 `mt-store` 查询返回的值。
#[must_use]
pub fn value(body: &Value) -> Response {
    json(&PyValue(body))
}

/// 流式响应。`body` 出错时连接中断，客户端会看到不完整的响应。
#[must_use]
pub fn stream<S, E>(content_type: &'static str, body: S) -> Response
where
    S: Stream<Item = Result<Bytes, E>> + Send + 'static,
    E: Into<Box<dyn std::error::Error + Send + Sync>> + 'static,
{
    let headers = [(header::CONTENT_TYPE, content_type)];
    (headers, Body::from_stream(body)).into_response()
}

/// [`json`] 的响应体文本。
///
/// 写进数据库 JSON TEXT 列的文本格式不同（分隔符带空格），那里用
/// `mt_store::pyjson::py_json_dumps`。
///
/// # Panics
///
/// `body` 的键不是字符串，或自定义的 `Serialize` 实现报错时。
#[must_use]
pub fn json_string(body: &impl Serialize) -> String {
    let mut out = Vec::new();
    let mut serializer = serde_json::Serializer::with_formatter(&mut out, PythonFloats);
    body.serialize(&mut serializer)
        .expect("response types serialise to JSON");
    String::from_utf8(out).expect("serde_json writes UTF-8")
}

/// [`value`] 的响应体文本。
#[must_use]
pub fn value_string(body: &Value) -> String {
    json_string(&PyValue(body))
}

/// 把请求体成员或查询结果转成命令参数用的 `serde_json` 值。非有限浮点数变成 `null`。
#[must_use]
pub fn to_json(value: &Value) -> serde_json::Value {
    serde_json::to_value(PyValue(value)).unwrap_or_default()
}

struct PythonFloats;

impl serde_json::ser::Formatter for PythonFloats {
    fn write_f64<W: ?Sized + std::io::Write>(
        &mut self,
        writer: &mut W,
        number: f64,
    ) -> std::io::Result<()> {
        let mut text = String::new();
        write_float(&mut text, number);
        writer.write_all(text.as_bytes())
    }
}

struct PyValue<'a>(&'a Value);

impl Serialize for PyValue<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.0 {
            Value::Null => serializer.serialize_unit(),
            Value::Bool(flag) => serializer.serialize_bool(*flag),
            Value::Int(number) => serializer.serialize_i64(*number),
            Value::Float(number) => serializer.serialize_f64(*number),
            Value::String(text) => serializer.serialize_str(text),
            Value::Array(items) => {
                let mut array = serializer.serialize_seq(Some(items.len()))?;
                for item in items {
                    array.serialize_element(&PyValue(item))?;
                }
                array.end()
            }
            Value::Object(pairs) => {
                let mut object = serializer.serialize_map(Some(pairs.len()))?;
                for (key, item) in pairs {
                    object.serialize_entry(key, &PyValue(item))?;
                }
                object.end()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use contracts::error::ErrorEnvelope;

    #[test]
    fn floats_use_python_repr() {
        let body = serde_json::json!({"a": 1.0, "b": 1e16, "c": 1e-5, "d": 0.1, "e": 3});
        let expected = r#"{"a":1.0,"b":1e+16,"c":1e-05,"d":0.1,"e":3}"#;
        assert_eq!(json_string(&body), expected);
    }

    #[test]
    fn compact_matches_fastapi() {
        let value = Value::object([
            (
                "movies",
                Value::Array(vec![Value::object([
                    ("id", Value::Int(1)),
                    ("cast", Value::String("[{\"name\": \"A\"}]".to_owned())),
                    ("progress_percent", Value::Int(0)),
                    ("playback_position", Value::Float(0.0)),
                    ("title", Value::String("黑客".to_owned())),
                ])]),
            ),
            ("total", Value::Int(1)),
        ]);
        assert_eq!(
            value_string(&value),
            "{\"movies\":[{\"id\":1,\"cast\":\"[{\\\"name\\\": \\\"A\\\"}]\",\"progress_percent\":0,\
             \"playback_position\":0.0,\"title\":\"黑客\"}],\"total\":1}"
        );
    }

    #[test]
    fn error_envelope_text() {
        let envelope = ErrorEnvelope::text("folder required");
        assert_eq!(json_string(&envelope), "{\"detail\":\"folder required\"}");
        let envelope = ErrorEnvelope::text(contracts::error::messages::BAD_REQUEST);
        assert_eq!(json_string(&envelope), "{\"detail\":\"Bad Request\"}");
    }

    #[test]
    fn error_envelope_validation_order() {
        let envelope = ErrorEnvelope::validation(vec![contracts::error::ValidationError {
            kind: "int_parsing".to_owned(),
            loc: vec!["query".to_owned(), "limit".to_owned()],
            msg: "Input should be a valid integer, unable to parse string as an integer".to_owned(),
            input: serde_json::Value::String("abc".to_owned()),
        }]);
        assert_eq!(
            json_string(&envelope),
            "{\"detail\":[{\"type\":\"int_parsing\",\"loc\":[\"query\",\"limit\"],\
             \"msg\":\"Input should be a valid integer, unable to parse string as an integer\",\
             \"input\":\"abc\"}]}"
        );
    }
}
