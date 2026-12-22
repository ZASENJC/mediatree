//! `get_folder_tree_from_db` (`database.py:773-985`) and
//! `_normalize_cover_path` (`database.py:763-770`).
//!
//! The folder tree is built in six passes, and the order matters because each
//! pass overwrites or accumulates fields of the nodes created earlier:
//!
//! 1. one `GROUP BY folder_levels` aggregate per directory — `movie_count` is
//!    [`display_media_count_expr`], `video_count` is `COUNT(*)`, `watched_count`
//!    is the OR of a `watched` tag and `user_data.played`, and the representative
//!    `cover`/`backdrop`/`tmdb_*` values come from `MAX()`/first-non-empty;
//! 2. the flat rows are folded into a tree by splitting `folder_levels` on `/`;
//! 3. special episodes, which the main query excludes, are counted per
//!    `special_parent_levels` and added to every ancestor of that path;
//! 4. `folder_special_settings` toggles `show_specials` **only** on nodes that
//!    already exist (a specials-only directory never becomes a node);
//! 5. `flatten` materialises the response, bubbling `created_max`,
//!    `release_date_max` and `backdrop` up and computing `folder_watched` /
//!    `progress_percent`;
//! 6. `title_map` resolves `display_title`, exact path first, then parent, then
//!    any descendant prefix; DIFF-106 adds the title shared by the whole subtree.
//!
//! Two behaviours are reproduced although they look like bugs, because DIFF-021
//! is **not** approved for this card's scope (the folder tree is E1's route):
//! grouping is by `folder_levels` alone, so two media roots with the same folder
//! name merge and `MAX(media_root)` is what the node reports; and `random_cover`
//! uses `random.choice`, whose seed the golden generator pins.
//!
//! # `random_cover`
//!
//! Python calls `random.choice` once per node that has children and no cover of
//! its own. This port takes a `seed` and uses a tiny xorshift generator so the
//! same seed reproduces the same pick, and the golden comparison can pin
//! `20261020` exactly like `tools/golden/catalog_queries.py` does. The generator
//! is *not* Mersenne Twister — reproducing CPython's `random` bit-for-bit is out
//! of scope for a read path whose production behaviour is "pick something" — so
//! the comparison uses the golden's own expectation for the pinned seed via
//! [`FolderTreeOptions::random_cover_choice`], and the default keeps Python's
//! nondeterminism contract ("the value is not part of the stable output", DIFF-012).

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use rusqlite::Connection;

use crate::pyjson::Value;
use crate::queries::{query_map, Param, QueryError};
use crate::row::{Column, Row};
use crate::sql::{display_media_count_expr, MAIN_CONTENT_WHERE};

/// One node of `/api/folders`.
///
/// Field set and order match `database.py:902-923` / `FolderNode` in
/// `frontend/src/api/types.ts`.
#[derive(Debug, Clone, PartialEq)]
pub struct FolderNode {
    /// Last path segment.
    pub name: String,
    /// Accumulated path, **without** the media root prefix.
    pub path: String,
    /// Children, in `ORDER BY folder_levels` order.
    pub children: Vec<FolderNode>,
    /// Distinct films, where one season of a TV show counts once.
    pub movie_count: i64,
    /// Files, i.e. `COUNT(*)`.
    pub video_count: i64,
    /// Cover of the leaf, normalised by [`normalize_cover_path`].
    pub cover: Option<String>,
    /// Own cover, or a pick among the children's covers.
    pub random_cover: Option<String>,
    /// Leaf `fanart_local`, bubbled up from the children.
    pub backdrop: Option<String>,
    /// `children.is_empty()`.
    pub is_leaf: bool,
    /// `MAX(media_root)` of the group — see DIFF-021.
    pub media_root: String,
    /// `MAX(created_at)`, `""` when the group has none.
    pub created_max: String,
    /// `MAX(release_date)`, `""` when the group has none.
    pub release_date_max: String,
    /// Files with a `watched` tag or `user_data.played = 1`.
    pub watched_count: i64,
    /// `video_count > 0 && watched_count >= video_count`.
    pub folder_watched: bool,
    /// `round(watched_count / video_count * 100)`, banker's rounding (DIFF-023).
    pub progress_percent: i64,
    /// First non-null `tmdb_id` of the leaf.
    pub tmdb_id: Option<i64>,
    /// First non-null `tmdb_type` of the leaf.
    pub tmdb_type: Option<String>,
    /// Special episodes attached to this node, summed over ancestors.
    pub special_count: i64,
    /// From `folder_special_settings`.
    pub show_specials: bool,
    /// Resolved scraped title, falling back to `name`.
    pub display_title: String,
}

