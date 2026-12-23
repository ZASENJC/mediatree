//! 用户对一部影片点的重新刮削和手动匹配。只写点选的那一部（DIFF-072）。

use std::collections::BTreeSet;
use std::future::Future;
use std::sync::Arc;

use axum::extract::{Path, State};
use axum::response::Response;
use mt_store::pyjson::Value as PyValue;
use mt_store::queries::metadata::stored_movie;
use mt_store::Row;
use sdk::web::{self, Failure, JsonObject};
use serde_json::json;
use storage_api::args::{ApplyMovie, EpisodeWrite};
use storage_api::CommandName;

use crate::artwork::publish_applied;
use crate::episodes::{no_episodes, numbered, season_of, Source};
use crate::fields::Scraped;
use crate::loose::{owns_match, Group};
use crate::module::Metadata;
use crate::plugin::Context;
use crate::resolve::{Attempt, Clues, Found, Options, Subject};
use crate::scrapers::{Library, Scrapers, COLLECTION, JAVDATABASE, NONE};
use crate::targets::{folder_of, folder_targets, read_with_siblings, Kind, Target};
use crate::write::is_refused;

const ONLY_JAVDATABASE: &str =
    "Javdatabase is only available for libraries using the javdatabase scraper";

const NO_TITLE: &str = "文件名里没有片名，无法自动刮削，请手动搜索匹配";

/// 用户点选的影片。
struct Selected {
    row: Row,
    target: Target,
    /// 平铺存放时，要和它一起看的影片。
    siblings: Vec<Row>,
    library: String,
    scrapers: Scrapers,
    settings: Library,
}

impl Selected {
    fn group(&self) -> Group<'_> {
        Group {
            target: &self.target,
            rows: self.siblings.iter().collect(),
            wanted: vec![&self.row],
        }
    }

    fn clues(&self) -> Clues {
        let has_codes = self.scrapers.uses_codes(&self.settings);
        let trusts_match = owns_match(&self.row, &self.siblings, &self.settings.scraper);
        self.group().clues(has_codes, trusts_match)
    }
}

/// 用户在操作里看到的失败原因。
pub fn refused(reason: impl Into<String>) -> Failure {
    Failure::text(400, reason)
}

/// 请求体里的文本。`null` 和空值当作空字符串，其他类型与 Python 一样算内部错误。
pub fn text_of(body: &JsonObject, key: &str, default: &str) -> Result<String, Failure> {
    match body.get(key) {
        None => Ok(default.to_owned()),
        Some(PyValue::String(text)) => Ok(text.clone()),
        Some(value) if !web::is_truthy(value) => Ok(String::new()),
        Some(_) => Err(Failure::internal()),
    }
}

/// 请求体里的媒体类型，没有时是电影。
pub fn media_type_of(body: &JsonObject) -> String {
    if body.contains("media_type") {
        body.string("media_type").unwrap_or_default()
    } else {
        "movie".to_owned()
    }
}

/// 用户选的来源对应哪个刮削器，以及传给它的媒体类型。
pub fn entry_of(
    scrapers: &Scrapers,
    source: &str,
    media_type: &str,
) -> Option<(String, Option<String>)> {
    let (scraper, media_type) = match source {
        "tmdb" if media_type == "tv" => ("tmdb_tv", "tv"),
        "tmdb" => ("tmdb_movie", media_type),
        "tmdb_movie" => (source, "movie"),
        "tmdb_tv" | "bangumi" => (source, "tv"),
        COLLECTION => (source, "collection"),
        JAVDATABASE => (source, "movie"),
        _ if scrapers.has_plugin(source) => (source, media_type),
        _ => return None,
    };
    let usable = scrapers.has_builtin(scraper) || scrapers.has_plugin(scraper);
    let media_type = Some(media_type).filter(|name| !name.is_empty());
    usable.then(|| (scraper.to_owned(), media_type.map(str::to_owned)))
}

/// 没有结果的原因。来源出过错时写明，否则用户会以为是搜索词不对。
fn nothing_found(attempt: &Attempt) -> Failure {
    let reasons = attempt.errors.iter().map(ToString::to_string);
    let reasons: BTreeSet<_> = reasons.collect();
    let reasons = reasons.into_iter().collect::<Vec<_>>().join("; ");
    refused(match reasons.as_str() {
        "" => "All scrapers failed".to_owned(),
        _ => format!("All scrapers failed: {reasons}"),
    })
}

