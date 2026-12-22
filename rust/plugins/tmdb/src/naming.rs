//! 标题清洗、搜索词生成与标题匹配，对应 `backend/app/title_match.py`。
//!
//! 单文件自用副本：`mt-naming` 合入后可以换成依赖它。`fixtures/golden/naming/` 固定行为。

use regex::{Captures, Regex};
use std::collections::BTreeSet;
use std::sync::LazyLock;

/// Python 的 `\s` 比 Rust 多 `\x1c`–`\x1f`。
pub(crate) fn python_regex(pattern: &str) -> Regex {
    Regex::new(&pattern.replace(r"\s", r"[\s\x1c-\x1f]")).expect("内置正则有效")
}

macro_rules! patterns {
    ($($name:ident = $pattern:expr;)*) => {
        $(static $name: LazyLock<Regex> = LazyLock::new(|| python_regex($pattern));)*
    };
}
pub(crate) use patterns;

patterns! {
    LEADING_GROUP = r"^\[[A-Za-z0-9\-_. ]{2,30}\]\s*";
    TMDB_BRACKET = r"(?i)[\[\(\{]\s*[^]\)\}]*\btmdb(?:id)?[\s:=._-]+(?:movie|tv|m|t)?[\s:=._-]*\d{1,10}\b[^]\)\}]*[\]\)\}]";
    // Python 用零宽断言检查边界字符；这里把它捕获后原样放回。
    TMDB_MALFORMED = r"(?i)\btmdb(?:id)?[\s:=._-]*(?:movie|tv|m|t)?[\s:=._-]*($|[\s\]\)\}\-_])";
    EMPTY_BRACKETS = r"[\[\(\{]\s*[\]\)\}]";
    TRAILING_DASH = r"\s*[-_]\s*$";
    LEADING_DASH = r"^\s*[-_]\s*";
    SPACES = r"\s+";
    YEAR = r"\(?\d{4}\)?";
    SQUARE_RUN = r"\[.*?\]";
    CURLY_RUN = r"\{.*?\}";
    BRACKET_PAIR = r"[\(\[\{][^\)\]\}]*[\)\]\}]";
    RESOLUTION = r"(?i)\d{3,4}p";
    RESOLUTION_LOWER = r"\d{3,4}p";
    DISC = r"(?i)\b(?:CD|DVD|Disc|Disk|Part|Pt)\s*0?\d{1,3}\b";
    FOLDER_NOISE = r"(?i)\b(bluray|bdrip|webrip|web-dl|brrip|dvdrip|hdtv|hdcam|x264|x265|hevc|h264|avc|av1)\b";
    MEDIA_NOISE = concat!(
        r"(?i)\b(?:bluray|blu-ray|bdrip|webrip|web-dl|webdl|brrip|dvdrip|hdtv|hdcam|",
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
        r"数字修复|内封|内嵌|简繁|简日|繁日|双语|中字|外挂|硬字幕)\b",
    );
    LANGUAGE_COMBO = r"(?i)\b(?:chs|cht|sc|tc|zh[-_ ]?(?:hans|hant|cn|tw))(?:\s*&\s*(?:chs|cht|sc|tc|zh[-_ ]?(?:hans|hant|cn|tw)))+\b";
    DASHED_GROUP = r"(?i)(?:^|\s)-\s*(?:lolihouse|vcb-studio|vcb|tone-studio|tone|喵萌|桜都|动漫国)\b";
    TRAILING_GROUP = concat!(
        r"(?i)\s*[-–—@]\s*(?:[A-Z0-9]{2,10}|",
        r"[A-Z][a-z]*[A-Z][a-z]{0,10}(?:HD|Studio|Web|TV|Team|Group|Raw|Sub)s?|",
        r"(?:[A-Z][a-z]*){1,2}HD|",
        r"mn?hd|cmctv|mp4ba|frds|sonyhd|batweb|byndr|qhstudio)\s*$",
    );
    // 前面的字符要保留；`・` 之类不是单词字符，但 Python 也不允许数字紧跟其后。
    STANDALONE_NUMBER = r"(^|[^a-zA-Z0-9_\x{4e00}-\x{9fff}\x{3040}-\x{30ff}])\b\d{1,3}\b";
    GENERIC_QUERY = r"(?i)^(?:s\s*\d{1,2}|e\s*\d{1,3}|ep\s*\d{1,3}|\d{1,3}|\d{3,4}p|ma\s*10|ma10p)$";
    ROMAJI = r"[a-zA-Z']{2,}";
    // 第 1 组是 `[01]`，其后必须紧跟另一个方括号，但那一段不属于匹配。
    EPISODE_HINT = concat!(
        r"(?i)\bS\d{1,3}E\d{1,4}\b|\bS\d{1,3}\s*[-_. ]?\s*E\d{1,4}\b|\b\d{1,3}x\d{1,4}\b|",
        r"\bEP(?:ISODE)?\s*\.?\s*\d{1,4}\b|\bE\d{1,4}\b|第\s*\d{1,4}\s*[集話话]|",
        r"(\[\s*\d{1,4}\s*\])\[[^\]]+\]",
    );
}

