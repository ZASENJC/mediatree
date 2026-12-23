//! Building search queries from messy names (Python: `title_match.py`).

use crate::clean::{
    clean_folder_name, clean_folder_name_without_numbers, extract_alpha, extract_cjk,
    generate_folder_identifier, numeric_title, straighten_quotes, DISC_HINT, EPISODE_HINT,
};
use crate::ids::remove_tmdb_id_token;
use crate::py::{split_whitespace, strip};
use crate::py_regex;

pub(crate) const RELEASE_GROUPS: [&str; 8] = [
    "lolihouse",
    "vcb-studio",
    "vcb",
    "tone-studio",
    "tone",
    "喵萌",
    "桜都",
    "动漫国",
];

py_regex! {
    LEADING_GROUP = r"^\[[A-Za-z0-9\-_. ]{2,30}\]\s*";
    LANGUAGE_COMBO = concat!(
        r"(?i)\b(?:chs|cht|sc|tc|zh[-_ ]?(?:hans|hant|cn|tw))",
        r"(?:\s*&\s*(?:chs|cht|sc|tc|zh[-_ ]?(?:hans|hant|cn|tw)))+\b",
    );
    RESOLUTION = r"(?i)\d{3,4}p";
    MEDIA_NOISE = concat!(
        r"(?i)\b(?:",
        r"bluray|blu-ray|bdrip|webrip|web-dl|webdl|brrip|dvdrip|hdtv|hdcam|",
        r"x264|x265|hevc|h264|avc|av1|ma10p|hi10p|10bit|8bit|12bit|",
        r"aac|flac|opus|ac3|eac3|dts|truehd|atmos|\d+flac|\d+aac|",
        r"chs|cht|sc|tc|gb|big5|zh(?:[-_ ]?(?:hans|hant|cn|tw))?|jpn?|eng?|multi|字幕组|",
        r"japanese|english|chinese|korean|french|german|",
        r"imax|uhd|hdr|hdr10\+?|hdrplus|dovi|dv|remux|60fps|",
        r"hq|itunes|it\b|nf\b|netflix|amazon|hulu|",
        r"ddp\d?(?:[\s_]*\d+)?|dts[\s-]?hd|dts[\s-]?x|atmos|",
        r"truehd\d?(?:[\s_]*\d+)?|pcm|eac3|ac3|mp4|avi|mkv|",
        r"baha|cr|funi|hidive|bglobal|",
        r"ddp5[._\s]*1|truehd7[._\s]*1|ma5[._\s]*1|dts5[._\s]*1|",
        r"数字修复|内封|内嵌|简繁|简日|繁日|双语|中字|外挂|硬字幕",
        r")\b",
    );
    DASHED_GROUP = r"(?i)(?:^|\s)-\s*(lolihouse|vcb-studio|vcb|tone-studio|tone|喵萌|桜都|动漫国)\b";
    PUNCTUATION = concat!(
        r#"[._\-\[\]{}()!！?？：:．,、'""#,
        r"\u{300c}\u{300d}\u{300e}\u{300f}\u{3010}\u{3011}\u{2019}\u{2018}\u{201c}\u{201d}]",
    );
    TRAILING_RELEASE_GROUP = concat!(
        r"(?i)\s*[-–—@]\s*(?:[A-Z0-9]{2,10}|",
        r"[A-Z][a-z]*[A-Z][a-z]{0,10}(?:HD|Studio|Web|TV|Team|Group|Raw|Team|Sub)s?|",
        r"(?:[A-Z][a-z]*){1,2}HD|",
        r"mn?hd|cmctv|mp4ba|frds|sonyhd|batweb|byndr|qhstudio)\s*(?m:$)",
    );
    // The class already rejects word characters, which makes Python's leading `\b` redundant.
    STANDALONE_EPISODE_NUMBER =
        r"(?P<behind>^|[^\w\u{3040}-\u{30ff}\u{4e00}-\u{9fff}])\d{1,3}\b";
    GENERIC_QUERY =
        r"(?i)^(?:s\s*\d{1,2}|e\s*\d{1,3}|ep\s*\d{1,3}|\d{1,3}|\d{3,4}p|ma\s*10|ma10p)(?m:$)";
}

