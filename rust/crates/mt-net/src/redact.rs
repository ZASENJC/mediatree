//! Keeps credentials out of logs and away from uploaded plugins.

use std::fmt;

use url::Url;

use crate::client::{contains, host_of, parse_url, PORTABLE_HEADERS};
use crate::{Hop, Request};

impl fmt::Debug for Request {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            method,
            url,
            headers,
            body,
            timeout,
        } = self;
        let url = parse_url(url).map_or_else(|_| "<invalid>".to_string(), |url| place(&url));
        f.debug_struct("Request")
            .field("method", method)
            .field("url", &url)
            .field("headers", &masked(headers))
            .field("body_bytes", &body.as_ref().map(bytes::Bytes::len))
            .field("timeout", timeout)
            .finish()
    }
}

impl fmt::Debug for Hop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            method,
            url,
            headers,
            body,
            source,
            timeout,
            deadline,
            max_body,
        } = self;
        f.debug_struct("Hop")
            .field("method", method)
            .field("url", &place(url))
            .field("headers", &masked(headers))
            .field("body_bytes", &body.as_ref().map(bytes::Bytes::len))
            .field("source", source)
            .field("timeout", timeout)
            .field("deadline", deadline)
            .field("max_body", max_body)
            .finish()
    }
}

/// `value` without the user name and password, if it is a web address with either.
#[must_use]
pub fn without_credentials(value: &str) -> Option<String> {
    let mut url = Url::parse(value).ok()?;
    if url.username().is_empty() && url.password().is_none() {
        return None;
    }
    url.set_username("")
        .and_then(|()| url.set_password(None))
        .ok()?;
    Some(url.into())
}

/// The host and path: a query or user name can be a credential.
fn place(url: &Url) -> String {
    format!("{}{}", host_of(url), url.path())
}

/// Shows only the headers known to be harmless; a plugin may name its key header anything.
fn masked(headers: &[(String, String)]) -> Vec<(&str, &str)> {
    headers
        .iter()
        .map(|(name, value)| {
            let harmless = contains(&PORTABLE_HEADERS, name);
            (name.as_str(), if harmless { value } else { "<redacted>" })
        })
        .collect()
}
