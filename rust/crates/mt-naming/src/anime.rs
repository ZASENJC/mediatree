//! Release-style file names (Python: `anime_naming.py`).

use std::ops::Range;

use crate::dashed::dashed_episode;
use crate::py::{is_space, parse_int, path_name, split_suffix, strip};
use crate::py_regex;

/// Language suffixes used by subtitle and audio sidecars.
pub const LANGUAGE_TAGS: [&str; 16] = [
    "zh", "chs", "cht", "sc", "tc", "chi", "cn", "hans", "hant", "zh-cn", "zh-tw", "ja", "jp",
    "jpn", "en", "eng",
];

/// Technical tags after [`compact_tag`].
pub(crate) const TECHNICAL_TAGS: [&str; 45] = [
    "720p",
    "1080p",
    "2160p",
    "4320p",
    "4k",
    "8k",
    "bdrip",
    "bluray",
    "webdl",
    "webrip",
    "web",
    "hdtv",
    "baha",
    "cr",
    "amzn",
    "amazon",
    "netflix",
    "nf",
    "bglobal",
    "ma10p1080p",
    "ma10p",
    "hi10p",
    "hevc",
    "avc",
    "av1",
    "h264",
    "h265",
    "x264",
    "x265",
    "aac",
    "flac",
    "opus",
    "ddp",
    "eac3",
    "ac3",
    "dts",
    "truehd",
    "aacavc",
    "hevcaac",
    "x265flac",
    "x264aac",
    "x265aac",
    "10bit",
    "8bit",
    "12bit",
];

/// Audio codecs after [`compact_tag`], with channels: `ddp51`, `dtshdma51`, `aac20`.
macro_rules! compact_audio {
    () => {
        concat!(
            r"(?:(?:aac|flac|opus|ddp|eac3|ac3|dts(?:hd(?:ma|hra)?|x)?|truehd)",
            r"(?:10|2[01]|[567]1)?(?:atmos)?)",
        )
    };
}

py_regex! {
    LANGUAGE_SUFFIX = r"(?i)(?:\.(?:zh-cn|zh-tw|chs|cht|sc|tc|chi|hans|hant|zh|cn|ja|jp|jpn|en|eng))+(?m:$)";
    LEADING_GROUP = r"^\s*[\[【\(（][^\]】\)）]{1,80}[\]】\)）]\s*";
    BRACKET = r"[\[【\(（](?P<body>[^\]】\)）]{1,120})[\]】\)）]";
    SXXEXX = r"(?i)\bS\d{1,3}\s*[-_. ]?\s*E(?P<ep>\d{1,4})(?:[-_. ]\d{2,4})?\b";
    ONE_X = r"(?i)\b\d{1,3}x(?P<ep>\d{1,4})\b";
    EP = r"(?i)\bEP(?:ISODE)?\s*[-_. ]?(?P<ep>\d{1,4})\b";
    E = r"(?i)(?:^|[\s._-])E(?P<ep>\d{1,4})(?:(?m:$)|[\s._-])";
    E_DOUBLE = r"(?i)(?:^|[\s._-])E(?P<ep>\d{1,4})[-_.]?(\d{1,4})\b";
    CN_EP = r"第\s*(?P<ep>\d{1,4})\s*[集話话]";
    CN_WORD_EP = r"第\s*[一二三四五六七八九十百千零〇两]+\s*[集話话]";
    HASH_EP = r"[#＃]\s*(?P<ep>\d{1,4})\b";
    VOL = r"(?i)\bV[Oo][Ll]\.?\s*(?P<ep>\d{1,3})\b";

    TOKEN_EPISODE = concat!(
        r"(?i)^(?:(\d{1,4})",
        r"|EP(?:ISODE)?\s*[-_. ]?(\d{1,4})",
        r"|E\s*[-_. ]?(\d{1,4})",
        r"|第\s*(\d{1,4})\s*[集話话]",
        r"|VOL\.?\s*(\d{1,3}))\z",
    );
    TAG_SEPARATORS = r"[\s._+\-]+";
    TECHNICAL = concat!(
        r"^(?:(?:ma|hi)?\d{1,2}p\d{3,4}p",
        r"|\d{3,4}p",
        r"|(?:8|10|12)bit",
        r"|(?:x26[45]|hevc|avc|av1|h26[45])",
        compact_audio!(),
        r"{0,3}|",
        compact_audio!(),
        r"{1,3})\z",
    );
    INLINE_TECHNICAL = concat!(
        r"(?i)\b(?:720p|1080p|2160p|4320p|4k|8k|bdrip|bluray|web-dl|webdl|webrip|",
        r"hevc|avc|h\.?264|h\.?265|x264|x265|",
        // Channels count only after a codec: `Area 5.1` is a title.
        r"(?:aac|flac|opus|ddp|eac3|ac3|dts(?:[\s.-]?hd(?:[\s._-]?(?:ma|hra))?|[\s-]?x)?|truehd)",
        r"(?:[\s._-]?(?:1[._]0|2[._][01]|[567][._]1))?(?:[\s._-]?atmos)?|",
        r"10bit|8bit|12bit|ma10p)\b",
    );
    WIDE_SPACES = r"[\u{3000}\t]+";
    DOTS = r"[._]+";
    TRAILING_DASH = r"\s*[-–—]+\s*(?m:$)";
    LEADING_DASH = r"^\s*[-–—]+\s*";
    SPACES = r"\s+";
    KEY_BRACKETS = r"[\[\]【】()（）{}]";
    KEY_SEPARATORS = r"[\s._\-–—:：,，、]+";

    /// `tmdb.py` `ep_pattern`, tried when [`extract_episode_number`] finds nothing.
    LOOSE_EPISODE = concat!(
        r"\[(\d{1,4})\]\[[^\]]+\]",
        r"|[eE][pP]?\s*(\d{1,4})",
        r"|[-_. ](\d{1,4})(?:[.\-_\s]|(?m:$))",
        r"|第\s*(\d{1,4})\s*[集話话]",
        r"|^(\d{1,4})[\s._-]",
        r"|[#＃](\d{1,4})",
        r"|[Nn]o\.?\s*(\d{1,4})",
    );
}

