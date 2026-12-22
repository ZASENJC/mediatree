//! `GET /api/library/health`：重复影片、疑似缺集、未刮削、缺封面、待确认。

use std::collections::BTreeSet;
use std::path::Path;

use axum::extract::State;
use mt_fs::Root;
use mt_store::queries::library::{
    duplicate_groups, episode_gaps, health_movies, DuplicateGroup, HealthIssue, HealthMovie,
};
use sdk::web::{self, Params};
use serde_json::{json, Value};

use crate::read::{Answer, Module};

/// 每类最多列出的条目；`counts` 总是真实总数。
const LISTED: usize = 100;
/// 每季最多列出的缺失集号，防止一个识别错的集号撑大响应。
const MISSING_LISTED: usize = 200;

pub async fn library_health(State(module): Module, mut params: Params) -> Answer {
    let media_root = params.string("media_root", "");
    let summary = params.bool("summary", false);
    params.finish(())?;
    let media_root = module.enabled_library(&media_root).await?;
    let limit = if summary { 0 } else { LISTED };

    let root = media_root.clone();
    let (duplicates, gaps, unscraped, coverless, pending) = module
        .database
        .read(move |store| {
            let conn = store.connection();
            let movies = |issue| health_movies(conn, &root, issue, limit);
            Ok((
                duplicate_groups(conn, &root, limit)?,
                episode_gaps(conn, &root, limit)?,
                movies(HealthIssue::Unscraped)?,
                movies(HealthIssue::MissingCover)?,
                movies(HealthIssue::PendingReview)?,
            ))
        })
        .await?;
    let mut report = json!({
        "media_root": media_root,
        "counts": {
            "duplicates": duplicates.0,
            "missing_episodes": gaps.0,
            "unscraped": unscraped.0,
            "missing_cover": coverless.0,
            "pending_review": pending.0,
        },
    });
    if summary {
        return Ok(web::json(&report));
    }

    let items = |movies: &[HealthMovie]| -> Value {
        let items = movies.iter().map(|movie| item(movie, &media_root));
        items.collect()
    };
    report["unscraped"] = items(&unscraped.1);
    report["missing_cover"] = items(&coverless.1);
    report["pending_review"] = items(&pending.1);
    report["missing_episodes"] = gaps
        .1
        .iter()
        .map(|gap| {
            json!({
                "folder": gap.folder,
                "title": gap.title,
                "season": gap.season,
                "present": gap.present,
                "missing": missing(&gap.present),
            })
        })
        .collect();
    let groups = duplicates.1;
    report["duplicates"] = web::blocking(move || with_sizes(&groups, &media_root)).await;
    Ok(web::json(&report))
}

/// 文件大小要访问磁盘，只有重复影片需要它来决定删哪一个。
fn with_sizes(groups: &[DuplicateGroup], media_root: &str) -> Value {
    let root = Root::new(media_root).ok();
    let groups = groups.iter().map(|group| {
        let movies = group.movies.iter().map(|movie| {
            let mut item = item(movie, media_root);
            item["size"] = json!(root.as_ref().and_then(|root| size(root, &movie.path)));
            item
        });
        json!({ "key": group.key, "title": group.title, "movies": movies.collect::<Value>() })
    });
    groups.collect()
}

fn item(movie: &HealthMovie, media_root: &str) -> Value {
    let relative = Path::new(&movie.path).strip_prefix(media_root);
    let path = relative.map_or(movie.path.as_str().into(), |path| path.to_string_lossy());
    json!({ "id": movie.id, "title": movie.title, "code": movie.code, "path": path })
}

fn size(root: &Root, path: &str) -> Option<u64> {
    let file = root.open_library_file(Path::new(path)).ok()?;
    Some(file.metadata().ok()?.len())
}

/// 已有集号之间空缺的集号，`present` 已升序。
fn missing(present: &[i64]) -> Vec<i64> {
    let (Some(first), Some(last)) = (present.first(), present.last()) else {
        return Vec::new();
    };
    let known: BTreeSet<_> = present.iter().collect();
    (*first..*last)
        .filter(|episode| !known.contains(episode))
        .take(MISSING_LISTED)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_holes_between_known_episodes_are_missing() {
        assert_eq!(missing(&[3, 4, 7]), [5, 6]);
        assert_eq!(missing(&[]), [0_i64; 0]);
        assert_eq!(missing(&[1, 100_000]).len(), MISSING_LISTED);
    }

    #[test]
    fn sizes_come_only_from_files_inside_the_library() {
        let temp = tempfile::tempdir().unwrap();
        let library = temp.path().join("library");
        std::fs::create_dir(&library).unwrap();
        let (inside, outside) = (library.join("a.mkv"), temp.path().join("b.mkv"));
        std::fs::write(&inside, b"12345").unwrap();
        std::fs::write(&outside, b"12345").unwrap();
        let root = Root::new(&library).unwrap();
        assert_eq!(size(&root, &inside.to_string_lossy()), Some(5));
        assert_eq!(size(&root, &outside.to_string_lossy()), None);
        assert_eq!(
            size(&root, &library.join("gone.mkv").to_string_lossy()),
            None
        );
    }
}
