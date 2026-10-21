//! `/api/folders` under DIFF-021: one subtree per library, never a merged one.
//!
//! # The defect
//!
//! `database.get_folder_tree_from_db()` groups by `folder_levels` **alone** and
//! reports `MAX(media_root)` as the node's root (`database.py:783-791`). Two
//! libraries that both contain `Show` therefore collapse into one node whose
//! counts are the sum of both libraries, and whose (and whose children's)
//! `media_root` is whichever string sorts last. The golden
//! `folder_tree_all.json` records exactly that: `Show` reports
//! `movie_count=4, video_count=5, special_count=3` while `/media/library` alone
//! holds `3/4/2`, and its child `S01` claims `media_root=/media/library2`.
//!
//! # The fix, and why it is shaped this way
//!
//! DIFF-021 (approved) says "aggregate by `(media_root, folder_levels)`; when
//! `media_root` is absent, group by library or make the library the root node".
//! Those are two different responses, and the choice between them is a product
//! decision, not a formatting one:
//!
//! * **one library** → the flat tree, byte-identical to Python. This is the
//!   common case (a single mounted library) and keeping it identical is what lets
//!   the whole frontend stay untouched.
//! * **more than one library** → one wrapper node per library, whose children are
//!   that library's own subtree. The wrapper's `path`/`name` is the library's
//!   directory name and its `media_root` is the library root, so the frontend can
//!   still tell two same-named folders apart (`Home.tsx` already keys folder
//!   state by `media_root::path`).
//!
//! Children keep the **un-prefixed** path Python gives them (`Show/S01`, not
//! `library/Show/S01`), because `/api/movies?folder=` matches `folder_levels`
//! which never contains the root. Prefixing would break every folder link.
//!
//! # Which roots are iterated
//!
//! The roots come from the filesystem (`settings.get_all_media_roots()`), and
//! fall back to the distinct `media_root` values in the database when the base
//! directory is missing. The fallback matters for two reasons: a misconfigured
//! `MT_MEDIA_ROOT` must not make every library disappear (Python still returns
//! the merged tree in that case), and a test can drive the multi-library path
//! without creating `/media/library` on the build machine.
//!
//! Rows whose `media_root` is `''` are legacy (DIFF-009 deletes them on the next
//! startup scan) and are not part of any library, so they no longer appear as a
//! top-level node. The golden `folder_tree_all.json` includes an `Orphan` node
//! for exactly such a row; dropping it is part of DIFF-021's "one node per
//! library" answer and is recorded in `lanes/E/E1a.md`.

use std::collections::BTreeSet;

use mt_store::pyjson::Value;
use mt_store::queries::{get_folder_tree_from_db, FolderNode, FolderTreeOptions, RandomCoverMode};
use mt_store::readonly::ReadOnlyStore;

use crate::failure::Failure;

/// How the folder tree handles multiple libraries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TreeShape {
    /// No library has any folder: `{"tree": []}`.
    Empty,
    /// One library (or an explicit `media_root`): Python's flat list.
    Flat,
    /// Several libraries: one wrapper node each.
    Grouped,
}

