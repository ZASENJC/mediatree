//! `int(<str>)` with CPython's exact acceptance rules.
//!
//! Token verification re-signs the payload from the **parsed** expiry
//! (`security.py:62-65` formats the `int`, not the literal it came from), so the
//! difference between "Rust's `i64::from_str` accepts this literal" and "CPython's
//! `int()` accepts this literal" is directly observable: `media:+1704088800:...`
//! verifies in Python (golden `media.expiry-plus-sign` = true) while
//! `media:1_704_067_200:...` does not, because the latter re-signs to a
//! *different* canonical payload. Getting the grammar wrong turns a valid token
//! into a 401 (or, worse, lets a forged one through), so this module implements
//! the grammar instead of delegating to `str::parse`.
//!
//! What CPython accepts that `i64::from_str` does not:
//!
//! * leading and trailing whitespace (29 codepoints, not just ASCII), including
//!   the C0 separators `\x1c`-`\x1f`;
//! * a leading `+`;
//! * single underscores between digits (`1_000`), but not leading, trailing or
//!   doubled (`_12`, `12_`, `1__2` are all `ValueError`);
//! * any Unicode decimal digit (`\u{FF11}` fullwidth one, `\u{0661}` Arabic-Indic
//!   one, `\u{1D7CE}` mathematical bold zero), with each digit *set* mapping
//!   0..=9 independently.
//!
//! What it rejects that `i64::from_str` also rejects: floats (`1704088800.0`),
//! hex (`0x10`), exponents (`1e3`), a bare sign, the empty string.

/// Codepoints CPython's `Py_UNICODE_ISSPACE` accepts at the ends of the literal.
///
/// Generated with `[cp for cp in range(0x110000) if chr(cp).isspace()]` on
/// CPython 3.11 (29 entries). `\u{1c}`-`\u{1f}` are included on purpose: Python
/// treats them as whitespace for `int()` even though Unicode calls them
/// separators, so a token containing them must still verify.
const PY_WHITESPACE: [char; 29] = [
    '\u{09}', '\u{0a}', '\u{0b}', '\u{0c}', '\u{0d}', '\u{1c}', '\u{1d}', '\u{1e}', '\u{1f}',
    '\u{20}', '\u{85}', '\u{a0}', '\u{1680}', '\u{2000}', '\u{2001}', '\u{2002}', '\u{2003}',
    '\u{2004}', '\u{2005}', '\u{2006}', '\u{2007}', '\u{2008}', '\u{2009}', '\u{200a}', '\u{2028}',
    '\u{2029}', '\u{202f}', '\u{205f}', '\u{3000}',
];

/// Every contiguous block of Unicode decimal digits (`Nd`), as `(first, last)`.
///
/// `Nd` is one of the few Unicode categories that is closed and stable: the
/// blocks below are exactly `unicodedata.category(c) == 'Nd'` for CPython 3.11.
/// Each block has a length that is a multiple of ten, and the digit value is
/// `(cp - first) % 10` - that single formula also covers the mathematical
/// alphanumeric block `0x1D7CE..0x1D7FF`, which is five digit sets back to back.
const PY_DECIMAL_DIGIT_BLOCKS: [(u32, u32); 62] = [
    (0x30, 0x39),
    (0x660, 0x669),
    (0x6F0, 0x6F9),
    (0x7C0, 0x7C9),
    (0x966, 0x96F),
    (0x9E6, 0x9EF),
    (0xA66, 0xA6F),
    (0xAE6, 0xAEF),
    (0xB66, 0xB6F),
    (0xBE6, 0xBEF),
    (0xC66, 0xC6F),
    (0xCE6, 0xCEF),
    (0xD66, 0xD6F),
    (0xDE6, 0xDEF),
    (0xE50, 0xE59),
    (0xED0, 0xED9),
    (0xF20, 0xF29),
    (0x1040, 0x1049),
    (0x1090, 0x1099),
    (0x17E0, 0x17E9),
    (0x1810, 0x1819),
    (0x1946, 0x194F),
    (0x19D0, 0x19D9),
    (0x1A80, 0x1A89),
    (0x1A90, 0x1A99),
    (0x1B50, 0x1B59),
    (0x1BB0, 0x1BB9),
    (0x1C40, 0x1C49),
    (0x1C50, 0x1C59),
    (0xA620, 0xA629),
    (0xA8D0, 0xA8D9),
    (0xA900, 0xA909),
    (0xA9D0, 0xA9D9),
    (0xA9F0, 0xA9F9),
    (0xAA50, 0xAA59),
    (0xABF0, 0xABF9),
    (0xFF10, 0xFF19),
    (0x104A0, 0x104A9),
    (0x10D30, 0x10D39),
    (0x11066, 0x1106F),
    (0x110F0, 0x110F9),
    (0x11136, 0x1113F),
    (0x111D0, 0x111D9),
    (0x112F0, 0x112F9),
    (0x11450, 0x11459),
    (0x114D0, 0x114D9),
    (0x11650, 0x11659),
    (0x116C0, 0x116C9),
    (0x11730, 0x11739),
    (0x118E0, 0x118E9),
    (0x11950, 0x11959),
    (0x11C50, 0x11C59),
    (0x11D50, 0x11D59),
    (0x11DA0, 0x11DA9),
    (0x16A60, 0x16A69),
    (0x16AC0, 0x16AC9),
    (0x16B50, 0x16B59),
    (0x1D7CE, 0x1D7FF),
    (0x1E140, 0x1E149),
    (0x1E2F0, 0x1E2F9),
    (0x1E950, 0x1E959),
    (0x1FBF0, 0x1FBF9),
];

