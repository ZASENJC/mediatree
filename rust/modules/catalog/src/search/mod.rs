//! `GET /api/search`。先是 Python 原有的命中，内容和顺序不变；拼音命中排在它们后面。

mod index;
mod pinyin;

use axum::extract::State;
use mt_store::queries::library::movies_by_ids;
use mt_store::queries::{search_movies, MoviePage};
use sdk::web::{self, Params};

use crate::read::{Answer, Module};
pub use index::TitleIndex;

pub async fn search(State(module): Module, mut params: Params) -> Answer {
    let q = params.string("q", "");
    let media_root = params.string("media_root", "");
    let limit = params.int("limit", 100);
    let offset = params.int("offset", 0);
    let field = params.string("field", "");
    params.finish(())?;
    if q.is_empty() {
        let empty = MoviePage {
            movies: Vec::new(),
            total: 0,
        };
        return Ok(web::value(&empty.to_value()));
    }
    let catalog = module.clone();
    let page = module
        .database
        .read(move |store| {
            let conn = store.connection();
            let mut page = search_movies(conn, &q, &media_root, limit, offset, &field)?;
            if field == "staff" {
                return Ok(page);
            }
            let hits = catalog.titles.pinyin_hits(store, &q, &media_root)?;
            // 拼音命中接在原有命中之后，两段合起来分页。
            let skip = usize::try_from(offset.max(0) - page.total).unwrap_or(0);
            // 负的 limit 在 SQLite 里表示不限。
            let limit = usize::try_from(limit).unwrap_or(usize::MAX);
            let room = limit.saturating_sub(page.movies.len());
            page.total += i64::try_from(hits.len()).unwrap_or(i64::MAX);
            let shown: Vec<i64> = hits.into_iter().skip(skip).take(room).collect();
            page.movies.append(&mut movies_by_ids(conn, &shown)?);
            Ok(page)
        })
        .await?;
    Ok(web::value(&page.to_value()))
}
