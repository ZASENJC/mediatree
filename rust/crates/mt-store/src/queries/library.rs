//! 拼音搜索、媒体库健康检查和刮削器回退提示用的只读查询，Python 版没有对应函数。

use rusqlite::Connection;

use crate::queries::movies::{
    attach_tags_and_progress, decorate_local_episode_fields, MOVIE_COLUMNS,
};
use crate::queries::{placeholders, query_map, query_scalar, Param, QueryError};
use crate::row::Row;
use crate::sql::{MAIN_CONTENT_WHERE, MOVIE_RESPONSE_COLUMNS};

/// 每批绑定的参数数，低于 SQLite 的上限。
const IDS_PER_QUERY: usize = 500;

/// 一部普通影片里 `/api/search` 会匹配的文字。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MovieTitles {
    /// `movies.id`。
    pub id: i64,
    /// 所属媒体库。
    pub media_root: String,
    /// 番号或文件名。
    pub code: String,
    /// 标题。
    pub title: String,
    /// 清理后的标题。
    pub clean_title: String,
    /// 显示标题。
    pub display_title: String,
    /// 演员。
    pub actress: String,
}

/// 全部普通影片的标题，顺序与 `search_movies` 相同，同一时间的按编号排。
///
/// # Errors
///
/// SQLite 错误。
pub fn movie_titles(conn: &Connection) -> Result<Vec<MovieTitles>, QueryError> {
    let sql = format!(
        "SELECT id, COALESCE(media_root,''), COALESCE(code,''), COALESCE(title,''), \
         COALESCE(clean_title,''), COALESCE(display_title,''), COALESCE(actress,'') \
         FROM movies WHERE {MAIN_CONTENT_WHERE} ORDER BY updated_at DESC, id"
    );
    Ok(query_map(conn, &sql, &[], |row| {
        Ok(MovieTitles {
            id: row.get(0)?,
            media_root: row.get(1)?,
            code: row.get(2)?,
            title: row.get(3)?,
            clean_title: row.get(4)?,
            display_title: row.get(5)?,
            actress: row.get(6)?,
        })
    })?)
}

/// 按 `ids` 的顺序取影片，行的形状与 `search_movies` 相同；不存在的编号被跳过。
///
/// # Errors
///
/// SQLite 错误。
pub fn movies_by_ids(conn: &Connection, ids: &[i64]) -> Result<Vec<Row>, QueryError> {
    let mut movies = Vec::with_capacity(ids.len());
    for ids in ids.chunks(IDS_PER_QUERY) {
        let sql = format!(
            "SELECT {MOVIE_RESPONSE_COLUMNS} FROM movies WHERE id IN ({})",
            placeholders(ids.len())
        );
        let params: Vec<Param> = ids.iter().copied().map(Param::Int).collect();
        let mut batch = query_map(conn, &sql, &params, |row| Row::read(row, MOVIE_COLUMNS))?;
        batch.sort_by_key(|movie| ids.iter().position(|id| movie.id() == Some(*id)));
        decorate_local_episode_fields(&mut batch);
        attach_tags_and_progress(conn, &mut batch)?;
        movies.append(&mut batch);
    }
    Ok(movies)
}

/// 每个媒体库保存的刮削器原名，未经 `valid_scraper` 归一。
///
/// # Errors
///
/// SQLite 错误。
pub fn stored_library_scrapers(
    conn: &Connection,
) -> Result<Vec<(String, Option<String>)>, QueryError> {
    let sql = "SELECT media_root, scraper FROM library_settings";
    Ok(query_map(conn, sql, &[], |row| {
        Ok((row.get(0)?, row.get(1)?))
    })?)
}

/// 健康检查列出的一个文件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealthMovie {
    /// `movies.id`。
    pub id: i64,
    /// 显示用标题。
    pub title: String,
    /// 番号或文件名。
    pub code: String,
    /// 数据库里的绝对路径。
    pub path: String,
}

/// 同一部影片或同一集的多个文件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuplicateGroup {
    /// `tmdb:movie:603`、`tmdb:tv:1399:s1e2` 或 `code:ABP-123`。
    pub key: String,
    /// 其中一个文件的标题。
    pub title: String,
    /// 全部文件，按路径排序。
    pub movies: Vec<HealthMovie>,
}

