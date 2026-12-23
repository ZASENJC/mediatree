//! Matching sidecar files (audio, subtitles) to a video by name.

use std::collections::HashSet;

use mt_naming::py::{is_space, parse_int, split_whitespace, strip};
use mt_naming::{
    is_language_tag, normalize_title_key, parse_anime_filename, py_regex, strip_language_suffix,
};

py_regex! {
    BRACKETED = r"\[[^\]]*\]|\([^\)]*\)";
    SEPARATORS = r"[\._\-]+";
    SPACES = r"\s+";

    EPISODE_MARK = r"(?i)\b(?:S\d{1,2}E\d{1,3}|EP(?:ISODE)?\s*\.?\s*\d{1,3}|E\d{1,3})\b";
    CN_EPISODE = r"第\s*\d{1,3}\s*[集話话]";
    TECHNICAL = concat!(
        r"(?i)\b\d{3,4}p\b|",
        r"\b(?:x264|x265|h264|h265|hevc|avc|aac|flac|web-dl|bdrip|bluray)\b",
    );
    SEPARATED_NUMBER = r"[\[\(\s._\-](\d{1,3})[\]\)\s._\-]";

    TAGGED_NUMBER = r"\[(\d{1,3})\]\[[^\]]+\]";
    SEASON_EPISODE = r"(?i)\bS\d{1,2}E(\d{1,3})\b";
    EP_NUMBER = r"(?i)\bEP(?:ISODE)?\s*\.?\s*(\d{1,3})\b";
    E_NUMBER = r"(?i)\bE(\d{1,3})\b";
    CN_NUMBER = r"第\s*(\d{1,3})\s*[集話话]";

    SIMPLIFIED = r"(?:^|[^a-z0-9])zh[-_ ]?(?:cn|hans|sg)(?:\z|[^a-z0-9])";
    TRADITIONAL = r"(?:^|[^a-z0-9])zh[-_ ]?(?:tw|hant|hk)(?:\z|[^a-z0-9])";
}

/// A file stem prepared for [`match_score`].
#[derive(Debug, Clone)]
pub struct RelatedName {
    stem: String,
    without_language: String,
    episode: Option<i64>,
    normalized: String,
    tokens: HashSet<String>,
    pub(crate) series: String,
}

impl RelatedName {
    #[must_use]
    pub fn new(stem: &str) -> Self {
        let normalized = normalize(stem);
        Self {
            stem: stem.to_owned(),
            without_language: strip_language_suffix(stem),
            episode: episode_number(stem),
            tokens: normalized
                .split(' ')
                .filter(|t| !t.is_empty())
                .map(str::to_owned)
                .collect(),
            normalized,
            series: series_key(stem),
        }
    }

    /// The episode number in the name.
    #[must_use]
    pub fn episode(&self) -> Option<i64> {
        self.episode
    }

    /// The lowercase name without language suffix, brackets and separators.
    #[must_use]
    pub fn normalized(&self) -> &str {
        &self.normalized
    }
}

/// How well a sidecar file belongs to a video, 0 (unrelated) to 120 (same name).
#[must_use]
pub fn match_score(video: &RelatedName, related: &RelatedName) -> u32 {
    if related.stem == video.stem {
        return 120;
    }
    if related.without_language == video.stem {
        return 116;
    }
    if related.episode != video.episode {
        return 0;
    }
    let (wanted, name) = (video.normalized.as_str(), related.normalized.as_str());
    if name == wanted {
        return 100;
    }
    if strip_language_words(name) == wanted {
        return 96;
    }
    if let Some(rest) = name.strip_prefix(wanted) {
        return if rest.starts_with(' ') { 90 } else { 80 };
    }
    let shared = video.tokens.intersection(&related.tokens).count();
    if !video.tokens.is_empty() && shared >= video.tokens.len().min(3) {
        return 60 + u32::try_from(shared * 4).map_or(20, |bonus| bonus.min(20));
    }
    if video.episode.is_none() {
        return 0;
    }
    let same_series = !video.series.is_empty()
        && !related.series.is_empty()
        && (related.series.contains(&video.series) || video.series.contains(&related.series));
    if same_series {
        88
    } else {
        72
    }
}

fn strip_language_words(name: &str) -> String {
    const LANGUAGE_WORDS: [&str; 9] = [
        "chi", "cn", "gb", "big5", "english", "japanese", "简体", "繁体", "中文",
    ];
    let mut tokens: Vec<_> = split_whitespace(name).collect();
    while tokens
        .last()
        .is_some_and(|token| LANGUAGE_WORDS.contains(token) || is_language_tag(token))
    {
        tokens.pop();
    }
    tokens.join(" ")
}

fn normalize(name: &str) -> String {
    let name = strip_language_suffix(name).to_lowercase();
    let name = BRACKETED.sub(&name, " ");
    let name = SEPARATORS.sub(&name, " ");
    strip(&SPACES.sub(&name, " ")).to_owned()
}

fn series_key(name: &str) -> String {
    let key = normalize_title_key(name);
    if !key.is_empty() {
        return key;
    }
    let mut clean = name.to_owned();
    for pattern in [
        &BRACKETED,
        &EPISODE_MARK,
        &CN_EPISODE,
        &TECHNICAL,
        &SEPARATED_NUMBER,
    ] {
        clean = pattern.sub(&clean, " ");
    }
    normalize(&clean)
}

fn episode_number(name: &str) -> Option<i64> {
    let info = parse_anime_filename(name);
    if !info.episode_label.is_empty() {
        // `None` for 12.5, which must not get the files of episode 12.
        return info.episode.map(i64::from);
    }
    [
        &TAGGED_NUMBER,
        &SEASON_EPISODE,
        &EP_NUMBER,
        &E_NUMBER,
        &CN_NUMBER,
        &SEPARATED_NUMBER,
    ]
    .into_iter()
    .find_map(|pattern| {
        parse_int(pattern.first_group(name)?).filter(|number| (1..1000).contains(number))
    })
}

/// The language a sidecar file's stem names, or `und`.
#[must_use]
pub fn guess_language(stem: &str) -> &'static str {
    let name = stem.to_lowercase();
    let spaced = name.replace(['.', '_'], " ");
    let parts: HashSet<&str> = name
        .split(|c| is_space(c) || matches!(c, '.' | '_' | '-'))
        .collect();
    let any = |words: &[&str]| words.iter().any(|word| parts.contains(word));
    if SIMPLIFIED.is_match(&spaced) || any(&["chs", "sc", "hans", "gb", "简体"]) {
        "zh-cn"
    } else if TRADITIONAL.is_match(&spaced) || any(&["cht", "tc", "hant", "big5", "繁", "繁体"])
    {
        "zh-tw"
    } else if any(&["chi", "zh", "cn", "中文", "chinese"]) {
        "zh"
    } else if any(&["jpn", "jp", "ja", "japanese", "日"]) {
        "jpn"
    } else if any(&["kor", "ko", "kr", "korean", "韩"]) {
        "kor"
    } else if any(&["eng", "en", "english", "英"]) {
        "eng"
    } else {
        "und"
    }
}
