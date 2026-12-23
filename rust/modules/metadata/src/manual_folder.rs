//! 用户对一个目录点的重新刮削、手动搜索和应用候选。写入整个目录和它的子目录。

use std::collections::BTreeSet;
use std::sync::Arc;

use axum::extract::State;
use axum::response::Response;
use mt_naming::infer_season_number;
use mt_naming::py::path_name;
use mt_store::queries::metadata::{
    folder_movie_count, folder_representative, folders_below, FolderReach,
};
use mt_store::sql::is_library_root;
use mt_store::Row;
use sdk::web::{self, Failure, JsonObject};
use sdk::DatabaseError;
use serde_json::{json, Map, Value};

use crate::episodes::{season_of, Season, Source};
use crate::fields::Scraped;
use crate::loose::{Rescraped, NOT_WRITTEN};
use crate::manual::{check_javdatabase, entry_of, media_type_of, refused, text_of};
use crate::module::Metadata;
use crate::plugin::PluginError;
use crate::resolve::{Clues, Subject};
use crate::scrapers::{Library, Scrapers};
use crate::targets::{folder_of, folder_targets, Target};
use crate::write::{FolderWrite, Written};

/// 从第一个子目录复制给其他子目录的列，另有演员、职员和背景图。
const SHARED: [&str; 10] = [
    "title",
    "original_title",
    "overview",
    "release_date",
    "cover_remote",
    "tmdb_id",
    "tmdb_type",
    "scraper_source",
    "source_id",
    "bangumi_id",
];

/// 用户选中的目录。
struct Selected {
    folder: String,
    library: String,
    scrapers: Scrapers,
    settings: Library,
    /// 代表影片：直接在目录里的第一部，没有时是第一个子目录里的。
    movie: Row,
    /// 目录和子目录里的正片数。
    total: i64,
    /// 代表影片在子目录里时，其他要写的子目录。
    others: Vec<String>,
}

/// 重新刮削一个目录时要分开处理的内容。
struct Parts {
    /// 平铺存放的目录，各有自己的目标和影片（DIFF-122）。
    loose: Vec<(Vec<Target>, Vec<Row>)>,
    /// 其他目录的代表影片，和其余的子目录。
    plain: Option<(Row, Vec<String>)>,
}

/// 等前面的季写完才能写的目录。
type Merges = Vec<(FolderWrite, Season)>;

/// 用户给整个目录选一部作品。媒体库根目录里的影片互不相干，不能写成同一部（DIFF-122）。
fn check_one_work(folder: &str) -> Result<(), Failure> {
    if is_library_root(Some(folder)) {
        return Err(refused(
            "这些影片直接放在媒体库根目录，不是同一部作品，请打开单部影片进行匹配",
        ));
    }
    Ok(())
}

fn no_movies() -> Failure {
    refused("No movies found in folder")
}

fn source_of(library: &str) -> Source<'_> {
    Source {
        library,
        bypass_cache: true,
    }
}

/// 第一个子目录写完之后，其他子目录照抄的内容。
fn shared(first: &FolderWrite, movie_id: i64) -> Map<String, Value> {
    let get = |key: &str| first.fields.get(key).cloned().unwrap_or_default();
    let mut fields: Map<_, _> = SHARED
        .map(|key| (key.to_owned(), get(key)))
        .into_iter()
        .collect();
    fields.insert("fanart_local".to_owned(), get("backdrop_url"));
    // 照抄的是代表影片存进库里的演职员，有分集自己的就是那一集的。
    let own = first
        .episodes
        .iter()
        .find(|entry| entry.movie_id == movie_id);
    let own = own.and_then(|entry| entry.write.credits.as_ref());
    for (key, own) in [
        ("cast", own.map(|own| &own.cast)),
        ("crew", own.map(|own| &own.crew)),
    ] {
        let own = own.and_then(|people| serde_json::from_str(people).ok());
        fields.insert(key.to_owned(), own.unwrap_or_else(|| get(key)));
    }
    fields
}