/// 集号不连续的一季。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EpisodeGap {
    /// 所在目录；分散在多个目录时取排序最前的一个。
    pub folder: String,
    /// 剧名。
    pub title: String,
    /// 季号，文件名里没写时为空。
    pub season: Option<i64>,
    /// 已有的集号，升序。
    pub present: Vec<i64>,
}

/// 只需列出影片的几类问题。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HealthIssue {
    /// 没有任何来源信息；待确认的影片和刮削器设为 `none` 的库不算。
    Unscraped,
    /// 既没有本地封面也没有远程封面。
    MissingCover,
    /// 等待用户确认匹配结果。
    PendingReview,
}

const TITLE: &str = "COALESCE(NULLIF(display_title,''), NULLIF(clean_title,''), \
     NULLIF(title,''), code, '')";

/// 每个文件和它的重复判定键。只读授权不认 CTE 的名字，所以写成子查询。
///
/// 番号只在 Javdatabase 来源里可靠；其他库的 `code` 是从文件名猜的，整季剧集可能都是 `S-01`。
fn keyed() -> String {
    format!(
        "(SELECT id, {TITLE} AS title, COALESCE(code,'') AS code, path, CASE \
           WHEN tmdb_id IS NOT NULL AND tmdb_type='movie' THEN 'tmdb:movie:' || tmdb_id \
           WHEN tmdb_id IS NOT NULL AND tmdb_season IS NOT NULL AND tmdb_episode IS NOT NULL \
             THEN 'tmdb:tv:' || tmdb_id || ':s' || tmdb_season || 'e' || tmdb_episode \
           WHEN COALESCE(code,'')!='' AND (scraper_source='javdatabase' \
             OR EXISTS (SELECT 1 FROM library_settings WHERE media_root=?1 \
               AND LOWER(TRIM(scraper))='javdatabase')) THEN 'code:' || UPPER(code) \
           END AS key \
         FROM movies WHERE media_root=?1 AND {MAIN_CONTENT_WHERE})"
    )
}

/// 重复影片：总组数和前 `limit` 组。`limit` 为 0 时只计数。
///
/// # Errors
///
/// SQLite 错误。
pub fn duplicate_groups(
    conn: &Connection,
    media_root: &str,
    limit: usize,
) -> Result<(i64, Vec<DuplicateGroup>), QueryError> {
    let keyed = keyed();
    let repeated = format!(
        "SELECT key, MIN(title) AS title FROM {keyed} \
         WHERE key IS NOT NULL GROUP BY key HAVING COUNT(*)>1"
    );
    let root = Param::text(media_root);
    let count = format!("SELECT COUNT(*) FROM ({repeated})");
    let total = query_scalar(conn, &count, std::slice::from_ref(&root))?;
    if limit == 0 {
        return Ok((total, Vec::new()));
    }
    let sql = format!("{repeated} ORDER BY title, key LIMIT ?2");
    let mut groups = query_map(conn, &sql, &[root.clone(), bounded(limit)], |row| {
        Ok(DuplicateGroup {
            key: row.get(0)?,
            title: row.get(1)?,
            movies: Vec::new(),
        })
    })?;
    for groups in groups.chunks_mut(IDS_PER_QUERY) {
        let keys = placeholders(groups.len());
        let sql = format!(
            "SELECT key, id, title, code, path FROM {keyed} WHERE key IN ({keys}) ORDER BY path"
        );
        let mut params = vec![root.clone()];
        params.extend(groups.iter().map(|group| Param::text(&group.key)));
        let files = query_map(conn, &sql, &params, |row| {
            let movie = HealthMovie {
                id: row.get(1)?,
                title: row.get(2)?,
                code: row.get(3)?,
                path: row.get(4)?,
            };
            Ok((row.get::<_, String>(0)?, movie))
        })?;
        for (key, movie) in files {
            if let Some(group) = groups.iter_mut().find(|group| group.key == key) {
                group.movies.push(movie);
            }
        }
    }
    Ok((total, groups))
}

