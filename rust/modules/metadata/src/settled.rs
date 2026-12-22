//! 哪些影片不用再刮削。

use std::path::{Path, PathBuf};

use mt_fs::{PathError, Root};
use mt_naming::{has_complete_scraped_data, has_local_data, ScrapedColumns};
use mt_store::Row;

use crate::module::Metadata;

/// artwork 存封面的目录，在数据目录下。
const COVERS: &str = "covers";

/// 标题、封面和来源编号都有了。
#[must_use]
pub fn is_complete(row: &Row) -> bool {
    has_complete_scraped_data(&ScrapedColumns {
        title: row.text("title"),
        cover_local: row.text("cover_local"),
        cover_remote: row.text("cover_remote"),
        tmdb_id: row.integer("tmdb_id"),
        source_id: row.text("source_id"),
        bangumi_id: row.text("bangumi_id"),
        javdb_id: row.text("javdb_id"),
        javdb_url: row.text("javdb_url"),
    })
}

impl Metadata {
    /// 已经刮削完整，或者本地资料齐全。
    pub(crate) async fn is_settled(&self, library: &str, row: &Row) -> bool {
        if is_complete(row) {
            return true;
        }
        let owned = |name: &str| row.text(name).map(str::to_owned);
        let (local, cover) = (owned("local_metadata"), owned("cover_local"));
        let movie = PathBuf::from(row.text("path").unwrap_or(""));
        let library = library.to_owned();
        let data_dir = self.platform.context().data_dir.as_ref();
        let covers = data_dir.map(|data_dir| data_dir.join(COVERS));
        sdk::web::blocking(move || {
            let kept = |cover: &str| !is_lost(cover, &movie, &library, covers.as_deref());
            has_local_data(local.as_deref(), cover.as_deref(), kept)
        })
        .await
    }
}

/// 封面确实丢了。
///
/// 读不到不等于丢了：媒体盘掉线时扫描照样会触发刮削，那时不能把整库重刮一遍。
/// 所以要求影片文件还在，而且封面的错误是“不存在”。
fn is_lost(cover: &str, movie: &Path, library: &str, covers: Option<&Path>) -> bool {
    let Ok(library) = Root::new(library) else {
        return false;
    };
    let cached = if cover.contains(['/', '\\', '\0']) {
        let inside = covers.and_then(|covers| Path::new(cover).strip_prefix(covers).ok());
        inside.and_then(Path::to_str).map(str::to_owned)
    } else {
        Some(format!("{cover}.jpg"))
    };
    let found = match (cached, covers) {
        (Some(file), Some(covers)) => open_cached(covers, &file),
        (Some(_), None) => return false,
        (None, _) => library.open_library_file(Path::new(cover)).map(drop),
    };
    matches!(found, Err(PathError::NotFound)) && library.open_library_file(movie).is_ok()
}

/// 空文件是写到一半留下的，artwork 也当它不存在。
fn open_cached(covers: &Path, file: &str) -> Result<(), PathError> {
    let file = Root::new(covers)?.resolve_existing(file)?.open()?;
    if file.metadata()?.len() == 0 {
        return Err(PathError::NotFound);
    }
    Ok(())
}
