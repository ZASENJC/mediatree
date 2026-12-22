//! 整库刮削要看哪些目录。

use std::collections::HashMap;

use mt_store::queries::metadata::{scrape_targets, stored_movie};
use mt_store::queries::QueryError;
use mt_store::{ReadOnlyStore, Row};

use crate::settled::is_complete;

/// 一次读入的影片数。几万部一起读会超出模块的内存限额，所以每页只留下按目录汇总的结果。
const PAGE: i64 = 1000;

/// 一个目录和直接在里面的正片。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Folder {
    pub name: String,
    /// 从小到大，第一部代表整个目录。
    pub movies: Vec<i64>,
    /// 每一部都刮削完整。
    pub is_complete: bool,
}

impl Folder {
    /// 最小的影片 id，目录按它排序。
    #[must_use]
    pub fn id(&self) -> i64 {
        self.movies[0]
    }

    /// 读入影片，已经删除或移走的除外。
    pub fn read(&self, store: &ReadOnlyStore) -> Result<Vec<Row>, QueryError> {
        let mut rows = Vec::with_capacity(self.movies.len());
        for id in &self.movies {
            let row = stored_movie(store.connection(), *id)?;
            let Some(mut row) = row.filter(|row| row.text("folder_levels") == Some(&self.name))
            else {
                continue;
            };
            for large in ["scraper_raw", "overview", "cast", "crew"] {
                row.take(large);
            }
            rows.push(row);
        }
        Ok(rows)
    }
}

/// 媒体库里有正片的目录。
pub fn folders(store: &ReadOnlyStore, library: &str) -> Result<Vec<Folder>, QueryError> {
    let mut folders: Vec<Folder> = Vec::new();
    let mut positions = HashMap::new();
    let mut after = 0;
    loop {
        let page = scrape_targets(store.connection(), library, after, PAGE)?;
        let Some(last) = page.last().and_then(Row::id) else {
            return Ok(folders);
        };
        after = last;
        for row in &page {
            let name = row.text("folder_levels").unwrap_or("");
            let position = *positions.entry(name.to_owned()).or_insert_with(|| {
                folders.push(Folder {
                    name: name.to_owned(),
                    movies: Vec::new(),
                    is_complete: true,
                });
                folders.len() - 1
            });
            let folder = &mut folders[position];
            folder.movies.extend(row.id());
            folder.is_complete &= is_complete(row);
        }
    }
}
