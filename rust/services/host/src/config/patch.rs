//! `POST /api/config`: Python's coercions, applied to a copy.

use serde_json::{Map, Value};

use super::Config;

/// Why a settings change was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatchError {
    /// The body is not a JSON object.
    NotAnObject,
    /// `int()` / `float()` would have raised.
    BadNumber(&'static str),
}

impl std::fmt::Display for PatchError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PatchError::NotAnObject => formatter.write_str("请求体必须是 JSON 对象"),
            PatchError::BadNumber(key) => write!(formatter, "字段 {key} 不是有效数字"),
        }
    }
}

impl std::error::Error for PatchError {}

/// `current` with the fields of `body` applied, or an error and no change at all.
///
/// # Errors
///
/// [`PatchError`].
pub fn patched(current: &Config, body: &Value) -> Result<Config, PatchError> {
    let body = body.as_object().ok_or(PatchError::NotAnObject)?;
    let mut next = current.clone();
    if let Some(url) = body.get("javdb_base_url").and_then(Value::as_str) {
        next.javdb_base_url = url.to_string();
    }
    // The settings page posts the masked value back when the user did not touch it.
    if let Some(token) = body.get("tmdb_access_token").and_then(Value::as_str) {
        if !token.contains("***") {
            next.tmdb_access_token = token.to_string();
        }
    }
    for (target, key) in [
        (
            &mut next.scrape_concurrency_per_library,
            "scrape_concurrency_per_library",
        ),
        (
            &mut next.scrape_global_concurrency,
            "scrape_global_concurrency",
        ),
        (&mut next.scraper_api_concurrency, "scraper_api_concurrency"),
        (
            &mut next.update_check_interval_hours,
            "update_check_interval_hours",
        ),
    ] {
        apply(target, body, key, python_int)?;
    }
    apply(
        &mut next.scraper_http_timeout,
        body,
        "scraper_http_timeout",
        python_float,
    )?;
    if let Some(value) = body.get("update_check_enabled") {
        next.update_check_enabled = truthy(value);
    }
    Ok(next)
}

fn apply<T>(
    target: &mut T,
    body: &Map<String, Value>,
    key: &'static str,
    convert: fn(&Value) -> Option<T>,
) -> Result<(), PatchError> {
    if let Some(value) = body.get(key) {
        *target = convert(value).ok_or(PatchError::BadNumber(key))?;
    }
    Ok(())
}

/// `int(value)`: floats truncate, text must be a plain integer literal.
fn python_int(value: &Value) -> Option<i64> {
    match value {
        Value::Bool(flag) => Some(i64::from(*flag)),
        Value::Number(number) => number.as_i64().or_else(|| {
            let float = number.as_f64()?.trunc();
            (float.abs() < 9e18).then_some(float as i64)
        }),
        Value::String(text) => digits(text)?.parse().ok(),
        _ => None,
    }
}

/// `float(value)`, without the infinities and NaN that JSON cannot carry.
fn python_float(value: &Value) -> Option<f64> {
    let float = match value {
        Value::Bool(flag) => f64::from(u8::from(*flag)),
        Value::Number(number) => number.as_f64()?,
        Value::String(text) => digits(text)?.parse().ok()?,
        _ => return None,
    };
    float.is_finite().then_some(float)
}

/// Python allows surrounding whitespace and single underscores between digits.
fn digits(text: &str) -> Option<String> {
    let text = text.trim();
    let bytes = text.as_bytes();
    let digit = |at: Option<usize>| {
        at.and_then(|at| bytes.get(at))
            .is_some_and(u8::is_ascii_digit)
    };
    let well_placed = bytes
        .iter()
        .enumerate()
        .filter(|(_, byte)| **byte == b'_')
        .all(|(at, _)| digit(at.checked_sub(1)) && digit(Some(at + 1)));
    well_placed.then(|| text.replace('_', ""))
}

/// `bool(value)`.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64() != Some(0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(fields) => !fields.is_empty(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Expected values measured with CPython's `int` / `float` / `bool`.
    #[test]
    fn numbers_and_flags_convert_the_way_python_does() {
        for (input, expected) in [
            (json!(8), Some(8)),
            (json!(8.9), Some(8)),
            (json!(-8.9), Some(-8)),
            (json!(true), Some(1)),
            (json!(" 12 "), Some(12)),
            (json!("+1_000"), Some(1000)),
            (json!("8.0"), None),
            (json!("_8"), None),
            (json!("many"), None),
            (json!(""), None),
            (json!(null), None),
            (json!([1]), None),
        ] {
            assert_eq!(python_int(&input), expected, "int({input})");
        }
        for (input, expected) in [
            (json!("7.5"), Some(7.5)),
            (json!("1e1"), Some(10.0)),
            (json!(false), Some(0.0)),
            (json!("nan"), None),
            (json!(null), None),
        ] {
            assert_eq!(python_float(&input), expected, "float({input})");
        }
        for (input, expected) in [
            (json!("false"), true),
            (json!(""), false),
            (json!(0.0), false),
            (json!([]), false),
            (json!({"a": 1}), true),
            (json!(null), false),
        ] {
            assert_eq!(truthy(&input), expected, "bool({input})");
        }
    }

    #[test]
    fn a_masked_token_is_ignored_and_an_empty_one_clears() {
        let current = Config {
            tmdb_access_token: "abcdefghijkl".to_string(),
            ..Config::default()
        };
        let masked = json!({ "tmdb_access_token": "abcd***ijkl", "javdb_base_url": "https://x" });
        let next = patched(&current, &masked).expect("patch");
        assert_eq!(next.tmdb_access_token, current.tmdb_access_token);
        assert_eq!(next.javdb_base_url, "https://x");
        let cleared = patched(&current, &json!({ "tmdb_access_token": "" })).expect("patch");
        assert_eq!(cleared.tmdb_access_token, "");
        assert!(patched(&current, &json!({})).expect("patch") == current);
    }

    #[test]
    fn errors_name_the_field_but_not_the_value() {
        let error = patched(
            &Config::default(),
            &json!({ "scraper_http_timeout": "s3cret" }),
        )
        .expect_err("not a number");
        assert_eq!(error, PatchError::BadNumber("scraper_http_timeout"));
        assert!(!error.to_string().contains("s3cret"));
        let list = patched(&Config::default(), &json!([1])).expect_err("a list");
        assert_eq!(list, PatchError::NotAnObject);
    }
}
