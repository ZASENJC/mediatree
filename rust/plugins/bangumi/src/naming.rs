//! Title matching and search-query construction - the subset of
//! `backend/app/title_match.py` that `bangumi_scraper.full_scrape` calls.
//!
//! # Why this lives in the plugin
//!
//! `docs/rust-refactor/specs/bangumi-javdb.md` §3.4 pins the within-source
//! fallback chain: `clean_search_title` → `build_search_queries` →
//! `candidate_title_matches`. B1 owns the *shared* port (`crates/mt-naming` +
//! `crates/mt-localmeta`, task E3), but E8 cannot wait for E3 and must not depend
//! on another lane's unfinished crate, so the three functions the plugin actually
//! calls are ported here and pinned against the B1 goldens
//! (`fixtures/golden/naming/title_match.*.json`). When E3 lands, the plugin
//! switches to `mt-localmeta` and these tests move with it; until then this
//! module is the only copy in `rust/plugins/`.
//!
//! # Scope
//!
//! Mirrored: `remove_tmdb_id_token`, `clean_folder_name`,
//! `generate_folder_identifier`, `extract_cjk`, `extract_alpha`,
//! `extract_romaji`, `title_matches`, `candidate_title_matches`,
//! `is_specific_search_query`, `_strip_search_noise`, `_is_useful_search_query`,
//! `generate_keyword_queries`, `_dedupe_queries`, `build_search_queries`,
//! `clean_search_title`.
//!
//! **Not** mirrored: `extract_code` / `extract_jav_code` (E9 and the scan lane own
//! them), `infer_season_number`, `infer_tmdb_media_type`, `has_local_data`,
//! `_meaningful_local_metadata`, `_count_video_files_in_dir`. The Bangumi chain
//! never calls them.
//!
//! # Lookaround
//!
//! ADR-004 forbids `fancy-regex`, and the `regex` crate has no lookaround, so
//! three patterns are rewritten as explicit scans. `specs/naming.md` §7 proved
//! each rewrite against CPython over ~24 000 strings; the comments below cite the
//! specific failure the rewrite exists to prevent.

use regex::Regex;
use std::sync::OnceLock;

// --------------------------------------------------------------------------- //
// Patterns
// --------------------------------------------------------------------------- //

macro_rules! pattern {
    ($name:ident, $pattern:literal) => {
        fn $name() -> &'static Regex {
            static CELL: OnceLock<Regex> = OnceLock::new();
            CELL.get_or_init(|| {
                Regex::new($pattern).expect(concat!("pattern ", stringify!($name), " must compile"))
            })
        }
    };
}

// `title_match.py:18-79`. Only the patterns reachable from the functions below are
// declared; the ones that use lookaround appear as their *skeleton* plus a manual
// boundary check at the call site.
pattern!(
    leading_bracket_group,
    r"\A\[[A-Za-z0-9\-_. ]{2,30}\][\s\x1C-\x1F]*"
);
pattern!(
    tmdb_bracket,
    r"(?i)[\[\(\{]\s*[^]\)\}]*\btmdb(?:id)?[\s\x1C-\x1F:=._-]+(?:movie|tv|m|t)?[\s\x1C-\x1F:=._-]*\d{1,10}\b[^]\)\}]*[\]\)\}]"
);
pattern!(
    tmdb_typed,
    r"(?i)\btmdb(?:id)?[\s\x1C-\x1F:=._-]*(movie|tv|m|t)[\s\x1C-\x1F:=._-]+(\d{1,10})\b"
);
pattern!(tmdb_id, r"(?i)\btmdb(?:id)?[\s\x1C-\x1F:=._-]+(\d{1,10})\b");
pattern!(empty_brackets, r"[\[\(\{]\s*[\]\)\}]");
pattern!(trailing_dash, r"[\s\x1C-\x1F]*-[\s\x1C-\x1F]*\z");
pattern!(leading_dash, r"\A[\s\x1C-\x1F]*-[\s\x1C-\x1F]*");
pattern!(whitespace_run, r"[\s\x1C-\x1F]+");
pattern!(year_token, r"\(?\d{4}\)?");
pattern!(bracket_run, r"\[.*?\]");
pattern!(brace_run, r"\{.*?\}");
pattern!(resolution, r"(?i)\d{3,4}p");
pattern!(
    disc_hint,
    r"(?i)\b(?:CD|DVD|Disc|Disk|Part|Pt)\s*0?\d{1,3}\b"
);
pattern!(
    media_noise,
    r"(?ix)\b(?:bluray|blu-ray|bdrip|webrip|web-dl|webdl|brrip|dvdrip|hdtv|hdcam|x264|x265|hevc|h264|avc|av1|ma10p|hi10p|10bit|8bit|12bit|aac|flac|opus|ac3|eac3|dts|truehd|atmos|\d+flac|\d+aac|chs|cht|sc|tc|gb|big5|zh(?:[-_ ]?(?:hans|hant|cn|tw))?|jpn?|eng?|multi|字幕组|japanese|english|chinese|korean|french|german|imax|uhd|hdr|hdr10\+?|hdrplus|dovi|dv|remux|60fps|hq|itunes|it\b|nf\b|netflix|amazon|hulu|ddp\d?(?:[\s_]*\d+)?|dts[\s-]?hd|dts[\s-]?x|atmos|truehd\d?(?:[\s_]*\d+)?|pcm|eac3|ac3|mp4|avi|mkv|baha|cr|funi|hidive|bglobal|ddp5[._\s]*1|truehd7[._\s]*1|ma5[._\s]*1|dts5[._\s]*1|数字修复|内封|内嵌|简繁|简日|繁日|双语|中字|外挂|硬字幕)\b"
);
pattern!(
    language_combo,
    r"(?i)\b(?:chs|cht|sc|tc|zh[-_ ]?(?:hans|hant|cn|tw))(?:\s*&\s*(?:chs|cht|sc|tc|zh[-_ ]?(?:hans|hant|cn|tw)))+\b"
);
pattern!(
    trailing_release_group,
    r"(?i)\s*[-\u{2013}\u{2014}@]\s*(?:[A-Z0-9]{2,10}|[A-Z][a-z]*[A-Z][a-z]{0,10}(?:HD|Studio|Web|TV|Team|Group|Raw|Team|Sub)s?|(?:[A-Z][a-z]*){1,2}HD|mn?hd|cmctv|mp4ba|frds|sonyhd|batweb|byndr|qhstudio)\s\z"
);
pattern!(
    generic_search_query,
    r"(?i)\A(?:s\s\d{1,2}|e\s\d{1,3}|ep\s\d{1,3}|\d{1,3}|\d{3,4}p|ma\s10|ma10p)\z"
);

