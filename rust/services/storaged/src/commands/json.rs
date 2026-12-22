//! Conversions between request JSON, SQLite values and Python's JSON text.

use mt_store::pyjson::Value as PyValue;
use rusqlite::types::Value as SqlValue;
use serde_json::Value as Json;
use storage_api::{ErrorCode, StoragedError};

/// Python truthiness.
pub fn falsy(value: &Json) -> bool {
    match value {
        Json::Null => true,
        Json::Bool(flag) => !flag,
        Json::Number(number) => number.as_f64().is_none_or(|value| value == 0.0),
        Json::String(text) => text.is_empty(),
        Json::Array(items) => items.is_empty(),
        Json::Object(pairs) => pairs.is_empty(),
    }
}

/// The value Python's `sqlite3` would bind.
///
/// # Errors
///
/// [`ErrorCode::InvalidArguments`] for the values `sqlite3` refuses: arrays, objects and
/// integers outside `i64`.
pub fn sql_value(field: &str, value: &Json) -> Result<SqlValue, StoragedError> {
    let refused = |reason: &str| {
        StoragedError::new(
            ErrorCode::InvalidArguments,
            format!("`{field}` {reason} and cannot be stored"),
        )
    };
    Ok(match value {
        Json::Null => SqlValue::Null,
        Json::Bool(flag) => SqlValue::Integer(i64::from(*flag)),
        Json::Number(number) => match (number.as_i64(), number.is_u64(), number.as_f64()) {
            (Some(integer), _, _) => SqlValue::Integer(integer),
            (None, true, _) => return Err(refused("exceeds 64 bits")),
            (None, false, Some(real)) => SqlValue::Real(real),
            (None, false, None) => return Err(refused("is not a number")),
        },
        Json::String(text) => SqlValue::Text(text.clone()),
        Json::Array(_) => return Err(refused("is an array")),
        Json::Object(_) => return Err(refused("is an object")),
    })
}

/// The document as `mt-store`'s Python-shaped tree, whose writer matches `json.dumps`.
pub fn to_python(value: &Json) -> PyValue {
    match value {
        Json::Null => PyValue::Null,
        Json::Bool(flag) => PyValue::Bool(*flag),
        Json::Number(number) => match number.as_i64() {
            Some(integer) => PyValue::Int(integer),
            None => PyValue::Float(number.as_f64().unwrap_or(f64::NAN)),
        },
        Json::String(text) => PyValue::String(text.clone()),
        Json::Array(items) => PyValue::Array(items.iter().map(to_python).collect()),
        Json::Object(pairs) => PyValue::Object(
            pairs
                .iter()
                .map(|(key, value)| (key.clone(), to_python(value)))
                .collect(),
        ),
    }
}

/// `json.dumps(value, ensure_ascii=False)`.
pub fn dumps(value: &Json) -> String {
    mt_store::py_json_dumps(&to_python(value))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn truthiness_matches_python() {
        for value in [
            json!(null),
            json!(false),
            json!(0),
            json!(0.0),
            json!(""),
            json!([]),
            json!({}),
        ] {
            assert!(falsy(&value), "{value}");
        }
        for value in [
            json!(true),
            json!(1),
            json!("x"),
            json!([0]),
            json!({"a": 0}),
        ] {
            assert!(!falsy(&value), "{value}");
        }
    }

    #[test]
    fn numbers_keep_their_storage_class_and_containers_are_refused() {
        let bind = |value| sql_value("f", &value);
        assert_eq!(bind(json!(95)), Ok(SqlValue::Integer(95)));
        assert_eq!(bind(json!(95.0)), Ok(SqlValue::Real(95.0)));
        assert_eq!(bind(json!(true)), Ok(SqlValue::Integer(1)));
        assert_eq!(bind(json!(null)), Ok(SqlValue::Null));
        for refused in [json!([1]), json!({"a": 1}), json!(u64::MAX)] {
            assert!(bind(refused).is_err());
        }
    }
}