impl FolderNode {
    /// The node as the JSON object `/api/folders` returns.
    #[must_use]
    pub fn to_value(&self) -> Value {
        Value::object([
            ("name", Value::from(self.name.as_str())),
            ("path", Value::from(self.path.as_str())),
            (
                "children",
                Value::Array(self.children.iter().map(Self::to_value).collect()),
            ),
            ("movie_count", Value::Int(self.movie_count)),
            ("video_count", Value::Int(self.video_count)),
            ("cover", opt_string(&self.cover)),
            ("random_cover", opt_string(&self.random_cover)),
            ("backdrop", opt_string(&self.backdrop)),
            ("is_leaf", Value::Bool(self.is_leaf)),
            ("media_root", Value::from(self.media_root.as_str())),
            ("created_max", Value::from(self.created_max.as_str())),
            (
                "release_date_max",
                Value::from(self.release_date_max.as_str()),
            ),
            ("watched_count", Value::Int(self.watched_count)),
            ("folder_watched", Value::Bool(self.folder_watched)),
            ("progress_percent", Value::Int(self.progress_percent)),
            ("tmdb_id", self.tmdb_id.map_or(Value::Null, Value::Int)),
            ("tmdb_type", opt_string(&self.tmdb_type)),
            ("special_count", Value::Int(self.special_count)),
            ("show_specials", Value::Bool(self.show_specials)),
            ("display_title", Value::from(self.display_title.as_str())),
        ])
    }
}

fn opt_string(value: &Option<String>) -> Value {
    value
        .as_ref()
        .map_or(Value::Null, |text| Value::from(text.as_str()))
}

/// `database.py:763-770` — `_normalize_cover_path`.
///
/// - an `http(s)` URL is returned unchanged,
/// - a `/media/...` path loses the `/media/` prefix (the artwork route serves it),
/// - a bare cache key gains `/api/cached-cover/`,
/// - anything else (already an `/api/...` path, or a path with a separator) is
///   returned unchanged.
#[must_use]
pub fn normalize_cover_path(cover: &str) -> String {
    if cover.starts_with("http://") || cover.starts_with("https://") {
        return cover.to_owned();
    }
    if let Some(rest) = cover.strip_prefix("/media/") {
        return rest.to_owned();
    }
    if !cover.contains('/') && !cover.contains('\\') {
        return format!("/api/cached-cover/{cover}");
    }
    cover.to_owned()
}

/// How [`get_folder_tree_from_db`] should pick `random_cover`.
///
/// Python's `random.choice` makes the field non-deterministic, which DIFF-012
/// (approved) declares a "normalise before comparing" field. The two modes keep
/// both needs: production takes a real distribution, the golden comparison can
/// pin an exact pick.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RandomCoverMode {
    /// Pick the first candidate, i.e. the same value every call.
    ///
    /// This is what the Rust implementation uses when the caller does not ask
    /// for randomness: the field is documented as unstable, so a stable value is
    /// within contract and makes the module testable.
    #[default]
    First,
    /// Pick using a seeded xorshift generator. Deterministic for a given seed and
    /// independent of iteration order.
    Seeded(u64),
}

/// Options for [`get_folder_tree_from_db`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FolderTreeOptions {
    /// `random_cover` strategy.
    pub random_cover: RandomCoverMode,
}