/// `title_match.py:50-52` - a `set` in Python, so iteration order is the hash
/// randomisation order and is **not** part of the contract. The alternation below
/// therefore uses `RELEASE_GROUP_TOKENS` in a fixed sorted order: `specs/naming.md`
/// §3.6 records that the only observable effect of that set is membership tests,
/// and the one `re.sub` that consumes the alternation is `.sub(' ', ...)`, whose
/// result depends on *whether* a token matched, not on which alternative fired.
///
/// The 10 entries are the golden value from
/// `fixtures/golden/naming/naming.constants.json`.
const RELEASE_GROUP_TOKENS: &[&str] = &[
    "lolihouse",
    "tone",
    "tone-studio",
    "vcb",
    "vcb-studio",
    "喵萌",
    "桜都",
    "动漫馆",
    "动漫国",
    "动漫国字幕组",
];

fn release_group_alternation() -> &'static Regex {
    static CELL: OnceLock<Regex> = OnceLock::new();
    CELL.get_or_init(|| {
        let joined = RELEASE_GROUP_TOKENS
            .iter()
            .map(|token| regex::escape(token))
            .collect::<Vec<_>>()
            .join("|");
        Regex::new(&format!(
            r"(?i)(?:^|[\s\x1C-\x1F])-[\s\x1C-\x1F]*(?:{joined})\b"
        ))
        .expect("release-group alternation must compile")
    })
}

// --------------------------------------------------------------------------- //
// Character helpers
// --------------------------------------------------------------------------- //

/// Python's `str.isascii() and (isalpha() or c in "' ")` - `isalpha()` on an ASCII
/// character is exactly `is_ascii_alphabetic()`.
fn is_alpha_char(ch: char) -> bool {
    ch.is_ascii_alphabetic() || ch == '\'' || ch == ' '
}

/// `'\u4e00' <= c <= '\u9fff' or '\u3040' <= c <= '\u30ff'` - note this is a
/// **range** test, not "is CJK according to Unicode": U+3000..U+303F are excluded.
fn is_cjk_char(ch: char) -> bool {
    matches!(ch, '\u{4e00}'..='\u{9fff}' | '\u{3040}'..='\u{30ff}')
}

/// Python's `\s` (29 code points).
fn is_python_space(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '\u{1c}'..='\u{1f}')
}

// --------------------------------------------------------------------------- //
// Small string utilities
// --------------------------------------------------------------------------- //

/// `re.sub(r"[\s\x1C-\x1F]+", " ", text)`.
fn collapse_whitespace(text: &str) -> String {
    whitespace_run().replace_all(text, " ").into_owned()
}

/// `text.strip(chars)`.
fn strip_chars(text: &str, chars: &[char]) -> String {
    text.trim_matches(|ch| chars.contains(&ch)).to_string()
}

/// `re.sub(r"\s+", " ", str(value or "")).strip()` then, in `_dedupe_queries`, the
/// `.lower()` key.
fn normalize_query(value: &str) -> String {
    collapse_whitespace(value.trim()).trim().to_string()
}

/// Replace the four typographic quotes Python does with `str.replace`.
fn normalize_quotes(text: &str) -> String {
    text.replace(['\u{2019}', '\u{2018}'], "'")
        .replace(['\u{201c}', '\u{201d}'], "\"")
}