/// Value of one Unicode decimal digit, or `None` if `c` is not one.
#[must_use]
pub fn decimal_digit(c: char) -> Option<u32> {
    let cp = c as u32;
    PY_DECIMAL_DIGIT_BLOCKS
        .iter()
        .find(|(first, last)| (*first..=*last).contains(&cp))
        .map(|(first, _)| (cp - first) % 10)
}

/// Is `c` whitespace for the purpose of `int()`/`str.strip()`?
#[must_use]
pub fn is_python_space(c: char) -> bool {
    PY_WHITESPACE.contains(&c)
}

/// `int(value)` where `value` is a `str`, saturating outside `i128`.
///
/// Saturation is deliberate: CPython integers are unbounded, but the only use of
/// the result is `expiry < now` and formatting it back into the signed payload.
/// A literal too large for `i128` is unambiguously in the future (or the past,
/// when negative), so clamping preserves both comparisons. Returning `None` for
/// it would *reject* a token Python accepts, which is the worse failure.
#[must_use]
pub fn parse_int(value: &str) -> Option<i128> {
    let trimmed = value.trim_matches(is_python_space);
    let mut chars = trimmed.chars().peekable();

    let mut negative = false;
    match chars.peek() {
        Some('+') => {
            chars.next();
        }
        Some('-') => {
            negative = true;
            chars.next();
        }
        _ => {}
    }

    let mut magnitude: u128 = 0;
    let mut saw_digit = false;
    let mut overflowed = false;
    // Tracks whether the previous char was a digit, so `_` can be rejected in
    // any position other than strictly between two digits.
    let mut prev_was_digit = false;
    let mut pending_underscore = false;

    for c in chars {
        if c == '_' {
            if !prev_was_digit || pending_underscore {
                return None;
            }
            pending_underscore = true;
            prev_was_digit = false;
            continue;
        }
        let digit = decimal_digit(c)?;
        // A `_` must be followed by a digit; `pending_underscore` is cleared by
        // the digit itself, so `1_2` is fine while `1_` is not.
        pending_underscore = false;
        saw_digit = true;
        prev_was_digit = true;
        magnitude = match magnitude
            .checked_mul(10)
            .and_then(|m| m.checked_add(u128::from(digit)))
        {
            Some(next) => next,
            None => {
                overflowed = true;
                u128::MAX
            }
        };
    }

    if !saw_digit || pending_underscore {
        return None;
    }
    if overflowed {
        return Some(if negative { i128::MIN } else { i128::MAX });
    }
    let signed = i128::try_from(magnitude).unwrap_or(i128::MAX);
    Some(if negative { -signed } else { signed })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Values measured on CPython 3.11 (`python3.11 -c "print(int(x))"`), which
    /// is the interpreter the golden data was generated with.
    #[test]
    fn accepts_exactly_what_cpython_accepts() {
        let accepted: &[(&str, i128)] = &[
            ("1704088800", 1_704_088_800),
            ("+1704088800", 1_704_088_800),
            ("-1704088800", -1_704_088_800),
            (" 1704088800", 1_704_088_800),
            ("1704088800 ", 1_704_088_800),
            ("\t1704088800\n", 1_704_088_800),
            ("\u{a0}1704088800\u{a0}", 1_704_088_800),
            ("\u{1c}12", 12),
            ("1_704_088_800", 1_704_088_800),
            ("1_0", 10),
            ("1704088800\u{ff10}", 17_040_888_000),
            ("\u{661}\u{662}\u{663}", 123),
            // Devanagari 0x966..0x96F are 0..9, so this literal reads "012".
            ("\u{966}\u{967}\u{968}", 12),
            ("\u{1d7ce}\u{1d7cf}", 1),
            ("0", 0),
            ("-0", 0),
        ];
        for (input, expected) in accepted {
            assert_eq!(
                parse_int(input),
                Some(*expected),
                "cpython accepts {input:?} as {expected}"
            );
        }

        let rejected = [
            "",
            " ",
            "+",
            "-",
            "1__2",
            "_12",
            "12_",
            "+-1",
            "1704088800.0",
            "0x10",
            "1e3",
            "\u{200b}1704",
            "1 2",
            "abc",
        ];
        for input in rejected {
            assert_eq!(parse_int(input), None, "cpython rejects {input:?}");
        }
    }

    #[test]
    fn saturates_instead_of_rejecting_huge_literals() {
        let huge = "9".repeat(60);
        assert_eq!(parse_int(&huge), Some(i128::MAX));
        assert_eq!(parse_int(&format!("-{huge}")), Some(i128::MIN));
    }

    #[test]
    fn digit_blocks_are_ten_long_and_cover_zero_through_nine() {
        for (first, last) in PY_DECIMAL_DIGIT_BLOCKS {
            assert_eq!(
                (last - first + 1) % 10,
                0,
                "block {first:#x}..{last:#x} must be a whole number of digit sets"
            );
            let zero = char::from_u32(first).unwrap();
            let nine = char::from_u32(first + 9).unwrap();
            assert_eq!(decimal_digit(zero), Some(0));
            assert_eq!(decimal_digit(nine), Some(9));
        }
        // The five mathematical digit sets share one block; `% 10` separates them.
        assert_eq!(decimal_digit('\u{1d7d8}'), Some(0));
        assert_eq!(decimal_digit('\u{1d7e1}'), Some(9));
        assert_eq!(decimal_digit('a'), None);
        assert_eq!(
            decimal_digit('\u{2160}'),
            None,
            "Roman numerals are Nl, not Nd"
        );
    }
}