/// 疑似缺集：总季数和前 `limit` 季。只看已有集号之间的空缺，不猜第一集之前和最后一集之后。
///
/// # Errors
///
/// SQLite 错误。
pub fn episode_gaps(
    conn: &Connection,
    media_root: &str,
    limit: usize,
) -> Result<(i64, Vec<EpisodeGap>), QueryError> {
    // 没有 TMDB 编号时按目录和剧名分季，同一目录里可能放着几部剧。
    let gaps = format!(
        "SELECT MIN(folder_levels) AS folder, MIN(series) AS series, season, \
           GROUP_CONCAT(DISTINCT episode) AS present \
         FROM (SELECT COALESCE(folder_levels,'') AS folder_levels, \
             COALESCE(NULLIF(title,''), NULLIF(clean_title,''), '') AS series, \
             tmdb_season AS season, \
             CAST(COALESCE(tmdb_episode, episode_number) AS INTEGER) AS episode, \
             CASE WHEN tmdb_id IS NOT NULL AND tmdb_season IS NOT NULL \
               THEN 'tmdb:' || tmdb_id \
               ELSE 'folder:' || COALESCE(folder_levels,'') || '/' || COALESCE(clean_title,'') \
             END AS show \
           FROM movies WHERE media_root=?1 AND {MAIN_CONTENT_WHERE} \
             AND COALESCE(tmdb_episode, episode_number) IS NOT NULL \
             AND COALESCE(tmdb_season, 1)!=0) \
         GROUP BY show, season \
         HAVING MAX(episode)-MIN(episode)+1 > COUNT(DISTINCT episode)"
    );
    let root = Param::text(media_root);
    let count = format!("SELECT COUNT(*) FROM ({gaps})");
    let total = query_scalar(conn, &count, std::slice::from_ref(&root))?;
    if limit == 0 {
        return Ok((total, Vec::new()));
    }
    let sql = format!("{gaps} ORDER BY series, season, folder LIMIT ?2");
    let shown = query_map(conn, &sql, &[root, bounded(limit)], |row| {
        let present: String = row.get(3)?;
        let mut present: Vec<i64> = present
            .split(',')
            .filter_map(|episode| episode.parse().ok())
            .collect();
        present.sort_unstable();
        Ok(EpisodeGap {
            folder: row.get(0)?,
            title: row.get(1)?,
            season: row.get(2)?,
            present,
        })
    })?;
    Ok((total, shown))
}

/// 有某类问题的影片：总数和前 `limit` 部。
///
/// # Errors
///
/// SQLite 错误。
pub fn health_movies(
    conn: &Connection,
    media_root: &str,
    issue: HealthIssue,
    limit: usize,
) -> Result<(i64, Vec<HealthMovie>), QueryError> {
    let condition = match issue {
        HealthIssue::Unscraped => {
            "COALESCE(scraper_source,'')='' AND tmdb_id IS NULL AND COALESCE(bangumi_id,'')='' \
             AND COALESCE(javdb_id,'')='' AND COALESCE(javdb_url,'')='' \
             AND COALESCE(pending_review,0)=0 \
             AND NOT EXISTS (SELECT 1 FROM library_settings WHERE media_root=?1 \
               AND LOWER(TRIM(scraper))='none')"
        }
        HealthIssue::MissingCover => "COALESCE(cover_local,'')='' AND COALESCE(cover_remote,'')=''",
        HealthIssue::PendingReview => "pending_review=1",
    };
    let filter =
        format!("FROM movies WHERE media_root=?1 AND {MAIN_CONTENT_WHERE} AND {condition}");
    let root = Param::text(media_root);
    let count = format!("SELECT COUNT(*) {filter}");
    let total = query_scalar(conn, &count, std::slice::from_ref(&root))?;
    if limit == 0 {
        return Ok((total, Vec::new()));
    }
    let sql =
        format!("SELECT id, {TITLE}, COALESCE(code,''), path {filter} ORDER BY path LIMIT ?2");
    let movies = query_map(conn, &sql, &[root, bounded(limit)], |row| {
        Ok(HealthMovie {
            id: row.get(0)?,
            title: row.get(1)?,
            code: row.get(2)?,
            path: row.get(3)?,
        })
    })?;
    Ok((total, movies))
}

fn bounded(limit: usize) -> Param {
    Param::Int(i64::try_from(limit).unwrap_or(i64::MAX))
}