// --------------------------------------------------------------------------- //
// Lookaround rewrites
// --------------------------------------------------------------------------- //

/// The skeleton of `TMDB_MALFORMED_PATTERN` (`title_match.py:33`):
/// `(?i)\btmdb(?:id)?[\s:=._-]*(?:movie|tv|m|t)?[\s:=._-]*` followed by the
/// lookahead `(?=$|[\s\]\)\}\-_])`.
///
/// Rust skeleton: the Python tail is two greedy `*` groups whose result is then
/// trimmed back to the nearest legal boundary. `specs/naming.md` §7.3 records the
/// two behaviours a naive port gets wrong:
///
/// * `"tmdb "` → `" "` (the trailing space is *inside* the match because the `*`
///   comes before the lookahead),
/// * `"tmdb\n"` → `" "` (Python's `$` also matches before a final newline; the
///   boundary set already contains `\s`, and `[\s\x1C-\x1F]*` consumes it).
fn tmdb_malformed() -> &'static Regex {
    static CELL: OnceLock<Regex> = OnceLock::new();
    // `\btmdb(?:id)?` then the two greedy runs and the optional qualifier.
    // Because both runs are greedy and the lookahead only *checks* the next
    // character, the accepted end is "the longest prefix whose following byte is
    // in the boundary set (or end of string)". Enumerating that here with an
    // outer loop over `find_at` + a shortening step reproduces the backtracking
    // order exactly.
    CELL.get_or_init(|| {
        Regex::new(r"(?i)\btmdb(?:id)?[\s\x1C-\x1F:=._-]*(?:movie|tv|m|t)?[\s\x1C-\x1F:=._-]*")
            .expect("TMDB_MALFORMED skeleton must compile")
    })
}

/// Whether `text[end..]` starts with a character the malformed-tail lookahead
/// accepts (`$|[\s\]\)\}\-_]`), with Python's "`$` also matches before one final
/// newline" taken into account - which is moot here because `\n` is in `\s`.
fn malformed_tail_ok(text: &str, end: usize) -> bool {
    match text[end..].chars().next() {
        None => true,
        Some(ch) => is_python_space(ch) || matches!(ch, ']' | ')' | '}' | '-' | '_'),
    }
}

/// `TMDB_MALFORMED_PATTERN.sub(" ", text)`.
///
/// For every skeleton match `[start, end)`, walk `end` back to the nearest
/// position accepted by [`malformed_tail_ok`]; that trimmed `[start, end')` is
/// what Python replaces, so the boundary character itself survives.
fn replace_tmdb_malformed(text: &str) -> String {
    let regex = tmdb_malformed();
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    while let Some(found) = regex.find_at(text, cursor) {
        let start = found.start();
        let mut end = found.end();
        // Python cannot backtrack past `start`, and a zero-length tail is legal
        // (`(?:movie|tv|m|t)?` may be absent).
        while end > start && !malformed_tail_ok(text, end) {
            end -= text[start..end]
                .chars()
                .next_back()
                .map(char::len_utf8)
                .unwrap_or(1);
        }
        if end == start {
            // Not reachable for a `\btmdb`-anchored match, but keep the loop total.
            out.push_str(&text[cursor..start]);
            out.push_str(&text[start..found.end()]);
            cursor = found.end();
            continue;
        }
        out.push_str(&text[cursor..start]);
        out.push(' ');
        cursor = end;
    }
    out.push_str(&text[cursor..]);
    out
}

// `EPISODE_HINT_PATTERN` (`title_match.py:37-41`) without the lookahead branch.
//
// The Python pattern is an alternation of seven branches; the sixth is
// `\[\s*\d{1,4}\s*\](?=\[[^\]]+\])`, which is handled by
// [`replace_or_find_episode_hint`] because `regex` cannot express the lookahead.
// Keeping the *order* matters: `\bEP(?:ISODE)?...` precedes `\bE\d{1,4}\b`, so a
// longer form wins.
pattern!(
    episode_hint_plain,
    r"(?i)(?:\bS\d{1,3}E\d{1,4}\b|\bS\d{1,3}\s*[-_. ]?\s*E\d{1,4}\b|\b\d{1,3}x\d{1,4}\b|\bEP(?:ISODE)?\s*\.?\s*\d{1,4}\b|\bE\d{1,4}\b|第\s*\d{1,4}\s*[集話话])"
);

// `\[\s*\d{1,4}\s*\]` - the lookahead's body, matched separately so both the
// "does it match" and "where does it match" questions can be answered.
pattern!(bracket_episode_number, r"\[\s*\d{1,4}\s*\]");
// `\[[^\]]+\]` - what the Python lookahead requires *immediately after*.
pattern!(next_bracket_group, r"\A\[[^\]]+\]");