/// Order matters: the first pattern with an episode in 1..=9999 wins.
fn episode_patterns() -> [&'static crate::py::PyRegex; 8] {
    [&SXXEXX, &ONE_X, &EP, &E_DOUBLE, &E, &CN_EP, &HASH_EP, &VOL]
}

pub(crate) fn compact_tag(value: &str) -> String {
    TAG_SEPARATORS.sub(&value.to_lowercase(), "")
}

#[must_use]
pub fn is_language_tag(value: &str) -> bool {
    LANGUAGE_TAGS.contains(&strip(value).to_lowercase().as_str())
}

/// Whether `value` is a number in 1888..=2099.
#[must_use]
pub fn is_year_token(value: &str) -> bool {
    parse_int(value).is_some_and(|year| (1888..=2099).contains(&year))
}

#[must_use]
pub fn is_technical_tag(value: &str) -> bool {
    let compact = compact_tag(strip(value));
    TECHNICAL_TAGS.contains(&compact.as_str()) || TECHNICAL.is_match(&compact)
}

/// Drops the last extension; a name without one is returned unchanged, directories included.
///
/// The end of `Show.S01E05` and of `[G] Show - 12.5 [1080p]` is no extension, because the
/// episode would go with it.
#[must_use]
pub fn strip_known_extension(name: &str) -> &str {
    let file_name = path_name(name);
    match split_suffix(file_name) {
        (_, "") => name,
        (stem, _) if loses_episode(stem, file_name) => file_name,
        (stem, _) => stem,
    }
}

fn loses_episode(stem: &str, file_name: &str) -> bool {
    let digit = |c: Option<char>| c.is_some_and(|c| c.is_ascii_digit());
    let is_decimal =
        digit(stem.chars().next_back()) && digit(file_name[stem.len()..].chars().nth(1));
    (episode_in(stem).is_none() && episode_in(file_name).is_some())
        || (is_decimal
            && [stem, file_name]
                .into_iter()
                .any(|name| dashed_episode(name).is_some()))
}

#[must_use]
pub fn strip_language_suffix(stem: &str) -> String {
    LANGUAGE_SUFFIX.sub(stem, "")
}

#[must_use]
pub fn strip_release_group(stem: &str) -> &str {
    let rest = LEADING_GROUP
        .find(stem)
        .map_or(stem, |group| &stem[group.end..]);
    strip(rest)
}

pub(crate) fn valid_episode(number: i64) -> Option<u32> {
    let number = u32::try_from(number).ok();
    number.filter(|number| (1..10_000).contains(number))
}

fn parse_episode(digits: &str) -> Option<u32> {
    parse_int(digits).and_then(valid_episode)
}

pub(crate) fn parse_episode_token(token: &str) -> Option<u32> {
    let value = strip(token);
    if value.is_empty() || is_technical_tag(value) || is_year_token(value) {
        return None;
    }
    TOKEN_EPISODE.first_group(value).and_then(parse_episode)
}

/// The episode number in a file name, with or without its extension, 1..=9999.
#[must_use]
pub fn extract_episode_number(name: &str) -> Option<u32> {
    episode_in(strip_known_extension(name))
}

fn episode_in(stem: &str) -> Option<u32> {
    let stem = strip_language_suffix(stem);
    match dashed_episode(&stem) {
        Some(episode) => episode.number,
        None => marked_episode(strip_release_group(&stem)),
    }
}

/// An episode with a marker (`S01E05`, `EP05`, `第5话`) or in brackets.
pub(crate) fn marked_episode(text: &str) -> Option<u32> {
    marked_episode_at(text).map(|(_, episode)| episode)
}

