//! Folder-name cleaning and script extraction (Python: `title_match.py`).

use std::ops::Range;

use crate::ids::remove_tmdb_id_token;
use crate::py::{parse_int, strip};
use crate::py_regex;

py_regex! {
    EPISODE_HINT = concat!(
        r"(?i)(?:\bS\d{1,3}E\d{1,4}\b|\bS\d{1,3}\s*[-_. ]?\s*E\d{1,4}\b|\b\d{1,3}x\d{1,4}\b|",
        r"\bEP(?:ISODE)?\s*\.?\s*\d{1,4}\b|\bE\d{1,4}\b|第\s*\d{1,4}\s*[集話话]|",
        r"(?:\[\s*\d{1,4}\s*\]){2,}|\[\s*\d{1,4}\s*\](?P<ahead>\[[^\]]+\]))",
    );
    NUMBERED_BRACKETS = r"(?:\[\s*\d{1,4}\s*\]){2,}";
    DISC_HINT = r"(?i)\b(?:CD|DVD|Disc|Disk|Part|Pt)\s*0?\d{1,3}\b";
    FOUR_DIGITS = r"\(?(?P<digits>\d{4})\)?";
    SQUARE_BRACKETS = r"\[.*?\]";
    CURLY_BRACKETS = r"\{.*?\}";
    RESOLUTION = r"(?i)\d{3,4}p";
    ENCODING = concat!(
        r"(?i)\b(bluray|bdrip|webrip|web-dl|brrip|dvdrip|hdtv|hdcam|",
        r"x264|x265|hevc|h264|avc|av1)\b",
    );
    PUNCTUATION = concat!(
        r#"[._\-!！?？：:．,、'""#,
        r"\u{300c}\u{300d}\u{300e}\u{300f}\u{3010}\u{3011}\u{2019}\u{2018}\u{201c}\u{201d}]",
    );
    SPACES = r"\s+";
    BRACKETED = r"[\(\[\{][^\)\]\}]*[\)\]\}]";
    RESOLUTION_LOWER = r"\d{3,4}p";
    WORD_SEPARATORS = r"[._\-]";
    RANGE_SEPARATOR = r"^\s*[-–—~]\s*$";
}

pub(crate) fn straighten_quotes(text: &str) -> String {
    text.replace(['\u{2019}', '\u{2018}'], "'")
        .replace(['\u{201c}', '\u{201d}'], "\"")
}

/// A four-digit run that belongs to the title, not a release year.
struct TitleNumber<'a> {
    digits: &'a str,
    span: Range<usize>,
    /// `false` when it could equally be a release year in front of the title (`2019 Up`).
    certain: bool,
}

/// Finds title numbers in a name whose TMDB marker is already removed.
///
/// `1917 (2019)`, `Blade Runner 2049` and `2001 A Space Odyssey` keep theirs: a year-like
/// number is part of the title when a release year follows it, when it lies too far ahead
/// to be a release year, or (uncertain) when it opens the name.
fn title_numbers(name: &str) -> Vec<TitleNumber<'_>> {
    let runs: Vec<_> = FOUR_DIGITS
        .find_all(name)
        .into_iter()
        .filter_map(|span| {
            let digits = name[span.clone()].trim_matches(['(', ')']);
            let bare = digits.len() == span.len();
            let before = name[..span.start].chars().next_back();
            let after = name[span.end..].chars().next();
            let joined = |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric());
            if joined(before) || joined(after) {
                return None;
            }
            let bracketed = !bare || before.is_some_and(|c| "[{【（(".contains(c));
            Some((span, digits, parse_int(digits)?, bracketed))
        })
        .collect();

    let mut found = Vec::new();
    for (index, (span, digits, value, bracketed)) in runs.iter().enumerate() {
        if *bracketed {
            continue;
        }
        let released_later = runs[index + 1..].iter().any(|(next, _, year, _)| {
            (1888..=2030).contains(year) && !RANGE_SEPARATOR.is_match(&name[span.end..next.start])
        });
        let opens = !name[..span.start].chars().any(char::is_alphanumeric);
        let year_like = (1888..=2099).contains(value);
        let certain = (2031..=2099).contains(value) || (released_later && (year_like || opens));
        if certain || (opens && year_like) {
            found.push(TitleNumber {
                digits,
                span: span.clone(),
                certain,
            });
        }
    }
    found
}