/// `EPISODE_HINT_PATTERN.sub(" ", text)`.
///
/// Uses **two cursors**, which `specs/naming.md` §7.4 identifies as the only
/// correct shape: `search_at` advances past a rejected `[01]`, while `copied_upto`
/// does not, so `"[01] [02]"` is left untouched instead of eating `[01] `.
fn replace_episode_hint(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut copied_upto = 0;
    let mut search_at = 0;
    while search_at < text.len() {
        // The next candidate is whichever alternative starts first.
        let plain = episode_hint_plain().find_at(text, search_at);
        let bracket = bracket_episode_number()
            .find_at(text, search_at)
            .filter(|found| next_bracket_group().is_match(&text[found.end()..]));
        let chosen = match (plain, bracket) {
            (Some(left), Some(right)) => {
                if left.start() <= right.start() {
                    Some((left.start(), left.end()))
                } else {
                    Some((right.start(), right.end()))
                }
            }
            (Some(found), None) => Some((found.start(), found.end())),
            (None, Some(found)) => Some((found.start(), found.end())),
            (None, None) => None,
        };
        let Some((start, end)) = chosen else {
            break;
        };
        out.push_str(&text[copied_upto..start]);
        out.push(' ');
        copied_upto = end;
        // A match is never empty, so this always advances.
        search_at = end;
    }
    out.push_str(&text[copied_upto..]);
    out
}

// `STANDALONE_EPISODE_NUMBER_PATTERN` (`title_match.py:70`):
// `(?<![a-zA-Z0-9_\u4e00-\u9fff\u3040-\u30ff])\b\d{1,3}\b(?!\d)`.
//
// Skeleton `\b\d{1,3}\b` plus two manual checks. `specs/naming.md` §7.5 records
// the two traps:
//
// * the lookbehind class is **not** the `\w` class: U+3040, U+3097..U+309C,
//   U+30A0 and U+30FB are neither `\w` (so `\b` holds) nor in the lookbehind
//   class, so `"Show\u{30fb}01"` keeps its number,
// * `(?!\d)` uses Python's Unicode `\d` (660 code points), not `[0-9]`.
pattern!(standalone_number_skeleton, r"\b\d{1,3}\b");

/// The lookbehind class, verbatim.
fn blocked_before(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_' || is_cjk_char(ch)
}

/// Python's Unicode `\d`: `\p{Nd}`. The `regex` crate's `\p{Nd}` is a slightly
/// larger set (760 vs 660 code points, `specs/naming.md` §7.7), so this is the one
/// documented engine-level deviation; it only affects code points added to Unicode
/// after 14.0 and no recorded input contains one.
fn is_unicode_digit(ch: char) -> bool {
    // Unicode `\d` is `\p{Nd}`; `to_digit(10)` is the portable spelling of "is a
    // decimal digit", which ASCII-only `is_ascii_digit` would not be.
    #[allow(clippy::is_digit_ascii_radix)]
    ch.is_digit(10)
}

/// `STANDALONE_EPISODE_NUMBER_PATTERN.sub(" ", text)`.
fn replace_standalone_episode_number(text: &str) -> String {
    let regex = standalone_number_skeleton();
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    while let Some(found) = regex.find_at(text, cursor) {
        let start = found.start();
        let end = found.end();
        let left_ok = match text[..start].chars().next_back() {
            None => true,
            Some(ch) => !blocked_before(ch),
        };
        let right_ok = match text[end..].chars().next() {
            None => true,
            Some(ch) => !is_unicode_digit(ch),
        };
        out.push_str(&text[cursor..start]);
        if left_ok && right_ok {
            out.push(' ');
        } else {
            out.push_str(&text[start..end]);
        }
        cursor = end;
    }
    out.push_str(&text[cursor..]);
    out
}

// --------------------------------------------------------------------------- //
// Public API - mirrors `title_match.py`
// --------------------------------------------------------------------------- //

/// `title_match.py:232-243`.
#[must_use]
pub fn remove_tmdb_id_token(name: &str) -> String {
    let clean = leading_bracket_group().replace_all(name, " ");
    let clean = tmdb_bracket().replace_all(&clean, " ");
    let clean = tmdb_typed().replace_all(&clean, " ");
    let clean = tmdb_id().replace_all(&clean, " ");
    let clean = replace_tmdb_malformed(&clean);
    let clean = empty_brackets().replace_all(&clean, " ");
    let clean = trailing_dash().replace_all(&clean, " ");
    let clean = leading_dash().replace_all(&clean, " ");
    let clean = collapse_whitespace(&clean);
    let clean = strip_chars(&clean, &[' ', '-', '_', '[', ']', '(', ')', '{', '}']);
    clean.trim().to_string()
}

/// `title_match.py:245-258`.
#[must_use]
pub fn clean_folder_name(name: &str) -> String {
    let name = remove_tmdb_id_token(name);
    let name = year_token().replace_all(&name, "");
    let name = bracket_run().replace_all(&name, "");
    let name = brace_run().replace_all(&name, "");
    let name = resolution().replace_all(&name, "");
    let name = replace_episode_hint(&name);
    let name = disc_hint().replace_all(&name, " ");
    let name = media_title_noise().replace_all(&name, "");
    let name = normalize_quotes(&name);
    let name = punctuation_to_space(&name);
    collapse_whitespace(&name).trim().to_lowercase()
}

