//! Percent-decoding and normalisation of the request path.
//!
//! The gateway matches the allowlist on a **normalised** path (DIFF-068), which
//! makes this module security-relevant: if normalisation is weaker than the one
//! the static layer applies, "not public" and "not reachable" disagree, and a
//! path could slip through the gap.
//!
//! Two steps, deliberately separate:
//!
//! 1. **Percent-decoding**, matching uvicorn's: `%XX` (case-insensitive hex) is
//!    decoded, `%2f` **is** decoded to `/` (that is what makes
//!    `/assets%2f..%2fapi%2ffolders` reach `/assets/../api/folders` in Python), a
//!    malformed escape is left as a literal `%`, and the result is interpreted as
//!    UTF-8 with invalid sequences replaced - exactly like Starlette's
//!    `unquote(errors="replace")`.
//! 2. **Normalisation**: `.` and `..` segments are resolved and empty segments are
//!    collapsed, the way `posixpath.normpath` does, except that a result of `""`
//!    becomes `/` and redundant leading slashes are collapsed.
//!
//! What we deliberately do **not** do:
//!
//! * Decode `%00` into a NUL and pass it on. A NUL cannot appear in a path the
//!   filesystem layer will accept, so it is left as the replacement character.
//! * Re-encode anything. The upstream module receives the *raw* request target
//!   (see `proxy`), so its own decoding is the only one that decides what file it
//!   opens; this module only decides what the allowlist sees.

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
    // A trailing slash is not meaningful for allowlist matching and Python's
    // `normpath` drops it (`/api/subtitle-fonts/` normalises to
    // `/api/subtitle-fonts`), which matters: it changes predicate 6 from a miss
    // into a hit. That is the intended result - the path really is the list
    // endpoint - and it is the one place where normalising changes the verdict in
    // the *more permissive* direction. The route table equally resolves both
    // spellings to the same handler, so the two layers agree.
    out
}

/// Normalized path for both request dispatch and revision-gated authentication. The URI
/// parser has already split out the query; never parse its path as a complete target again.
#[must_use]
pub fn routing_path(uri: &axum::http::Uri) -> String {
    normalize(&percent_decode(uri.path()))
}

/// `normalize(percent_decode(target))`, keeping `target`'s query string out of it.
///
/// The input may be an origin-form request target (`/a/b?x=1`); everything from
/// the first `?` is discarded, because Python's `request.url.path` never contains
/// it. A fragment (`#`) is dropped for the same reason - a client should not send
/// one, and if it does it must not become part of a filename.
#[must_use]
pub fn normalize_request_target(target: &str) -> String {
    // `request.url.path` never contains the query or the fragment, so cut at the
    // first of either - *before* decoding, so an encoded `%3F` stays a path byte.
    let end = target.find(['?', '#']).unwrap_or(target.len());
    normalize(&percent_decode(&target[..end]))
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
    fn trailing_slashes_are_dropped() {
        assert_eq!(normalize("/api/subtitle-fonts/"), "/api/subtitle-fonts");
        assert_eq!(normalize("/fonts/"), "/fonts");
    }

    #[test]
    fn request_targets_lose_their_query() {
        assert_eq!(normalize_request_target("/api/folders?x=1"), "/api/folders");
        assert_eq!(normalize_request_target("/a?b#c"), "/a");
        assert_eq!(normalize_request_target("/a#c"), "/a");
        // The query is dropped *after* decoding, so an encoded `?` stays in the path.
        assert_eq!(normalize_request_target("/a%3Fb"), "/a?b");
    }

    #[test]
    fn decode_then_normalize_is_the_diff_068_order() {
        // Normalising before decoding would leave `/assets/../api/folders`
        // untouched (`%2f` is not a separator yet) and then decode it afterwards.
        assert_eq!(
            normalize_request_target("/assets%2f..%2fapi%2ffolders"),
            "/api/folders"
        );
        // Double encoding is not decoded twice: `%252f` -> `%2f`, one layer only.
        assert_eq!(normalize_request_target("/a%252fb"), "/a%2fb");
    }

    #[test]
    fn long_paths_do_not_panic() {
        let long = format!("/api/{}/x", "a/../".repeat(500));
        assert_eq!(normalize(&long), "/api/x");
    }
}