pub(crate) static TMDB_TYPED: LazyLock<Regex> = LazyLock::new(|| {
    python_regex(r"(?i)\btmdb(?:id)?[\s:=._-]*(movie|tv|m|t)[\s:=._-]+(\d{1,10})\b")
});
pub(crate) static TMDB_UNTYPED: LazyLock<Regex> =
    LazyLock::new(|| python_regex(r"(?i)\btmdb(?:id)?[\s:=._-]+(\d{1,10})\b"));

const RELEASE_GROUPS: [&str; 8] = [
    "lolihouse",
    "vcb",
    "vcb-studio",
    "tone",
    "tone-studio",
    "喵萌",
    "桜都",
    "动漫国",
];
const PUNCTUATION: &str = "._-!！?？：:．,、'\"「」『』【】’‘“”";
const STOPWORDS: [&str; 8] = ["the", "a", "an", "of", "and", "or", "to", "in"];

fn is_space(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '\u{1c}'..='\u{1f}')
}

/// Python 的 `str.strip()`。
pub(crate) fn trim(text: &str) -> &str {
    text.trim_matches(is_space)
}

/// `re.sub(r"\s+", " ", text).strip()`
fn collapse(text: &str) -> String {
    trim(&SPACES.replace_all(text, " ")).to_string()
}

fn straight_quotes(text: &str) -> String {
    text.replace(['\u{2019}', '\u{2018}'], "'")
        .replace(['\u{201c}', '\u{201d}'], "\"")
}

fn blank_chars(text: &str, chars: &str) -> String {
    text.replace(|ch| chars.contains(ch), " ")
}

pub fn has_episode_hint(text: &str) -> bool {
    EPISODE_HINT.is_match(text)
}

fn blank_episode_hints(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    while let Some(found) = EPISODE_HINT.captures_at(text, cursor) {
        let Some(hint) = found.get(1).or_else(|| found.get(0)) else {
            break;
        };
        out.push_str(&text[cursor..hint.start()]);
        out.push(' ');
        cursor = hint.end();
    }
    out.push_str(&text[cursor..]);
    out
}

pub fn remove_tmdb_id_token(name: &str) -> String {
    let clean = LEADING_GROUP.replace_all(name, " ");
    let clean = TMDB_BRACKET.replace_all(&clean, " ");
    let clean = TMDB_TYPED.replace_all(&clean, " ");
    let clean = TMDB_UNTYPED.replace_all(&clean, " ");
    let clean = TMDB_MALFORMED.replace_all(&clean, " ${1}");
    let clean = EMPTY_BRACKETS.replace_all(&clean, " ");
    let clean = TRAILING_DASH.replace_all(&clean, " ");
    let clean = LEADING_DASH.replace_all(&clean, " ");
    let clean = SPACES.replace_all(&clean, " ");
    trim(clean.trim_matches(|ch| " -_[](){}".contains(ch))).to_string()
}

pub fn clean_folder_name(name: &str) -> String {
    let name = remove_tmdb_id_token(name);
    let name = YEAR.replace_all(&name, "");
    let name = SQUARE_RUN.replace_all(&name, "");
    let name = CURLY_RUN.replace_all(&name, "");
    let name = RESOLUTION.replace_all(&name, "");
    let name = blank_episode_hints(&name);
    let name = DISC.replace_all(&name, " ");
    let name = FOLDER_NOISE.replace_all(&name, "");
    collapse(&blank_chars(&name, PUNCTUATION)).to_lowercase()
}

pub fn generate_folder_identifier(folder_name: &str) -> String {
    let folder_name = remove_tmdb_id_token(folder_name);
    let clean = BRACKET_PAIR.replace_all(&folder_name, "");
    let clean = RESOLUTION_LOWER.replace_all(&clean, "");
    let clean = collapse(&blank_chars(&clean, "._-"));
    if clean.is_empty() {
        folder_name
    } else {
        clean
    }
}

pub fn extract_cjk(text: &str) -> String {
    text.chars()
        .filter(|ch| matches!(ch, '\u{4e00}'..='\u{9fff}' | '\u{3040}'..='\u{30ff}'))
        .collect()
}

pub fn extract_alpha(text: &str) -> String {
    let letters: String = straight_quotes(text)
        .chars()
        .filter(|ch| ch.is_ascii_alphabetic() || matches!(ch, '\'' | ' '))
        .collect();
    letters.trim().to_ascii_lowercase()
}

pub fn extract_romaji(text: &str) -> String {
    let text = straight_quotes(text);
    let words: Vec<String> = ROMAJI
        .find_iter(&text)
        .map(|word| word.as_str().to_ascii_lowercase())
        .collect();
    words.join(" ")
}

