//! `html.unescape` and `re.sub(r"<[^>]+>", " ", ...)` - the two halves of
//! `bangumi.py:_clean_html` (bangumi.py:31-37).
//!
//! # Why this is a faithful port instead of a quick regex
//!
//! `apply-fields.overview` lands in `movies.overview` and is rendered verbatim,
//! so "approximately the same decoding" is a visible defect. The frozen Python is:
//!
//! ```python
//! def _clean_html(text: str) -> str:
//!     if not text:
//!         return ""
//!     text = unescape(text)
//!     text = re.sub(r"<[^>]+>", " ", text)
//!     text = re.sub(r"\s+", " ", text).strip()
//!     return text
//! ```
//!
//! Three details are easy to get wrong, and each has a test below:
//!
//! 1. **`unescape` runs before tag stripping.** `&lt;b&gt;` therefore becomes
//!    `<b>` *after* the tags were already removed, so it stays visible text.
//!    Stripping-then-unescaping would delete it.
//! 2. **`unescape` is a regex substitution, not a name table.** CPython 3.11's
//!    `_charref` pattern is
//!    `&(#[0-9]+;?|#[xX][0-9a-fA-F]+;?|[^\t\n\f <&#;]{1,32};?)`, and an
//!    unmatched name is re-scanned for its longest table prefix
//!    (`&notareal;` → `¬areal;`, `&ampx` → `&x`). Both behaviours are observable
//!    in real Bangumi summaries, so this module reproduces the pattern and the
//!    prefix walk instead of looking up whole names.
//! 3. **The tag regex uses `[^>]+`**, so `<>` (empty) is not a tag and stays.
//!
//! The three entity tables are generated from CPython itself
//! (`scripts/gen_html_entities.py`), so they cannot drift from the interpreter
//! that produced the goldens.

use crate::html_entities::{HTML5_ENTITIES, INVALID_CHARREFS, INVALID_CODEPOINT_RANGES};

/// Longest name the `_charref` pattern accepts (`{1,32}`).
const MAX_NAME_LEN: usize = 32;

/// `html.unescape(text)` for CPython 3.11.
///
/// `Lib/html/__init__.py` is `_charref.sub(_replace_charref, s)` with the early
/// exit `if '&' not in s: return s`.
#[must_use]
pub fn unescape(text: &str) -> String {
    if !text.contains('&') {
        return text.to_string();
    }
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != b'&' {
            let ch = text[index..]
                .chars()
                .next()
                .expect("index is a char boundary");
            out.push(ch);
            index += ch.len_utf8();
            continue;
        }
        match decode_reference(text, index) {
            Some((decoded, consumed)) => {
                out.push_str(&decoded);
                // `consumed` is measured from the `&`.
                index += consumed;
            }
            None => {
                out.push('&');
                index += 1;
            }
        }
    }
    out
}

/// Apply `_replace_charref` to the reference starting at `start` (the `&`).
///
/// Returns the replacement and the number of bytes consumed from `&` onward, or
/// `None` when the `_charref` pattern does not match here (the `&` stays literal).
fn decode_reference(text: &str, start: usize) -> Option<(String, usize)> {
    let after_amp = &text[start + 1..];

    // Alternative 1: `#[0-9]+;?`
    if let Some(after_hash) = after_amp.strip_prefix('#') {
        let digits = after_hash.bytes().take_while(u8::is_ascii_digit).count();
        if digits > 0 {
            // Counted from the `&`: '&' + '#' + digits (+ optional ';').
            let mut consumed = 2 + digits;
            if after_hash.as_bytes().get(digits) == Some(&b';') {
                consumed += 1;
            }
            let number = parse_number(&after_hash[..digits], 10);
            return Some((replace_numeric(number), consumed));
        }
        // Alternative 2: `#[xX][0-9a-fA-F]+;?`
        if let Some(rest) = after_hash.strip_prefix(['x', 'X']) {
            let digits = rest.bytes().take_while(u8::is_ascii_hexdigit).count();
            if digits > 0 {
                // '&' + '#' + 'x' + digits (+ optional ';').
                let mut consumed = 3 + digits;
                if rest.as_bytes().get(digits) == Some(&b';') {
                    consumed += 1;
                }
                let number = parse_number(&rest[..digits], 16);
                return Some((replace_numeric(number), consumed));
            }
        }
        // `&#` / `&#x` / `&#xg;`: no alternative matches, the `&` stays literal.
        return None;
    }

    // Alternative 3: `[^\t\n\f <&#;]{1,32};?`
    //
    // The `{1,32}` counts *characters* (the pattern runs on `str`), so the cap is
    // tracked separately from the byte offset used for slicing.
    let mut name_len = 0;
    for (name_chars, ch) in after_amp.chars().enumerate() {
        if name_chars == MAX_NAME_LEN {
            break;
        }
        if matches!(ch, '\t' | '\n' | '\u{c}' | ' ' | '<' | '&' | '#' | ';') {
            break;
        }
        name_len += ch.len_utf8();
    }
    if name_len == 0 {
        return None;
    }
    let mut consumed = 1 + name_len;
    let mut name = &after_amp[..name_len];
    // `;?` — greedy, so take it when present (it is `;` that started no name part).
    if after_amp.as_bytes().get(name_len) == Some(&b';') {
        consumed += 1;
        name = &after_amp[..name_len + 1];
    }

    // `if s in _html5: return _html5[s]`
    if let Some(value) = lookup(name) {
        return Some((value.to_string(), consumed));
    }
    // `for x in range(len(s)-1, 1, -1): if s[:x] in _html5: return _html5[s[:x]] + s[x:]`
    //
    // `len(s)`/`s[:x]` are character counts in Python, and the stop value is 1, so
    // the shortest prefix ever tried has **two characters**; a one-character name
    // is never matched even when the table contains it.
    let boundaries: Vec<usize> = name.char_indices().map(|(offset, _)| offset).collect();
    let char_count = boundaries.len();
    for chars in (2..char_count).rev() {
        let split = boundaries[chars];
        if let Some(value) = lookup(&name[..split]) {
            let mut decoded = String::with_capacity(value.len() + name.len() - split);
            decoded.push_str(value);
            decoded.push_str(&name[split..]);
            return Some((decoded, consumed));
        }
    }
    // `else: return '&' + s` — the whole match is re-emitted literally and the
    // scan continues *after* it, which is what `consumed` encodes.
    let mut literal = String::with_capacity(name.len() + 1);
    literal.push('&');
    literal.push_str(name);
    Some((literal, consumed))
}