/// [`marked_episode`] and where it is.
pub(crate) fn marked_episode_at(text: &str) -> Option<(Range<usize>, u32)> {
    episode_patterns()
        .into_iter()
        .find_map(|pattern| {
            let (span, [digits]) = pattern.groups(text, ["ep"])?;
            Some((span, parse_episode(digits)?))
        })
        .or_else(|| bracketed_episode(text))
}

/// Scores `[05]`-style tokens; the earliest of the best-scored ones wins.
fn bracketed_episode(text: &str) -> Option<(Range<usize>, u32)> {
    let brackets = BRACKET.find_all(text);
    let mut best: Option<(u32, &Range<usize>, u32)> = None;
    for (index, span) in brackets.iter().enumerate() {
        let Some(episode) = parse_episode_token(bracket_body(&text[span.clone()])) else {
            continue;
        };
        let titled = !text[..span.start]
            .trim_matches([' ', '-', '_', '.'])
            .is_empty();
        let before_tag = brackets
            .get(index + 1)
            .is_some_and(|next| is_technical_tag(bracket_body(&text[next.clone()])));
        let score = u32::from(titled) + u32::from(before_tag);
        if best.is_none_or(|(top, ..)| score > top) {
            best = Some((score, span, episode));
        }
    }
    best.map(|(_, span, episode)| (span.clone(), episode))
}

pub(crate) fn bracket_body(bracket: &str) -> &str {
    let mut chars = bracket.chars();
    chars.next();
    chars.next_back();
    chars.as_str()
}

/// The episode number used when matching a file stem against a TMDB season.
#[must_use]
pub fn extract_episode_number_loose(stem: &str) -> Option<u32> {
    let name = strip_language_suffix(strip_known_extension(stem));
    if let Some(episode) = dashed_episode(&name) {
        return episode.number;
    }
    extract_episode_number(stem).or_else(|| {
        let digits = LOOSE_EPISODE.first_group(stem)?;
        u32::try_from(parse_int(digits)?).ok()
    })
}

/// `EP05`, or an empty string without an episode.
#[must_use]
pub fn episode_label(episode: Option<u32>) -> String {
    episode.map_or_else(String::new, |number| format!("EP{number:02}"))
}

#[must_use]
pub fn clean_anime_title(name: &str) -> String {
    let stem = strip_language_suffix(strip_known_extension(name));
    let text = match dashed_episode(&stem) {
        Some(episode) => strip(&stem[episode.title]),
        None => strip_release_group(&stem),
    };
    let mut text = BRACKET.sub_with(text, |span| {
        let token = bracket_body(&text[span]);
        let droppable = parse_episode_token(token).is_some()
            || is_technical_tag(token)
            || is_language_tag(token)
            || is_year_token(token);
        if droppable {
            " ".to_owned()
        } else {
            format!(" {token} ")
        }
    });
    for pattern in episode_patterns() {
        text = pattern.sub(&text, " ");
    }
    for pattern in [
        &INLINE_TECHNICAL,
        &WIDE_SPACES,
        &DOTS,
        &TRAILING_DASH,
        &LEADING_DASH,
        &SPACES,
    ] {
        text = pattern.sub(&text, " ");
    }
    text.trim_matches(|c| " -_[](){}【】（）".contains(c))
        .to_owned()
}

/// A lower-case key for comparing series titles.
#[must_use]
pub fn normalize_title_key(name: &str) -> String {
    let title = clean_anime_title(name).to_lowercase();
    let title = KEY_BRACKETS.sub(&title, " ");
    let title = KEY_SEPARATORS.sub(&title, " ");
    title.trim_matches(is_space).to_owned()
}

/// What a file name says about its video.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnimeNameInfo {
    pub clean_title: String,
    /// The season in `Show S2 - 03`. That of `S02E03` is left out, as in Python.
    pub season: Option<i64>,
    pub episode: Option<u32>,
    /// `EP05`. For `EP12.5` and `EP00` there is no `episode`.
    pub episode_label: String,
    pub display_title: String,
}

/// Whether a name has an episode like `第一集`, for which no number is stored.
#[must_use]
pub fn has_episode_in_words(name: &str) -> bool {
    CN_WORD_EP.is_match(name)
}

#[must_use]
pub fn parse_anime_filename(name: &str) -> AnimeNameInfo {
    let clean_title = clean_anime_title(name);
    let dashed = dashed_episode(&strip_language_suffix(strip_known_extension(name)));
    let (season, episode, episode_label) = match dashed {
        Some(dashed) => (dashed.season, dashed.number, dashed.label),
        None => {
            let episode = extract_episode_number(name);
            (None, episode, episode_label(episode))
        }
    };
    let display_title = if clean_title.is_empty() || episode_label.is_empty() {
        clean_title.clone()
    } else {
        format!("{clean_title} - {episode_label}")
    };
    AnimeNameInfo {
        clean_title,
        season,
        episode,
        episode_label,
        display_title,
    }
}