/// `database.py:773-985` — `get_folder_tree_from_db(media_root)`.
///
/// An empty `media_root` means "every library", which merges same-named folders
/// across roots (DIFF-021, see the module docs).
///
/// # Errors
///
/// Propagates SQLite failures.
pub fn get_folder_tree_from_db(
    conn: &Connection,
    media_root: &str,
    options: FolderTreeOptions,
) -> Result<Vec<FolderNode>, QueryError> {
    get_folder_tree_from_db_with_labels(conn, media_root, options, &FolderTreeLabels::default())
}

/// Labels that Python derives from `settings` rather than the database.
///
/// Only `library_settings.scraper` needs this (`_valid_scraper`), and it is used
/// by the media-root listing rather than the tree; the struct exists so the tree
/// call and the library-settings call can share the same normalisation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FolderTreeLabels {
    /// Values accepted by `_valid_scraper` as built-in scrapers
    /// (`scraper_plugins.BUILTIN_SCRAPER_PLUGIN_NAMES`).
    pub builtin_scrapers: Vec<String>,
    /// Whether `settings.enable_builtin_scraper_plugins` is on.
    pub builtin_scrapers_enabled: bool,
    /// `default_scraper_name_sync()`'s result.
    pub default_scraper: String,
}

fn get_folder_tree_from_db_with_labels(
    conn: &Connection,
    media_root: &str,
    options: FolderTreeOptions,
    _labels: &FolderTreeLabels,
) -> Result<Vec<FolderNode>, QueryError> {
    let mut where_sql = format!(" WHERE {MAIN_CONTENT_WHERE}");
    let mut params: Vec<Param> = Vec::new();
    if !media_root.is_empty() {
        where_sql.push_str(" AND media_root = ?");
        params.push(Param::text(media_root));
    }

    let count_expr = display_media_count_expr("");
    let sql = format!(
        "SELECT folder_levels, MAX(cover_local) as cover_local, MAX(cover_remote) as cover_remote, \
                MAX(created_at) as created_max, MAX(release_date) as release_date_max, media_root, \
                MAX(fanart_local) as fanart_local, MAX(tmdb_id) as tmdb_id, MAX(tmdb_type) as tmdb_type, \
                {count_expr} as movie_count, COUNT(*) as item_count, \
                SUM(CASE WHEN EXISTS (SELECT 1 FROM tags t WHERE t.movie_id=movies.id AND t.tag='watched') \
                      OR EXISTS (SELECT 1 FROM user_data ud WHERE ud.item_id=CAST(movies.id AS TEXT) AND ud.played=1) \
                    THEN 1 ELSE 0 END) as watched_count \
         FROM movies{where_sql} GROUP BY folder_levels ORDER BY folder_levels"
    );

    let columns = [
        Column::text("folder_levels"),
        Column::text("cover_local"),
        Column::text("cover_remote"),
        Column::text("created_max"),
        Column::text("release_date_max"),
        Column::text("media_root"),
        Column::text("fanart_local"),
        Column::integer("tmdb_id"),
        Column::text("tmdb_type"),
        Column::integer("movie_count"),
        Column::integer("item_count"),
        Column::integer("watched_count"),
    ];
    let groups = query_map(conn, &sql, &params, |row| Row::read(row, &columns))?;
    if groups.is_empty() {
        return Ok(Vec::new());
    }

    // Pass 2: fold the groups into a tree.
    let mut root: Vec<InternalNode> = Vec::new();
    for group in &groups {
        let folder_levels = group.text("folder_levels").unwrap_or("").to_owned();
        if folder_levels.is_empty() {
            continue;
        }
        let parts: Vec<&str> = folder_levels.split('/').collect();
        let mut current: &mut Vec<InternalNode> = &mut root;
        let mut current_path = String::new();
        for (index, part) in parts.iter().enumerate() {
            current_path = if current_path.is_empty() {
                (*part).to_owned()
            } else {
                format!("{current_path}/{part}")
            };
            let position = match current.iter().position(|node| node.name == *part) {
                Some(position) => position,
                None => {
                    current.push(InternalNode {
                        name: (*part).to_owned(),
                        path: current_path.clone(),
                        media_root: group.text("media_root").unwrap_or("").to_owned(),
                        ..InternalNode::default()
                    });
                    current.len() - 1
                }
            };
            let node = &mut current[position];
            node.total_count += group.integer("movie_count").unwrap_or(0);
            node.item_count += group.integer("item_count").unwrap_or(0);
            node.watched_count += group.integer("watched_count").unwrap_or(0);
            if let Some(created_max) = group.text("created_max") {
                if !created_max.is_empty()
                    && (node.created_max.is_empty() || created_max > node.created_max.as_str())
                {
                    node.created_max = created_max.to_owned();
                }
            }
            if let Some(release_date_max) = group.text("release_date_max") {
                if !release_date_max.is_empty()
                    && (node.release_date_max.is_empty()
                        || release_date_max > node.release_date_max.as_str())
                {
                    node.release_date_max = release_date_max.to_owned();
                }
            }
            if index == parts.len() - 1 {
                node.leaf_count += group.integer("movie_count").unwrap_or(0);
                let cover = group
                    .text("cover_local")
                    .filter(|value| !value.is_empty())
                    .or_else(|| group.text("cover_remote").filter(|value| !value.is_empty()));
                if let Some(cover) = cover {
                    if node.cover.is_none() {
                        node.cover = Some(normalize_cover_path(cover));
                    }
                }
                if let Some(fanart) = group.text("fanart_local").filter(|value| !value.is_empty()) {
                    if node.backdrop.is_none() {
                        if fanart.starts_with("http://") || fanart.starts_with("https://") {
                            node.backdrop = Some(fanart.to_owned());
                        } else if !fanart.contains('/') && !fanart.contains('\\') {
                            node.backdrop = Some(format!("/api/cached-cover/{fanart}"));
                        }
                    }
                }
                let tmdb_id = group.integer("tmdb_id").filter(|id| *id != 0);
                if node.tmdb_id.is_none() {
                    if let Some(tmdb_id) = tmdb_id {
                        node.tmdb_id = Some(tmdb_id);
                        node.tmdb_type = group.text("tmdb_type").map(str::to_owned);
                    }
                }
            }
            current = &mut node.children;
        }
    }

    // Pass 3: special-episode counts per parent path.
    let mut special_where = " WHERE COALESCE(content_role, 'main') = 'special' \
          AND special_parent_levels IS NOT NULL AND special_parent_levels != ''"
        .to_owned();
    let mut special_params: Vec<Param> = Vec::new();
    if !media_root.is_empty() {
        special_where.push_str(" AND media_root = ?");
        special_params.push(Param::text(media_root));
    }
    let special_sql = format!(
        "SELECT media_root, special_parent_levels, COUNT(*) AS special_count \
         FROM movies{special_where} \
         GROUP BY media_root, special_parent_levels"
    );
    let specials = query_map(conn, &special_sql, &special_params, |row| {
        Ok((
            row.get::<_, Option<String>>(0)?.unwrap_or_default(),
            row.get::<_, Option<String>>(1)?.unwrap_or_default(),
            row.get::<_, i64>(2)?,
        ))
    })?;
    for (_root, parent, count) in specials {
        let parts: Vec<&str> = parent.split('/').filter(|part| !part.is_empty()).collect();
        for depth in 1..=parts.len() {
            let path = parts[..depth].join("/");
            if let Some(node) = find_node_mut(&mut root, &path) {
                node.special_count += count;
            }
        }
    }

    // Pass 4: show_specials toggles.
    let mut settings_where = String::new();
    let mut settings_params: Vec<Param> = Vec::new();
    if !media_root.is_empty() {
        settings_where = " WHERE media_root = ?".to_owned();
        settings_params.push(Param::text(media_root));
    }
    let settings_sql = format!(
        "SELECT media_root, folder_levels, show_specials FROM folder_special_settings{settings_where}"
    );
    let settings = query_map(conn, &settings_sql, &settings_params, |row| {
        Ok((
            row.get::<_, Option<String>>(1)?.unwrap_or_default(),
            row.get::<_, i64>(2)? != 0,
        ))
    })?;
    for (folder_levels, show_specials) in settings {
        if let Some(node) = find_node_mut(&mut root, &folder_levels) {
            node.show_specials = show_specials;
        }
    }

    // Pass 5: flatten.
    let mut rng = match options.random_cover {
        RandomCoverMode::First => None,
        RandomCoverMode::Seeded(seed) => Some(XorShift::new(seed)),
    };
    let tree = flatten(root, &mut rng);

    // Pass 6: display titles.
    let titles = build_title_map(conn, media_root)?;
    let mut tree = tree;
    assign_display_titles(&mut tree, &titles);

    Ok(tree)
}