/// The number itself when `name` is a purely numeric title such as `1917 (2019)`.
pub(crate) fn numeric_title(name: &str) -> Option<String> {
    let base = remove_tmdb_id_token(name);
    let numbers = title_numbers(&base);
    let [number] = numbers.as_slice() else {
        return None;
    };
    (number.certain && clean_folder_name(name) == number.digits).then(|| number.digits.to_owned())
}

/// Reduces a folder or title to lower-case words for comparison and search.
///
/// Four-digit runs are dropped as years unless they belong to the title.
#[must_use]
pub fn clean_folder_name(name: &str) -> String {
    let name = without_markers(name);
    if title_numbers(&name).is_empty() {
        return clean_words(&FOUR_DIGITS.sub(&name, ""));
    }
    // Resolutions go first here; otherwise `1080p` would leave its `p` next to the title.
    let name = RESOLUTION.sub(&name, "");
    let numbers = title_numbers(&name);
    clean_words(&FOUR_DIGITS.sub_with(&name, |span| {
        if numbers.iter().any(|number| number.span == span) {
            name[span].to_owned()
        } else {
            String::new()
        }
    }))
}

/// [`clean_folder_name`] with every four-digit run dropped, title number or not.
pub(crate) fn clean_folder_name_without_numbers(name: &str) -> String {
    clean_words(&FOUR_DIGITS.sub(&without_markers(name), ""))
}

/// Drops TMDB markers, and `[01][02]` before its first half passes for a release group.
fn without_markers(name: &str) -> String {
    remove_tmdb_id_token(&NUMBERED_BRACKETS.sub(name, " "))
}

fn clean_words(name: &str) -> String {
    let mut name = SQUARE_BRACKETS.sub(name, "");
    name = CURLY_BRACKETS.sub(&name, "");
    name = RESOLUTION.sub(&name, "");
    name = EPISODE_HINT.sub(&name, " ");
    name = DISC_HINT.sub(&name, " ");
    name = ENCODING.sub(&name, "");
    name = straighten_quotes(&name);
    name = PUNCTUATION.sub(&name, " ");
    strip(&SPACES.sub(&name, " ")).to_lowercase()
}

/// A display identifier for a folder: brackets and resolutions removed, case kept.
#[must_use]
pub fn generate_folder_identifier(folder_name: &str) -> String {
    let folder_name = remove_tmdb_id_token(folder_name);
    let clean = BRACKETED.sub(&folder_name, "");
    let clean = RESOLUTION_LOWER.sub(&clean, "");
    let clean = WORD_SEPARATORS.sub(&clean, " ");
    let clean = SPACES.sub(&clean, " ");
    let clean = strip(&clean);
    if clean.is_empty() {
        strip(&folder_name).to_owned()
    } else {
        clean.to_owned()
    }
}

/// Kana and CJK unified ideographs only.
#[must_use]
pub fn extract_cjk(text: &str) -> String {
    text.chars()
        .filter(|c| matches!(c, '\u{4e00}'..='\u{9fff}' | '\u{3040}'..='\u{30ff}'))
        .collect()
}

/// ASCII letters, apostrophes and spaces, lower-cased.
#[must_use]
pub fn extract_alpha(text: &str) -> String {
    let kept: String = text
        .replace(['\u{2019}', '\u{2018}'], "'")
        .chars()
        .filter(|c| c.is_ascii_alphabetic() || matches!(c, '\'' | ' '))
        .collect();
    kept.trim_matches(' ').to_ascii_lowercase()
}

/// ASCII words of two or more letters, lower-cased and space-separated.
#[must_use]
pub fn extract_romaji(text: &str) -> String {
    let text = text.replace(['\u{2019}', '\u{2018}'], "'");
    text.split(|c: char| !(c.is_ascii_alphabetic() || c == '\''))
        .filter(|word| word.len() >= 2)
        .map(str::to_ascii_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}
