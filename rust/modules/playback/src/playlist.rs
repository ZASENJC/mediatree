use axum::http::HeaderMap;
use sdk::web::percent_encode;
use serde::Deserialize;

/// `subtitles.external@1` 返回的一条外挂字幕。
#[derive(Debug, Deserialize)]
pub(crate) struct ExternalSubtitle {
    pub(crate) index: i64,
    pub(crate) name: String,
}

/// 外部播放器用的 m3u。没有字幕时只有影片本身。
pub(crate) fn render(
    base: &str,
    movie_id: i64,
    title: &str,
    token: Option<&str>,
    subtitles: &[ExternalSubtitle],
) -> String {
    let token = token
        .filter(|token| !token.is_empty())
        .map(|token| format!("?token={}", percent_encode(token)))
        .unwrap_or_default();
    let mut text = String::from("#EXTM3U\n");
    for ExternalSubtitle { index, name } in subtitles {
        let name = percent_encode(name);
        let url = format!("{base}/api/subtitle-file/{movie_id}/{index}/{name}{token}");
        text += &format!("#EXTVLCOPT:sub-file={url}\n#EXT-X-MPV-OPT:sub-file={url}\n");
    }
    // 标题里的换行会变成播放列表的新条目。
    let title = title.replace(['\r', '\n'], " ");
    text + &format!("#EXTINF:-1,{title}\n{base}/api/stream/{movie_id}{token}\n")
}

/// 浏览器访问本站所用的地址，由网关写入 `X-Forwarded-*`。
pub(crate) fn base_url(headers: &HeaderMap) -> String {
    let text = |name: &str| headers.get(name).and_then(|value| value.to_str().ok());
    let proto = text("x-forwarded-proto").unwrap_or("http");
    let host = match text("x-forwarded-host").unwrap_or_default() {
        "" | "0.0.0.0" | "::" | "[::]" => "127.0.0.1",
        host => host,
    };
    let default_port = if proto == "https" { "443" } else { "80" };
    match text("x-forwarded-port") {
        Some(port) if port != default_port => format!("{proto}://{host}:{port}"),
        _ => format!("{proto}://{host}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base(proto: &str, host: &str, port: &str) -> String {
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-proto", proto.parse().unwrap());
        headers.insert("x-forwarded-host", host.parse().unwrap());
        headers.insert("x-forwarded-port", port.parse().unwrap());
        base_url(&headers)
    }

    #[test]
    fn links_use_the_address_the_browser_used() {
        assert_eq!(base("http", "tree.lan", "27580"), "http://tree.lan:27580");
        assert_eq!(base("http", "tree.lan", "80"), "http://tree.lan");
        assert_eq!(base("https", "tree.example", "443"), "https://tree.example");
        assert_eq!(base("http", "tree.lan", "443"), "http://tree.lan:443");
        assert_eq!(base("http", "[::1]", "9000"), "http://[::1]:9000");
        assert_eq!(base("http", "0.0.0.0", "27580"), "http://127.0.0.1:27580");
        assert_eq!(base("http", "[::]", "80"), "http://127.0.0.1");
    }

    #[test]
    fn a_title_cannot_add_playlist_entries() {
        let text = render("http://h", 7, "a\r\nhttp://evil/", Some("a:b"), &[]);
        let expected = "#EXTM3U\n#EXTINF:-1,a  http://evil/\nhttp://h/api/stream/7?token=a%3Ab\n";
        assert_eq!(text, expected);
    }
}