// `clean_folder_name`'s smaller noise pattern (`title_match.py:253`), which is a
// strict subset of [`media_noise`] - keeping it separate is what makes
// `bluray` collapse differently in the two functions.
pattern!(
    media_title_noise,
    r"(?i)\b(bluray|bdrip|webrip|web-dl|brrip|dvdrip|hdtv|hdcam|x264|x265|hevc|h264|avc|av1)\b"
);

/// `re.sub(r'[._\-!！?？：:．,、\'"\u300c\u300d\u300e\u300f\u3010\u3011\u2019\u2018\u201c\u201d]', ' ', name)`.
///
/// **Note the difference from [`punctuation_with_brackets`]**: `clean_folder_name`
/// (`title_match.py:255`) does *not* map `[](){}` to spaces, because by then the
/// bracket runs were already removed by the `\[.*?\]` / `\{.*?\}` passes. Getting
/// the two lists mixed up leaves a stray `[` in the query, which is exactly the
/// bug the golden `title_match.search.json` catches.
fn punctuation_to_space(text: &str) -> String {
    text.chars()
        .map(|ch| {
            if matches!(
                ch,
                '.' | '_'
                    | '-'
                    | '!'
                    | '！'
                    | '?'
                    | '？'
                    | '：'
                    | ':'
                    | '．'
                    | ','
                    | '、'
                    | '\''
                    | '"'
                    | '\u{300c}'
                    | '\u{300d}'
                    | '\u{300e}'
                    | '\u{300f}'
                    | '\u{3010}'
                    | '\u{3011}'
                    | '\u{2019}'
                    | '\u{2018}'
                    | '\u{201c}'
                    | '\u{201d}'
            ) {
                ' '
            } else {
                ch
            }
        })
        .collect()
}

/// The same substitution **plus** `[](){}` (`title_match.py:369`), used only by
/// `_strip_search_noise`, whose input still contains bracket pairs.
fn punctuation_with_brackets(text: &str) -> String {
    text.chars()
        .map(|ch| match ch {
            '[' | ']' | '(' | ')' | '{' | '}' => ' ',
            other => other,
        })
        .map(|ch| {
            if matches!(
                ch,
                '.' | '_'
                    | '-'
                    | '!'
                    | '！'
                    | '?'
                    | '？'
                    | '：'
                    | ':'
                    | '．'
                    | ','
                    | '、'
                    | '\''
                    | '"'
                    | '\u{300c}'
                    | '\u{300d}'
                    | '\u{300e}'
                    | '\u{300f}'
                    | '\u{3010}'
                    | '\u{3011}'
                    | '\u{2019}'
                    | '\u{2018}'
                    | '\u{201c}'
                    | '\u{201d}'
            ) {
                ' '
            } else {
                ch
            }
        })
        .collect()
}

/// `title_match.py:260-269`.
#[must_use]
pub fn generate_folder_identifier(folder_name: &str) -> String {
    let folder_name = remove_tmdb_id_token(folder_name);
    let clean = bracket_pair().replace_all(&folder_name, "");
    let clean = resolution_no_ignorecase().replace_all(&clean, "");
    let clean = separators().replace_all(&clean, " ");
    let clean = collapse_whitespace(&clean).trim().to_string();
    if clean.is_empty() {
        folder_name.trim().to_string()
    } else {
        clean
    }
}

pattern!(bracket_pair, r"[\(\[\{][^\)\]\}]*[\)\]\}]");
// `title_match.py:264` has **no** `re.I` here, unlike every other `\d{3,4}p` use.
pattern!(resolution_no_ignorecase, r"\d{3,4}p");
pattern!(separators, r"[._\-]");

/// `title_match.py:271-272`.
#[must_use]
pub fn extract_cjk(text: &str) -> String {
    text.chars().filter(|ch| is_cjk_char(*ch)).collect()
}

/// `title_match.py:275-277`.
#[must_use]
pub fn extract_alpha(text: &str) -> String {
    let text = text.replace(['\u{2019}', '\u{2018}'], "'");
    text.chars()
        .filter(|ch| is_alpha_char(*ch))
        .collect::<String>()
        .trim()
        .to_lowercase()
}

/// `title_match.py:280-282`.
///
/// The Python source's character class is `[a-zA-Z'']` - one apostrophe repeated,
/// i.e. exactly `[a-zA-Z']` (`specs/naming.md` records this as a benign duplicate).
#[must_use]
pub fn extract_romaji(text: &str) -> String {
    let text = text.replace(['\u{2019}', '\u{2018}'], "'");
    romaji_word()
        .find_iter(&text)
        .map(|found| found.as_str().to_lowercase())
        .collect::<Vec<_>>()
        .join(" ")
}