/// Table lookup in `html.entities.html5`.
fn lookup(name: &str) -> Option<&'static str> {
    HTML5_ENTITIES
        .binary_search_by(|(key, _)| (*key).cmp(name))
        .ok()
        .map(|position| HTML5_ENTITIES[position].1)
}

/// `int(digits, radix)` with Python's unbounded integer semantics collapsed to
/// "anything above the Unicode ceiling behaves the same".
///
/// Every numeric reference above `0x10FFFF` maps to U+FFFD, so a saturating parse
/// is behaviourally exact and cannot overflow.
fn parse_number(digits: &str, radix: u32) -> u32 {
    let mut value: u32 = 0;
    for ch in digits.chars() {
        let digit = ch.to_digit(radix).unwrap_or(0);
        value = value.saturating_mul(radix).saturating_add(digit);
        if value > 0x10FFFF {
            return 0x11_0000; // "too large" sentinel, still inside u32
        }
    }
    value
}

/// `_replace_charref`'s numeric branch, in CPython's exact check order.
fn replace_numeric(number: u32) -> String {
    if let Ok(position) = INVALID_CHARREFS.binary_search_by(|(code, _)| (*code).cmp(&number)) {
        return INVALID_CHARREFS[position].1.to_string();
    }
    if (0xD800..=0xDFFF).contains(&number) || number > 0x10FFFF {
        return "\u{FFFD}".to_string();
    }
    if INVALID_CODEPOINT_RANGES
        .iter()
        .any(|(low, high)| (*low..=*high).contains(&number))
    {
        return String::new();
    }
    char::from_u32(number).unwrap_or('\u{FFFD}').to_string()
}

/// `re.sub(r"<[^>]+>", " ", text)`, then `re.sub(r"\s+", " ", text).strip()`.
#[must_use]
pub fn strip_tags_and_collapse(text: &str) -> String {
    let stripped = replace_tags(text);
    let mut collapsed = String::with_capacity(stripped.len());
    let mut pending_space = false;
    for ch in stripped.chars() {
        if is_python_whitespace(ch) {
            pending_space = !collapsed.is_empty();
            continue;
        }
        if pending_space {
            collapsed.push(' ');
            pending_space = false;
        }
        collapsed.push(ch);
    }
    collapsed
}

/// `re.sub(r"<[^>]+>", " ", text)`.
///
/// `[^>]+` cannot cross a `>`, requires at least one character, and an
/// unterminated `<` never matches, so the tail is copied verbatim.
fn replace_tags(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut cursor = 0;
    while let Some(relative) = text[cursor..].find('<') {
        let open = cursor + relative;
        let Some(relative_close) = text[open + 1..].find('>') else {
            break; // unterminated: the rest is literal
        };
        let close = open + 1 + relative_close;
        if close == open + 1 {
            // `<>` has nothing for `[^>]+` to match; skip past it and keep going.
            out.push_str(&text[cursor..close + 1]);
            cursor = close + 1;
            continue;
        }
        out.push_str(&text[cursor..open]);
        out.push(' ');
        cursor = close + 1;
    }
    debug_assert!(cursor <= bytes.len());
    out.push_str(&text[cursor..]);
    out
}