impl Metadata {
    async fn selected_folder(
        &self,
        folder: String,
        library: String,
        scrapers: Scrapers,
        settings: Library,
    ) -> Result<Selected, Failure> {
        let (name, root) = (folder.clone(), library.clone());
        let read = self.database.read(move |store| {
            let connection = store.connection();
            let first = |reach| folder_representative(connection, &root, &name, reach);
            let own = first(FolderReach::Exact)?;
            let mut others = Vec::new();
            let movie = match own {
                Some(movie) => Some(movie),
                None => {
                    others = folders_below(connection, &root, &name)?;
                    first(FolderReach::Below)?
                }
            };
            let total = folder_movie_count(connection, &root, &name, FolderReach::Subtree)?;
            Ok((movie, total, others))
        });
        let (movie, total, mut others) = read.await?;
        let movie = movie.ok_or_else(no_movies)?;
        others.retain(|other| movie.text("folder_levels") != Some(other));
        Ok(Selected {
            folder,
            library,
            scrapers,
            settings,
            movie,
            total,
            others,
        })
    }

    /// 写入一个目录，返回写入的影片。
    async fn apply_to_folder(
        &self,
        selected: &Selected,
        scraped: Scraped,
    ) -> Result<Written, Failure> {
        let Selected {
            folder,
            library,
            movie,
            ..
        } = selected;
        let episodes = match season_of(&scraped, folder, None) {
            Some(season) => {
                let files = self.files(library, folder).await;
                self.match_now(source_of(library), folder, season, &files)
                    .await?
            }
            None => Vec::new(),
        };
        let write = FolderWrite {
            folder: folder.clone(),
            replace: true,
            javdb_cache: scraped.javdb_cache(movie.text("code").unwrap_or("")),
            fields: scraped.fields,
            episodes,
            ..FolderWrite::default()
        };
        let mut results = self.write_folders(library, &[write]).await?;
        let written = results.remove(0).map_err(refused)?;
        if written.movie_ids.is_empty() {
            return Err(no_movies());
        }
        Ok(written)
    }

    async fn parts(&self, selected: &Selected) -> Result<Parts, DatabaseError> {
        let library = selected.library.clone();
        let scraper = selected.settings.scraper.clone();
        let mut folders = vec![folder_of(&selected.movie).to_owned()];
        folders.extend(selected.others.iter().cloned());
        let read = self.database.read(move |store| {
            let (mut loose, mut plain) = (Vec::new(), Vec::new());
            for folder in folders {
                let targets = folder_targets(store, &library, &folder, &scraper)?;
                if targets.first().is_some_and(Target::is_loose) {
                    let rows: Result<Vec<_>, _> = targets.iter().map(|t| t.read(store)).collect();
                    loose.push((targets, rows?.concat()));
                } else {
                    plain.push(folder);
                }
            }
            if plain.is_empty() {
                return Ok(Parts { loose, plain: None });
            }
            let first = plain.remove(0);
            let connection = store.connection();
            let movie = folder_representative(connection, &library, &first, FolderReach::Exact)?;
            let plain = movie.map(|movie| (movie, plain));
            Ok(Parts { loose, plain })
        });
        read.await
    }

    async fn rescrape_folder(&self, selected: Selected) -> Result<Response, Failure> {
        let Selected {
            library,
            scrapers,
            settings,
            ..
        } = &selected;
        let Parts { loose, plain } = self.parts(&selected).await?;
        let total = match plain {
            Some(_) => selected.total,
            None => loose.iter().map(|(_, rows)| rows.len() as i64).sum(),
        };
        let mut results = Vec::new();
        if let Some((movie, others)) = &plain {
            results.push(self.rescrape_together(&selected, movie, others).await);
        }
        for (targets, rows) in &loose {
            let done = self.rescrape_loose(library, scrapers, settings, targets, rows);
            results.push(done.await);
        }
        let (mut all, mut failure) = (Rescraped::default(), None);
        for result in results {
            match result {
                Ok(done) if all.movies == 0 => all = done,
                Ok(done) => all.movies += done.movies,
                Err(error) => failure = failure.or(Some(error)),
            }
        }
        match failure {
            Some(error) if all.movies == 0 => Err(error),
            _ => Ok(web::json(&json!({
                "ok": true, "rescraped": all.movies, "total": total,
                "source": all.step, "title": all.title,
            }))),
        }
    }