/// Builds the `tree` array `/api/folders` returns.
///
/// `explicit_root` is the `media_root` query parameter: when it is non-empty the
/// answer is Python's flat tree for that root, unchanged (DIFF-021 only governs
/// the aggregated case).
///
/// # Errors
///
/// [`Failure::Internal`] for any storage error.
pub fn folder_tree(
    store: &ReadOnlyStore,
    explicit_root: &str,
    library_roots: &[String],
) -> Result<(Vec<FolderNode>, TreeShape), Failure> {
    let options = FolderTreeOptions {
        // DIFF-012: `random_cover` is `random.choice` in Python and is
        // normalised out of every comparison. Picking the first candidate keeps
        // the value deterministic without changing the field's contract ("a
        // cover that represents the folder").
        random_cover: RandomCoverMode::First,
    };

    if !explicit_root.is_empty() {
        let nodes = get_folder_tree_from_db(store.connection(), explicit_root, options).map_err(
            |error| {
                tracing::error!(error = %error, root = explicit_root, "folder tree query failed");
                Failure::internal()
            },
        )?;
        let shape = if nodes.is_empty() {
            TreeShape::Empty
        } else {
            TreeShape::Flat
        };
        return Ok((nodes, shape));
    }

    let roots = effective_roots(store, library_roots)?;
    // Build every library's subtree first: DIFF-021 decides the *shape* by how many
    // libraries actually have content, not by how many are configured. A configured
    // but empty library must not turn a single-library install into a nested tree,
    // because that would change the response for every existing user the moment a
    // stale mount is still listed by the filesystem walk.
    let mut subtrees: Vec<(String, Vec<FolderNode>)> = Vec::with_capacity(roots.len());
    for root in &roots {
        let children = get_folder_tree_from_db(store.connection(), root, options)
            .map_err(internal("folder tree query failed"))?;
        if children.is_empty() {
            tracing::debug!(library = root.as_str(), "library has no main-content rows");
            continue;
        }
        subtrees.push((root.clone(), children));
    }

    match subtrees.len() {
        0 => Ok((Vec::new(), TreeShape::Empty)),
        1 => {
            // One populated library: Python's flat answer, byte-identical. This is
            // the shape almost every install has, which is why it must not change.
            let (_, nodes) = subtrees.remove(0);
            Ok((nodes, TreeShape::Flat))
        }
        _ => {
            let forest: Vec<FolderNode> = subtrees
                .into_iter()
                .map(|(root, children)| library_node(&root, children))
                .collect();
            Ok((forest, TreeShape::Grouped))
        }
    }
}

fn internal(message: &'static str) -> impl Fn(mt_store::queries::QueryError) -> Failure + Copy {
    move |error| {
        tracing::error!(error = %error, "{message}");
        Failure::internal()
    }
}

/// The libraries to split by: the configured roots, or the database's own.
fn effective_roots(
    store: &ReadOnlyStore,
    library_roots: &[String],
) -> Result<Vec<String>, Failure> {
    if !library_roots.is_empty() {
        return Ok(library_roots.to_vec());
    }
    // `get_media_roots` is grouped by `media_root` over main-content rows, so it
    // is exactly "the distinct roots that can produce a folder node", already
    // sorted and already without the legacy `''` row.
    let stats = mt_store::queries::get_media_roots(store.connection())
        .map_err(internal("media root query failed"))?;
    let roots: BTreeSet<String> = stats.into_iter().map(|root| root.path).collect();
    Ok(roots.into_iter().collect())
}

/// The wrapper node standing for one library.
fn library_node(root: &str, children: Vec<FolderNode>) -> FolderNode {
    let label = std::path::Path::new(root)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| root.to_owned());
    let mut merged = FolderNode {
        name: label.clone(),
        path: label.clone(),
        children,
        movie_count: 0,
        video_count: 0,
        cover: None,
        random_cover: None,
        backdrop: None,
        is_leaf: false,
        media_root: root.to_owned(),
        created_max: String::new(),
        release_date_max: String::new(),
        watched_count: 0,
        folder_watched: false,
        progress_percent: 0,
        tmdb_id: None,
        tmdb_type: None,
        special_count: 0,
        show_specials: false,
        display_title: label,
    };
    for child in &merged.children {
        merged.movie_count += child.movie_count;
        merged.video_count += child.video_count;
        merged.watched_count += child.watched_count;
        merged.special_count += child.special_count;
        if merged.cover.is_none() {
            merged.cover = child.cover.clone();
        }
        if merged.backdrop.is_none() {
            merged.backdrop = child.backdrop.clone();
        }
        if !child.created_max.is_empty()
            && (merged.created_max.is_empty() || child.created_max > merged.created_max)
        {
            merged.created_max = child.created_max.clone();
        }
        if !child.release_date_max.is_empty()
            && (merged.release_date_max.is_empty()
                || child.release_date_max > merged.release_date_max)
        {
            merged.release_date_max = child.release_date_max.clone();
        }
    }
    // `random_cover` is the node's own cover, or a pick among its children's —
    // the same rule `flatten` applies, with the deterministic "first" strategy.
    merged.random_cover = merged.cover.clone().or_else(|| {
        merged
            .children
            .iter()
            .find_map(|child| child.random_cover.clone().or_else(|| child.cover.clone()))
    });
    merged.folder_watched = merged.video_count > 0 && merged.watched_count >= merged.video_count;
    if merged.video_count > 0 {
        merged.progress_percent = mt_store::sql::python_round_to_i64(
            (merged.watched_count as f64 / merged.video_count as f64) * 100.0,
        );
    }
    merged
}

