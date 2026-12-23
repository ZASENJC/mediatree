//! TMDB, IMDB and release codes embedded in names (Python: `title_match.py`).

use crate::anime::{is_technical_tag, strip_known_extension};
use crate::dashed::dashed_episode;
use crate::py::{is_space, parse_int, strip};
use crate::py_regex;

py_regex! {
    TMDB_TYPED = r"(?i)\btmdb(?:id)?[\s:=._-]*(?P<kind>movie|tv|m|t)[\s:=._-]+(?P<id>\d{1,10})\b";
    TMDB_ID = r"(?i)\btmdb(?:id)?[\s:=._-]+(?P<id>\d{1,10})\b";
    TMDB_BRACKET = concat!(
        r"(?i)[\[\(\{]\s*[^\]\)\}]*\btmdb(?:id)?[\s:=._-]+(?:movie|tv|m|t)?[\s:=._-]*",
        r"\d{1,10}\b[^\]\)\}]*[\]\)\}]",
    );
    // A marker without its id, `tmdbid=`. A bare `tmdb` may be a word of the title.
    TMDB_MALFORMED = concat!(
        r"(?i)\btmdb(?:id|[:=._-])[\s:=._-]*(?:movie|tv|m|t)?[\s:=._-]*",
        r"(?P<ahead>(?m:$)|[\s\]\)\}\-_])",
    );
    IMDB_ID = concat!(
        r"(?i)(?:\[|\(|\b)(?:imdb)?(?:id)?[\s:=._-]*(?P<id>tt\d{7,10})",
        r"(?:\]|\)|\b|(?m:$))",
    );
    LEADING_BRACKET_GROUP = r"^\[[A-Za-z0-9\-_. ]{2,30}\]\s*";
    EMPTY_BRACKETS = r"[\[\(\{]\s*[\]\)\}]";
    TRAILING_DASH = r"\s*[-_]\s*(?m:$)";
    LEADING_DASH = r"^\s*[-_]\s*";
    LEADING_YEAR = r"^[\s\-_]*\(\d{4}\)";
    SPACES = r"\s+";

    CODE = r"(?i)(?P<maker>[A-Z]+\d*)-?(?P<number>\d{2,6})";
    CODE_UNDERSCORE = r"(?i)(?P<maker>[A-Z]+\d*)_(?P<number>\d{2,6})";
    DASHED_ENCODER = r"(?i)(?P<behind>^|[^A-Z0-9])[HX][-_]26[45](?P<ahead>\z|[^A-Z0-9])";
    WORD = r"[A-Za-z0-9]+";
    JAV_CODE = concat!(
        r"(?i)(?P<behind>^|[^A-Z0-9])(?P<maker>[A-Z]{2,}\d*)[-_](?P<number>\d{2,6})",
        r"(?P<ahead>\z|[^A-Z0-9])",
    );
    JAV_COMPACT_CODE = concat!(
        r"(?i)(?P<behind>^|[^A-Z0-9])(?P<maker>[A-Z]{2,})(?P<number>\d{3,6})",
        r"(?P<ahead>\z|[^A-Z0-9])",
    );
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaType {
    Movie,
    Tv,
}

impl MediaType {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Movie => "movie",
            Self::Tv => "tv",
        }
    }

    fn from_marker(marker: &str) -> Option<Self> {
        match marker.to_lowercase().as_str() {
            "movie" | "m" => Some(Self::Movie),
            "tv" | "t" => Some(Self::Tv),
            _ => None,
        }
    }
}

/// A TMDB id marker such as `[tmdbid=tv:1399]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TmdbIdToken {
    pub id: i64,
    pub media_type: Option<MediaType>,
    /// The matched text.
    pub raw: String,
    /// Which candidate name it came from.
    pub source_name: String,
    /// Whether the marker names its media type.
    pub explicit: bool,
}

/// The first TMDB marker in `name`; `source_name` defaults to `name`.
#[must_use]
pub fn extract_tmdb_token(name: &str, source_name: &str) -> Option<TmdbIdToken> {
    let typed = TMDB_TYPED.find_all(name);
    let plain: Vec<_> = TMDB_ID
        .find_all(name)
        .into_iter()
        .filter(|span| !typed.iter().any(|other| other.contains(&span.start)))
        .collect();
    if typed.len() + plain.len() > 1 {
        tracing::warn!("Multiple TMDB ID tokens found in '{name}', using the first");
    }
    let explicit = match (typed.first(), plain.first()) {
        (Some(typed), Some(plain)) => typed.start <= plain.start,
        (typed, _) => typed.is_some(),
    };
    let (span, kind, id) = if explicit {
        let (span, [kind, id]) = TMDB_TYPED.groups(name, ["kind", "id"])?;
        (span, kind, id)
    } else {
        // Searching from the span keeps an id inside a typed marker from matching first.
        let span = plain.into_iter().next()?;
        let (_, [id]) = TMDB_ID.groups(&name[span.clone()], ["id"])?;
        (span, "", id)
    };
    Some(TmdbIdToken {
        id: parse_int(id)?,
        media_type: MediaType::from_marker(kind),
        raw: name[span].to_owned(),
        source_name: if source_name.is_empty() {
            name
        } else {
            source_name
        }
        .to_owned(),
        explicit,
    })
}

/// The first marker among candidate names ordered folder, parent, file name, title, code, search.
#[must_use]
pub fn first_tmdb_token<S: AsRef<str>>(candidate_names: &[S]) -> Option<TmdbIdToken> {
    const LABELS: [&str; 6] = ["folder", "parent", "filename", "title", "code", "search"];
    candidate_names
        .iter()
        .enumerate()
        .find_map(|(index, name)| {
            let label = LABELS.get(index).unwrap_or(&"candidate");
            extract_tmdb_token(name.as_ref(), label)
        })
}