/// 两边都至少 `min` 个字符，且一方包含另一方。
fn overlaps(left: &str, right: &str, min: usize) -> bool {
    left.chars().count() >= min
        && right.chars().count() >= min
        && (left.contains(right) || right.contains(left))
}

pub fn title_matches(scraped: &str, folder: &str, code: &str) -> bool {
    let scraped_clean = clean_folder_name(scraped);
    let folder_clean = clean_folder_name(folder);
    if scraped_clean.is_empty() || folder_clean.is_empty() {
        return false;
    }
    let scraped_alpha = extract_alpha(scraped);
    let folder_alpha = extract_alpha(folder);
    scraped_clean == folder_clean
        || overlaps(&scraped_clean, &folder_clean, 4)
        || overlaps(&extract_cjk(scraped), &extract_cjk(folder), 2)
        || overlaps(&extract_romaji(scraped), &extract_romaji(folder), 3)
        || overlaps(&scraped_alpha, &folder_alpha, 4)
        || share_most_words(&scraped_alpha, &folder_alpha)
        || (!code.is_empty() && scraped.to_uppercase().contains(&code.to_uppercase()))
}

/// 较短一方至少两个实词，且 75% 以上重合。
fn share_most_words(left: &str, right: &str) -> bool {
    if left.len() < 4 || right.len() < 4 {
        return false;
    }
    let words = |text: &str| -> BTreeSet<String> {
        text.split(' ')
            .filter(|word| word.len() > 1 && !STOPWORDS.contains(word))
            .map(str::to_string)
            .collect()
    };
    let (left, right) = (words(left), words(right));
    let smaller = left.len().min(right.len());
    smaller >= 2 && left.intersection(&right).count() * 4 >= smaller * 3
}

pub fn is_specific_search_query(query: &str) -> bool {
    let clean = clean_folder_name(query);
    let letters = extract_alpha(&clean).replace(' ', "");
    letters.len() >= 4 || extract_cjk(&clean).chars().count() >= 2
}

pub fn strip_search_noise(value: &str) -> String {
    let clean = LEADING_GROUP.replace_all(value, "");
    let clean = straight_quotes(&remove_tmdb_id_token(&clean));
    let clean = LANGUAGE_COMBO.replace_all(&clean, " ");
    let clean = blank_episode_hints(&clean);
    let clean = DISC.replace_all(&clean, " ");
    let clean = RESOLUTION.replace_all(&clean, " ");
    let clean = MEDIA_NOISE.replace_all(&clean, " ");
    let clean = DASHED_GROUP.replace_all(&clean, " ");
    let clean = blank_chars(&blank_chars(&clean, PUNCTUATION), "[]{}()");
    let clean = MEDIA_NOISE.replace_all(&clean, " ");
    let clean = TRAILING_GROUP.replace_all(&clean, " ");
    let clean = STANDALONE_NUMBER.replace_all(&clean, |found: &Captures<'_>| {
        format!("{} ", found.get(1).map_or("", |before| before.as_str()))
    });
    let words: Vec<&str> = clean
        .split(is_space)
        .filter(|word| !word.is_empty())
        .filter(|word| !RELEASE_GROUPS.contains(&word.to_lowercase().as_str()))
        .collect();
    words.join(" ")
}

pub fn is_useful_search_query(query: &str) -> bool {
    let clean = collapse(query);
    if clean.is_empty() || GENERIC_QUERY.is_match(&clean) {
        return false;
    }
    let cjk = extract_cjk(&clean).chars().count();
    if cjk > 0 {
        return cjk >= 2;
    }
    extract_alpha(&clean).replace(' ', "").len() >= 3
}

/// 清洗后的搜索词，最可靠的排在前面，忽略大小写去重。
pub fn build_search_queries(
    raw_title: &str,
    fallbacks: &[&str],
    aliases: &[String],
) -> Vec<String> {
    let mut variants = Vec::new();
    let names = [raw_title].into_iter().chain(fallbacks.iter().copied());
    for name in names.chain(aliases.iter().map(String::as_str)) {
        let base = remove_tmdb_id_token(name);
        if base.is_empty() {
            continue;
        }
        variants.push(strip_search_noise(&base));
        variants.push(strip_search_noise(&generate_folder_identifier(&base)));
        variants.push(strip_search_noise(&clean_folder_name(&base)));
    }
    let mut seen = BTreeSet::new();
    variants
        .into_iter()
        .filter(|query| !query.is_empty() && seen.insert(query.to_lowercase()))
        .filter(|query| is_useful_search_query(query))
        .collect()
}

pub fn clean_search_title(raw_title: &str, fallbacks: &[&str]) -> String {
    build_search_queries(raw_title, fallbacks, &[])
        .into_iter()
        .next()
        .unwrap_or_default()
}