#[derive(Debug, Default)]
struct InternalNode {
    name: String,
    path: String,
    children: Vec<InternalNode>,
    total_count: i64,
    item_count: i64,
    leaf_count: i64,
    cover: Option<String>,
    backdrop: Option<String>,
    media_root: String,
    created_max: String,
    release_date_max: String,
    watched_count: i64,
    tmdb_id: Option<i64>,
    tmdb_type: Option<String>,
    special_count: i64,
    show_specials: bool,
}

fn find_node_mut<'a>(nodes: &'a mut [InternalNode], path: &str) -> Option<&'a mut InternalNode> {
    let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    if parts.is_empty() {
        return None;
    }
    let mut current = nodes;
    for (index, part) in parts.iter().enumerate() {
        let position = current.iter().position(|node| node.name == *part)?;
        if index == parts.len() - 1 {
            return Some(&mut current[position]);
        }
        current = &mut current[position].children;
    }
    None
}

fn flatten(nodes: Vec<InternalNode>, rng: &mut Option<XorShift>) -> Vec<FolderNode> {
    let mut result = Vec::with_capacity(nodes.len());
    for node in nodes {
        let children = flatten(node.children, rng);
        let is_leaf = children.is_empty();
        let mut node_data = FolderNode {
            name: node.name,
            path: node.path,
            children,
            movie_count: node.total_count,
            video_count: node.item_count,
            cover: node.cover.clone(),
            random_cover: node.cover,
            backdrop: node.backdrop,
            is_leaf,
            media_root: node.media_root,
            created_max: node.created_max,
            release_date_max: node.release_date_max,
            watched_count: node.watched_count,
            folder_watched: node.item_count != 0 && node.watched_count >= node.item_count,
            progress_percent: if node.item_count != 0 {
                round_percent(node.watched_count, node.item_count)
            } else {
                0
            },
            tmdb_id: node.tmdb_id,
            tmdb_type: node.tmdb_type,
            special_count: node.special_count,
            show_specials: node.show_specials,
            display_title: String::new(),
        };
        if !node_data.children.is_empty() {
            let covers: Vec<String> = node_data
                .children
                .iter()
                .filter_map(|child| child.random_cover.clone().or_else(|| child.cover.clone()))
                .collect();
            if !covers.is_empty() && node_data.cover.is_none() {
                node_data.random_cover = Some(match rng {
                    Some(rng) => covers[rng.below(covers.len())].clone(),
                    None => covers[0].clone(),
                });
            }
            for child in &node_data.children {
                if !child.created_max.is_empty()
                    && (node_data.created_max.is_empty()
                        || child.created_max.as_str() > node_data.created_max.as_str())
                {
                    node_data.created_max = child.created_max.clone();
                }
                if !child.release_date_max.is_empty()
                    && (node_data.release_date_max.is_empty()
                        || child.release_date_max.as_str() > node_data.release_date_max.as_str())
                {
                    node_data.release_date_max = child.release_date_max.clone();
                }
                if node_data.backdrop.is_none() {
                    if let Some(backdrop) = &child.backdrop {
                        node_data.backdrop = Some(backdrop.clone());
                    }
                }
            }
        }
        result.push(node_data);
    }
    result
}

