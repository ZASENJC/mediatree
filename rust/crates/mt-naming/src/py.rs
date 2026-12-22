//! Python string, path and `re` semantics that differ from Rust's.

use std::borrow::Cow;
use std::ops::Range;
use std::sync::LazyLock;

use regex::Regex;

/// `str.isspace()` for one character: Unicode whitespace plus U+001C..U+001F.
#[must_use]
pub fn is_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

/// `str.strip()`.
#[must_use]
pub fn strip(text: &str) -> &str {
    text.trim_matches(is_space)
}

/// `str.split()`.
pub fn split_whitespace(text: &str) -> impl Iterator<Item = &str> {
    text.split(is_space).filter(|part| !part.is_empty())
}

/// `pathlib.PurePosixPath(path).name`.
#[must_use]
pub fn path_name(path: &str) -> &str {
    path.split('/')
        .rfind(|part| !part.is_empty() && *part != ".")
        .unwrap_or("")
}

/// Splits a file name into `Path(name).stem` and `Path(name).suffix`.
#[must_use]
pub fn split_suffix(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(dot) if dot > 0 && dot + 1 < name.len() => name.split_at(dot),
        _ => (name, ""),
    }
}

/// `Path(path).stem`.
#[must_use]
pub fn path_stem(path: &str) -> &str {
    split_suffix(path_name(path)).0
}

/// `Path(path).suffix.lower()`.
#[must_use]
pub fn lower_suffix(path: &str) -> String {
    split_suffix(path_name(path)).1.to_lowercase()
}

/// `int(text)`; `None` for a `ValueError` or a value beyond `i64`.
#[must_use]
pub fn parse_int(text: &str) -> Option<i64> {
    let text = strip(text);
    let (negative, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    let mut value: i64 = 0;
    let mut after_digit = false;
    for c in digits.chars() {
        if c == '_' && after_digit {
            after_digit = false;
            continue;
        }
        value = value
            .checked_mul(10)?
            .checked_add(i64::from(digit_value(c)?))?;
        after_digit = true;
    }
    after_digit.then_some(if negative { -value } else { value })
}

/// The value of a decimal digit in any script (`\d` matches all of them).
fn digit_value(c: char) -> Option<u32> {
    if c.is_ascii() {
        return c.to_digit(10);
    }
    if !is_digit(c) {
        return None;
    }
    // Every script's digits are contiguous from its zero, so the distance to the
    // start of the run gives the value.
    let run = (0..c as u32)
        .rev()
        .take_while(|point| char::from_u32(*point).is_some_and(is_digit))
        .count();
    u32::try_from(run % 10).ok()
}

fn is_digit(c: char) -> bool {
    static DIGIT: LazyLock<Regex> = LazyLock::new(|| compile(r"^\d$"));
    DIGIT.is_match(c.encode_utf8(&mut [0; 4]))
}

/// Declares lazily compiled crate-private [`PyRegex`] statics.
#[macro_export]
macro_rules! py_regex {
    ($($(#[$meta:meta])* $name:ident = $pattern:expr;)+) => {$(
        $(#[$meta])*
        pub(crate) static $name: std::sync::LazyLock<$crate::py::PyRegex> =
            std::sync::LazyLock::new(|| $crate::py::PyRegex::new($pattern));
    )+};
}

fn compile(pattern: &str) -> Regex {
    Regex::new(pattern).unwrap_or_else(|error| panic!("invalid built-in pattern: {error}"))
}

/// A Python `re` pattern run on the `regex` crate.
///
/// Write `$` as `(?m:$)`, a lookbehind as a leading group named `behind`, and a
/// lookahead as a trailing group named `ahead`; both are cut from the reported match.
/// `behind` must reject the last character of the pattern's own matches.
#[derive(Debug)]
pub struct PyRegex {
    regex: Regex,
    has_context: bool,
}

impl PyRegex {
    /// # Panics
    ///
    /// When `pattern` is not valid; patterns are compile-time constants.
    #[must_use]
    pub fn new(pattern: &str) -> Self {
        let regex = compile(&fold_dotted_i(pattern));
        let has_context = regex
            .capture_names()
            .flatten()
            .any(|name| name == "behind" || name == "ahead");
        Self { regex, has_context }
    }

    /// `bool(pattern.search(text))`.
    pub fn is_match(&self, text: &str) -> bool {
        self.regex.is_match(&align(text))
    }

    /// The span of `pattern.search(text)`.
    pub fn find(&self, text: &str) -> Option<Range<usize>> {
        self.find_at(&align(text), 0)
    }

    /// The spans of `pattern.finditer(text)`.
    pub fn find_all(&self, text: &str) -> Vec<Range<usize>> {
        let text = align(text);
        let mut spans = Vec::new();
        let mut at = 0;
        while let Some(span) = self.find_at(&text, at) {
            at = span.end;
            spans.push(span);
        }
        spans
    }

    /// The span and the named groups of `pattern.search(text)`, read from `text` itself.
    pub fn groups<'t, const N: usize>(
        &self,
        text: &'t str,
        names: [&str; N],
    ) -> Option<(Range<usize>, [&'t str; N])> {
        let aligned = align(text);
        let captures = self.regex.captures(&aligned)?;
        let groups = names.map(|name| captures.name(name).map_or("", |group| &text[group.range()]));
        Some((trim_context(&captures), groups))
    }

    /// The first group of `pattern.search(text)` that took part in the match.
    pub fn first_group<'t>(&self, text: &'t str) -> Option<&'t str> {
        let aligned = align(text);
        let captures = self.regex.captures(&aligned)?;
        let group = captures.iter().skip(1).flatten().next()?;
        Some(&text[group.range()])
    }

    /// `pattern.sub(replacement, text)`.
    pub fn sub(&self, text: &str, replacement: &str) -> String {
        self.sub_with(text, |_| replacement.to_owned())
    }

    /// `pattern.sub(function, text)`; `replace` receives the span in `text`.
    pub fn sub_with(&self, text: &str, mut replace: impl FnMut(Range<usize>) -> String) -> String {
        let mut out = String::with_capacity(text.len());
        let mut copied = 0;
        for span in self.find_all(text) {
            out.push_str(&text[copied..span.start]);
            copied = span.end;
            out.push_str(&replace(span));
        }
        out.push_str(&text[copied..]);
        out
    }

    fn find_at(&self, aligned: &str, at: usize) -> Option<Range<usize>> {
        if !self.has_context {
            return self.regex.find_at(aligned, at).map(|found| found.range());
        }
        let captures = self.regex.captures_at(aligned, at)?;
        Some(trim_context(&captures))
    }
}

fn trim_context(captures: &regex::Captures<'_>) -> Range<usize> {
    let whole = captures.get_match().range();
    let start = captures.name("behind").map_or(whole.start, |m| m.end());
    let end = captures.name("ahead").map_or(whole.end, |m| m.start());
    start..end
}

/// Python's `IGNORECASE` also equates `i` with U+0130 and U+0131.
fn fold_dotted_i(pattern: &str) -> Cow<'_, str> {
    let Some(rest) = pattern.strip_prefix("(?i)") else {
        return Cow::Borrowed(pattern);
    };
    let mut out = String::from("(?i)");
    let mut chars = rest.chars().peekable();
    let mut in_class = false;
    let mut in_name = false;
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                out.push(c);
                out.extend(chars.next());
                continue;
            }
            '[' => in_class = true,
            ']' => in_class = false,
            '<' => in_name = true,
            '>' => in_name = false,
            _ => {}
        }
        match c {
            'i' | 'I' if !in_class && !in_name => out.push_str("[iİı]"),
            'Z' | 'z' if in_class => {
                out.push(c);
                out.push_str("İı");
            }
            _ => out.push(c),
        }
    }
    Cow::Owned(out)
}