impl Metadata {
    /// 在独立任务里做完用户点的操作，浏览器断开后也不会只写一半。
    pub(crate) async fn detached<F>(
        self: Arc<Self>,
        work: impl FnOnce(Arc<Self>) -> F,
    ) -> Result<Response, Failure>
    where
        F: Future<Output = Result<Response, Failure>> + Send + 'static,
    {
        let work = work(Arc::clone(&self));
        let done = tokio::spawn(async move { self.until_restored(work).await });
        match done.await {
            Ok(Some(answer)) => answer,
            Ok(None) => Err(Failure::text(503, "数据库刚从备份恢复，请刷新后再试")),
            Err(error) => {
                tracing::error!(%error, "a manual operation crashed");
                Err(Failure::internal())
            }
        }
    }

    async fn selected(&self, id: i64) -> Result<Selected, Failure> {
        let read = self.read(move |store, scrapers| {
            let Some(row) = stored_movie(store.connection(), id)? else {
                return Ok(None);
            };
            let library = row.text("media_root").unwrap_or("").to_owned();
            let settings = scrapers.library(store, &library)?;
            let targets = folder_targets(store, &library, folder_of(&row), &settings.scraper)?;
            let target = targets.iter().find(|target| target.movies.contains(&id));
            let siblings = match target.filter(|target| target.is_loose()) {
                Some(target) => read_with_siblings(store, target, &targets)?,
                None => Vec::new(),
            };
            Ok(Some((row, target.cloned(), siblings, settings)))
        });
        let (scrapers, found) = read.await?;
        let Some((row, target, siblings, settings)) = found else {
            return Err(refused("Movie not found"));
        };
        if row.text("content_role") == Some("special") {
            return Err(refused("Special content does not support scraping"));
        }
        let library = row.text("media_root").unwrap_or("").to_owned();
        if library.is_empty() {
            return Err(refused("这部影片没有归属的媒体库，请重新扫描后再试"));
        }
        Ok(Selected {
            row,
            target: target.ok_or_else(|| refused("Movie not found"))?,
            siblings,
            library,
            scrapers,
            settings,
        })
    }

    /// 用媒体库自己的刮削器重新刮削。
    pub(crate) async fn rescrape(
        &self,
        subject: &Subject,
        library: &str,
        scrapers: &Scrapers,
        settings: &Library,
    ) -> Result<Found, Failure> {
        if subject.is_unnamed() {
            return Err(refused(NO_TITLE));
        }
        if settings.scraper == NONE {
            return Err(refused("Scraper not configured for this library"));
        }
        let chain = scrapers.rescrape_chain(Some(&settings.scraper));
        let options = Options {
            library,
            bypass_cache: true,
            check_title: true,
            outages: None,
        };
        let attempt = self.run_chain(scrapers, &chain, subject, options).await;
        let mut failures = match attempt.failures.as_slice() {
            [] => "no handlers tried".to_owned(),
            failures => failures.join("; "),
        };
        if let Some(notice) = settings.notice() {
            failures = format!("{failures}; {notice}");
        }
        attempt
            .found
            .ok_or_else(|| refused(format!("All scrapers failed: {failures}")))
    }

    /// 按用户输入的词搜索，第一个有结果的刮削器就算数。
    pub(crate) async fn search_with(
        &self,
        scrapers: &Scrapers,
        chain: &[String],
        subject: &Subject,
        library: &str,
    ) -> Result<Found, Failure> {
        let options = Options {
            library,
            bypass_cache: true,
            check_title: false,
            outages: None,
        };
        let mut attempt = self.run_chain(scrapers, chain, subject, options).await;
        attempt.found.take().ok_or_else(|| nothing_found(&attempt))
    }

    /// 按编号取用户选中的条目。`name` 是用户选的来源，只用在提示里。
    pub(crate) async fn chosen(
        &self,
        entry: Option<(String, Option<String>)>,
        source_id: &str,
        library: &str,
        name: &str,
    ) -> Result<Scraped, Failure> {
        let failed = format!("Failed to fetch detail from {name}");
        let Some((scraper, media_type)) = entry else {
            return Err(refused(failed));
        };
        let context = Context {
            scraper: &scraper,
            library,
            bypass_cache: true,
        };
        let detail = self
            .plugins
            .detail(context, source_id, media_type.as_deref());
        match detail.await {
            Ok(Some(scraped)) => Ok(scraped),
            Ok(None) => Err(refused(failed)),
            Err(error) => Err(refused(format!("{failed}: {error}"))),
        }
    }

    async fn episode_of(
        &self,
        selected: &Selected,
        scraped: &Scraped,
    ) -> Result<Option<EpisodeWrite>, Failure> {
        let Selected { row, library, .. } = selected;
        let source = Source {
            library,
            bypass_cache: true,
        };
        let matched = if let Kind::Show { .. } = selected.target.kind {
            let matched = self.match_show(source, scraped, &selected.group()).await;
            matched.map_err(no_episodes)?
        } else {
            let folder = row.text("folder_levels").unwrap_or("");
            let season = season_of(scraped, folder, row.integer("tmdb_season"));
            let Some(season) = season else {
                return Ok(None);
            };
            let files: Vec<_> = numbered(row).into_iter().collect();
            self.match_now(source, folder, season, &files).await?
        };
        Ok(matched.into_iter().next().map(|entry| entry.write))
    }

