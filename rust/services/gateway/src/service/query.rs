//! Decode authentication parameters for local decisions; keep wire targets byte-exact.
use std::borrow::Cow;

use axum::http::Uri;

use crate::{auth::DOWNLOAD_TOKEN_PARAM, paths};

fn decode(input: &str) -> Cow<'_, str> {
    if input.contains('+') {
        Cow::Owned(paths::percent_decode(&input.replace('+', " ")))
    } else if input.contains('%') {
        Cow::Owned(paths::percent_decode(input))
    } else {
        Cow::Borrowed(input)
    }
}

fn key_value(pair: &str) -> (&str, &str) {
    pair.split_once('=').unwrap_or((pair, ""))
}

/// Starlette's QueryParams.get returns the final value, including a final empty value.
pub(super) fn query_param<'a>(query: &'a str, name: &str) -> Option<Cow<'a, str>> {
    query
        .rsplit('&')
        .map(key_value)
        .find_map(|(key, value)| (decode(key) == name).then(|| decode(value)))
}

/// Remove the final `dl` (the presented credential). An earlier `dl`, empty pairs,
/// parameter order, pluses and escapes all belong to the original signed target.
pub(super) fn binding_target(uri: &Uri) -> String {
    let mut target = uri.path().to_owned();
    if let Some(query) = uri.query() {
        let parts = query.split('&').enumerate();
        let credential = parts
            .clone()
            .filter_map(|(i, pair)| {
                (decode(key_value(pair).0) == DOWNLOAD_TOKEN_PARAM).then_some(i)
            })
            .last();
        let retained = parts.filter(|(i, _)| Some(*i) != credential);
        for (i, (_, pair)) in retained.enumerate() {
            target.push(if i == 0 { '?' } else { '&' });
            target.push_str(pair);
        }
    }
    target
}
