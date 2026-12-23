//! The release year a name states, and how well a search result fits it (DIFF-139).

use crate::clean::{clean_folder_name, generate_folder_identifier};
use crate::loose::{is_release_year, title_and_year};
use crate::py::{parse_int, strip};
use crate::py_regex;
use crate::query::build_search_queries;

py_regex! {
    BRACKETED_YEAR = r"[(（\[【]\s*(?P<year>\d{4})\s*[)）\]】]";
    RANGE_START = r"(?P<year>\d{4})\s*[-–—~]\s*(?m:$)";
    MONTH_AND_DAY = r"^[-._ ]\d{2}[-._ ]\d{2}(?:\D|(?m:$))";
    SEASON_OR_EPISODE = concat!(
        r"(?i)(?:^|[^a-z0-9])(?:S(?P<season>\d{1,3})(?:E\d{1,4})?|(?P<crossed>\d{1,3})x\d{1,4}|",
        r"Season[ ._-]*(?P<named>\d{1,3})|(?P<ordinal>\d{1,2})(?:st|nd|rd|th)[ ._-]*Season|",
        r"E\d{1,4}|EP(?:ISODE)?[ ._-]*\d{1,4})(?:[^a-z0-9]|(?m:$))|",
        r"第\s*(?:(?P<han>[0-9一二三四五六七八九十]{1,3})\s*[季期]|\d{1,4}\s*[集話话回])",
    );
}

/// What a year belongs to, judged by the season or episode number next to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum YearOf {
    /// No such number: `Dune (1984)`.
    Work,
    /// `Doctor Who (2005) S04`, `Show S01 (2019)`.
    Series,
    /// `Show S02 (2019)`: when that season aired.
    Season,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReleaseYear {
    pub year: i64,
    pub of: YearOf,
    /// Without brackets it may be part of the title: `Wonder Woman 1984`.
    pub is_bracketed: bool,
}

/// The release year in a folder or file name.
///
/// A range, a date and a year that opens the name (`2001 A Space Odyssey`) do not count.
#[must_use]
pub fn release_year(name: &str) -> Option<ReleaseYear> {
    let bracketed = BRACKETED_YEAR
        .groups(name, ["year"])
        .filter(|(_, [year])| is_release_year(year));
    let is_bracketed = bracketed.is_some();
    let (year, span) = match bracketed {
        Some((span, [year])) => (parse_int(year)?, span),
        None => {
            let (title, year) = title_and_year(name)?;
            let start = name.rfind(&year.to_string())?;
            let is_part =
                title == name || starts_a_date(&name[start + 4..]) || ends_a_range(&name[..start]);
            if is_part {
                return None;
            }
            (year, start..start + 4)
        }
    };
    let of = match (
        season_mark(&name[..span.start]),
        season_mark(&name[span.end..]),
    ) {
        (Some(is_first), _) if !is_first => YearOf::Season,
        (None, None) => YearOf::Work,
        _ => YearOf::Series,
    };
    Some(ReleaseYear {
        year,
        of,
        is_bracketed,
    })
}

/// The title and year of `It (2017)`, `她 (2013)` or `1917 (2019)`: a title that
/// [`build_search_queries`] gives up on, but that a year in brackets makes specific enough to
/// look for an exact match (DIFF-144).
#[must_use]
pub fn short_title(name: &str) -> Option<(String, ReleaseYear)> {
    let stated = release_year(name).filter(|stated| stated.is_bracketed)?;
    let (span, _) = BRACKETED_YEAR.groups(name, ["year"])?;
    let (before, after) = (&name[..span.start], &name[span.end..]);
    let is_first = !before.contains(char::is_alphanumeric);
    let title = generate_folder_identifier(if is_first { after } else { before });
    let is_short = season_mark(&title).is_none()
        && !clean_folder_name(&title).is_empty()
        && build_search_queries(&[&title]).is_empty();
    is_short.then_some((title, stated))
}

fn starts_a_date(rest: &str) -> bool {
    MONTH_AND_DAY.is_match(rest)
}

fn ends_a_range(before: &str) -> bool {
    let start = RANGE_START.groups(before, ["year"]);
    start.is_some_and(|(_, [year])| is_release_year(year))
}

/// Whether `text` numbers a season or an episode, and if so, whether it says season 1.
fn season_mark(text: &str) -> Option<bool> {
    let names = ["season", "crossed", "named", "ordinal", "han"];
    let (_, numbers) = SEASON_OR_EPISODE.groups(text, names)?;
    let number = numbers.concat();
    Some(matches!(number.trim_start_matches('0'), "1" | "一"))
}

/// How well the date of a search result fits the year in a name; the best one sorts first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum YearFit {
    Same,
    /// One year apart: films open at different times in different countries.
    Near,
    /// Any other year, or one of the two is unknown.
    Other,
}

impl YearFit {
    /// `date` starts with the year, as in `1984-12-14`.
    #[must_use]
    pub fn of(stated: Option<i64>, date: &str) -> Self {
        let released = strip(date).get(..4).and_then(parse_int);
        match stated.zip(released).map(|(a, b)| a.abs_diff(b)) {
            Some(0) => Self::Same,
            Some(1) => Self::Near,
            _ => Self::Other,
        }
    }
}
