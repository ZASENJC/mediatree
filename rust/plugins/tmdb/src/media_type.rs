//! 只有 ID、没有写明类型时，按本地线索推断电影或剧集。

use crate::detail::Kind;
use mt_naming::{infer_tmdb_media_type, nfo_type, DirVideos, MediaType, MediaTypeHints};
use plugin_support::json::Json;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scores {
    pub movie: u32,
    pub tv: u32,
}

impl Scores {
    /// 领先至少 `margin` 分的一方。
    pub fn leader(self, margin: u32) -> Option<Kind> {
        if self.tv >= self.movie + margin {
            Some(Kind::Tv)
        } else if self.movie >= self.tv + margin {
            Some(Kind::Movie)
        } else {
            None
        }
    }
}

impl From<MediaType> for Kind {
    fn from(media_type: MediaType) -> Self {
        match media_type {
            MediaType::Movie => Kind::Movie,
            MediaType::Tv => Kind::Tv,
        }
    }
}

/// 插件不能读文件系统，同目录的视频统计由调用方写进 `movie-json`。
fn siblings(movie: &Json) -> DirVideos {
    let count = movie.get("directory_video_count").and_then(Json::as_i64);
    DirVideos {
        count: count.unwrap_or(0).try_into().unwrap_or(0),
        has_episode_pattern: movie.truthy("directory_has_episodes").is_some(),
    }
}

pub fn scores(movie: &Json, names: &[&str]) -> Scores {
    let text = |key: &str| movie.truthy(key).map_or(String::new(), Json::py_str);
    let (path, folder_levels) = (text("path"), text("folder_levels"));
    let local_metadata = match movie.get("local_metadata") {
        Some(Json::String(text)) => text.clone(),
        Some(other) => other.dumps(),
        None => String::new(),
    };
    let found = infer_tmdb_media_type(
        &MediaTypeHints {
            path: &path,
            folder_levels: &folder_levels,
            tmdb_type: movie.get("tmdb_type").and_then(Json::as_str),
            has_tmdb_episode: ["tmdb_season", "tmdb_episode"]
                .iter()
                .any(|key| movie.field(key) != Json::Null),
            nfo_type: &nfo_type(&local_metadata),
            siblings: siblings(movie),
        },
        names,
    );
    Scores {
        movie: found.movie_score,
        tv: found.tv_score,
    }
}