/// Rewrites the characters `\w`, `\d`, `\s`, `\b` and `$` classify differently in the two
/// engines. Every replacement has the same UTF-8 length, so spans stay valid in the original.
fn align(text: &str) -> Cow<'_, str> {
    static ODD: LazyLock<Regex> =
        LazyLock::new(|| compile(r"[\n\x1c-\x1f[\w--[_\p{L}\p{N}]][[\p{L}\p{N}]--\w]]"));
    static WORD: LazyLock<Regex> = LazyLock::new(|| compile(r"^[\p{L}\p{N}]$"));

    let clean = if text.is_ascii() {
        !text
            .bytes()
            .any(|b| b == b'\n' || (0x1c..=0x1f).contains(&b))
    } else {
        !ODD.is_match(text)
    };
    if clean {
        return Cow::Borrowed(text);
    }
    let aligned = ODD.replace_all(text, |found: &regex::Captures<'_>| {
        let odd = &found[0];
        let at_end = found.get_match().end() == text.len();
        match (odd.len(), odd.chars().next()) {
            (1, Some('\n')) if at_end => "\n",
            (1, _) => "\x0b",
            // U+30FB keeps kana marks inside the U+3040..U+30FF class.
            (3, Some('\u{3040}'..='\u{30ff}')) => "・",
            (2, _) if WORD.is_match(odd) => "é",
            (3, _) if WORD.is_match(odd) => "ก",
            (4, _) if WORD.is_match(odd) => "𠀀",
            (2, _) => "¡",
            (3, _) => "•",
            _ => "😀",
        }
    });
    Cow::Owned(aligned.into_owned())
}
