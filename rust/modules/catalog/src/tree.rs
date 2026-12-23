//! `/api/folders`。Python 把不同库的同名目录合并成一个节点，这里按库分开（DIFF-021）。

use std::path::Path;

use mt_store::queries::{
    get_folder_tree_from_db, get_media_roots, FolderNode, FolderTreeOptions, QueryError,
    RandomCoverMode,
};
use mt_store::readonly::ReadOnlyStore;
use mt_store::sql::python_round_to_i64;

/// 目录树。指定了库，或只有一个库有内容时，与 Python 一样平铺；否则每个库一个外层节点。
///
/// 只数有内容的库：残留的空挂载点不应改变单库用户看到的结构。
pub fn folder_tree(
    store: &ReadOnlyStore,
    media_root: &str,
    roots: &[String],
) -> Result<Vec<FolderNode>, QueryError> {
    let options = FolderTreeOptions {
        // Python 用随机数选封面（DIFF-012），这里固定取第一张。
        random_cover: RandomCoverMode::First,
    };
    let subtree = |root: &str| get_folder_tree_from_db(store.connection(), root, options);
    if !media_root.is_empty() {
        return subtree(media_root);
    }
    // 媒体根目录读不到时改用数据库里出现过的库，已有的内容不会因此消失。
    let recorded;
    let roots = if roots.is_empty() {
        let stats = get_media_roots(store.connection())?;
        let mut paths: Vec<String> = stats.into_iter().map(|root| root.path).collect();
        paths.sort();
        recorded = paths;
        &recorded
    } else {
        roots
    };
    let mut libraries = Vec::new();
    for root in roots {
        let children = subtree(root)?;
        if !children.is_empty() {
            libraries.push((root, children));
        }
    }
    if libraries.len() == 1 {
        return Ok(libraries.remove(0).1);
    }
    let nodes = libraries.into_iter();
    Ok(nodes
        .map(|(root, children)| library_node(root, children))
        .collect())
}

/// 代表一个库的外层节点，计数是各子目录之和。子目录的 `path` 不加库名，
/// 因为 `/api/movies?folder=` 按 `folder_levels` 匹配。
fn library_node(root: &str, children: Vec<FolderNode>) -> FolderNode {
    let sum = |count: fn(&FolderNode) -> i64| children.iter().map(count).sum::<i64>();
    let first = |cover: fn(&FolderNode) -> Option<&String>| children.iter().find_map(cover);
    let latest = |date: fn(&FolderNode) -> &String| children.iter().map(date).max().cloned();

    let label = display_name(root);
    let video_count = sum(|child| child.video_count);
    let watched_count = sum(|child| child.watched_count);
    let cover = first(|child| child.cover.as_ref()).cloned();
    let progress_percent = if video_count > 0 {
        python_round_to_i64(watched_count as f64 / video_count as f64 * 100.0)
    } else {
        0
    };
    FolderNode {
        name: label.clone(),
        path: label.clone(),
        movie_count: sum(|child| child.movie_count),
        video_count,
        random_cover: cover
            .clone()
            .or_else(|| first(|child| child.random_cover.as_ref()).cloned()),
        cover,
        backdrop: first(|child| child.backdrop.as_ref()).cloned(),
        is_leaf: false,
        media_root: root.to_owned(),
        created_max: latest(|child| &child.created_max).unwrap_or_default(),
        release_date_max: latest(|child| &child.release_date_max).unwrap_or_default(),
        watched_count,
        folder_watched: video_count > 0 && watched_count >= video_count,
        progress_percent,
        tmdb_id: None,
        tmdb_type: None,
        special_count: sum(|child| child.special_count),
        show_specials: false,
        display_title: label,
        children,
    }
}

/// `Path(root).name`，没有名字时用原文。
pub fn display_name(root: &str) -> String {
    Path::new(root).file_name().map_or_else(
        || root.to_owned(),
        |name| name.to_string_lossy().into_owned(),
    )
}

#[cfg(test)]
mod tests {
    use super::display_name;

    #[test]
    fn names_follow_python_path_name() {
        assert_eq!(display_name("/media/library/"), "library");
        assert_eq!(display_name("/"), "/");
    }
}
