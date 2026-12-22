//! The `display_title` of each folder (`database.py:938-983`, DIFF-106).

use std::collections::HashMap;
use std::path::Path;

use mt_localmeta::detect_special_parent_levels;
use mt_naming::{extract_code, is_season_folder, is_technical_tag, is_year_token};
use rusqlite::Connection;

use super::tree::FolderNode;
use super::{query_map, Param, QueryError};

/// What the main movies directly in each folder say, by folder path.
#[derive(Debug, Default)]
pub(super) struct FolderTitles(HashMap<String, Folder>);

#[derive(Debug)]
struct Folder {
    given: Option<Given>,
    /// The title the scan took from the file names, or `None` when the movies differ or it is
    /// a real code like `ABP-123`.
    scanned: Option<String>,
}

/// The movies have titles that differ from their codes.
#[derive(Debug)]
struct Given {
    /// `None` when they are different movies.
    title: Option<String>,
    is_series: bool,
}

struct TitleRow {
    folder: String,
    title: String,
    code: String,
    episode: Option<i64>,
    is_given: bool,
    is_scanned: bool,
    is_series: bool,
}

impl TitleRow {
    /// Without a real code this is the title the scan took from the file name.
    fn work(&self) -> &str {
        without_episode(&self.code, self.episode)
    }
}

pub(super) fn load(conn: &Connection, media_root: &str) -> Result<FolderTitles, QueryError> {
    let rows = title_rows(conn, media_root)?;
    let folders = rows
        .chunk_by(|row, next| row.folder == next.folder)
        .map(|rows| {
            let folder = Folder {
                given: given(rows),
                scanned: scanned(rows),
            };
            (rows[0].folder.clone(), folder)
        });
    Ok(FolderTitles(folders.collect()))
}

fn given(rows: &[TitleRow]) -> Option<Given> {
    let given = || rows.iter().filter(|row| row.is_given);
    let first = given().next()?;
    // An episode without a match does not count against the matched ones of the same series.
    let is_same = |row: &TitleRow| {
        if row.is_scanned {
            given().any(|other| other.work() == row.work())
        } else {
            !row.is_given || row.title == first.title
        }
    };
    Some(Given {
        title: rows.iter().all(is_same).then(|| first.title.clone()),
        is_series: first.is_series,
    })
}

fn scanned(rows: &[TitleRow]) -> Option<String> {
    let title = common(rows.iter().map(|row| row.is_scanned.then(|| row.work())))?;
    let is_code = extract_code(title, false).as_deref() == Some(title);
    (!is_code).then(|| title.to_owned())
}

/// The title all of them have.
fn common<'a>(mut titles: impl Iterator<Item = Option<&'a str>>) -> Option<&'a str> {
    let first = titles.next()??;
    titles.all(|title| title == Some(first)).then_some(first)
}

fn title_rows(conn: &Connection, media_root: &str) -> rusqlite::Result<Vec<TitleRow>> {
    let (library, params) = if media_root.is_empty() {
        ("", Vec::new())
    } else {
        ("media_root=? AND ", vec![Param::text(media_root)])
    };
    // Without a code the scan stores the title in `code` as well.
    let sql = format!(
        "SELECT folder_levels, COALESCE(title, ''), COALESCE(code, ''), episode_number, \
                COALESCE(title != '' AND title != code \
                  AND (tmdb_episode IS NULL OR episode_title IS NULL OR title != episode_title), 0), \
                COALESCE(title != '' AND title = code, 0), \
                COALESCE(NULLIF(tmdb_type, '') = 'tv', episode_number IS NOT NULL) \
         FROM movies \
         WHERE {library}folder_levels != '' AND COALESCE(content_role, 'main') != 'special' \
         ORDER BY folder_levels"
    );
    query_map(conn, &sql, &params, |row| {
        Ok(TitleRow {
            folder: row.get(0)?,
            title: row.get(1)?,
            code: row.get(2)?,
            episode: row.get(3)?,
            is_given: row.get(4)?,
            is_scanned: row.get(5)?,
            is_series: row.get(6)?,
        })
    })
}

/// Drops the end of `Frieren - 05` and `Frieren - 05v2`.
///
/// For this style the scan leaves the number in the title and `episode_number` empty. When it
/// did find a number, only that one is dropped.
fn without_episode(title: &str, episode: Option<i64>) -> &str {
    let Some((series, last)) = title.rsplit_once(" - ") else {
        return title;
    };
    let digits = last
        .strip_suffix(|c: char| c.is_ascii_digit())
        .and_then(|rest| rest.strip_suffix(['v', 'V']))
        .unwrap_or(last);
    let is_number = (1..=4).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit());
    let is_found = episode.is_none_or(|episode| digits.parse() == Ok(episode));
    if is_number && is_found && !is_year_token(digits) {
        series
    } else {
        title
    }
}

/// The title of a folder, which the folder above may use as well.
#[derive(Clone, Copy)]
pub(super) struct Found<'a> {
    given: Option<&'a str>,
    /// The scanned title, when the whole subtree shares it.
    scanned: Option<&'a str>,
}