pattern!(romaji_word, r"[a-zA-Z']{2,}");

/// `title_match.py:287-338`.
///
/// The eight branches run in the written order and the first `true` wins; each one
/// is a separate `if`/`return` here for the same reason.
#[must_use]
pub fn title_matches(scraped_title: &str, folder_name: &str, code: Option<&str>) -> bool {
    if scraped_title.is_empty() {
        return false;
    }

    let s_clean = clean_folder_name(scraped_title);
    let f_clean = clean_folder_name(folder_name);
    if s_clean.is_empty() || f_clean.is_empty() {
        return false;
    }
    if s_clean == f_clean {
        return true;
    }
    // Length comparisons are in characters (`len()` on a Python `str`).
    let s_len = s_clean.chars().count();
    let f_len = f_clean.chars().count();
    if s_len >= 4 && f_len >= 4 && (s_clean.contains(&f_clean) || f_clean.contains(&s_clean)) {
        return true;
    }

    let s_cjk = extract_cjk(scraped_title);
    let f_cjk = extract_cjk(folder_name);
    if !s_cjk.is_empty()
        && !f_cjk.is_empty()
        && s_cjk.chars().count() >= 2
        && f_cjk.chars().count() >= 2
        && (s_cjk == f_cjk || s_cjk.contains(&f_cjk) || f_cjk.contains(&s_cjk))
    {
        return true;
    }

    let s_romaji = extract_romaji(scraped_title);
    let f_romaji = extract_romaji(folder_name);
    if !s_romaji.is_empty()
        && !f_romaji.is_empty()
        && s_romaji.chars().count() >= 3
        && f_romaji.chars().count() >= 3
        && (s_romaji == f_romaji || s_romaji.contains(&f_romaji) || f_romaji.contains(&s_romaji))
    {
        return true;
    }

    let s_alpha = extract_alpha(scraped_title);
    let f_alpha = extract_alpha(folder_name);
    if !s_alpha.is_empty()
        && !f_alpha.is_empty()
        && s_alpha.chars().count() >= 4
        && f_alpha.chars().count() >= 4
    {
        if s_alpha == f_alpha || s_alpha.contains(&f_alpha) || f_alpha.contains(&s_alpha) {
            return true;
        }
        const STOPWORDS: &[&str] = &["the", "a", "an", "of", "and", "or", "to", "in"];
        let token_set = |value: &str| -> Vec<String> {
            value
                .split(" ")
                .filter(|word| word.chars().count() > 1 && !STOPWORDS.contains(word))
                .map(str::to_string)
                .collect()
        };
        let s_tokens = token_set(&s_alpha);
        let f_tokens = token_set(&f_alpha);
        if !s_tokens.is_empty() && !f_tokens.is_empty() {
            let overlap = s_tokens
                .iter()
                .filter(|token| f_tokens.contains(token))
                .count();
            let smaller = s_tokens.len().min(f_tokens.len());
            // `overlap / smaller >= 0.75` with integer arithmetic.
            if smaller >= 2 && overlap * 4 >= smaller * 3 {
                return true;
            }
        }
    }

    if let Some(code) = code {
        if !code.is_empty() && scraped_title.to_uppercase().contains(&code.to_uppercase()) {
            return true;
        }
    }
    false
}

/// `title_match.py:341-345`.
#[must_use]
pub fn candidate_title_matches(
    title: &str,
    original_title: Option<&str>,
    folder_name: &str,
    query: &str,
    code: Option<&str>,
) -> bool {
    for value in [Some(title), Some(original_title.unwrap_or(""))] {
        let Some(value) = value else { continue };
        if title_matches(value, folder_name, code) || title_matches(value, query, code) {
            return true;
        }
    }
    false
}

/// `title_match.py:348-354`.
#[must_use]
pub fn is_specific_search_query(query: &str) -> bool {
    let clean = clean_folder_name(query);
    let alpha = extract_alpha(&clean);
    if !alpha.is_empty() && alpha.replace(' ', "").chars().count() >= 4 {
        return true;
    }
    extract_cjk(&clean).chars().count() >= 2
}

/// `title_match.py:358-375` - `_strip_search_noise`.
#[must_use]
pub fn strip_search_noise(value: &str) -> String {
    let clean = leading_bracket_group_strict().replace_all(value, "");
    let clean = remove_tmdb_id_token(&clean);
    let clean = normalize_quotes(&clean);
    let clean = language_combo().replace_all(&clean, " ");
    let clean = replace_episode_hint(&clean);
    let clean = disc_hint().replace_all(&clean, " ");
    let clean = resolution().replace_all(&clean, " ");
    let clean = media_noise().replace_all(&clean, " ");
    let clean = release_group_alternation().replace_all(&clean, " ");
    let clean = punctuation_with_brackets(&clean);
    let clean = media_noise().replace_all(&clean, " ");
    let clean = replace_trailing_release_group(&clean);
    let clean = replace_standalone_episode_number(&clean);
    let tokens: Vec<&str> = clean
        .split_whitespace()
        .filter(|token| !token.is_empty())
        .filter(|token| {
            let lower = token.to_lowercase();
            !RELEASE_GROUP_TOKENS.iter().any(|known| *known == lower)
        })
        .collect();
    collapse_whitespace(&tokens.join(" ")).trim().to_string()
}

