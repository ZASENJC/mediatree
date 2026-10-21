//! Query-parameter extraction in FastAPI's declaration order.
//!
//! # Why an accumulator
//!
//! FastAPI validates **every** query parameter and reports **all** failures in one
//! 422, in the order the handler's signature declares them. Probing
//! `fastapi 0.136.1` confirms the order is signature order, not the order the
//! parameters appear in the URL:
//!
//! ```text
//! GET /m?a=x&b=y&c=zz   →  detail: [a(int), b(int), c(bool)]   # signature: a, b, c
//! GET /m?b=y            →  detail: [b(int)]
//! GET /m?a=1&a=x&b=2    →  detail: [a(int)]                    # the *last* `a` is used
//! ```
//!
//! So a handler cannot fail on the first bad parameter. [`Params`] collects the
//! errors as each parameter is read and [`Params::finish`] raises the 422 once, at
//! the end — mirroring how FastAPI builds the error list before answering.
//!
//! The declaration order therefore comes from **this module's** call order, which
//! is why each handler's parameter block is written in the Python signature's
//! order with a comment naming the source line.

use contracts::error::ValidationError;

use crate::failure::Failure;
use crate::http::QueryParams;
use crate::params::{bool_error, int_error, parse_bool, parse_int};

/// A query string plus the validation errors found so far.
#[derive(Debug, Clone)]
pub struct Params {
    values: QueryParams,
    errors: Vec<ValidationError>,
}

impl Params {
    /// Wraps the request's raw query string (`None` when there is no `?`).
    #[must_use]
    pub fn new(raw: Option<&str>) -> Self {
        Self {
            values: QueryParams::parse(raw.unwrap_or("")),
            errors: Vec::new(),
        }
    }

    /// Builds a `Params` from already-parsed pairs, for tests.
    #[must_use]
    pub fn from_pairs(pairs: impl IntoIterator<Item = (String, String)>) -> Self {
        let pairs: Vec<(String, String)> = pairs.into_iter().collect();
        let mut raw = String::new();
        for (index, (key, value)) in pairs.into_iter().enumerate() {
            if index > 0 {
                raw.push('&');
            }
            // The keys and values in a unit test never contain `&` or `=`.
            raw.push_str(&key);
            raw.push('=');
            raw.push_str(&value);
        }
        Self::new(Some(&raw))
    }

    /// `str` parameter with FastAPI's default for an absent value.
    #[must_use]
    pub fn string(&self, key: &str, default: &str) -> String {
        self.values.string(key, default)
    }

    /// `int` parameter. Records `int_parsing` and returns `default` on failure.
    ///
    /// Returning the default matters: a later parameter can still add *its* error,
    /// which is what FastAPI's full error list requires.
    pub fn int(&mut self, key: &str, default: i64) -> i64 {
        match self.values.get(key) {
            None => default,
            Some(raw) => match parse_int(raw) {
                Some(value) => value.to_i64_saturating(),
                None => {
                    self.errors.push(int_error(&["query", key], raw));
                    default
                }
            },
        }
    }

    /// `bool` parameter. Records `bool_parsing` on failure.
    pub fn bool(&mut self, key: &str, default: bool) -> bool {
        match self.values.get(key) {
            None => default,
            Some(raw) => match parse_bool(raw) {
                Some(value) => value,
                None => {
                    self.errors.push(bool_error(&["query", key], raw));
                    default
                }
            },
        }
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

    /// The raw value, for a parameter a handler needs to echo in an error.
    #[must_use]
    pub fn raw(&self, key: &str) -> Option<&str> {
        self.values.get(key)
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
