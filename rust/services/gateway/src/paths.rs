//! Percent-decoding and normalisation of the request path.
//!
//! Access is decided on the normalised path, so `/assets/%2e%2e/api/folders` is judged as
//! `/api/folders` (DIFF-068). The module still receives the target exactly as it was sent.

/// Decode `%XX` escapes the way `urllib.parse.unquote(..., errors="replace")` does.
///
/// `+` is **not** turned into a space: that rule belongs to form bodies and query
/// strings, and applying it to a path would make `/a+b` and `/a b` the same file.
#[must_use]
pub fn percent_decode(input: &str) -> String {
    if !input.contains('%') {
        return input.to_string();
    }
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte == b'%' && index + 2 < bytes.len() {
            if let (Some(high), Some(low)) =
                (hex_value(bytes[index + 1]), hex_value(bytes[index + 2]))
            {
                out.push(high << 4 | low);
                index += 3;
                continue;
            }
        }
        out.push(byte);
        index += 1;
    }
    // Starlette decodes straight to `str` with `errors="replace"`, so a truncated
    // multi-byte sequence becomes U+FFFD rather than an error.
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

/// `posixpath.normpath` for absolute paths, with a `/` result for the root.
///
/// Unlike `normpath`, a path that escapes above the root (`/../..`) is clamped at
/// `/`; a path is not allowed to mean "somewhere outside the tree" to one layer
/// and "the root" to another.
#[must_use]
pub fn normalize(path: &str) -> String {
    let mut segments: Vec<&str> = Vec::new();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop();
            }
            other => segments.push(other),
        }
    }
    if segments.is_empty() {
        return "/".to_string();
    }
    let mut out = String::with_capacity(path.len());
    for segment in segments {
        out.push('/');
        out.push_str(segment);
    }
    out
}

/// The path that both access and dispatch are decided on. A trailing slash is kept: it is a
/// different path that the router redirects.
#[must_use]
pub fn routing_path(uri: &axum::http::Uri) -> String {
    routing_form(uri.path())
}

/// [`routing_path`] for a path that did not arrive as the request's own target.
#[must_use]
pub fn routing_form(raw: &str) -> String {
    let decoded = percent_decode(raw);
    let mut path = normalize(&decoded);
    if path.len() > 1 && decoded.ends_with('/') {
        path.push('/');
    }
    path
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_percent_escapes_including_slashes() {
        assert_eq!(percent_decode("/api/%66olders"), "/api/folders");
        assert_eq!(
            percent_decode("/assets%2f..%2fapi%2ffolders"),
            "/assets/../api/folders"
        );
        // Case-insensitive hex.
        assert_eq!(percent_decode("%2F%2f"), "//");
        // Uppercase and lowercase both decode.
        assert_eq!(percent_decode("%4A%4a"), "JJ");
    }

    #[test]
    fn leaves_malformed_escapes_alone() {
        // Python's `urllib.parse.unquote` keeps a lone `%` as-is.
        assert_eq!(percent_decode("/api/%zz"), "/api/%zz");
        assert_eq!(percent_decode("/api/%2"), "/api/%2");
        assert_eq!(percent_decode("/a%"), "/a%");
        assert_eq!(percent_decode("/b%2f"), "/b/");
    }

    #[test]
    fn does_not_treat_plus_as_space_in_a_path() {
        assert_eq!(percent_decode("/a+b"), "/a+b");
    }

    #[test]
    fn normalize_resolves_dot_segments() {
        assert_eq!(normalize("/a/b/../c"), "/a/c");
        assert_eq!(normalize("/a/./b"), "/a/b");
        assert_eq!(normalize("/a//b"), "/a/b");
        assert_eq!(normalize("/"), "/");
        assert_eq!(normalize(""), "/");
        // Escaping above the root clamps instead of producing `..`.
        assert_eq!(normalize("/../../etc/passwd"), "/etc/passwd");
        assert_eq!(normalize("/a/b/../../../c"), "/c");
    }

    #[test]
    fn the_routing_form_decodes_once_and_keeps_a_trailing_slash() {
        for (raw, expected) in [
            // Normalising before decoding would miss the encoded separators.
            ("/assets%2f..%2fapi%2ffolders", "/api/folders"),
            ("/a%252fb", "/a%2fb"),
            ("/api/folders/", "/api/folders/"),
            ("/api/folders//", "/api/folders/"),
            ("/api/folders%2f", "/api/folders/"),
            ("/fonts/", "/fonts/"),
            ("/", "/"),
            ("//", "/"),
            ("/a/..//", "/"),
        ] {
            assert_eq!(routing_form(raw), expected, "{raw}");
        }
    }

    #[test]
    fn long_paths_do_not_panic() {
        let long = format!("/api/{}/x", "a/../".repeat(500));
        assert_eq!(normalize(&long), "/api/x");
    }
}