    /// 代表影片刮削到的内容写进它所在的目录，再照抄给 `others`。
    async fn rescrape_together(
        &self,
        selected: &Selected,
        movie: &Row,
        others: &[String],
    ) -> Result<Rescraped, Failure> {
        let Selected {
            library,
            scrapers,
            settings,
            ..
        } = selected;
        let subject = Subject::new(movie, &Clues::Folder).await;
        let found = self.rescrape(&subject, library, scrapers, settings).await?;
        let title = found.scraped.title().to_owned();
        let folder = movie.text("folder_levels").unwrap_or("").to_owned();
        let season = season_of(&found.scraped, &folder, movie.integer("tmdb_season"));
        let series = found.scraped.series();
        let first = FolderWrite {
            folder,
            replace: true,
            javdb_cache: found.scraped.javdb_cache(movie.text("code").unwrap_or("")),
            fields: found.scraped.fields,
            review: found.review,
            ..FolderWrite::default()
        };
        let (mut ready, mut merges) = (Vec::new(), Vec::new());
        let prepared = self
            .prepare_folder(library, first, season, &mut ready, &mut merges)
            .await;
        prepared
            .map_err(|error| refused(format!("没有取到分集资料，保留了原来的内容：{error}")))?;
        let first = ready.first().or(merges.first().map(|(write, _)| write));
        let fields = first.map(|first| shared(first, movie.id().unwrap_or_default()));
        for folder in others {
            let season = series.and_then(|series| {
                let number = infer_season_number(path_name(folder), folder, Some(&[]), None)?;
                Some(Season { series, number })
            });
            let write = FolderWrite {
                folder: folder.clone(),
                replace: true,
                provided_only: true,
                fields: fields.clone().unwrap_or_default(),
                ..FolderWrite::default()
            };
            let prepared = self
                .prepare_folder(library, write, season, &mut ready, &mut merges)
                .await;
            if let Err(error) = prepared {
                tracing::warn!(folder, %error, "没有取到分集资料，保留了原来的内容");
            }
        }
        let movies = self.write_seasons(library, ready, merges).await?;
        if movies == 0 {
            return Err(refused(NOT_WRITTEN));
        }
        Ok(Rescraped {
            movies,
            step: found.step,
            title,
        })
    }

    /// 匹配好分集就能写的放进 `ready`，要并进前面某一季的放进 `merges`。
    async fn prepare_folder(
        &self,
        library: &str,
        mut write: FolderWrite,
        season: Option<Season>,
        ready: &mut Vec<FolderWrite>,
        merges: &mut Merges,
    ) -> Result<(), PluginError> {
        let Some(season) = season else {
            ready.push(write);
            return Ok(());
        };
        let files = self.files(library, &write.folder).await;
        match self
            .match_season(source_of(library), season, &files, true)
            .await?
        {
            Some(episodes) => {
                write.episodes = episodes;
                ready.push(write);
            }
            None => merges.push((write, season)),
        }
        Ok(())
    }

    /// 写入各个目录，返回写了多少部影片。前面的季都写完之后，才算得出并季的偏移。
    async fn write_seasons(
        &self,
        library: &str,
        ready: Vec<FolderWrite>,
        mut merges: Merges,
    ) -> Result<usize, Failure> {
        let mut done: BTreeSet<i64> = BTreeSet::new();
        let results = self.write_folders(library, &ready).await?;
        done.extend(results.into_iter().flatten().flat_map(|w| w.movie_ids));
        merges.sort_by_key(|(_, season)| season.number);
        for (mut write, season) in merges {
            let files = self.files(library, &write.folder).await;
            let merged = async {
                let target = self.merge_target(library, &write.folder, season).await?;
                if let Some(merge) = target {
                    let matched = self.match_merged(source_of(library), merge, &files).await;
                    write.episodes = matched.map_err(|error| refused(error.to_string()))?;
                }
                Ok::<_, Failure>(self.write_folders(library, &[write]).await?)
            };
            match merged.await {
                Ok(results) => done.extend(results.into_iter().flatten().flat_map(|w| w.movie_ids)),
                Err(error) => {
                    tracing::warn!(
                        library,
                        season = season.number,
                        error = error.body(),
                        "有一季没有写入"
                    );
                }
            }
        }
        Ok(done.len())
    }

