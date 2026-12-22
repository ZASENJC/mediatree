//! The `display_title` of each folder (`database.py:938-983`, DIFF-106).

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use mt_localmeta::detect_special_parent_levels;
use mt_naming::{extract_code, is_season_folder, is_technical_tag, is_year_token};
use rusqlite::Connection;

use super::tree::FolderNode;
use super::{query_map, Param, QueryError};

/// Where a node's `display_title` comes from.
#[derive(Debug, Default)]
pub(super) struct FolderTitles {
    /// The first title in each folder that differs from the code.
    given: BTreeMap<String, Given>,
    /// For every folder that holds main movies: the title the scan took from the file names,
    /// or `None` when the movies differ or it is a real code like `ABP-123`.
    scanned: HashMap<String, Option<String>>,
}

#[derive(Debug)]
struct Given {
    title: String,
    is_series: bool,
}

struct TitleRow {
    folder: String,
    title: String,
    episode: Option<i64>,
    is_given: bool,
    is_scanned: bool,
    is_series: bool,
}

pub(super) fn load(conn: &Connection, media_root: &str) -> Result<FolderTitles, QueryError> {
    let mut titles = FolderTitles::default();
    for row in title_rows(conn, media_root)? {
        if row.is_given && !titles.given.contains_key(&row.folder) {
            let given = Given {
                title: row.title.clone(),
                is_series: row.is_series,
            };
            titles.given.insert(row.folder.clone(), given);
        }
        let title = row
            .is_scanned
            .then(|| without_episode(&row.title, row.episode));
        let shared = titles
            .scanned
            .entry(row.folder)
            .or_insert_with(|| title.map(str::to_owned));
        if shared.as_deref() != title {
            *shared = None;
        }
    }
    for shared in titles.scanned.values_mut() {
        let is_code = |title: &str| extract_code(title, false).as_deref() == Some(title);
        if shared.as_deref().is_some_and(is_code) {
            *shared = None;
        }
    }
    Ok(titles)
}

fn title_rows(conn: &Connection, media_root: &str) -> rusqlite::Result<Vec<TitleRow>> {
    let (library, params) = if media_root.is_empty() {
        ("", Vec::new())
    } else {
        ("media_root=? AND ", vec![Param::text(media_root)])
    };
    // Without a code the scan stores the title in `code` as well.
    let sql = format!(
        "SELECT folder_levels, COALESCE(title, ''), episode_number, \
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
            episode: row.get(2)?,
            is_given: row.get(3)?,
            is_scanned: row.get(4)?,
            is_series: row.get(5)?,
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

/// Fills in the titles and returns, for each node, the scanned title its whole subtree shares.
pub(super) fn assign<'a>(
    nodes: &mut [FolderNode],
    titles: &'a FolderTitles,
) -> Vec<Option<&'a str>> {
    let assign_one = |node: &mut FolderNode| {
        let below = assign(&mut node.children, titles);
        let own = titles.scanned.get(&node.path).map(Option::as_deref);
        let mut parts = own.into_iter().chain(below);
        let shared = parts
            .next()
            .flatten()
            .filter(|title| parts.all(|part| part == Some(*title)));
        node.display_title = given_title(node, &titles.given)
            .or_else(|| shared.filter(|_| is_release_name(&node.name)))
            .unwrap_or(&node.name)
            .to_owned();
        shared
    };
    nodes.iter_mut().map(assign_one).collect()
}

/// The folder's own title, the parent's, or that of the first folder below.
fn given_title<'a>(node: &FolderNode, given: &'a BTreeMap<String, Given>) -> Option<&'a str> {
    // The parent of a top-level folder is empty, which is never a key. `.` holds the movies
    // directly under the media root and is not a parent either, as in Python.
    let parent = || {
        let parent = Path::new(&node.path).parent()?.to_string_lossy();
        // A loose movie in a category folder says nothing about the folders beside it.
        given
            .get(parent.as_ref())
            .filter(|parent| parent.is_series || belongs_to_parent(&node.name))
    };
    let below = || {
        let prefix = format!("{}/", node.path);
        let (folder, title) = given.range(prefix.clone()..).next()?;
        folder.starts_with(&prefix).then_some(title)
    };
    let found = given.get(&node.path).or_else(parent).or_else(below)?;
    Some(&found.title)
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
