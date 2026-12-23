//! 缓存键。升级和退回 Python 时都要认得对方留下的文件，所以算法不能改。

use std::fs::Metadata;
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;

use md5::{Digest as _, Md5};
use storage_api::args::CHOSEN_COVER;

/// `md5(bytes).hexdigest()[:16]`
#[must_use]
pub fn digest(bytes: impl AsRef<[u8]>) -> String {
    let mut key = format!("{:x}", Md5::digest(bytes));
    key.truncate(16);
    key
}

/// 用户按网址选的封面的键，与刮削来的区分开（DIFF-134）。
#[must_use]
pub fn chosen(url: &str) -> String {
    format!("{CHOSEN_COVER}{}", digest(url))
}

/// 是否是 [`digest`] 或 [`chosen`] 产生的键。
#[must_use]
pub fn is_key(name: &str) -> bool {
    let key = name.strip_prefix(CHOSEN_COVER).unwrap_or(name);
    key.len() == 16
        && key
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// `image` 是缓存键或缓存文件的路径时，返回其中的键。
#[must_use]
pub fn stored(image: &str) -> Option<&str> {
    let name = image.rsplit('/').next()?;
    let key = name.strip_suffix(".jpg").unwrap_or(name);
    is_key(key).then_some(key)
}

/// 用作背景的本地图片。它保持原尺寸，不能与同一图片缩小后的封面共用键。
#[must_use]
pub fn backdrop(raw: &[u8]) -> String {
    digest([b"backdrop:", raw].concat())
}

/// 影片没有封面时，截取画面作为封面的键。
#[must_use]
pub fn video_cover(path: &str) -> String {
    digest(format!("cover:{path}"))
}

/// 剧集截图的键。影片文件换掉后会重新截取。
#[must_use]
pub fn video_still(path: &str, file: &Metadata) -> String {
    digest(format!("{path}:{}", version(file)))
}

/// 续播截图的键。`resolved` 是去掉符号链接后的路径。
#[must_use]
pub fn continue_snapshot(resolved: &Path, file: &Metadata) -> String {
    digest(format!("continue:{}:{}", resolved.display(), version(file)))
}

/// `f"{st_mtime_ns}:{st_size}"`
fn version(file: &Metadata) -> String {
    let nanoseconds = i128::from(file.mtime()) * 1_000_000_000 + i128::from(file.mtime_nsec());
    format!("{nanoseconds}:{}", file.size())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_match_the_ones_python_wrote() {
        let url = "https://image.tmdb.org/t/p/w1280/tlm8UkiQsitc8rSuIAscQDCnP8d.jpg";
        assert_eq!(digest(url), "f751bee70c0110bf");
        assert!(is_key("f751bee70c0110bf") && is_key(&chosen(url)));
        for other in ["F751BEE70C0110BF", "f751bee70c0110b", "user-", "ep_1", ""] {
            assert!(!is_key(other), "{other}");
        }
    }
}
