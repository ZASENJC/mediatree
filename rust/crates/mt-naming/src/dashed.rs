//! Episodes written as ` - 05` (DIFF-116), the way most anime releases do. Python does not
//! know them.

use std::ops::Range;

use crate::anime::{
    bracket_body, episode_label, is_technical_tag, is_year_token, marked_episode, valid_episode,
    BRACKET, INLINE_TECHNICAL, LEADING_GROUP,
};
use crate::py::parse_int;
use crate::py_regex;

py_regex! {
    GROUP = r"^\s*[\[【](?P<name>[^\]】=]{1,80})[\]】]";
    RESOLUTION = r"(?i)\b\d{3,4}p\b";
    PICTURE_SIZE = r"\b\d{3,4}x\d{3,4}\b";
    // `05`, `05v2`, `12.5` and `01-02`.
    NUMBER = concat!(
        r"[\s_]+[-–—][\s_]+\d{1,4}(?:\.5)?(?:v\d)?(?:-\d{1,4})?",
        r"(?P<ahead>(?m:$)|[\s_\[(【（])",
    );
    NAME_ENDS = r"(?i)^[\s_]*(?:(?m:$)|[\[(【（]|(?:END|FIN)\b)";
    EPISODE_TITLE = r"^[\s_]*[-–—][\s_]";
    SEASON = concat!(
        r"(?i)[\s_]+(?:S(\d{1,2})|Season[\s_]*(\d{1,2})|(\d{1,2})(?:st|nd|rd|th)[\s_]+Season",
        r"|第\s*(\d{1,2}|[一二三四五六七八九十])\s*[季期])(?m:$)",
    );
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DashedEpisode {
    /// Where the title is, without the release group and the season.
    pub title: Range<usize>,
    /// Where the number ends.
    pub end: usize,
    pub season: Option<i64>,
    /// `None` when it is no whole number from 1 on: 12.5 is not episode 12.
    pub number: Option<u32>,
    pub label: String,
}

/// The episode of `[Group] Title S2 - 05v2 [1080p][5A1B2C3D]`; `name` has no extension.
///
/// Only a release group or a technical tag shows that the number is an episode, not a part
/// of the title as in `Apollo - 13`. Episodes with a marker or in brackets come first.
pub(crate) fn dashed_episode(name: &str) -> Option<DashedEpisode> {
    let start = LEADING_GROUP.find(name).map_or(0, |group| group.end);
    let text = &name[start..];
    let has_group = has_release_group(name);
    if !(has_group || has_tag(name)) || !NUMBER.is_match(text) {
        return None;
    }
    // `848x480` looks like season 848.
    if marked_episode(&PICTURE_SIZE.sub(text, " ")).is_some() {
        return None;
    }
    let span = find_number(text, has_group)?;
    let (value, is_half) = read_number(&text[span.clone()])?;
    let whole = (!is_half).then_some(value).and_then(valid_episode);
    let before = &text[..span.start];
    let season = SEASON.find(before);
    Some(DashedEpisode {
        title: start..start + season.as_ref().map_or(span.start, |season| season.start),
        end: start + span.end,
        season: season.and_then(|season| read_season(&before[season])),
        number: whole,
        label: match whole {
            Some(_) => episode_label(whole),
            None => format!("EP{value:02}{}", if is_half { ".5" } else { "" }),
        },
    })
}

fn has_release_group(name: &str) -> bool {
    GROUP.groups(name, ["name"]).is_some_and(|(_, [group])| {
        group.chars().any(char::is_alphabetic) && !has_tag(group) && !is_technical_tag(group)
    })
}

fn has_tag(text: &str) -> bool {
    let mut brackets = BRACKET.find_all(text).into_iter();
    INLINE_TECHNICAL.is_match(text)
        || RESOLUTION.is_match(text)
        || brackets.any(|span| is_technical_tag(bracket_body(&text[span])))
}

/// The last number right before the tags. After a release group also the first one before
/// an episode title.
fn find_number(text: &str, has_group: bool) -> Option<Range<usize>> {
    let mut before_tags = None;
    let mut before_title = None;
    for span in NUMBER.find_all(text) {
        let Some((value, _)) = read_number(&text[span.clone()]) else {
            continue;
        };
        let rest = &text[span.end..];
        let has_title = text[..span.start].chars().any(char::is_alphanumeric);
        if !has_title || is_part_of_title(value, rest, has_group) {
            continue;
        }
        // Sequels are written as `Title - 2`.
        let is_padded = digits(&text[span.clone()]).chars().count() >= 2;
        if NAME_ENDS.is_match(rest) || starts_with_tag(rest) {
            if has_group || is_padded {
                before_tags = Some(span);
            }
        } else if has_group && (is_padded || EPISODE_TITLE.is_match(rest)) {
            before_title.get_or_insert(span);
        }
    }
    before_tags.or(before_title)
}

/// `Blade Runner - 2049`, and `Apollo - 13` when its year follows. The few series with more
/// than 1887 episodes lose out, as they do in brackets.
fn is_part_of_title(value: i64, rest: &str, has_group: bool) -> bool {
    let mut brackets = BRACKET.find_all(rest).into_iter();
    (1888..=2099).contains(&value)
        || (value > 2099 && !has_group)
        || brackets.any(|span| is_year_token(bracket_body(&rest[span])))
}

fn starts_with_tag(rest: &str) -> bool {
    let rest = rest.trim_start_matches([' ', '_']);
    let mut tags = [&INLINE_TECHNICAL, &RESOLUTION].into_iter();
    tags.any(|tag| tag.find(rest).is_some_and(|span| span.start == 0))
}

fn digits(number: &str) -> &str {
    let number = number.trim_start_matches(|c: char| !c.is_numeric());
    let end = number.find(['.', 'v', '-']).unwrap_or(number.len());
    &number[..end]
}

/// The value of a match of `NUMBER`, and whether `.5` follows.
fn read_number(number: &str) -> Option<(i64, bool)> {
    Some((parse_int(digits(number))?, number.contains(".5")))
}

fn read_season(season: &str) -> Option<i64> {
    season_number(SEASON.first_group(season)?)
}

/// `2` or `二`.
pub(crate) fn season_number(written: &str) -> Option<i64> {
    parse_int(written).or_else(|| {
        let index = "一二三四五六七八九十"
            .chars()
            .position(|c| written.starts_with(c))?;
        i64::try_from(index + 1).ok()
    })
}