/// The `tt1234567` id in `name`, lower-cased.
#[must_use]
pub fn extract_imdb_id(name: &str) -> Option<String> {
    let (_, [id]) = IMDB_ID.groups(name, ["id"])?;
    Some(id.to_lowercase())
}

/// Removes TMDB markers, one leading release group and brackets without a partner.
#[must_use]
pub fn remove_tmdb_id_token(name: &str) -> String {
    let mut clean = name.to_owned();
    for pattern in [
        &LEADING_BRACKET_GROUP,
        &TMDB_BRACKET,
        &TMDB_TYPED,
        &TMDB_ID,
        &TMDB_MALFORMED,
        &EMPTY_BRACKETS,
        &TRAILING_DASH,
        &LEADING_DASH,
    ] {
        clean = pattern.sub(&clean, " ");
    }
    // An opening bracket at the start goes, because what it holds may be the whole title.
    let clean = if LEADING_YEAR.is_match(&clean) {
        &clean
    } else {
        clean.trim_start_matches(|c: char| is_space(c) || "-_[](){}".contains(c))
    };
    let clean = SPACES.sub(&without_unpaired_brackets(clean), " ");
    clean.trim_matches([' ', '-', '_']).to_owned()
}

fn without_unpaired_brackets(text: &str) -> String {
    let mut open: Vec<(usize, char)> = Vec::new();
    let mut unpaired = Vec::new();
    for (at, c) in text.char_indices() {
        let opening = match c {
            '[' | '(' | '{' => {
                open.push((at, c));
                continue;
            }
            ']' => '[',
            ')' => '(',
            '}' => '{',
            _ => continue,
        };
        match open.iter().rposition(|&(_, other)| other == opening) {
            // Whatever was opened in between has not been closed.
            Some(index) => unpaired.extend(open.drain(index..).skip(1).map(|(at, _)| at)),
            None => unpaired.push(at),
        }
    }
    unpaired.extend(open.into_iter().map(|(at, _)| at));
    let replace = |(at, c)| if unpaired.contains(&at) { ' ' } else { c };
    text.char_indices().map(replace).collect()
}

fn format_code([maker, number]: [&str; 2]) -> String {
    format!("{}-{number}", maker.to_uppercase())
}

const RESOLUTIONS: [&str; 10] = [
    "240", "360", "480", "540", "576", "720", "1080", "1440", "2160", "4320",
];

const CODE_PARTS: [&str; 2] = ["maker", "number"];

pub(crate) fn extract_code_raw(name: &str) -> Option<String> {
    let name = without_encoders(name);
    CODE.groups(&name, CODE_PARTS)
        .or_else(|| CODE_UNDERSCORE.groups(&name, CODE_PARTS))
        .map(|(_, parts)| format_code(parts))
}

/// Blanks encoder and resolution names, which look like codes: `x264`, `10bit`, `1080p`.
///
/// Only names with a digit count, and only real resolutions: `CR-123` and `SSNI-456p` may be
/// codes.
fn without_encoders(name: &str) -> String {
    let name = DASHED_ENCODER.sub(name, " ");
    WORD.sub_with(&name, |span| {
        let word = &name[span];
        let is_encoder = match word.strip_suffix(['p', 'P']) {
            Some(lines) if parse_int(lines).is_some() => RESOLUTIONS.contains(&lines),
            _ => word.contains(|c: char| c.is_ascii_digit()) && is_technical_tag(word),
        };
        if is_encoder {
            " ".to_owned()
        } else {
            word.to_owned()
        }
    })
}

pub(crate) fn extract_explicit_jav_code(name: &str) -> Option<String> {
    let separated = JAV_CODE.groups(name, CODE_PARTS).filter(|(span, _)| {
        // A code after whitespace is not trusted; a compact one elsewhere still is.
        !name[..span.start].chars().next_back().is_some_and(is_space)
    });
    separated
        .or_else(|| JAV_COMPACT_CODE.groups(name, CODE_PARTS))
        .map(|(_, parts)| format_code(parts))
}

/// Keeps the last `@`-separated part that contains a code (`site.com@ABP-123`).
pub(crate) fn clean_jav_title(name: &str) -> &str {
    if !name.contains('@') {
        return name;
    }
    name.rsplit('@')
        .map(strip)
        .find(|part| !part.is_empty() && extract_code_raw(part).is_some())
        .unwrap_or(name)
}

/// The first code-like run in `name` that is not an encoder or resolution name.
#[must_use]
pub fn extract_code(name: &str, clean_jav_prefix: bool) -> Option<String> {
    // The checksum after an episode looks like a code: `[F02B9CEE]`.
    let stem = strip_known_extension(name);
    let name = dashed_episode(stem).map_or(name, |episode| &stem[..episode.title.end]);
    let cleaned = if clean_jav_prefix {
        clean_jav_title(name)
    } else {
        name
    };
    extract_code_raw(cleaned)
        .or_else(|| (cleaned != name).then(|| extract_code_raw(name)).flatten())
}

/// A code delimited on both sides, as required before querying Javdatabase.
#[must_use]
pub fn extract_jav_code(name: &str) -> Option<String> {
    name.rsplit('@').find_map(|part| {
        let part = if name.contains('@') {
            strip(part)
        } else {
            part
        };
        extract_explicit_jav_code(part)
    })
}