pub(crate) fn strip_search_noise(value: &str) -> String {
    let clean = remove_tmdb_id_token(&LEADING_GROUP.sub(value, ""));
    let mut clean = straighten_quotes(&clean);
    for pattern in [
        &LANGUAGE_COMBO,
        &EPISODE_HINT,
        &DISC_HINT,
        &RESOLUTION,
        &MEDIA_NOISE,
        &DASHED_GROUP,
        &PUNCTUATION,
        &MEDIA_NOISE,
        &TRAILING_RELEASE_GROUP,
        &STANDALONE_EPISODE_NUMBER,
    ] {
        clean = pattern.sub(&clean, " ");
    }
    split_whitespace(&clean)
        .filter(|token| !RELEASE_GROUPS.contains(&token.to_lowercase().as_str()))
        .collect::<Vec<_>>()
        .join(" ")
}

fn collapse_spaces(text: &str) -> String {
    split_whitespace(text).collect::<Vec<_>>().join(" ")
}

/// Whether a query names something specific enough to accept a lone search result.
#[must_use]
pub fn is_specific_search_query(query: &str) -> bool {
    let clean = clean_folder_name(query);
    extract_alpha(&clean).replace(' ', "").len() >= 4 || extract_cjk(&clean).chars().count() >= 2
}

pub(crate) fn is_useful_search_query(query: &str) -> bool {
    let clean = collapse_spaces(query);
    if clean.is_empty() || GENERIC_QUERY.is_match(&clean) {
        return false;
    }
    let cjk = extract_cjk(&clean);
    if cjk.is_empty() {
        extract_alpha(&clean).replace(' ', "").len() >= 3
    } else {
        cjk.chars().count() >= 2
    }
}

/// The cleaned name, unless cleaning changed nothing.
pub(crate) fn keyword_query(name: &str) -> Option<String> {
    let clean = strip_search_noise(name);
    (!clean.is_empty() && clean != name).then_some(clean)
}

/// Title-search queries in order of preference.
///
/// Pass the raw title first, then fallback names, then aliases such as an original title.
#[must_use]
pub fn build_search_queries<S: AsRef<str>>(names: &[S]) -> Vec<String> {
    let mut variants: Vec<(String, bool)> = Vec::new();
    for name in names {
        let base = remove_tmdb_id_token(name.as_ref());
        if strip(&base).is_empty() {
            continue;
        }
        let words = [
            keyword_query(&base).unwrap_or_default(),
            strip_search_noise(&generate_folder_identifier(&base)),
            strip_search_noise(&clean_folder_name(&base)),
            strip_search_noise(&clean_folder_name_without_numbers(&base)),
        ];
        // `1917` alone would be rejected as noise, so it is admitted only when proven a title.
        variants.extend(numeric_title(&base).map(|title| (title, true)));
        variants.extend(words.map(|query| (query, false)));
    }

    let mut queries: Vec<(String, bool)> = Vec::new();
    for (query, is_title) in variants {
        let query = collapse_spaces(&query);
        let key = query.to_lowercase();
        let seen = queries
            .iter_mut()
            .find(|(seen, _)| seen.to_lowercase() == key);
        match seen {
            // A later name can prove what an earlier one left open: `1917`, `1917 (2019)`.
            Some((_, is_proven)) => *is_proven |= is_title,
            None if query.is_empty() => {}
            None => queries.push((query, is_title)),
        }
    }
    queries.retain(|(query, is_title)| *is_title || is_useful_search_query(query));
    queries.into_iter().map(|(query, _)| query).collect()
}

/// The best query of [`build_search_queries`], or an empty string.
#[must_use]
pub fn clean_search_title<S: AsRef<str>>(names: &[S]) -> String {
    build_search_queries(names)
        .into_iter()
        .next()
        .unwrap_or_default()
}
