//! 分段下载应用包，边写文件边计算 sha256。

use std::fs::File;
use std::io::Write as _;
use std::path::Path;
use std::time::Duration;

use bytes::Bytes;
use mt_net::{NetError, Response};
use sdk::web::blocking;
use sha2::{Digest as _, Sha256};

use crate::refusal::Refusal;
use crate::remote::Remote;

/// `mt-net` 的响应体上限是 8 MiB；取小一些，进度更新得更勤。
const PIECE: u64 = 4 * 1024 * 1024;
const ATTEMPTS: u32 = 4;
const ACTION: &str = "下载应用包";

/// 下载到 `target`，返回 sha256。`size` 是清单里的大小，内容多于或少于它都算失败。
pub async fn download(
    remote: &Remote,
    url: &str,
    size: u64,
    target: &Path,
    pause: Duration,
    mut progress: impl FnMut(u64),
) -> Result<String, Refusal> {
    let failed = |error: std::io::Error| Refusal::io(ACTION, &error);
    let path = target.to_owned();
    let mut file = blocking(move || File::create(path)).await.map_err(failed)?;
    let mut sha256 = Sha256::new();
    let mut done = 0;
    while done < size {
        let last = (done + PIECE).min(size) - 1;
        let piece = piece(remote, url, done, last, pause).await?;
        done += piece.len() as u64;
        (file, sha256) = blocking(move || {
            sha256.update(&piece);
            file.write_all(&piece).map(|()| (file, sha256))
        })
        .await
        .map_err(failed)?;
        progress(done);
    }
    blocking(move || file.sync_all()).await.map_err(failed)?;
    Ok(sha256
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

/// 网络短暂中断时重试同一段，已经下好的不用重来。
async fn piece(
    remote: &Remote,
    url: &str,
    first: u64,
    last: u64,
    pause: Duration,
) -> Result<Bytes, Refusal> {
    let mut attempt = 1;
    loop {
        let error = match remote.range(url, first, last).await {
            Ok(response) => match expected(response, first, last) {
                Ok(piece) => return Ok(piece),
                Err(error) => error,
            },
            Err(error) => error,
        };
        let permanent = matches!(error, NetError::HostNotAllowed(_) | NetError::Status(404));
        if permanent || attempt == ATTEMPTS {
            return Err(Refusal::upstream(ACTION, &error));
        }
        tracing::warn!(%error, attempt, "retrying a piece of the app package");
        tokio::time::sleep(pause * attempt).await;
        attempt += 1;
    }
}

/// 核对拿到的正是要的那一段。不支持分段的服务器会返回 200 和整个文件，截取即可。
fn expected(response: Response, first: u64, last: u64) -> Result<Bytes, NetError> {
    let range = first as usize..last as usize + 1;
    let body = response.body;
    let piece = if response.status == 206 && body.len() == range.len() {
        let sent = response
            .headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("content-range"))
            .map_or("", |(_, value)| value);
        sent.starts_with(&format!("bytes {first}-{last}/"))
            .then_some(body)
    } else if response.status == 200 && body.len() >= range.end {
        Some(body.slice(range))
    } else {
        None
    };
    piece.ok_or_else(|| NetError::Upstream("返回的数据不完整".to_owned()))
}