/// Fills in `display_title` for the nodes and everything below.
pub(super) fn assign<'a>(nodes: &mut [FolderNode], titles: &'a FolderTitles) -> Vec<Found<'a>> {
    let assign_one = |node: &mut FolderNode| {
        let below = assign(&mut node.children, titles);
        let own = titles.0.get(&node.path).map(|own| own.scanned.as_deref());
        let found = Found {
            given: given_title(node, titles, &below),
            scanned: common(
                own.into_iter()
                    .chain(below.iter().map(|child| child.scanned)),
            ),
        };
        let scanned = || found.scanned.filter(|_| is_release_name(&node.name));
        let title = found.given.or_else(scanned).unwrap_or(&node.name);
        node.display_title = title.to_owned();
        found
    };
    nodes.iter_mut().map(assign_one).collect()
}

/// The folder's own title, the parent's, or one from below, as in Python. But the title of one
/// movie does not name a category: `Movies` keeps its name, and so do the folders beside a
/// loose movie.
fn given_title<'a>(
    node: &FolderNode,
    titles: &'a FolderTitles,
    below: &[Found<'a>],
) -> Option<&'a str> {
    let own = titles.0.get(&node.path);
    let is_category = node
        .children
        .iter()
        .any(|child| !belongs_to_parent(&child.name));
    if let Some(given) = own.and_then(|own| own.given.as_ref()) {
        return given.title.as_deref().filter(|_| !is_category);
    }
    // The parent of a top-level folder is empty, which is never a key. `.` holds the movies
    // directly under the media root and is not a parent either, as in Python.
    let parent = || {
        let parent = Path::new(&node.path).parent()?.to_string_lossy();
        let given = titles.0.get(parent.as_ref())?.given.as_ref()?;
        let applies = given.is_series || belongs_to_parent(&node.name);
        given.title.as_deref().filter(|_| applies)
    };
    parent().or_else(|| {
        let below = below.iter().map(|child| child.given);
        if !is_category {
            below.flatten().next()
        } else if own.is_none() {
            common(below)
        } else {
            None
        }
    })
}

/// Whether the folder is a season or holds extras, so its name alone says too little.
fn belongs_to_parent(name: &str) -> bool {
    is_season_folder(name) || detect_special_parent_levels(name).as_deref() == Some("")
}

/// Whether the name starts with a release group or has a tag such as `1080p` or `x265`.
fn is_release_name(name: &str) -> bool {
    let group = name
        .trim_start()
        .strip_prefix(['[', '【'])
        .and_then(|name| name.split_once([']', '】']))
        .filter(|(_, rest)| !rest.trim().is_empty());
    // `[tmdbid=…] Dune`, `[2021] Dune` and `[03] Dune` were named by a person.
    let is_group =
        |body: &str| body.chars().any(char::is_alphabetic) && !body.to_lowercase().contains("mdb");
    if group.is_some_and(|(body, _)| is_group(body)) {
        return true;
    }
    // Tags without two digits are also ordinary folder names: `4K`, `Netflix`, `Opus`.
    name.split(|c: char| !c.is_alphanumeric())
        .any(|word| word.bytes().filter(u8::is_ascii_digit).count() >= 2 && is_technical_tag(word))
}

#[cfg(test)]
mod tests {
    use super::{is_release_name, without_episode};

    // DIFF-106
    #[test]
    fn only_a_separate_number_at_the_end_is_an_episode() {
        for (title, episode, expected) in [
            ("Sousou no Frieren - 01", None, "Sousou no Frieren"),
            ("Sousou no Frieren - 12v2", None, "Sousou no Frieren"),
            ("Mob Psycho 100 - 03", None, "Mob Psycho 100"),
            ("86 - 01", None, "86"),
            ("One Piece - 1071", Some(1071), "One Piece"),
            ("Mob Psycho 100", None, "Mob Psycho 100"),
            ("Mob Psycho 100", Some(100), "Mob Psycho 100"),
            ("86", Some(86), "86"),
            ("Apollo - 13", Some(2), "Apollo - 13"),
            ("Blade Runner - 2049", None, "Blade Runner - 2049"),
            ("Frieren - OVA", None, "Frieren - OVA"),
            ("Frieren - v2", None, "Frieren - v2"),
        ] {
            assert_eq!(without_episode(title, episode), expected, "{title}");
        }
    }

    // DIFF-106
    #[test]
    fn a_release_name_has_a_group_or_a_tag() {
        for name in [
            "[ANi] Sousou no Frieren - 01 [1080P][Baha][WEB-DL][AAC AVC][CHT]",
            "[VCB-Studio] Hyouka",
            "【喵萌奶茶】葬送的芙莉莲",
            "Hyouka [Ma10p_1080p]",
            "Interstellar.2014.1080p.BluRay.x264-GRP",
            "Dune.Part.Two.2024.UHD.x265-GROUP",
            "[tmdbid=438631] Dune.2021.2160p",
        ] {
            assert!(is_release_name(name), "{name}");
        }
        for name in [
            "沙丘 Dune (2021)",
            "2021",
            "正常子目录",
            ".hidden",
            "__MACOSX",
            ".",
            "Season 1",
            "Mob Psycho 100",
            "Area 5.1",
            "沙丘 [tmdbid=438631]",
            "[tmdbid=438631] 沙丘",
            "Dune {tmdb-438631}",
            "[2021] 沙丘",
            "(2021) 沙丘",
            "[03] 沙丘",
            "[ANi]",
            "[ANi]\u{3000}",
            "[未闭合",
            "4K",
            "4K 电影",
            "Netflix",
            "Mr. Holland's Opus (1995)",
        ] {
            assert!(!is_release_name(name), "{name}");
        }
    }
}