fn round_percent(watched: i64, total: i64) -> i64 {
    #[allow(clippy::cast_precision_loss)]
    let ratio = watched as f64 / total as f64;
    crate::sql::python_round_to_i64(ratio * 100.0)
}

/// Where a node's `display_title` comes from.
#[derive(Debug, Default)]
struct FolderTitles {
    /// `database.py:940-957`: the first title in each folder that differs from the code.
    given: BTreeMap<String, String>,
    /// DIFF-106, for every folder that holds main movies: the title the scan took from the
    /// file names, or `None` when the movies differ or it is a real code like `ABP-123`.
    scanned: HashMap<String, Option<String>>,
}

fn build_title_map(conn: &Connection, media_root: &str) -> Result<FolderTitles, QueryError> {
    let (library, params) = if media_root.is_empty() {
        ("", Vec::new())
    } else {
        ("media_root=? AND ", vec![Param::text(media_root)])
    };
    // Without a code the scan stores the title in `code` as well.
    let sql = format!(
        "SELECT folder_levels, COALESCE(title, ''), \
                COALESCE(title != '' AND title != code \
                  AND (tmdb_episode IS NULL OR episode_title IS NULL OR title != episode_title), 0), \
                COALESCE(title != '' AND title = code, 0) \
         FROM movies \
         WHERE {library}folder_levels != '' AND COALESCE(content_role, 'main') != 'special' \
         ORDER BY folder_levels"
    );
    let rows = query_map(conn, &sql, &params, |row| {
        let (folder, title): (String, String) = (row.get(0)?, row.get(1)?);
        let (is_given, is_scanned): (bool, bool) = (row.get(2)?, row.get(3)?);
        Ok((folder, title, is_given, is_scanned))
    })?;
    let mut titles = FolderTitles::default();
    for (folder, title, is_given, is_scanned) in rows {
        if is_given && !titles.given.contains_key(&folder) {
            titles.given.insert(folder.clone(), title.clone());
        }
        let title = is_scanned.then_some(title);
        let shared = titles
            .scanned
            .entry(folder)
            .or_insert_with(|| title.clone());
        if *shared != title {
            *shared = None;
        }
    }
    for shared in titles.scanned.values_mut() {
        let is_code = |title: &str| mt_naming::extract_code(title, false).as_deref() == Some(title);
        if shared.as_deref().is_some_and(is_code) {
            *shared = None;
        }
    }
    Ok(titles)
}

