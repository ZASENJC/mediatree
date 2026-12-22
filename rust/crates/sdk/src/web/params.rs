use std::convert::Infallible;

use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use contracts::error::ValidationError;

use super::scalar::{bool_error, int_error, parse_bool, parse_int};
use super::Failure;

/// Query 参数，连同目前发现的校验错误。
///
/// FastAPI 一次报告全部出错的参数，顺序是处理函数签名里的声明顺序，所以要按 Python
/// 签名的顺序读取，最后调用一次 [`Params::finish`]。
#[derive(Debug, Clone)]
pub struct Params {
    pairs: Vec<(String, String)>,
    errors: Vec<ValidationError>,
}

impl<S: Sync> FromRequestParts<S> for Params {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Infallible> {
        Ok(Self::new(parts.uri.query()))
    }
}

impl Params {
    /// Wraps the request's raw query string (`None` when there is no `?`).
    #[must_use]
    pub fn new(raw: Option<&str>) -> Self {
        let pairs = raw
            .unwrap_or("")
            .split('&')
            .filter(|chunk| !chunk.is_empty())
            .map(|chunk| {
                let (key, value) = chunk.split_once('=').unwrap_or((chunk, ""));
                (percent_decode(key), percent_decode(value))
            })
            .collect();
        Self {
            pairs,
            errors: Vec::new(),
        }
    }

    /// 解码后的原始值；重复的参数取最后一个。
    #[must_use]
    pub fn raw(&self, key: &str) -> Option<&str> {
        self.pairs
            .iter()
            .rev()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
    }

    /// `str` parameter with FastAPI's default for an absent value.
    #[must_use]
    pub fn string(&self, key: &str, default: &str) -> String {
        self.raw(key).unwrap_or(default).to_owned()
    }

    /// `int` parameter. Records `int_parsing` and returns `default` on failure.
    ///
    /// Returning the default matters: a later parameter can still add *its* error,
    /// which is what FastAPI's full error list requires.
    pub fn int(&mut self, key: &str, default: i64) -> i64 {
        let error = match self.raw(key) {
            None => return default,
            Some(raw) => match parse_int(raw) {
                Some(value) => return value.to_i64_saturating(),
                None => int_error(&["query", key], raw),
            },
        };
        self.errors.push(error);
        default
    }

    /// `bool` parameter. Records `bool_parsing` on failure.
    pub fn bool(&mut self, key: &str, default: bool) -> bool {
        let error = match self.raw(key) {
            None => return default,
            Some(raw) => match parse_bool(raw) {
                Some(value) => return value,
                None => bool_error(&["query", key], raw),
            },
        };
        self.errors.push(error);
        default
    }

    /// Raises the accumulated 422, or hands back `body`.
    ///
    /// # Errors
    ///
    /// [`Failure::Validation`] when at least one parameter failed to coerce.
    pub fn finish<T>(self, body: T) -> Result<T, Failure> {
        if self.errors.is_empty() {
            Ok(body)
        } else {
            Err(Failure::validation(self.errors))
        }
    }
}

/// Parses a `{movie_id}`-style path parameter the way FastAPI does.
///
/// # Errors
///
/// [`Failure::Validation`] with `int_parsing` and `loc: ["path", name]`.
pub fn path_int(name: &str, raw: &str) -> Result<i64, Failure> {
    parse_int(raw)
        .map(|value| value.to_i64_saturating())
        .ok_or_else(|| Failure::validation(vec![int_error(&["path", name], raw)]))
}

/// 百分号编码，用于拼接 query 参数和路径段。
#[must_use]
pub fn percent_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// 无效的 `%xx` 原样保留，与 Python `unquote_plus` 相同。
fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => {
                out.push(b' ');
                index += 1;
            }
            b'%' if index + 2 < bytes.len() => {
                match (hex_value(bytes[index + 1]), hex_value(bytes[index + 2])) {
                    (Some(high), Some(low)) => {
                        out.push((high << 4) | low);
                        index += 3;
                    }
                    _ => {
                        out.push(b'%');
                        index += 1;
                    }
                }
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn errors(params: Params) -> Vec<ValidationError> {
        match params.finish(()) {
            Err(Failure::Validation(errors)) => errors,
            other => panic!("expected a 422, got {other:?}"),
        }
    }

    #[test]
    fn values_are_percent_and_plus_decoded() {
        let params = Params::new(Some(
            "q=a+b&folder=Show%2FS01&x=%zz&y=%E8%8A%9D&empty=&bare",
        ));
        assert_eq!(params.raw("q"), Some("a b"));
        assert_eq!(params.raw("folder"), Some("Show/S01"));
        assert_eq!(params.raw("x"), Some("%zz"));
        assert_eq!(params.raw("y"), Some("芝"));
        assert_eq!(params.raw("empty"), Some(""));
        assert_eq!(params.raw("bare"), Some(""));
        assert_eq!(params.raw("absent"), None);
        assert_eq!(
            percent_encode("library:/媒 体/a&b"),
            "library%3A%2F%E5%AA%92%20%E4%BD%93%2Fa%26b"
        );
    }

    #[test]
    fn defaults_apply_when_absent() {
        let mut params = Params::new(None);
        assert_eq!(params.string("media_root", ""), "");
        assert_eq!(params.int("limit", 50), 50);
        assert!(!params.bool("include_movies", false));
        assert!(params.finish(()).is_ok());
    }

    #[test]
    fn errors_come_out_in_call_order() {
        let mut params = Params::new(Some("c=zz&b=y&a=x"));
        let a = params.int("a", 0);
        let b = params.int("b", 0);
        let c = params.bool("c", false);
        assert_eq!((a, b, c), (0, 0, false));
        let errors = errors(params);
        let locations: Vec<Vec<String>> = errors.iter().map(|error| error.loc.clone()).collect();
        assert_eq!(
            locations,
            [
                vec!["query".to_owned(), "a".to_owned()],
                vec!["query".to_owned(), "b".to_owned()],
                vec!["query".to_owned(), "c".to_owned()],
            ]
        );
        assert_eq!(errors[0].kind, "int_parsing");
        assert_eq!(errors[2].kind, "bool_parsing");
    }

    #[test]
    fn only_the_failing_parameter_is_reported() {
        let mut params = Params::new(Some("b=y"));
        params.int("a", 1);
        params.int("b", 2);
        let errors = errors(params);
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].loc, ["query", "b"]);
    }

    #[test]
    fn last_value_wins_for_a_repeated_parameter() {
        let mut params = Params::new(Some("a=1&a=x&b=2"));
        assert_eq!(params.int("b", 0), 2);
        params.int("a", 0);
        let errors = errors(params);
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].input, serde_json::Value::String("x".to_owned()));
    }

    #[test]
    fn pydantic_accepted_forms_parse() {
        let mut params = Params::new(Some("limit=%205.0&offset=+3&flag=ON"));
        assert_eq!(params.int("limit", 0), 5);
        assert_eq!(params.int("offset", 0), 3);
        assert!(params.bool("flag", false));
        assert!(params.finish(()).is_ok());
    }

    #[test]
    fn path_id_parsing() {
        assert_eq!(path_int("movie_id", "42").expect("valid"), 42);
        assert_eq!(path_int("movie_id", "+42").expect("valid"), 42);
        assert_eq!(path_int("movie_id", "-3").expect("valid"), -3);
        match path_int("movie_id", "abc") {
            Err(Failure::Validation(entries)) => {
                assert_eq!(entries[0].kind, "int_parsing");
                assert_eq!(entries[0].loc, ["path", "movie_id"]);
            }
            other => panic!("expected a 422, got {other:?}"),
        }
    }
}