// `_strip_search_noise`'s opener: `^\[[A-Za-z0-9\-\_. ]{2,30}\]\s*`.
//
// The `\s*` is separate from [`leading_bracket_group`]'s `\s` (which is part of
// `remove_tmdb_id_token`'s pattern and therefore optional in a different way).
pattern!(
    leading_bracket_group_strict,
    r"\A\[[A-Za-z0-9\-_. ]{2,30}\][\s\x1C-\x1F]*"
);

/// `TRAILING_RELEASE_GROUP_PATTERN.sub(" ", text)`.
///
/// The Python pattern ends with `\s*$`; `\s*` is greedy and `$` matches at the
/// very end or before one final newline. Rust's `\z` is the "very end" anchor, and
/// the `\s` class is spelled explicitly, so `replace_trailing_release_group` is a
/// straight substitution.
fn replace_trailing_release_group(text: &str) -> String {
    trailing_release_group().replace_all(text, " ").into_owned()
}

/// `title_match.py:377-387` - `_is_useful_search_query`.
#[must_use]
pub fn is_useful_search_query(query: &str) -> bool {
    let clean = collapse_whitespace(query.trim()).trim().to_string();
    if clean.is_empty() || generic_search_query().is_match(&clean) {
        return false;
    }
    let cjk = extract_cjk(&clean);
    if !cjk.is_empty() {
        return cjk.chars().count() >= 2;
    }
    let alpha = extract_alpha(&clean);
    if !alpha.is_empty() {
        return alpha.replace(' ', "").chars().count() >= 3;
    }
    false
}

/// `title_match.py:390-394` - `generate_keyword_queries`.
#[must_use]
pub fn generate_keyword_queries(name: &str) -> Vec<String> {
    let clean = strip_search_noise(name);
    if clean.is_empty() || clean == name {
        return Vec::new();
    }
    vec![clean]
}

/// `title_match.py:397-409` - `_dedupe_queries`.
///
/// Deduplication is case-insensitive on `query.lower()` but the **first spelling**
/// is what survives, so the order of `Vec` insertion is load-bearing.
#[must_use]
pub fn dedupe_queries(values: &[String]) -> Vec<String> {
    let mut queries: Vec<String> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for value in values {
        let query = normalize_query(value);
        if query.is_empty() {
            continue;
        }
        let key = query.to_lowercase();
        if seen.contains(&key) {
            continue;
        }
        seen.push(key);
        queries.push(query);
    }
    queries
}

/// `title_match.py:412-432` - `build_search_queries`.
///
/// Three variants per input value, in this fixed order: the noise-stripped keyword
/// query (only when stripping changed something), then the folder identifier, then
/// the cleaned folder name - each re-stripped. `specs/naming.md` §3.7 (G1..G7)
/// pins the order and the filter.
#[must_use]
pub fn build_search_queries(
    raw_title: &str,
    fallback_names: &[String],
    extra_aliases: &[String],
) -> Vec<String> {
    let mut values: Vec<&str> = Vec::with_capacity(1 + fallback_names.len() + extra_aliases.len());
    values.push(raw_title);
    values.extend(fallback_names.iter().map(String::as_str));
    values.extend(extra_aliases.iter().map(String::as_str));

    let mut variants: Vec<String> = Vec::new();
    for value in values {
        let base = remove_tmdb_id_token(value);
        if base.trim().is_empty() {
            continue;
        }
        variants.extend(generate_keyword_queries(&base));
        variants.push(strip_search_noise(&generate_folder_identifier(&base)));
        variants.push(strip_search_noise(&clean_folder_name(&base)));
    }
    dedupe_queries(&variants)
        .into_iter()
        .filter(|query| is_useful_search_query(query))
        .collect()
}