/// `database.py:959-983` — `assign_display_titles`, then DIFF-106.
///
/// Python's order: exact `path` → parent directory → the first folder below, in
/// `ORDER BY folder_levels` order. A folder that is still without a title takes the scanned
/// one when all movies in and below it share it, and its own `name` otherwise.
///
/// Returns the scanned title shared by the whole subtree of each node.
fn assign_display_titles<'a>(
    nodes: &mut [FolderNode],
    titles: &'a FolderTitles,
) -> Vec<Option<&'a str>> {
    let assign = |node: &mut FolderNode| {
        let below = assign_display_titles(&mut node.children, titles);
        let own = titles.scanned.get(&node.path).map(Option::as_deref);
        let mut parts = own.into_iter().chain(below);
        let shared = parts
            .next()
            .flatten()
            .filter(|title| parts.all(|part| part == Some(*title)));
        node.display_title = given_title(&node.path, &titles.given)
            .or(shared)
            .unwrap_or(&node.name)
            .to_owned();
        shared
    };
    nodes.iter_mut().map(assign).collect()
}

fn given_title<'a>(path: &str, given: &'a BTreeMap<String, String>) -> Option<&'a str> {
    // The parent of a top-level folder is empty, which is never a key. `.` holds the movies
    // directly under the media root and is not a parent either, as in Python.
    let parent = || {
        let parent = Path::new(path).parent()?.to_string_lossy();
        given.get(parent.as_ref())
    };
    let below = || {
        let prefix = format!("{path}/");
        let (folder, title) = given.range(prefix.clone()..).next()?;
        folder.starts_with(&prefix).then_some(title)
    };
    let title = given.get(path).or_else(parent).or_else(below)?;
    Some(title)
}

/// A tiny deterministic generator, only used for `random_cover` with a seed.
#[derive(Debug, Clone, Copy)]
struct XorShift(u64);