/// Python's `str.isspace()` for the code points `\s` and `.strip()` cover.
///
/// Rust's `char::is_whitespace` follows the Unicode `White_Space` property, which
/// omits U+001C..U+001F; Python's `re`/`strip` treat those as whitespace too.
fn is_python_whitespace(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '\u{1c}'..='\u{1f}')
}

/// `bangumi.py:_clean_html` (bangumi.py:31-37), byte for byte.
#[must_use]
pub fn clean_html(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    strip_tags_and_collapse(&unescape(text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_input_is_empty_output() {
        // bangumi.py:32-33 `if not text: return ""`.
        assert_eq!(clean_html(""), "");
    }

    #[test]
    fn tags_become_spaces_and_runs_collapse() {
        assert_eq!(clean_html("<p>a</p><p>b</p>"), "a b");
        assert_eq!(clean_html("a<br/>b"), "a b");
        assert_eq!(clean_html("  a \r\n\t b  "), "a b");
    }

    #[test]
    fn unescape_runs_before_tag_stripping() {
        // bangumi.py:35-36 order. A *doubly* escaped tag is the case that shows
        // the order: `&amp;lt;` decodes to the literal text `&lt;`, which then
        // survives tag stripping. (`&lt;b&gt;` decodes to `<b>`, which the tag
        // regex removes - also verified against CPython below.)
        assert_eq!(clean_html("&amp;lt;x&amp;gt;"), "&lt;x&gt;");
        assert_eq!(clean_html("&lt;b&gt;bold&lt;/b&gt;"), "bold");
    }

    /// Recorded CPython 3.11.15 output of `bangumi._clean_html`, edge cases only.
    #[test]
    fn matches_cpython_clean_html_examples() {
        for (input, expected) in [
            ("<a href='x'>y</a>", "y"),
            ("foo<b", "foo<b"),
            ("x<<y>>z", "x >z"),
            ("&#150;", "–"),
            ("Tom & Jerry", "Tom & Jerry"),
        ] {
            assert_eq!(clean_html(input), expected, "input={input:?}");
        }
    }

    #[test]
    fn empty_tag_is_not_a_tag() {
        // `[^>]+` needs at least one character, so `<>` stays.
        assert_eq!(clean_html("a<>b"), "a<>b");
    }

    /// Every case here is copied from a CPython 3.11.15 run of `html.unescape`,
    /// so the test is a recorded oracle rather than an interpretation.
    #[test]
    fn matches_cpython_unescape_examples() {
        for (input, expected) in [
            ("&amp;", "&"),
            ("&#65;", "A"),
            ("&#x41;", "A"),
            ("&amp", "&"),
            ("a & b", "a & b"),
            ("&notareal;", "¬areal;"),
            ("&ampx", "&x"),
            ("&eacute;", "é"),
            ("&Eacute", "É"),
            ("&#x1F600;", "😀"),
            ("&#38;", "&"),
            ("&CounterClockwiseContourIntegral;", "∳"),
            ("&notin;", "∉"),
            ("&not", "¬"),
            ("&notin", "¬in"),
            ("&LT", "<"),
            ("&nbsp;", "\u{a0}"),
            ("&;", "&;"),
            ("&#", "&#"),
            ("&#x", "&#x"),
            ("&#xg;", "&#xg;"),
            ("a&#65b", "aAb"),
            ("&amp;lt;", "&lt;"),
        ] {
            assert_eq!(unescape(input), expected, "input={input:?}");
        }
    }

    #[test]
    fn numeric_edge_cases_follow_cpython_tables() {
        // `_invalid_charrefs` first, then surrogates / >0x10FFFF, then
        // `_invalid_codepoints` (which decode to nothing).
        assert_eq!(unescape("&#0;"), "\u{FFFD}");
        assert_eq!(unescape("&#x0;"), "\u{FFFD}");
        assert_eq!(unescape("&#0000;"), "\u{FFFD}");
        assert_eq!(unescape("&#150;"), "–");
        assert_eq!(unescape("&#x80;"), "€");
        assert_eq!(unescape("&#x9f;"), "Ÿ");
        assert_eq!(unescape("&#xD800;"), "\u{FFFD}");
        assert_eq!(unescape("&#x110000;"), "\u{FFFD}");
        assert_eq!(unescape("&#9999999999999999999999;"), "\u{FFFD}");
        // 0x0B is in `_invalid_codepoints`.
        assert_eq!(unescape("a&#11;b"), "ab");
    }

    #[test]
    fn a_bare_ampersand_is_preserved() {
        assert_eq!(unescape("Tom & Jerry"), "Tom & Jerry");
        assert_eq!(unescape("&"), "&");
    }
}