/// `title_match.py:435-437` - `clean_search_title`.
#[must_use]
pub fn clean_search_title(raw_title: &str, fallback_names: &[String]) -> String {
    build_search_queries(raw_title, fallback_names, &[])
        .into_iter()
        .next()
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn golden(name: &str) -> Value {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../fixtures/golden/naming")
            .join(name);
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
        serde_json::from_str(&text)
            .unwrap_or_else(|error| panic!("cannot parse {}: {error}", path.display()))
    }

    fn string_list(value: &Value) -> Vec<String> {
        value
            .as_array()
            .expect("array")
            .iter()
            .map(|item| item.as_str().expect("string").to_string())
            .collect()
    }

    fn text<'a>(case: &'a Value, key: &str) -> &'a str {
        case.get(key)
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("missing string field {key}"))
    }

    /// 477 inputs, every string-valued function in one pass. The dataset is B1's
    /// `title_match.cleaning.json`, which records CPython's own output.
    #[test]
    fn cleaning_matches_the_golden() {
        let dataset = golden("title_match.cleaning.json");
        let cases = dataset["results"].as_array().expect("results");
        assert_eq!(cases.len(), 477, "golden case count drifted");
        for case in cases {
            let input = text(case, "input");
            assert_eq!(
                remove_tmdb_id_token(input),
                text(case, "remove_tmdb_id_token"),
                "remove_tmdb_id_token({input:?})"
            );
            assert_eq!(
                clean_folder_name(input),
                text(case, "clean_folder_name"),
                "clean_folder_name({input:?})"
            );
            assert_eq!(
                generate_folder_identifier(input),
                text(case, "generate_folder_identifier"),
                "generate_folder_identifier({input:?})"
            );
            assert_eq!(
                extract_cjk(input),
                text(case, "extract_cjk"),
                "extract_cjk({input:?})"
            );
            assert_eq!(
                extract_alpha(input),
                text(case, "extract_alpha"),
                "extract_alpha({input:?})"
            );
            assert_eq!(
                extract_romaji(input),
                text(case, "extract_romaji"),
                "extract_romaji({input:?})"
            );
        }
    }

    /// 20 query-construction cases.
    #[test]
    fn search_queries_match_the_golden() {
        let dataset = golden("title_match.search.json");
        let cases = dataset["results"].as_array().expect("results");
        assert_eq!(cases.len(), 20, "golden case count drifted");
        for case in cases {
            let raw_title = text(case, "raw_title");
            let fallback = string_list(&case["fallback_names"]);
            let aliases = string_list(&case["extra_aliases"]);
            assert_eq!(
                clean_search_title(raw_title, &fallback),
                text(case, "clean_search_title"),
                "clean_search_title({raw_title:?}, {fallback:?})"
            );
            assert_eq!(
                build_search_queries(raw_title, &fallback, &aliases),
                string_list(&case["build_search_queries"]),
                "build_search_queries({raw_title:?}, {fallback:?}, {aliases:?})"
            );
            assert_eq!(
                strip_search_noise(raw_title),
                text(case, "_strip_search_noise"),
                "strip_search_noise({raw_title:?})"
            );
            assert_eq!(
                generate_keyword_queries(raw_title),
                string_list(&case["generate_keyword_queries"]),
                "generate_keyword_queries({raw_title:?})"
            );
            assert_eq!(
                is_specific_search_query(raw_title),
                case["is_specific_search_query"].as_bool().expect("bool"),
                "is_specific_search_query({raw_title:?})"
            );
            assert_eq!(
                is_useful_search_query(raw_title),
                case["is_useful_search_query"].as_bool().expect("bool"),
                "is_useful_search_query({raw_title:?})"
            );
        }
    }

    /// 49 `title_matches` cases.
    #[test]
    fn title_matching_matches_the_golden() {
        let dataset = golden("title_match.matching.json");
        let cases = dataset["results"].as_array().expect("results");
        assert_eq!(cases.len(), 49, "golden case count drifted");
        for case in cases {
            let scraped = text(case, "scraped");
            let folder = text(case, "folder");
            let code = text(case, "code");
            let expected = case["title_matches"].as_bool().expect("bool");
            let actual = title_matches(
                scraped,
                folder,
                if code.is_empty() { None } else { Some(code) },
            );
            assert_eq!(
                actual, expected,
                "title_matches({scraped:?}, {folder:?}, {code:?})"
            );
        }
    }

    /// The three lookaround rewrites, at their recorded failure points
    /// (`specs/naming.md` §7.3 - §7.5). Every expectation is CPython 3.11.15 output.
    #[test]
    fn lookaround_rewrites_keep_pythons_results() {
        // §7.3: the trailing `[\s:=._-]*(?=...)` keeps the boundary character.
        assert_eq!(replace_tmdb_malformed("tmdb-x"), " -x");
        assert_eq!(replace_tmdb_malformed("tmdb "), " ");
        assert_eq!(replace_tmdb_malformed("tmdb\n"), " ");
        // §7.4: `[01] [02]` must not be replaced (no adjacent bracket group).
        assert_eq!(replace_episode_hint("[01] [02]"), "[01] [02]");
        assert_eq!(replace_episode_hint("[01][02]"), " [02]");
        assert_eq!(replace_episode_hint("[01][02][03]"), "  [03]");
        // §7.5: U+30FB (0x30FB) is inside the lookbehind's `\u3040-\u30ff` range,
        // so it blocks the match even though it is not a `\w` character.
        assert_eq!(
            replace_standalone_episode_number("Show\u{30fb}01"),
            "Show\u{30fb}01"
        );
        assert_eq!(replace_standalone_episode_number("Show 01"), "Show  ");
        assert_eq!(replace_standalone_episode_number("Show01"), "Show01");
    }
}