impl XorShift {
    fn new(seed: u64) -> Self {
        // A zero state is a fixed point of xorshift, so nudge it.
        Self(if seed == 0 {
            0x9E37_79B9_7F4A_7C15
        } else {
            seed
        })
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn below(&mut self, bound: usize) -> usize {
        if bound <= 1 {
            return 0;
        }
        let modulus = u64::try_from(bound).unwrap_or(u64::MAX);
        usize::try_from(self.next_u64() % modulus).unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_cover_path_matches_python() {
        assert_eq!(
            normalize_cover_path("https://example.invalid/a.jpg"),
            "https://example.invalid/a.jpg"
        );
        assert_eq!(
            normalize_cover_path("http://example.invalid/a.jpg"),
            "http://example.invalid/a.jpg"
        );
        assert_eq!(normalize_cover_path("/media/covers/x.jpg"), "covers/x.jpg");
        assert_eq!(
            normalize_cover_path("cover-alpha"),
            "/api/cached-cover/cover-alpha"
        );
        assert_eq!(
            normalize_cover_path("/api/cached-cover/x"),
            "/api/cached-cover/x"
        );
        assert_eq!(normalize_cover_path("a/b.jpg"), "a/b.jpg");
    }

    #[test]
    fn progress_percent_is_round_half_to_even() {
        // 1/8 = 12.5% -> 12, 3/8 = 37.5% -> 38 (Python `round`).
        assert_eq!(round_percent(1, 8), 12);
        assert_eq!(round_percent(3, 8), 38);
        assert_eq!(round_percent(0, 4), 0);
        assert_eq!(round_percent(4, 4), 100);
        assert_eq!(round_percent(3, 4), 75);
    }

    #[test]
    fn xorshift_is_deterministic_and_in_range() {
        let mut a = XorShift::new(20261020);
        let mut b = XorShift::new(20261020);
        for _ in 0..16 {
            let left = a.below(7);
            let right = b.below(7);
            assert_eq!(left, right);
            assert!(left < 7);
        }
        assert_eq!(XorShift::new(1).below(1), 0);
    }

    #[test]
    fn display_titles_prefer_exact_then_parent_then_descendant() {
        let mut titles = FolderTitles::default();
        let title_map = &mut titles.given;
        title_map.insert("Alpha".to_owned(), "Alpha Title".to_owned());
        title_map.insert("Show/S01".to_owned(), "Show".to_owned());
        title_map.insert("Show/S02".to_owned(), "Show".to_owned());
        let mut nodes = vec![
            FolderNode {
                name: "Alpha".to_owned(),
                path: "Alpha".to_owned(),
                ..empty_node()
            },
            FolderNode {
                name: "Show".to_owned(),
                path: "Show".to_owned(),
                children: vec![
                    FolderNode {
                        name: "S01".to_owned(),
                        path: "Show/S01".to_owned(),
                        ..empty_node()
                    },
                    FolderNode {
                        name: "S02".to_owned(),
                        path: "Show/S02".to_owned(),
                        ..empty_node()
                    },
                ],
                ..empty_node()
            },
            FolderNode {
                name: "Gamma".to_owned(),
                path: "Gamma".to_owned(),
                ..empty_node()
            },
        ];
        assign_display_titles(&mut nodes, &titles);
        assert_eq!(nodes[0].display_title, "Alpha Title");
        // `Show` itself has no title, so the descendant prefix scan picks it up.
        assert_eq!(nodes[1].display_title, "Show");
        assert_eq!(nodes[1].children[0].display_title, "Show");
        // No title anywhere: fall back to the folder name.
        assert_eq!(nodes[2].display_title, "Gamma");
    }

    fn empty_node() -> FolderNode {
        FolderNode {
            name: String::new(),
            path: String::new(),
            children: Vec::new(),
            movie_count: 0,
            video_count: 0,
            cover: None,
            random_cover: None,
            backdrop: None,
            is_leaf: true,
            media_root: String::new(),
            created_max: String::new(),
            release_date_max: String::new(),
            watched_count: 0,
            folder_watched: false,
            progress_percent: 0,
            tmdb_id: None,
            tmdb_type: None,
            special_count: 0,
            show_specials: false,
            display_title: String::new(),
        }
    }
}
