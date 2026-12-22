//! 名称里的 TMDB / IMDB ID，以及只有 ID、没有类型时的电影 / 剧集推断。

use crate::detail::Kind;
use crate::naming::{has_episode_hint, patterns, python_regex, TMDB_TYPED, TMDB_UNTYPED};
use plugin_support::json::{parse, Json};
use regex::Regex;
use std::sync::LazyLock;

patterns! {
    IMDB_ID = r"(?i)(?:\[|\(|\b)(?:imdb)?(?:id)?[\s:=._-]*(tt\d{7,10})(?:\]|\)|\b|$)";
    SEASON_HINT = r"(?i)(?:\bS(?:eason)?\s*\d{1,3}\b|\bSpecials?\b|第\s*\d{1,3}\s*[季期])";
    DISC_HINT = r"(?i)\b(?:CD|DVD|Disc|Disk|Part|Pt)\s*0?\d{1,3}\b";
    YEAR_HINT = r"[\(\[](?:19|20)\d{2}[\)\]]";
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TmdbToken {
    pub id: u64,
    pub kind: Option<Kind>,
}

/// 名称中最靠前的 TMDB ID；`tmdbid=tv:1399` 这类写法带类型。
pub fn extract_tmdb_token(name: &str) -> Option<TmdbToken> {
    let typed = TMDB_TYPED.captures(name);
    let untyped = TMDB_UNTYPED.captures(name);
    let start = |found: &Option<regex::Captures<'_>>| {
        found.as_ref().and_then(|c| c.get(0)).map(|m| m.start())
    };
    let use_typed = match (start(&typed), start(&untyped)) {
        (Some(typed), Some(untyped)) => typed <= untyped,
        (typed, _) => typed.is_some(),
    };
    let found = if use_typed { typed } else { untyped }?;
    let kind = if use_typed {
        match found[1].to_lowercase().as_str() {
            "movie" | "m" => Some(Kind::Movie),
            _ => Some(Kind::Tv),
        }
    } else {
        None
    };
    let id = found[if use_typed { 2 } else { 1 }].parse().ok()?;
    Some(TmdbToken { id, kind })
}

pub fn extract_imdb_id(name: &str) -> Option<String> {
    Some(IMDB_ID.captures(name)?[1].to_lowercase())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Scores {
    pub movie: i32,
    pub tv: i32,
}

impl Scores {
    /// 领先至少 `margin` 分的一方。
    pub fn leader(self, margin: i32) -> Option<Kind> {
        if self.tv >= self.movie + margin {
            Some(Kind::Tv)
        } else if self.movie >= self.tv + margin {
            Some(Kind::Movie)
        } else {
            None
        }
    }
}

/// `movie-json` 里的目录统计由调用方提供：插件不能读文件系统。
fn directory(movie: &Json) -> (i64, bool) {
    let count = movie.get("directory_video_count").and_then(Json::as_i64);
    (
        count.unwrap_or(0),
        movie.truthy("directory_has_episodes").is_some(),
    )
}

fn nfo_type(movie: &Json) -> String {
    let metadata = match movie.get("local_metadata") {
        Some(Json::String(text)) => parse(text).unwrap_or(Json::Null),
        Some(other) => other.clone(),
        None => Json::Null,
    };
    metadata
        .get("nfo")
        .and_then(|nfo| nfo.truthy("nfo_type"))
        .or_else(|| metadata.truthy("nfo_type"))
        .map(|value| value.py_str().to_lowercase())
        .unwrap_or_default()
}

pub fn media_type_scores(movie: &Json, names: &[&str]) -> Scores {
    let text = |key: &str| movie.truthy(key).map_or(String::new(), Json::py_str);
    let path = text("path");
    let mut parts = vec![path.clone(), text("folder_levels")];
    parts.extend(
        names
            .iter()
            .filter(|n| !n.is_empty())
            .map(|n| n.to_string()),
    );
    let haystack = parts.join(" / ");
    let episode = has_episode_hint(&haystack);
    let season = SEASON_HINT.is_match(&haystack);

    let mut scores = Scores::default();
    if episode {
        scores.tv += 5;
    }
    if season {
        scores.tv += 4;
    }
    match movie.get("tmdb_type").and_then(Json::as_str) {
        Some("tv") => scores.tv += 5,
        Some("movie") => scores.movie += 5,
        _ => {}
    }
    if movie.field("tmdb_season") != Json::Null || movie.field("tmdb_episode") != Json::Null {
        scores.tv += 5;
    }
    match nfo_type(movie).as_str() {
        "tvshow" | "episodedetails" | "episode" => scores.tv += 5,
        "movie" => scores.movie += 5,
        _ => {}
    }
    if !path.is_empty() {
        let (count, has_episodes) = directory(movie);
        if count > 1 && has_episodes {
            scores.tv += 4;
        } else if count == 1 && !episode && !season {
            scores.movie += 2;
        } else if count > 1 && DISC_HINT.is_match(&haystack) {
            scores.movie += 3;
        }
    }
    if !episode && YEAR_HINT.is_match(&haystack) {
        scores.movie += 2;
    }
    if !episode && !season {
        scores.movie += 2;
    }
    scores
}