    /// 写入点选的影片。`review` 是 `None` 时不动待确认状态。
    async fn apply_to_movie(
        &self,
        selected: &Selected,
        scraped: Scraped,
        review: Option<Option<String>>,
    ) -> Result<i64, Failure> {
        let code = selected.clues().code(&selected.row);
        let Selected { row, library, .. } = selected;
        let movie_id = row.id().unwrap_or_default();
        // 平铺的电影片名里的数字不是集号，除非用户自己给它选了剧集。
        let episode = if selected.target.kind == Kind::Film && review.is_some() {
            None
        } else {
            self.episode_of(selected, &scraped).await?
        };
        let cover = scraped.text("cover_remote").to_owned();
        let args = ApplyMovie {
            movie_id,
            media_root: library.clone(),
            javdb_cache: scraped.javdb_cache(&code),
            fields: scraped.fields,
            replace: true,
            episode,
            review,
        };
        let name = CommandName::MetadataApplyMovie.as_str();
        let done = self.platform.storage().command(name, args).await;
        let done = done.map_err(|error| {
            if is_refused(&error) {
                tracing::warn!(movie_id, %error, "手动匹配没有写入");
                refused("影片在刮削期间被移动或删除，没有写入，请刷新后再试")
            } else {
                error.into()
            }
        })?;
        publish_applied(&self.platform, library, &[movie_id], &cover, true).await;
        Ok(done.result["updated"].as_i64().unwrap_or_default())
    }

    async fn rescrape_movie(&self, id: i64) -> Result<Response, Failure> {
        let selected = self.selected(id).await?;
        let Selected {
            library,
            scrapers,
            settings,
            ..
        } = &selected;
        let subject = Subject::new(&selected.row, &selected.clues()).await;
        let found = self.rescrape(&subject, library, scrapers, settings).await?;
        let title = found.scraped.title().to_owned();
        // 精确命中就不用再确认，以前留下的候选也一并清掉（DIFF-078）。
        let review = Some(found.review);
        let affected = self
            .apply_to_movie(&selected, found.scraped, review)
            .await?;
        Ok(web::json(&json!({
            "ok": true, "source": found.step, "title": title, "affected": affected,
        })))
    }

    async fn match_movie(&self, id: i64, body: JsonObject) -> Result<Response, Failure> {
        let query = text_of(&body, "query", "")?;
        let source_id = body
            .truthy("source_id")
            .and_then(|_| body.string("source_id"));
        if query.is_empty() && source_id.is_none() {
            return Err(refused("query or source_id required"));
        }
        let chosen = text_of(&body, "scraper", "")?;
        let selected = self.selected(id).await?;
        let Selected {
            row,
            library,
            scrapers,
            settings,
            ..
        } = &selected;
        let scraper = scrapers.normalize(Some(&chosen));
        check_javdatabase(&scraper, settings)?;
        let (step, scraped) = match source_id {
            Some(source_id) if !chosen.is_empty() => {
                let entry = entry_of(scrapers, &scraper, &media_type_of(&body));
                let scraped = self.chosen(entry, &source_id, library, &chosen).await?;
                (scraper, scraped)
            }
            _ => {
                let chain = scrapers.manual_chain(Some(&chosen), settings);
                let subject = Subject::searched(row, &selected.clues(), &query).await;
                let found = self
                    .search_with(scrapers, &chain, &subject, library)
                    .await?;
                (found.step, found.scraped)
            }
        };
        let title = scraped.title().to_owned();
        self.apply_to_movie(&selected, scraped, None).await?;
        Ok(web::json(
            &json!({ "ok": true, "source": step, "title": title }),
        ))
    }
}

/// Javdatabase 只能用在明确选了它的库。
pub fn check_javdatabase(scraper: &str, settings: &Library) -> Result<(), Failure> {
    if scraper == JAVDATABASE && !settings.allows_javdatabase() {
        return Err(refused(ONLY_JAVDATABASE));
    }
    Ok(())
}

pub async fn movie_rescrape(
    State(module): State<Arc<Metadata>>,
    Path(id): Path<String>,
) -> Result<Response, Failure> {
    let id = web::path_int("movie_id", &id)?;
    let work = |module: Arc<Metadata>| async move { module.rescrape_movie(id).await };
    module.detached(work).await
}

pub async fn movie_manual_scrape(
    State(module): State<Arc<Metadata>>,
    Path(id): Path<String>,
    body: JsonObject,
) -> Result<Response, Failure> {
    let id = web::path_int("movie_id", &id)?;
    let work = |module: Arc<Metadata>| async move { module.match_movie(id, body).await };
    module.detached(work).await
}