/// Renders the `{"tree": [...]}` body.
#[must_use]
pub fn tree_value(nodes: &[FolderNode]) -> Value {
    Value::object([(
        "tree",
        Value::Array(nodes.iter().map(FolderNode::to_value).collect()),
    )])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn leaf(name: &str, root: &str, movies: i64, videos: i64, specials: i64) -> FolderNode {
        FolderNode {
            name: name.to_owned(),
            path: name.to_owned(),
            children: Vec::new(),
            movie_count: movies,
            video_count: videos,
            cover: None,
            random_cover: None,
            backdrop: None,
            is_leaf: true,
            media_root: root.to_owned(),
            created_max: "2024-01-01 00:00:00".to_owned(),
            release_date_max: String::new(),
            watched_count: 0,
            folder_watched: false,
            progress_percent: 0,
            tmdb_id: None,
            tmdb_type: None,
            special_count: specials,
            show_specials: false,
            display_title: name.to_owned(),
        }
    }

    /// DIFF-021's core promise: the wrapper carries one library's numbers only.
    #[test]
    fn wrapper_aggregates_one_library() {
        let node = library_node(
            "/lib/a",
            vec![
                leaf("Show", "/lib/a", 3, 4, 2),
                leaf("Other", "/lib/a", 1, 1, 0),
            ],
        );
        assert_eq!(node.name, "a");
        assert_eq!(node.path, "a");
        assert_eq!(node.media_root, "/lib/a");
        assert_eq!(node.movie_count, 4);
        assert_eq!(node.video_count, 5);
        assert_eq!(node.special_count, 2);
        assert!(!node.is_leaf);
        assert_eq!(node.display_title, "a");
    }

    #[test]
    fn wrapper_of_a_single_child_keeps_that_childs_numbers() {
        let node = library_node("/lib/b", vec![leaf("Show", "/lib/b", 1, 1, 1)]);
        assert_eq!(
            (node.movie_count, node.video_count, node.special_count),
            (1, 1, 1)
        );
    }

    #[test]
    fn wrapper_paths_do_not_collide_across_libraries() {
        let a = library_node("/lib/a", vec![leaf("Show", "/lib/a", 3, 4, 2)]);
        let b = library_node("/lib/b", vec![leaf("Show", "/lib/b", 1, 1, 1)]);
        assert_ne!(a.path, b.path);
        assert_ne!(a.media_root, b.media_root);
        // Children keep the un-prefixed path so `/api/movies?folder=Show` still matches.
        assert_eq!(a.children[0].path, "Show");
        assert_eq!(b.children[0].path, "Show");
    }

    #[test]
    fn empty_library_name_falls_back_to_the_root() {
        let node = library_node("/", Vec::new());
        assert_eq!(node.name, "/");
        assert_eq!(node.media_root, "/");
    }

    #[test]
    fn tree_value_has_one_key() {
        let value = tree_value(&[leaf("A", "/a", 1, 1, 0)]);
        match value {
            Value::Object(pairs) => assert_eq!(pairs.len(), 1),
            other => panic!("expected an object, got {other:?}"),
        }
    }
}
