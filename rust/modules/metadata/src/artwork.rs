//! 与 artwork 模块的约定，见 README。

use std::time::Duration;

use axum::body::Body;
use axum::http::{header, Request};
use contracts::events::{EventType, MetadataAppliedData};
use sdk::Platform;
use serde::Deserialize;
use serde_json::json;

const FETCH_TIMEOUT: Duration = Duration::from_secs(40);
const PUBLISH_ATTEMPTS: u32 = 3;

/// 下载分集剧照，返回它的保存路径。任何失败都按没有剧照处理。
pub async fn fetch_still(platform: &Platform, url: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct Answer {
        path: String,
    }
    let body = json!({ "kind": "still", "url": url }).to_string();
    let request = Request::post("/internal/artwork/fetch")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body))
        .ok()?;
    let work = async {
        let artwork = platform.capabilities();
        let response = artwork.call("artwork.fetch@1", request).await;
        let response = response.map_err(|error| error.to_string())?;
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), 64 * 1024).await;
        if !status.is_success() {
            return Err(format!("artwork answered {status}"));
        }
        let body = body.map_err(|error| error.to_string())?;
        serde_json::from_slice(&body).map_err(|error| error.to_string())
    };
    let answer: Result<Answer, String> = tokio::time::timeout(FETCH_TIMEOUT, work)
        .await
        .unwrap_or_else(|_| Err("timed out".to_owned()));
    match answer {
        Ok(answer) => Some(answer.path),
        Err(error) => {
            tracing::warn!(url, error, "没有取到剧照");
            None
        }
    }
}

/// 通知 artwork 下载封面。数据已经写好，发布失败只会让封面晚些出现。
pub async fn publish_applied(
    platform: &Platform,
    library: &str,
    movie_ids: &[i64],
    cover_remote: &str,
    replace: bool,
) {
    if movie_ids.is_empty() {
        return;
    }
    let data = MetadataAppliedData {
        media_root: library.to_owned(),
        movie_ids: movie_ids.to_vec(),
        cover_remote: cover_remote.to_owned(),
        replace,
    };
    for attempt in 1..=PUBLISH_ATTEMPTS {
        let key = format!("library:{library}");
        let sent = platform
            .events()
            .publish(EventType::MetadataApplied, key, &data)
            .await;
        match sent {
            Ok(_) => return,
            Err(error) if attempt == PUBLISH_ATTEMPTS => {
                tracing::warn!(library, %error, "could not announce applied metadata");
            }
            Err(_) => tokio::time::sleep(Duration::from_millis(300) * attempt).await,
        }
    }
}
