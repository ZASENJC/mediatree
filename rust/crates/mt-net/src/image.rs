use std::time::Duration;

use bytes::Bytes;
use tokio::time::{timeout_at, Instant};

use crate::client::{host_of, parse_url};
use crate::{Hop, Hosts, NetError, Source, Transport, MAX_BODY};

/// Python's default for `fetch_safe_image`; the cover downloader passes 30 seconds.
pub const IMAGE_TIMEOUT: Duration = Duration::from_secs(15);

const IMAGE_HOSTS: [&str; 5] = [
    "image.tmdb.org",
    "www.themoviedb.org",
    "javdatabase.com",
    "bgm.tv",
    "bangumi.tv",
];
const MAX_REQUESTS: u32 = 5;
const TOTAL_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub bytes: Bytes,
    pub content_type: String,
}

/// Downloads an image from the known artwork hosts, as Python's `fetch_safe_image` does, or
/// from `plugin_hosts`, the ones uploaded plugins name. The latter count as
/// [`Source::ThirdParty`] on every hop.
///
/// `silence` bounds each wait for the upstream, not the whole download.
///
/// # Errors
///
/// When a hop leaves these hosts, or the final response is not a `200` image of at
/// most 8 MiB. Python callers treat every failure as "no image".
pub async fn fetch_image(
    transport: &dyn Transport,
    plugin_hosts: &Hosts,
    url: &str,
    headers: &[(String, String)],
    silence: Duration,
) -> Result<Image, NetError> {
    let deadline = Instant::now() + TOTAL_TIMEOUT;
    let image = follow(transport, plugin_hosts, url, headers, silence, deadline);
    timeout_at(deadline, image)
        .await
        .unwrap_or(Err(NetError::Timeout))
}

async fn follow(
    transport: &dyn Transport,
    plugin_hosts: &Hosts,
    url: &str,
    headers: &[(String, String)],
    silence: Duration,
    deadline: Instant,
) -> Result<Image, NetError> {
    let hosts = Hosts::new(IMAGE_HOSTS)?;
    let mut url = parse_url(url)?;
    for _ in 0..MAX_REQUESTS {
        let (source, headers) = if hosts.allows(&url) {
            (Source::Builtin, headers.to_vec())
        } else if plugin_hosts.allows(&url) {
            // The caller's `Referer` names another site, and many sites refuse a request
            // without a `User-Agent`.
            let agent = ("User-Agent".to_string(), "Mozilla/5.0".to_string());
            (Source::ThirdParty, vec![agent])
        } else {
            return Err(NetError::HostNotAllowed(host_of(&url)));
        };
        let hop = Hop {
            method: "GET".to_string(),
            url: url.clone(),
            headers,
            body: None,
            source,
            timeout: silence,
            deadline,
            max_body: MAX_BODY,
        };
        let response = transport.send(hop).await?;
        if (300..400).contains(&response.status) {
            let location = response
                .header("location")
                .filter(|location| !location.is_empty())
                .ok_or(NetError::Status(response.status))?;
            url = url.join(location).map_err(|_| NetError::InvalidUrl)?;
            url = parse_url(url.as_str())?;
            continue;
        }
        if response.status != 200 {
            return Err(NetError::Status(response.status));
        }
        let content_type = response
            .header("content-type")
            .unwrap_or("image/jpeg")
            .to_string();
        if !content_type.to_ascii_lowercase().starts_with("image/") {
            return Err(NetError::NotAnImage);
        }
        if response.body.len() as u64 > MAX_BODY {
            return Err(NetError::TooLarge(MAX_BODY));
        }
        return Ok(Image {
            bytes: response.body,
            content_type,
        });
    }
    Err(NetError::TooManyRedirects(MAX_REQUESTS - 1))
}