    async fn search_folder(
        &self,
        selected: Selected,
        chosen: &str,
        query: &str,
    ) -> Result<Response, Failure> {
        let Selected {
            folder,
            library,
            scrapers,
            settings,
            movie,
            ..
        } = &selected;
        let chain = scrapers.manual_chain(Some(chosen), settings);
        let step = chain.first().map_or("", String::as_str);
        let subject = Subject::folder(folder, movie, query, step);
        let found = self
            .search_with(scrapers, &chain, &subject, library)
            .await?;
        let title = found.scraped.title().to_owned();
        self.apply_to_folder(&selected, found.scraped).await?;
        Ok(web::json(
            &json!({ "ok": true, "source": found.step, "title": title }),
        ))
    }
}

pub async fn rescrape_folder(
    State(module): State<Arc<Metadata>>,
    body: JsonObject,
) -> Result<Response, Failure> {
    let folder = text_of(&body, "folder", "")?;
    if folder.is_empty() {
        return Err(refused("folder required"));
    }
    let requested = text_of(&body, "media_root", "")?;
    let work = |module: Arc<Metadata>| async move {
        let (library, scrapers, settings) = module.enabled_library(&requested).await?;
        let selected = module.selected_folder(folder, library, scrapers, settings);
        module.rescrape_folder(selected.await?).await
    };
    module.detached(work).await
}

pub async fn rescrape_folder_manual(
    State(module): State<Arc<Metadata>>,
    body: JsonObject,
) -> Result<Response, Failure> {
    let folder = text_of(&body, "folder", "")?;
    let query = text_of(&body, "query", "")?;
    if folder.is_empty() || query.is_empty() {
        return Err(refused("folder and query required"));
    }
    check_one_work(&folder)?;
    let requested = text_of(&body, "media_root", "")?;
    let chosen = text_of(&body, "scraper", "")?;
    let work = |module: Arc<Metadata>| async move {
        let (library, scrapers, settings) = module.enabled_library(&requested).await?;
        check_javdatabase(&scrapers.normalize(Some(&chosen)), &settings)?;
        let selected = module.selected_folder(folder, library, scrapers, settings);
        module.search_folder(selected.await?, &chosen, &query).await
    };
    module.detached(work).await
}

pub async fn apply_folder_scrape(
    State(module): State<Arc<Metadata>>,
    body: JsonObject,
) -> Result<Response, Failure> {
    let folder = text_of(&body, "folder", "")?;
    let source_id = body.string("source_id").unwrap_or_default();
    if folder.is_empty() || source_id.is_empty() {
        return Err(refused("folder and source_id required"));
    }
    check_one_work(&folder)?;
    let requested = text_of(&body, "media_root", "")?;
    let source = text_of(&body, "source", "tmdb")?;
    let media_type = media_type_of(&body);
    let work = |module: Arc<Metadata>| async move {
        let (library, scrapers, settings) = module.enabled_library(&requested).await?;
        check_javdatabase(&source, &settings)?;
        // 先确认有影片可写，再去取资料（DIFF-084）。
        let selected = module.selected_folder(folder, library, scrapers, settings);
        let selected = selected.await?;
        let named = !matches!(source.as_str(), "tmdb_movie" | "tmdb_tv");
        let entry = entry_of(&selected.scrapers, &source, &media_type).filter(|_| named);
        let chosen = module.chosen(entry, &source_id, &selected.library, &source);
        let scraped = chosen.await?;
        let title = scraped.title().to_owned();
        let written = module.apply_to_folder(&selected, scraped).await?;
        Ok(web::json(&json!({
            "ok": true, "source": source, "title": title, "affected": written.updated,
        })))
    };
    module.detached(work).await
}
