//! Which request bodies count as JSON.

/// Whether a body sent with this `Content-Type` is read as JSON: `application/json` or
/// `application/*+json`, with any parameters.
///
/// A missing or empty header is a refusal, as in FastAPI: another site's page can send every
/// other kind of body without asking the browser first. With several headers the first counts.
#[must_use]
pub fn is_json(content_type: Option<&[u8]>) -> bool {
    let essence = content_type.unwrap_or_default().split(|byte| *byte == b';');
    let essence = essence.map(<[u8]>::trim_ascii).next().unwrap_or_default();
    let Some((kind, subtype)) = essence.split_at_checked(b"application/".len()) else {
        return false;
    };
    let subtype = subtype.to_ascii_lowercase();
    kind.eq_ignore_ascii_case(b"application/")
        && !subtype.contains(&b'/')
        && (subtype == b"json" || subtype.ends_with(b"+json"))
}

#[cfg(test)]
mod tests {
    use super::is_json;

    /// Measured with the frozen backend: `POST /api/progress/1`, 200 or 422.
    #[test]
    fn the_same_types_as_in_fastapi_are_json() {
        for accepted in [
            "application/json",
            "application/json; charset=utf-8",
            "application/json;charset=gbk",
            "APPLICATION/JSON",
            " application/json",
            "application/vnd.api+json",
            "application/problem+json; x=1",
            "application/+json",
        ] {
            assert!(is_json(Some(accepted.as_bytes())), "{accepted:?}");
        }
        for refused in [
            "",
            "  ",
            ";",
            "text/plain",
            "text/plain; charset=utf-8",
            "text/json",
            "application/x-www-form-urlencoded",
            "multipart/form-data; boundary=x",
            "application/jsonx",
            "application/json-patch",
            "application/x/y+json",
            "application/ json",
            "application/json, text/plain",
            "application",
            "json",
            "+json",
        ] {
            assert!(!is_json(Some(refused.as_bytes())), "{refused:?}");
        }
        assert!(!is_json(None));
    }
}
